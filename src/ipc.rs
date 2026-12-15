//! The CLI ↔ daemon protocol over a Unix socket.
//!
//! The CLI writes to the database itself; it only asks the daemon to change
//! the clipboard. Each connection carries one request line and one reply
//! line: `ok [detail]` or `err message`.

use std::io::{ErrorKind, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::Duration;

use anyhow::{Result, bail};

/// A request from the CLI.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Request {
    /// Publish the newest entry of the active history.
    Sync,
    /// Clear the clipboard if the daemon owns it.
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
    let mut stream = match UnixStream::connect(socket) {
        Ok(s) => s,
        Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::ConnectionRefused) => {
            return Ok(None);
        }
        Err(e) => return Err(e.into()),
    };
    stream.set_read_timeout(Some(Duration::from_secs(5)))?;
    stream.set_write_timeout(Some(Duration::from_secs(5)))?;
    writeln!(stream, "{}", req.as_str())?;
    stream.shutdown(std::net::Shutdown::Write)?;
    let mut reply = String::new();
    stream.take(4096).read_to_string(&mut reply)?;
    let reply = reply.trim_end();
    match reply.split_once(' ').unwrap_or((reply, "")) {
        ("ok", detail) => Ok(Some(detail.to_string())),
        ("err", msg) => bail!("daemon: {msg}"),
        _ => bail!("daemon sent an invalid reply"),
    }
}
