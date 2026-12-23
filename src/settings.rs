//! User settings and persistent daemon state, stored in the `meta` table.
//!
//! Settings are read fresh whenever they are needed (a handful of rows), so
//! a change made by the CLI is picked up by the daemon on its next capture
//! without any notification.

use anyhow::{Result, bail};
use rusqlite::{Connection, OptionalExtension, params};

use crate::format::{format_size_exact, parse_size};

/// The value type a setting accepts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// A positive integer.
    Number,
    /// A positive integer or `off`.
    NumberOrOff,
    /// A byte size such as `512K` or `10M`, or `off`.
    SizeOrOff,
    /// `on` or `off`.
    Switch,
}

/// Static description of one user-visible setting.
pub struct Def {
    pub name: &'static str,
    pub kind: Kind,
    pub default: &'static str,
    pub help: &'static str,
}

/// Every user-visible setting, in display order.
pub const DEFS: &[Def] = &[
    Def {
        name: "history-limit",
        kind: Kind::Number,
        default: "500",
        help: "Ordinary entries per history; favourites are exempt",
    },
    Def {
        name: "preview-length",
        kind: Kind::NumberOrOff,
        default: "160",
        help: "Text preview length in characters, or off for full text",
    },
    Def {
        name: "images-support",
        kind: Kind::Switch,
        default: "on",
        help: "Allow image capture and input",
    },
    Def {
        name: "ignore-trailing",
        kind: Kind::Switch,
        default: "off",
        help: "Strip trailing whitespace and ignore it in duplicate checks",
    },
    Def {
        name: "max-entry-size",
        kind: Kind::SizeOrOff,
        default: "64M",
        help: "Skip entries larger than this size",
    },
    Def {
        name: "set-primary",
        kind: Kind::Switch,
        default: "off",
        help: "Also set the primary selection when a command changes the clipboard",
    },
];

/// Look up a setting definition by name.
pub fn def(name: &str) -> Option<&'static Def> {
    DEFS.iter().find(|d| d.name == name)
}

/// Parsed settings with defaults applied.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settings {
    pub history_limit: u64,
    pub preview_length: Option<u64>,
    pub images: bool,
    pub ignore_trailing: bool,
    pub max_entry_size: Option<u64>,
    /// Commands that change the clipboard also set the primary selection.
    pub set_primary: bool,
    /// Capture is paused (daemon state, set by `pause`/`resume`).
    pub paused: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            history_limit: 500,
            preview_length: Some(160),
            images: true,
            // Off: the daemon republishes what it stores, so stripping would
            // also change the live clipboard (patches lose their final newline).
            ignore_trailing: false,
            // Guards against an accidental huge copy (a multi-gigabyte log in
            // an editor) filling the daemon's memory and the database.
            max_entry_size: Some(DEFAULT_MAX_ENTRY_SIZE),
            // Off: taking the primary selection replaces what the user has
            // highlighted, which not everyone wants.
            set_primary: false,
            paused: false,
        }
    }
}

impl Settings {
    /// Load all settings (and the pause flag) in one query; unknown or
    /// malformed values fall back to defaults.
    pub fn load(conn: &Connection) -> Result<Self> {
        let mut s = Settings::default();
        let mut stmt = conn.prepare_cached("SELECT key, value FROM meta")?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            let (key, raw): (String, String) = (row.get(0)?, row.get(1)?);
            if key == PAUSED {
                s.paused = raw == "1";
                continue;
            }
            let Some(value) = def(&key).and_then(|d| normalize(d, &raw).ok()) else {
                continue;
            };
            match key.as_str() {
                "history-limit" => s.history_limit = value.parse().unwrap_or(s.history_limit),
                "preview-length" => s.preview_length = value.parse().ok(),
                "images-support" => s.images = value == "on",
                "ignore-trailing" => s.ignore_trailing = value == "on",
                "max-entry-size" => s.max_entry_size = parse_size(&value),
                "set-primary" => s.set_primary = value == "on",
                _ => {}
            }
        }
        Ok(s)
    }
}

/// Default `max-entry-size`: 64 MiB.
pub const DEFAULT_MAX_ENTRY_SIZE: u64 = 64 << 20;

/// Largest value a numeric setting accepts. Values are passed to SQLite as
/// signed integers, so the bound keeps them far from overflow.
pub const MAX_NUMBER: u64 = 1_000_000_000;

/// Validate `input` for setting `d` and return its canonical stored form.
pub fn normalize(d: &Def, input: &str) -> Result<String> {
    let input = input.trim();
    let positive = |s: &str| matches!(s.parse::<u64>(), Ok(n) if (1..=MAX_NUMBER).contains(&n));
    let value = match d.kind {
        Kind::Number if positive(input) => input.parse::<u64>()?.to_string(),
        Kind::NumberOrOff if input == "off" => "off".into(),
        Kind::NumberOrOff if positive(input) => input.parse::<u64>()?.to_string(),
        Kind::SizeOrOff if input == "off" => "off".into(),
        Kind::SizeOrOff => match parse_size(input) {
            Some(n) if n > 0 => n.to_string(),
            _ => bail!("{}: expected a size such as 512K or 10M, or off", d.name),
        },
        Kind::Switch if input == "on" || input == "off" => input.into(),
        Kind::Switch => bail!("{}: expected on or off", d.name),
        Kind::Number => bail!("{}: expected a number from 1 to {MAX_NUMBER}", d.name),
        Kind::NumberOrOff => {
            bail!(
                "{}: expected a number from 1 to {MAX_NUMBER}, or off",
                d.name
            )
        }
    };
    Ok(value)
}

/// The current value of a setting, formatted for display in a form [`set`]
/// takes back unchanged, so that a script can save and restore it.
pub fn display(conn: &Connection, d: &Def) -> Result<String> {
    let raw = get_raw(conn, d.name)?.and_then(|r| normalize(d, &r).ok());
    let value = raw.unwrap_or_else(|| d.default.to_string());
    Ok(match (d.kind, parse_size(&value)) {
        (Kind::SizeOrOff, Some(n)) => format_size_exact(n),
        _ => value,
    })
}

/// Validate and store a setting.
pub fn set(conn: &Connection, d: &Def, input: &str) -> Result<()> {
    let value = normalize(d, input)?;
    set_raw(conn, d.name, &value)
}

// --- Raw key/value access, also used for daemon state. ---

/// Key of the active history's ID.
pub const ACTIVE_HISTORY: &str = "state.active-history";
/// Key of the capture pause flag (`1` when paused).
pub const PAUSED: &str = "state.paused";
/// Present while text hashes must be recomputed for the current
/// `ignore-trailing` value (set by a migration that changed its default).
/// Must match the literal in migration v3.
pub const REHASH_PENDING: &str = "state.rehash-pending";

pub fn get_raw(conn: &Connection, key: &str) -> Result<Option<String>> {
    Ok(conn
        .query_row("SELECT value FROM meta WHERE key = ?1", [key], |r| r.get(0))
        .optional()?)
}

pub fn set_raw(conn: &Connection, key: &str, value: &str) -> Result<()> {
    conn.execute(
        "INSERT INTO meta (key, value) VALUES (?1, ?2)
         ON CONFLICT (key) DO UPDATE SET value = excluded.value",
        params![key, value],
    )?;
    Ok(())
}

/// Whether capture is paused.
pub fn is_paused(conn: &Connection) -> Result<bool> {
    Ok(get_raw(conn, PAUSED)?.as_deref() == Some("1"))
}

pub fn set_paused(conn: &Connection, paused: bool) -> Result<()> {
    set_raw(conn, PAUSED, if paused { "1" } else { "0" })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db;

    #[test]
    fn defaults_and_round_trip() {
        let conn = db::open_in_memory().unwrap();
        assert_eq!(Settings::load(&conn).unwrap(), Settings::default());

        set(&conn, def("history-limit").unwrap(), "20").unwrap();
        set(&conn, def("preview-length").unwrap(), "off").unwrap();
        set(&conn, def("images-support").unwrap(), "off").unwrap();
        set(&conn, def("max-entry-size").unwrap(), "2M").unwrap();
        let s = Settings::load(&conn).unwrap();
        assert_eq!(s.history_limit, 20);
        assert_eq!(s.preview_length, None);
        assert!(!s.images);
        assert_eq!(s.max_entry_size, Some(2 * 1024 * 1024));
        assert_eq!(
            display(&conn, def("max-entry-size").unwrap()).unwrap(),
            "2M"
        );
    }

    /// Every setting shown goes back in unchanged, as a script saving and
    /// restoring settings needs.
    #[test]
    fn displayed_values_set_back_unchanged() {
        let conn = db::open_in_memory().unwrap();
        let size = def("max-entry-size").unwrap();
        for input in ["2K", "1537", "1G", "off", "100000"] {
            set(&conn, size, input).unwrap();
            let before = get_raw(&conn, size.name).unwrap();
            let shown = display(&conn, size).unwrap();
            set(&conn, size, &shown).unwrap();
            assert_eq!(
                get_raw(&conn, size.name).unwrap(),
                before,
                "{input} → {shown}"
            );
        }
        // The default, never set.
        let fresh = db::open_in_memory().unwrap();
        let shown = display(&fresh, size).unwrap();
        set(&fresh, size, &shown).unwrap();
        assert_eq!(
            Settings::load(&fresh).unwrap().max_entry_size,
            Some(DEFAULT_MAX_ENTRY_SIZE)
        );
    }

    #[test]
    fn rejects_bad_values() {
        assert!(normalize(def("history-limit").unwrap(), "0").is_err());
        assert!(normalize(def("history-limit").unwrap(), "off").is_err());
        assert!(normalize(def("history-limit").unwrap(), "18446744073709551615").is_err());
        assert!(normalize(def("preview-length").unwrap(), "1000000001").is_err());
        assert!(normalize(def("preview-length").unwrap(), "1000000000").is_ok());
        assert!(normalize(def("images-support").unwrap(), "yes").is_err());
        assert!(normalize(def("max-entry-size").unwrap(), "lots").is_err());
        assert_eq!(
            normalize(
                def("max-entry-size").unwrap(),
                def("max-entry-size").unwrap().default
            )
            .unwrap(),
            DEFAULT_MAX_ENTRY_SIZE.to_string()
        );
    }
}
