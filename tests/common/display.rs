//! Private display servers and the clipboard command-line tools that drive
//! them: Xvfb with xclip, and headless sway with wl-clipboard.

use std::io::Write;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};

use tempfile::TempDir;

use super::secret::SecretSource;
use super::{Env, wait_until};

/// A display a test can copy to and paste from.
pub trait Display {
    /// Environment variables that point clients at this display.
    fn vars(&self) -> Vec<(String, String)>;
    /// Start a client that owns the clipboard with `data` as `mime` until
    /// it is dropped or loses ownership.
    fn copy(&self, env: &Env, data: &[u8], mime: &str) -> Source;
    /// Paste `mime`; `None` when unavailable.
    fn paste(&self, env: &Env, mime: &str) -> Option<Vec<u8>>;
    /// Types offered by the current clipboard owner.
    fn types(&self, env: &Env) -> Vec<String>;
    /// Own the clipboard with `text`, marked by a password-manager hint.
    fn offer_secret(&self, text: &str, hint: &str) -> SecretSource;

    /// Paste the primary selection as text; `None` when nothing owns it.
    fn paste_primary(&self, env: &Env) -> Option<String>;

    fn paste_text(&self, env: &Env) -> Option<String> {
        self.paste(env, "text/plain;charset=utf-8")
            .map(|b| String::from_utf8(b).unwrap())
    }
}

/// A clipboard owner process, killed when dropped.
pub struct Source(Child);

impl Source {
    /// Whether the process has exited (for example after losing ownership).
    pub fn exited(&mut self) -> bool {
        matches!(self.0.try_wait(), Ok(Some(_)))
    }
}

impl Drop for Source {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn spawn_with_input(mut cmd: Command, data: &[u8]) -> Child {
    let mut child = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(data).unwrap();
    child
}

/// Run a clipboard tool and return its output, or `None` if it failed.
///
/// A paste waits for the owner, often the daemon under test, to send all of
/// its content: one that never finishes fails the test within 10 seconds,
/// instead of hanging it.
fn output(mut cmd: Command) -> Option<Vec<u8>> {
    let tool = cmd.get_program().to_string_lossy().into_owned();
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut stdout = child.stdout.take().unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut out = Vec::new();
        let _ = std::io::Read::read_to_end(&mut stdout, &mut out);
        let _ = tx.send(out);
    });
    let Ok(out) = rx.recv_timeout(std::time::Duration::from_secs(10)) else {
        let _ = child.kill();
        let _ = child.wait();
        panic!("{tool} did not finish within 10 seconds");
    };
    child.wait().unwrap().success().then_some(out)
}

// ----- X11 -----

/// A private Xvfb server, stopped when dropped.
pub struct Xvfb {
    child: Child,
    pub display: String,
}

impl Xvfb {
    pub fn start() -> Self {
        // Xvfb picks a free display itself and prints its number once ready
        // for clients, so tests running in parallel never share one.
        let mut child = Command::new("Xvfb")
            .args([
                "-displayfd",
                "1",
                "-nolisten",
                "tcp",
                "-screen",
                "0",
                "640x480x24",
            ])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let n = {
            // Read on a thread of its own, so an Xvfb stuck before it is ready
            // fails the test instead of hanging it.
            let stdout = child.stdout.take().unwrap();
            let (tx, rx) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                let mut n = String::new();
                let _ = std::io::BufRead::read_line(&mut std::io::BufReader::new(stdout), &mut n);
                let _ = tx.send(n);
            });
            match rx.recv_timeout(std::time::Duration::from_secs(10)) {
                Ok(n) if !n.trim().is_empty() => n.trim().to_string(),
                // Stopped however it failed: output ended is not always exited.
                result => {
                    let _ = child.kill();
                    let _ = child.wait();
                    match result {
                        Ok(_) => panic!("Xvfb did not start"),
                        Err(_) => panic!("Xvfb did not start within 10 seconds"),
                    }
                }
            }
        };
        Self {
            display: format!(":{n}"),
            child,
        }
    }
}

impl Drop for Xvfb {
    /// Stop Xvfb with SIGTERM: killed, it leaves its socket and lock file.
    /// One that does not end within 2 seconds is killed anyway, so a stuck
    /// server fails no test by hanging it.
    fn drop(&mut self) {
        // SAFETY: kill has no memory-safety preconditions.
        unsafe { libc::kill(self.child.id() as libc::pid_t, libc::SIGTERM) };
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while matches!(self.child.try_wait(), Ok(None)) {
            if std::time::Instant::now() > deadline {
                let _ = self.child.kill();
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let _ = self.child.wait();
    }
}

impl Display for Xvfb {
    fn vars(&self) -> Vec<(String, String)> {
        vec![("DISPLAY".into(), self.display.clone())]
    }

    fn copy(&self, env: &Env, data: &[u8], mime: &str) -> Source {
        let mut cmd = env.command("xclip");
        // -quiet keeps xclip in the foreground so the test controls it.
        cmd.args(["-quiet", "-selection", "clipboard", "-t", mime, "-i"]);
        Source(spawn_with_input(cmd, data))
    }

    fn paste(&self, env: &Env, mime: &str) -> Option<Vec<u8>> {
        // xclip asks for exactly the target named; use UTF8_STRING for text.
        let target = if mime.starts_with("text/plain") {
            "UTF8_STRING"
        } else {
            mime
        };
        let mut cmd = env.command("xclip");
        cmd.args(["-o", "-selection", "clipboard", "-t", target]);
        output(cmd)
    }

    fn paste_primary(&self, env: &Env) -> Option<String> {
        let mut cmd = env.command("xclip");
        cmd.args(["-o", "-selection", "primary", "-t", "UTF8_STRING"]);
        output(cmd).map(|b| String::from_utf8(b).unwrap())
    }

    fn types(&self, env: &Env) -> Vec<String> {
        let out = self.paste(env, "TARGETS").unwrap_or_default();
        String::from_utf8_lossy(&out)
            .lines()
            .map(str::to_string)
            .collect()
    }

    fn offer_secret(&self, text: &str, hint: &str) -> SecretSource {
        SecretSource::x11(&self.display, text, hint)
    }
}

// ----- Wayland -----

/// A headless sway compositor with a private runtime directory.
pub struct Sway {
    child: Child,
    pub runtime: TempDir,
    pub socket: String,
}

impl Sway {
    pub fn start() -> Self {
        let runtime = tempfile::tempdir().unwrap();
        let config = runtime.path().join("sway.conf");
        std::fs::write(&config, "xwayland disable\n").unwrap();
        let child = Command::new("sway")
            .arg("-c")
            .arg(&config)
            .env_remove("DISPLAY")
            .env_remove("WAYLAND_DISPLAY")
            .env("XDG_RUNTIME_DIR", runtime.path())
            .env("WLR_BACKENDS", "headless")
            .env("WLR_LIBINPUT_NO_DEVICES", "1")
            .env("WLR_RENDERER", "pixman")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        // Made before waiting, so that a sway which never gets ready is
        // stopped on drop when the wait fails the test.
        let mut sway = Self {
            child,
            socket: String::new(),
            runtime,
        };
        wait_until("sway to start", || {
            let found = std::fs::read_dir(sway.runtime.path())
                .unwrap()
                .filter_map(|e| e.ok()?.file_name().into_string().ok())
                .find(|n| n.starts_with("wayland-") && !n.ends_with(".lock"));
            found.map(|n| sway.socket = n).is_some()
        });
        sway
    }

    /// Whether the compositor offers a global named `interface`.
    ///
    /// Asked on a thread of its own: a sway stuck in starting up after making
    /// its socket never answers, and then fails the test, stopped on drop,
    /// instead of hanging it.
    pub fn has_global(&self, interface: &str) -> bool {
        let socket = self.socket_path();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(super::secret::wayland_globals(&socket));
        });
        rx.recv_timeout(std::time::Duration::from_secs(10))
            .expect("sway did not answer within 10 seconds")
            .iter()
            .any(|g| g == interface)
    }

    pub fn socket_path(&self) -> PathBuf {
        self.runtime.path().join(&self.socket)
    }
}

impl Drop for Sway {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Display for Sway {
    fn vars(&self) -> Vec<(String, String)> {
        vec![
            ("WAYLAND_DISPLAY".into(), self.socket.clone()),
            (
                "XDG_RUNTIME_DIR".into(),
                self.runtime.path().display().to_string(),
            ),
        ]
    }

    fn copy(&self, env: &Env, data: &[u8], mime: &str) -> Source {
        let mut cmd = env.command("wl-copy");
        cmd.args(["--foreground", "--type", mime]);
        Source(spawn_with_input(cmd, data))
    }

    fn paste(&self, env: &Env, mime: &str) -> Option<Vec<u8>> {
        let mut cmd = env.command("wl-paste");
        cmd.args(["--no-newline", "--type", mime]);
        output(cmd)
    }

    fn paste_primary(&self, env: &Env) -> Option<String> {
        let mut cmd = env.command("wl-paste");
        cmd.args([
            "--primary",
            "--no-newline",
            "--type",
            "text/plain;charset=utf-8",
        ]);
        output(cmd).map(|b| String::from_utf8(b).unwrap())
    }

    fn types(&self, env: &Env) -> Vec<String> {
        let mut cmd = env.command("wl-paste");
        cmd.arg("--list-types");
        let out = output(cmd).unwrap_or_default();
        String::from_utf8_lossy(&out)
            .lines()
            .map(str::to_string)
            .collect()
    }

    fn offer_secret(&self, text: &str, hint: &str) -> SecretSource {
        SecretSource::wayland(self.socket_path(), text, hint)
    }
}
