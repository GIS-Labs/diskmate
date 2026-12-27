//! Deleting files: to the recycle bin by default, permanently only with a
//! confirmation.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::fsops::{self, Leftovers};
use crate::guard::{self, Guard};
use crate::{ActionError, Preview, Result};

static NEXT_PLAN_ID: AtomicU64 = AtomicU64::new(1);

/// Paths to delete, checked and measured.
#[derive(Debug, Clone)]
pub struct DeletePlan {
    id: u64,
    paths: Vec<PathBuf>,
    preview: Preview,
}

/// Proof that the user confirmed permanent deletion of one particular
/// [`DeletePlan`]. Get it from [`DeletePlan::confirm_permanent`] after the
/// second confirmation dialog; it does not work for any other plan.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PermanentConfirmation {
    plan: u64,
}

/// How to delete.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DeleteMode {
    /// Move to the recycle bin, so the user (or the journal) can restore.
    #[default]
    RecycleBin,
    /// Delete for good. Needs the plan's confirmation.
    Permanent(PermanentConfirmation),
}

/// Result of [`DeletePlan::execute`].
#[derive(Debug, Clone, Default)]
pub struct DeleteReport {
    /// Bytes that are gone from the plan's paths.
    pub freed: u64,
    /// Original paths of the items moved to the recycle bin. Usually the
    /// plan's paths; when a folder could not be recycled as a whole (a file
    /// in it was in use), its contents are recycled one by one and listed
    /// here instead. Empty for permanent deletion.
    pub recycled: Vec<PathBuf>,
    /// Files and folders left in place because another program has them
    /// open.
    pub skipped_in_use: Vec<PathBuf>,
    /// Other paths that could not be deleted, with the reason.
    pub failed: Vec<(PathBuf, String)>,
    /// Plan paths that no longer existed when the deletion ran.
    pub missing: Vec<PathBuf>,
}

impl DeletePlan {
    /// Checks every path against the guard and measures it. Paths that lie
    /// inside another path of the plan are dropped, so nothing is counted
    /// twice. Paths that do not exist are allowed (and freed nothing).
    pub fn new(paths: Vec<PathBuf>, guard: &dyn Guard) -> Result<Self> {
        if paths.is_empty() {
            return Err(ActionError::Invalid("nothing to delete".into()));
        }
        for path in &paths {
            guard::check(guard, path)?;
        }
        let mut kept: Vec<PathBuf> = Vec::new();
        for path in paths {
            if kept.iter().any(|k| path.starts_with(k)) {
                continue;
            }
            kept.retain(|k| !k.starts_with(&path));
            kept.push(path);
        }
        let preview = Preview::of(&kept);
        Ok(DeletePlan {
            id: NEXT_PLAN_ID.fetch_add(1, Ordering::Relaxed),
            paths: kept,
            preview,
        })
    }

    /// The paths that will be deleted.
    pub fn paths(&self) -> &[PathBuf] {
        &self.paths
    }

    /// What will be deleted and how much it frees.
    pub fn preview(&self) -> &Preview {
        &self.preview
    }

    /// Call after the user confirmed, a second time, that this plan should
    /// be deleted permanently.
    pub fn confirm_permanent(&self) -> PermanentConfirmation {
        PermanentConfirmation { plan: self.id }
    }

    /// Checks every path again, then deletes. Files that are in use are
    /// skipped and reported; the rest is still deleted.
    pub fn execute(&self, mode: DeleteMode, guard: &dyn Guard) -> Result<DeleteReport> {
        if let DeleteMode::Permanent(confirmation) = mode {
            if confirmation.plan != self.id {
                return Err(ActionError::NotConfirmed);
            }
        }
        for path in &self.paths {
            guard::check(guard, path)?;
        }
        let mut report = DeleteReport::default();
        for path in &self.paths {
            if path.symlink_metadata().is_err() {
                report.missing.push(path.clone());
                continue;
            }
            let before = fsops::measure(path).bytes;
            let mut left = Leftovers::default();
            match mode {
                DeleteMode::RecycleBin => recycle(path, &mut report.recycled, &mut left),
                DeleteMode::Permanent(_) => fsops::remove_tree(path, &mut left),
            }
            let after = fsops::measure(path).bytes;
            report.freed = report.freed.saturating_add(before.saturating_sub(after));
            report.skipped_in_use.extend(left.in_use);
            report.failed.extend(left.failed);
        }
        Ok(report)
    }
}

/// Moves `path` to the recycle bin. A folder that holds files in use, or
/// paths too long for the shell, is recycled piece by piece, so that only
/// those entries stay behind.
///
/// Both are looked for *before* calling the shell: given either, the
/// Windows recycle operation can wait forever on an invisible prompt
/// instead of failing.
pub(crate) fn recycle(path: &Path, recycled: &mut Vec<PathBuf>, left: &mut Leftovers) {
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return,
        Err(e) => return left.record(path, &e),
    };
    let is_folder = meta.is_dir() && !fsops::is_link(&meta);
    if !is_folder || !fsops::blocks_recycling(path) {
        return recycle_one(path, recycled, left);
    }
    let entries = match fs::read_dir(path) {
        Ok(entries) => entries,
        Err(e) => return left.record(path, &e),
    };
    let before = left.count();
    for entry in entries {
        match entry {
            Ok(entry) => recycle(&entry.path(), recycled, left),
            Err(e) => left.record(path, &e),
        }
    }
    if left.count() == before {
        // Everything inside went (whatever was in use has been closed
        // since), or the folder itself is open, e.g. as a program's working
        // directory.
        recycle_one(path, recycled, left);
    }
}

/// Hands one entry (with everything below it) to the recycle bin.
fn recycle_one(path: &Path, recycled: &mut Vec<PathBuf>, left: &mut Leftovers) {
    if fsops::too_long_for_shell(path) {
        return left.failed.push((
            path.to_path_buf(),
            "path is too long for the recycle bin; delete it permanently".into(),
        ));
    }
    if fsops::in_use(path) {
        return left.in_use.push(path.to_path_buf());
    }
    match trash::delete(path) {
        Ok(()) => recycled.push(path.to_path_buf()),
        // Gone despite the error: the move went through.
        Err(_) if path.symlink_metadata().is_err() => recycled.push(path.to_path_buf()),
        Err(err) => left.failed.push((path.to_path_buf(), err.to_string())),
    }
}
