//! Administrator rights before reading a whole drive (the space map's
//! "Read", a scan on the disks page, a folder row that needs one of them).
//!
//! With the rights the master file table is read in seconds; without them
//! every folder is read in turn, which can take minutes. So the rights are
//! settled before reading, not offered afterwards:
//!
//! - diskmate runs as administrator, or its helper is running: read the
//!   MFT, nothing asked;
//! - "Always ask for administrator rights before reading a whole drive" is
//!   on (Settings): the UAC prompt comes at once;
//! - otherwise a dialog asks: authorize (UAC) or read folder by folder.
//!
//! A refused UAC prompt reads folder by folder and says why. The rights
//! last as long as the helper (see [`crate::elevated`]); nothing here
//! changes that.

use std::cell::{Cell, RefCell};

use slint::ComponentHandle;

use crate::exec::Elevator;
use crate::{elevated, AppWindow};

/// What to do when a whole drive is to be read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Before {
    /// The rights are there: read the MFT.
    Read,
    /// Show the UAC prompt at once (the setting is on).
    Authorize,
    /// Ask the user first.
    Ask,
}

/// What the reading can count on, and why.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Access {
    /// Administrator rights, or nothing to ask for (the drive is not NTFS,
    /// the data was made up): nothing to say about the way it was read.
    #[default]
    Granted,
    /// The user chose to read folder by folder: after the reading, the
    /// page offers "Authorize and read again".
    Skipped,
    /// The UAC prompt was refused: read folder by folder, saying why.
    Refused,
}

/// The way to go, from whether diskmate has the rights right now and the
/// "always ask for the rights first" setting.
pub fn before_reading(has_rights: bool, always_authorize: bool) -> Before {
    if has_rights {
        Before::Read
    } else if always_authorize {
        Before::Authorize
    } else {
        Before::Ask
    }
}

/// The reading after the UAC prompt: with the rights, or folder by folder
/// because they were refused.
pub fn after_authorizing(granted: bool) -> Access {
    if granted {
        Access::Granted
    } else {
        Access::Refused
    }
}

/// Whether diskmate can read the MFT now without a prompt.
pub fn has_rights() -> bool {
    diskmate_actions::is_elevated() || elevated::is_running()
}

type Wait = Box<dyn FnOnce(&AppWindow)>;
type Go = Box<dyn FnOnce(&AppWindow, Access)>;

/// A reading waiting for the dialog or the UAC prompt.
struct Pending {
    wait: Wait,
    go: Go,
}

thread_local! {
    static ALWAYS: Cell<bool> = const { Cell::new(false) };
    static PENDING: RefCell<Option<Pending>> = const { RefCell::new(None) };
}

/// The "always ask for the rights first" setting (from `config.toml`).
pub fn set_always_authorize(on: bool) {
    ALWAYS.with(|a| a.set(on));
}

/// Wires up the dialog's buttons.
pub fn install(window: &AppWindow) {
    let weak = window.as_weak();
    window.on_read_ask_authorize(move || {
        if let Some(w) = weak.upgrade() {
            w.set_read_ask_open(false);
            authorize(&w);
        }
    });
    let weak = window.as_weak();
    window.on_read_ask_walk(move || {
        if let Some(w) = weak.upgrade() {
            w.set_read_ask_open(false);
            if let Some(p) = take() {
                tracing::info!("reading folder by folder, as chosen");
                (p.go)(&w, Access::Skipped);
            }
        }
    });
    window.on_read_ask_cancel(|| {
        take();
    });
}

fn take() -> Option<Pending> {
    PENDING.with(|p| p.borrow_mut().take())
}

/// Reads a whole drive once the rights are settled: `go` runs with what
/// the reading can count on; `wait` runs first when the UAC prompt is
/// about to show, so the page can say so. Nothing runs if the user closes
/// the dialog, or while another reading waits for it.
pub fn then_read(
    w: &AppWindow,
    wait: impl FnOnce(&AppWindow) + 'static,
    go: impl FnOnce(&AppWindow, Access) + 'static,
) {
    let before = before_reading(has_rights(), ALWAYS.with(Cell::get));
    if before == Before::Read {
        go(w, Access::Granted);
        return;
    }
    let busy = PENDING.with(|p| {
        let mut p = p.borrow_mut();
        if p.is_some() {
            return true;
        }
        *p = Some(Pending {
            wait: Box::new(wait),
            go: Box::new(go),
        });
        false
    });
    if busy {
        return;
    }
    match before {
        Before::Authorize => authorize(w),
        _ => w.set_read_ask_open(true),
    }
}

/// Shows the UAC prompt on a worker thread, then goes on with the pending
/// reading: from the MFT, or folder by folder if the prompt was refused.
fn authorize(w: &AppWindow) {
    let wait = PENDING.with(|p| {
        p.borrow_mut()
            .as_mut()
            .map(|p| std::mem::replace(&mut p.wait, Box::new(|_| {})))
    });
    let Some(wait) = wait else { return };
    wait(w);
    let weak = w.as_weak();
    std::thread::spawn(move || {
        let granted = match elevated::Shared.ensure() {
            Ok(()) => true,
            Err(err) => {
                tracing::info!(%err, "no administrator rights; reading folder by folder");
                false
            }
        };
        let _ = weak.upgrade_in_event_loop(move |w| {
            if let Some(p) = take() {
                (p.go)(&w, after_authorizing(granted));
            }
        });
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rights_already_there_ask_nothing() {
        assert_eq!(before_reading(true, false), Before::Read);
        assert_eq!(before_reading(true, true), Before::Read);
    }

    #[test]
    fn the_setting_skips_the_dialog() {
        assert_eq!(before_reading(false, true), Before::Authorize);
    }

    #[test]
    fn otherwise_the_user_is_asked() {
        assert_eq!(before_reading(false, false), Before::Ask);
    }

    #[test]
    fn a_refused_prompt_reads_folder_by_folder() {
        assert_eq!(after_authorizing(true), Access::Granted);
        assert_eq!(after_authorizing(false), Access::Refused);
    }
}
