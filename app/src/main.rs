// Hide the console window in release builds.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod component_store;
mod config;
mod elevated;
mod exec;
mod findings;
mod history;
mod logging;
mod paths;
mod scan_job;
mod ui;

use std::time::Duration;

use anyhow::{Context, Result};
use diskmate_rules::Lang;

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
    let lang = ui_language(config.language);
    // Must come after the window exists. "en" selects the source strings.
    let locale = match lang {
        Lang::Zh => "zh_CN",
        Lang::En => "en",
    };
    if let Err(err) = slint::select_bundled_translation(locale) {
        tracing::warn!(locale, %err, "cannot select the UI translation");
    }
    tracing::info!(?lang, "UI language");
    ui::install(
        &window,
        ui::Options {
            lang,
            exclude_dirs: config.exclude_dirs.clone(),
            logs_dir: paths::logs_dir()?,
            journal_dir: paths::journal_dir()?,
        },
    );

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

/// The language for the interface and the rule texts: the configured one,
/// or Chinese when the system language is Chinese and English otherwise.
fn ui_language(configured: config::Language) -> Lang {
    match configured {
        config::Language::Zh => Lang::Zh,
        config::Language::En => Lang::En,
        config::Language::Auto => lang_for_locale(sys_locale::get_locale().as_deref()),
    }
}

fn lang_for_locale(locale: Option<&str>) -> Lang {
    match locale {
        Some(locale) if locale.to_ascii_lowercase().starts_with("zh") => Lang::Zh,
        _ => Lang::En,
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chinese_locales_pick_chinese() {
        assert_eq!(lang_for_locale(Some("zh-CN")), Lang::Zh);
        assert_eq!(lang_for_locale(Some("zh-Hans-CN")), Lang::Zh);
        assert_eq!(lang_for_locale(Some("ZH_tw")), Lang::Zh);
        assert_eq!(lang_for_locale(Some("en-US")), Lang::En);
        assert_eq!(lang_for_locale(Some("de-DE")), Lang::En);
        assert_eq!(lang_for_locale(None), Lang::En);
    }

    #[test]
    fn configured_language_wins() {
        assert_eq!(ui_language(config::Language::Zh), Lang::Zh);
        assert_eq!(ui_language(config::Language::En), Lang::En);
    }
}
