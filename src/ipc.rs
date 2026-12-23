//! The CLI ↔ daemon protocol over a Unix socket.
//!
//! The CLI writes to the database itself; it only asks the daemon to change
//! the clipboard. Each connection carries one request line and one reply
//! line: `ok [detail]` or `err message`.

use std::io::{ErrorKind, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};

/// How long to wait for the daemon to take a request and reply.
const REPLY_TIMEOUT: Duration = Duration::from_secs(5);

/// A request from the CLI.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Request {
    /// Publish the newest entry of the active history.
    Sync,
    /// Clear the clipboard if the daemon owns it and the active history is
    /// empty.
    Clear,
    /// Check that the daemon runs; the reply names its backend.
    Ping,
    /// Shut the daemon down.
    Quit,
}

impl Request {
    pub fn as_str(self) -> &'static str {
        match self {
            Request::Sync => "sync",
            Request::Clear => "clear",
            Request::Ping => "ping",
            Request::Quit => "quit",
        }
    }

    pub fn parse(line: &str) -> Option<Self> {
        Some(match line.trim() {
            "sync" => Request::Sync,
            "clear" => Request::Clear,
            "ping" => Request::Ping,
            "quit" => Request::Quit,
            _ => return None,
        })
    }
}

/// Send a request. Returns `Ok(None)` when no daemon is listening, and the
/// reply's detail text on success.
pub fn send(socket: &Path, req: Request) -> Result<Option<String>> {
    let deadline = Instant::now() + REPLY_TIMEOUT;
    let no_answer = || {
        anyhow::anyhow!(
            "the daemon did not answer within {} seconds",
            REPLY_TIMEOUT.as_secs()
        )
    };
    let mut stream = match connect(socket, deadline) {
        Ok(s) => s,
        Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::ConnectionRefused) => {
            return Ok(None);
        }
        Err(e) if e.kind() == ErrorKind::TimedOut => return Err(no_answer()),
        Err(e) => return Err(e.into()),
    };
    // A zero timeout would mean none.
    let left = deadline
        .saturating_duration_since(Instant::now())
        .max(Duration::from_millis(1));
    stream.set_read_timeout(Some(left))?;
    stream.set_write_timeout(Some(left))?;
    let mut reply = String::new();
    let exchange = (|| {
        writeln!(stream, "{}", req.as_str())?;
        stream.shutdown(std::net::Shutdown::Write)?;
        (&stream).take(4096).read_to_string(&mut reply)
    })();
    match exchange {
        Ok(_) => {}
        // A timeout shows as "Resource temporarily unavailable" otherwise.
        Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {
            return Err(no_answer());
        }
        Err(e) => return Err(e).context("cannot talk to the daemon"),
    }
    let reply = reply.trim_end();
    match reply.split_once(' ').unwrap_or((reply, "")) {
        ("ok", detail) => Ok(Some(detail.to_string())),
        ("err", msg) => bail!("daemon: {msg}"),
        _ => bail!("daemon sent an invalid reply"),
    }
}

/// Connect to the daemon by the deadline. Connecting waits, with no limit of
/// its own, while the daemon's queue of connections not yet taken is full,
/// as when it is stopped or stuck and commands keep coming. The attempt runs
/// on a thread of its own, left to end with the command when it is given up;
/// a connection made after that is closed unused.
fn connect(socket: &Path, deadline: Instant) -> std::io::Result<UnixStream> {
    let (tx, rx) = std::sync::mpsc::channel();
    let path = socket.to_owned();
    std::thread::spawn(move || drop(tx.send(UnixStream::connect(path))));
    rx.recv_timeout(deadline.saturating_duration_since(Instant::now()))
        .unwrap_or_else(|_| Err(ErrorKind::TimedOut.into()))
}
