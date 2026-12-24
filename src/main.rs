//! saklasak: clipboard history manager for X11 and Wayland.

use std::process::ExitCode;

fn main() -> ExitCode {
    match saklasak::cli::run() {
        Ok(code) => code,
        // A closed pipe (`saklasak history | head`) is not an error. Only
        // stdout's: a broken pipe met elsewhere, such as the daemon closing
        // the connection before reading the request, is.
        Err(e) if is_broken_pipe(&e) && stdout_closed() => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("saklasak: {e:#}");
            ExitCode::FAILURE
        }
    }
}

fn is_broken_pipe(e: &anyhow::Error) -> bool {
    e.chain().any(|c| {
        c.downcast_ref::<std::io::Error>()
            .is_some_and(|io| io.kind() == std::io::ErrorKind::BrokenPipe)
    })
}

/// Whether stdout's reader has gone: poll reports an error, or a hang-up
/// for a socket, on the write end of a pipe nobody reads any more.
fn stdout_closed() -> bool {
    let mut fd = libc::pollfd {
        fd: libc::STDOUT_FILENO,
        events: libc::POLLOUT,
        revents: 0,
    };
    // SAFETY: one valid pollfd, and a zero timeout: it does not wait.
    let ready = unsafe { libc::poll(&mut fd, 1, 0) };
    ready == 1 && fd.revents & (libc::POLLERR | libc::POLLHUP) != 0
}
