// Hide the console window in release builds.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod autostart;
mod background;
mod component_store;
mod config;
mod disks_page;
mod elevated;
mod exec;
mod findings;
mod growth_page;
mod history;
mod logging;
mod low_space;
mod migrate_page;
mod overview;
mod paths;
mod preview;
mod preview_pages;
mod read_rights;
mod scan_job;
mod software_page;
mod sources;
mod space;
mod tray;
mod treemap;
mod ui;
mod when;
mod window;

use std::rc::Rc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use diskmate_rules::Lang;

slint::include_modules!();

/// When set to a number of milliseconds, the window closes itself after that
/// delay. Used by CI to check that the window can be opened.
const EXIT_AFTER_MS_ENV: &str = "DISKMATE_EXIT_AFTER_MS";

fn main() -> Result<()> {
    let started = Instant::now();
    let _log_guard = logging::init(&paths::logs_dir()?)?;
    let tray_start = autostart::tray_start(std::env::args());
    tracing::info!(
        version = env!("CARGO_PKG_VERSION"),
        tray_start,
        "diskmate starting"
    );

    // One copy per session: a second start brings the first one forward.
    let _instance = match tray::claim_instance() {
        Ok(Some(instance)) => Some(instance),
        Ok(None) => {
            if tray_start {
                tracing::info!("diskmate is already running");
            } else if tray::wake_running_instance() {
                tracing::info!("diskmate is already running; showed its window");
            } else {
                tracing::warn!("diskmate is already running, but its window was not found");
            }
            return Ok(());
        }
        Err(err) => {
            tracing::warn!(error = %format!("{err:#}"), "running without the single-instance lock");
            None
        }
    };

    let config_path = paths::config_file()?;
    let config = config::Config::load_or_create(&config_path)?;
    tracing::info!(
        language = ?config.language,
        theme = ?config.theme,
        exclude_dirs = config.exclude_dirs.len(),
        snapshot_keep = config.snapshot_keep,
        "loaded config"
    );

    window::select_backend()?;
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
    let store = Rc::new(config::Store::new(config, config_path));
    // Background first: the overview reads its low-space threshold.
    let background = background::install(&window, store.clone(), lang);
    ui::install(
        &window,
        ui::Options {
            lang,
            logs_dir: paths::logs_dir()?,
            journal_dir: paths::journal_dir()?,
            snapshots_dir: paths::snapshots_dir()?,
        },
        store.clone(),
    );
    window::install(&window, store);
    preview::apply(&window, lang);

    preview::measure(&window, started);

    if let Some(delay) = exit_after() {
        tracing::info!(?delay, "window will close automatically");
        let weak = window.as_weak();
        slint::Timer::single_shot(delay, move || {
            if let (Some(w), Ok(path)) = (weak.upgrade(), std::env::var(preview::SNAPSHOT_ENV)) {
                match preview::snapshot(&w, std::path::Path::new(&path)) {
                    Ok(()) => tracing::info!(%path, "snapshot saved"),
                    Err(err) => tracing::error!(error = %format!("{err:#}"), "no snapshot"),
                }
            }
            if let Err(err) = slint::quit_event_loop() {
                tracing::error!(%err, "cannot quit the event loop");
            }
        });
    }

    // A start with Windows shows only the tray icon, if there is one.
    if tray_start && background.tray_enabled() {
        tracing::info!("started in the tray");
    } else {
        window.show().context("cannot show the main window")?;
    }
    // Hiding the window to the tray must not end the loop; quitting is
    // explicit (`background::quit`, or the timer above).
    slint::run_event_loop_until_quit().context("UI event loop failed")?;
    window.hide().ok();
    drop(background);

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
