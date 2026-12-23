//! Per-user locations for the mapping and log files.

use std::path::PathBuf;

pub const APP_NAME: &str = "X1 Syndicate";

/// `%APPDATA%\X1 Syndicate`, `~/Library/Application Support/X1 Syndicate`
/// or `~/.config/X1 Syndicate`; created on first use.
pub fn config_dir() -> PathBuf {
    let base = dirs::config_dir().unwrap_or_else(|| PathBuf::from("."));
    let dir = base.join(APP_NAME);
    let _ = std::fs::create_dir_all(&dir);
    dir
}

pub fn mapping_file() -> PathBuf {
    config_dir().join("x1_mapping.json")
}

pub fn log_file() -> PathBuf {
    config_dir().join("x1syndicate.log")
}
