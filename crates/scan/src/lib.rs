//! Scan engine: walks directories and aggregates sizes.
//!
//! [`scan`] walks a drive or directory in parallel with `jwalk` and returns a
//! [`DirTree`] in which every directory knows the logical size and the
//! on-disk size of its contents.
//!
//! - Directory symlinks and junctions are not followed, so nothing is counted
//!   twice. File symlinks count as zero bytes.
//! - Directories that cannot be read (for example "Access denied") are
//!   recorded in [`ScanOutput::skipped`] and the scan carries on.
//! - Progress is reported through a callback; a [`CancelToken`] stops the scan.
//! - A file with several hard links counts once, in the deepest directory
//!   that contains all its links, and only when all its links lie inside
//!   the scanned tree. Every directory's total is therefore the space that
//!   deleting it would free. (Explorer counts each link.)
//!
//! [`mft`] reads the same tree straight from the NTFS master file table,
//! much faster, when the process has administrator rights.
//!
//! [`largest_files`] lists the biggest files of a scanned tree.

mod files;
mod kinds;
pub mod mft;
mod size;
mod tree;

use std::collections::HashMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use jwalk::{ClientState, Parallelism, WalkDirGeneric};

pub use files::{largest_files, LargeFile, LargestFiles};
pub use kinds::{FileKind, KindSizes, KIND_COUNT};
use size::{FileId, Sizer};
pub use tree::{DirNode, DirTree, InvalidTree, NodeId, Usage};

/// File attributes for which the length says little about the space used:
/// compressed and sparse files, and cloud placeholders (OneDrive) whose data
/// may not be on the disk at all. For these the on-disk size is what the
/// file system reports as stored.
pub(crate) const NOT_FULLY_ALLOCATED: u32 = 0x800 // FILE_ATTRIBUTE_COMPRESSED
    | 0x200 // FILE_ATTRIBUTE_SPARSE_FILE
    | 0x1000 // FILE_ATTRIBUTE_OFFLINE
    | 0x40000 // FILE_ATTRIBUTE_RECALL_ON_OPEN
    | 0x400000; // FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS

/// What to scan and how.
#[derive(Debug, Clone)]
pub struct ScanOptions {
    /// Drive (for example `C:\`) or directory to scan.
    pub root: PathBuf,
    /// Directories to leave out entirely, together with everything below them.
    pub exclude_dirs: Vec<PathBuf>,
    /// Worker threads; `None` uses one per logical CPU.
    pub threads: Option<usize>,
    /// Minimum time between two progress callbacks.
    pub progress_interval: Duration,
}

impl ScanOptions {
    /// Options for scanning `root` with default settings.
    pub fn new(root: impl Into<PathBuf>) -> Self {
        ScanOptions {
            root: root.into(),
            exclude_dirs: Vec::new(),
            threads: None,
            progress_interval: Duration::from_millis(100),
        }
    }
}

/// Snapshot of a running scan, passed to the progress callback.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Progress {
    /// Files counted so far.
    pub files: u64,
    /// Directories visited so far, including the root.
    pub dirs: u64,
    /// Logical size of the files counted so far.
    pub logical: u64,
    /// On-disk size of the files counted so far.
    pub allocated: u64,
    /// Directory most recently reached.
    pub current_dir: PathBuf,
}

/// Stops a running scan from another thread. Clones share the same flag.
#[derive(Debug, Clone, Default)]
pub struct CancelToken(Arc<AtomicBool>);

impl CancelToken {
    /// Creates a token that has not been cancelled.
    pub fn new() -> Self {
        Self::default()
    }

    /// Asks the scan to stop as soon as possible.
    pub fn cancel(&self) {
        self.0.store(true, Ordering::Relaxed);
    }

    /// Whether [`cancel`](Self::cancel) has been called.
    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }
}

/// A path the scan could not read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Skipped {
    /// The directory or file.
    pub path: PathBuf,
    /// Why it was skipped.
    pub reason: String,
}

/// Result of a finished scan.
#[derive(Debug, Clone)]
pub struct ScanOutput {
    /// Directory tree with aggregated sizes.
    pub tree: DirTree,
    /// Directories and files that could not be read; their contents are not
    /// included in the sizes.
    pub skipped: Vec<Skipped>,
    /// Wall-clock duration of the scan.
    pub elapsed: Duration,
}

/// Why a scan produced no result.
#[derive(Debug)]
pub enum ScanError {
    /// The root does not exist or cannot be read.
    Root {
        /// The root that was asked for.
        path: PathBuf,
        /// The underlying error.
        source: std::io::Error,
    },
    /// The root exists but is not a directory.
    NotADirectory(PathBuf),
    /// The scan was cancelled through its [`CancelToken`].
    Cancelled,
}

impl fmt::Display for ScanError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ScanError::Root { path, source } => {
                write!(f, "cannot read {}: {source}", path.display())
            }
            ScanError::NotADirectory(path) => write!(f, "{} is not a directory", path.display()),
            ScanError::Cancelled => f.write_str("scan cancelled"),
        }
    }
}

impl std::error::Error for ScanError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            ScanError::Root { source, .. } => Some(source),
            _ => None,
        }
    }
}

/// Per-entry data computed on the worker threads.
#[derive(Debug, Default)]
struct EntryInfo {
    usage: Usage,
    kind: Option<FileKind>,
    /// Set for files with more than one hard link.
    linked: Option<(FileId, u32)>,
    error: Option<String>,
}

/// A file with several hard links, while the scan has not seen all of them.
#[derive(Debug)]
struct Linked {
    usage: Usage,
    kind: FileKind,
    links: u32,
    seen: u32,
    /// Deepest directory holding every link seen so far.
    dir: NodeId,
}

#[derive(Debug, Default)]
struct Client;

impl ClientState for Client {
    type ReadDirState = ();
    type DirEntryState = EntryInfo;
}

/// Scans `options.root` and returns its directory tree.
///
/// Blocks until the scan finishes; run it on a background thread.
/// `on_progress` is called on the calling thread at most once per
/// [`ScanOptions::progress_interval`], and once more at the end.
pub fn scan(
    options: &ScanOptions,
    cancel: &CancelToken,
    mut on_progress: impl FnMut(&Progress),
) -> Result<ScanOutput, ScanError> {
    let started = Instant::now();
    let root = options.root.clone();
    let metadata = std::fs::metadata(&root).map_err(|source| ScanError::Root {
        path: root.clone(),
        source,
    })?;
    if !metadata.is_dir() {
        return Err(ScanError::NotADirectory(root));
    }

    let sizer = Sizer::for_volume_of(&root);
    let excludes = Excludes::new(&options.exclude_dirs);
    let threads = options.threads.unwrap_or_else(|| {
        std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(4)
    });

    let worker_cancel = cancel.clone();
    let walker = WalkDirGeneric::<Client>::new(&root)
        .skip_hidden(false)
        .follow_links(false)
        .sort(false)
        .parallelism(Parallelism::RayonNewPool(threads.max(1)))
        .process_read_dir(move |_depth, dir, _state, entries| {
            if worker_cancel.is_cancelled() {
                entries.clear();
                return;
            }
            if !excludes.is_empty() {
                entries.retain(|entry| match entry {
                    Ok(entry) if entry.file_type.is_dir() => {
                        !excludes.contains(&dir.join(&entry.file_name))
                    }
                    _ => true,
                });
            }
            for entry in entries.iter_mut().flatten() {
                // Only regular files take up space we report. Directories are
                // walked; symlinks and junctions are neither walked nor sized.
                if !entry.file_type.is_file() {
                    continue;
                }
                let path = dir.join(&entry.file_name);
                match sizer.file_info(&path) {
                    Ok(info) => {
                        entry.client_state.usage = Usage {
                            files: 1,
                            logical: info.logical,
                            allocated: info.allocated,
                        };
                        entry.client_state.kind = Some(FileKind::of_name(&entry.file_name));
                        if info.links > 1 {
                            entry.client_state.linked = info.id.map(|id| (id, info.links));
                        }
                    }
                    Err(err) => entry.client_state.error = Some(err.to_string()),
                }
            }
        });

    let mut tree = DirTree::new(&root);
    let mut skipped = Vec::new();
    let mut progress = Progress {
        dirs: 1,
        current_dir: root.clone(),
        ..Progress::default()
    };
    // `stack[d]` is the directory at depth `d` on the path to the current
    // entry; jwalk yields entries in depth-first order.
    let mut stack: Vec<NodeId> = Vec::new();
    let mut current = tree.root();
    let mut last_report = Instant::now();
    let mut linked: HashMap<FileId, Linked> = HashMap::new();

    for result in walker {
        if cancel.is_cancelled() {
            return Err(ScanError::Cancelled);
        }
        let entry = match result {
            Ok(entry) => entry,
            Err(err) => {
                let path = err.path().map(Path::to_path_buf).unwrap_or_default();
                if err.depth() == 0 && path == root {
                    return Err(ScanError::Root {
                        path: root,
                        source: err
                            .into_io_error()
                            .unwrap_or_else(|| std::io::Error::other("cannot read root")),
                    });
                }
                skipped.push(Skipped {
                    path,
                    reason: err.to_string(),
                });
                continue;
            }
        };

        // jwalk attaches a failed `read_dir` to the directory's own entry.
        let read_error = entry
            .read_children
            .as_ref()
            .and_then(|children| children.error())
            .map(|err| {
                err.io_error()
                    .map(|io| io.to_string())
                    .unwrap_or_else(|| err.to_string())
            });

        if entry.depth == 0 {
            if let Some(reason) = read_error {
                return Err(ScanError::Root {
                    path: root,
                    source: std::io::Error::other(reason),
                });
            }
            stack.push(tree.root());
            continue;
        }
        stack.truncate(entry.depth);
        let Some(&parent) = stack.last() else {
            continue;
        };

        if entry.file_type.is_dir() {
            let id = tree.add_dir(parent, entry.file_name.clone());
            stack.push(id);
            current = id;
            progress.dirs += 1;
            if let Some(reason) = read_error {
                skipped.push(Skipped {
                    path: entry.path(),
                    reason,
                });
            }
        } else if let Some(reason) = &entry.client_state.error {
            skipped.push(Skipped {
                path: entry.path(),
                reason: reason.clone(),
            });
        } else {
            let usage = entry.client_state.usage;
            let kind = entry.client_state.kind.unwrap_or(FileKind::Other);
            let first_sight = match entry.client_state.linked {
                None => {
                    tree.add_file(parent, &usage);
                    tree.add_kind(parent, kind, usage.allocated);
                    true
                }
                Some((id, links)) => match linked.get_mut(&id) {
                    Some(seen) => {
                        seen.seen += 1;
                        seen.dir = tree.common_ancestor(seen.dir, parent);
                        false
                    }
                    None => {
                        linked.insert(
                            id,
                            Linked {
                                usage,
                                kind,
                                links,
                                seen: 1,
                                dir: parent,
                            },
                        );
                        true
                    }
                },
            };
            if first_sight {
                progress.files += usage.files;
                progress.logical += usage.logical;
                progress.allocated += usage.allocated;
            }
        }

        if last_report.elapsed() >= options.progress_interval {
            progress.current_dir = tree.path(current);
            on_progress(&progress);
            last_report = Instant::now();
        }
    }

    if cancel.is_cancelled() {
        return Err(ScanError::Cancelled);
    }
    // A file with links outside the tree (or in directories that were
    // excluded or unreadable) is not freed by deleting the tree.
    for file in linked.into_values() {
        if file.seen >= file.links {
            tree.add_file(file.dir, &file.usage);
            tree.add_kind(file.dir, file.kind, file.usage.allocated);
        } else {
            progress.files -= file.usage.files;
            progress.logical -= file.usage.logical;
            progress.allocated -= file.usage.allocated;
        }
    }
    progress.current_dir = tree.path(current);
    on_progress(&progress);

    tree.aggregate();
    Ok(ScanOutput {
        tree,
        skipped,
        elapsed: started.elapsed(),
    })
}

/// Excluded directories, compared ignoring ASCII case on Windows.
#[derive(Debug, Clone)]
pub(crate) struct Excludes(Vec<String>);

impl Excludes {
    pub(crate) fn new(dirs: &[PathBuf]) -> Self {
        Excludes(dirs.iter().map(|dir| normalize(dir)).collect())
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub(crate) fn contains(&self, dir: &Path) -> bool {
        let dir = normalize(dir);
        self.0.contains(&dir)
    }
}

fn normalize(path: &Path) -> String {
    let text = path.to_string_lossy();
    let text = text.trim_end_matches(['/', '\\']);
    if cfg!(windows) {
        text.replace('/', "\\").to_ascii_lowercase()
    } else {
        text.to_owned()
    }
}
