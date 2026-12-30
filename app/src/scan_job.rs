//! The scan behind the scan page: load the rules, resolve them on this
//! machine, measure every matched path and build the findings.
//!
//! Only the paths the rules matched are measured, not the whole drive. That
//! is what the results page needs, it is much faster than walking all of
//! C:, and it lets the scan page show a real progress bar and the space
//! found so far.
//!
//! With administrator rights (diskmate itself, or an elevated helper that is
//! already running) the drives are first read from their master file table,
//! which takes seconds for a whole drive, and matched paths are looked up in
//! that tree. Paths it cannot answer (files, paths behind links, drives that
//! are not NTFS), and every path when the MFT cannot be read, are measured
//! by walking them. A scan never shows a UAC prompt by itself.
//!
//! Every drive read whole from its MFT also leaves a growth-tracking
//! snapshot ([`diskmate_growth`]). Drives measured path by path have no
//! tree to summarise, so those scans leave none.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Instant, SystemTime};

use diskmate_growth::{Limits, Snapshot, SnapshotStore};
use diskmate_rules::{Action, Estimate, Resolved, Risk, SystemEnvironment, Usage};
use diskmate_scan::{mft, scan, CancelToken, DirTree, ScanError, ScanOptions, ScanOutput};

use crate::component_store;
use crate::elevated;
use crate::findings::{self, Category, Finding, Reclaim};

pub use diskmate_rules::bundled_rules;

/// Where the scan is.
#[derive(Debug, Clone, PartialEq)]
pub enum Update {
    /// Expanding rule paths and checking detection conditions.
    Resolving,
    /// Measuring matched paths.
    Measuring {
        /// 0.0 to 1.0.
        fraction: f32,
        /// Space the actionable rules can free, found so far.
        found: u64,
        /// `found`, split by category (indexed by [`Category::index`]).
        found_by_category: [u64; Category::COUNT],
        /// Category being measured. Paths are measured one category after
        /// the other, in [`Category::ALL`] order, so the categories before it
        /// are done and the ones after it have not started.
        category: Category,
        /// Directory being measured.
        current: PathBuf,
    },
    /// Waiting for DISM's component store analysis.
    AnalyzingComponentStore,
}

/// Result of a finished scan.
#[derive(Debug, Clone)]
pub struct Outcome {
    /// Rules on this machine; also the guard for actions.
    pub resolved: Arc<Resolved>,
    pub findings: Vec<Finding>,
    /// Problems with rule files.
    pub rule_errors: Vec<String>,
    /// The whole system drive, when it was read from its MFT; the space
    /// map shows it without reading the drive again.
    pub drive: Option<Drive>,
}

/// A whole drive read for the space map.
#[derive(Debug, Clone)]
pub struct Drive {
    /// Shared, so that the space map and the disks page can both show one
    /// reading without copying it.
    pub tree: Arc<DirTree>,
    /// Read from the master file table rather than by walking folders.
    pub from_mft: bool,
    pub elapsed: std::time::Duration,
    /// Folders and files the reading could not read.
    pub skipped: usize,
}

/// Runs a scan. Blocks; call it on a worker thread. Returns `None` when
/// cancelled. With `snapshots`, drives read whole are saved there.
pub fn run(
    exclude_dirs: &[PathBuf],
    snapshots: Option<&SnapshotStore>,
    cancel: &CancelToken,
    mut on_update: impl FnMut(Update),
) -> Option<Outcome> {
    on_update(Update::Resolving);
    let (set, rule_errors) = bundled_rules();
    for error in &rule_errors {
        tracing::warn!(%error, "skipping broken rule");
    }
    let resolved = set.resolve(&SystemEnvironment);
    if cancel.is_cancelled() {
        return None;
    }

    // Each path once, remembering whether it counts as reclaimable and the
    // category of the first rule that matched it.
    let mut paths: Vec<Target> = Vec::new();
    let mut seen: HashMap<String, usize> = HashMap::new();
    for rule in resolved.rules() {
        // Only sizes that the action frees in full count as found.
        let counts = rule.rule.risk != Risk::Forbidden
            && rule.rule.action != Action::None
            && rule.rule.estimate == Estimate::Size;
        let category = Category::of(&rule.rule.group);
        for path in &rule.paths {
            let reclaimable = counts && resolved.forbidden_by(path).is_none();
            match seen.get(&key(path)) {
                Some(&i) => paths[i].reclaimable |= reclaimable,
                None => {
                    seen.insert(key(path), paths.len());
                    paths.push(Target {
                        path: path.clone(),
                        reclaimable,
                        category,
                    });
                }
            }
        }
    }
    // One category after the other, so the scan page can show them finish
    // in turn. The sort is stable: within a category the rule order stays.
    paths.sort_by_key(|t| t.category.index());

    let mut trees = volume_trees(&paths, exclude_dirs, cancel, &mut on_update)?;
    let sizes = measure_in(&trees, &paths, exclude_dirs, cancel, &mut on_update)?;
    if let Some(store) = snapshots {
        save_snapshots(store, &trees, SystemTime::now());
    }
    let lookup = |path: &Path| sizes.get(&key(path)).copied();
    let mut findings = findings::build(&resolved.evaluate(&lookup));
    if findings.iter().any(|f| f.reclaim == Reclaim::Pending) {
        on_update(Update::AnalyzingComponentStore);
        let reclaim = match component_store::analyze() {
            Ok(analysis) => {
                tracing::info!(?analysis, "component store analysed");
                Reclaim::Analyzed(analysis)
            }
            Err(why) => {
                tracing::info!(?why, "no component store analysis");
                Reclaim::Unavailable(why)
            }
        };
        if cancel.is_cancelled() {
            return None;
        }
        for finding in findings
            .iter_mut()
            .filter(|f| f.reclaim == Reclaim::Pending)
        {
            finding.reclaim = reclaim;
        }
    }
    tracing::info!(
        rules = resolved.rules().len(),
        paths = paths.len(),
        findings = findings.len(),
        "scan finished"
    );
    let drive = system_drive().and_then(|letter| trees.remove(&letter));
    Some(Outcome {
        findings,
        resolved: Arc::new(resolved),
        rule_errors,
        drive,
    })
}

/// A path to measure.
#[derive(Debug, Clone)]
struct Target {
    path: PathBuf,
    /// Its size counts as found space.
    reclaimable: bool,
    category: Category,
}

#[cfg(test)]
fn measure(
    paths: &[Target],
    exclude_dirs: &[PathBuf],
    cancel: &CancelToken,
    on_update: &mut impl FnMut(Update),
) -> Option<HashMap<String, Usage>> {
    let trees = volume_trees(paths, exclude_dirs, cancel, on_update)?;
    measure_in(&trees, paths, exclude_dirs, cancel, on_update)
}

/// Sizes of `paths`, looked up in `trees` where they have them.
fn measure_in(
    trees: &HashMap<char, Drive>,
    paths: &[Target],
    exclude_dirs: &[PathBuf],
    cancel: &CancelToken,
    on_update: &mut impl FnMut(Update),
) -> Option<HashMap<String, Usage>> {
    let excluded: Vec<String> = exclude_dirs.iter().map(|d| key(d)).collect();
    let mut sizes = HashMap::new();
    let mut found = 0u64;
    let mut by_category = [0u64; Category::COUNT];
    let total = paths.len().max(1) as f32;
    for (i, target) in paths.iter().enumerate() {
        let path = &target.path;
        let category = target.category;
        if cancel.is_cancelled() {
            return None;
        }
        let fraction = i as f32 / total;
        on_update(Update::Measuring {
            fraction,
            found,
            found_by_category: by_category,
            category,
            current: path.clone(),
        });
        let k = key(path);
        if excluded.iter().any(|e| inside(&k, e)) {
            continue;
        }
        let measured = match look_up(trees, path) {
            Some(usage) => Ok(usage),
            None => measure_one(path, exclude_dirs, cancel, |current| {
                on_update(Update::Measuring {
                    fraction,
                    found,
                    found_by_category: by_category,
                    category,
                    current: current.to_path_buf(),
                })
            }),
        };
        let usage = match measured {
            Ok(usage) => usage,
            Err(ScanError::Cancelled) => return None,
            Err(err) => {
                tracing::debug!(path = %path.display(), %err, "cannot measure");
                continue;
            }
        };
        if target.reclaimable {
            found = found.saturating_add(usage.allocated);
            let slot = &mut by_category[category.index()];
            *slot = slot.saturating_add(usage.allocated);
        }
        sizes.insert(k, usage);
    }
    on_update(Update::Measuring {
        fraction: 1.0,
        found,
        found_by_category: by_category,
        category: Category::ALL[Category::COUNT - 1],
        current: PathBuf::new(),
    });
    Some(sizes)
}

/// Leaves a growth-tracking snapshot of every drive in `trees`. A snapshot
/// that cannot be saved is logged; the scan goes on.
fn save_snapshots(store: &SnapshotStore, trees: &HashMap<char, Drive>, now: SystemTime) {
    if trees.is_empty() {
        tracing::info!("no drive was read whole, so no growth snapshot");
    }
    for (&drive, read) in trees {
        let started = Instant::now();
        let snapshot = Snapshot::from_tree(&read.tree, drive, now, Limits::default());
        match store.save(&snapshot) {
            Ok(path) => tracing::info!(
                path = %path.display(),
                folders = snapshot.folders().len(),
                bytes = std::fs::metadata(&path).map_or(0, |m| m.len()),
                elapsed_ms = started.elapsed().as_millis() as u64,
                "saved growth snapshot"
            ),
            Err(err) => tracing::warn!(%err, "cannot save growth snapshot"),
        }
    }
}

/// Trees of the drives that hold `paths`, read from their MFT where
/// possible. Returns `None` when cancelled.
fn volume_trees(
    paths: &[Target],
    exclude_dirs: &[PathBuf],
    cancel: &CancelToken,
    on_update: &mut impl FnMut(Update),
) -> Option<HashMap<char, Drive>> {
    let mut drives: Vec<char> = paths.iter().filter_map(|t| drive_of(&t.path)).collect();
    let first_category = paths.first().map_or(Category::ALL[0], |t| t.category);
    drives.sort_unstable();
    drives.dedup();
    let mut trees = HashMap::new();
    for letter in drives {
        let root = PathBuf::from(format!("{letter}:\\"));
        let mut options = ScanOptions::new(&root);
        options.exclude_dirs = exclude_dirs.to_vec();
        options.progress_interval = std::time::Duration::from_millis(150);
        let on_progress = |_: &diskmate_scan::Progress| {
            on_update(Update::Measuring {
                fraction: 0.0,
                found: 0,
                found_by_category: [0; Category::COUNT],
                category: first_category,
                current: root.clone(),
            })
        };
        match read_mft(&options, cancel, on_progress) {
            Ok(output) => {
                tracing::info!(
                    drive = %root.display(),
                    elapsed_ms = output.elapsed.as_millis() as u64,
                    directories = output.tree.len(),
                    files = output.tree.node(output.tree.root()).total.files,
                    "read the drive from its MFT"
                );
                trees.insert(
                    letter,
                    Drive {
                        tree: Arc::new(output.tree),
                        from_mft: true,
                        elapsed: output.elapsed,
                        skipped: output.skipped.len(),
                    },
                );
            }
            Err(why) => {
                if cancel.is_cancelled() {
                    return None;
                }
                tracing::info!(drive = %root.display(), %why, "measuring by walking the folders");
            }
        }
    }
    Some(trees)
}

/// Reads the MFT in this process when diskmate runs as administrator,
/// through the helper when one is running, and not at all otherwise.
pub(crate) fn read_mft(
    options: &ScanOptions,
    cancel: &CancelToken,
    on_progress: impl FnMut(&diskmate_scan::Progress),
) -> Result<ScanOutput, String> {
    if diskmate_actions::is_elevated() {
        return mft::scan(options, cancel, on_progress).map_err(|e| e.to_string());
    }
    match elevated::scan_volume_if_running(options, cancel, on_progress) {
        Some(result) => result.map_err(|e| e.to_string()),
        None => Err("no administrator rights".into()),
    }
}

/// Reads all of the drive at `root` for the space map: from its MFT when
/// diskmate or a running helper has administrator rights, by walking its
/// folders otherwise. Never shows a UAC prompt.
pub fn read_drive(
    root: &Path,
    exclude_dirs: &[PathBuf],
    cancel: &CancelToken,
    mut on_progress: impl FnMut(&diskmate_scan::Progress),
) -> Result<Drive, ScanError> {
    let mut options = ScanOptions::new(root);
    options.exclude_dirs = exclude_dirs.to_vec();
    options.progress_interval = std::time::Duration::from_millis(50);
    match read_mft(&options, cancel, &mut on_progress) {
        Ok(output) => {
            return Ok(Drive {
                tree: Arc::new(output.tree),
                from_mft: true,
                elapsed: output.elapsed,
                skipped: output.skipped.len(),
            })
        }
        Err(why) => {
            if cancel.is_cancelled() {
                return Err(ScanError::Cancelled);
            }
            tracing::info!(drive = %root.display(), %why, "reading the drive by walking its folders");
        }
    }
    let output = scan(&options, cancel, on_progress)?;
    Ok(Drive {
        tree: Arc::new(output.tree),
        from_mft: false,
        elapsed: output.elapsed,
        skipped: output.skipped.len(),
    })
}

/// Letter of the drive Windows is installed on.
fn system_drive() -> Option<char> {
    let drive = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".to_string());
    drive_of(Path::new(&format!(
        "{}\\",
        drive.trim_end_matches(['\\', '/'])
    )))
}

/// The drive letter of an absolute path such as `C:\Users`.
fn drive_of(path: &Path) -> Option<char> {
    let text = path.to_str()?;
    let mut chars = text.chars();
    let letter = chars.next().filter(char::is_ascii_alphabetic)?;
    let rest = chars.as_str();
    (rest.starts_with(":\\") || rest.starts_with(":/")).then(|| letter.to_ascii_uppercase())
}

/// The size of `path` from the MFT tree of its drive, if that tree has it
/// as a directory.
fn look_up(trees: &HashMap<char, Drive>, path: &Path) -> Option<Usage> {
    let tree = &trees.get(&drive_of(path)?)?.tree;
    let total = tree.node(tree.find(path)?).total;
    Some(Usage {
        logical: total.logical,
        allocated: total.allocated,
    })
}

/// On-disk size of a path after an action ran on it: 0 when it is gone,
/// `None` when it cannot be measured.
pub fn size_now(path: &Path, exclude_dirs: &[PathBuf]) -> Option<u64> {
    match std::fs::symlink_metadata(path) {
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Some(0),
        Err(_) => return None,
        Ok(_) => {}
    }
    match measure_one(path, exclude_dirs, &CancelToken::new(), |_| {}) {
        Ok(usage) => Some(usage.allocated),
        Err(err) => {
            tracing::debug!(path = %path.display(), %err, "cannot measure again");
            None
        }
    }
}

/// Size of a file or a directory tree.
fn measure_one(
    path: &Path,
    exclude_dirs: &[PathBuf],
    cancel: &CancelToken,
    mut on_dir: impl FnMut(&Path),
) -> Result<Usage, ScanError> {
    let metadata = std::fs::symlink_metadata(path).map_err(|source| ScanError::Root {
        path: path.to_path_buf(),
        source,
    })?;
    if !metadata.is_dir() {
        // Files (and links, which take no space of their own).
        let len = if metadata.is_file() {
            metadata.len()
        } else {
            0
        };
        return Ok(Usage {
            logical: len,
            allocated: len,
        });
    }
    let mut options = ScanOptions::new(path);
    options.exclude_dirs = exclude_dirs.to_vec();
    options.progress_interval = std::time::Duration::from_millis(150);
    let output = scan(&options, cancel, |progress| on_dir(&progress.current_dir))?;
    let total = output.tree.node(output.tree.root()).total;
    Ok(Usage {
        logical: total.logical,
        allocated: total.allocated,
    })
}

/// Case-insensitive comparison key with `\` separators and no trailing
/// separator.
pub(crate) fn key(path: &Path) -> String {
    path.to_string_lossy()
        .replace('/', "\\")
        .trim_end_matches('\\')
        .to_lowercase()
}

/// Whether `path` is `dir` or lies below it (both are [`key`]s).
fn inside(path: &str, dir: &str) -> bool {
    path == dir || (path.starts_with(dir) && path[dir.len()..].starts_with('\\'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bundled_rules_all_load() {
        let (set, errors) = bundled_rules();
        assert!(errors.is_empty(), "{errors:#?}");
        assert!(set.len() >= 30, "only {} rules", set.len());
    }

    #[test]
    fn keys_ignore_case_and_separators() {
        assert_eq!(key(Path::new("C:/Users/Me/")), r"c:\users\me");
        assert!(inside(r"c:\a\b", r"c:\a"));
        assert!(inside(r"c:\a", r"c:\a"));
        assert!(!inside(r"c:\ab", r"c:\a"));
    }

    #[test]
    fn sizes_after_an_action_count_what_is_gone_as_nothing() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("d")).unwrap();
        std::fs::write(dir.path().join("f"), vec![0u8; 100]).unwrap();
        assert_eq!(size_now(&dir.path().join("gone"), &[]), Some(0));
        assert_eq!(size_now(&dir.path().join("f"), &[]), Some(100));
        assert!(size_now(&dir.path().join("d"), &[]).is_some());
    }

    #[test]
    fn measures_files_and_directories() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("d/sub")).unwrap();
        std::fs::write(dir.path().join("d/sub/x"), vec![0u8; 3000]).unwrap();
        std::fs::write(dir.path().join("f"), vec![0u8; 100]).unwrap();
        let skip = dir.path().join("skip");
        std::fs::create_dir_all(&skip).unwrap();
        std::fs::write(skip.join("y"), vec![0u8; 50]).unwrap();

        let target = |path: PathBuf, reclaimable: bool| Target {
            path,
            reclaimable,
            category: Category::Dev,
        };
        let paths = vec![
            target(dir.path().join("d"), true),
            target(dir.path().join("f"), false),
            target(dir.path().join("missing"), true),
            target(skip.clone(), true),
        ];
        let mut updates = Vec::new();
        let sizes = measure(&paths, &[skip], &CancelToken::new(), &mut |u| {
            updates.push(u)
        })
        .unwrap();

        assert_eq!(sizes[&key(&dir.path().join("d"))].logical, 3000);
        assert_eq!(sizes[&key(&dir.path().join("f"))].logical, 100);
        assert_eq!(sizes.len(), 2, "missing and excluded paths have no size");
        match updates.last().unwrap() {
            Update::Measuring {
                fraction,
                found,
                found_by_category,
                ..
            } => {
                assert_eq!(*fraction, 1.0);
                // Only the reclaimable directory counts; at least its bytes.
                assert!(*found >= 3000);
                assert_eq!(found_by_category[Category::Dev.index()], *found);
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn drive_letters_of_paths() {
        assert_eq!(drive_of(Path::new(r"c:\Users\me")), Some('C'));
        assert_eq!(drive_of(Path::new("D:/x")), Some('D'));
        assert_eq!(drive_of(Path::new(r"\\server\share")), None);
        assert_eq!(drive_of(Path::new("relative")), None);
    }

    #[test]
    fn sizes_come_from_the_drive_tree_when_it_has_the_path() {
        let nodes = vec![
            (0, "Users".into(), diskmate_scan::Usage::default()),
            (
                1,
                "me".into(),
                diskmate_scan::Usage {
                    files: 3,
                    logical: 300,
                    allocated: 12_288,
                },
            ),
        ];
        let tree =
            DirTree::from_nodes(Path::new(r"C:\"), diskmate_scan::Usage::default(), nodes).unwrap();
        let drive = Drive {
            tree: Arc::new(tree),
            from_mft: true,
            elapsed: std::time::Duration::ZERO,
            skipped: 0,
        };
        let trees = HashMap::from([('C', drive)]);
        let me = Path::new(r"C:\").join("Users").join("me");
        assert_eq!(
            look_up(&trees, &me),
            Some(Usage {
                logical: 300,
                allocated: 12_288
            })
        );
        assert_eq!(look_up(&trees, &me.join("file.txt")), None);
        assert_eq!(look_up(&trees, Path::new(r"D:\Users")), None);
    }

    #[test]
    fn saves_a_snapshot_per_drive_tree() {
        let dir = tempfile::tempdir().unwrap();
        let store = SnapshotStore::new(dir.path(), 10);
        let big = diskmate_scan::Usage {
            files: 1,
            logical: 5 << 20,
            allocated: 5 << 20,
        };
        let tree = DirTree::from_nodes(
            Path::new(r"C:\"),
            diskmate_scan::Usage::default(),
            vec![(0, "Users".into(), big)],
        )
        .unwrap();
        let drive = Drive {
            tree: Arc::new(tree),
            from_mft: true,
            elapsed: std::time::Duration::ZERO,
            skipped: 0,
        };
        save_snapshots(&store, &HashMap::from([('C', drive)]), SystemTime::now());
        save_snapshots(&store, &HashMap::new(), SystemTime::now());
        let saved = store.recent('C', 10).unwrap();
        assert_eq!(saved.len(), 1);
        assert_eq!(saved[0].path(1), r"C:\Users");
        assert_eq!(saved[0].total().allocated, 5 << 20);
    }

    #[test]
    fn cancelling_stops_the_measurement() {
        let dir = tempfile::tempdir().unwrap();
        let cancel = CancelToken::new();
        cancel.cancel();
        let paths = vec![Target {
            path: dir.path().to_path_buf(),
            reclaimable: true,
            category: Category::System,
        }];
        assert!(measure(&paths, &[], &cancel, &mut |_| {}).is_none());
    }
}
