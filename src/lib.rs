//! saklasak library: storage, clipboard backends, daemon and CLI.
//!
//! The binary in `main.rs` is a thin wrapper around [`cli::run`].

pub mod db;
pub mod format;
pub mod paths;
pub mod settings;
