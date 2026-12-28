//! Running in the background: the tray icon and its menu, closing to the
//! tray, the low-space check and starting with Windows.
//!
//! The settings live in `config.toml` (tray, close to tray, threshold) and
//! the registry (starting with Windows); the `BackgroundSettings` Slint
//! global is the interface the settings page uses to show and change them.
//!
//! Costs while idle: one Slint timer that fires every
//! [`CHECK_INTERVAL`](crate::low_space::CHECK_INTERVAL) and reads the free
//! space of the fixed drives. A hidden window is not drawn, and nothing is
//! scanned.

use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak as RcWeak};

use diskmate_rules::Lang;
use slint::winit_030::WinitWindowAccessor;
use slint::{CloseRequestResponse, ComponentHandle, Timer, TimerMode, Weak};

use crate::config::Store;
use crate::findings::format_bytes;
use crate::low_space::{self, Alert, DriveSpace, CHECK_INTERVAL};
use crate::tray::{Labels, Tray, TrayEvent};
use crate::{autostart, ui, AppWindow, BackgroundSettings};

/// The tray tooltip holds at most this many UTF-16 units.
const TOOLTIP_MAX: usize = 127;

/// Keeps the tray icon and the check timer alive; dropping it removes the
/// icon.
pub struct Background {
    inner: Rc<Inner>,
}

struct Inner {
    window: Weak<AppWindow>,
    store: Rc<Store>,
    lang: Lang,
    tray: Option<Tray>,
    timer: Timer,
    alert: Cell<Alert>,
    /// The page the last notification leads to when clicked.
    target: Rc<Cell<i32>>,
}

thread_local! {
    /// The running background, for [`notify`].
    static CURRENT: RefCell<RcWeak<Inner>> = const { RefCell::new(RcWeak::new()) };
}

/// Shows a Windows notification from the tray icon; clicking it opens
/// page `target` (see `ui::page`). Returns whether it was shown (there is
/// no tray icon when the tray is turned off).
pub fn notify(title: &str, text: &str, target: i32) -> bool {
    CURRENT.with(|c| {
        let Some(inner) = c.borrow().upgrade() else {
            return false;
        };
        let Some(tray) = &inner.tray else {
            return false;
        };
        if !inner.store.get().tray {
            return false;
        }
        inner.target.set(target);
        tray.notify(title, text)
    })
}

impl Background {
    /// Whether the tray icon is on, so the window may stay hidden.
    pub fn tray_enabled(&self) -> bool {
        self.inner.tray.is_some() && self.inner.store.get().tray
    }
}

/// Creates the tray icon (if enabled), starts the low-space check and wires
/// up closing the window and the settings global.
pub fn install(window: &AppWindow, store: Rc<Store>, lang: Lang) -> Background {
    autostart::update_path();

    let target = Rc::new(Cell::new(ui::page::OVERVIEW));
    let tray = match Tray::new(
        labels(lang),
        "diskmate",
        on_tray_event(window.as_weak(), target.clone()),
    ) {
        Ok(tray) => Some(tray),
        Err(err) => {
            tracing::warn!(error = %format!("{err:#}"), "no tray icon");
            None
        }
    };
    let inner = Rc::new(Inner {
        window: window.as_weak(),
        store,
        lang,
        tray,
        timer: Timer::default(),
        alert: Cell::new(Alert::default()),
        target,
    });
    CURRENT.with(|c| *c.borrow_mut() = Rc::downgrade(&inner));

    install_close(window, &inner);
    install_settings(window, &inner);
    apply_tray(&inner);
    Background { inner }
}

fn labels(lang: Lang) -> Labels {
    let (open, scan, settings, quit) = match lang {
        Lang::Zh => ("打开 diskmate", "立即扫描", "设置", "退出"),
        Lang::En => ("Open diskmate", "Scan now", "Settings", "Quit"),
    };
    Labels {
        open: open.into(),
        scan: scan.into(),
        settings: settings.into(),
        quit: quit.into(),
    }
}

fn on_tray_event(weak: Weak<AppWindow>, target: Rc<Cell<i32>>) -> impl Fn(TrayEvent) + 'static {
    move |event| {
        tracing::info!(?event, "tray event");
        if event == TrayEvent::Quit {
            quit();
            return;
        }
        let Some(w) = weak.upgrade() else { return };
        show_window(&w);
        match event {
            TrayEvent::Open | TrayEvent::OtherInstance | TrayEvent::Quit => {}
            // Low space leads to the overview; a finished move to the
            // migration page.
            TrayEvent::NotificationClicked => match target.get() {
                ui::page::OVERVIEW => show_overview(&w),
                page => w.invoke_go(page),
            },
            TrayEvent::Scan => {
                if !w.get_scanning() && !w.get_exec_running() {
                    w.invoke_go(ui::page::CLEAN);
                    w.invoke_start_scan();
                }
            }
            TrayEvent::Settings => w.invoke_go(ui::page::SETTINGS),
        }
    }
}

/// The page a low-space notification leads to: the overview, with the
/// system drive's current free space.
fn show_overview(w: &AppWindow) {
    w.invoke_go(ui::page::OVERVIEW);
    ui::refresh_disk(w);
}

/// Shows the window (also when hidden to the tray or minimized) and brings
/// it to the front.
fn show_window(w: &AppWindow) {
    if let Err(err) = w.show() {
        tracing::warn!(%err, "cannot show the window");
    }
    w.window().set_minimized(false);
    w.window()
        .with_winit_window(|winit_window| winit_window.focus_window());
}

fn quit() {
    if let Err(err) = slint::quit_event_loop() {
        tracing::error!(%err, "cannot quit the event loop");
    }
}

/// Closing the window (title bar button, Alt+F4) quits, or hides the window
/// when closing to the tray is on and the tray icon is there to bring it
/// back.
fn install_close(window: &AppWindow, inner: &Rc<Inner>) {
    let to_tray = {
        let inner = Rc::downgrade(inner);
        move || {
            inner.upgrade().is_some_and(|inner| {
                let config = inner.store.get();
                config.tray && config.close_to_tray && inner.tray.is_some()
            })
        }
    };

    let hide = to_tray.clone();
    let weak = window.as_weak();
    window.on_close_window(move || {
        if hide() {
            if let Some(w) = weak.upgrade() {
                tracing::info!("hiding to the tray");
                if let Err(err) = w.hide() {
                    tracing::warn!(%err, "cannot hide the window");
                }
            }
        } else {
            quit();
        }
    });

    window.window().on_close_requested(move || {
        if to_tray() {
            tracing::info!("hiding to the tray");
        } else {
            quit();
        }
        CloseRequestResponse::HideWindow
    });
}

fn install_settings(window: &AppWindow, inner: &Rc<Inner>) {
    let settings = window.global::<BackgroundSettings>();

    let weak = Rc::downgrade(inner);
    settings.on_set_tray(move |on| {
        let Some(inner) = weak.upgrade() else { return };
        inner.store.update(|c| c.tray = on);
        if !on && autostart::is_enabled() {
            // A start with Windows shows only the tray icon; without it
            // there would be nothing to see.
            set_autostart(false);
        }
        apply_tray(&inner);
    });

    let weak = Rc::downgrade(inner);
    settings.on_set_close_to_tray(move |on| {
        let Some(inner) = weak.upgrade() else { return };
        inner.store.update(|c| {
            c.close_to_tray = on;
            if on {
                c.tray = true;
            }
        });
        apply_tray(&inner);
    });

    let weak = Rc::downgrade(inner);
    settings.on_set_autostart(move |on| {
        let Some(inner) = weak.upgrade() else { return };
        set_autostart(on);
        if on {
            inner.store.update(|c| c.tray = true);
        }
        apply_tray(&inner);
    });

    let weak = Rc::downgrade(inner);
    settings.on_set_low_space_gb(move |gb| {
        let Some(inner) = weak.upgrade() else { return };
        let gb = u64::try_from(gb).unwrap_or(0);
        inner.store.update(|c| c.low_space_gb = gb);
        // A new threshold starts a new episode: if the drive is below it,
        // say so once.
        let mut alert = inner.alert.get();
        alert.reset();
        inner.alert.set(alert);
        check(&inner);
        publish(&inner);
    });
}

fn set_autostart(on: bool) {
    match autostart::set_enabled(on) {
        Ok(()) => tracing::info!(on, "start with Windows changed"),
        Err(err) => {
            tracing::warn!(error = %format!("{err:#}"), on, "cannot change start with Windows")
        }
    }
}

/// Shows or hides the tray icon and starts or stops the check to match the
/// settings.
fn apply_tray(inner: &Rc<Inner>) {
    let on = inner.store.get().tray;
    if let Some(tray) = &inner.tray {
        tray.set_visible(on);
    }
    if on && inner.tray.is_some() {
        if !inner.timer.running() {
            let weak = Rc::downgrade(inner);
            inner
                .timer
                .start(TimerMode::Repeated, CHECK_INTERVAL, move || {
                    if let Some(inner) = weak.upgrade() {
                        check(&inner);
                    }
                });
            check(inner);
        }
    } else {
        inner.timer.stop();
    }
    publish(inner);
}

/// Shows the current settings in the `BackgroundSettings` global.
fn publish(inner: &Inner) {
    let Some(w) = inner.window.upgrade() else {
        return;
    };
    let config = inner.store.get();
    let settings = w.global::<BackgroundSettings>();
    settings.set_tray(config.tray);
    settings.set_close_to_tray(config.close_to_tray);
    settings.set_autostart(autostart::is_enabled());
    settings.set_low_space_gb(i32::try_from(config.low_space_gb).unwrap_or(i32::MAX));
}

/// Reads free space, updates the tooltip and notifies when the system drive
/// has dropped below the threshold.
fn check(inner: &Inner) {
    let Some(tray) = &inner.tray else { return };
    let drives = low_space::fixed_drives();
    let system = ui::system_root();
    let system_free = drives
        .iter()
        .find(|d| d.root == system)
        .map(|d| d.free)
        .or_else(|| diskmate_actions::available_space(&system).ok());
    tray.set_tooltip(&tooltip(inner.lang, &drives));

    if let Some(free) = system_free {
        let threshold = inner.store.get().low_space_gb;
        let mut alert = inner.alert.get();
        if alert.update(free, threshold) {
            inner.target.set(ui::page::OVERVIEW);
            let drive = system.display().to_string();
            let drive = drive.trim_end_matches('\\');
            let (title, text) = notification(inner.lang, drive, free, threshold);
            if tray.notify(&title, &text) {
                tracing::info!(free, threshold, "low-space notification shown");
            } else {
                // The icon is not in the notification area yet (taskbar
                // still starting); try again at the next check.
                tracing::info!("cannot show the low-space notification yet");
                alert.reset();
            }
        }
        inner.alert.set(alert);
    }
}

/// The tooltip: free space per fixed drive, as many as fit.
fn tooltip(lang: Lang, drives: &[DriveSpace]) -> String {
    let mut tip = String::from("diskmate");
    for drive in drives {
        let line = match lang {
            Lang::Zh => format!("\n{} 剩余 {}", drive.name(), format_bytes(drive.free)),
            Lang::En => format!("\n{} {} free", drive.name(), format_bytes(drive.free)),
        };
        if tip.encode_utf16().count() + line.encode_utf16().count() > TOOLTIP_MAX {
            break;
        }
        tip.push_str(&line);
    }
    tip
}

fn notification(lang: Lang, drive: &str, free: u64, threshold_gb: u64) -> (String, String) {
    let free = format_bytes(free);
    match lang {
        Lang::Zh => (
            format!("{} 盘空间不足", drive.trim_end_matches(':')),
            format!(
                "只剩 {free}，低于提醒值 {threshold_gb} GB。点这里打开 diskmate，看看能清理什么。"
            ),
        ),
        Lang::En => (
            format!("Drive {drive} is almost full"),
            format!(
                "Only {free} left, below your {threshold_gb} GB alert. Click to open diskmate and see what can be cleaned up."
            ),
        ),
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;
    use crate::low_space::GB;

    fn drive(letter: char, free: u64) -> DriveSpace {
        DriveSpace {
            root: PathBuf::from(format!("{letter}:\\")),
            free,
            total: 0,
        }
    }

    #[test]
    fn tooltip_lists_free_space_per_drive() {
        let drives = [drive('C', 12 * GB), drive('D', 300 * GB)];
        assert_eq!(
            tooltip(Lang::En, &drives),
            "diskmate\nC: 12.0 GB free\nD: 300 GB free"
        );
        assert!(tooltip(Lang::Zh, &drives).contains("C: 剩余 12.0 GB"));
    }

    #[test]
    fn tooltip_stays_within_the_limit() {
        let drives: Vec<_> = ('C'..='Z').map(|l| drive(l, 123 * GB)).collect();
        let tip = tooltip(Lang::En, &drives);
        assert!(tip.encode_utf16().count() <= TOOLTIP_MAX);
        assert!(tip.ends_with("free"), "whole lines only: {tip}");
    }

    #[test]
    fn notification_names_drive_free_space_and_threshold() {
        let (title, text) = notification(Lang::Zh, "C:", 15 * GB, 20);
        assert_eq!(title, "C 盘空间不足");
        assert!(text.contains("15.0 GB") && text.contains("20 GB"), "{text}");
        let (title, _) = notification(Lang::En, "C:", 15 * GB, 20);
        assert_eq!(title, "Drive C: is almost full");
    }
}
