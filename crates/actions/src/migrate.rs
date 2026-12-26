//! Moving a folder to another drive and leaving a directory junction in its
//! place, so programs keep finding their files at the old path.
//!
//! Steps, each of which leaves the source folder intact when it fails:
//!
//! 1. Check: paths allowed, programs closed, enough free space.
//! 2. Copy the folder to the destination.
//! 3. Verify: the copy has the same number of files and bytes as the source.
//! 4. Rename the source to `<name>.diskmate-old-<n>` next to it. This fails
//!    while a program holds files inside, so nothing is half-moved.
//! 5. Create the junction at the source path, pointing at the copy.
//! 6. Delete the renamed source.
//!
//! On failure in steps 2–5 the copy is deleted and the source renamed back.
//! A failure in step 6 only leaves the renamed folder behind; it is reported
//! in [`MigrateReport::leftover`].

use std::fs;
use std::path::{Path, PathBuf};

use crate::fsops::{self, Leftovers};
use crate::guard::{self, Guard};
use crate::{process, sys, ActionError, Preview, Result, Size};

/// What to migrate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MigrateRequest {
    /// Folder to move, e.g. `C:\Users\me\Documents\WeChat Files`.
    pub source: PathBuf,
    /// New location, e.g. `D:\diskmate\WeChat Files`. Must not exist or
    /// be an empty folder.
    pub destination: PathBuf,
    /// Programs that use the folder (`WeChat.exe`). The migration refuses
    /// to start while any of them runs.
    pub processes: Vec<String>,
    /// Bytes that must stay free on the destination drive after the copy.
    pub reserve: u64,
}

impl MigrateRequest {
    /// Free space kept on the destination drive by default: 512 MiB.
    pub const DEFAULT_RESERVE: u64 = 512 * 1024 * 1024;

    pub fn new(source: impl Into<PathBuf>, destination: impl Into<PathBuf>) -> Self {
        MigrateRequest {
            source: source.into(),
            destination: destination.into(),
            processes: Vec::new(),
            reserve: Self::DEFAULT_RESERVE,
        }
    }

    /// Programs that must be closed before migrating.
    pub fn processes<S: Into<String>>(mut self, names: impl IntoIterator<Item = S>) -> Self {
        self.processes = names.into_iter().map(Into::into).collect();
        self
    }
}

/// A checked migration, ready to run.
#[derive(Debug, Clone)]
pub struct MigratePlan {
    request: MigrateRequest,
    preview: Preview,
    /// Programs from the request that are running right now.
    running: Vec<String>,
    /// Free bytes on the destination drive when planned.
    available: u64,
}

/// Result of [`MigratePlan::execute`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MigrateReport {
    pub source: PathBuf,
    pub destination: PathBuf,
    /// What was copied (and freed on the source drive, unless `leftover`).
    pub copied: Size,
    /// The renamed source folder, when it could not be deleted completely.
    /// The junction is in place and the data is safe at the destination;
    /// the leftover can be deleted later.
    pub leftover: Option<PathBuf>,
}

impl MigratePlan {
    /// Checks the request and measures the source. Fails when a path is
    /// protected or does not fit (see [`MigratePlan::execute`] for the full
    /// list). Running programs and free space are reported in the plan and
    /// checked again by `execute`.
    pub fn new(request: MigrateRequest, guard: &dyn Guard) -> Result<Self> {
        check_paths(&request, guard)?;
        let preview = Preview::of(std::slice::from_ref(&request.source));
        let running = process::running_processes(&request.processes)
            .map_err(|e| ActionError::io("list programs for", &request.source, e))?;
        let available = sys::available_space(&request.destination)
            .map_err(|e| ActionError::io("check free space at", &request.destination, e))?;
        Ok(MigratePlan {
            request,
            preview,
            running,
            available,
        })
    }

    pub fn request(&self) -> &MigrateRequest {
        &self.request
    }

    /// The source folder and how much it frees on its drive.
    pub fn preview(&self) -> &Preview {
        &self.preview
    }

    /// Programs that have to be closed first; empty when it can start.
    pub fn running(&self) -> &[String] {
        &self.running
    }

    /// Bytes needed on the destination drive (data plus reserve).
    pub fn needed(&self) -> u64 {
        self.preview
            .total
            .bytes
            .saturating_add(self.request.reserve)
    }

    /// Free bytes on the destination drive when the plan was made.
    pub fn available(&self) -> u64 {
        self.available
    }

    /// Runs the migration. Refuses before touching anything when a path is
    /// protected, the source is missing or already a link, the destination
    /// is not empty or overlaps the source, a listed program is running, or
    /// the destination drive lacks space. Once copying started, any failure
    /// removes the copy and leaves the source as it was.
    pub fn execute(&self, guard: &dyn Guard) -> Result<MigrateReport> {
        let req = &self.request;
        check_paths(req, guard)?;
        let running = process::running_processes(&req.processes)
            .map_err(|e| ActionError::io("list programs for", &req.source, e))?;
        if !running.is_empty() {
            return Err(ActionError::ProcessesRunning(running));
        }
        let expected = fsops::measure_strict(&req.source)
            .map_err(|e| ActionError::io("read", &req.source, e))?;
        let needed = expected.bytes.saturating_add(req.reserve);
        let available = sys::available_space(&req.destination)
            .map_err(|e| ActionError::io("check free space at", &req.destination, e))?;
        if available < needed {
            return Err(ActionError::NotEnoughSpace {
                path: req.destination.clone(),
                needed,
                available,
            });
        }

        // Missing parent folders are created (and removed again on failure);
        // an empty destination folder is replaced by the copy.
        let parent = req
            .destination
            .parent()
            .ok_or_else(|| ActionError::Invalid("the destination has no parent".into()))?;
        let created: Vec<PathBuf> = parent
            .ancestors()
            .take_while(|p| !p.exists())
            .map(Path::to_path_buf)
            .collect();
        fs::create_dir_all(parent).map_err(|e| ActionError::io("create", parent, e))?;
        let existed = req.destination.exists();
        if existed {
            fs::remove_dir(&req.destination)
                .map_err(|e| ActionError::io("replace", &req.destination, e))?;
        }
        let restore_destination = || {
            remove_copy(&req.destination);
            if existed {
                let _ = fs::create_dir(&req.destination);
            }
            // Innermost first; stops at the first one that is not empty.
            for dir in &created {
                if fs::remove_dir(dir).is_err() {
                    break;
                }
            }
        };

        let copied = match copy_and_verify(&req.source, &req.destination, expected) {
            Ok(copied) => copied,
            Err(e) => {
                restore_destination();
                return Err(e);
            }
        };

        let old = match set_aside(&req.source) {
            Ok(old) => old,
            Err(e) => {
                restore_destination();
                return Err(e);
            }
        };
        if let Err(e) = make_junction(&req.destination, &req.source) {
            let _ = fs::remove_dir(&req.source);
            let undo = fs::rename(&old, &req.source);
            if undo.is_ok() {
                restore_destination();
            }
            return Err(match undo {
                Ok(()) => ActionError::io("create junction at", &req.source, e),
                Err(undo) => ActionError::Invalid(format!(
                    "creating the junction at {} failed ({e}) and the folder could not be \
                     renamed back ({undo}); the data is in {} and {}",
                    req.source.display(),
                    old.display(),
                    req.destination.display()
                )),
            });
        }

        let mut left = Leftovers::default();
        fsops::remove_tree(&old, &mut left);
        Ok(MigrateReport {
            source: req.source.clone(),
            destination: req.destination.clone(),
            copied,
            leftover: old.exists().then_some(old),
        })
    }
}

fn check_paths(req: &MigrateRequest, guard: &dyn Guard) -> Result<()> {
    guard::check(guard, &req.source)?;
    guard::check(guard, &req.destination)?;
    if !on_local_drive(&req.destination) {
        return Err(ActionError::Invalid(format!(
            "{} is not on a local drive; a junction cannot point there",
            req.destination.display()
        )));
    }
    let meta =
        fs::symlink_metadata(&req.source).map_err(|e| ActionError::io("read", &req.source, e))?;
    if fsops::is_link(&meta) {
        return Err(ActionError::Invalid(format!(
            "{} is already a link (migrated before?)",
            req.source.display()
        )));
    }
    if !meta.is_dir() {
        return Err(ActionError::Invalid(format!(
            "{} is not a folder",
            req.source.display()
        )));
    }
    let (src, dst) = (lower(&req.source), lower(&req.destination));
    if src.starts_with(&dst) || dst.starts_with(&src) {
        return Err(ActionError::Invalid(format!(
            "{} and {} overlap",
            req.source.display(),
            req.destination.display()
        )));
    }
    if let Ok(meta) = fs::symlink_metadata(&req.destination) {
        let empty = meta.is_dir()
            && !fsops::is_link(&meta)
            && fs::read_dir(&req.destination)
                .map(|mut d| d.next().is_none())
                .unwrap_or(false);
        if !empty {
            return Err(ActionError::Invalid(format!(
                "{} already exists and is not an empty folder",
                req.destination.display()
            )));
        }
    }
    Ok(())
}

/// Whether the path starts with a drive letter (junctions cannot point at
/// network shares).
fn on_local_drive(path: &Path) -> bool {
    #[cfg(windows)]
    {
        use std::path::{Component, Prefix};
        matches!(
            path.components().next(),
            Some(Component::Prefix(p)) if matches!(p.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_))
        )
    }
    #[cfg(not(windows))]
    {
        let _ = path;
        true
    }
}

/// Path with lower-cased components, for case-insensitive comparison.
pub(crate) fn lower(path: &Path) -> PathBuf {
    path.components()
        .map(|c| c.as_os_str().to_string_lossy().to_lowercase())
        .collect()
}

fn copy_and_verify(src: &Path, dst: &Path, expected: Size) -> Result<Size> {
    let copied = fsops::copy_tree(src, dst)?;
    let source_now = fsops::measure_strict(src).map_err(|e| ActionError::io("read", src, e))?;
    let copy = fsops::measure_strict(dst).map_err(|e| ActionError::io("read", dst, e))?;
    if copy != source_now || copy != expected || copy != copied {
        return Err(ActionError::VerifyFailed {
            expected_files: source_now.files,
            expected_bytes: source_now.bytes,
            actual_files: copy.files,
            actual_bytes: copy.bytes,
        });
    }
    Ok(copy)
}

fn remove_copy(dst: &Path) {
    let mut left = Leftovers::default();
    fsops::remove_tree(dst, &mut left);
}

/// Renames `source` to an unused `<name>.diskmate-old-<n>` next to it.
fn set_aside(source: &Path) -> Result<PathBuf> {
    let name = source
        .file_name()
        .ok_or_else(|| ActionError::Invalid(format!("{} has no name", source.display())))?
        .to_string_lossy()
        .into_owned();
    let old = (1..1000)
        .map(|n| source.with_file_name(format!("{name}.diskmate-old-{n}")))
        .find(|p| p.symlink_metadata().is_err())
        .ok_or_else(|| ActionError::Invalid(format!("too many leftovers next to {name}")))?;
    fs::rename(source, &old).map_err(|e| {
        if fsops::is_in_use_error(&e) || e.kind() == std::io::ErrorKind::PermissionDenied {
            ActionError::InUse {
                path: source.to_path_buf(),
            }
        } else {
            ActionError::io("rename", source, e)
        }
    })?;
    Ok(old)
}

#[cfg(windows)]
fn make_junction(target: &Path, link: &Path) -> std::io::Result<()> {
    junction::create(target, link)
}

#[cfg(unix)]
fn make_junction(target: &Path, link: &Path) -> std::io::Result<()> {
    std::os::unix::fs::symlink(target, link)
}
