//! Rendering entry lists for `history` and `search`.

use std::io::{self, Write};

use crate::format::{image_label, preview_full, preview_oneline};
use crate::model::{EntryInfo, Kind};

/// How to print a list of entries.
#[derive(Debug, Clone, Default)]
pub struct Style {
    /// Label rows with positions (`#3`) instead of IDs.
    pub use_index: bool,
    /// Oldest first.
    pub reverse: bool,
    /// Previews only, no labels.
    pub raw: bool,
    /// NUL-terminated rows.
    pub zero: bool,
    /// Keep line breaks in previews.
    pub full: bool,
    /// Preview length in characters; `None` shows the full text.
    pub preview: Option<u64>,
}

/// The preview of one entry.
pub fn preview(e: &EntryInfo, style: &Style) -> String {
    match e.kind {
        Kind::Image => image_label(&e.mime, e.size, e.dims, e.created),
        Kind::Text if style.full => preview_full(e.text.as_deref().unwrap_or(""), style.preview),
        Kind::Text => preview_oneline(e.text.as_deref().unwrap_or(""), style.preview),
    }
}

/// Print entries, one row each: `ID: preview`, with `★` before favourites.
pub fn print(mut entries: Vec<EntryInfo>, style: &Style) -> io::Result<()> {
    if style.reverse {
        entries.reverse();
    }
    let mut out = io::BufWriter::new(io::stdout().lock());
    let end = if style.zero { b'\0' } else { b'\n' };
    for e in &entries {
        if !style.raw {
            match style.use_index {
                true => write!(out, "#{}: ", e.position)?,
                false => write!(out, "{}: ", e.id)?,
            }
            if e.favourite {
                out.write_all("★ ".as_bytes())?;
            }
        }
        out.write_all(preview(e, style).as_bytes())?;
        out.write_all(&[end])?;
    }
    out.flush()
}
