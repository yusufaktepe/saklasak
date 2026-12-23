//! SQLite connection setup and schema migrations.
//!
//! The schema version is kept in `PRAGMA user_version`; each entry of
//! [`MIGRATIONS`] upgrades the database by one version. Migrations run inside
//! an immediate transaction so a daemon and a CLI starting at the same moment
//! cannot both apply them.

use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result};
use rusqlite::{Connection, ErrorCode};

/// How long a connection waits for another one's lock before failing.
pub const BUSY_TIMEOUT: Duration = Duration::from_secs(5);

/// Characters of each text entry stored in `entries.preview`, so listings
/// never read the full text. Must match the literal in migration v2.
pub const PREVIEW_CHARS: u64 = 1024;

/// Schema migrations, in order. Index `i` upgrades version `i` to `i + 1`.
const MIGRATIONS: &[&str] = &[
    // v1: initial schema.
    "
    CREATE TABLE histories (
        id   INTEGER PRIMARY KEY AUTOINCREMENT,
        name TEXT NOT NULL UNIQUE
    );
    INSERT INTO histories (name) VALUES ('default');

    -- One row per clipboard entry. IDs come from a single AUTOINCREMENT
    -- counter shared by every history and are never reused.
    CREATE TABLE entries (
        id         INTEGER PRIMARY KEY AUTOINCREMENT,
        history_id INTEGER NOT NULL REFERENCES histories(id) ON DELETE CASCADE,
        kind       INTEGER NOT NULL,          -- 0 = text, 1 = image
        mime       TEXT    NOT NULL,
        text       TEXT,                      -- text entries only
        path       TEXT,                      -- image file name, image entries only
        hash       BLOB    NOT NULL,          -- 128-bit BLAKE3 for duplicate checks
        size       INTEGER NOT NULL,          -- content size in bytes
        width      INTEGER,
        height     INTEGER,
        favourite  INTEGER NOT NULL DEFAULT 0,
        created    INTEGER NOT NULL,          -- unix time, seconds
        seq        INTEGER NOT NULL           -- ordering key, larger is newer
    );
    CREATE INDEX entries_order ON entries (history_id, seq);
    CREATE INDEX entries_hash  ON entries (history_id, hash);
    CREATE INDEX entries_path  ON entries (path) WHERE path IS NOT NULL;

    -- Settings and daemon state as key/value pairs.
    CREATE TABLE meta (
        key   TEXT PRIMARY KEY,
        value TEXT NOT NULL
    ) WITHOUT ROWID;
    ",
    // v2: rebuild entries with the text last and a stored preview before it.
    // SQLite stores a row's columns in order and spills a large value into
    // overflow pages, so any column after a large text could only be read by
    // walking those pages: listing ten 5 MB entries took over 100 ms.
    "
    CREATE TABLE entries_v2 (
        id         INTEGER PRIMARY KEY AUTOINCREMENT,
        history_id INTEGER NOT NULL REFERENCES histories(id) ON DELETE CASCADE,
        kind       INTEGER NOT NULL,          -- 0 = text, 1 = image
        mime       TEXT    NOT NULL,
        path       TEXT,                      -- image file name, image entries only
        hash       BLOB    NOT NULL,          -- 128-bit BLAKE3 for duplicate checks
        size       INTEGER NOT NULL,          -- content size in bytes
        width      INTEGER,
        height     INTEGER,
        favourite  INTEGER NOT NULL DEFAULT 0,
        created    INTEGER NOT NULL,          -- unix time, seconds
        seq        INTEGER NOT NULL,          -- ordering key, larger is newer
        preview    TEXT,                      -- first PREVIEW_CHARS characters of text
        text       TEXT                       -- last: may spill into overflow pages
    );
    INSERT INTO entries_v2 (id, history_id, kind, mime, path, hash, size, width, height,
                            favourite, created, seq, preview, text)
        SELECT id, history_id, kind, mime, path, hash, size, width, height,
               favourite, created, seq, substr(text, 1, 1024), text
        FROM entries;
    -- Carry the AUTOINCREMENT counter over so deleted IDs are never reused.
    DELETE FROM sqlite_sequence WHERE name = 'entries_v2';
    INSERT INTO sqlite_sequence (name, seq)
        SELECT 'entries_v2', seq FROM sqlite_sequence WHERE name = 'entries';
    DROP TABLE entries;
    ALTER TABLE entries_v2 RENAME TO entries;
    CREATE INDEX entries_order ON entries (history_id, seq);
    CREATE INDEX entries_hash  ON entries (history_id, hash);
    CREATE INDEX entries_path  ON entries (path) WHERE path IS NOT NULL;
    ",
    // v3: ignore-trailing now defaults to off. Hashes of text stored under
    // the old default ignore trailing whitespace; flag them for recomputing,
    // which needs BLAKE3 and so happens in Rust (Store::open).
    "
    INSERT OR REPLACE INTO meta (key, value) VALUES ('state.rehash-pending', '1');
    ",
];

/// Open (creating if needed) and migrate the database at `path`.
pub fn open(path: &Path) -> Result<Connection> {
    let conn = Connection::open(path)
        .with_context(|| format!("cannot open database {}", path.display()))?;
    retry_while_locked(|| init(&conn))?;
    Ok(conn)
}

/// Open a private in-memory database, used by tests.
pub fn open_in_memory() -> Result<Connection> {
    let conn = Connection::open_in_memory()?;
    init(&conn)?;
    Ok(conn)
}

/// Configure the connection, set up a new database and run migrations.
fn init(conn: &Connection) -> Result<()> {
    conn.busy_timeout(BUSY_TIMEOUT)?;
    conn.execute_batch("PRAGMA foreign_keys = ON; PRAGMA synchronous = NORMAL;")?;
    // Switching the journal mode needs an exclusive lock, so do it only once,
    // on a new database; WAL is persistent. auto_vacuum only takes effect
    // before the first table exists, so it is set at the same time.
    let mode: String = conn.query_row("PRAGMA journal_mode", [], |r| r.get(0))?;
    if !mode.eq_ignore_ascii_case("wal") {
        conn.execute_batch("PRAGMA auto_vacuum = INCREMENTAL;")?;
        // WAL lets the CLI read while the daemon writes. In-memory test
        // databases cannot use it.
        if !mode.eq_ignore_ascii_case("memory") {
            conn.query_row("PRAGMA journal_mode = WAL", [], |_| Ok(()))?;
        }
    }
    migrate(conn)
}

/// Retry `f` for a few seconds while another process holds a lock SQLite
/// does not wait for by itself (such as during the switch to WAL).
fn retry_while_locked<T>(mut f: impl FnMut() -> Result<T>) -> Result<T> {
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        match f() {
            Err(e) if is_locked(&e) && std::time::Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(20));
            }
            other => return other,
        }
    }
}

fn is_locked(e: &anyhow::Error) -> bool {
    e.chain().any(|c| {
        matches!(
            c.downcast_ref::<rusqlite::Error>()
                .and_then(|e| e.sqlite_error_code()),
            Some(rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked)
        )
    })
}

fn version(conn: &Connection) -> Result<usize> {
    Ok(conn.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0))? as usize)
}

/// Refuse a database written by a newer saklasak, whose schema this binary
/// may misread or damage.
fn check_not_newer(current: usize) -> Result<()> {
    if current > MIGRATIONS.len() {
        anyhow::bail!(
            "database schema v{current} is newer than this saklasak supports (v{}); \
             upgrade saklasak",
            MIGRATIONS.len()
        );
    }
    Ok(())
}

fn migrate(conn: &Connection) -> Result<()> {
    let current = version(conn)?;
    check_not_newer(current)?;
    if current == MIGRATIONS.len() {
        return Ok(());
    }
    conn.execute_batch("BEGIN IMMEDIATE")?;
    let result = (|| {
        // Re-read under the write lock: another process may have migrated.
        let current = version(conn)?;
        check_not_newer(current)?;
        for (i, sql) in MIGRATIONS.iter().enumerate().skip(current) {
            conn.execute_batch(sql)
                .with_context(|| format!("migration to v{}", i + 1))?;
        }
        conn.pragma_update(None, "user_version", MIGRATIONS.len() as i64)?;
        Ok(())
    })();
    match result {
        Ok(()) => conn.execute_batch("COMMIT")?,
        Err(_) => conn.execute_batch("ROLLBACK")?,
    }
    result
}

/// Free pages that start [`maybe_incremental_vacuum`]: 1 MiB.
const VACUUM_THRESHOLD_PAGES: i64 = 256;
/// Free pages [`maybe_incremental_vacuum`] reclaims at most in one pass:
/// 8 MiB, tens of milliseconds.
const VACUUM_PAGES_PER_PASS: i64 = 2048;

/// Reclaim free pages once enough have accumulated, and shrink the WAL.
///
/// The database uses `auto_vacuum = INCREMENTAL`, so this is cheap and never
/// rewrites the whole file the way `VACUUM` does. The daemon runs it on its
/// only thread, so it never holds it for long: a pass reclaims at most
/// [`VACUUM_PAGES_PER_PASS`] pages, leaving the rest of a large cleanup to
/// the passes after the next captures, and it never waits for another
/// connection: while one holds a lock it is skipped, and tried again after
/// the next capture.
pub fn maybe_incremental_vacuum(conn: &Connection) -> Result<()> {
    let free: i64 = conn.query_row("PRAGMA freelist_count", [], |r| r.get(0))?;
    if free < VACUUM_THRESHOLD_PAGES {
        return Ok(());
    }
    conn.busy_timeout(Duration::ZERO)?;
    let result = (|| {
        // Each step frees one page and returns an empty row; a single step
        // (as `execute_batch` takes) would free just one.
        let mut stmt = conn.prepare(&format!(
            "PRAGMA incremental_vacuum({VACUUM_PAGES_PER_PASS})"
        ))?;
        let mut rows = stmt.query([])?;
        while rows.next()?.is_some() {}
        // Without a busy handler, a checkpoint that would wait for readers
        // does what it can instead, as PASSIVE does.
        conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))
    })();
    conn.busy_timeout(BUSY_TIMEOUT)?;
    match result {
        Err(rusqlite::Error::SqliteFailure(e, _))
            if matches!(e.code, ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked) =>
        {
            Ok(())
        }
        other => Ok(other?),
    }
}

/// Rebuild the whole database file (`saklasak compact`). Returns whether
/// the files shrank too: the rebuild goes to the write-ahead log first, and
/// moving it into the database file waits for other connections' reads.
/// When one still reads after the busy timeout, they shrink only at a later
/// checkpoint that finds no reader, such as another compact.
pub fn vacuum(conn: &Connection) -> Result<bool> {
    conn.execute_batch("VACUUM;")?;
    // The first column is 1 when readers kept the checkpoint from finishing.
    let busy: i64 = conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| r.get(0))?;
    Ok(busy == 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A table of `rows` blobs of 8000 bytes deleted again: about two free
    /// pages each.
    fn free_pages_of(conn: &Connection, rows: u32) {
        conn.execute_batch(&format!(
            "CREATE TABLE IF NOT EXISTS filler (data BLOB);
             WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < {rows})
             INSERT INTO filler SELECT randomblob(8000) FROM n;
             DELETE FROM filler;"
        ))
        .unwrap();
    }

    /// About 400 free pages: more than the threshold, less than a pass.
    fn free_some_pages(conn: &Connection) {
        free_pages_of(conn, 200);
    }

    fn free_pages(conn: &Connection) -> i64 {
        conn.query_row("PRAGMA freelist_count", [], |r| r.get(0))
            .unwrap()
    }

    /// `PRAGMA incremental_vacuum` frees one page per step: all of them are
    /// reclaimed, not just the first.
    #[test]
    fn incremental_vacuum_frees_every_free_page() {
        let conn = open_in_memory().unwrap();
        free_some_pages(&conn);
        assert!(free_pages(&conn) >= VACUUM_THRESHOLD_PAGES);
        maybe_incremental_vacuum(&conn).unwrap();
        assert_eq!(free_pages(&conn), 0);
    }

    /// A large cleanup is reclaimed over several passes, none longer than
    /// one of [`VACUUM_PAGES_PER_PASS`] pages.
    #[test]
    fn incremental_vacuum_reclaims_a_pass_at_a_time() {
        let conn = open_in_memory().unwrap();
        free_pages_of(&conn, 1500);
        let mut free = free_pages(&conn);
        assert!(
            free > VACUUM_PAGES_PER_PASS + VACUUM_THRESHOLD_PAGES,
            "{free}"
        );
        maybe_incremental_vacuum(&conn).unwrap();
        assert_eq!(free_pages(&conn), free - VACUUM_PAGES_PER_PASS);
        free -= VACUUM_PAGES_PER_PASS;
        maybe_incremental_vacuum(&conn).unwrap();
        assert_eq!(free_pages(&conn), (free - VACUUM_PAGES_PER_PASS).max(0));
    }

    /// Maintenance runs on the daemon's only thread: it must not wait for
    /// another connection, reading or writing.
    #[test]
    fn maintenance_does_not_wait_for_other_connections() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("test.db");
        let conn = open(&path).unwrap();
        let other = open(&path).unwrap();
        let quick = |what: &str| {
            let start = std::time::Instant::now();
            maybe_incremental_vacuum(&conn).unwrap();
            let took = start.elapsed();
            assert!(took < Duration::from_secs(1), "{what}: took {took:?}");
        };

        // A reader: the pages are freed; the checkpoint does what it can.
        free_some_pages(&conn);
        other
            .execute_batch("BEGIN; SELECT count(*) FROM meta;")
            .unwrap();
        quick("with a reader");
        assert_eq!(free_pages(&conn), 0);
        other.execute_batch("COMMIT").unwrap();

        // A writer: skipped, and left for the next time.
        free_some_pages(&conn);
        let before = free_pages(&conn);
        other.execute_batch("BEGIN IMMEDIATE").unwrap();
        quick("with a writer");
        assert_eq!(free_pages(&conn), before);
        other.execute_batch("COMMIT").unwrap();
        maybe_incremental_vacuum(&conn).unwrap();
        assert_eq!(free_pages(&conn), 0);
    }

    /// Another connection's read keeps compact from shrinking the files,
    /// which it reports rather than passing over.
    #[test]
    fn vacuum_reports_a_checkpoint_kept_from_finishing() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("test.db");
        let conn = open(&path).unwrap();
        conn.busy_timeout(Duration::from_millis(100)).unwrap();
        let other = open(&path).unwrap();
        free_some_pages(&conn);
        assert!(vacuum(&conn).unwrap());

        free_some_pages(&conn);
        other
            .execute_batch("BEGIN; SELECT count(*) FROM meta;")
            .unwrap();
        assert!(!vacuum(&conn).unwrap(), "reported the files shrunk");
        other.execute_batch("COMMIT").unwrap();
        assert!(vacuum(&conn).unwrap());
    }

    #[test]
    fn preview_length_matches_migration() {
        assert!(MIGRATIONS[1].contains(&format!("substr(text, 1, {PREVIEW_CHARS})")));
    }

    #[test]
    fn rehash_key_matches_migration() {
        assert!(MIGRATIONS[2].contains(&format!("'{}'", crate::settings::REHASH_PENDING)));
    }

    /// Upgrading a v1 database keeps rows, IDs and the ID counter, adds
    /// previews and puts the text column last.
    #[test]
    fn migrates_v1_to_v2() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(MIGRATIONS[0]).unwrap();
        conn.pragma_update(None, "user_version", 1).unwrap();
        let long = "é".repeat(2000);
        conn.execute_batch(&format!(
            "INSERT INTO entries (history_id, kind, mime, text, hash, size, created, seq)
             VALUES (1, 0, 'text/plain', 'short', x'00', 5, 0, 1),
                    (1, 0, 'text/plain', '{long}', x'01', 4000, 0, 2),
                    (1, 0, 'text/plain', 'deleted', x'02', 7, 0, 3);
             DELETE FROM entries WHERE id = 3;"
        ))
        .unwrap();

        migrate(&conn).unwrap();
        assert_eq!(version(&conn).unwrap(), MIGRATIONS.len());
        let rows: Vec<(i64, String, String)> = conn
            .prepare("SELECT id, preview, text FROM entries ORDER BY id")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(rows[0], (1, "short".into(), "short".into()));
        assert_eq!(rows[1].1.chars().count(), PREVIEW_CHARS as usize);
        assert_eq!(rows[1].2, long);
        let last: String = conn
            .query_row(
                "SELECT name FROM pragma_table_info('entries') ORDER BY cid DESC LIMIT 1",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(last, "text");
        // ID 3 was deleted before the upgrade and must not come back.
        conn.execute(
            "INSERT INTO entries (history_id, kind, mime, hash, size, created, seq)
             VALUES (1, 0, 'text/plain', x'03', 0, 0, 4)",
            [],
        )
        .unwrap();
        assert_eq!(conn.last_insert_rowid(), 4);
    }

    #[test]
    fn migrates_and_creates_default_history() {
        let conn = open_in_memory().unwrap();
        assert_eq!(version(&conn).unwrap(), MIGRATIONS.len());
        let name: String = conn
            .query_row("SELECT name FROM histories", [], |r| r.get(0))
            .unwrap();
        assert_eq!(name, "default");
        // Running again is a no-op.
        migrate(&conn).unwrap();
    }

    #[test]
    fn refuses_a_newer_schema() {
        let conn = open_in_memory().unwrap();
        conn.pragma_update(None, "user_version", MIGRATIONS.len() as i64 + 1)
            .unwrap();
        let err = migrate(&conn).unwrap_err().to_string();
        assert!(err.contains("newer than this saklasak supports"), "{err}");
    }
}
