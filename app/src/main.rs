// Hide the console window in release builds.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod config;
mod logging;
mod paths;

use std::time::Duration;

use anyhow::{Context, Result};

slint::include_modules!();

/// When set to a number of milliseconds, the window closes itself after that
/// delay. Used by CI to check that the window can be opened.
const EXIT_AFTER_MS_ENV: &str = "DISKMATE_EXIT_AFTER_MS";

fn main() -> Result<()> {
    let _log_guard = logging::init(&paths::logs_dir()?)?;
    tracing::info!(version = env!("CARGO_PKG_VERSION"), "diskmate starting");

    let config = config::Config::load_or_create(&paths::config_file()?)?;
    tracing::info!(
        language = ?config.language,
        exclude_dirs = config.exclude_dirs.len(),
        "loaded config"
    );

    let window = AppWindow::new().context("cannot create the main window")?;

    if let Some(delay) = exit_after() {
        tracing::info!(?delay, "window will close automatically");
        slint::Timer::single_shot(delay, || {
            if let Err(err) = slint::quit_event_loop() {
                tracing::error!(%err, "cannot quit the event loop");
            }
        });
    }

    window.run().context("UI event loop failed")?;

    tracing::info!("diskmate exiting");
    Ok(())
}

fn exit_after() -> Option<Duration> {
    let value = std::env::var(EXIT_AFTER_MS_ENV).ok()?;
    match value.trim().parse() {
        Ok(ms) => Some(Duration::from_millis(ms)),
        Err(_) => {
            tracing::warn!(%value, "ignoring invalid {EXIT_AFTER_MS_ENV}");
            None
        }
    }
}
