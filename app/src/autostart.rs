//! Starting with Windows: a `diskmate` value under the current user's
//! `Run` key, off by default. The value starts diskmate with
//! [`TRAY_ARG`], which keeps the main window closed and shows only the tray
//! icon.
//!
//! The registry value is the only record of the setting, so turning
//! diskmate off in Task Manager's startup list, or deleting the value, is
//! seen the next time the setting is read.

use std::path::Path;

use anyhow::Result;

/// Command-line argument for a start without the main window.
pub const TRAY_ARG: &str = "--tray";

/// Name of the value under the `Run` key.
#[cfg_attr(not(windows), allow(dead_code))]
const VALUE_NAME: &str = "diskmate";

/// The command the `Run` value holds for the program at `exe`.
pub fn command_line(exe: &Path) -> String {
    format!("\"{}\" {TRAY_ARG}", exe.display())
}

/// Whether the arguments ask for a start without the main window.
pub fn tray_start(args: impl IntoIterator<Item = String>) -> bool {
    args.into_iter().skip(1).any(|arg| arg == TRAY_ARG)
}

/// Whether diskmate starts with Windows.
pub fn is_enabled() -> bool {
    platform::read().is_some()
}

/// Turns starting with Windows on (for the running program's path) or off.
pub fn set_enabled(on: bool) -> Result<()> {
    if on {
        let exe = std::env::current_exe()?;
        platform::write(&command_line(&exe))
    } else {
        platform::delete()
    }
}

/// When starting with Windows is on but the value points somewhere else
/// (the program was moved or reinstalled), points it at this program.
pub fn update_path() {
    let (Some(current), Ok(exe)) = (platform::read(), std::env::current_exe()) else {
        return;
    };
    let wanted = command_line(&exe);
    if current != wanted {
        tracing::info!(old = %current, new = %wanted, "updating the startup command");
        if let Err(err) = platform::write(&wanted) {
            tracing::warn!(error = %format!("{err:#}"), "cannot update the startup command");
        }
    }
}

#[cfg(windows)]
mod platform {
    use anyhow::{Context, Result};
    use winreg::enums::HKEY_CURRENT_USER;
    use winreg::RegKey;

    use super::VALUE_NAME;

    const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";

    pub(super) fn read() -> Option<String> {
        RegKey::predef(HKEY_CURRENT_USER)
            .open_subkey(RUN_KEY)
            .ok()?
            .get_value::<String, _>(VALUE_NAME)
            .ok()
    }

    pub(super) fn write(command: &str) -> Result<()> {
        let (key, _) = RegKey::predef(HKEY_CURRENT_USER)
            .create_subkey(RUN_KEY)
            .context("cannot open the Run registry key")?;
        key.set_value(VALUE_NAME, &command)
            .context("cannot write the startup command")
    }

    pub(super) fn delete() -> Result<()> {
        let key = match RegKey::predef(HKEY_CURRENT_USER)
            .open_subkey_with_flags(RUN_KEY, winreg::enums::KEY_SET_VALUE)
        {
            Ok(key) => key,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(err) => return Err(err).context("cannot open the Run registry key"),
        };
        match key.delete_value(VALUE_NAME) {
            Ok(()) => Ok(()),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(err) => Err(err).context("cannot remove the startup command"),
        }
    }
}

#[cfg(not(windows))]
mod platform {
    use anyhow::{bail, Result};

    pub(super) fn read() -> Option<String> {
        None
    }

    pub(super) fn write(_command: &str) -> Result<()> {
        bail!("starting with the system is only supported on Windows")
    }

    pub(super) fn delete() -> Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn command_quotes_the_path() {
        let exe = Path::new(r"C:\Program Files\diskmate\diskmate.exe");
        assert_eq!(
            command_line(exe),
            r#""C:\Program Files\diskmate\diskmate.exe" --tray"#
        );
    }

    #[test]
    fn recognizes_the_tray_argument() {
        assert!(tray_start(args(&["diskmate.exe", "--tray"])));
        assert!(!tray_start(args(&["diskmate.exe"])));
        // The program path itself is not an argument.
        assert!(!tray_start(args(&["--tray"])));
    }
}
