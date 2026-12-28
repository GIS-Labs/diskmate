//! File system helpers shared by the actions. None of them follow
//! directory links (symlinks or junctions).

use std::fs::{self, Metadata};
use std::io;
use std::ops::ControlFlow;
use std::path::{Path, PathBuf};

use crate::{ActionError, Result, Size};

/// Whether the entry is a symbolic link or a junction (a name surrogate
/// reparse point). Such entries are never descended into.
pub(crate) fn is_link(meta: &Metadata) -> bool {
    meta.file_type().is_symlink()
}

/// Whether a link points at a directory (and must be removed with
/// `remove_dir`).
fn is_dir_link(meta: &Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x10;
        meta.file_attributes() & FILE_ATTRIBUTE_DIRECTORY != 0
    }
    #[cfg(not(windows))]
    {
        let _ = meta;
        false
    }
}

/// Files and bytes below `path`. Links count as nothing; parts that cannot
/// be read are left out.
pub(crate) fn measure(path: &Path) -> Size {
    let mut size = Size::default();
    let _ = walk(path, false, &mut size);
    size
}

/// Like [`measure`], but fails on the first entry that cannot be read.
pub(crate) fn measure_strict(path: &Path) -> io::Result<Size> {
    let mut size = Size::default();
    walk(path, true, &mut size)?;
    Ok(size)
}

fn walk(path: &Path, strict: bool, size: &mut Size) -> io::Result<()> {
    let meta = fs::symlink_metadata(path)?;
    if is_link(&meta) {
        return Ok(());
    }
    if !meta.is_dir() {
        *size += Size {
            files: 1,
            bytes: meta.len(),
        };
        return Ok(());
    }
    for entry in fs::read_dir(path)? {
        let result = entry.and_then(|e| walk(&e.path(), strict, size));
        if strict {
            result?;
        }
    }
    Ok(())
}

/// Whether the error means another program has the file open.
pub(crate) fn is_in_use_error(err: &io::Error) -> bool {
    // ERROR_SHARING_VIOLATION, ERROR_LOCK_VIOLATION
    cfg!(windows) && matches!(err.raw_os_error(), Some(32 | 33))
}

/// Whether another program has the file or directory open in a way that
/// prevents deleting or moving it.
pub(crate) fn in_use(path: &Path) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // Needed to open a directory handle.
        const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
        match fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
            .open(path)
        {
            Ok(_) => false,
            Err(e) => is_in_use_error(&e),
        }
    }
    #[cfg(not(windows))]
    {
        let _ = path;
        false
    }
}

/// Whether a path is at least `MAX_PATH` (260 UTF-16 units) long. The shell
/// cannot recycle such entries reliably.
pub(crate) fn too_long_for_shell(path: &Path) -> bool {
    const MAX_PATH: usize = 260;
    #[cfg(windows)]
    let len = {
        use std::os::windows::ffi::OsStrExt;
        path.as_os_str().encode_wide().count()
    };
    #[cfg(not(windows))]
    let len = path.as_os_str().len();
    len >= MAX_PATH
}

/// Whether `path` or anything below it is in use or has a path too long
/// for the shell, so that the folder cannot be recycled in one go. Links are
/// not followed.
pub(crate) fn blocks_recycling(path: &Path) -> bool {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return false;
    };
    if too_long_for_shell(path) || in_use(path) {
        return true;
    }
    if !meta.is_dir() || is_link(&meta) {
        return false;
    }
    fs::read_dir(path)
        .map(|entries| entries.flatten().any(|e| blocks_recycling(&e.path())))
        .unwrap_or(false)
}

/// What [`remove_tree`] could not remove.
#[derive(Debug, Default)]
pub(crate) struct Leftovers {
    /// Files and directories that are open in another program.
    pub in_use: Vec<PathBuf>,
    /// Other failures, with the error message.
    pub failed: Vec<(PathBuf, String)>,
}

impl Leftovers {
    pub(crate) fn count(&self) -> usize {
        self.in_use.len() + self.failed.len()
    }

    pub(crate) fn record(&mut self, path: &Path, err: &io::Error) {
        if is_in_use_error(err) || in_use(path) {
            self.in_use.push(path.to_path_buf());
        } else {
            self.failed.push((path.to_path_buf(), err.to_string()));
        }
    }
}

/// Permanently deletes `path` and everything below it, carrying on past
/// files that cannot be deleted. Links are removed, never followed.
pub(crate) fn remove_tree(path: &Path, left: &mut Leftovers) {
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return,
        Err(e) => return left.record(path, &e),
    };
    if is_link(&meta) {
        let result = if is_dir_link(&meta) {
            fs::remove_dir(path)
        } else {
            fs::remove_file(path)
        };
        if let Err(e) = result {
            left.record(path, &e);
        }
        return;
    }
    if !meta.is_dir() {
        if let Err(e) = retry_read_only(path, &meta, || fs::remove_file(path)) {
            left.record(path, &e);
        }
        return;
    }
    let before = left.count();
    match fs::read_dir(path) {
        Ok(entries) => {
            for entry in entries {
                match entry {
                    Ok(entry) => remove_tree(&entry.path(), left),
                    Err(e) => left.record(path, &e),
                }
            }
        }
        Err(e) => return left.record(path, &e),
    }
    if let Err(e) = retry_read_only(path, &meta, || fs::remove_dir(path)) {
        // A directory that still holds leftovers is expected to fail; only
        // report it when its contents are all gone.
        if left.count() == before && e.kind() != io::ErrorKind::NotFound {
            left.record(path, &e);
        }
    }
}

/// Runs `op`; if it fails because the entry is read-only, clears the flag
/// and tries once more.
fn retry_read_only(
    path: &Path,
    meta: &Metadata,
    op: impl Fn() -> io::Result<()>,
) -> io::Result<()> {
    match op() {
        Err(e) if e.kind() == io::ErrorKind::PermissionDenied && meta.permissions().readonly() => {
            let mut perms = meta.permissions();
            #[allow(clippy::permissions_set_readonly_false)]
            perms.set_readonly(false);
            fs::set_permissions(path, perms)?;
            op()
        }
        other => other,
    }
}

/// Copies the directory `src` to `dst` (which must not exist yet). Fails on
/// the first error, and on links inside `src`, which a copy cannot keep
/// intact. Returns what was copied.
pub(crate) fn copy_tree(src: &Path, dst: &Path) -> Result<Size> {
    copy_tree_with(src, dst, &[], &mut |_| ControlFlow::Continue(()))
}

/// Like [`copy_tree`], calling `on_file` with what was copied so far after
/// each file. When it returns `Break`, copying stops with
/// [`ActionError::Cancelled`]; what was copied stays in `dst` for the caller
/// to remove. Links listed in `skip_links` (paths below `src`) are left out
/// instead of failing the copy.
pub(crate) fn copy_tree_with(
    src: &Path,
    dst: &Path,
    skip_links: &[PathBuf],
    on_file: &mut dyn FnMut(Size) -> ControlFlow<()>,
) -> Result<Size> {
    fs::create_dir(dst).map_err(|e| ActionError::io("create", dst, e))?;
    let mut size = Size::default();
    copy_dir_contents(src, dst, &mut size, skip_links, on_file)?;
    Ok(size)
}

fn copy_dir_contents(
    src: &Path,
    dst: &Path,
    size: &mut Size,
    skip_links: &[PathBuf],
    on_file: &mut dyn FnMut(Size) -> ControlFlow<()>,
) -> Result<()> {
    let entries = fs::read_dir(src).map_err(|e| ActionError::io("read", src, e))?;
    for entry in entries {
        let entry = entry.map_err(|e| ActionError::io("read", src, e))?;
        let from = entry.path();
        let to = dst.join(entry.file_name());
        let meta = fs::symlink_metadata(&from).map_err(|e| ActionError::io("read", &from, e))?;
        if is_link(&meta) {
            if skip_links.contains(&from) {
                continue;
            }
            return Err(ActionError::Invalid(format!(
                "{} is a link; folders that contain links cannot be migrated",
                from.display()
            )));
        }
        if meta.is_dir() {
            fs::create_dir(&to).map_err(|e| ActionError::io("create", &to, e))?;
            copy_dir_contents(&from, &to, size, skip_links, on_file)?;
        } else {
            let bytes = fs::copy(&from, &to).map_err(|e| {
                if is_in_use_error(&e) {
                    ActionError::InUse { path: from.clone() }
                } else {
                    ActionError::io("copy", &from, e)
                }
            })?;
            *size += Size { files: 1, bytes };
            if on_file(*size).is_break() {
                return Err(ActionError::Cancelled);
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn measure_counts_files_and_bytes() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir_all(dir.path().join("a/b")).unwrap();
        fs::write(dir.path().join("a/x"), b"12345").unwrap();
        fs::write(dir.path().join("a/b/y"), b"123").unwrap();
        let expected = Size { files: 2, bytes: 8 };
        assert_eq!(measure(dir.path()), expected);
        assert_eq!(measure_strict(dir.path()).unwrap(), expected);
        assert_eq!(measure(&dir.path().join("missing")), Size::default());
        assert!(measure_strict(&dir.path().join("missing")).is_err());
    }

    #[test]
    fn remove_tree_handles_read_only_files() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("t");
        fs::create_dir_all(target.join("sub")).unwrap();
        let file = target.join("sub/ro.txt");
        fs::write(&file, b"x").unwrap();
        let mut perms = fs::metadata(&file).unwrap().permissions();
        perms.set_readonly(true);
        fs::set_permissions(&file, perms).unwrap();

        let mut left = Leftovers::default();
        remove_tree(&target, &mut left);
        assert_eq!(left.count(), 0, "{left:?}");
        assert!(!target.exists());
    }

    #[test]
    fn copy_tree_copies_everything() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("src");
        fs::create_dir_all(src.join("a/b")).unwrap();
        fs::create_dir_all(src.join("empty")).unwrap();
        fs::write(src.join("a/b/f"), b"hello").unwrap();
        let dst = dir.path().join("dst");
        let size = copy_tree(&src, &dst).unwrap();
        assert_eq!(size, Size { files: 1, bytes: 5 });
        assert_eq!(fs::read(dst.join("a/b/f")).unwrap(), b"hello");
        assert!(dst.join("empty").is_dir());
    }
}
