//! Shared helpers for integration tests.
//!
//! Each test gets its own data directory and socket, and display tests get
//! their own X server or Wayland compositor, so tests can run in parallel
//! without touching the user's session.

#![allow(dead_code)]

pub mod display;
pub mod scenarios;
pub mod secret;

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

use tempfile::TempDir;

/// Path of the saklasak binary under test.
pub const BIN: &str = env!("CARGO_BIN_EXE_saklasak");

/// An isolated saklasak environment: data directory, socket and the display
/// variables to pass to every process.
pub struct Env {
    pub dir: TempDir,
    pub vars: Vec<(String, String)>,
}

impl Env {
    /// An environment without any display.
    pub fn new() -> Self {
        Self::with_vars(Vec::new())
    }

    pub fn with_vars(display_vars: Vec<(String, String)>) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let mut vars = vec![
            (
                "SAKLASAK_DATA_DIR".to_string(),
                dir.path().join("data").display().to_string(),
            ),
            (
                "SAKLASAK_SOCKET".to_string(),
                dir.path().join("saklasak.sock").display().to_string(),
            ),
        ];
        vars.extend(display_vars);
        Self { dir, vars }
    }

    /// A command running `program` inside this environment.
    pub fn command(&self, program: &str) -> Command {
        let mut cmd = Command::new(program);
        for var in [
            "DISPLAY",
            "WAYLAND_DISPLAY",
            "SAKLASAK_BACKEND",
            "SAKLASAK_WAYLAND_PROTOCOL",
        ] {
            cmd.env_remove(var);
        }
        cmd.envs(self.vars.iter().map(|(k, v)| (k, v)));
        cmd
    }

    /// Run saklasak with `args` and stdin `input`.
    pub fn run_with(&self, args: &[&str], input: &[u8]) -> Output {
        let mut child = self
            .command(BIN)
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child.stdin.take().unwrap().write_all(input).unwrap();
        child.wait_with_output().unwrap()
    }

    /// Run saklasak, assert success and return stdout.
    pub fn ok(&self, args: &[&str]) -> String {
        self.ok_with(args, b"")
    }

    pub fn ok_with(&self, args: &[&str], input: &[u8]) -> String {
        let out = self.run_with(args, input);
        assert!(
            out.status.success(),
            "saklasak {args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    }

    /// Run saklasak, assert failure and return stderr.
    pub fn fail(&self, args: &[&str]) -> String {
        let out = self.run_with(args, b"");
        assert!(
            !out.status.success(),
            "saklasak {args:?} unexpectedly succeeded"
        );
        String::from_utf8(out.stderr).unwrap()
    }

    /// Store text and return its ID.
    pub fn add(&self, text: &str) -> String {
        self.ok(&["add", text]).trim().to_string()
    }

    /// Start the daemon and wait until it answers.
    pub fn daemon(&self) -> Daemon {
        let log = self.dir.path().join("daemon.log");
        let child = self
            .command(BIN)
            .args(["daemon", "-v"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(std::fs::File::create(&log).unwrap())
            .spawn()
            .unwrap();
        let mut daemon = Daemon { child, log };
        wait_until("the daemon to start", || {
            if let Ok(Some(status)) = daemon.child.try_wait() {
                panic!("daemon exited with {status}:\n{}", daemon.log());
            }
            self.ok(&["status"]).contains("daemon: running")
        });
        daemon
    }

    /// History rows, newest first, as printed by `history --raw`.
    pub fn previews(&self) -> Vec<String> {
        self.ok(&["history", "--raw"])
            .lines()
            .map(str::to_string)
            .collect()
    }
}

/// A running daemon, killed when dropped.
pub struct Daemon {
    child: Child,
    log: PathBuf,
}

impl Daemon {
    pub fn log(&self) -> String {
        std::fs::read_to_string(&self.log).unwrap_or_default()
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Poll `cond` until it holds, panicking after a timeout.
pub fn wait_until(what: &str, mut cond: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        if cond() {
            return;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    panic!("timed out waiting for {what}");
}

/// Whether every program is on PATH. When one is missing the test is
/// skipped, unless SAKLASAK_REQUIRE_DISPLAY_TESTS is set (as in CI).
pub fn have_tools(tools: &[&str]) -> bool {
    let path = std::env::var_os("PATH").unwrap_or_default();
    let missing: Vec<_> = tools
        .iter()
        .filter(|t| !std::env::split_paths(&path).any(|dir| dir.join(t).is_file()))
        .collect();
    if missing.is_empty() {
        return true;
    }
    if std::env::var_os("SAKLASAK_REQUIRE_DISPLAY_TESTS").is_some() {
        panic!("required test tools are missing: {missing:?}");
    }
    eprintln!("skipping: missing {missing:?}");
    false
}

/// A PNG header for a `w`×`h` image followed by `padding` filler bytes.
/// saklasak reads only the header, so this is a valid image for it.
pub fn png(w: u32, h: u32, padding: usize) -> Vec<u8> {
    let mut v = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR".to_vec();
    v.extend_from_slice(&w.to_be_bytes());
    v.extend_from_slice(&h.to_be_bytes());
    v.extend_from_slice(&[8, 6, 0, 0, 0, 0, 0, 0, 0]);
    v.extend((0..padding).map(|i| (i * 7 % 251) as u8));
    v
}

/// Write `data` to a file in `dir` and return its path.
pub fn write_file(dir: &Path, name: &str, data: &[u8]) -> PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, data).unwrap();
    path
}
