//! History storage: every read and write of entries and histories.
//!
//! [`Store`] wraps the SQLite connection and the image directory. It knows
//! nothing about clipboards or the daemon; callers decide when to publish.
//!
//! Ordering: each entry has a `seq` value, unique within its history, and the
//! newest entry has the largest. Moving an entry to the top only assigns it a
//! new `seq`, so its ID never changes.

use std::collections::HashSet;
use std::str::FromStr;

use anyhow::{Context, Result, anyhow, bail};
use rusqlite::types::ValueRef;
use rusqlite::{Connection, OptionalExtension, Row, params};

use crate::db::PREVIEW_CHARS;
use crate::format::now;
use crate::images::{self, ImageStore};
use crate::model::{Clip, EntryInfo, Kind, TEXT_MIME};
use crate::paths::Paths;
use crate::settings::{self, Settings};

/// Name of the history that always exists and cannot be renamed or deleted.
pub const DEFAULT_HISTORY: &str = "default";

/// A named history.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct History {
    pub id: i64,
    pub name: String,
}

/// How the user refers to an entry on the command line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntryRef {
    /// A numeric entry ID.
    Id(i64),
    /// A position in the active history: `#0` or `@0` is the newest.
    Position(u64),
}

impl FromStr for EntryRef {
    type Err = anyhow::Error;

    fn from_str(s: &str) -> Result<Self> {
        let bad = || anyhow!("invalid entry '{s}': expected an ID or a position like '#0' or @0");
        if let Some(pos) = s.strip_prefix('#').or_else(|| s.strip_prefix('@')) {
            return pos.parse().map(EntryRef::Position).map_err(|_| bad());
        }
        match s.parse::<i64>() {
            Ok(id) if id > 0 => Ok(EntryRef::Id(id)),
            _ => Err(bad()),
        }
    }
}

/// Why content was not stored.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rejected {
    /// Empty or whitespace-only text.
    Blank,
    /// Larger than the `max-entry-size` setting.
    TooLarge,
    /// An image while `images-support` is off.
    ImagesDisabled,
}

impl std::fmt::Display for Rejected {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Rejected::Blank => "text is empty or whitespace only",
            Rejected::TooLarge => "content is larger than max-entry-size",
            Rejected::ImagesDisabled => "image support is off (see images-support)",
        })
    }
}

impl std::error::Error for Rejected {}

/// Apply the settings to new content before it is stored.
///
/// Blank text is always rejected. With `ignore-trailing` on, trailing
/// whitespace is stripped unless `preserve_trailing` is set (used by
/// `replace`, which keeps the text exactly as given).
pub fn prepare(clip: Clip, s: &Settings, preserve_trailing: bool) -> Result<Clip, Rejected> {
    match &clip {
        Clip::Text(t) if t.trim().is_empty() => return Err(Rejected::Blank),
        Clip::Image { .. } if !s.images => return Err(Rejected::ImagesDisabled),
        _ => {}
    }
    // The size as given counts, trailing whitespace included: the daemon
    // and the CLI stop reading content at the limit, before any is stripped.
    if s.max_entry_size.is_some_and(|max| clip.size() as u64 > max) {
        return Err(Rejected::TooLarge);
    }
    Ok(match clip {
        Clip::Text(mut t) if s.ignore_trailing && !preserve_trailing => {
            t.truncate(t.trim_end().len());
            Clip::Text(t)
        }
        other => other,
    })
}

/// Result of storing content.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Stored {
    pub id: i64,
    /// True when an existing entry matched and was moved to the top.
    pub duplicate: bool,
}

/// Filters for [`Store::list`].
#[derive(Debug, Clone, Default)]
pub struct ListQuery {
    /// Only favourites.
    pub favourites: bool,
    /// Only image entries.
    pub images: bool,
    /// Characters of text to fetch; `None` fetches the full text.
    pub preview_chars: Option<u64>,
    /// Only text entries containing this substring.
    pub contains: Option<String>,
    /// Compare `contains` case-insensitively.
    pub ignore_case: bool,
}

/// 128-bit content hash used for duplicate detection.
fn content_hash(clip: &Clip, ignore_trailing: bool) -> [u8; 16] {
    let mut h = blake3::Hasher::new();
    match clip {
        Clip::Text(t) => {
            let t = if ignore_trailing {
                t.trim_end()
            } else {
                t.as_str()
            };
            h.update(b"t").update(t.as_bytes())
        }
        Clip::Image { data, .. } => h.update(b"i").update(data),
    };
    h.finalize().as_bytes()[..16].try_into().unwrap()
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Values of the content columns of a row.
struct Columns<'a> {
    kind: Kind,
    text: Option<&'a str>,
    path: Option<String>,
    dims: Option<(u32, u32)>,
}

/// Columns read by [`entry_from_row`]; `?` placeholders are filled by callers.
const ENTRY_COLUMNS: &str = "id, kind, mime, size, width, height, favourite, created";

/// The letters that lowercasing leaves different from Unicode case folding,
/// with what they fold to: every one-to-one difference but Cherokee's (µ
/// and the Greek symbol forms such as ϕ, final ς, long ſ...), and the
/// expansions of ß and of the Latin ligatures, common in text copied from
/// PDFs. Plus Turkish: dotless ı is i, as the lowercase of I is.
fn fold_char(c: char) -> Option<&'static str> {
    Some(match c {
        'µ' => "μ",
        'ß' => "ss",
        'ı' => "i",
        'ſ' => "s",
        // Iota subscript and prosgegrammeni: look-alikes, so escaped.
        '\u{345}' | '\u{1fbe}' => "ι",
        'ς' => "σ",
        'ϐ' => "β",
        'ϑ' => "θ",
        'ϕ' => "φ",
        'ϖ' => "π",
        'ϰ' => "κ",
        'ϱ' => "ρ",
        'ϵ' => "ε",
        'ᲀ' => "в",
        'ᲁ' => "д",
        'ᲂ' => "о",
        'ᲃ' => "с",
        'ᲄ' | 'ᲅ' => "т",
        'ᲆ' => "ъ",
        'ᲇ' => "ѣ",
        'ᲈ' => "ꙋ",
        'ẛ' => "ṡ",
        'ﬀ' => "ff",
        'ﬁ' => "fi",
        'ﬂ' => "fl",
        'ﬃ' => "ffi",
        'ﬄ' => "ffl",
        'ﬅ' | 'ﬆ' => "st",
        _ => return None,
    })
}

/// Whether a character starting with UTF-8 byte `b` may be one that
/// [`fold_case`] changes: a letter [`fold_char`] knows, or U+0307.
fn may_fold(b: u8) -> bool {
    matches!(b, 0xC2..=0xC5 | 0xCC | 0xCD | 0xCF | 0xE1 | 0xEF)
}

/// `t` for a case-insensitive comparison: lowercased, then folded with
/// [`fold_char`], and without the dot İ lowercases to after its i (so
/// İSTANBUL matches istanbul). Lenient, as a search may be. Text holding
/// none of those letters is returned as lowercased; the scan decodes only
/// characters that [`may_fold`], and copies what lies between in one go.
fn fold_case(t: &str) -> String {
    let lower = t.to_lowercase();
    if lower.is_ascii() {
        return lower;
    }
    let bytes = lower.as_bytes();
    let mut out = String::new();
    // `lower` up to here is in `out`, changed where needed.
    let mut done = 0;
    let mut i = 0;
    while i < bytes.len() {
        if !may_fold(bytes[i]) {
            i += 1;
            continue;
        }
        let c = lower[i..].chars().next().unwrap();
        let folded = match fold_char(c) {
            Some(f) => Some(f),
            None if c == '\u{307}' && lower[..i].ends_with('i') => Some(""),
            None => None,
        };
        if let Some(f) = folded {
            if done == 0 {
                out.reserve(lower.len());
            }
            out.push_str(&lower[done..i]);
            out.push_str(f);
            done = i + c.len_utf8();
        }
        i += c.len_utf8();
    }
    if done == 0 {
        return lower;
    }
    out.push_str(&lower[done..]);
    out
}

/// The first `n` characters of `t`.
fn first_chars(t: &str, n: u64) -> &str {
    match usize::try_from(n)
        .ok()
        .and_then(|n| t.char_indices().nth(n))
    {
        Some((cut, _)) => &t[..cut],
        None => t,
    }
}

/// The stored preview of `text`. It is cut here rather than with SQLite's
/// substr(), which stops at the first NUL character.
fn stored_preview(text: &str) -> &str {
    first_chars(text, PREVIEW_CHARS)
}

/// Text from column `i`, at most `max_chars` characters of it. A BLOB is a
/// byte prefix of the text and may end inside a character, which is dropped.
fn text_prefix(r: &Row, i: usize, max_chars: Option<u64>) -> rusqlite::Result<Option<String>> {
    let bytes = match r.get_ref(i)? {
        ValueRef::Null => return Ok(None),
        ValueRef::Text(b) | ValueRef::Blob(b) => b,
        _ => {
            return Err(rusqlite::Error::InvalidColumnType(
                i,
                "text".into(),
                r.get_ref(i)?.data_type(),
            ));
        }
    };
    let text = match std::str::from_utf8(bytes) {
        Ok(t) => t,
        Err(e) if e.error_len().is_none() => {
            std::str::from_utf8(&bytes[..e.valid_up_to()]).unwrap()
        }
        Err(e) => return Err(rusqlite::Error::Utf8Error(i, e)),
    };
    Ok(Some(
        match max_chars {
            Some(n) => first_chars(text, n),
            None => text,
        }
        .to_owned(),
    ))
}

fn entry_from_row(r: &Row, position: u64, text: Option<String>) -> rusqlite::Result<EntryInfo> {
    let dims = match (r.get::<_, Option<u32>>(4)?, r.get::<_, Option<u32>>(5)?) {
        (Some(w), Some(h)) => Some((w, h)),
        _ => None,
    };
    Ok(EntryInfo {
        id: r.get(0)?,
        position,
        kind: Kind::from_i64(r.get(1)?),
        mime: r.get(2)?,
        size: r.get::<_, i64>(3)? as u64,
        dims,
        favourite: r.get(6)?,
        created: r.get(7)?,
        text,
    })
}

/// Validate a history name.
pub fn check_history_name(name: &str) -> Result<()> {
    if name.trim().is_empty() {
        bail!("history name cannot be empty");
    }
    if name.starts_with('-') || name.chars().any(|c| c.is_control() || c == '/') {
        bail!("invalid history name '{name}': no leading '-', '/' or control characters");
    }
    if name.chars().count() > 64 {
        bail!("history name is longer than 64 characters");
    }
    Ok(())
}

/// The clipboard history database and image directory.
pub struct Store {
    pub conn: Connection,
    pub images: ImageStore,
}

impl Store {
    /// Open the store at the configured paths.
    pub fn open(paths: &Paths) -> Result<Self> {
        let store = Self {
            conn: crate::db::open(&paths.database)?,
            images: ImageStore::new(&paths.images),
        };
        store.finish_migration()?;
        Ok(store)
    }

    /// Finish what a schema migration could not do in SQL.
    fn finish_migration(&self) -> Result<()> {
        if settings::get_raw(&self.conn, settings::REHASH_PENDING)?.is_some() {
            self.rehash_text()?;
        }
        Ok(())
    }

    /// An in-memory database with images in `images_dir`; for tests.
    pub fn open_in_memory(images_dir: &std::path::Path) -> Result<Self> {
        let store = Self {
            conn: crate::db::open_in_memory()?,
            images: ImageStore::new(images_dir),
        };
        store.finish_migration()?;
        Ok(store)
    }

    /// Start a write transaction. `BEGIN IMMEDIATE` takes the write lock up
    /// front, waiting for other writers; a deferred transaction would fail
    /// with SQLITE_BUSY when upgrading from read to write in WAL mode.
    fn write_tx(&self) -> Result<rusqlite::Transaction<'_>> {
        Ok(rusqlite::Transaction::new_unchecked(
            &self.conn,
            rusqlite::TransactionBehavior::Immediate,
        )?)
    }

    pub fn settings(&self) -> Result<Settings> {
        Settings::load(&self.conn)
    }

    // ----- Histories -----

    pub fn history_by_name(&self, name: &str) -> Result<Option<History>> {
        Ok(self
            .conn
            .query_row(
                "SELECT id, name FROM histories WHERE name = ?1",
                [name],
                |r| {
                    Ok(History {
                        id: r.get(0)?,
                        name: r.get(1)?,
                    })
                },
            )
            .optional()?)
    }

    /// Look up a history, failing if it does not exist.
    pub fn history(&self, name: &str) -> Result<History> {
        self.history_by_name(name)?
            .ok_or_else(|| anyhow!("no history named '{name}'"))
    }

    /// The active history; falls back to the default history if the stored
    /// one no longer exists.
    pub fn active_history(&self) -> Result<History> {
        let id: Option<i64> =
            settings::get_raw(&self.conn, settings::ACTIVE_HISTORY)?.and_then(|v| v.parse().ok());
        if let Some(id) = id {
            let found = self
                .conn
                .query_row("SELECT id, name FROM histories WHERE id = ?1", [id], |r| {
                    Ok(History {
                        id: r.get(0)?,
                        name: r.get(1)?,
                    })
                })
                .optional()?;
            if let Some(h) = found {
                return Ok(h);
            }
        }
        self.history(DEFAULT_HISTORY)
    }

    pub fn set_active_history(&self, h: &History) -> Result<()> {
        settings::set_raw(&self.conn, settings::ACTIVE_HISTORY, &h.id.to_string())
    }

    pub fn create_history(&self, name: &str) -> Result<History> {
        check_history_name(name)?;
        if self.history_by_name(name)?.is_some() {
            bail!("history '{name}' already exists");
        }
        self.conn
            .execute("INSERT INTO histories (name) VALUES (?1)", [name])?;
        Ok(History {
            id: self.conn.last_insert_rowid(),
            name: name.to_string(),
        })
    }

    /// Return the history named `name`, creating it if needed.
    pub fn ensure_history(&self, name: &str) -> Result<History> {
        let tx = self.write_tx()?;
        let h = match self.history_by_name(name)? {
            Some(h) => h,
            None => self.create_history(name)?,
        };
        tx.commit()?;
        Ok(h)
    }

    /// All histories, sorted by name.
    pub fn list_histories(&self) -> Result<Vec<History>> {
        let mut stmt = self
            .conn
            .prepare("SELECT id, name FROM histories ORDER BY name")?;
        let rows = stmt.query_map([], |r| {
            Ok(History {
                id: r.get(0)?,
                name: r.get(1)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// All histories, sorted by name, each with its number of entries,
    /// favourites included. Counted in the same query, so the counts and
    /// the names agree.
    pub fn list_histories_counted(&self) -> Result<Vec<(History, u64)>> {
        let mut stmt = self.conn.prepare(
            "SELECT h.id, h.name, count(e.id) FROM histories h
             LEFT JOIN entries e ON e.history_id = h.id
             GROUP BY h.id ORDER BY h.name",
        )?;
        let rows = stmt.query_map([], |r| {
            let h = History {
                id: r.get(0)?,
                name: r.get(1)?,
            };
            Ok((h, r.get::<_, i64>(2)? as u64))
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn rename_history(&self, src: &History, dest: &str) -> Result<()> {
        if src.name == DEFAULT_HISTORY {
            bail!("the default history cannot be renamed");
        }
        check_history_name(dest)?;
        // Checked under the write lock, so the name cannot be taken, nor the
        // history deleted, between the check and the rename.
        let tx = self.write_tx()?;
        if self.history_by_name(dest)?.is_some() {
            bail!("history '{dest}' already exists");
        }
        let renamed = tx.execute(
            "UPDATE histories SET name = ?1 WHERE id = ?2",
            params![dest, src.id],
        )?;
        if renamed == 0 {
            bail!("no history named '{}'", src.name);
        }
        tx.commit()?;
        Ok(())
    }

    /// Delete a history and its entries. Refuses the default history, and a
    /// history with favourites unless `force` is set. If `h` is the active
    /// history, the default one becomes active; returns whether it did.
    pub fn delete_history(&self, h: &History, force: bool) -> Result<bool> {
        if h.name == DEFAULT_HISTORY {
            bail!("the default history cannot be deleted");
        }
        // Checked under the write lock, so no favourite can be added between
        // the check and the deletion.
        let tx = self.write_tx()?;
        if !force && self.favourite_count(h)? > 0 {
            bail!(
                "history '{}' has favourites; use --force to delete it anyway",
                h.name
            );
        }
        // Decided under the lock too, and before the deletion, after which
        // active_history no longer finds `h`: a switch made while this
        // waited is neither undone nor left pointing at a deleted history.
        let was_active = self.active_history()?.id == h.id;
        if was_active {
            self.set_active_history(&self.history(DEFAULT_HISTORY)?)?;
        }
        let paths = self.delete_where("history_id = ?1", params![h.id])?;
        tx.execute("DELETE FROM histories WHERE id = ?1", [h.id])?;
        tx.commit()?;
        self.release_images(&paths);
        Ok(was_active)
    }

    /// Copy every entry of `src` into a new history `dest`.
    pub fn copy_history(&self, src: &History, dest: &str, skip_images: bool) -> Result<History> {
        let tx = self.write_tx()?;
        // A source deleted while this waited for the lock would copy as an
        // empty history.
        let exists: bool = tx.query_row(
            "SELECT EXISTS (SELECT 1 FROM histories WHERE id = ?1)",
            [src.id],
            |r| r.get(0),
        )?;
        if !exists {
            bail!("no history named '{}'", src.name);
        }
        let new = self.create_history(dest)?;
        // seq values are only compared within a history, so copying them
        // keeps the order.
        tx.execute(
            "INSERT INTO entries (history_id, kind, mime, preview, text, path, hash, size,
                                  width, height, favourite, created, seq)
             SELECT ?1, kind, mime, preview, text, path, hash, size, width, height,
                    favourite, created, seq
             FROM entries WHERE history_id = ?2 AND (?3 = 0 OR kind = 0)
             ORDER BY seq",
            params![new.id, src.id, skip_images],
        )?;
        tx.commit()?;
        Ok(new)
    }

    /// Delete the entries of a history; favourites only with `force`.
    /// Returns the number of entries deleted.
    pub fn empty_history(&self, h: &History, force: bool) -> Result<usize> {
        let paths = self.delete_where(
            "history_id = ?1 AND (?2 OR favourite = 0)",
            params![h.id, force],
        )?;
        self.release_images(&paths);
        Ok(paths.len())
    }

    // ----- Entries -----

    fn next_seq(&self, history: i64) -> Result<i64> {
        Ok(self.conn.query_row(
            "SELECT coalesce(max(seq), 0) + 1 FROM entries WHERE history_id = ?1",
            [history],
            |r| r.get(0),
        )?)
    }

    /// Store prepared content (see [`prepare`]) at the top of `h`.
    ///
    /// If an entry with the same content exists, it is moved to the top
    /// instead; for text its stored bytes are replaced by the new ones, so the
    /// history reflects exactly what was copied last. Ordinary entries beyond
    /// `history-limit` are pruned.
    pub fn add(&self, h: &History, clip: &Clip) -> Result<Stored> {
        let tx = self.write_tx()?;
        // Read under the write lock, as rehash_text does: settings read
        // before it could change while waiting for it, and the hash would
        // follow the old ignore-trailing value.
        let s = self.settings()?;
        let hash = content_hash(clip, s.ignore_trailing);
        let seq = self.next_seq(h.id)?;
        let existing: Option<(i64, Option<String>)> = tx
            .query_row(
                "SELECT id, path FROM entries WHERE history_id = ?1 AND hash = ?2
                 ORDER BY seq DESC LIMIT 1",
                params![h.id, hash],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;

        let stored = if let Some((id, path)) = existing {
            match clip {
                Clip::Text(t) => tx.execute(
                    "UPDATE entries SET text = ?1, preview = ?5,
                                size = ?2, seq = ?3 WHERE id = ?4",
                    params![t, t.len() as i64, seq, id, stored_preview(t)],
                )?,
                Clip::Image { data, .. } => {
                    // Put back a file gone missing, deleted by hand for
                    // example, rather than keep an entry that cannot be read.
                    // Nothing is written when it is there.
                    if let Some(path) = &path {
                        self.images.save(path, data)?;
                    }
                    tx.execute(
                        "UPDATE entries SET seq = ?1 WHERE id = ?2",
                        params![seq, id],
                    )?
                }
            };
            Stored {
                id,
                duplicate: true,
            }
        } else {
            self.insert(h.id, clip, &hash, seq)?;
            Stored {
                id: tx.last_insert_rowid(),
                duplicate: false,
            }
        };
        let pruned = self.prune(h, s.history_limit)?;
        tx.commit()?;
        self.release_images(&pruned);
        Ok(stored)
    }

    /// Column values for `clip`. Image bytes are written to disk here, before
    /// any row refers to them, so a row never points at a missing file.
    /// Callers must hold the write lock (see [`Store::release_images`]).
    fn columns<'a>(&self, clip: &'a Clip, hash: &[u8; 16]) -> Result<Columns<'a>> {
        Ok(match clip {
            Clip::Text(t) => Columns {
                kind: Kind::Text,
                text: Some(t),
                path: None,
                dims: None,
            },
            Clip::Image { mime, data } => {
                let name = format!("{}.{}", hex(hash), images::extension(mime));
                self.images.save(&name, data)?;
                let dims = images::inspect(data).map(|i| (i.width, i.height));
                Columns {
                    kind: Kind::Image,
                    text: None,
                    path: Some(name),
                    dims,
                }
            }
        })
    }

    /// Insert a new row.
    fn insert(&self, history: i64, clip: &Clip, hash: &[u8; 16], seq: i64) -> Result<()> {
        let c = self.columns(clip, hash)?;
        self.conn.execute(
            "INSERT INTO entries (history_id, kind, mime, text, preview, path, hash, size,
                                      width, height, created, seq)
                 VALUES (?1, ?2, ?3, ?4, ?12, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
            params![
                history,
                c.kind as i64,
                clip.mime(),
                c.text,
                c.path,
                hash,
                clip.size() as i64,
                c.dims.map(|d| d.0),
                c.dims.map(|d| d.1),
                now(),
                seq,
                c.text.map(stored_preview),
            ],
        )?;
        Ok(())
    }

    /// Delete ordinary entries beyond `limit`; returns their image paths.
    fn prune(&self, h: &History, limit: u64) -> Result<Vec<Option<String>>> {
        self.delete_where(
            "id IN (SELECT id FROM entries WHERE history_id = ?1 AND favourite = 0
                    ORDER BY seq DESC LIMIT -1 OFFSET ?2)",
            params![h.id, limit as i64],
        )
    }

    /// Delete rows matching `cond`, returning their image paths.
    fn delete_where(&self, cond: &str, args: impl rusqlite::Params) -> Result<Vec<Option<String>>> {
        // Cached: delete runs it once per entry. Each condition is its own
        // statement, and the few in use all fit in the cache.
        let mut stmt = self
            .conn
            .prepare_cached(&format!("DELETE FROM entries WHERE {cond} RETURNING path"))?;
        let rows = stmt.query_map(args, |r| r.get(0))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Remove image files that no entry references any more.
    ///
    /// Runs under the write lock: image files are only written while it is
    /// held (see [`Store::columns`]), so another process cannot save a file
    /// and point a new row at it between the check and the removal.
    ///
    /// Called once the entries are deleted and committed, so a failure here
    /// is only a warning: the change stands, and the command goes on to
    /// refresh the clipboard. A file left behind is unused, and
    /// [`Store::cleanup_orphans`] removes it.
    fn release_images(&self, paths: &[Option<String>]) {
        // Each file once: histories sharing images, as backups do, pass the
        // same path once per history they were pruned from.
        let names: HashSet<&str> = paths.iter().flatten().map(String::as_str).collect();
        if names.is_empty() {
            return;
        }
        let mut left = false;
        let release = || -> Result<()> {
            let tx = self.write_tx()?;
            for name in names {
                // Reported and skipped, as in cleanup_orphans, so the other
                // files are still removed.
                if !self.image_used(name)?
                    && let Err(e) = self.images.remove(name)
                {
                    eprintln!("saklasak: cannot remove image file {name}: {e:#}");
                    left = true;
                }
            }
            tx.commit()?;
            Ok(())
        };
        if let Err(e) = release() {
            eprintln!("saklasak: cannot remove unused image files: {e:#}");
            left = true;
        }
        if left {
            eprintln!(
                "saklasak: unused image files are removed when the daemon next starts, \
                 or by saklasak compact"
            );
        }
    }

    fn image_used(&self, name: &str) -> Result<bool> {
        // Cached: release_images asks once per file.
        Ok(self
            .conn
            .prepare_cached("SELECT EXISTS (SELECT 1 FROM entries WHERE path = ?1)")?
            .query_row([name], |r| r.get(0))?)
    }

    /// Resolve an [`EntryRef`] to an entry ID in history `h`.
    pub fn resolve(&self, h: &History, r: EntryRef) -> Result<i64> {
        let found: Option<i64> = match r {
            EntryRef::Id(id) => self
                .conn
                .query_row(
                    "SELECT id FROM entries WHERE id = ?1 AND history_id = ?2",
                    params![id, h.id],
                    |r| r.get(0),
                )
                .optional()?,
            // SQLite takes a negative OFFSET as 0: a position past i64::MAX
            // would wrap to one and name the newest entry. No history has
            // that many entries anyway.
            EntryRef::Position(pos) => match i64::try_from(pos) {
                Ok(offset) => self
                    .conn
                    .query_row(
                        "SELECT id FROM entries WHERE history_id = ?1
                         ORDER BY seq DESC LIMIT 1 OFFSET ?2",
                        params![h.id, offset],
                        |r| r.get(0),
                    )
                    .optional()?,
                Err(_) => None,
            },
        };
        found.ok_or_else(|| match r {
            EntryRef::Id(id) => anyhow!("no entry with ID {id} in history '{}'", h.name),
            EntryRef::Position(p) => anyhow!("no entry at position #{p} in history '{}'", h.name),
        })
    }

    /// Metadata of one entry (without text).
    pub fn entry(&self, id: i64) -> Result<EntryInfo> {
        self.conn
            .query_row(
                &format!("SELECT {ENTRY_COLUMNS} FROM entries WHERE id = ?1"),
                [id],
                |r| entry_from_row(r, 0, None),
            )
            .optional()?
            .ok_or_else(|| anyhow!("no entry with ID {id}"))
    }

    /// The full content of an entry.
    pub fn content(&self, id: i64) -> Result<Clip> {
        let (kind, mime, text, path): (i64, String, Option<String>, Option<String>) = self
            .conn
            .query_row(
                "SELECT kind, mime, text, path FROM entries WHERE id = ?1",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()?
            .ok_or_else(|| anyhow!("no entry with ID {id}"))?;
        Ok(match Kind::from_i64(kind) {
            Kind::Text => Clip::Text(text.unwrap_or_default()),
            Kind::Image => {
                let path = path.context("image entry without a file")?;
                Clip::Image {
                    mime,
                    data: self.images.read(&path)?,
                }
            }
        })
    }

    /// The absolute path of the file holding an image entry. The file is
    /// shared by entries with the same image and deleted with the last of
    /// them, so callers must treat it as read-only.
    pub fn image_file(&self, id: i64) -> Result<std::path::PathBuf> {
        let name: Option<String> = self
            .conn
            .query_row("SELECT path FROM entries WHERE id = ?1", [id], |r| r.get(0))
            .optional()?
            .ok_or_else(|| anyhow!("no entry with ID {id}"))?;
        let name =
            name.ok_or_else(|| anyhow!("entry {id} is text; only image entries have a file"))?;
        let path = std::path::absolute(self.images.path(&name))?;
        // A file that cannot be checked is not called missing: compact,
        // suggested for broken entries, would not help.
        match path.try_exists() {
            Ok(true) => Ok(path),
            Ok(false) => bail!(
                "the image file of entry {id} is missing ({}); saklasak compact removes broken entries",
                path.display()
            ),
            Err(e) => Err(e).with_context(|| {
                format!(
                    "cannot check the image file of entry {id} ({})",
                    path.display()
                )
            }),
        }
    }

    /// The newest entry of `h`.
    pub fn top(&self, h: &History) -> Result<Option<i64>> {
        Ok(self
            .conn
            .query_row(
                "SELECT id FROM entries WHERE history_id = ?1 ORDER BY seq DESC LIMIT 1",
                [h.id],
                |r| r.get(0),
            )
            .optional()?)
    }

    pub fn count(&self, h: &History) -> Result<u64> {
        Ok(self.conn.query_row(
            "SELECT count(*) FROM entries WHERE history_id = ?1",
            [h.id],
            |r| r.get::<_, i64>(0),
        )? as u64)
    }

    fn favourite_count(&self, h: &History) -> Result<u64> {
        Ok(self.conn.query_row(
            "SELECT count(*) FROM entries WHERE history_id = ?1 AND favourite = 1",
            [h.id],
            |r| r.get::<_, i64>(0),
        )? as u64)
    }

    /// Entries of `h`, newest first, with positions in the full history.
    pub fn list(&self, h: &History, q: &ListQuery) -> Result<Vec<EntryInfo>> {
        // A preview of n characters ends in "…" when more follow. A CRLF
        // shows as one character, so 2n + 1 characters always tell.
        let want = q.preview_chars.map(|n| {
            n.saturating_mul(2)
                .saturating_add(1)
                .min(i64::MAX as u64 / 4)
        });
        // A search needs the full text; a plain listing fetches only `want`
        // characters, from the stored preview when it is long enough.
        let chars: i64 = match (&q.contains, want) {
            (None, Some(n)) => n as i64,
            _ => -1,
        };
        let sql = format!(
            // Neither the window subquery nor the result may hold a full
            // text: SQLite copies the subquery's columns into a temporary
            // table, and sorts the result rows for ORDER BY, so either would
            // hold every text in memory at once. A full text is looked up by
            // ID afterwards, one at a time.
            "SELECT {cols}, w.pos,
                    -- Prefixes are taken from the text as bytes, 4 per character,
                    -- and cut to characters by text_prefix(): SQLite's string
                    -- functions stop at the first NUL character.
                    CASE WHEN ?2 < 0 THEN NULL
                         -- No preview: written by an older daemon still running.
                         WHEN ?2 <= {PREVIEW_CHARS}
                              THEN coalesce(e.preview, substr(CAST(e.text AS BLOB), 1, ?2 * 4))
                         ELSE substr(CAST(e.text AS BLOB), 1, ?2 * 4) END
             FROM (SELECT id, row_number() OVER (ORDER BY seq DESC) - 1 AS pos,
                          favourite, kind
                   FROM entries WHERE history_id = ?1) w
             JOIN entries e ON e.id = w.id
             WHERE (?3 = 0 OR w.favourite = 1) AND (?4 = 0 OR w.kind = 0)
               AND (?5 = 0 OR w.kind = 1)
             ORDER BY w.pos",
            cols = ENTRY_COLUMNS
                .split(", ")
                .map(|c| format!("e.{c}"))
                .collect::<Vec<_>>()
                .join(", "),
        );
        let mut stmt = self.conn.prepare(&sql)?;
        let searching = q.contains.is_some();
        let mut full_text = (chars < 0)
            .then(|| self.conn.prepare("SELECT text FROM entries WHERE id = ?1"))
            .transpose()?;
        let rows = stmt.query_map(
            params![h.id, chars, q.favourites, searching, q.images],
            |r| {
                let text = text_prefix(r, 9, if searching { None } else { want })?;
                entry_from_row(r, r.get::<_, i64>(8)? as u64, text)
            },
        )?;

        let needle = q.contains.as_ref().map(|n| {
            if q.ignore_case {
                fold_case(n)
            } else {
                n.clone()
            }
        });
        let mut out = Vec::new();
        for row in rows {
            let mut e = row?;
            if let Some(stmt) = &mut full_text
                && e.kind == Kind::Text
            {
                e.text = stmt.query_row([e.id], |r| r.get(0))?;
            }
            if let Some(needle) = &needle {
                let text = e.text.as_deref().unwrap_or("");
                let hit = if q.ignore_case {
                    fold_case(text).contains(needle.as_str())
                } else {
                    text.contains(needle.as_str())
                };
                if !hit {
                    continue;
                }
                // Keep only what the preview needs, and free the rest:
                // truncating alone keeps the full text's allocation.
                if let (Some(t), Some(n)) = (e.text.as_mut(), want) {
                    let cut = first_chars(t, n).len();
                    if cut < t.len() {
                        t.truncate(cut);
                        t.shrink_to_fit();
                    }
                }
            }
            out.push(e);
        }
        Ok(out)
    }

    /// Move an entry to the top of its history.
    pub fn touch(&self, id: i64) -> Result<()> {
        // Under the write lock, so no entry stored meanwhile gets the same seq.
        let tx = self.write_tx()?;
        let history: i64 =
            tx.query_row("SELECT history_id FROM entries WHERE id = ?1", [id], |r| {
                r.get(0)
            })?;
        let seq = self.next_seq(history)?;
        tx.execute(
            "UPDATE entries SET seq = ?1 WHERE id = ?2",
            params![seq, id],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Mark or unmark entries by ID, all in one transaction.
    pub fn set_favourites(&self, ids: &[i64], favourite: bool) -> Result<()> {
        let tx = self.write_tx()?;
        let mut stmt = tx.prepare("UPDATE entries SET favourite = ?1 WHERE id = ?2")?;
        for id in ids {
            stmt.execute(params![favourite, id])?;
        }
        drop(stmt);
        tx.commit()?;
        Ok(())
    }

    /// Delete entries by ID, favourites included.
    pub fn delete(&self, ids: &[i64]) -> Result<()> {
        let tx = self.write_tx()?;
        let mut paths = Vec::new();
        for id in ids {
            paths.extend(self.delete_where("id = ?1", [id])?);
        }
        tx.commit()?;
        self.release_images(&paths);
        Ok(())
    }

    /// Replace the content of entry `id` (in history `h`) with prepared
    /// content. If another entry already holds that content, the replaced
    /// entry is deleted (passing on its favourite mark) and the match is moved
    /// to the top instead.
    ///
    /// Also returns whether the newest entry of `h` changed, so that the
    /// clipboard showing it needs refreshing: on a match, or when `id` was
    /// the newest. Decided under the write lock: an entry selected while this
    /// waited for it is the newest by the time it is replaced.
    pub fn replace(&self, h: &History, id: i64, clip: &Clip) -> Result<(Stored, bool)> {
        let tx = self.write_tx()?;
        let was_newest = self.top(h)? == Some(id);
        // Read under the write lock: see add.
        let s = self.settings()?;
        let hash = content_hash(clip, s.ignore_trailing);
        let other: Option<(i64, Option<String>)> = tx
            .query_row(
                "SELECT id, path FROM entries WHERE history_id = ?1 AND hash = ?2 AND id != ?3
                 ORDER BY seq DESC LIMIT 1",
                params![h.id, hash, id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let old_paths;
        let stored = if let Some((other, path)) = other {
            // Put back the match's file if it has gone missing, as add does,
            // before deleting the entry it replaces.
            if let (Clip::Image { data, .. }, Some(path)) = (clip, &path) {
                self.images.save(path, data)?;
            }
            let fav: bool =
                tx.query_row("SELECT favourite FROM entries WHERE id = ?1", [id], |r| {
                    r.get(0)
                })?;
            old_paths = self.delete_where("id = ?1", [id])?;
            let seq = self.next_seq(h.id)?;
            let text = match clip {
                Clip::Text(t) => Some(t.as_str()),
                _ => None,
            };
            tx.execute(
                "UPDATE entries SET seq = ?1, favourite = favourite OR ?2,
                            text = coalesce(?3, text),
                            preview = coalesce(?6, preview),
                            size = ?4 WHERE id = ?5",
                params![
                    seq,
                    fav,
                    text,
                    clip.size() as i64,
                    other,
                    text.map(stored_preview),
                ],
            )?;
            Stored {
                id: other,
                duplicate: true,
            }
        } else {
            // Rewrite the row in place, keeping its ID, position and mark.
            old_paths =
                vec![tx.query_row("SELECT path FROM entries WHERE id = ?1", [id], |r| r.get(0))?];
            let c = self.columns(clip, &hash)?;
            tx.execute(
                "UPDATE entries SET kind = ?1, mime = ?2, text = ?3,
                            preview = ?10, path = ?4, hash = ?5,
                            size = ?6, width = ?7, height = ?8 WHERE id = ?9",
                params![
                    c.kind as i64,
                    clip.mime(),
                    c.text,
                    c.path,
                    hash,
                    clip.size() as i64,
                    c.dims.map(|d| d.0),
                    c.dims.map(|d| d.1),
                    id,
                    c.text.map(stored_preview),
                ],
            )?;
            Stored {
                id,
                duplicate: false,
            }
        };
        tx.commit()?;
        self.release_images(&old_paths);
        Ok((stored, stored.duplicate || was_newest))
    }

    /// Copy entry `id` to the top of history `dest`; if `dest` already holds
    /// the same content, that entry is moved to the top instead.
    pub fn copy_entry(&self, id: i64, dest: &History) -> Result<Stored> {
        // Read under the write lock: see add. An entry deleted meanwhile is
        // not found, instead of copied as nothing.
        let tx = self.write_tx()?;
        let s = self.settings()?;
        let hash: Vec<u8> =
            tx.query_row("SELECT hash FROM entries WHERE id = ?1", [id], |r| r.get(0))?;
        let seq = self.next_seq(dest.id)?;
        let existing: Option<i64> = tx
            .query_row(
                "SELECT id FROM entries WHERE history_id = ?1 AND hash = ?2
                 ORDER BY seq DESC LIMIT 1",
                params![dest.id, hash],
                |r| r.get(0),
            )
            .optional()?;
        let stored = match existing {
            Some(found) => {
                tx.execute(
                    "UPDATE entries SET seq = ?1 WHERE id = ?2",
                    params![seq, found],
                )?;
                Stored {
                    id: found,
                    duplicate: true,
                }
            }
            None => {
                // The row copy shares the image file, if any.
                tx.execute(
                    "INSERT INTO entries (history_id, kind, mime, preview, text, path, hash,
                                          size, width, height, favourite, created, seq)
                     SELECT ?1, kind, mime, preview, text, path, hash, size, width, height,
                            favourite, created, ?2
                     FROM entries WHERE id = ?3",
                    params![dest.id, seq, id],
                )?;
                Stored {
                    id: tx.last_insert_rowid(),
                    duplicate: false,
                }
            }
        };
        let pruned = self.prune(dest, s.history_limit)?;
        tx.commit()?;
        self.release_images(&pruned);
        Ok(stored)
    }

    /// Set `history-limit` to `value` and prune every history to it, in one
    /// transaction, as with `ignore-trailing`: pruning with a limit read
    /// apart from it could follow a value another command has replaced
    /// since, deleting entries the limit now in place would keep.
    pub fn set_history_limit(&self, value: &str) -> Result<()> {
        let tx = self.write_tx()?;
        settings::set(&self.conn, settings::def("history-limit").unwrap(), value)?;
        let limit = self.settings()?.history_limit;
        let mut pruned = Vec::new();
        for h in self.list_histories()? {
            pruned.extend(self.prune(&h, limit)?);
        }
        tx.commit()?;
        self.release_images(&pruned);
        Ok(())
    }

    /// Set `ignore-trailing` to `value` and recompute text hashes for it, in
    /// one transaction: nobody sees the new value with the old hashes, and
    /// an interrupted change leaves neither. The value it already has needs
    /// no recomputing, which holds the write lock for a while in a large
    /// history, unless a recompute is still owed (see [`REHASH_PENDING`]).
    ///
    /// [`REHASH_PENDING`]: settings::REHASH_PENDING
    pub fn set_ignore_trailing(&self, value: &str) -> Result<()> {
        let def = settings::def("ignore-trailing").unwrap();
        let tx = self.write_tx()?;
        // Compared under the write lock, so another change cannot slip in.
        let current = if self.settings()?.ignore_trailing {
            "on"
        } else {
            "off"
        };
        let unchanged = settings::normalize(def, value)? == current
            && settings::get_raw(&self.conn, settings::REHASH_PENDING)?.is_none();
        settings::set(&self.conn, def, value)?;
        if !unchanged {
            self.rehash_locked()?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Recompute text hashes for the current `ignore-trailing` value, so
    /// duplicate checks follow it.
    pub fn rehash_text(&self) -> Result<()> {
        let tx = self.write_tx()?;
        self.rehash_locked()?;
        tx.commit()?;
        Ok(())
    }

    /// [`Store::rehash_text`], for a caller holding the write lock.
    fn rehash_locked(&self) -> Result<()> {
        // Read under the write lock, so a concurrent change of the setting
        // cannot leave hashes computed for the old value.
        let s = self.settings()?;
        self.conn.execute(
            "DELETE FROM meta WHERE key = ?1",
            [settings::REHASH_PENDING],
        )?;
        let mut read = self
            .conn
            .prepare("SELECT id, text FROM entries WHERE kind = 0")?;
        let mut write = self
            .conn
            .prepare("UPDATE entries SET hash = ?1 WHERE id = ?2")?;
        let mut rows = read.query([])?;
        while let Some(r) = rows.next()? {
            let id: i64 = r.get(0)?;
            let text: String = r.get::<_, Option<String>>(1)?.unwrap_or_default();
            write.execute(params![
                content_hash(&Clip::Text(text), s.ignore_trailing),
                id
            ])?;
        }
        Ok(())
    }

    /// Rebuild stored previews that are missing (written by an old version)
    /// or were cut short at a NUL character by earlier versions.
    /// Returns how many were rebuilt.
    pub fn rebuild_previews(&self) -> Result<usize> {
        let tx = self.write_tx()?;
        // IDs first, then one text at a time: these texts may be large.
        let ids = {
            // instr() on BLOBs compares bytes, so it sees past a NUL.
            let mut stmt = tx.prepare(
                "SELECT id FROM entries
                 WHERE kind = 0 AND text IS NOT NULL
                   AND (preview IS NULL OR instr(CAST(text AS BLOB), x'00') > 0)",
            )?;
            stmt.query_map([], |r| r.get::<_, i64>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?
        };
        let mut read = tx.prepare("SELECT text, preview FROM entries WHERE id = ?1")?;
        let mut rebuilt = 0;
        for id in ids {
            let (text, preview): (String, Option<String>) =
                read.query_row([id], |r| Ok((r.get(0)?, r.get(1)?)))?;
            let fresh = stored_preview(&text);
            if preview.as_deref() != Some(fresh) {
                tx.execute(
                    "UPDATE entries SET preview = ?1 WHERE id = ?2",
                    params![fresh, id],
                )?;
                rebuilt += 1;
            }
        }
        drop(read);
        tx.commit()?;
        Ok(rebuilt)
    }

    /// Delete image files no entry references, and entries whose image file
    /// is missing. Returns (files removed, entries removed).
    ///
    /// Holds the write lock throughout, for the reason given in
    /// [`Store::release_images`]; that also makes every temporary file left
    /// in the image directory a leftover of a crashed write.
    pub fn cleanup_orphans(&self) -> Result<(usize, usize)> {
        let tx = self.write_tx()?;
        self.images.remove_temporary()?;
        // Every referenced file, read once rather than looked up per file.
        let paths: HashSet<String> = {
            let mut stmt = self
                .conn
                .prepare("SELECT DISTINCT path FROM entries WHERE path IS NOT NULL")?;
            stmt.query_map([], |r| r.get(0))?
                .collect::<rusqlite::Result<_>>()?
        };
        let mut files = 0;
        // A file that cannot be removed is reported and skipped, so it
        // does not stop the cleanup of the others and of broken entries.
        for name in self.images.list()? {
            if !paths.contains(&name) {
                match self.images.remove(&name) {
                    Ok(()) => files += 1,
                    Err(e) => eprintln!("saklasak: cannot remove image file {name}: {e:#}"),
                }
            }
        }
        let mut rows = 0;
        // Only when the file is known to be missing: one that cannot be
        // checked for now, its directory unreadable or its disk away, may
        // well be there, and the entry, perhaps a favourite, is kept.
        for name in paths
            .iter()
            .filter(|p| matches!(self.images.path(p).try_exists(), Ok(false)))
        {
            rows += self
                .conn
                .execute("DELETE FROM entries WHERE path = ?1", [name])?;
        }
        tx.commit()?;
        Ok((files, rows))
    }
}

/// Make an image [`Clip`] from file bytes, detecting the format.
pub fn image_clip(data: Vec<u8>) -> Result<Clip> {
    let info = images::inspect(&data).context("input is not a supported image")?;
    Ok(Clip::Image {
        mime: info.mime.to_string(),
        data,
    })
}

/// MIME type shown by `get-type` for an entry.
pub fn entry_mime(e: &EntryInfo) -> &str {
    match e.kind {
        Kind::Text => TEXT_MIME,
        Kind::Image => &e.mime,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::images::tests::tiny_png;
    use crate::settings::{def, set};
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// A store whose image directory is removed when the test ends.
    struct TestStore(Store);

    impl std::ops::Deref for TestStore {
        type Target = Store;
        fn deref(&self) -> &Store {
            &self.0
        }
    }

    impl Drop for TestStore {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(self.0.images.dir());
        }
    }

    fn store() -> TestStore {
        static N: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "saklasak-test-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        TestStore(Store::open_in_memory(&dir).unwrap())
    }

    fn add_text(s: &Store, h: &History, t: &str) -> Stored {
        let clip = prepare(Clip::Text(t.into()), &s.settings().unwrap(), false).unwrap();
        s.add(h, &clip).unwrap()
    }

    fn ids(s: &Store, h: &History) -> Vec<i64> {
        s.list(h, &ListQuery::default())
            .unwrap()
            .iter()
            .map(|e| e.id)
            .collect()
    }

    #[test]
    fn parses_entry_refs() {
        assert_eq!("12".parse::<EntryRef>().unwrap(), EntryRef::Id(12));
        assert_eq!("#0".parse::<EntryRef>().unwrap(), EntryRef::Position(0));
        assert_eq!("@3".parse::<EntryRef>().unwrap(), EntryRef::Position(3));
        assert!("0".parse::<EntryRef>().is_err());
        assert!("#x".parse::<EntryRef>().is_err());
    }

    #[test]
    fn prepare_applies_settings() {
        let mut st = Settings::default();
        assert!(!st.ignore_trailing, "ignore-trailing defaults to off");
        assert_eq!(
            prepare(Clip::Text("a \n".into()), &st, false),
            Ok(Clip::Text("a \n".into()))
        );
        st.ignore_trailing = true;
        assert_eq!(
            prepare(Clip::Text(" \n\t".into()), &st, false),
            Err(Rejected::Blank)
        );
        assert_eq!(
            prepare(Clip::Text("a \n".into()), &st, false),
            Ok(Clip::Text("a".into()))
        );
        assert_eq!(
            prepare(Clip::Text("a \n".into()), &st, true),
            Ok(Clip::Text("a \n".into()))
        );
        st.max_entry_size = Some(2);
        assert_eq!(
            prepare(Clip::Text("abc".into()), &st, false),
            Err(Rejected::TooLarge)
        );
        // Trailing whitespace counts, though it is then stripped.
        assert_eq!(
            prepare(Clip::Text("a \n".into()), &st, false),
            Err(Rejected::TooLarge)
        );
        st.images = false;
        let img = Clip::Image {
            mime: "image/png".into(),
            data: tiny_png(),
        };
        assert_eq!(prepare(img, &st, false), Err(Rejected::ImagesDisabled));
    }

    #[test]
    fn duplicates_move_to_top_and_keep_ids() {
        let s = store();
        let h = s.active_history().unwrap();
        let foo = add_text(&s, &h, "foo");
        let bar = add_text(&s, &h, "bar");
        assert_eq!(ids(&s, &h), vec![bar.id, foo.id]);
        let again = add_text(&s, &h, "foo");
        assert_eq!(
            again,
            Stored {
                id: foo.id,
                duplicate: true
            }
        );
        assert_eq!(ids(&s, &h), vec![foo.id, bar.id]);
    }

    #[test]
    fn trailing_whitespace_counts_when_setting_is_off() {
        let s = store();
        let h = s.active_history().unwrap();
        let a = add_text(&s, &h, "foo");
        let b = add_text(&s, &h, "foo\n");
        assert_ne!(a.id, b.id);
        // Turning it back on rehashes, after which "foo  " matches the newest.
        s.set_ignore_trailing("on").unwrap();
        assert_eq!(add_text(&s, &h, "foo  ").id, b.id);
        assert_eq!(s.content(b.id).unwrap(), Clip::Text("foo".into()));
    }

    /// Hashes stored under the old default (ignore-trailing on) are
    /// recomputed by the v3 upgrade, so exact copies are found again.
    #[test]
    fn upgrade_rehashes_for_the_new_default() {
        let s = store();
        let h = s.active_history().unwrap();
        set(&s.conn, def("ignore-trailing").unwrap(), "on").unwrap();
        let st = s.settings().unwrap();
        let old = s
            .add(&h, &prepare(Clip::Text("x".into()), &st, false).unwrap())
            .unwrap();
        // replace keeps the whitespace but hashed it away.
        s.replace(
            &h,
            old.id,
            &prepare(Clip::Text("A \n".into()), &st, true).unwrap(),
        )
        .unwrap();
        // The state migration v3 meets: setting unset, rehash flagged.
        s.conn
            .execute("DELETE FROM meta WHERE key = 'ignore-trailing'", [])
            .unwrap();
        settings::set_raw(&s.conn, settings::REHASH_PENDING, "1").unwrap();
        s.finish_migration().unwrap();
        assert!(
            settings::get_raw(&s.conn, settings::REHASH_PENDING)
                .unwrap()
                .is_none()
        );
        assert_eq!(
            add_text(&s, &h, "A \n"),
            Stored {
                id: old.id,
                duplicate: true
            }
        );
    }

    #[test]
    fn prunes_but_spares_favourites() {
        let s = store();
        set(&s.conn, def("history-limit").unwrap(), "2").unwrap();
        let h = s.active_history().unwrap();
        let fav = add_text(&s, &h, "keep");
        s.set_favourites(&[fav.id], true).unwrap();
        let a = add_text(&s, &h, "a");
        let b = add_text(&s, &h, "b");
        let c = add_text(&s, &h, "c");
        assert_eq!(ids(&s, &h), vec![c.id, b.id, fav.id]);
        assert!(s.entry(a.id).is_err());
    }

    #[test]
    fn setting_the_limit_prunes_every_history() {
        let s = store();
        let (default, work) = (
            s.active_history().unwrap(),
            s.create_history("work").unwrap(),
        );
        for h in [&default, &work] {
            for t in ["a", "b", "c"] {
                add_text(&s, h, t);
            }
        }
        let fav = add_text(&s, &work, "keep");
        s.set_favourites(&[fav.id], true).unwrap();
        add_text(&s, &work, "d");

        s.set_history_limit("1").unwrap();
        assert_eq!(s.settings().unwrap().history_limit, 1);
        assert_eq!(s.count(&default).unwrap(), 1);
        // The newest ordinary entry, and the favourite beyond the limit.
        assert_eq!(s.count(&work).unwrap(), 2);
        assert!(s.entry(fav.id).is_ok());
        assert!(s.set_history_limit("0").is_err());
        assert_eq!(s.settings().unwrap().history_limit, 1);
    }

    /// Setting ignore-trailing to the value it has recomputes no hash; a
    /// real change, or a recompute still owed, does.
    #[test]
    fn unchanged_ignore_trailing_skips_the_rehash() {
        let s = store();
        let h = s.active_history().unwrap();
        let e = add_text(&s, &h, "foo  ");
        let hash = |s: &Store| -> Vec<u8> {
            s.conn
                .query_row("SELECT hash FROM entries WHERE id = ?1", [e.id], |r| {
                    r.get(0)
                })
                .unwrap()
        };
        let stale = || {
            s.conn
                .execute("UPDATE entries SET hash = x'00' WHERE id = ?1", [e.id])
                .unwrap()
        };

        stale();
        s.set_ignore_trailing("off").unwrap();
        assert_eq!(hash(&s), [0], "rehashed for the value it already had");

        s.set_ignore_trailing("on").unwrap();
        assert_ne!(hash(&s), [0], "a change was not rehashed");

        stale();
        settings::set_raw(&s.conn, settings::REHASH_PENDING, "1").unwrap();
        s.set_ignore_trailing("on").unwrap();
        assert_ne!(hash(&s), [0], "a recompute still owed was skipped");
        assert!(s.set_ignore_trailing("maybe").is_err());
    }

    #[test]
    fn resolves_positions() {
        let s = store();
        let h = s.active_history().unwrap();
        let a = add_text(&s, &h, "a");
        let b = add_text(&s, &h, "b");
        assert_eq!(s.resolve(&h, EntryRef::Position(0)).unwrap(), b.id);
        assert_eq!(s.resolve(&h, EntryRef::Position(1)).unwrap(), a.id);
        assert_eq!(s.resolve(&h, EntryRef::Id(a.id)).unwrap(), a.id);
        assert!(s.resolve(&h, EntryRef::Position(2)).is_err());
        // Past i64::MAX: not wrapped round to a negative offset, which
        // SQLite would take as 0, the newest entry.
        assert!(s.resolve(&h, EntryRef::Position(1 << 63)).is_err());
        assert!(s.resolve(&h, EntryRef::Position(u64::MAX)).is_err());
        let other = s.create_history("other").unwrap();
        assert!(s.resolve(&other, EntryRef::Id(a.id)).is_err());
    }

    #[test]
    fn images_share_files_and_are_released() {
        let s = store();
        let h = s.active_history().unwrap();
        let img = prepare(
            image_clip(tiny_png()).unwrap(),
            &s.settings().unwrap(),
            false,
        )
        .unwrap();
        let first = s.add(&h, &img).unwrap();
        assert_eq!(
            s.add(&h, &img).unwrap(),
            Stored {
                id: first.id,
                duplicate: true
            }
        );
        assert_eq!(s.images.list().unwrap().len(), 1);
        let e = s.entry(first.id).unwrap();
        assert_eq!((e.kind, e.dims), (Kind::Image, Some((2, 3))));

        let copy = s.copy_history(&h, "backup", false).unwrap();
        s.delete(&[first.id]).unwrap();
        assert_eq!(s.images.list().unwrap().len(), 1, "still used by the copy");
        assert_eq!(s.content(s.top(&copy).unwrap().unwrap()).unwrap(), img);
        s.delete_history(&copy, false).unwrap();
        assert!(s.images.list().unwrap().is_empty());
    }

    #[test]
    fn replace_in_place_and_onto_duplicate() {
        let s = store();
        let h = s.active_history().unwrap();
        let a = add_text(&s, &h, "a");
        let b = add_text(&s, &h, "b");
        s.set_favourites(&[a.id], true).unwrap();

        // In place: same ID and position; trailing whitespace is preserved.
        let (r, _) = s.replace(&h, a.id, &Clip::Text("A \n".into())).unwrap();
        assert_eq!(
            r,
            Stored {
                id: a.id,
                duplicate: false
            }
        );
        assert_eq!(ids(&s, &h), vec![b.id, a.id]);
        assert_eq!(s.content(a.id).unwrap(), Clip::Text("A \n".into()));

        // Onto another entry's content: the match wins and inherits the mark.
        let (r, _) = s.replace(&h, a.id, &Clip::Text("b".into())).unwrap();
        assert_eq!(
            r,
            Stored {
                id: b.id,
                duplicate: true
            }
        );
        assert_eq!(ids(&s, &h), vec![b.id]);
        assert!(s.entry(b.id).unwrap().favourite);
    }

    #[test]
    fn lists_previews_and_searches() {
        let s = store();
        let h = s.active_history().unwrap();
        add_text(&s, &h, "Hello world");
        add_text(&s, &h, "other");
        let q = ListQuery {
            preview_chars: Some(3),
            ..Default::default()
        };
        let rows = s.list(&h, &q).unwrap();
        assert_eq!(rows[1].text.as_deref(), Some("Hello w"));
        assert_eq!(rows[1].position, 1);

        let q = ListQuery {
            contains: Some("WORLD".into()),
            ignore_case: true,
            ..Default::default()
        };
        assert_eq!(s.list(&h, &q).unwrap().len(), 1);
        let q = ListQuery {
            contains: Some("WORLD".into()),
            ..Default::default()
        };
        assert!(s.list(&h, &q).unwrap().is_empty());
    }

    /// Letters whose lowercase forms differ still match each other.
    #[test]
    fn case_insensitive_search_matches_across_letter_forms() {
        let s = store();
        let h = s.active_history().unwrap();
        let found = |text: &str, needle: &str| {
            let e = add_text(&s, &h, text);
            let q = ListQuery {
                contains: Some(needle.into()),
                ignore_case: true,
                ..Default::default()
            };
            s.list(&h, &q).unwrap().iter().any(|r| r.id == e.id)
        };
        for (text, needle) in [
            ("ος", "Σ"),
            ("ΛΟΓΟΣΤΗΣ", "ΛΟΓΟΣ"),
            ("λόγος", "ΛΌΓΟΣ"),
            ("Straße", "STRASSE"),
            ("STRASSE", "straße"),
            ("İSTANBUL", "istanbul"),
            ("IŞIK", "ışık"),
            ("ışık", "IŞIK"),
            ("oﬃce", "OFFICE"),
            ("ﬁnd", "find"),
            ("OFFICE", "oﬃce"),
            ("ſample", "SAMPLE"),
            ("5 µm", "5 μM"),
            ("ϕ = ϑ", "Φ = Θ"),
            ("ᲂкно", "ОКНО"),
            ("\u{1fbe}", "Ι"),
        ] {
            assert!(found(text, needle), "{needle:?} not found in {text:?}");
        }
        assert!(!found("λογος", "ΑΛΦΑ"));
        // Only the dot of İ goes: a decomposed ẋ is not x.
        assert!(!found("x\u{307}y", "XY"));
    }

    /// fold_case only looks at characters whose first byte may_fold: every
    /// letter fold_char knows must start with one.
    #[test]
    fn may_fold_covers_every_folded_letter() {
        let mut buf = [0; 4];
        for c in (0..=0x10FFFF).filter_map(char::from_u32) {
            if fold_char(c).is_some() || c == '\u{307}' {
                let first = c.encode_utf8(&mut buf).as_bytes()[0];
                assert!(may_fold(first), "U+{:04X} starts with {first:#X}", c as u32);
            }
        }
    }

    #[test]
    fn search_results_keep_only_the_preview() {
        let s = store();
        let h = s.active_history().unwrap();
        for i in 0..3 {
            add_text(&s, &h, &format!("{}needle{i}", "x".repeat(1 << 20)));
        }
        for ignore_case in [false, true] {
            let q = ListQuery {
                contains: Some("needle".into()),
                ignore_case,
                preview_chars: Some(100),
                ..Default::default()
            };
            let rows = s.list(&h, &q).unwrap();
            assert_eq!(rows.len(), 3);
            for e in rows {
                let t = e.text.unwrap();
                assert_eq!(t, "x".repeat(201));
                assert!(t.capacity() < 1024, "kept {} bytes", t.capacity());
            }
        }
    }

    #[test]
    fn previews_survive_nul_and_split_characters() {
        let s = store();
        let h = s.active_history().unwrap();
        let texts = |chars: Option<u64>| -> Vec<String> {
            let q = ListQuery {
                preview_chars: chars,
                ..Default::default()
            };
            s.list(&h, &q)
                .unwrap()
                .into_iter()
                .map(|e| e.text.unwrap())
                .collect()
        };
        // Past the stored preview the text is read as bytes, which here end
        // in the middle of an "é".
        let long = format!("a{}", "é".repeat(5000));
        add_text(&s, &h, &long);
        assert_eq!(texts(Some(600)), [first_chars(&long, 1201)]);
        add_text(&s, &h, "a\0bc");
        assert_eq!(texts(Some(3))[0], "a\0bc");
        assert_eq!(texts(Some(600))[0], "a\0bc");
    }

    #[test]
    fn compact_rebuilds_short_and_missing_previews() {
        let s = store();
        let h = s.active_history().unwrap();
        let nul = add_text(&s, &h, "a\0bc");
        let old = add_text(&s, &h, "written by an old daemon");
        add_text(&s, &h, "fine");
        // What earlier versions stored.
        s.conn
            .execute("UPDATE entries SET preview = substr(text, 1, 1024)", [])
            .unwrap();
        s.conn
            .execute("UPDATE entries SET preview = NULL WHERE id = ?1", [old.id])
            .unwrap();
        let preview = |id: i64| -> Option<String> {
            s.conn
                .query_row("SELECT preview FROM entries WHERE id = ?1", [id], |r| {
                    r.get(0)
                })
                .unwrap()
        };
        assert_eq!(preview(nul.id).as_deref(), Some("a"));
        assert_eq!(s.rebuild_previews().unwrap(), 2);
        assert_eq!(preview(nul.id).as_deref(), Some("a\0bc"));
        assert_eq!(preview(old.id).as_deref(), Some("written by an old daemon"));
        assert_eq!(s.rebuild_previews().unwrap(), 0);
    }

    #[test]
    fn previews_follow_content_and_length() {
        let s = store();
        let h = s.active_history().unwrap();
        let preview = |chars: Option<u64>| -> Vec<String> {
            let q = ListQuery {
                preview_chars: chars,
                ..Default::default()
            };
            s.list(&h, &q)
                .unwrap()
                .into_iter()
                .map(|e| e.text.unwrap())
                .collect()
        };
        let long = "x".repeat(3000);
        let a = add_text(&s, &h, &long);
        // Within the stored preview, and beyond it (read from the text).
        assert_eq!(preview(Some(10)), ["x".repeat(21)]);
        assert_eq!(preview(Some(1000)), ["x".repeat(2001)]);
        assert_eq!(preview(None), [long]);

        // Replacing and re-adding keep the stored preview in step.
        s.replace(&h, a.id, &Clip::Text("new text".into())).unwrap();
        assert_eq!(preview(Some(100)), ["new text"]);
        add_text(&s, &h, "other");
        // With ignore-trailing on, this re-add is a duplicate of "new text".
        set(&s.conn, def("ignore-trailing").unwrap(), "on").unwrap();
        add_text(&s, &h, "new text  ");
        assert_eq!(preview(Some(100)), ["new text", "other"]);

        // A row without a preview (from an older daemon) falls back.
        s.conn
            .execute("UPDATE entries SET preview = NULL", [])
            .unwrap();
        assert_eq!(preview(Some(3)), ["new tex", "other"]);

        // Copies carry the preview.
        s.conn
            .execute("UPDATE entries SET preview = substr(text, 1, 1024)", [])
            .unwrap();
        let copy = s.copy_history(&h, "copy", false).unwrap();
        let q = ListQuery {
            preview_chars: Some(100),
            ..Default::default()
        };
        assert_eq!(
            s.list(&copy, &q).unwrap()[0].text.as_deref(),
            Some("new text")
        );
    }

    #[test]
    fn manages_histories() {
        let s = store();
        let default = s.active_history().unwrap();
        assert!(s.rename_history(&default, "x").is_err());
        assert!(s.delete_history(&default, true).is_err());

        let work = s.create_history("work").unwrap();
        let e = add_text(&s, &work, "w");
        s.set_favourites(&[e.id], true).unwrap();
        s.set_active_history(&work).unwrap();
        s.rename_history(&work, "job").unwrap();
        assert_eq!(s.active_history().unwrap().name, "job");

        assert_eq!(s.empty_history(&work, false).unwrap(), 0);
        assert!(s.delete_history(&work, false).is_err());
        s.delete_history(&work, true).unwrap();
        assert_eq!(s.active_history().unwrap(), default);
    }

    #[test]
    fn copies_entries_between_histories() {
        let s = store();
        let h = s.active_history().unwrap();
        let a = add_text(&s, &h, "a");
        let dest = s.ensure_history("dest").unwrap();
        let first = s.copy_entry(a.id, &dest).unwrap();
        assert!(!first.duplicate);
        assert_ne!(first.id, a.id);
        assert_eq!(
            s.copy_entry(a.id, &dest).unwrap(),
            Stored {
                id: first.id,
                duplicate: true
            }
        );
    }

    #[test]
    fn cleans_up_orphans() {
        let s = store();
        let h = s.active_history().unwrap();
        s.images.save("stray.png", b"x").unwrap();
        let img = s.add(&h, &image_clip(tiny_png()).unwrap()).unwrap();
        let name = s
            .images
            .list()
            .unwrap()
            .into_iter()
            .find(|n| n != "stray.png")
            .unwrap();
        s.images.remove(&name).unwrap();
        let tmp = s.images.path(".left.123.tmp");
        std::fs::write(&tmp, b"x").unwrap();
        assert_eq!(s.cleanup_orphans().unwrap(), (1, 1));
        assert!(s.entry(img.id).is_err());
        assert!(!tmp.exists(), "stale temporary file kept");
    }

    /// Make the file at `path` impossible to look up for anyone, root too,
    /// as a file on an unreadable or unmounted disk is: a symlink to itself.
    /// Returns the file's bytes, to put back.
    fn unlookupable(path: &std::path::Path) -> Vec<u8> {
        let data = std::fs::read(path).unwrap();
        std::fs::remove_file(path).unwrap();
        std::os::unix::fs::symlink(path, path).unwrap();
        assert!(path.try_exists().is_err());
        data
    }

    /// An image file that cannot be checked for now is not taken for
    /// missing: its entry, a favourite here, is kept.
    #[test]
    fn cleanup_keeps_an_entry_whose_image_cannot_be_checked() {
        let s = store();
        let h = s.active_history().unwrap();
        let img = s.add(&h, &image_clip(tiny_png()).unwrap()).unwrap();
        s.set_favourites(&[img.id], true).unwrap();
        let path = s.image_file(img.id).unwrap();

        let data = unlookupable(&path);
        assert_eq!(s.cleanup_orphans().unwrap(), (0, 0));
        assert!(s.entry(img.id).is_ok(), "the favourite was deleted");
        std::fs::remove_file(&path).unwrap();
        std::fs::write(&path, data).unwrap();
        assert!(matches!(s.content(img.id).unwrap(), Clip::Image { .. }));
    }

    /// An image file that cannot be checked is reported with the reason,
    /// not as missing with advice to remove broken entries.
    #[test]
    fn image_file_tells_missing_from_unreadable() {
        let s = store();
        let h = s.active_history().unwrap();
        let img = s.add(&h, &image_clip(tiny_png()).unwrap()).unwrap();
        let path = s.image_file(img.id).unwrap();

        unlookupable(&path);
        let err = format!("{:#}", s.image_file(img.id).unwrap_err());
        assert!(err.contains("cannot check"), "{err}");
        assert!(!err.contains("compact"), "{err}");

        std::fs::remove_file(&path).unwrap();
        let err = format!("{:#}", s.image_file(img.id).unwrap_err());
        assert!(err.contains("is missing"), "{err}");
    }

    /// A store on disk and a way to open more connections to it, as other
    /// processes would. Keep the directory alive while they are in use.
    fn shared_store() -> (
        tempfile::TempDir,
        impl Fn() -> Store + Clone + Send + 'static,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let (db, images) = (dir.path().join("saklasak.db"), dir.path().join("images"));
        std::fs::create_dir(&images).unwrap();
        let open = move || Store {
            conn: crate::db::open(&db).unwrap(),
            images: ImageStore::new(&images),
        };
        (dir, open)
    }

    /// Let a thread started on another connection reach its wait for the
    /// write lock.
    fn let_it_wait() {
        std::thread::sleep(std::time::Duration::from_millis(300));
    }

    /// An add waiting for the write lock while ignore-trailing changes must
    /// hash for the new value, or it would not find its copies again.
    #[test]
    fn add_follows_ignore_trailing_changed_while_it_waits() {
        let (_dir, open) = shared_store();
        let changer = open();
        let h = changer.active_history().unwrap();
        add_text(&changer, &h, "foo");

        // The change holds the write lock while the copy waits for it.
        let tx = changer.write_tx().unwrap();
        let adder = {
            let open = open.clone();
            let h = h.clone();
            std::thread::spawn(move || open().add(&h, &Clip::Text("foo  ".into())).unwrap())
        };
        std::thread::sleep(std::time::Duration::from_millis(300));
        set(&changer.conn, def("ignore-trailing").unwrap(), "on").unwrap();
        changer.rehash_locked().unwrap();
        tx.commit().unwrap();

        let stored = adder.join().unwrap();
        assert!(stored.duplicate, "\"foo  \" was stored as a new entry");
        assert_eq!(changer.count(&h).unwrap(), 1);
    }

    /// A deletion waiting for the write lock while another process marks a
    /// favourite must see it, and refuse without force.
    #[test]
    fn delete_history_sees_a_favourite_marked_while_it_waits() {
        let (_dir, open) = shared_store();
        let marker = open();
        let work = marker.create_history("work").unwrap();
        let e = add_text(&marker, &work, "keep");

        // The favourite is marked while the deletion waits for the lock.
        let tx = marker.write_tx().unwrap();
        let deleter = {
            let open = open.clone();
            let work = work.clone();
            std::thread::spawn(move || open().delete_history(&work, false))
        };
        std::thread::sleep(std::time::Duration::from_millis(300));
        marker
            .conn
            .execute("UPDATE entries SET favourite = 1 WHERE id = ?1", [e.id])
            .unwrap();
        tx.commit().unwrap();

        assert!(
            deleter.join().unwrap().is_err(),
            "a history with a favourite was deleted without force"
        );
        assert!(marker.entry(e.id).unwrap().favourite);
    }

    /// A deletion waiting for the write lock while another process switches
    /// histories must keep that switch, and take over only from the history
    /// it deletes.
    #[test]
    fn delete_history_follows_a_switch_made_while_it_waits() {
        let (_dir, open) = shared_store();
        let switcher = open();
        let default = switcher.active_history().unwrap();
        let work = switcher.create_history("work").unwrap();
        let next = switcher.create_history("next").unwrap();
        let delete_waiting = |target: &History, run: &dyn Fn()| {
            let tx = switcher.write_tx().unwrap();
            let deleter = {
                let open = open.clone();
                let target = target.clone();
                std::thread::spawn(move || open().delete_history(&target, false).unwrap())
            };
            let_it_wait();
            run();
            tx.commit().unwrap();
            deleter.join().unwrap()
        };

        // Away from the history being deleted: the switch stays.
        switcher.set_active_history(&work).unwrap();
        let was_active = delete_waiting(&work, &|| switcher.set_active_history(&next).unwrap());
        assert!(!was_active, "reported the history it deleted as active");
        assert_eq!(switcher.active_history().unwrap(), next);

        // To the history being deleted: the default one becomes active.
        let work = switcher.create_history("work").unwrap();
        let was_active = delete_waiting(&work, &|| switcher.set_active_history(&work).unwrap());
        assert!(
            was_active,
            "did not report the history it deleted as active"
        );
        let stored = settings::get_raw(&switcher.conn, settings::ACTIVE_HISTORY).unwrap();
        assert_eq!(stored, Some(default.id.to_string()));
    }

    /// A backup waiting for the write lock while its source is deleted fails,
    /// instead of making an empty copy.
    #[test]
    fn copy_history_of_a_history_deleted_while_it_waits_fails() {
        let (_dir, open) = shared_store();
        let deleter = open();
        let work = deleter.create_history("work").unwrap();
        add_text(&deleter, &work, "kept?");

        let tx = deleter.write_tx().unwrap();
        let backup = {
            let open = open.clone();
            let work = work.clone();
            std::thread::spawn(move || open().copy_history(&work, "saved", false))
        };
        let_it_wait();
        deleter
            .conn
            .execute("DELETE FROM histories WHERE id = ?1", [work.id])
            .unwrap();
        tx.commit().unwrap();

        let err = backup.join().unwrap().unwrap_err().to_string();
        assert_eq!(err, "no history named 'work'");
        assert!(deleter.history_by_name("saved").unwrap().is_none());
    }

    /// A select whose entry moves up while another process stores a copy
    /// must not give both the same position.
    #[test]
    fn touch_and_a_new_copy_get_distinct_positions() {
        let (_dir, open) = shared_store();
        let writer = open();
        let h = writer.active_history().unwrap();
        let old = add_text(&writer, &h, "old");
        add_text(&writer, &h, "newer");

        // A copy is being stored while the select runs.
        let tx = writer.write_tx().unwrap();
        let toucher = {
            let open = open.clone();
            std::thread::spawn(move || open().touch(old.id).unwrap())
        };
        let_it_wait();
        let clip = Clip::Text("copied".into());
        let seq = writer.next_seq(h.id).unwrap();
        writer
            .insert(h.id, &clip, &content_hash(&clip, false), seq)
            .unwrap();
        tx.commit().unwrap();
        toucher.join().unwrap();

        let seqs: Vec<i64> = writer
            .conn
            .prepare("SELECT seq FROM entries WHERE history_id = ?1 ORDER BY seq")
            .unwrap()
            .query_map([h.id], |r| r.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert!(
            seqs.windows(2).all(|w| w[0] < w[1]),
            "entries share a position: {seqs:?}"
        );
        assert_eq!(writer.top(&h).unwrap(), Some(old.id));
    }

    /// An entry selected while a replace of it waits for the write lock is the
    /// newest by the time it is replaced: the clipboard, showing its old
    /// content, must be refreshed.
    #[test]
    fn replace_sees_its_entry_selected_while_it_waits() {
        let (_dir, open) = shared_store();
        let selector = open();
        let h = selector.active_history().unwrap();
        let edited = add_text(&selector, &h, "old");
        add_text(&selector, &h, "newer");
        // Read before the lock, the replaced entry is not the newest.
        assert_ne!(selector.top(&h).unwrap(), Some(edited.id));

        let tx = selector.write_tx().unwrap();
        let replacer = {
            let (open, h) = (open.clone(), h.clone());
            std::thread::spawn(move || {
                open()
                    .replace(&h, edited.id, &Clip::Text("edited".into()))
                    .unwrap()
            })
        };
        let_it_wait();
        // As touch does, holding the lock the replace waits for.
        let seq = selector.next_seq(h.id).unwrap();
        tx.execute(
            "UPDATE entries SET seq = ?1 WHERE id = ?2",
            params![seq, edited.id],
        )
        .unwrap();
        tx.commit().unwrap();

        let (stored, refresh) = replacer.join().unwrap();
        assert_eq!(stored.id, edited.id);
        assert!(refresh, "the clipboard keeps \"old\"");
    }

    /// A copy to another history waiting for the write lock while
    /// ignore-trailing changes must compare the new hashes.
    #[test]
    fn copy_entry_follows_ignore_trailing_changed_while_it_waits() {
        let (_dir, open) = shared_store();
        let changer = open();
        let src = changer.active_history().unwrap();
        let dest = changer.create_history("dest").unwrap();
        let padded = add_text(&changer, &src, "foo  ");
        add_text(&changer, &dest, "foo");

        let tx = changer.write_tx().unwrap();
        let copier = {
            let open = open.clone();
            let dest = dest.clone();
            std::thread::spawn(move || open().copy_entry(padded.id, &dest).unwrap())
        };
        let_it_wait();
        set(&changer.conn, def("ignore-trailing").unwrap(), "on").unwrap();
        changer.rehash_locked().unwrap();
        tx.commit().unwrap();

        assert!(
            copier.join().unwrap().duplicate,
            "\"foo  \" was copied again"
        );
        assert_eq!(changer.count(&dest).unwrap(), 1);
    }

    /// A copy of an entry deleted while it waits fails, instead of reporting
    /// an entry it never made.
    #[test]
    fn copy_entry_of_an_entry_deleted_while_it_waits_fails() {
        let (_dir, open) = shared_store();
        let deleter = open();
        let src = deleter.active_history().unwrap();
        let dest = deleter.create_history("dest").unwrap();
        let e = add_text(&deleter, &src, "gone");

        let tx = deleter.write_tx().unwrap();
        let copier = {
            let open = open.clone();
            let dest = dest.clone();
            std::thread::spawn(move || open().copy_entry(e.id, &dest))
        };
        let_it_wait();
        deleter.delete_where("id = ?1", [e.id]).unwrap();
        tx.commit().unwrap();

        assert!(copier.join().unwrap().is_err(), "copied a deleted entry");
        assert_eq!(deleter.count(&dest).unwrap(), 0);
    }

    /// A rename waiting for the write lock while its new name is taken, or
    /// its history deleted, fails with a plain message.
    #[test]
    fn rename_history_sees_changes_made_while_it_waits() {
        let (_dir, open) = shared_store();
        let other = open();
        let work = other.create_history("work").unwrap();
        let rename = |to: &'static str| {
            let open = open.clone();
            let work = work.clone();
            std::thread::spawn(move || open().rename_history(&work, to))
        };

        let tx = other.write_tx().unwrap();
        let renamer = rename("job");
        let_it_wait();
        other.create_history("job").unwrap();
        tx.commit().unwrap();
        let err = renamer.join().unwrap().unwrap_err().to_string();
        assert_eq!(err, "history 'job' already exists");

        let tx = other.write_tx().unwrap();
        let renamer = rename("task");
        let_it_wait();
        other
            .conn
            .execute("DELETE FROM histories WHERE id = ?1", [work.id])
            .unwrap();
        tx.commit().unwrap();
        let err = renamer.join().unwrap().unwrap_err().to_string();
        assert_eq!(err, "no history named 'work'");
        assert!(other.history_by_name("task").unwrap().is_none());
    }

    /// Cleanup in one process must not delete an image another process has
    /// just written but not yet committed a row for.
    #[test]
    fn cleanup_waits_for_an_image_being_added() {
        let (_dir, open) = shared_store();
        let writer = open();
        let h = writer.active_history().unwrap();
        let clip = image_clip(tiny_png()).unwrap();
        let hash = content_hash(&clip, true);

        // Midway through an add: the file is saved, its row not yet inserted.
        let tx = writer.write_tx().unwrap();
        let name = writer.columns(&clip, &hash).unwrap().path.unwrap();
        let cleaner = {
            let open = open.clone();
            std::thread::spawn(move || open().cleanup_orphans().unwrap())
        };
        std::thread::sleep(std::time::Duration::from_millis(200));
        writer.insert(h.id, &clip, &hash, 1).unwrap();
        tx.commit().unwrap();

        assert_eq!(cleaner.join().unwrap(), (0, 0));
        assert!(
            writer.images.path(&name).exists(),
            "image of a new entry was deleted"
        );
    }
}
