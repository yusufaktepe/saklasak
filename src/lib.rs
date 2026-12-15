//! saklasak library: storage, clipboard backends, daemon and CLI.
//!
//! The binary in `main.rs` is a thin wrapper around [`cli::run`].

pub mod cli;
pub mod clipboard;
pub mod daemon;
pub mod db;
pub mod format;
pub mod images;
pub mod ipc;
pub mod model;
pub mod paths;
pub mod settings;
pub mod store;
