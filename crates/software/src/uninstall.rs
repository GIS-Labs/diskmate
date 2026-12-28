//! Starting a program's own (interactive) uninstaller, or the system's
//! "Installed apps" page. diskmate never uninstalls anything silently:
//! both open a window in which the user decides.

use std::path::{Path, PathBuf};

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
/// once it has started; does not wait for it.
pub fn launch_uninstaller(app: &InstalledApp) -> Result<(), UninstallError> {
    let system_dir = diskmate_actions::system_dir();
    let launch = uninstall_launch(app, system_dir.as_deref(), &|p| p.exists())?;
    platform::shell_open(launch.program.as_os_str(), &launch.args).map_err(|message| {
        UninstallError::Launch {
            program: launch.program.clone(),
            message,
        }
    })
}

/// Opens Settings > Apps > Installed apps.
pub fn open_installed_apps_settings() -> Result<(), UninstallError> {
    const URI: &str = "ms-settings:appsfeatures";
    platform::shell_open(std::ffi::OsStr::new(URI), "").map_err(|message| UninstallError::Launch {
        program: PathBuf::from(URI),
        message,
    })
}

#[cfg(windows)]
mod platform {
    #![allow(unsafe_code)]

    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;

    use windows_sys::Win32::UI::Shell::ShellExecuteW;
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

    fn wide(s: &OsStr) -> Vec<u16> {
        s.encode_wide().chain(std::iter::once(0)).collect()
    }

    /// `ShellExecuteW(open)`: starts a program (with the UAC prompt when
    /// its manifest asks for one) or opens a URI.
    pub(super) fn shell_open(target: &OsStr, args: &str) -> Result<(), String> {
        let verb = wide(OsStr::new("open"));
        let file = wide(target);
        let params = wide(OsStr::new(args));
        // SAFETY: all strings are NUL-terminated and outlive the call; the
        // window handle and directory may be null.
        let result = unsafe {
            ShellExecuteW(
                std::ptr::null_mut(),
                verb.as_ptr(),
                file.as_ptr(),
                if args.is_empty() {
                    std::ptr::null()
                } else {
                    params.as_ptr()
                },
                std::ptr::null(),
                SW_SHOWNORMAL,
            )
        };
        // Values above 32 mean success.
        let code = result as isize;
        if code > 32 {
            Ok(())
        } else {
            Err(match code {
                2 | 3 => "file not found".into(),
                5 => "access denied or cancelled".into(),
                1223 => "cancelled".into(),
                _ => format!("error {code}"),
            })
        }
    }
}

#[cfg(not(windows))]
mod platform {
    pub(super) fn shell_open(_target: &std::ffi::OsStr, _args: &str) -> Result<(), String> {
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
}
