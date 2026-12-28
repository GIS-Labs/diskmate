//! The biggest files of a scanned tree.
//!
//! A [`DirTree`] keeps the size of every directory but not its files. To
//! list the biggest files, [`largest_files`] lists directories again, but
//! only the few that can hold one: a file is never bigger than the files
//! directly in its directory ([`DirNode::own`](crate::DirNode::own)), so
//! directories are read from the biggest `own` down, and reading stops as
//! soon as the next directory's `own` cannot beat the smallest file kept.
//! On a whole drive that is usually a few hundred directories, well under a
//! second.
//!
//! The list is exact except for two cases:
//!
//! - Directories the user cannot list (the MFT shows them, for example
//!   `System Volume Information`) are skipped and reported in
//!   [`LargestFiles::unreadable`].
//! - A file with several hard links counts in the tree in the directory
//!   holding all its links, so its own directory may look too small and be
//!   passed over. Big files rarely have hard links.

use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashSet};
use std::path::PathBuf;

use crate::size::Sizer;
use crate::{CancelToken, DirTree, ScanError, Skipped};

/// One file of [`largest_files`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LargeFile {
    /// Full path of the file.
    pub path: PathBuf,
    /// Length of the file ("Size" in Explorer).
    pub logical: u64,
    /// Space the file takes on disk ("Size on disk" in Explorer).
    pub allocated: u64,
}

/// Result of [`largest_files`].
#[derive(Debug, Clone, Default)]
pub struct LargestFiles {
    /// Biggest first, by on-disk size.
    pub files: Vec<LargeFile>,
    /// Directories listed to find them.
    pub dirs_read: usize,
    /// Directories that could not be listed; files in them are missing.
    pub unreadable: Vec<Skipped>,
}

/// The `count` biggest files (by on-disk size) in `tree`, read from the
/// file system. The tree must describe folders on this computer, as a scan
/// of it returns. Symbolic links count as nothing. Blocks; run it on a
/// worker thread.
pub fn largest_files(
    tree: &DirTree,
    count: usize,
    cancel: &CancelToken,
) -> Result<LargestFiles, ScanError> {
    let mut result = LargestFiles::default();
    if count == 0 {
        return Ok(result);
    }
    let root = tree.path(tree.root());
    let sizer = Sizer::for_volume_of(&root);

    let mut dirs: Vec<usize> = (0..tree.len())
        .filter(|&i| tree.nodes()[i].own.allocated > 0)
        .collect();
    dirs.sort_by_key(|&i| Reverse(tree.nodes()[i].own.allocated));

    // Smallest kept file on top: `Reverse` turns the max-heap into a
    // min-heap. Ties are broken by path so the result does not depend on
    // the order directories are listed in.
    let mut kept: BinaryHeap<Reverse<(u64, Reverse<PathBuf>, u64)>> = BinaryHeap::new();
    let mut seen_links = HashSet::new();
    for i in dirs {
        if cancel.is_cancelled() {
            return Err(ScanError::Cancelled);
        }
        let own = tree.nodes()[i].own.allocated;
        if kept.len() >= count {
            let Some(Reverse((smallest, _, _))) = kept.peek() else {
                break;
            };
            if own <= *smallest {
                break;
            }
        }
        let dir = tree.path(crate::NodeId(i));
        result.dirs_read += 1;
        let entries = match std::fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(err) => {
                result.unreadable.push(Skipped {
                    path: dir,
                    reason: err.to_string(),
                });
                continue;
            }
        };
        for entry in entries.flatten() {
            // `file_type` does not follow links: symlinks are not files.
            if !entry.file_type().is_ok_and(|t| t.is_file()) {
                continue;
            }
            // The length comes with the directory listing; opening the
            // file for its on-disk size is only worth it when it could
            // make the list.
            if kept.len() >= count {
                let len = entry.metadata().map_or(u64::MAX, |m| m.len());
                if let Some(Reverse((smallest, _, _))) = kept.peek() {
                    if sizer.max_allocated(len) < *smallest {
                        continue;
                    }
                }
            }
            let path = entry.path();
            let Ok(info) = sizer.file_info(&path) else {
                continue;
            };
            if info.links > 1 {
                if let Some(id) = info.id {
                    if !seen_links.insert(id) {
                        continue;
                    }
                }
            }
            kept.push(Reverse((info.allocated, Reverse(path), info.logical)));
            if kept.len() > count {
                kept.pop();
            }
        }
    }

    let mut files: Vec<LargeFile> = kept
        .into_iter()
        .map(|Reverse((allocated, Reverse(path), logical))| LargeFile {
            path,
            logical,
            allocated,
        })
        .collect();
    files.sort_by(|a, b| {
        b.allocated
            .cmp(&a.allocated)
            .then_with(|| a.path.cmp(&b.path))
    });
    result.files = files;
    Ok(result)
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;
    use crate::{scan, ScanOptions};

    fn write(path: &std::path::Path, len: usize) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, vec![1u8; len]).unwrap();
    }

    fn tree_of(root: &std::path::Path) -> DirTree {
        scan(&ScanOptions::new(root), &CancelToken::new(), |_| {})
            .unwrap()
            .tree
    }

    #[test]
    fn lists_the_biggest_files_biggest_first() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write(&root.join("a/big.bin"), 900_000);
        write(&root.join("a/small.txt"), 10);
        write(&root.join("b/c/middle.bin"), 400_000);
        write(&root.join("b/c/tiny.txt"), 5);
        write(&root.join("top.bin"), 600_000);

        let found = largest_files(&tree_of(root), 3, &CancelToken::new()).unwrap();
        let names: Vec<_> = found
            .files
            .iter()
            .map(|f| f.path.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, ["big.bin", "top.bin", "middle.bin"]);
        assert_eq!(found.files[0].logical, 900_000);
        assert!(found.files[0].allocated >= 900_000);
        assert!(found.unreadable.is_empty());
    }

    #[test]
    fn stops_reading_when_no_directory_can_hold_a_bigger_file() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write(&root.join("huge/one.bin"), 2_000_000);
        for i in 0..20 {
            write(&root.join(format!("many/d{i}/f.txt")), 100 + i);
        }

        let found = largest_files(&tree_of(root), 1, &CancelToken::new()).unwrap();
        assert_eq!(found.files.len(), 1);
        assert!(found.files[0].path.ends_with("one.bin"));
        assert!(
            found.dirs_read <= 2,
            "read {} directories, only the biggest is needed",
            found.dirs_read
        );
    }

    #[test]
    fn fewer_files_than_asked_and_zero() {
        let dir = tempfile::tempdir().unwrap();
        write(&dir.path().join("x/only.bin"), 1000);
        let tree = tree_of(dir.path());
        assert_eq!(
            largest_files(&tree, 50, &CancelToken::new())
                .unwrap()
                .files
                .len(),
            1
        );
        assert!(largest_files(&tree, 0, &CancelToken::new())
            .unwrap()
            .files
            .is_empty());
    }

    #[test]
    fn folders_that_are_gone_are_reported_not_fatal() {
        let dir = tempfile::tempdir().unwrap();
        write(&dir.path().join("gone/f.bin"), 5000);
        write(&dir.path().join("kept/g.bin"), 3000);
        let tree = tree_of(dir.path());
        fs::remove_dir_all(dir.path().join("gone")).unwrap();

        let found = largest_files(&tree, 5, &CancelToken::new()).unwrap();
        assert_eq!(found.files.len(), 1);
        assert!(found.files[0].path.ends_with("g.bin"));
        assert_eq!(found.unreadable.len(), 1);
        assert!(found.unreadable[0].path.ends_with("gone"));
    }

    #[test]
    fn cancelling_stops_it() {
        let dir = tempfile::tempdir().unwrap();
        write(&dir.path().join("f.bin"), 10);
        let tree = tree_of(dir.path());
        let cancel = CancelToken::new();
        cancel.cancel();
        assert!(matches!(
            largest_files(&tree, 5, &cancel),
            Err(ScanError::Cancelled)
        ));
    }
}
