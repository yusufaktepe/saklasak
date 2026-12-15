//! saklasak: clipboard history manager for X11 and Wayland.

use std::process::ExitCode;

fn main() -> ExitCode {
    match saklasak::cli::run() {
        Ok(code) => code,
        // A closed pipe (`saklasak history | head`) is not an error.
        Err(e) if is_broken_pipe(&e) => ExitCode::SUCCESS,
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
