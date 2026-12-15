//! SQLite connection setup and schema migrations.
//!
//! The schema version is kept in `PRAGMA user_version`; each entry of
//! [`MIGRATIONS`] upgrades the database by one version. Migrations run inside
//! an immediate transaction so a daemon and a CLI starting at the same moment
//! cannot both apply them.

use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result};
use rusqlite::Connection;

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
    conn.busy_timeout(Duration::from_secs(5))?;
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

fn migrate(conn: &Connection) -> Result<()> {
    if version(conn)? >= MIGRATIONS.len() {
        return Ok(());
    }
    conn.execute_batch("BEGIN IMMEDIATE")?;
    let result = (|| {
        // Re-read under the write lock: another process may have migrated.
        let current = version(conn)?;
        if current > MIGRATIONS.len() {
            anyhow::bail!("database schema v{current} is newer than this saklasak supports");
        }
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

/// Reclaim free pages a few at a time if enough have accumulated.
///
/// The database uses `auto_vacuum = INCREMENTAL`, so this is cheap and never
/// rewrites the whole file the way `VACUUM` does.
pub fn maybe_incremental_vacuum(conn: &Connection) -> Result<()> {
    const THRESHOLD_PAGES: i64 = 256;
    let free: i64 = conn.query_row("PRAGMA freelist_count", [], |r| r.get(0))?;
    if free >= THRESHOLD_PAGES {
        conn.execute_batch("PRAGMA incremental_vacuum;")?;
        conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))?;
    }
    Ok(())
}

/// Rebuild the whole database file (`saklasak compact`).
pub fn vacuum(conn: &Connection) -> Result<()> {
    conn.execute_batch("VACUUM;")?;
    conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
