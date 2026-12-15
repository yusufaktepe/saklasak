//! Core data types shared by storage, clipboard backends and the CLI.

/// MIME type recorded for text entries.
pub const TEXT_MIME: &str = "text/plain";

/// Clipboard content: what is captured, stored and published.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Clip {
    Text(String),
    Image { mime: String, data: Vec<u8> },
}

impl Clip {
    /// Size of the content in bytes.
    pub fn size(&self) -> usize {
        match self {
            Clip::Text(t) => t.len(),
            Clip::Image { data, .. } => data.len(),
        }
    }

    /// The content's MIME type.
    pub fn mime(&self) -> &str {
        match self {
            Clip::Text(_) => TEXT_MIME,
            Clip::Image { mime, .. } => mime,
        }
    }
}

/// Entry kind as stored in the `entries.kind` column.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Text = 0,
    Image = 1,
}

impl Kind {
    pub fn from_i64(v: i64) -> Kind {
        if v == 1 { Kind::Image } else { Kind::Text }
    }
}

/// An entry's metadata plus a (possibly truncated) text preview.
#[derive(Debug, Clone)]
pub struct EntryInfo {
    pub id: i64,
    /// Position in the full history, 0 = newest.
    pub position: u64,
    pub kind: Kind,
    pub mime: String,
    pub size: u64,
    pub dims: Option<(u32, u32)>,
    pub favourite: bool,
    pub created: i64,
    /// Leading characters of the text, for text entries.
    pub text: Option<String>,
}
