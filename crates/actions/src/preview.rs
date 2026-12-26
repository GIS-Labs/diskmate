//! What an action will touch, computed before it runs.

use std::path::{Path, PathBuf};

use crate::fsops;

/// Number of files and their total size (logical bytes).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Size {
    pub files: u64,
    pub bytes: u64,
}

impl std::ops::AddAssign for Size {
    fn add_assign(&mut self, other: Self) {
        self.files = self.files.saturating_add(other.files);
        self.bytes = self.bytes.saturating_add(other.bytes);
    }
}

/// One path an action involves.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PathPreview {
    pub path: PathBuf,
    /// Whether the path exists right now.
    pub exists: bool,
    /// Files and bytes below the path (links are not followed). Parts that
    /// could not be read are left out.
    pub size: Size,
}

impl PathPreview {
    pub(crate) fn measure(path: &Path) -> Self {
        PathPreview {
            path: path.to_path_buf(),
            exists: path.symlink_metadata().is_ok(),
            size: fsops::measure(path),
        }
    }
}

/// What an action will do, shown to the user before it runs.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Preview {
    /// Paths involved.
    pub paths: Vec<PathPreview>,
    /// Sum over `paths`.
    pub total: Size,
    /// Bytes the action is expected to free on the drive of the paths.
    /// `None` when it cannot be known in advance (compacting a virtual
    /// disk).
    pub frees: Option<u64>,
}

impl Preview {
    /// Measures `paths`; `frees` is their total size.
    pub(crate) fn of(paths: &[PathBuf]) -> Self {
        let paths: Vec<PathPreview> = paths.iter().map(|p| PathPreview::measure(p)).collect();
        let mut total = Size::default();
        for p in &paths {
            total += p.size;
        }
        Preview {
            paths,
            total,
            frees: Some(total.bytes),
        }
    }
}
