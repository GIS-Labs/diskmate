//! The biggest files of a scanned tree.
//!
//! A [`DirTree`] keeps the size of every directory but not its files. To
//! list the biggest files, [`largest_files`] lists directories again, but
//! only the few that can hold one: a file is never longer than the files
//! directly in its directory together ([`DirNode::own`](crate::DirNode::own)),
//! so directories are listed from the biggest `own` down, and listing stops
//! as soon as the next directory cannot hold a file bigger than the
//! smallest one kept.
//!
//! Opening a file to read its on-disk size is what costs time on a cold
//! disk, so files are first ranked by the length the directory listing
//! gives for free (rounded up to whole clusters, the most a file can take
//! on disk), and only opened when no file still unlisted or unopened can
//! beat them. That is little more than the files returned. On a whole drive
//! it takes a few hundred directory listings, well under a second when the
//! scan has just read them.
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
use crate::{CancelToken, DirTree, NodeId, ScanError, Skipped};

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
    /// Files opened for their on-disk size.
    pub files_opened: usize,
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
    let nodes = tree.nodes();
    let sizer = Sizer::for_volume_of(&tree.path(tree.root()));
    // The most any file directly in directory `i` can take on disk.
    let dir_bound = |i: usize| sizer.max_allocated(nodes[i].own.logical);

    let mut dirs: Vec<usize> = (0..nodes.len())
        .filter(|&i| nodes[i].own.logical > 0)
        .collect();
    dirs.sort_by_key(|&i| Reverse(nodes[i].own.logical));
    let mut dirs = dirs.into_iter().peekable();

    // Listed files not opened yet, by the most they can take on disk.
    let mut candidates: BinaryHeap<(u64, Reverse<PathBuf>)> = BinaryHeap::new();
    // Opened files, smallest on top: `Reverse` turns the max-heap into a
    // min-heap. Ties are broken by path so the result does not depend on
    // the order directories are listed in.
    let mut kept: BinaryHeap<Reverse<(u64, Reverse<PathBuf>, u64)>> = BinaryHeap::new();
    let mut seen_links = HashSet::new();
    loop {
        if cancel.is_cancelled() {
            return Err(ScanError::Cancelled);
        }
        // Size a file must exceed to make the list, once it is full.
        let floor = match kept.peek() {
            Some(Reverse((smallest, _, _))) if kept.len() >= count => Some(*smallest),
            _ => None,
        };
        let beats = |bound: u64| floor.is_none_or(|floor| bound > floor);
        let next_dir = dirs.peek().map(|&i| dir_bound(i));
        let best = candidates.peek().map(|(bound, _)| *bound);

        match (best, next_dir) {
            // No file still unlisted can be bigger than this one.
            (Some(bound), next) if beats(bound) && next.is_none_or(|d| bound >= d) => {
                let Some((_, Reverse(path))) = candidates.pop() else {
                    break;
                };
                result.files_opened += 1;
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
            (_, Some(bound)) if beats(bound) => {
                let Some(i) = dirs.next() else {
                    break;
                };
                let dir = tree.path(NodeId(i));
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
                    // `file_type` does not follow links: symlinks are not
                    // files.
                    if !entry.file_type().is_ok_and(|t| t.is_file()) {
                        continue;
                    }
                    // The length comes with the listing; when it does not,
                    // the file is opened to find out.
                    let bound = entry
                        .metadata()
                        .map_or(u64::MAX, |m| sizer.max_allocated(m.len()));
                    if beats(bound) {
                        candidates.push((bound, Reverse(entry.path())));
                    }
                }
            }
            _ => break,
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
    fn opens_only_the_files_that_can_make_the_list() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write(&root.join("mixed/big.bin"), 1_000_000);
        write(&root.join("mixed/second.bin"), 700_000);
        for i in 0..50 {
            write(&root.join(format!("mixed/small{i}.txt")), 100);
        }

        let found = largest_files(&tree_of(root), 2, &CancelToken::new()).unwrap();
        assert_eq!(found.files.len(), 2);
        assert!(found.files[0].path.ends_with("big.bin"));
        assert!(found.files[1].path.ends_with("second.bin"));
        assert_eq!(found.files_opened, 2, "the small files are never opened");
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
