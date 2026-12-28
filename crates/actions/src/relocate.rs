//! Moving a known folder (Downloads, Desktop, Documents, Pictures, Videos,
//! Music) to another drive: the files are copied, Windows is pointed at the
//! new location, and the originals are removed. The result is the same as
//! Explorer's "Properties > Location > Move"; no junction is left behind.
//!
//! Steps, each of which leaves the folder where it was when it fails or the
//! user cancels:
//!
//! 1. Check: paths allowed, destination on another local fixed drive and
//!    empty, programs closed, enough free space.
//! 2. Copy the folder to the destination, reporting progress. The user may
//!    cancel. The compatibility links Windows puts in Documents (`My Music`,
//!    `My Pictures`, `My Videos`) are left out, as Explorer does; any other
//!    link inside the folder makes the move fail.
//! 3. Verify: the copy has the same number of files and bytes as the source.
//! 4. Point Windows at the destination.
//! 5. Remove the originals, permanently or to the recycle bin (see
//!    [`Cleanup`]).
//!
//! On failure or cancel in steps 2–4 the copy is deleted; the source and the
//! folder location stay as they were. A failure in step 5 only leaves
//! originals behind; they are reported in [`RelocateReport::leftover`].
//!
//! [`undo_relocation`] moves the folder back the same way.

use std::fs;
use std::ops::ControlFlow;
use std::path::{Path, PathBuf};

use crate::fsops::{self, Leftovers};
use crate::guard::{self, Guard};
use crate::known_folder::{DriveKind, KnownFolder, KnownFolders};
use crate::migrate::lower;
use crate::restore::{link_target, strip_verbatim};
use crate::{process, ActionError, Preview, Result, Size};

/// What happens to the original files once the copy is verified and Windows
/// uses the new location.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Cleanup {
    /// Delete them for good: the space on the old drive is free at once.
    /// The data is safe at the destination, verified file count and size.
    /// This is what Explorer's "Move" does.
    #[default]
    Permanent,
    /// Move them to the recycle bin. The space is only freed when the
    /// recycle bin is emptied; folders too big for the recycle bin are
    /// deleted for good by Windows.
    RecycleBin,
}

/// Which step a running relocation is at.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    /// Copying files; [`Progress::done`] grows. Can be cancelled.
    Copying,
    /// Comparing the copy with the source. Can be cancelled.
    Verifying,
    /// Pointing Windows at the new location. Too late to cancel.
    Switching,
    /// Removing the originals. Too late to cancel.
    CleaningUp,
}

/// Progress of a relocation (or of moving it back), passed to the progress
/// callback after every file and at every phase change.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Progress {
    pub phase: Phase,
    /// Copied so far.
    pub done: Size,
    /// Everything to copy.
    pub total: Size,
}

/// Progress callback. Return `ControlFlow::Break(())` to cancel; that is
/// honoured while copying and verifying, and ignored afterwards. It is
/// called after every file, so throttle any UI updates.
pub type OnProgress<'a> = dyn FnMut(&Progress) -> ControlFlow<()> + 'a;

/// What to relocate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RelocateRequest {
    pub folder: KnownFolder,
    /// New location, e.g. `D:\me\Downloads` (see
    /// [`suggested_destination`](crate::suggested_destination)). Must not
    /// exist or be an empty folder.
    pub destination: PathBuf,
    pub cleanup: Cleanup,
    /// Programs that keep files in the folder open (`WeChat.exe` for
    /// Documents, ...). The relocation refuses to start while any of them
    /// runs.
    pub processes: Vec<String>,
    /// Bytes that must stay free on the destination drive after the copy.
    pub reserve: u64,
}

impl RelocateRequest {
    /// Free space kept on the destination drive by default: 512 MiB.
    pub const DEFAULT_RESERVE: u64 = 512 * 1024 * 1024;

    pub fn new(folder: KnownFolder, destination: impl Into<PathBuf>) -> Self {
        RelocateRequest {
            folder,
            destination: destination.into(),
            cleanup: Cleanup::default(),
            processes: Vec::new(),
            reserve: Self::DEFAULT_RESERVE,
        }
    }

    pub fn cleanup(mut self, cleanup: Cleanup) -> Self {
        self.cleanup = cleanup;
        self
    }

    /// Programs that must be closed before relocating.
    pub fn processes<S: Into<String>>(mut self, names: impl IntoIterator<Item = S>) -> Self {
        self.processes = names.into_iter().map(Into::into).collect();
        self
    }
}

/// A checked relocation, ready to run.
#[derive(Debug, Clone)]
pub struct RelocatePlan {
    request: RelocateRequest,
    source: PathBuf,
    preview: Preview,
    running: Vec<String>,
    available: u64,
}

/// Result of [`RelocatePlan::execute`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RelocateReport {
    pub folder: KnownFolder,
    /// Old location.
    pub source: PathBuf,
    /// New location; Windows uses it now.
    pub destination: PathBuf,
    /// What was copied.
    pub copied: Size,
    pub cleanup: Cleanup,
    /// Bytes gone from the old drive (0 with [`Cleanup::RecycleBin`] until
    /// the recycle bin is emptied).
    pub freed: u64,
    /// Original paths of what went to the recycle bin.
    pub recycled: Vec<PathBuf>,
    /// Originals left in place because a program has them open.
    pub skipped_in_use: Vec<PathBuf>,
    /// Originals that could not be removed for other reasons.
    pub failed: Vec<(PathBuf, String)>,
    /// The old folder, when it still exists with something in it. The data
    /// is safe at the destination; the leftover can be deleted later.
    pub leftover: Option<PathBuf>,
}

impl RelocatePlan {
    /// Checks the request and measures the folder. Fails when the folder or
    /// the destination is not suitable (see [`RelocatePlan::execute`]).
    /// Running programs and free space are reported in the plan and
    /// checked again by `execute`.
    pub fn new(
        request: RelocateRequest,
        folders: &dyn KnownFolders,
        guard: &dyn Guard,
    ) -> Result<Self> {
        let source = check(&request, folders, guard)?;
        let mut preview = Preview::of(std::slice::from_ref(&source));
        if request.cleanup == Cleanup::RecycleBin {
            preview.frees = Some(0);
        }
        let running = process::running_processes(&request.processes)
            .map_err(|e| ActionError::io("list programs for", &source, e))?;
        let available = folders
            .free_space(&request.destination)
            .map_err(|e| ActionError::io("check free space at", &request.destination, e))?;
        Ok(RelocatePlan {
            request,
            source,
            preview,
            running,
            available,
        })
    }

    pub fn request(&self) -> &RelocateRequest {
        &self.request
    }

    /// Where the folder is now.
    pub fn source(&self) -> &Path {
        &self.source
    }

    /// Files and bytes to move; `frees` is what the old drive gains at once
    /// (nothing with [`Cleanup::RecycleBin`]).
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

    /// Runs the relocation. Refuses before touching anything when a path is
    /// protected, the folder moved since the plan was made, the destination
    /// is on an unsuitable drive ([`ActionError::UnsuitableDrive`]), not
    /// empty or overlaps the folder, another known folder lies inside the
    /// folder, a listed program runs or the destination lacks space. Once
    /// copying started, a failure or cancel removes the copy and leaves the
    /// folder as it was.
    pub fn execute(
        &self,
        folders: &dyn KnownFolders,
        guard: &dyn Guard,
        progress: &mut OnProgress<'_>,
    ) -> Result<RelocateReport> {
        let req = &self.request;
        let source = check(req, folders, guard)?;
        if lower(&source) != lower(&self.source) {
            return Err(ActionError::Invalid(format!(
                "the folder moved to {} since the preview; check again",
                source.display()
            )));
        }
        let skip = compatibility_links(&source, folders);
        let moved = transfer(
            req.folder,
            &source,
            &req.destination,
            &skip,
            &req.processes,
            req.reserve,
            folders,
            progress,
        )?;

        let mut report = RelocateReport {
            folder: req.folder,
            source: source.clone(),
            destination: req.destination.clone(),
            copied: moved,
            cleanup: req.cleanup,
            freed: 0,
            recycled: Vec::new(),
            skipped_in_use: Vec::new(),
            failed: Vec::new(),
            leftover: None,
        };
        let _ = progress(&Progress {
            phase: Phase::CleaningUp,
            done: moved,
            total: moved,
        });
        let mut left = Leftovers::default();
        match req.cleanup {
            Cleanup::Permanent => fsops::remove_tree(&source, &mut left),
            Cleanup::RecycleBin => crate::delete::recycle(&source, &mut report.recycled, &mut left),
        }
        let remaining = fsops::measure(&source);
        if req.cleanup == Cleanup::Permanent {
            report.freed = moved.bytes.saturating_sub(remaining.bytes);
        }
        report.skipped_in_use = left.in_use;
        report.failed = left.failed;
        report.leftover = non_empty(&source).then_some(source);
        Ok(report)
    }
}

/// Result of [`undo_relocation`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UndoRelocateReport {
    pub folder: KnownFolder,
    /// The original location; Windows uses it again.
    pub source: PathBuf,
    /// Where the folder was moved to.
    pub destination: PathBuf,
    /// What was moved back.
    pub copied: Size,
    /// The destination folder, when it could not be deleted completely.
    /// The data is safe at the source; the leftover can be deleted later.
    pub leftover: Option<PathBuf>,
}

/// Moves a relocated folder back from `destination` to `source`: copies it
/// back, verifies the copy, points Windows at `source` again and deletes
/// `destination`.
///
/// Refuses before touching anything when a path is protected, Windows no
/// longer uses `destination` for the folder, `source` exists and is not an
/// empty folder (originals left behind: delete or move them first), a
/// listed program is running, or the source drive lacks space (data plus
/// `reserve`). A failure or cancel while copying back removes the partial
/// copy; the folder stays usable at `destination`.
#[allow(clippy::too_many_arguments)]
pub fn undo_relocation(
    folder: KnownFolder,
    source: &Path,
    destination: &Path,
    processes: &[String],
    reserve: u64,
    folders: &dyn KnownFolders,
    guard: &dyn Guard,
    progress: &mut OnProgress<'_>,
) -> Result<UndoRelocateReport> {
    guard::check(guard, source)?;
    guard::check(guard, destination)?;
    let current = folders
        .location(folder)
        .map_err(|e| ActionError::io("look up the location of", folder.key(), e))?;
    if lower(&current) != lower(destination) {
        return Err(ActionError::Invalid(format!(
            "Windows now keeps this folder in {}, not in {}; it was changed after the move",
            current.display(),
            destination.display()
        )));
    }
    check_folder(destination)?;
    check_free_target(source)?;
    let moved = transfer(
        folder,
        destination,
        source,
        &[],
        processes,
        reserve,
        folders,
        progress,
    )?;
    let _ = progress(&Progress {
        phase: Phase::CleaningUp,
        done: moved,
        total: moved,
    });
    let mut left = Leftovers::default();
    fsops::remove_tree(destination, &mut left);
    Ok(UndoRelocateReport {
        folder,
        source: source.to_path_buf(),
        destination: destination.to_path_buf(),
        copied: moved,
        leftover: destination.exists().then(|| destination.to_path_buf()),
    })
}

/// Steps shared by moving and moving back: programs closed, free space,
/// copy, verify, switch the location. On failure or cancel the copy is
/// removed and `to` restored; `from` and the location are untouched.
#[allow(clippy::too_many_arguments)]
fn transfer(
    folder: KnownFolder,
    from: &Path,
    to: &Path,
    skip_links: &[PathBuf],
    processes: &[String],
    reserve: u64,
    folders: &dyn KnownFolders,
    progress: &mut OnProgress<'_>,
) -> Result<Size> {
    let running = process::running_processes(processes)
        .map_err(|e| ActionError::io("list programs for", from, e))?;
    if !running.is_empty() {
        return Err(ActionError::ProcessesRunning(running));
    }
    let expected = fsops::measure_strict(from).map_err(|e| ActionError::io("read", from, e))?;
    let needed = expected.bytes.saturating_add(reserve);
    let available = folders
        .free_space(to)
        .map_err(|e| ActionError::io("check free space at", to, e))?;
    if available < needed {
        return Err(ActionError::NotEnoughSpace {
            path: to.to_path_buf(),
            needed,
            available,
        });
    }

    let target = Target::prepare(to)?;
    let result = (|| {
        let mut on_file = |done: Size| {
            progress(&Progress {
                phase: Phase::Copying,
                done,
                total: expected,
            })
        };
        let copied = fsops::copy_tree_with(from, to, skip_links, &mut on_file)?;
        if progress(&Progress {
            phase: Phase::Verifying,
            done: copied,
            total: expected,
        })
        .is_break()
        {
            return Err(ActionError::Cancelled);
        }
        let from_now = fsops::measure_strict(from).map_err(|e| ActionError::io("read", from, e))?;
        let copy = fsops::measure_strict(to).map_err(|e| ActionError::io("read", to, e))?;
        if copy != from_now || copy != expected || copy != copied {
            return Err(ActionError::VerifyFailed {
                expected_files: from_now.files,
                expected_bytes: from_now.bytes,
                actual_files: copy.files,
                actual_bytes: copy.bytes,
            });
        }
        // Keeps the folder's localized name and icon (desktop.ini needs
        // the folder's read-only or system attribute).
        copy_folder_attributes(from, to);
        // Too late to cancel from here on.
        let _ = progress(&Progress {
            phase: Phase::Switching,
            done: copy,
            total: expected,
        });
        folders
            .set_location(folder, to)
            .map_err(|e| ActionError::io("change the folder location to", to, e))?;
        Ok(copy)
    })();
    if result.is_err() {
        target.restore();
    }
    result
}

/// The compatibility links directly in `folder`: directory links named
/// `My Music`, `My Pictures` or `My Videos` that point at this account's
/// Music, Pictures or Videos folder (where it is now, or its default place
/// in the user profile). Windows creates them in every new account's
/// Documents for old programs; Explorer's "Move" leaves them behind, and so
/// does a relocation. They are removed with the originals.
fn compatibility_links(folder: &Path, folders: &dyn KnownFolders) -> Vec<PathBuf> {
    let profile = std::env::var_os("USERPROFILE").map(PathBuf::from);
    [
        ("My Music", KnownFolder::Music, "Music"),
        ("My Pictures", KnownFolder::Pictures, "Pictures"),
        ("My Videos", KnownFolder::Videos, "Videos"),
    ]
    .into_iter()
    .filter_map(|(name, known, default)| {
        let link = folder.join(name);
        let meta = fs::symlink_metadata(&link).ok()?;
        if !fsops::is_link(&meta) {
            return None;
        }
        let target = lower(&strip_verbatim(&link_target(&link).ok()?));
        let mut allowed: Vec<PathBuf> = folders.location(known).into_iter().collect();
        allowed.extend(profile.as_ref().map(|p| p.join(default)));
        allowed
            .iter()
            .any(|place| lower(place) == target)
            .then_some(link)
    })
    .collect()
}

/// Checks a relocation request; returns the folder's current location.
fn check(req: &RelocateRequest, folders: &dyn KnownFolders, guard: &dyn Guard) -> Result<PathBuf> {
    let source = folders
        .location(req.folder)
        .map_err(|e| ActionError::io("look up the location of", req.folder.key(), e))?;
    guard::check(guard, &source)?;
    guard::check(guard, &req.destination)?;
    match folders.drive_kind(&req.destination) {
        DriveKind::Fixed => {}
        drive => {
            return Err(ActionError::UnsuitableDrive {
                path: req.destination.clone(),
                drive,
            })
        }
    }
    check_folder(&source)?;
    if let Some(cloud) = onedrive_root(&source) {
        return Err(ActionError::Invalid(format!(
            "{} is kept in sync by OneDrive ({}); stop backing up this folder in OneDrive first",
            source.display(),
            cloud.display()
        )));
    }
    let (src, dst) = (lower(&source), lower(&req.destination));
    if src.starts_with(&dst) || dst.starts_with(&src) {
        return Err(ActionError::Invalid(format!(
            "{} and {} overlap",
            source.display(),
            req.destination.display()
        )));
    }
    // Moving a folder that holds another known folder (or shares its
    // location) would delete that folder's files from under it.
    for other in KnownFolder::ALL {
        if other == req.folder {
            continue;
        }
        if let Ok(path) = folders.location(other) {
            if lower(&path).starts_with(&src) {
                return Err(ActionError::Invalid(format!(
                    "{} holds the {} folder ({}); move that one elsewhere first",
                    source.display(),
                    other.key(),
                    path.display()
                )));
            }
        }
    }
    check_free_target(&req.destination)?;
    Ok(source)
}

/// The folder must exist and be a real folder, not a link.
fn check_folder(path: &Path) -> Result<()> {
    let meta = fs::symlink_metadata(path).map_err(|e| ActionError::io("read", path, e))?;
    if fsops::is_link(&meta) {
        return Err(ActionError::Invalid(format!(
            "{} is a link; move the folder it points at instead",
            path.display()
        )));
    }
    if !meta.is_dir() {
        return Err(ActionError::Invalid(format!(
            "{} is not a folder",
            path.display()
        )));
    }
    Ok(())
}

/// The place to copy to must not exist or be an empty folder.
fn check_free_target(path: &Path) -> Result<()> {
    if let Ok(meta) = fs::symlink_metadata(path) {
        let empty = meta.is_dir() && !fsops::is_link(&meta) && !non_empty(path);
        if !empty {
            return Err(ActionError::Invalid(format!(
                "{} already exists and is not an empty folder",
                path.display()
            )));
        }
    }
    Ok(())
}

/// Whether `path` is a folder with anything in it (or not a folder).
fn non_empty(path: &Path) -> bool {
    match fs::read_dir(path) {
        Ok(mut entries) => entries.next().is_some(),
        Err(_) => path.symlink_metadata().is_ok(),
    }
}

/// The OneDrive folder `path` lies in, if any.
fn onedrive_root(path: &Path) -> Option<PathBuf> {
    let path = lower(path);
    ["OneDrive", "OneDriveConsumer", "OneDriveCommercial"]
        .into_iter()
        .filter_map(std::env::var_os)
        .map(PathBuf::from)
        .filter(|root| root.is_absolute())
        .find(|root| path.starts_with(lower(root)))
}

/// The folder a copy goes to, made ready: missing parents created and an
/// empty folder at the path removed. [`Target::restore`] puts things back.
struct Target {
    path: PathBuf,
    existed: bool,
    created: Vec<PathBuf>,
}

impl Target {
    fn prepare(path: &Path) -> Result<Self> {
        let parent = path
            .parent()
            .ok_or_else(|| ActionError::Invalid(format!("{} has no parent", path.display())))?;
        let created: Vec<PathBuf> = parent
            .ancestors()
            .take_while(|p| !p.exists())
            .map(Path::to_path_buf)
            .collect();
        fs::create_dir_all(parent).map_err(|e| ActionError::io("create", parent, e))?;
        let existed = path.exists();
        if existed {
            fs::remove_dir(path).map_err(|e| ActionError::io("replace", path, e))?;
        }
        Ok(Target {
            path: path.to_path_buf(),
            existed,
            created,
        })
    }

    /// Removes the copy and what `prepare` created; recreates the empty
    /// folder that was there.
    fn restore(&self) {
        let mut left = Leftovers::default();
        fsops::remove_tree(&self.path, &mut left);
        if self.existed {
            let _ = fs::create_dir(&self.path);
        }
        // Innermost first; stops at the first one that is not empty.
        for dir in &self.created {
            if fs::remove_dir(dir).is_err() {
                break;
            }
        }
    }
}

/// Copies the read-only, hidden and system attributes of folder `from` to
/// `to`. Best effort.
#[cfg(windows)]
fn copy_folder_attributes(from: &Path, to: &Path) {
    #![allow(unsafe_code)]
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::fs::MetadataExt;

    use windows_sys::Win32::Storage::FileSystem::SetFileAttributesW;

    const KEPT: u32 = 0x1 | 0x2 | 0x4; // READONLY | HIDDEN | SYSTEM
    let (Ok(src), Ok(dst)) = (fs::metadata(from), fs::metadata(to)) else {
        return;
    };
    let wanted = src.file_attributes() & KEPT;
    if wanted == 0 {
        return;
    }
    let attributes = (dst.file_attributes() & !KEPT) | wanted;
    let wide: Vec<u16> = to
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    // SAFETY: `wide` is NUL-terminated.
    unsafe { SetFileAttributesW(wide.as_ptr(), attributes) };
}

#[cfg(not(windows))]
fn copy_folder_attributes(_from: &Path, _to: &Path) {}
