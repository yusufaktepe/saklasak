//! Clipboard backends and the logic they share.
//!
//! A backend watches the CLIPBOARD selection, reads new content when another
//! client sets it, and serves content when saklasak owns the selection. The
//! daemon takes ownership after every capture, so the clipboard keeps its
//! content after the source application exits.

mod wayland;
mod x11;

use std::io::{ErrorKind, Read};
use std::os::fd::{AsFd, AsRawFd};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Result, bail};

use crate::model::Clip;

/// MIME type saklasak adds to its own offers so it can recognise them.
pub const OWN_MARKER: &str = "application/x-saklasak-owner";

/// Set by KeePassXC and other password managers; value `secret`.
const KDE_PASSWORD_HINT: &str = "x-kde-passwordManagerHint";
/// Marks concealed content (passwords) when present at all.
const CONCEALED_TYPE: &str = "application/x-nspasteboard-concealed-type";

/// Types file managers offer for copied or cut files.
const FILE_TYPES: &[&str] = &[
    "x-special/gnome-copied-files",
    "application/x-kde-cutselection",
    "text/uri-list",
];

/// Types that carry the formatting of copied text.
const RICH_TYPES: &[&str] = &["text/html", "text/rtf", "application/rtf", "text/richtext"];

/// Text targets, most preferred first. X11 atoms and MIME types mix freely
/// because XWayland and native clients offer both.
const TEXT_TYPES: &[&str] = &[
    "text/plain;charset=utf-8",
    "UTF8_STRING",
    "text/plain",
    "STRING",
    "TEXT",
];

/// How long to wait for a source application to deliver content.
pub const READ_TIMEOUT: Duration = Duration::from_secs(3);

/// What the daemon currently allows the backend to do.
#[derive(Debug, Clone, Copy)]
pub struct Policy {
    /// Capture new content (false while paused).
    pub capture: bool,
    /// Capture images.
    pub images: bool,
    /// Skip content larger than this.
    pub max_size: Option<u64>,
}

/// A clipboard change reported by a backend.
#[derive(Debug)]
pub enum Event {
    /// Another client set the clipboard to this content.
    Copied(Clip),
    /// Another client set the clipboard to content saklasak ignores
    /// (sensitive, unsupported or too large); it is left alone.
    Ignored(&'static str),
    /// Nobody owns the clipboard any more.
    Emptied,
}

/// Content saklasak offers while it owns the clipboard.
#[derive(Debug, Clone)]
pub struct Payload {
    /// MIME types / targets offered, excluding [`OWN_MARKER`].
    pub types: Vec<String>,
    pub data: Arc<[u8]>,
}

impl Payload {
    pub fn new(clip: &Clip) -> Self {
        match clip {
            Clip::Text(t) => Payload {
                types: TEXT_TYPES.iter().map(|s| s.to_string()).collect(),
                data: Arc::from(t.as_bytes()),
            },
            Clip::Image { mime, data } => Payload {
                types: vec![mime.clone()],
                data: Arc::from(data.as_slice()),
            },
        }
    }

    /// The bytes to send for type `ty`. X11's `STRING` is Latin-1 (ICCCM);
    /// every other text type gets the stored UTF-8.
    pub fn data_for(&self, ty: &str) -> Arc<[u8]> {
        match ty {
            "STRING" => Arc::from(to_latin1(&self.data)),
            _ => self.data.clone(),
        }
    }
}

/// Encode UTF-8 text as Latin-1; characters outside it become `?`.
pub fn to_latin1(utf8: &[u8]) -> Vec<u8> {
    String::from_utf8_lossy(utf8)
        .chars()
        .map(|c| u8::try_from(u32::from(c)).unwrap_or(b'?'))
        .collect()
}

/// Decode Latin-1, where every byte is the code point of the same value.
pub fn from_latin1(bytes: &[u8]) -> String {
    bytes.iter().map(|&b| char::from(b)).collect()
}

/// A clipboard backend driven by the daemon's poll loop.
pub trait Backend {
    /// Short name shown by `saklasak status`.
    fn name(&self) -> &'static str;
    /// Prepare to sleep; returns the file descriptor to poll for input, and
    /// whether events already read from it still wait, so poll must not block.
    fn before_poll(&mut self) -> Result<(std::os::fd::RawFd, bool)>;
    /// Handle input after poll; `readable` tells whether the fd was ready.
    /// Returns the clipboard changes found. To take over one with
    /// [`Backend::keep`], act on it before calling this again.
    fn after_poll(&mut self, readable: bool, policy: &Policy) -> Result<Vec<Event>>;
    /// Take ownership of the clipboard with this content, and of the
    /// primary selection too when `primary` is set. Without it, a primary
    /// selection saklasak already owns keeps its content.
    fn publish(&mut self, clip: &Clip, primary: bool) -> Result<()>;
    /// Publish to the clipboard in answer to the change [`Backend::after_poll`]
    /// last reported, unless it has changed again since: saving that change
    /// takes time, and taking over regardless would discard a newer copy.
    /// Files and rich text are left with their owner too: see
    /// [`stays_with_owner`].
    fn keep(&mut self, clip: &Clip) -> Result<()> {
        self.publish(clip, false)
    }
    /// Give up the clipboard and the primary selection, where saklasak
    /// owns them.
    fn clear(&mut self) -> Result<()>;
}

/// Connect to the display server. `SAKLASAK_BACKEND=x11|wayland` forces a
/// backend; otherwise Wayland is used when available, with X11 (for example
/// XWayland) as the fallback.
pub fn connect() -> Result<Box<dyn Backend>> {
    let forced = std::env::var("SAKLASAK_BACKEND").ok();
    let has = |var: &str| std::env::var_os(var).is_some_and(|v| !v.is_empty());
    match forced.as_deref() {
        Some("wayland") => return Ok(Box::new(wayland::Wayland::connect()?)),
        Some("x11") => return Ok(Box::new(x11::X11::connect()?)),
        Some(other) => bail!("unknown SAKLASAK_BACKEND '{other}' (use x11 or wayland)"),
        None => {}
    }
    if has("WAYLAND_DISPLAY") {
        match wayland::Wayland::connect() {
            Ok(b) => return Ok(Box::new(b)),
            Err(e) if has("DISPLAY") => {
                log!("saklasak: Wayland unavailable ({e:#}); falling back to X11");
            }
            Err(e) => return Err(e),
        }
    }
    if has("DISPLAY") {
        return Ok(Box::new(x11::X11::connect()?));
    }
    bail!("no display found: neither WAYLAND_DISPLAY nor DISPLAY is set")
}

/// What to read from an offer, given the types it advertises.
#[derive(Debug, PartialEq, Eq)]
pub enum Choice {
    /// Read this type and check whether its value is `secret`.
    CheckHint(&'static str),
    Sensitive,
    Text(String),
    Image(String),
    Nothing,
}

/// Pick the type to read. Text wins over images because applications that
/// offer both (office suites, browsers) usually mean the text.
pub fn choose(types: &[String], policy: &Policy, hint_checked: bool) -> Choice {
    let has = |t: &str| types.iter().any(|x| x == t);
    if has(CONCEALED_TYPE) {
        return Choice::Sensitive;
    }
    if has(KDE_PASSWORD_HINT) && !hint_checked {
        return Choice::CheckHint(KDE_PASSWORD_HINT);
    }
    // UTF8_STRING before the MIME type: GTK 3 on X11 ends the lines of the
    // latter with CRLF, whatever was copied.
    if has("UTF8_STRING") {
        return Choice::Text("UTF8_STRING".into());
    }
    // Then UTF-8 text by the spelling offered: that is the name to ask for.
    if let Some(t) = types.iter().find(|t| is_utf8_text(t)) {
        return Choice::Text(t.clone());
    }
    if let Some(t) = TEXT_TYPES.iter().find(|t| has(t)) {
        return Choice::Text(t.to_string());
    }
    if policy.images {
        if has("image/png") {
            return Choice::Image("image/png".into());
        }
        if let Some(t) = types.iter().find(|t| t.starts_with("image/")) {
            return Choice::Image(t.clone());
        }
    }
    Choice::Nothing
}

/// Whether content of these types is copied or cut files, or has formatting.
/// It is recorded as text (or an image), but left with its owner: taking over
/// would offer only that, and the files or formatting could not be pasted.
pub fn stays_with_owner(types: &[String]) -> bool {
    types
        .iter()
        .any(|t| FILE_TYPES.contains(&t.as_str()) || RICH_TYPES.contains(&t.as_str()))
}

/// Whether `t` is `text/plain;charset=utf-8` in any of the spellings MIME
/// allows: type and charset in any case, spaces around parameters, a quoted
/// value (RFC 2045, RFC 2046).
fn is_utf8_text(t: &str) -> bool {
    let mut parts = t.split(';');
    parts
        .next()
        .is_some_and(|base| base.trim().eq_ignore_ascii_case("text/plain"))
        && parts.any(|param| {
            param.split_once('=').is_some_and(|(name, value)| {
                name.trim().eq_ignore_ascii_case("charset")
                    && value.trim().trim_matches('"').eq_ignore_ascii_case("utf-8")
            })
        })
}

/// Whether a password-manager hint value marks the content as secret.
pub fn is_secret_hint(value: &[u8]) -> bool {
    value.trim_ascii() == b"secret"
}

/// Turn bytes read for a [`Choice`] into a clip.
pub fn to_clip(choice: &Choice, data: Vec<u8>) -> Option<Clip> {
    match choice {
        Choice::Text(t) if t == "STRING" => Some(Clip::Text(from_latin1(&data))),
        Choice::Text(_) => Some(Clip::Text(match String::from_utf8(data) {
            Ok(s) => s,
            Err(e) => String::from_utf8_lossy(e.as_bytes()).into_owned(),
        })),
        Choice::Image(mime) if !data.is_empty() => Some(Clip::Image {
            mime: mime.clone(),
            data,
        }),
        _ => None,
    }
}

/// Read new clipboard content offering `types`, using `read(type, max)` to
/// fetch the bytes of one type (`Ok(None)` when larger than `max`).
pub fn capture(
    types: &[String],
    policy: &Policy,
    mut read: impl FnMut(&str, Option<u64>) -> Result<Option<Vec<u8>>>,
) -> Result<Event> {
    let mut hint_checked = false;
    loop {
        let choice = choose(types, policy, hint_checked);
        let wanted = match &choice {
            Choice::CheckHint(hint) => {
                let value = read(hint, Some(256))?.unwrap_or_default();
                if is_secret_hint(&value) {
                    return Ok(Event::Ignored("sensitive content"));
                }
                hint_checked = true;
                continue;
            }
            Choice::Sensitive => return Ok(Event::Ignored("sensitive content")),
            Choice::Nothing => return Ok(Event::Ignored("no supported type")),
            Choice::Text(t) | Choice::Image(t) => t.clone(),
        };
        return Ok(match read(&wanted, policy.max_size)? {
            None => Event::Ignored("larger than max-entry-size"),
            Some(data) => match to_clip(&choice, data) {
                Some(clip) => Event::Copied(clip),
                None => Event::Ignored("empty content"),
            },
        });
    }
}

/// Read a pipe to EOF, giving up at `deadline` or past `max` bytes
/// (`Ok(None)` when too large). A capture passes one deadline to all its
/// reads, so together they cannot hold the daemon longer.
pub fn read_pipe(
    mut pipe: impl Read + AsFd,
    deadline: Instant,
    max: Option<u64>,
) -> Result<Option<Vec<u8>>> {
    let mut data = Vec::new();
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            bail!("timed out reading clipboard content");
        }
        if !wait_readable(pipe.as_fd().as_raw_fd(), left)? {
            continue;
        }
        match pipe.read(&mut buf) {
            Ok(0) => return Ok(Some(data)),
            Ok(n) => {
                data.extend_from_slice(&buf[..n]);
                if max.is_some_and(|m| data.len() as u64 > m) {
                    return Ok(None);
                }
            }
            Err(e) if e.kind() == ErrorKind::Interrupted => {}
            Err(e) => return Err(e.into()),
        }
    }
}

/// Wait until `fd` is readable or `timeout` passes. Returns readiness.
pub fn wait_readable(fd: std::os::fd::RawFd, timeout: Duration) -> Result<bool> {
    wait_fd(fd, libc::POLLIN, timeout)
}

/// Wait until `fd` reports one of `events` or `timeout` passes.
fn wait_fd(fd: std::os::fd::RawFd, events: libc::c_short, timeout: Duration) -> Result<bool> {
    let mut pfd = libc::pollfd {
        fd,
        events,
        revents: 0,
    };
    let ms = timeout.as_millis().min(i32::MAX as u128) as i32;
    // SAFETY: one valid pollfd for the duration of the call.
    let n = unsafe { libc::poll(&mut pfd, 1, ms) };
    if n < 0 {
        let err = std::io::Error::last_os_error();
        if err.kind() == ErrorKind::Interrupted {
            return Ok(false);
        }
        return Err(err.into());
    }
    Ok(n > 0)
}

/// How long a paste target may take to read what saklasak sends.
pub const WRITE_TIMEOUT: Duration = Duration::from_secs(10);

/// Write all of `data` to a pipe, giving up after `timeout` so a reader that
/// stalls cannot hold the writer (and its copy of the data) forever.
pub fn write_pipe(fd: std::os::fd::OwnedFd, data: &[u8], timeout: Duration) -> Result<()> {
    use std::io::Write;
    let raw = fd.as_raw_fd();
    // SAFETY: fcntl on a descriptor we own.
    unsafe {
        let flags = libc::fcntl(raw, libc::F_GETFL);
        libc::fcntl(raw, libc::F_SETFL, flags | libc::O_NONBLOCK);
    }
    let mut file = std::fs::File::from(fd);
    let deadline = Instant::now() + timeout;
    let mut rest = data;
    while !rest.is_empty() {
        match file.write(rest) {
            Ok(n) => rest = &rest[n..],
            Err(e) if e.kind() == ErrorKind::WouldBlock => {
                let left = deadline.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    bail!("paste target stopped reading");
                }
                wait_fd(raw, libc::POLLOUT, left)?;
            }
            Err(e) if e.kind() == ErrorKind::Interrupted => {}
            Err(e) => return Err(e.into()),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Reads given one deadline share it: a second read gets only what the
    /// first left, as a capture's reads must.
    #[test]
    fn reads_share_one_deadline() {
        let slow_pipe = || {
            let (reader, mut writer) = std::io::pipe().unwrap();
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(600));
                let _ = std::io::Write::write_all(&mut writer, b"done");
            });
            reader
        };
        let started = Instant::now();
        let deadline = started + Duration::from_secs(1);
        assert_eq!(
            read_pipe(slow_pipe(), deadline, None).unwrap().as_deref(),
            Some(&b"done"[..])
        );
        assert!(
            read_pipe(slow_pipe(), deadline, None).is_err(),
            "the second read had a deadline of its own"
        );
        let took = started.elapsed();
        assert!(took < Duration::from_millis(1300), "gave up after {took:?}");
    }

    fn types(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    const ALL: Policy = Policy {
        capture: true,
        images: true,
        max_size: None,
    };

    #[test]
    fn chooses_text_before_images() {
        let t = types(&["image/png", "text/plain", "UTF8_STRING"]);
        assert_eq!(choose(&t, &ALL, false), Choice::Text("UTF8_STRING".into()));
        let t = types(&["text/html", "image/jpeg", "image/png"]);
        assert_eq!(choose(&t, &ALL, false), Choice::Image("image/png".into()));
        let no_images = Policy {
            images: false,
            ..ALL
        };
        assert_eq!(choose(&t, &no_images, false), Choice::Nothing);
    }

    /// A charset is named in any case, and parameters may have spaces or
    /// quotes (RFC 2045). The type is read by the spelling offered.
    #[test]
    fn chooses_utf8_text_however_spelled() {
        for spelling in [
            "text/plain;charset=UTF-8",
            "text/plain; charset=utf-8",
            "Text/Plain;Charset=\"Utf-8\"",
        ] {
            let t = types(&["image/png", spelling]);
            assert_eq!(choose(&t, &ALL, false), Choice::Text(spelling.into()));
        }
        // Preferred to plain text, as the usual spelling is.
        let t = types(&["text/plain", "text/plain;charset=UTF-8"]);
        assert_eq!(
            choose(&t, &ALL, false),
            Choice::Text("text/plain;charset=UTF-8".into())
        );
        // Another charset is not UTF-8.
        let t = types(&["text/plain;charset=iso-8859-1"]);
        assert_eq!(choose(&t, &ALL, false), Choice::Nothing);
    }

    #[test]
    fn prefers_utf8_string_to_the_mime_type() {
        let t = types(&["text/plain;charset=utf-8", "UTF8_STRING", "text/plain"]);
        assert_eq!(choose(&t, &ALL, false), Choice::Text("UTF8_STRING".into()));
    }

    #[test]
    fn detects_sensitive_content() {
        let t = types(&["text/plain", KDE_PASSWORD_HINT]);
        assert_eq!(
            choose(&t, &ALL, false),
            Choice::CheckHint(KDE_PASSWORD_HINT)
        );
        assert_eq!(choose(&t, &ALL, true), Choice::Text("text/plain".into()));
        assert!(is_secret_hint(b"secret\n"));
        assert!(!is_secret_hint(b"public"));
        let t = types(&["text/plain", CONCEALED_TYPE]);
        assert_eq!(choose(&t, &ALL, false), Choice::Sensitive);
    }

    #[test]
    fn string_target_is_latin1() {
        assert_eq!(from_latin1(b"caf\xe9"), "café");
        assert_eq!(to_latin1("naïve ✓".as_bytes()), b"na\xefve ?");
        let clip = to_clip(&Choice::Text("STRING".into()), b"\xc0 la carte".to_vec());
        assert_eq!(clip, Some(Clip::Text("À la carte".into())));
        // UTF-8 targets are not reinterpreted.
        let clip = to_clip(&Choice::Text("UTF8_STRING".into()), "À".as_bytes().to_vec());
        assert_eq!(clip, Some(Clip::Text("À".into())));

        let p = Payload::new(&Clip::Text("café".into()));
        assert_eq!(&*p.data_for("STRING"), b"caf\xe9");
        assert_eq!(&*p.data_for("UTF8_STRING"), "café".as_bytes());
    }

    #[test]
    fn pipe_writes_finish_or_time_out() {
        // A reader that drains the pipe gets everything.
        let (mut reader, writer) = std::io::pipe().unwrap();
        let data = vec![7u8; 1 << 20];
        let expected = data.clone();
        let t = std::thread::spawn(move || write_pipe(writer.into(), &data, WRITE_TIMEOUT));
        let mut got = Vec::new();
        reader.read_to_end(&mut got).unwrap();
        t.join().unwrap().unwrap();
        assert_eq!(got, expected);

        // A reader that never reads makes the write give up.
        let (_reader, writer) = std::io::pipe().unwrap();
        let err = write_pipe(writer.into(), &[0; 1 << 20], Duration::from_millis(100));
        assert!(err.is_err());
    }
}
