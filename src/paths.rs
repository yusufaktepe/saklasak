//! Filesystem locations used by saklasak.
//!
//! Data lives under `$XDG_DATA_HOME/saklasak` (default `~/.local/share/saklasak`)
//! and the daemon socket under `$XDG_RUNTIME_DIR`. `SAKLASAK_DATA_DIR` and
//! `SAKLASAK_SOCKET` override both, which tests and multi-profile setups use.

use std::env;
use std::path::PathBuf;

use anyhow::{Context, Result};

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
        let socket = match env::var_os("SAKLASAK_SOCKET") {
            Some(path) => PathBuf::from(path),
            None => runtime_dir().join("saklasak.sock"),
        };
        Self::new(data_dir, socket)
    }

    /// Build paths rooted at `data_dir`, creating the directories if needed.
    pub fn new(data_dir: PathBuf, socket: PathBuf) -> Result<Self> {
        let images = data_dir.join("images");
        std::fs::create_dir_all(&images)
            .with_context(|| format!("cannot create {}", images.display()))?;
        Ok(Self {
            database: data_dir.join("saklasak.db"),
            images,
            socket,
            data_dir,
        })
    }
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
