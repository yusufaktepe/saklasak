//! Filesystem locations used by saklasak.
//!
//! Data lives under `$XDG_DATA_HOME/saklasak` (default `~/.local/share/saklasak`)
//! and the daemon socket under `$XDG_RUNTIME_DIR`. `SAKLASAK_DATA_DIR` and
//! `SAKLASAK_SOCKET` override both, which tests and multi-profile setups use.

use std::env;
use std::path::PathBuf;

use anyhow::{Context, Result, bail};

/// Resolved locations of the database, image directory and IPC socket.
#[derive(Debug, Clone)]
pub struct Paths {
    pub data_dir: PathBuf,
    pub database: PathBuf,
    pub images: PathBuf,
    pub socket: PathBuf,
}

impl Paths {
    /// Resolve paths from the environment and create the data directories.
    pub fn from_env() -> Result<Self> {
        let data_dir = match env::var_os("SAKLASAK_DATA_DIR") {
            Some(dir) => PathBuf::from(dir),
            None => xdg_data_home()?.join("saklasak"),
        };
        Self::new(data_dir, Self::socket_from_env())
    }

    /// The daemon socket's path from the environment. Unlike the data
    /// directories, nothing is created: `quit` must reach the daemon even
    /// when they cannot be.
    pub fn socket_from_env() -> PathBuf {
        match env::var_os("SAKLASAK_SOCKET") {
            Some(path) => PathBuf::from(path),
            None => runtime_dir().join("saklasak.sock"),
        }
    }

    /// Build paths rooted at `data_dir`, creating the directories if needed.
    ///
    /// The data directory is private (mode 0700): clipboard history often
    /// holds passwords that slipped past the sensitive-content check, tokens
    /// and other secrets.
    pub fn new(data_dir: PathBuf, socket: PathBuf) -> Result<Self> {
        let images = data_dir.join("images");
        if let Some(parent) = data_dir.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("cannot create {}", parent.display()))?;
        }
        make_private_dir(&data_dir)?;
        make_private_dir(&images)?;
        Ok(Self {
            database: data_dir.join("saklasak.db"),
            images,
            socket,
            data_dir,
        })
    }
}

/// Create `dir` with mode 0700, or remove group and other access from an
/// existing one (created by an older version, for example).
fn make_private_dir(dir: &std::path::Path) -> Result<()> {
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
    let created = std::fs::DirBuilder::new().mode(0o700).create(dir);
    match created {
        Ok(()) => return Ok(()),
        Err(e) if e.kind() != std::io::ErrorKind::AlreadyExists => {
            return Err(e).with_context(|| format!("cannot create {}", dir.display()));
        }
        Err(_) => {}
    }
    // Whatever else is there, such as a file named by mistake in
    // SAKLASAK_DATA_DIR, is not ours to change. A symlink to a directory is.
    let meta = std::fs::metadata(dir)?;
    if !meta.is_dir() {
        bail!("{} is not a directory", dir.display());
    }
    let mode = meta.permissions().mode();
    if mode & 0o077 != 0 {
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(mode & 0o700))
            .with_context(|| format!("cannot restrict access to {}", dir.display()))?;
    }
    Ok(())
}

fn xdg_data_home() -> Result<PathBuf> {
    if let Some(dir) = env::var_os("XDG_DATA_HOME").filter(|d| !d.is_empty()) {
        return Ok(PathBuf::from(dir));
    }
    let home = env::var_os("HOME").context("neither XDG_DATA_HOME nor HOME is set")?;
    Ok(PathBuf::from(home).join(".local/share"))
}

/// `$XDG_RUNTIME_DIR`, or a per-user directory in /tmp when it is unset.
fn runtime_dir() -> PathBuf {
    match env::var_os("XDG_RUNTIME_DIR").filter(|d| !d.is_empty()) {
        Some(dir) => PathBuf::from(dir),
        None => {
            // SAFETY: getuid has no preconditions and cannot fail.
            let uid = unsafe { libc::getuid() };
            PathBuf::from(format!("/tmp/saklasak-{uid}"))
        }
    }
}
