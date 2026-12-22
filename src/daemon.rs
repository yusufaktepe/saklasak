//! The clipboard daemon.
//!
//! A single thread sleeps in `poll()` on three file descriptors: the display
//! connection, the IPC socket and a signalfd for SIGINT/SIGTERM/SIGHUP. It
//! uses no CPU while nothing happens. Paste requests for large content are
//! written from short-lived threads (Wayland) or chunk by chunk (X11 INCR).

use std::io::{BufRead, BufReader, ErrorKind, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::fs::DirBuilderExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use anyhow::{Context, Result, bail};

use crate::clipboard::{self, Backend, Event, Policy};
use crate::ipc::Request;
use crate::model::Clip;
use crate::paths::Paths;
use crate::store::{self, Store};

/// Log captures and skipped content (`saklasak daemon -v`).
static VERBOSE: AtomicBool = AtomicBool::new(false);

macro_rules! verbose {
    ($($arg:tt)*) => {
        if VERBOSE.load(Ordering::Relaxed) {
            eprintln!("saklasak: {}", format_args!($($arg)*));
        }
    };
}

/// How long the cleanup at startup waits for another program's lock.
const STARTUP_CLEANUP_WAIT: Duration = Duration::from_millis(250);

/// Run the daemon in the foreground until it is told to quit.
pub fn run(paths: &Paths, verbose: bool) -> Result<()> {
    VERBOSE.store(verbose, Ordering::Relaxed);
    return_large_buffers();
    // Block the signals before any thread exists so all threads inherit it.
    let signals = signal_fd()?;
    refuse_if_running(&paths.socket)?;
    let store = Store::open(paths)?;
    // Housekeeping that can wait for the next start: another program
    // holding the database, such as a long `saklasak compact`, must not keep
    // the daemon from starting, nor delay it by more than a brief write.
    store.conn.busy_timeout(STARTUP_CLEANUP_WAIT)?;
    let cleanup = store.cleanup_orphans();
    store.conn.busy_timeout(crate::db::BUSY_TIMEOUT)?;
    match cleanup {
        Ok((0, 0)) => {}
        Ok((files, rows)) => {
            verbose!("removed {files} unused image file(s) and {rows} broken entry(s)")
        }
        Err(e) => eprintln!("saklasak: skipped cleaning up unused images: {e:#}"),
    }
    crate::db::maybe_incremental_vacuum(&store.conn)?;
    let backend = clipboard::connect()?;
    // Listen only once ready to answer. A client connecting earlier would
    // wait for a reply until it gave up, which can take long when the
    // display server is still starting; with no socket yet it learns at once
    // that no daemon runs.
    let listener = bind(&paths.socket)?;
    eprintln!("saklasak: watching the clipboard ({})", backend.name());
    let result = Daemon {
        store,
        backend,
        listener,
        quit: false,
    }
    .run(signals);
    let _ = std::fs::remove_file(&paths.socket);
    result
}

/// Make glibc hand buffers over 128 KiB back to the system when they are
/// freed. By default it raises that threshold after the first large free
/// and keeps later ones for reuse, so one image capture would leave the
/// daemon holding a few times the image's size until it exits. This costs
/// about 1 ms of CPU per MiB captured, for fresh pages; text is unaffected.
/// `MALLOC_MMAP_THRESHOLD_`, when set, still wins. musl returns large
/// blocks on its own.
fn return_large_buffers() {
    #[cfg(target_env = "gnu")]
    if std::env::var_os("MALLOC_MMAP_THRESHOLD_").is_none() {
        // SAFETY: mallopt only adjusts allocator tuning; no thread exists yet.
        unsafe { libc::mallopt(libc::M_MMAP_THRESHOLD, 128 * 1024) };
    }
}

struct Daemon {
    store: Store,
    backend: Box<dyn Backend>,
    listener: UnixListener,
    quit: bool,
}

impl Daemon {
    fn run(&mut self, signals: OwnedFd) -> Result<()> {
        // The first pass reports the clipboard's state at startup: content
        // is captured, an empty clipboard gets the newest entry.
        let mut readable = false;
        while !self.quit {
            let policy = self.policy()?;
            for event in self.backend.after_poll(readable, &policy)? {
                if let Err(e) = self.on_event(event) {
                    eprintln!("saklasak: {e:#}");
                }
            }

            let display = self.backend.before_poll()?;
            let mut fds =
                [display, self.listener.as_raw_fd(), signals.as_raw_fd()].map(|fd| libc::pollfd {
                    fd,
                    events: libc::POLLIN,
                    revents: 0,
                });
            // SAFETY: `fds` is a valid array for the duration of the call.
            if unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as _, -1) } < 0 {
                let err = std::io::Error::last_os_error();
                if err.kind() == ErrorKind::Interrupted {
                    readable = false;
                    continue;
                }
                return Err(err.into());
            }
            readable = fds[0].revents != 0;
            if fds[2].revents != 0 {
                verbose!("signal received, exiting");
                break;
            }
            if fds[1].revents != 0 {
                self.accept_clients();
            }
        }
        Ok(())
    }

    /// Current capture policy from the settings.
    fn policy(&self) -> Result<Policy> {
        let s = self.store.settings()?;
        Ok(Policy {
            capture: !s.paused,
            images: s.images,
            max_size: s.max_entry_size,
        })
    }

    fn on_event(&mut self, event: Event) -> Result<()> {
        match event {
            Event::Copied(clip) => {
                let settings = self.store.settings()?;
                match store::prepare(clip, &settings, false) {
                    Err(why) => verbose!("skipped: {why}"),
                    Ok(clip) => {
                        let h = self.store.active_history()?;
                        let stored = self.store.add(&h, &clip)?;
                        verbose!(
                            "{} entry {} ({}, {} bytes)",
                            if stored.duplicate { "moved" } else { "stored" },
                            stored.id,
                            clip.mime(),
                            clip.size()
                        );
                        // Own the content so it survives the source app. The
                        // primary selection is left alone: copying in an app
                        // should not replace what is highlighted.
                        self.backend.publish(&clip, false)?;
                        crate::db::maybe_incremental_vacuum(&self.store.conn)?;
                    }
                }
            }
            Event::Ignored(why) => verbose!("skipped: {why}"),
            Event::Emptied => {
                if !self.store.settings()?.paused {
                    self.publish_newest(false)?;
                }
            }
        }
        Ok(())
    }

    /// Publish the newest entry of the active history, if there is one,
    /// also as the primary selection when `primary` is set and the entry is
    /// text. Middle-click pastes into text fields and terminals, so an image
    /// there would only replace the highlighted text with nothing to paste.
    fn publish_newest(&mut self, primary: bool) -> Result<()> {
        let h = self.store.active_history()?;
        if let Some(id) = self.store.top(&h)? {
            let clip = self.store.content(id)?;
            let primary = primary && matches!(clip, Clip::Text(_));
            self.backend.publish(&clip, primary)?;
            verbose!(
                "published entry {id} from history '{}'{}",
                h.name,
                if primary { " (and as primary)" } else { "" }
            );
        }
        Ok(())
    }

    fn accept_clients(&mut self) {
        loop {
            match self.listener.accept() {
                Ok((stream, _)) => {
                    if let Err(e) = self.serve_client(stream) {
                        eprintln!("saklasak: client request failed: {e:#}");
                    }
                }
                Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                Err(e) => {
                    eprintln!("saklasak: accept failed: {e}");
                    break;
                }
            }
        }
    }

    /// Read one request line and write one reply line.
    fn serve_client(&mut self, stream: UnixStream) -> Result<()> {
        stream.set_nonblocking(false)?;
        stream.set_read_timeout(Some(Duration::from_secs(1)))?;
        stream.set_write_timeout(Some(Duration::from_secs(1)))?;
        let mut line = String::new();
        BufReader::new(&stream).take(256).read_line(&mut line)?;
        if line.is_empty() {
            return Ok(()); // A liveness probe, such as a second daemon starting.
        }
        let reply = match Request::parse(&line) {
            None => "err unknown request".to_string(),
            Some(req) => match self.handle(req) {
                Ok(detail) if detail.is_empty() => "ok".to_string(),
                Ok(detail) => format!("ok {detail}"),
                Err(e) => format!("err {e:#}"),
            },
        };
        writeln!(&stream, "{reply}")?;
        Ok(())
    }

    fn handle(&mut self, req: Request) -> Result<String> {
        match req {
            // A command changed the newest entry; set-primary decides
            // whether it also becomes the primary selection.
            Request::Sync => {
                let primary = self.store.settings()?.set_primary;
                self.publish_newest(primary)?
            }
            Request::Clear => self.backend.clear()?,
            Request::Ping => return Ok(self.backend.name().to_string()),
            Request::Quit => self.quit = true,
        }
        Ok(String::new())
    }
}

/// Refuse to start if another daemon answers on the socket, before doing
/// any work: two daemons would clean up and capture for the same data.
fn refuse_if_running(path: &Path) -> Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)?;
        check_socket_dir(dir)?;
    }
    if UnixStream::connect(path).is_ok() {
        bail!("another saklasak daemon is already running");
    }
    Ok(())
}

/// Bind the IPC socket, refusing to start if another daemon answers on it:
/// one may have started since [`refuse_if_running`].
fn bind(path: &Path) -> Result<UnixListener> {
    let listener = match UnixListener::bind(path) {
        Ok(l) => l,
        Err(e) if e.kind() == ErrorKind::AddrInUse => {
            if UnixStream::connect(path).is_ok() {
                bail!("another saklasak daemon is already running");
            }
            // A stale socket left by a daemon that crashed.
            std::fs::remove_file(path)?;
            UnixListener::bind(path)?
        }
        Err(e) => return Err(e).with_context(|| format!("cannot bind {}", path.display())),
    };
    listener.set_nonblocking(true)?;
    Ok(listener)
}

/// Refuse a socket directory where another user could replace the socket,
/// such as a pre-created `/tmp/saklasak-UID` (the fallback when
/// `XDG_RUNTIME_DIR` is unset). Accepted: a directory we own that only we
/// can write to, or a sticky root-owned one like `/tmp`.
fn check_socket_dir(dir: &Path) -> Result<()> {
    use std::os::unix::fs::MetadataExt;
    let meta = std::fs::metadata(dir)?;
    // SAFETY: getuid has no preconditions and cannot fail.
    let uid = unsafe { libc::getuid() };
    let others_can_write = meta.mode() & 0o022 != 0;
    let sticky = meta.mode() & 0o1000 != 0;
    let safe = match meta.uid() {
        u if u == uid => !others_can_write,
        0 => !others_can_write || sticky,
        _ => false,
    };
    if !safe {
        bail!(
            "refusing to use socket directory {}: other users can write to it",
            dir.display()
        );
    }
    Ok(())
}

/// Block SIGINT, SIGTERM and SIGHUP and return a signalfd that reports them.
fn signal_fd() -> Result<OwnedFd> {
    // SAFETY: plain libc calls on a locally owned sigset; the returned fd is
    // checked before it is wrapped.
    unsafe {
        let mut mask: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&mut mask);
        for sig in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
            libc::sigaddset(&mut mask, sig);
        }
        if libc::pthread_sigmask(libc::SIG_BLOCK, &mask, std::ptr::null_mut()) != 0 {
            bail!("cannot block signals");
        }
        let fd: RawFd = libc::signalfd(-1, &mask, libc::SFD_NONBLOCK | libc::SFD_CLOEXEC);
        if fd < 0 {
            return Err(std::io::Error::last_os_error()).context("signalfd");
        }
        Ok(OwnedFd::from_raw_fd(fd))
    }
}
