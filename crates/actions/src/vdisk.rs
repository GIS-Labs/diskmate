//! Compacting the virtual disks of Docker Desktop and WSL.
//!
//! These `.vhdx` files grow as data is written inside the VM but never
//! shrink on their own. Compacting gives the unused space back to the C:
//! drive. It uses `diskpart` (available on every edition, unlike
//! `Optimize-VHD`), which needs administrator rights, and the disk must not
//! be in use: Docker Desktop has to be closed and WSL shut down
//! (`wsl --shutdown`) first.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use crate::guard::{self, Guard};
use crate::{command, fsops, sys, ActionError, CommandOutput, Preview, Result};

/// Whose virtual disk it is, so the app can tell the user what to close.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VdiskKind {
    /// Docker Desktop (`%LOCALAPPDATA%\Docker\wsl\...`). Quit Docker
    /// Desktop first.
    DockerDesktop,
    /// A WSL distribution (`ext4.vhdx`). Run `wsl --shutdown` first.
    Wsl,
    /// Any other virtual disk.
    Other,
}

impl VdiskKind {
    /// Guesses the owner from the path.
    pub fn of(path: &Path) -> Self {
        let lower = path.to_string_lossy().to_lowercase().replace('/', "\\");
        if lower.contains("\\docker\\") || lower.contains("docker_data") {
            VdiskKind::DockerDesktop
        } else if lower.ends_with("\\ext4.vhdx") {
            VdiskKind::Wsl
        } else {
            VdiskKind::Other
        }
    }
}

/// A virtual disk to compact.
#[derive(Debug, Clone)]
pub struct CompactPlan {
    path: PathBuf,
    kind: VdiskKind,
    preview: Preview,
}

/// Result of [`CompactPlan::execute`].
#[derive(Debug, Clone)]
pub struct CompactReport {
    /// File size before and after, in bytes.
    pub before: u64,
    pub after: u64,
    pub freed: u64,
    /// What diskpart printed.
    pub output: CommandOutput,
}

impl CompactPlan {
    /// Compacting a large disk can take a long time.
    pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(60 * 60);

    /// Checks that `path` is an allowed `.vhdx` or `.vhd` file.
    pub fn new(path: impl Into<PathBuf>, guard: &dyn Guard) -> Result<Self> {
        let path = path.into();
        guard::check(guard, &path)?;
        let is_vdisk = path
            .extension()
            .map(|e| e.eq_ignore_ascii_case("vhdx") || e.eq_ignore_ascii_case("vhd"))
            .unwrap_or(false);
        if !is_vdisk {
            return Err(ActionError::Invalid(format!(
                "{} is not a .vhdx or .vhd file",
                path.display()
            )));
        }
        let meta = fs::symlink_metadata(&path).map_err(|e| ActionError::io("read", &path, e))?;
        if !meta.is_file() {
            return Err(ActionError::Invalid(format!(
                "{} is not a file",
                path.display()
            )));
        }
        let mut preview = Preview::of(std::slice::from_ref(&path));
        preview.frees = None;
        Ok(CompactPlan {
            kind: VdiskKind::of(&path),
            path,
            preview,
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn kind(&self) -> VdiskKind {
        self.kind
    }

    /// The disk file and its current size. How much compacting frees is
    /// not known in advance.
    pub fn preview(&self) -> &Preview {
        &self.preview
    }

    /// Compacts the disk. Fails with [`ActionError::NeedsAdmin`] without
    /// administrator rights and with [`ActionError::InUse`] while Docker
    /// Desktop or WSL still has the disk open. `timeout` of `None` uses
    /// [`Self::DEFAULT_TIMEOUT`].
    pub fn execute(&self, guard: &dyn Guard, timeout: Option<Duration>) -> Result<CompactReport> {
        guard::check(guard, &self.path)?;
        if !sys::is_elevated() {
            return Err(ActionError::NeedsAdmin);
        }
        if fsops::in_use(&self.path) {
            return Err(ActionError::InUse {
                path: self.path.clone(),
            });
        }
        let target = script_path(&self.path)?;
        let before = file_len(&self.path)?;
        let output = run_diskpart(
            &compact_script(&target),
            timeout.unwrap_or(Self::DEFAULT_TIMEOUT),
        )?;
        if !output.success() {
            // Do not leave the disk attached after a failure.
            let _ = run_diskpart(&detach_script(&target), Duration::from_secs(120));
            return Err(ActionError::ToolFailed {
                tool: "diskpart",
                message: format!("{:?}: {}", output.status, last_lines(&output.stdout, 5)),
            });
        }
        let after = file_len(&self.path)?;
        Ok(CompactReport {
            before,
            after,
            freed: before.saturating_sub(after),
            output,
        })
    }
}

fn file_len(path: &Path) -> Result<u64> {
    fs::metadata(path)
        .map(|m| m.len())
        .map_err(|e| ActionError::io("read", path, e))
}

/// The path as written into the diskpart script. diskpart reads scripts in
/// the console code page, so a path with other characters is replaced by
/// its 8.3 short form when the volume has one.
fn script_path(path: &Path) -> Result<String> {
    let text = path.to_string_lossy();
    if text.is_ascii() {
        return Ok(text.into_owned());
    }
    sys::short_path(path)
        .map(|p| p.to_string_lossy().into_owned())
        .filter(|p| p.is_ascii())
        .ok_or_else(|| {
            ActionError::Invalid(format!(
                "{} contains characters diskpart cannot read and has no short name",
                path.display()
            ))
        })
}

fn compact_script(path: &str) -> String {
    format!(
        "select vdisk file=\"{path}\"\r\nattach vdisk readonly\r\ncompact vdisk\r\ndetach vdisk\r\nexit\r\n"
    )
}

fn detach_script(path: &str) -> String {
    format!("select vdisk file=\"{path}\"\r\ndetach vdisk noerr\r\nexit\r\n")
}

/// The diskpart invocation for `script`: the script goes to standard input,
/// never through a file. diskmate runs as administrator, and a script file
/// in a user-writable place (such as `%TEMP%`) could be swapped by another
/// program between writing and reading, running any diskpart command with
/// administrator rights.
pub(crate) fn diskpart(script: &str) -> (Command, Vec<u8>) {
    (
        Command::new(sys::system_program("diskpart.exe")),
        script.as_bytes().to_vec(),
    )
}

fn run_diskpart(script: &str, timeout: Duration) -> Result<CommandOutput> {
    let (cmd, input) = diskpart(script);
    command::run(cmd, Some(&input), "diskpart", timeout)
}

fn last_lines(text: &str, n: usize) -> String {
    let lines: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
    lines[lines.len().saturating_sub(n)..].join(" / ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::NoForbiddenRules;

    #[test]
    fn guesses_the_owner() {
        assert_eq!(
            VdiskKind::of(Path::new(
                r"C:\Users\me\AppData\Local\Docker\wsl\disk\docker_data.vhdx"
            )),
            VdiskKind::DockerDesktop
        );
        assert_eq!(
            VdiskKind::of(Path::new(
                r"C:\Users\me\AppData\Local\Packages\CanonicalGroupLimited.Ubuntu_x\LocalState\ext4.vhdx"
            )),
            VdiskKind::Wsl
        );
        assert_eq!(
            VdiskKind::of(Path::new(r"D:\vm\disk.vhdx")),
            VdiskKind::Other
        );
    }

    #[test]
    fn script_attaches_read_only_and_detaches() {
        let script = compact_script(r"C:\x\ext4.vhdx");
        assert_eq!(
            script.lines().collect::<Vec<_>>(),
            vec![
                r#"select vdisk file="C:\x\ext4.vhdx""#,
                "attach vdisk readonly",
                "compact vdisk",
                "detach vdisk",
                "exit",
            ]
        );
        assert!(detach_script("a").contains("detach vdisk noerr"));
    }

    #[test]
    fn script_goes_through_standard_input_not_a_file() {
        let script = compact_script(r"C:\x\ext4.vhdx");
        let (cmd, input) = diskpart(&script);
        assert!(Path::new(cmd.get_program()).ends_with("diskpart.exe"));
        assert_eq!(cmd.get_args().count(), 0, "no `/s <file>`");
        assert_eq!(input, script.as_bytes());
    }

    #[test]
    fn plan_accepts_only_virtual_disks() {
        let dir = tempfile::tempdir().unwrap();
        let disk = dir.path().join("ext4.VHDX");
        fs::write(&disk, vec![0u8; 1000]).unwrap();
        let plan = CompactPlan::new(&disk, &NoForbiddenRules).unwrap();
        assert_eq!(plan.kind(), VdiskKind::Wsl);
        assert_eq!(plan.preview().total.bytes, 1000);
        assert_eq!(plan.preview().frees, None);

        let other = dir.path().join("notes.txt");
        fs::write(&other, b"x").unwrap();
        assert!(matches!(
            CompactPlan::new(&other, &NoForbiddenRules),
            Err(ActionError::Invalid(_))
        ));
        assert!(CompactPlan::new(dir.path().join("missing.vhdx"), &NoForbiddenRules).is_err());
    }

    #[test]
    fn last_lines_keeps_the_tail() {
        assert_eq!(last_lines("a\n\nb\nc\n", 2), "b / c");
        assert_eq!(last_lines("", 2), "");
    }
}
