//! The window itself: the custom title bar (drag, double-click, window
//! buttons) and the light or dark theme.
//!
//! The window has no system frame (`no-frame` in app-window.slint); the
//! title bar is drawn by diskmate and asks winit to move, resize, maximize
//! and minimize the window. winit gives a window without frame no resize
//! borders, so app-window.slint has thin areas along the edges for that.
//! Snapping by dragging to a screen edge and Win + Z keep working because
//! the drag is Windows' own caption drag. The snap layout flyout on
//! hovering the maximize button is not available: it needs the window
//! procedure to answer `WM_NCHITTEST` with `HTMAXBUTTON`, which winit gives
//! no access to.

use std::cell::Cell;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::{Duration, Instant};

use anyhow::Result;
use slint::winit_030::{winit, EventResult, WinitWindowAccessor};
use slint::ComponentHandle;

use crate::config::{self, Config};
use crate::{AppWindow, Theme};

/// Two presses on the title bar within this time maximize or restore.
const DOUBLE_CLICK: Duration = Duration::from_millis(500);

/// Selects Slint's backend (`SLINT_BACKEND` still applies). Without a frame
/// Windows drops the window's shadow and rounded corners; winit's
/// "undecorated shadow" keeps them.
pub fn select_backend() -> Result<()> {
    slint::BackendSelector::new()
        .with_winit_window_attributes_hook(|attributes| {
            #[cfg(windows)]
            let attributes = {
                use winit::platform::windows::WindowAttributesExtWindows;
                attributes.with_undecorated_shadow(true)
            };
            attributes
        })
        .select()
        .map_err(|err| anyhow::anyhow!("cannot start the UI backend: {err}"))
}

/// Wires up the title bar and the appearance menu. `config` is saved to
/// `config_path` when the theme changes.
pub fn install(window: &AppWindow, config: Config, config_path: PathBuf) {
    window.global::<Theme>().set_mode(config.theme.index());

    let weak = window.as_weak();
    let last_press: Rc<Cell<Option<Instant>>> = Rc::new(Cell::new(None));
    window.on_start_drag(move || {
        let Some(w) = weak.upgrade() else { return };
        let now = Instant::now();
        if last_press
            .replace(Some(now))
            .is_some_and(|then| now - then < DOUBLE_CLICK)
        {
            last_press.set(None);
            toggle_maximized(&w);
            return;
        }
        w.window().with_winit_window(|winit_window| {
            if let Err(err) = winit_window.drag_window() {
                tracing::debug!(%err, "cannot drag the window");
            }
        });
    });

    let weak = window.as_weak();
    window.on_start_resize(move |direction| {
        use winit::window::ResizeDirection;
        let Some(w) = weak.upgrade() else { return };
        let direction = match direction {
            0 => ResizeDirection::East,
            1 => ResizeDirection::North,
            2 => ResizeDirection::NorthEast,
            3 => ResizeDirection::NorthWest,
            4 => ResizeDirection::South,
            5 => ResizeDirection::SouthEast,
            6 => ResizeDirection::SouthWest,
            _ => ResizeDirection::West,
        };
        w.window().with_winit_window(|winit_window| {
            if let Err(err) = winit_window.drag_resize_window(direction) {
                tracing::debug!(%err, "cannot resize the window");
            }
        });
    });

    let weak = window.as_weak();
    window.on_toggle_maximize(move || {
        if let Some(w) = weak.upgrade() {
            toggle_maximized(&w);
        }
    });

    let weak = window.as_weak();
    window.on_minimize(move || {
        if let Some(w) = weak.upgrade() {
            w.window().set_minimized(true);
        }
    });

    window.on_close_window(|| {
        if let Err(err) = slint::quit_event_loop() {
            tracing::error!(%err, "cannot quit the event loop");
        }
    });

    let config = Rc::new(std::cell::RefCell::new(config));
    window.on_theme_picked(move |index| {
        let mut config = config.borrow_mut();
        config.theme = config::Theme::from_index(index);
        tracing::info!(theme = ?config.theme, "theme changed");
        if let Err(err) = config.save(&config_path) {
            tracing::warn!(error = %format!("{err:#}"), "cannot save the theme");
        }
    });

    // Window state and the system theme come from winit's events.
    let weak = window.as_weak();
    window.window().on_winit_window_event(move |window, event| {
        let Some(w) = weak.upgrade() else {
            return EventResult::Propagate;
        };
        match event {
            winit::event::WindowEvent::ThemeChanged(theme) => {
                w.global::<Theme>()
                    .set_system_dark(*theme == winit::window::Theme::Dark);
            }
            winit::event::WindowEvent::Resized(_) => w.set_window_maximized(window.is_maximized()),
            _ => {}
        }
        EventResult::Propagate
    });

    // The theme the window starts with, once winit has created it.
    let weak = window.as_weak();
    let started = slint::spawn_local(async move {
        let Some(w) = weak.upgrade() else { return };
        match w.window().winit_window().await {
            Ok(winit_window) => {
                if let Some(theme) = winit_window.theme() {
                    w.global::<Theme>()
                        .set_system_dark(theme == winit::window::Theme::Dark);
                }
            }
            Err(err) => tracing::debug!(%err, "no winit window"),
        }
    });
    if let Err(err) = started {
        tracing::debug!(%err, "cannot read the system theme");
    }
}

fn toggle_maximized(w: &AppWindow) {
    let maximized = !w.window().is_maximized();
    w.window().set_maximized(maximized);
    w.set_window_maximized(maximized);
}
