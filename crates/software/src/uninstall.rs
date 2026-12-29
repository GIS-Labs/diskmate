//! Starting a program's own (interactive) uninstaller, or the system's
//! "Installed apps" page. diskmate never uninstalls anything silently:
//! both open a window in which the user decides.
//!
//! [`UninstallWatch`] decides, from what can be observed (the program's
//! registry entry, whether the uninstaller has exited), when an uninstall
//! is over.

use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::InstalledApp;

/// Why an uninstaller could not be started.
#[derive(Debug, thiserror::Error)]
pub enum UninstallError {
    /// The entry has no uninstall command and is not an MSI package.
    #[error("{0} has no uninstaller; remove it from Settings > Apps")]
    NoCommand(String),
    /// The uninstaller named by the entry does not exist.
    #[error("uninstaller not found: {}", .0.display())]
    NotFound(PathBuf),
    /// Windows refused to start it (the user cancelled the administrator
    /// prompt, for example).
    #[error("could not start {}: {message}", .program.display())]
    Launch { program: PathBuf, message: String },
    /// Not on Windows.
    #[error("uninstalling is only supported on Windows")]
    Unsupported,
}

/// A program and its arguments, as passed to the shell.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Launch {
    /// Full path of the program.
    pub program: PathBuf,
    /// Arguments, verbatim.
    pub args: String,
}

/// How [`launch_uninstaller`] would start this program's uninstaller.
///
/// MSI packages run `msiexec.exe /x {product code}` (it asks before
/// removing anything). Other programs run their `UninstallString`. Bare
/// program names (`MsiExec.exe`, `rundll32.exe`) are only taken from the
/// Windows system folder, never looked up elsewhere.
pub fn uninstall_launch(
    app: &InstalledApp,
    system_dir: Option<&Path>,
    exists: &dyn Fn(&Path) -> bool,
) -> Result<Launch, UninstallError> {
    if let (Some(code), Some(dir)) = (app.product_code(), system_dir) {
        return Ok(Launch {
            program: dir.join("msiexec.exe"),
            args: format!("/x {code}"),
        });
    }
    let command = app
        .uninstall_command
        .as_deref()
        .ok_or_else(|| UninstallError::NoCommand(app.name.clone()))?;
    let (program, args) = split_command(command, exists);
    let program = PathBuf::from(program);
    let program = if program.is_absolute() {
        program
    } else {
        match system_dir.map(|dir| dir.join(&program)) {
            Some(full) if exists(&full) => full,
            _ => return Err(UninstallError::NotFound(program)),
        }
    };
    if !exists(&program) {
        return Err(UninstallError::NotFound(program));
    }
    Ok(Launch {
        program,
        args: args.to_string(),
    })
}

/// Splits a command line into the program and the rest.
///
/// `"C:\x y\u.exe" /a` is split at the closing quote. Unquoted paths with
/// spaces are common in `UninstallString` (`C:\Program Files\X\u.exe /S`),
/// so for an unquoted command the shortest prefix ending in `.exe` that
/// exists is the program; failing that, the shortest prefix ending in
/// `.exe`; failing that, the first word.
pub fn split_command<'a>(command: &'a str, exists: &dyn Fn(&Path) -> bool) -> (&'a str, &'a str) {
    let command = command.trim();
    if let Some(rest) = command.strip_prefix('"') {
        return match rest.find('"') {
            Some(end) => (&rest[..end], rest[end + 1..].trim_start()),
            None => (rest, ""),
        };
    }
    let ends: Vec<usize> = command
        .char_indices()
        .filter(|&(_, c)| c == ' ')
        .map(|(i, _)| i)
        .chain(std::iter::once(command.len()))
        .collect();
    let is_exe = |s: &str| s.to_ascii_lowercase().ends_with(".exe");
    let pick = ends
        .iter()
        .find(|&&end| is_exe(&command[..end]) && exists(Path::new(&command[..end])))
        .or_else(|| ends.iter().find(|&&end| is_exe(&command[..end])))
        .or(ends.first())
        .copied()
        .unwrap_or(command.len());
    (&command[..pick], command[pick..].trim_start())
}

/// Starts the uninstaller of `app` (see [`uninstall_launch`]). Windows
/// shows the administrator prompt if the uninstaller needs one. Returns
/// once it has started, with a handle to wait for it.
pub fn launch_uninstaller(app: &InstalledApp) -> Result<Uninstaller, UninstallError> {
    let system_dir = diskmate_actions::system_dir();
    let launch = uninstall_launch(app, system_dir.as_deref(), &|p| p.exists())?;
    platform::shell_start(launch.program.as_os_str(), &launch.args)
        .map(|process| Uninstaller { process })
        .map_err(|message| UninstallError::Launch {
            program: launch.program.clone(),
            message,
        })
}

/// Opens Settings > Apps > Installed apps.
pub fn open_installed_apps_settings() -> Result<(), UninstallError> {
    const URI: &str = "ms-settings:appsfeatures";
    platform::shell_start(std::ffi::OsStr::new(URI), "")
        .map(drop)
        .map_err(|message| UninstallError::Launch {
            program: PathBuf::from(URI),
            message,
        })
}

/// A started uninstaller.
#[derive(Debug)]
pub struct Uninstaller {
    /// `None` when Windows did not hand out a process (an already running
    /// program took the request over, for example).
    process: Option<platform::Process>,
}

impl Uninstaller {
    /// Waits up to `timeout` for the uninstaller to exit; `true` once it
    /// has. Without a process to wait for, just sleeps and says `false`.
    ///
    /// Many uninstallers copy themselves to a temporary folder, start the
    /// copy and exit at once, so an exit alone does not mean the uninstall
    /// is over: see [`UninstallWatch`].
    pub fn wait(&self, timeout: Duration) -> bool {
        match &self.process {
            Some(process) => process.wait(timeout),
            None => {
                std::thread::sleep(timeout);
                false
            }
        }
    }
}

/// How long an uninstall is watched at most.
pub const WATCH_TIMEOUT: Duration = Duration::from_secs(5 * 60);
/// An uninstaller that exits sooner than this after it started most likely
/// handed over to a copy of itself (NSIS and Inno Setup uninstallers do),
/// so its exit says nothing.
pub const HANDOVER_EXIT: Duration = Duration::from_secs(5);
/// After a real uninstaller exits, how long its registry entry may take to
/// disappear.
pub const EXIT_GRACE: Duration = Duration::from_secs(10);

/// Where a watched uninstall stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UninstallState {
    /// Still running, or not known yet.
    Running,
    /// The program's registry entry is gone: it was uninstalled.
    Gone,
    /// The entry is still there and the uninstall looks over: the user
    /// cancelled it, it failed, or it is still going after
    /// [`WATCH_TIMEOUT`].
    Unfinished,
}

/// Tells when an uninstall is over, from observations made over time.
///
/// - The registry entry disappearing means it was uninstalled, whenever
///   that happens.
/// - An uninstaller that ran for a while ([`HANDOVER_EXIT`] or longer) and
///   exited, with the entry still there [`EXIT_GRACE`] later, was
///   cancelled or failed.
/// - An uninstaller that exited at once handed over to a copy of itself
///   that cannot be waited for; the entry is then watched until
///   [`WATCH_TIMEOUT`].
#[derive(Debug, Clone, Default)]
pub struct UninstallWatch {
    /// When the uninstaller was seen to exit, counted from its start.
    exited_at: Option<Duration>,
}

impl UninstallWatch {
    /// A watch on an uninstaller that has just started.
    pub fn new() -> Self {
        Self::default()
    }

    /// Records that the uninstaller has exited, `elapsed` after it started.
    /// Only the first call counts.
    pub fn exited(&mut self, elapsed: Duration) {
        self.exited_at.get_or_insert(elapsed);
    }

    /// Where the uninstall stands `elapsed` after it started, given whether
    /// the program's registry entry is still `listed`.
    pub fn state(&self, elapsed: Duration, listed: bool) -> UninstallState {
        if !listed {
            return UninstallState::Gone;
        }
        if elapsed >= WATCH_TIMEOUT {
            return UninstallState::Unfinished;
        }
        match self.exited_at {
            Some(at) if at >= HANDOVER_EXIT && elapsed >= at + EXIT_GRACE => {
                UninstallState::Unfinished
            }
            _ => UninstallState::Running,
        }
    }
}

#[cfg(windows)]
mod platform {
    #![allow(unsafe_code)]

    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use std::time::Duration;

    use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, HANDLE, WAIT_OBJECT_0};
    use windows_sys::Win32::System::Threading::WaitForSingleObject;
    use windows_sys::Win32::UI::Shell::{
        ShellExecuteExW, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

    fn wide(s: &OsStr) -> Vec<u16> {
        s.encode_wide().chain(std::iter::once(0)).collect()
    }

    /// A process handle, closed on drop.
    #[derive(Debug)]
    pub(super) struct Process(HANDLE);

    // SAFETY: a process handle may be waited on and closed from any thread.
    unsafe impl Send for Process {}
    // SAFETY: waiting on one handle from several threads at once is allowed.
    unsafe impl Sync for Process {}

    impl Process {
        /// `true` once the process has exited.
        pub(super) fn wait(&self, timeout: Duration) -> bool {
            let ms = u32::try_from(timeout.as_millis()).unwrap_or(u32::MAX - 1);
            // SAFETY: the handle stays open until drop.
            unsafe { WaitForSingleObject(self.0, ms) == WAIT_OBJECT_0 }
        }
    }

    impl Drop for Process {
        fn drop(&mut self) {
            // SAFETY: the handle came from ShellExecuteExW and is closed
            // only here.
            unsafe { CloseHandle(self.0) };
        }
    }

    /// `ShellExecuteExW(open)`: starts a program (with the UAC prompt when
    /// its manifest asks for one) or opens a URI. Returns the started
    /// process when Windows hands one out.
    pub(super) fn shell_start(target: &OsStr, args: &str) -> Result<Option<Process>, String> {
        let verb = wide(OsStr::new("open"));
        let file = wide(target);
        let params = wide(OsStr::new(args));
        // SAFETY: SHELLEXECUTEINFOW is plain data; all zeros is valid.
        let mut info: SHELLEXECUTEINFOW = unsafe { std::mem::zeroed() };
        info.cbSize = std::mem::size_of::<SHELLEXECUTEINFOW>() as u32;
        info.fMask = SEE_MASK_NOCLOSEPROCESS;
        info.lpVerb = verb.as_ptr();
        info.lpFile = file.as_ptr();
        if !args.is_empty() {
            info.lpParameters = params.as_ptr();
        }
        info.nShow = SW_SHOWNORMAL;
        // SAFETY: all strings are NUL-terminated and outlive the call; the
        // window handle and directory may be null.
        if unsafe { ShellExecuteExW(&mut info) } != 0 {
            return Ok((!info.hProcess.is_null()).then_some(Process(info.hProcess)));
        }
        // SAFETY: nothing else was called since ShellExecuteExW failed.
        let code = unsafe { GetLastError() };
        Err(match code {
            2 | 3 => "file not found".into(),
            5 => "access denied or cancelled".into(),
            1223 => "cancelled".into(),
            _ => format!("error {code}"),
        })
    }
}

#[cfg(not(windows))]
mod platform {
    #[derive(Debug)]
    pub(super) struct Process;

    impl Process {
        pub(super) fn wait(&self, _timeout: std::time::Duration) -> bool {
            true
        }
    }

    pub(super) fn shell_start(
        _target: &std::ffi::OsStr,
        _args: &str,
    ) -> Result<Option<Process>, String> {
        Err(super::UninstallError::Unsupported.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::registry::Source;

    fn app(command: Option<&str>, msi_code: Option<&str>) -> InstalledApp {
        InstalledApp {
            source: Source::Machine,
            key_name: msi_code.unwrap_or("App").into(),
            name: "App".into(),
            publisher: None,
            version: None,
            install_location: None,
            estimated_size: None,
            uninstall_command: command.map(str::to_string),
            windows_installer: msi_code.is_some(),
            icon: None,
            install_date: None,
        }
    }

    #[test]
    fn splits_quoted_and_unquoted_commands() {
        let none = |_: &Path| false;
        assert_eq!(
            split_command(r#""C:\Program Files\X\u.exe" /uninstall /x"#, &none),
            (r"C:\Program Files\X\u.exe", "/uninstall /x")
        );
        assert_eq!(
            split_command(r#""C:\a b\u.exe""#, &none),
            (r"C:\a b\u.exe", "")
        );
        assert_eq!(
            split_command(r"C:\Program Files\X\uninst.exe /S", &none),
            (r"C:\Program Files\X\uninst.exe", "/S")
        );
        assert_eq!(
            split_command("MsiExec.exe /I{X}", &none),
            ("MsiExec.exe", "/I{X}")
        );
        assert_eq!(
            split_command(r"C:\Tools\run it.cmd now", &none),
            (r"C:\Tools\run", "it.cmd now")
        );
        // Prefer a prefix that exists over the first that ends in `.exe`.
        let exists = |p: &Path| p == Path::new(r"C:\My Apps.exe dir\u.exe");
        assert_eq!(
            split_command(r"C:\My Apps.exe dir\u.exe --remove", &exists),
            (r"C:\My Apps.exe dir\u.exe", "--remove")
        );
    }

    #[test]
    fn msi_packages_use_msiexec_x() {
        let code = "{23170F69-40C1-2702-2408-000001000000}";
        let system = Path::new(r"C:\Windows\System32");
        let launch = uninstall_launch(
            &app(Some("MsiExec.exe /I{...}"), Some(code)),
            Some(system),
            &|_| true,
        )
        .unwrap();
        assert_eq!(launch.program, system.join("msiexec.exe"));
        assert_eq!(launch.args, format!("/x {code}"));
    }

    #[test]
    fn bare_program_names_come_from_the_system_folder_only() {
        let system = Path::new(r"C:\Windows\System32");
        let in_system = |p: &Path| p == system.join("rundll32.exe");
        let launch = uninstall_launch(
            &app(
                Some("rundll32.exe dfshim.dll,ShArpMaintain x.application"),
                None,
            ),
            Some(system),
            &in_system,
        )
        .unwrap();
        assert_eq!(launch.program, system.join("rundll32.exe"));
        assert_eq!(launch.args, "dfshim.dll,ShArpMaintain x.application");
        let err = uninstall_launch(&app(Some("evil.exe /x"), None), Some(system), &in_system)
            .unwrap_err();
        assert!(matches!(err, UninstallError::NotFound(_)));
    }

    #[test]
    fn missing_commands_and_programs_are_errors() {
        let err = uninstall_launch(&app(None, None), None, &|_| true).unwrap_err();
        assert!(matches!(err, UninstallError::NoCommand(_)));
        if cfg!(windows) {
            let err =
                uninstall_launch(&app(Some(r"C:\Gone\u.exe"), None), None, &|_| false).unwrap_err();
            assert!(matches!(err, UninstallError::NotFound(_)));
        }
    }

    fn s(secs: u64) -> Duration {
        Duration::from_secs(secs)
    }

    #[test]
    fn a_vanished_entry_means_uninstalled() {
        let mut watch = UninstallWatch::new();
        assert_eq!(watch.state(s(3), true), UninstallState::Running);
        assert_eq!(watch.state(s(4), false), UninstallState::Gone);
        // Also after the uninstaller exited, and after the timeout.
        watch.exited(s(30));
        assert_eq!(watch.state(s(31), false), UninstallState::Gone);
        assert_eq!(watch.state(s(600), false), UninstallState::Gone);
    }

    #[test]
    fn an_uninstaller_that_hands_over_is_watched_until_the_timeout() {
        let mut watch = UninstallWatch::new();
        watch.exited(s(1));
        assert_eq!(watch.state(s(20), true), UninstallState::Running);
        assert_eq!(watch.state(s(299), true), UninstallState::Running);
        assert_eq!(watch.state(s(300), true), UninstallState::Unfinished);
    }

    #[test]
    fn an_uninstaller_that_ran_and_exited_was_cancelled_if_the_entry_stays() {
        let mut watch = UninstallWatch::new();
        assert_eq!(watch.state(s(40), true), UninstallState::Running);
        watch.exited(s(40));
        // Later calls do not move the exit time.
        watch.exited(s(45));
        assert_eq!(watch.state(s(45), true), UninstallState::Running);
        assert_eq!(watch.state(s(50), true), UninstallState::Unfinished);
        // The entry may still disappear within the grace period.
        assert_eq!(watch.state(s(49), false), UninstallState::Gone);
    }

    #[test]
    fn without_an_exit_the_watch_ends_at_the_timeout() {
        let watch = UninstallWatch::new();
        assert_eq!(watch.state(s(299), true), UninstallState::Running);
        assert_eq!(watch.state(s(301), true), UninstallState::Unfinished);
    }
}
