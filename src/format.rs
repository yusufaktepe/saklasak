//! Human-readable formatting: sizes, timestamps and entry previews.

/// Format a byte count with binary units: `512 B`, `271 KiB`, `1.4 MiB`.
pub fn format_size(bytes: u64) -> String {
    const KIB: f64 = 1024.0;
    let b = bytes as f64;
    if bytes < 1024 {
        format!("{bytes} B")
    } else if b < KIB * KIB {
        format!("{} KiB", (b / KIB).round() as u64)
    } else if b < KIB * KIB * KIB {
        format!("{:.1} MiB", b / (KIB * KIB))
    } else {
        format!("{:.1} GiB", b / (KIB * KIB * KIB))
    }
}

/// Format a byte count exactly, as [`parse_size`] reads it back: in the
/// largest binary unit that divides it, such as `64M`, `2K` or `1537`.
pub fn format_size_exact(bytes: u64) -> String {
    for (unit, shift) in [('G', 30), ('M', 20), ('K', 10)] {
        if bytes != 0 && bytes.is_multiple_of(1 << shift) {
            return format!("{}{unit}", bytes >> shift);
        }
    }
    bytes.to_string()
}

/// Parse a size such as `4096`, `512K`, `10M`, `1G` (binary units; a
/// trailing `B` or `iB` is accepted). Returns `None` on malformed input.
pub fn parse_size(input: &str) -> Option<u64> {
    let s = input.trim();
    let s = s
        .strip_suffix("iB")
        .or_else(|| s.strip_suffix('B'))
        .unwrap_or(s);
    let (digits, mult) = match s.chars().last()? {
        'k' | 'K' => (&s[..s.len() - 1], 1u64 << 10),
        'm' | 'M' => (&s[..s.len() - 1], 1 << 20),
        'g' | 'G' => (&s[..s.len() - 1], 1 << 30),
        _ => (s, 1),
    };
    digits.trim().parse::<u64>().ok()?.checked_mul(mult)
}

/// Format a unix timestamp in local time as `YYYY-MM-DD HH:MM:SS`.
pub fn format_local_time(unix: i64) -> String {
    // `as _` takes the type from localtime_r's signature; naming
    // `libc::time_t` triggers a deprecation warning on musl targets.
    let t = unix as _;
    // SAFETY: `tm` is plain data; localtime_r only writes into it and returns
    // null on failure, which we check.
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    if unsafe { libc::localtime_r(&t, &mut tm) }.is_null() {
        return unix.to_string();
    }
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
        tm.tm_year + 1900,
        tm.tm_mon + 1,
        tm.tm_mday,
        tm.tm_hour,
        tm.tm_min,
        tm.tm_sec
    )
}

/// Current unix time in seconds.
pub fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// The label shown for an image entry:
/// `[[image/png; 271 KiB; 400 × 400 (2026-12-09 03:08:16)]]`.
pub fn image_label(mime: &str, size: u64, dims: Option<(u32, u32)>, created: i64) -> String {
    let dims = match dims {
        Some((w, h)) => format!("; {w} × {h}"),
        None => String::new(),
    };
    format!(
        "[[{mime}; {}{dims} ({})]]",
        format_size(size),
        format_local_time(created)
    )
}

/// A single-line text preview: line breaks (`\n`, `\r\n`, a lone `\r`, and
/// U+0085, U+2028, U+2029) become `↵`, tabs and other control characters
/// become spaces, and text longer than `max_chars` is cut with `…`.
pub fn preview_oneline(text: &str, max_chars: Option<u64>) -> String {
    preview(text, max_chars, true)
}

/// A multi-line preview: like [`preview_oneline`] but keeps line breaks.
pub fn preview_full(text: &str, max_chars: Option<u64>) -> String {
    preview(text, max_chars, false)
}

fn preview(text: &str, max_chars: Option<u64>, oneline: bool) -> String {
    let limit = max_chars.unwrap_or(u64::MAX);
    let line_break = if oneline { '↵' } else { '\n' };
    let mut out = String::with_capacity(text.len().min(1024));
    let mut chars = text.chars().peekable();
    let mut n = 0u64;
    while let Some(c) = chars.next() {
        // CRLF is one line break: its CR is dropped here, uncounted.
        if c == '\r' && chars.peek() == Some(&'\n') {
            continue;
        }
        if n >= limit {
            out.push('…');
            break;
        }
        n += 1;
        match c {
            // Line feed, a lone carriage return, and the Unicode line breaks
            // (next line, line and paragraph separators) are all shown as one
            // break: Pango breaks at some of them, so rofi, which keeps a row
            // one line tall, would hide the rest of the preview.
            '\n' | '\r' | '\u{85}' | '\u{2028}' | '\u{2029}' => out.push(line_break),
            c if c.is_control() => out.push(' '),
            c => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_sizes_read_back_unchanged() {
        for (bytes, shown) in [
            (64 << 20, "64M"),
            (2048, "2K"),
            (1537, "1537"),
            (1 << 30, "1G"),
            (3 << 29, "1536M"),
            (1, "1"),
        ] {
            assert_eq!(format_size_exact(bytes), shown);
            assert_eq!(parse_size(shown), Some(bytes));
        }
    }

    #[test]
    fn sizes() {
        assert_eq!(format_size(512), "512 B");
        assert_eq!(format_size(277_504), "271 KiB");
        assert_eq!(format_size(3 << 20), "3.0 MiB");
        assert_eq!(parse_size("10M"), Some(10 << 20));
        assert_eq!(parse_size("512KiB"), Some(512 << 10));
        assert_eq!(parse_size("4096"), Some(4096));
        assert_eq!(parse_size("x"), None);
    }

    #[test]
    fn previews() {
        assert_eq!(preview_oneline("a\nb\tc", None), "a↵b c");
        assert_eq!(preview_oneline("héllo world", Some(5)), "héllo…");
        assert_eq!(preview_full("a\r\nb", Some(10)), "a\nb");
    }

    #[test]
    fn previews_show_every_line_break() {
        // CRLF is one break; a lone CR no longer joins its lines.
        assert_eq!(preview_oneline("a\r\nb\rc", None), "a↵b↵c");
        assert_eq!(
            preview_oneline("a\u{85}b\u{2028}c\u{2029}d", None),
            "a↵b↵c↵d"
        );
        assert_eq!(preview_full("a\rb\u{2028}c", None), "a\nb\nc");
        // The CR of a CRLF is not counted against the length.
        assert_eq!(preview_oneline("a\r\nb", Some(2)), "a↵…");
        assert_eq!(preview_oneline("ab\r\n", Some(3)), "ab↵");
        // Other control characters, escape included, stay spaces.
        assert_eq!(preview_oneline("a\u{1b}[2Jb\x0bc", None), "a [2Jb c");
    }

    #[test]
    fn image_labels() {
        let label = image_label("image/png", 277_504, Some((400, 400)), 0);
        assert!(label.starts_with("[[image/png; 271 KiB; 400 × 400 ("));
        assert!(label.ends_with(")]]"));
    }
}
