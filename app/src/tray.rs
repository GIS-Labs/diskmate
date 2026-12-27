//! The Windows side of running in the background: the notification area
//! (tray) icon with its menu and notifications, the single-instance lock,
//! and the list of fixed drives.
//!
//! The icon belongs to a hidden window that diskmate creates on the UI
//! thread; winit's event loop already dispatches every message of that
//! thread, so the window needs no loop of its own. The same window is how a
//! second copy of diskmate finds the first one and asks it to show itself.
//!
//! Notifications are the tray icon's own balloon notifications, which
//! Windows 10 and 11 show as regular toasts. Unlike toasts sent through
//! WinRT they need no Start-menu shortcut with an app ID, so the portable
//! copy shows them too, and clicking one comes back to the icon's window.
//!
//! Window messages arrive inside winit's dispatch, so every event is handed
//! to the UI through [`slint::invoke_from_event_loop`] instead of calling
//! into Slint from the window procedure.

/// What the user did with the tray icon.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(not(windows), allow(dead_code))]
pub enum TrayEvent {
    /// Clicked the icon or chose "Open diskmate".
    Open,
    /// Chose "Scan now".
    Scan,
    /// Chose "Settings".
    Settings,
    /// Chose "Quit".
    Quit,
    /// Clicked the low-space notification.
    NotificationClicked,
    /// diskmate was started again; the running copy should come forward.
    OtherInstance,
}

/// Menu texts in the interface language.
#[derive(Debug, Clone)]
#[cfg_attr(not(windows), allow(dead_code))]
pub struct Labels {
    pub open: String,
    pub scan: String,
    pub settings: String,
    pub quit: String,
}

pub use platform::{claim_instance, fixed_drive_roots, wake_running_instance, Tray};

#[cfg(windows)]
mod platform {
    #![allow(unsafe_code)]

    use std::cell::RefCell;
    use std::path::PathBuf;
    use std::ptr::{null, null_mut};
    use std::rc::Rc;
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::time::Duration;

    use anyhow::{bail, Result};
    use windows_sys::Win32::Foundation::{
        CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, HANDLE, HWND, LPARAM, LRESULT, POINT,
        WPARAM,
    };
    use windows_sys::Win32::Storage::FileSystem::{GetDriveTypeW, GetLogicalDrives};
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::System::Threading::CreateMutexW;
    use windows_sys::Win32::UI::Shell::{
        Shell_NotifyIconW, NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_SHOWTIP, NIF_TIP, NIIF_LARGE_ICON,
        NIIF_RESPECT_QUIET_TIME, NIIF_USER, NIM_ADD, NIM_DELETE, NIM_MODIFY, NIM_SETVERSION,
        NOTIFYICONDATAW, NOTIFYICON_VERSION_4,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        AllowSetForegroundWindow, AppendMenuW, CreateIconFromResourceEx, CreatePopupMenu,
        CreateWindowExW, DefWindowProcW, DestroyIcon, DestroyMenu, DestroyWindow, FindWindowW,
        GetCursorPos, GetSystemMetrics, GetWindowThreadProcessId, PostMessageW, RegisterClassW,
        RegisterWindowMessageW, SetForegroundWindow, SetMenuDefaultItem, TrackPopupMenuEx, HICON,
        MF_SEPARATOR, MF_STRING, SM_CXICON, SM_CXSMICON, TPM_NONOTIFY, TPM_RETURNCMD,
        TPM_RIGHTBUTTON, WM_APP, WM_CLOSE, WM_CONTEXTMENU, WM_NULL, WNDCLASSW, WS_EX_TOOLWINDOW,
        WS_POPUP,
    };

    use super::{Labels, TrayEvent};

    /// Class of the hidden window; a second copy finds the first by it.
    const CLASS_NAME: &str = "diskmate.background";
    /// Named mutex that marks a running copy in this logon session.
    const INSTANCE_MUTEX: &str = "Local\\diskmate.instance";

    /// Messages from the tray icon.
    const WM_TRAY: u32 = WM_APP + 1;
    /// A second copy asks this one to show its window.
    const WM_SHOW_INSTANCE: u32 = WM_APP + 2;

    // Tray icon events (version 4), the low word of `lParam` of `WM_TRAY`.
    const NIN_SELECT: u32 = 0x0400;
    const NIN_KEYSELECT: u32 = 0x0401;
    const NIN_BALLOONUSERCLICK: u32 = 0x0405;

    const MENU_OPEN: usize = 1;
    const MENU_SCAN: usize = 2;
    const MENU_SETTINGS: usize = 3;
    const MENU_QUIT: usize = 4;

    const DRIVE_FIXED: u32 = 3;
    const ICON_ID: u32 = 1;

    /// Broadcast when Explorer (re)starts the taskbar; icons must be added
    /// again then.
    static TASKBAR_CREATED: AtomicU32 = AtomicU32::new(0);

    /// The app logo pre-rendered at the sizes Windows asks for at common
    /// scale factors.
    const ICONS: [(i32, &[u8]); 6] = [
        (16, include_bytes!("../assets/tray-16.png")),
        (20, include_bytes!("../assets/tray-20.png")),
        (24, include_bytes!("../assets/tray-24.png")),
        (32, include_bytes!("../assets/tray-32.png")),
        (40, include_bytes!("../assets/tray-40.png")),
        (48, include_bytes!("../assets/tray-48.png")),
    ];

    struct State {
        hwnd: HWND,
        icon: HICON,
        large_icon: HICON,
        labels: Labels,
        tip: String,
        /// The user wants the icon shown.
        wanted: bool,
        /// The icon is in the notification area right now.
        added: bool,
        handler: Rc<dyn Fn(TrayEvent)>,
    }

    thread_local! {
        static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
    }

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(std::iter::once(0)).collect()
    }

    /// Copies `text` into a fixed-size, NUL-terminated buffer, cutting it
    /// short if needed.
    fn fill(buffer: &mut [u16], text: &str) {
        let max = buffer.len().saturating_sub(1);
        let mut n = 0;
        for unit in text.encode_utf16().take(max) {
            buffer[n] = unit;
            n += 1;
        }
        // Do not leave half of a surrogate pair at the end.
        if n > 0 && (0xD800..0xDC00).contains(&buffer[n - 1]) {
            n -= 1;
        }
        buffer[n..].fill(0);
    }

    fn load_icon(size: i32) -> HICON {
        let (_, png) = ICONS
            .iter()
            .find(|(s, _)| *s >= size)
            .unwrap_or(&ICONS[ICONS.len() - 1]);
        // SAFETY: `png` is a complete PNG image that outlives the call;
        // Windows copies it into the new icon.
        unsafe {
            CreateIconFromResourceEx(
                png.as_ptr(),
                png.len() as u32,
                1,
                0x0003_0000,
                size,
                size,
                0,
            )
        }
    }

    fn icon_data(state: &State) -> NOTIFYICONDATAW {
        // SAFETY: NOTIFYICONDATAW is plain data; all-zero is a valid value.
        let mut data: NOTIFYICONDATAW = unsafe { std::mem::zeroed() };
        data.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
        data.hWnd = state.hwnd;
        data.uID = ICON_ID;
        data
    }

    /// Adds the icon to the notification area. Fails while the taskbar is
    /// not running yet (early at sign-in); `TaskbarCreated` retries.
    fn add_icon(state: &mut State) {
        let mut data = icon_data(state);
        data.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP | NIF_SHOWTIP;
        data.uCallbackMessage = WM_TRAY;
        data.hIcon = state.icon;
        fill(&mut data.szTip, &state.tip);
        // SAFETY: `data` is fully initialized and lives across the calls.
        let added = unsafe { Shell_NotifyIconW(NIM_ADD, &data) } != 0;
        if !added {
            tracing::info!("cannot add the tray icon yet; waiting for the taskbar");
            return;
        }
        data.Anonymous.uVersion = NOTIFYICON_VERSION_4;
        // SAFETY: as above.
        unsafe { Shell_NotifyIconW(NIM_SETVERSION, &data) };
        state.added = true;
    }

    fn remove_icon(state: &mut State) {
        if state.added {
            let data = icon_data(state);
            // SAFETY: `data` names the icon this window added.
            unsafe { Shell_NotifyIconW(NIM_DELETE, &data) };
            state.added = false;
        }
    }

    /// Sends `event` to the handler once the window procedure has returned.
    fn post(event: TrayEvent) {
        let queued = slint::invoke_from_event_loop(move || {
            let handler = STATE.with(|s| s.borrow().as_ref().map(|s| s.handler.clone()));
            if let Some(handler) = handler {
                handler(event);
            }
        });
        if let Err(err) = queued {
            tracing::warn!(%err, ?event, "cannot pass on a tray event");
        }
    }

    fn show_menu(hwnd: HWND) {
        let Some(labels) = STATE.with(|s| s.borrow().as_ref().map(|s| s.labels.clone())) else {
            return;
        };
        // SAFETY: the menu is created, used and destroyed here; the strings
        // live until `AppendMenuW` has copied them.
        let command = unsafe {
            let menu = CreatePopupMenu();
            if menu.is_null() {
                return;
            }
            for (id, text) in [
                (MENU_OPEN, &labels.open),
                (MENU_SCAN, &labels.scan),
                (MENU_SETTINGS, &labels.settings),
            ] {
                AppendMenuW(menu, MF_STRING, id, wide(text).as_ptr());
            }
            AppendMenuW(menu, MF_SEPARATOR, 0, null());
            AppendMenuW(menu, MF_STRING, MENU_QUIT, wide(&labels.quit).as_ptr());
            SetMenuDefaultItem(menu, MENU_OPEN as u32, 0);

            let mut point = POINT { x: 0, y: 0 };
            GetCursorPos(&mut point);
            // Without this the menu does not close when clicking elsewhere.
            SetForegroundWindow(hwnd);
            let command = TrackPopupMenuEx(
                menu,
                TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON,
                point.x,
                point.y,
                hwnd,
                null(),
            );
            PostMessageW(hwnd, WM_NULL, 0, 0);
            DestroyMenu(menu);
            command as usize
        };
        let event = match command {
            MENU_OPEN => TrayEvent::Open,
            MENU_SCAN => TrayEvent::Scan,
            MENU_SETTINGS => TrayEvent::Settings,
            MENU_QUIT => TrayEvent::Quit,
            _ => return,
        };
        post(event);
    }

    unsafe extern "system" fn window_proc(
        hwnd: HWND,
        message: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        match message {
            WM_TRAY => {
                match (lparam & 0xFFFF) as u32 {
                    NIN_SELECT | NIN_KEYSELECT => post(TrayEvent::Open),
                    NIN_BALLOONUSERCLICK => post(TrayEvent::NotificationClicked),
                    WM_CONTEXTMENU => show_menu(hwnd),
                    _ => {}
                }
                0
            }
            WM_SHOW_INSTANCE => {
                post(TrayEvent::OtherInstance);
                0
            }
            // The window lives as long as diskmate; a stray WM_CLOSE from
            // another program must not destroy it (and the icon with it).
            WM_CLOSE => 0,
            m if m != 0 && m == TASKBAR_CREATED.load(Ordering::Relaxed) => {
                STATE.with(|s| {
                    if let Some(state) = s.borrow_mut().as_mut() {
                        state.added = false;
                        if state.wanted {
                            add_icon(state);
                        }
                    }
                });
                0
            }
            // SAFETY: unhandled messages go to the default procedure with
            // their original arguments.
            _ => unsafe { DefWindowProcW(hwnd, message, wparam, lparam) },
        }
    }

    /// The hidden window with the tray icon. One per process, on the UI
    /// thread; dropping it removes the icon.
    pub struct Tray {
        hwnd: HWND,
    }

    impl Tray {
        /// Creates the hidden window, with the icon hidden. `handler` gets
        /// every [`TrayEvent`] on the UI thread.
        pub fn new(
            labels: Labels,
            tip: &str,
            handler: impl Fn(TrayEvent) + 'static,
        ) -> Result<Self> {
            if STATE.with(|s| s.borrow().is_some()) {
                bail!("the tray window already exists");
            }
            let class = wide(CLASS_NAME);
            // SAFETY: the class and window names are NUL-terminated and
            // live across the calls; the window procedure is a plain
            // function.
            let hwnd = unsafe {
                let instance = GetModuleHandleW(null());
                let mut class_info: WNDCLASSW = std::mem::zeroed();
                class_info.lpfnWndProc = Some(window_proc);
                class_info.hInstance = instance;
                class_info.lpszClassName = class.as_ptr();
                RegisterClassW(&class_info);
                TASKBAR_CREATED.store(
                    RegisterWindowMessageW(wide("TaskbarCreated").as_ptr()),
                    Ordering::Relaxed,
                );
                CreateWindowExW(
                    WS_EX_TOOLWINDOW,
                    class.as_ptr(),
                    wide("diskmate background").as_ptr(),
                    WS_POPUP,
                    0,
                    0,
                    0,
                    0,
                    null_mut(),
                    null_mut(),
                    instance,
                    null(),
                )
            };
            if hwnd.is_null() {
                bail!(
                    "cannot create the tray window: {}",
                    std::io::Error::last_os_error()
                );
            }
            // SAFETY: plain metric queries.
            let (small, large) =
                unsafe { (GetSystemMetrics(SM_CXSMICON), GetSystemMetrics(SM_CXICON)) };
            let state = State {
                hwnd,
                icon: load_icon(small.max(16)),
                large_icon: load_icon(large.max(32)),
                labels,
                tip: tip.to_string(),
                wanted: false,
                added: false,
                handler: Rc::new(handler),
            };
            STATE.with(|s| *s.borrow_mut() = Some(state));
            Ok(Self { hwnd })
        }

        fn with_state(&self, f: impl FnOnce(&mut State)) {
            STATE.with(|s| {
                if let Some(state) = s.borrow_mut().as_mut() {
                    f(state);
                }
            });
        }

        /// Shows or hides the icon.
        pub fn set_visible(&self, visible: bool) {
            self.with_state(|state| {
                state.wanted = visible;
                if visible && !state.added {
                    add_icon(state);
                } else if !visible {
                    remove_icon(state);
                }
            });
        }

        /// Sets the text shown when hovering over the icon (at most 127
        /// characters).
        pub fn set_tooltip(&self, tip: &str) {
            self.with_state(|state| {
                if state.tip == tip {
                    return;
                }
                state.tip = tip.to_string();
                if state.added {
                    let mut data = icon_data(state);
                    data.uFlags = NIF_TIP | NIF_SHOWTIP;
                    fill(&mut data.szTip, tip);
                    // SAFETY: `data` names this window's icon.
                    unsafe { Shell_NotifyIconW(NIM_MODIFY, &data) };
                }
            });
        }

        /// Shows a notification from the icon. Returns `false` when the
        /// icon is not shown, so nothing could be shown.
        pub fn notify(&self, title: &str, text: &str) -> bool {
            let mut shown = false;
            self.with_state(|state| {
                if !state.added {
                    return;
                }
                let mut data = icon_data(state);
                data.uFlags = NIF_INFO;
                fill(&mut data.szInfoTitle, title);
                fill(&mut data.szInfo, text);
                data.dwInfoFlags = NIIF_USER | NIIF_LARGE_ICON | NIIF_RESPECT_QUIET_TIME;
                data.hBalloonIcon = state.large_icon;
                // SAFETY: `data` names this window's icon.
                shown = unsafe { Shell_NotifyIconW(NIM_MODIFY, &data) } != 0;
            });
            shown
        }
    }

    impl Drop for Tray {
        fn drop(&mut self) {
            if let Some(mut state) = STATE.with(|s| s.borrow_mut().take()) {
                remove_icon(&mut state);
                // SAFETY: the icons were created by this module and are no
                // longer used by the (removed) tray icon.
                unsafe {
                    DestroyIcon(state.icon);
                    DestroyIcon(state.large_icon);
                }
            }
            // SAFETY: the window was created by `Tray::new` on this thread.
            unsafe { DestroyWindow(self.hwnd) };
        }
    }

    /// Marks this process as the running copy of diskmate until dropped.
    pub struct Instance(HANDLE);

    impl Drop for Instance {
        fn drop(&mut self) {
            // SAFETY: the handle came from `CreateMutexW`.
            unsafe { CloseHandle(self.0) };
        }
    }

    /// Claims the single-instance lock: `Ok(None)` when another copy of
    /// diskmate is running in this session.
    pub fn claim_instance() -> Result<Option<Instance>> {
        let name = wide(INSTANCE_MUTEX);
        // SAFETY: `name` is NUL-terminated; default security, not owned.
        let (handle, error) = unsafe {
            let handle = CreateMutexW(null(), 0, name.as_ptr());
            (handle, GetLastError())
        };
        if handle.is_null() {
            bail!(
                "cannot create the single-instance lock: {}",
                std::io::Error::from_raw_os_error(error as i32)
            );
        }
        if error == ERROR_ALREADY_EXISTS {
            // SAFETY: the handle came from `CreateMutexW` above.
            unsafe { CloseHandle(handle) };
            return Ok(None);
        }
        Ok(Some(Instance(handle)))
    }

    /// Asks the running copy to show its window and lets it come to the
    /// foreground. Waits up to three seconds for that copy's window, which
    /// may still be starting. Returns `false` if it was not found.
    pub fn wake_running_instance() -> bool {
        let class = wide(CLASS_NAME);
        for _ in 0..30 {
            // SAFETY: `class` is NUL-terminated; the other calls take the
            // window handle just found and a local out-parameter.
            let found = unsafe {
                let hwnd = FindWindowW(class.as_ptr(), null());
                if hwnd.is_null() {
                    false
                } else {
                    let mut pid = 0u32;
                    GetWindowThreadProcessId(hwnd, &mut pid);
                    if pid != 0 {
                        AllowSetForegroundWindow(pid);
                    }
                    PostMessageW(hwnd, WM_SHOW_INSTANCE, 0, 0) != 0
                }
            };
            if found {
                return true;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        false
    }

    /// Roots of the local fixed drives, e.g. `C:\`.
    pub fn fixed_drive_roots() -> Vec<PathBuf> {
        // SAFETY: no arguments.
        let mask = unsafe { GetLogicalDrives() };
        (0..26u8)
            .filter(|bit| mask & (1 << bit) != 0)
            .map(|bit| format!("{}:\\", (b'A' + bit) as char))
            .filter(|root| {
                // SAFETY: the root is NUL-terminated.
                unsafe { GetDriveTypeW(wide(root).as_ptr()) == DRIVE_FIXED }
            })
            .map(PathBuf::from)
            .collect()
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn fill_cuts_and_terminates() {
            let mut buffer = [0xFFFFu16; 4];
            fill(&mut buffer, "abcdef");
            assert_eq!(buffer, [b'a' as u16, b'b' as u16, b'c' as u16, 0]);
            fill(&mut buffer, "x");
            assert_eq!(buffer, [b'x' as u16, 0, 0, 0]);
        }

        #[test]
        fn fill_does_not_split_a_surrogate_pair() {
            let mut buffer = [0u16; 3];
            fill(&mut buffer, "a😀");
            assert_eq!(buffer, [b'a' as u16, 0, 0]);
        }

        #[test]
        fn icons_are_png_files() {
            for (_, png) in ICONS {
                assert_eq!(&png[..4], b"\x89PNG");
            }
        }
    }
}

#[cfg(not(windows))]
mod platform {
    //! Stand-ins so that the app builds and its tests run elsewhere.

    use std::path::PathBuf;

    use anyhow::Result;

    use super::{Labels, TrayEvent};

    pub struct Tray;

    impl Tray {
        pub fn new(
            _labels: Labels,
            _tip: &str,
            _handler: impl Fn(TrayEvent) + 'static,
        ) -> Result<Self> {
            Ok(Self)
        }
        pub fn set_visible(&self, _visible: bool) {}
        pub fn set_tooltip(&self, _tip: &str) {}
        pub fn notify(&self, _title: &str, _text: &str) -> bool {
            false
        }
    }

    pub struct Instance;

    pub fn claim_instance() -> Result<Option<Instance>> {
        Ok(Some(Instance))
    }

    pub fn wake_running_instance() -> bool {
        false
    }

    pub fn fixed_drive_roots() -> Vec<PathBuf> {
        vec![PathBuf::from("/")]
    }
}
