//! Locations of diskmate's own files.

use std::path::PathBuf;

use anyhow::{Context, Result};

/// Environment variable that overrides the data directory (useful for tests
/// and portable setups).
pub const DATA_DIR_ENV: &str = "DISKMATE_DATA_DIR";

/// Root directory for diskmate's data: `%LOCALAPPDATA%/diskmate` by default.
pub fn data_dir() -> Result<PathBuf> {
    if let Some(dir) = std::env::var_os(DATA_DIR_ENV) {
        return Ok(PathBuf::from(dir));
    }
    let base = dirs::data_local_dir().context("cannot determine the local app data directory")?;
    Ok(base.join("diskmate"))
}

/// Directory for log files: `<data dir>/logs`.
pub fn logs_dir() -> Result<PathBuf> {
    Ok(data_dir()?.join("logs"))
}

/// Path of the config file: `<data dir>/config.toml`.
pub fn config_file() -> Result<PathBuf> {
    Ok(data_dir()?.join("config.toml"))
}

/// Directory of the operation journal: `<data dir>/journal`, the same place
/// `diskmate_journal::Journal::default_dir` uses.
pub fn journal_dir() -> Result<PathBuf> {
    Ok(data_dir()?.join("journal"))
}

/// Directory of the growth-tracking snapshots: `<data dir>/snapshots`.
pub fn snapshots_dir() -> Result<PathBuf> {
    Ok(data_dir()?.join("snapshots"))
}
