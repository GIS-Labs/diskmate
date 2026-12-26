//! Reversing actions: restoring recycled items and moving a migrated folder
//! back. Used by the journal's undo.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::fsops::{self, Leftovers};
use crate::guard::{self, Guard};
use crate::migrate::lower;
use crate::{process, sys, ActionError, Result, Size};

/// Result of [`restore_recycled`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RestoreReport {
    /// Paths that are back in place.
    pub restored: Vec<PathBuf>,
    /// Paths with no matching item in the recycle bin (it was emptied, or
    /// the item was restored or deleted by hand).
    pub not_found: Vec<PathBuf>,
    /// Paths where something new exists now; the item was left in the
    /// recycle bin so nothing gets overwritten.
    pub occupied: Vec<PathBuf>,
    /// Other paths that could not be restored, with the reason.
    pub failed: Vec<(PathBuf, String)>,
}

impl RestoreReport {
    /// Whether every path is back.
    pub fn complete(&self) -> bool {
        self.not_found.is_empty() && self.occupied.is_empty() && self.failed.is_empty()
    }
}

/// Slack around the deletion window, in seconds: the recycle bin stores
/// deletion times with coarse precision.
const WINDOW_SLACK_SECS: i64 = 5;

/// Restores items that were moved to the recycle bin from `paths` between
/// `deleted_from` and `deleted_until`. Of several matching items (the same
/// path recycled more than once) the most recent one is restored.
///
/// Nothing is overwritten: when a path exists again, its item stays in the
/// recycle bin and the path is reported in [`RestoreReport::occupied`].
pub fn restore_recycled(
    paths: &[PathBuf],
    deleted_from: SystemTime,
    deleted_until: SystemTime,
    guard: &dyn Guard,
) -> Result<RestoreReport> {
    for path in paths {
        guard::check(guard, path)?;
    }
    let from = unix_secs(deleted_from) - WINDOW_SLACK_SECS;
    let until = unix_secs(deleted_until) + WINDOW_SLACK_SECS;
    let mut pool: Vec<trash::TrashItem> = list_recycle_bin()?
        .into_iter()
        .filter(|item| (from..=until).contains(&item.time_deleted))
        .collect();

    let mut report = RestoreReport::default();
    for path in paths {
        let wanted = lower(path);
        let best = pool
            .iter()
            .enumerate()
            .filter(|(_, item)| lower(&item.original_path()) == wanted)
            .max_by_key(|(_, item)| item.time_deleted)
            .map(|(i, _)| i);
        let Some(index) = best else {
            report.not_found.push(path.clone());
            continue;
        };
        let item = pool.swap_remove(index);
        if path.symlink_metadata().is_ok() {
            report.occupied.push(path.clone());
            continue;
        }
        if let Some(parent) = path.parent() {
            if let Err(e) = fs::create_dir_all(parent) {
                report.failed.push((path.clone(), e.to_string()));
                continue;
            }
        }
        match restore_item(item) {
            Ok(()) => report.restored.push(path.clone()),
            Err(trash::Error::RestoreCollision { .. }) => report.occupied.push(path.clone()),
            Err(e) => report.failed.push((path.clone(), e.to_string())),
        }
    }
    Ok(report)
}

fn unix_secs(time: SystemTime) -> i64 {
    match time.duration_since(UNIX_EPOCH) {
        Ok(d) => i64::try_from(d.as_secs()).unwrap_or(i64::MAX),
        Err(_) => 0,
    }
}

#[cfg(windows)]
fn list_recycle_bin() -> Result<Vec<trash::TrashItem>> {
    trash::os_limited::list().map_err(|e| ActionError::ToolFailed {
        tool: "recycle bin",
        message: e.to_string(),
    })
}

#[cfg(windows)]
fn restore_item(item: trash::TrashItem) -> std::result::Result<(), trash::Error> {
    trash::os_limited::restore_all([item])
}

#[cfg(not(windows))]
fn list_recycle_bin() -> Result<Vec<trash::TrashItem>> {
    Err(ActionError::Invalid(
        "restoring from the recycle bin is only supported on Windows".into(),
    ))
}

#[cfg(not(windows))]
fn restore_item(_item: trash::TrashItem) -> std::result::Result<(), trash::Error> {
    unreachable!("list_recycle_bin never returns items here")
}

/// Result of [`undo_migration`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UndoMigrateReport {
    pub source: PathBuf,
    pub destination: PathBuf,
    /// What was moved back.
    pub copied: Size,
    /// The destination folder, when it could not be deleted completely
    /// after the copy. The data is safe at the source; the leftover can be
    /// deleted later.
    pub leftover: Option<PathBuf>,
}

/// Moves a migrated folder back: checks that `source` is the junction a
/// migration left, pointing at `destination`; removes the junction, copies
/// `destination` back to `source`, verifies the copy and deletes
/// `destination`.
///
/// Refuses before touching anything when a path is protected, `source` is
/// not a link to `destination`, a listed program is running, or the source
/// drive lacks space (data plus `reserve`). When copying back fails, the
/// partial copy is removed and the junction recreated, so the folder stays
/// usable at the destination.
pub fn undo_migration(
    source: &Path,
    destination: &Path,
    processes: &[String],
    reserve: u64,
    guard: &dyn Guard,
) -> Result<UndoMigrateReport> {
    guard::check(guard, source)?;
    guard::check(guard, destination)?;
    let meta = fs::symlink_metadata(source).map_err(|e| ActionError::io("read", source, e))?;
    if !fsops::is_link(&meta) {
        return Err(ActionError::Invalid(format!(
            "{} is no longer a link; it was changed after the migration",
            source.display()
        )));
    }
    let target = link_target(source).map_err(|e| ActionError::io("read link", source, e))?;
    if lower(&strip_verbatim(&target)) != lower(destination) {
        return Err(ActionError::Invalid(format!(
            "{} points at {}, not at {}",
            source.display(),
            target.display(),
            destination.display()
        )));
    }
    let running = process::running_processes(processes)
        .map_err(|e| ActionError::io("list programs for", source, e))?;
    if !running.is_empty() {
        return Err(ActionError::ProcessesRunning(running));
    }
    let expected =
        fsops::measure_strict(destination).map_err(|e| ActionError::io("read", destination, e))?;
    let parent = source
        .parent()
        .ok_or_else(|| ActionError::Invalid("the source has no parent".into()))?;
    let needed = expected.bytes.saturating_add(reserve);
    let available = sys::available_space(parent)
        .map_err(|e| ActionError::io("check free space at", parent, e))?;
    if available < needed {
        return Err(ActionError::NotEnoughSpace {
            path: parent.to_path_buf(),
            needed,
            available,
        });
    }

    remove_link(source).map_err(|e| ActionError::io("remove junction at", source, e))?;
    let copied = match copy_back(destination, source, expected) {
        Ok(copied) => copied,
        Err(e) => {
            let mut left = Leftovers::default();
            fsops::remove_tree(source, &mut left);
            if let Err(relink) = make_link(destination, source) {
                return Err(ActionError::Invalid(format!(
                    "moving {} back failed ({e}) and the junction could not be recreated \
                     ({relink}); the data is still in {}",
                    source.display(),
                    destination.display()
                )));
            }
            return Err(e);
        }
    };
    let mut left = Leftovers::default();
    fsops::remove_tree(destination, &mut left);
    Ok(UndoMigrateReport {
        source: source.to_path_buf(),
        destination: destination.to_path_buf(),
        copied,
        leftover: destination.exists().then(|| destination.to_path_buf()),
    })
}

fn copy_back(from: &Path, to: &Path, expected: Size) -> Result<Size> {
    let copied = fsops::copy_tree(from, to)?;
    let copy = fsops::measure_strict(to).map_err(|e| ActionError::io("read", to, e))?;
    if copy != expected || copy != copied {
        return Err(ActionError::VerifyFailed {
            expected_files: expected.files,
            expected_bytes: expected.bytes,
            actual_files: copy.files,
            actual_bytes: copy.bytes,
        });
    }
    Ok(copy)
}

/// `\\?\C:\x` → `C:\x`, so link targets compare equal to plain paths.
fn strip_verbatim(path: &Path) -> PathBuf {
    let text = path.to_string_lossy();
    match text.strip_prefix(r"\\?\") {
        Some(rest) if !rest.starts_with("UNC\\") => PathBuf::from(rest),
        _ => path.to_path_buf(),
    }
}

#[cfg(windows)]
fn link_target(link: &Path) -> std::io::Result<PathBuf> {
    match junction::get_target(link) {
        Ok(target) => Ok(target),
        Err(_) => fs::read_link(link),
    }
}

#[cfg(not(windows))]
fn link_target(link: &Path) -> std::io::Result<PathBuf> {
    fs::read_link(link)
}

#[cfg(windows)]
fn remove_link(link: &Path) -> std::io::Result<()> {
    // A junction (or directory symlink) is removed like an empty folder;
    // its target is not touched.
    fs::remove_dir(link)
}

#[cfg(not(windows))]
fn remove_link(link: &Path) -> std::io::Result<()> {
    fs::remove_file(link)
}

#[cfg(windows)]
fn make_link(target: &Path, link: &Path) -> std::io::Result<()> {
    junction::create(target, link)
}

#[cfg(unix)]
fn make_link(target: &Path, link: &Path) -> std::io::Result<()> {
    std::os::unix::fs::symlink(target, link)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verbatim_prefix_is_stripped() {
        assert_eq!(
            strip_verbatim(Path::new(r"\\?\D:\data\x")),
            PathBuf::from(r"D:\data\x")
        );
        assert_eq!(
            strip_verbatim(Path::new(r"D:\data\x")),
            PathBuf::from(r"D:\data\x")
        );
        assert_eq!(
            strip_verbatim(Path::new(r"\\?\UNC\srv\share")),
            PathBuf::from(r"\\?\UNC\srv\share")
        );
    }

    #[test]
    fn report_is_complete_only_without_problems() {
        let mut report = RestoreReport {
            restored: vec![PathBuf::from("a")],
            ..Default::default()
        };
        assert!(report.complete());
        report.not_found.push(PathBuf::from("b"));
        assert!(!report.complete());
    }
}
