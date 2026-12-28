//! Scanning a whole drive for the disks page.

use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime};

use diskmate_growth::{Limits, Snapshot, SnapshotStore};
use diskmate_scan::{
    largest_files, scan, CancelToken, DirTree, LargestFiles, Progress, ScanError, ScanOptions,
    ScanOutput, Skipped, Usage,
};

use crate::{DriveInfo, DriveKind};

/// Reads a drive from its master file table: [`diskmate_scan::mft::scan`]
/// in a process with administrator rights, or the elevated helper. Gets the
/// scan options, the cancel token and a progress callback; an `Err` (any
/// reason, as text) makes the scan walk the folders instead.
pub type MftReader<'a> = &'a mut dyn FnMut(
    &ScanOptions,
    &CancelToken,
    &mut dyn FnMut(&Progress),
) -> Result<ScanOutput, String>;

/// What [`scan_drive`] collects.
#[derive(Debug, Clone)]
pub struct ScanRequest {
    /// Folders to leave out, with everything below them.
    pub exclude_dirs: Vec<PathBuf>,
    /// How many of the biggest files to list. On a cold disk listing them
    /// takes seconds after a fast MFT read (9 s for a 120 GiB drive, 0.1 s
    /// once cached); 0 skips it, so a caller can show the tree first and
    /// call [`largest_files`] on [`DriveReport::tree`] afterwards.
    pub large_files: usize,
    /// How many of the biggest top-level folders to list in the summary.
    pub top_folders: usize,
    /// Minimum time between two progress callbacks while reading.
    pub progress_interval: Duration,
}

impl Default for ScanRequest {
    fn default() -> Self {
        ScanRequest {
            exclude_dirs: Vec::new(),
            large_files: 100,
            top_folders: 20,
            progress_interval: Duration::from_millis(100),
        }
    }
}

/// Where [`scan_drive`] is, for the progress callback.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Stage {
    /// Reading the drive from its MFT.
    ReadingMft(Progress),
    /// Walking the drive's folders.
    Walking(Progress),
    /// Listing the biggest files.
    FindingLargeFiles,
}

/// One top-level folder in [`Summary::top_folders`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TopFolder {
    pub path: PathBuf,
    pub usage: Usage,
}

/// What takes up a drive's space.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Summary {
    /// Everything the scan counted.
    pub scanned: Usage,
    /// Directories in the tree, including the root.
    pub dirs: usize,
    /// Files directly in the root of the drive.
    pub root_files: Usage,
    /// The biggest folders directly in the root, biggest first (by on-disk
    /// size).
    pub top_folders: Vec<TopFolder>,
    /// Space in use that the scan did not find (drive used space minus
    /// [`Summary::scanned`]): NTFS metadata, folders that could not be
    /// read, shadow copies. `None` when the drive's space is not known.
    pub unaccounted: Option<u64>,
}

/// Result of [`scan_drive`].
#[derive(Debug, Clone)]
pub struct DriveReport {
    /// The drive as it was when the scan finished (space read again).
    pub drive: DriveInfo,
    /// The whole drive, for the space map.
    pub tree: DirTree,
    /// Read from the master file table rather than by walking folders.
    pub from_mft: bool,
    /// Why the MFT was not used, when a reader was given but failed or the
    /// drive is not NTFS.
    pub mft_skipped: Option<String>,
    /// Time spent reading the drive.
    pub read_elapsed: Duration,
    /// Folders and files the scan could not read.
    pub skipped: Vec<Skipped>,
    pub summary: Summary,
    /// Biggest files, biggest first, with the folders that could not be
    /// listed to find them.
    pub large_files: LargestFiles,
    /// Time spent listing the biggest files.
    pub large_files_elapsed: Duration,
    /// Where the growth snapshot was saved, or why it was not. `None` when
    /// no store was given.
    pub snapshot: Option<Result<PathBuf, String>>,
}

/// Why a drive could not be scanned.
#[derive(Debug, thiserror::Error)]
pub enum DriveScanError {
    /// Network, optical and unknown drives are not scanned.
    #[error("{name} is a {kind:?} drive, which diskmate does not scan")]
    NotScannable { name: String, kind: DriveKind },
    /// The drive could not be read (no media, locked, gone).
    #[error(transparent)]
    Scan(ScanError),
    /// The scan was cancelled.
    #[error("scan cancelled")]
    Cancelled,
}

impl From<ScanError> for DriveScanError {
    fn from(err: ScanError) -> Self {
        match err {
            ScanError::Cancelled => DriveScanError::Cancelled,
            other => DriveScanError::Scan(other),
        }
    }
}

/// Scans the whole of `drive`. Blocks; run it on a worker thread.
///
/// NTFS drives are read with `read_mft` when one is given; if it fails, and
/// for other file systems, the folders are walked. Then the biggest files
/// are listed and, with `snapshots`, a growth snapshot is saved under the
/// drive's letter (a snapshot that cannot be saved is reported in
/// [`DriveReport::snapshot`], not as an error).
///
/// Removable drives are scanned when asked; only network, optical and
/// unknown drives are refused.
pub fn scan_drive(
    drive: &DriveInfo,
    request: &ScanRequest,
    read_mft: Option<MftReader>,
    snapshots: Option<&SnapshotStore>,
    cancel: &CancelToken,
    mut on_progress: impl FnMut(Stage),
) -> Result<DriveReport, DriveScanError> {
    if !drive.kind.can_scan() {
        return Err(DriveScanError::NotScannable {
            name: drive.name(),
            kind: drive.kind,
        });
    }
    let mut options = ScanOptions::new(&drive.root);
    options.exclude_dirs = request.exclude_dirs.clone();
    options.progress_interval = request.progress_interval;

    let mut mft_skipped = None;
    let mut output = None;
    match read_mft {
        Some(read) if drive.is_ntfs() => {
            let mut report = |p: &Progress| on_progress(Stage::ReadingMft(p.clone()));
            match read(&options, cancel, &mut report) {
                Ok(read) => output = Some((read, true)),
                Err(why) => {
                    if cancel.is_cancelled() {
                        return Err(DriveScanError::Cancelled);
                    }
                    tracing::info!(drive = %drive.name(), %why, "walking the folders instead of reading the MFT");
                    mft_skipped = Some(why);
                }
            }
        }
        Some(_) => {
            mft_skipped = Some(format!(
                "the file system is {}, not NTFS",
                drive.file_system.as_deref().unwrap_or("unknown")
            ));
        }
        None => {}
    }
    let (output, from_mft) = match output {
        Some(found) => found,
        None => (
            scan(&options, cancel, |p| on_progress(Stage::Walking(p.clone())))?,
            false,
        ),
    };
    let ScanOutput {
        tree,
        skipped,
        elapsed: read_elapsed,
    } = output;

    on_progress(Stage::FindingLargeFiles);
    let started = Instant::now();
    let large = largest_files(&tree, request.large_files, cancel)?;
    let large_files_elapsed = started.elapsed();

    let snapshot = snapshots.map(|store| {
        let snapshot =
            Snapshot::from_tree(&tree, drive.letter, SystemTime::now(), Limits::default());
        store.save(&snapshot).map_err(|err| {
            tracing::warn!(drive = %drive.name(), %err, "cannot save growth snapshot");
            err.to_string()
        })
    });

    let drive = crate::describe(drive.clone());
    let summary = summarize(&tree, &drive, request.top_folders);
    tracing::info!(
        drive = %drive.name(),
        from_mft,
        read_ms = read_elapsed.as_millis() as u64,
        large_files_ms = large_files_elapsed.as_millis() as u64,
        dirs = summary.dirs,
        files = summary.scanned.files,
        "scanned the drive"
    );
    Ok(DriveReport {
        drive,
        tree,
        from_mft,
        mft_skipped,
        read_elapsed,
        skipped,
        summary,
        large_files: large,
        large_files_elapsed,
        snapshot,
    })
}

fn summarize(tree: &DirTree, drive: &DriveInfo, top: usize) -> Summary {
    let root = tree.node(tree.root());
    let mut top_folders: Vec<TopFolder> = root
        .children
        .iter()
        .map(|&id| TopFolder {
            path: tree.path(id),
            usage: tree.node(id).total,
        })
        .collect();
    top_folders.sort_by(|a, b| {
        b.usage
            .allocated
            .cmp(&a.usage.allocated)
            .then_with(|| a.path.cmp(&b.path))
    });
    top_folders.truncate(top);
    Summary {
        scanned: root.total,
        dirs: tree.len(),
        root_files: root.own,
        top_folders,
        unaccounted: drive
            .used()
            .map(|used| used.saturating_sub(root.total.allocated)),
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::Path;

    use super::*;

    fn write(path: &Path, len: usize) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, vec![7u8; len]).unwrap();
    }

    /// A made-up drive whose root is `root`.
    fn drive_at(root: &Path, kind: DriveKind, fs: &str) -> DriveInfo {
        DriveInfo {
            root: root.to_path_buf(),
            file_system: Some(fs.to_string()),
            ..DriveInfo::new('Q', kind)
        }
    }

    fn sample() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write(&root.join("Games/big.pak"), 800_000);
        write(&root.join("Games/save/s1.dat"), 2_000);
        write(&root.join("Photos/2024/a.jpg"), 300_000);
        write(&root.join("Photos/2024/b.jpg"), 250_000);
        write(&root.join("notes.txt"), 100);
        dir
    }

    #[test]
    fn walks_a_drive_and_summarizes_it() {
        let dir = sample();
        let drive = drive_at(dir.path(), DriveKind::Fixed, "exFAT");
        let mut stages = Vec::new();
        let request = ScanRequest {
            large_files: 2,
            ..ScanRequest::default()
        };
        let report = scan_drive(&drive, &request, None, None, &CancelToken::new(), |s| {
            stages.push(s)
        })
        .unwrap();

        assert!(!report.from_mft);
        assert_eq!(report.mft_skipped, None);
        assert_eq!(report.summary.scanned.files, 5);
        assert_eq!(report.summary.root_files.files, 1);
        let tops: Vec<_> = report
            .summary
            .top_folders
            .iter()
            .map(|f| f.path.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert_eq!(tops, ["Games", "Photos"]);
        assert_eq!(report.summary.top_folders[1].usage.files, 2);
        let files: Vec<_> = report
            .large_files
            .files
            .iter()
            .map(|f| f.path.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert_eq!(files, ["big.pak", "a.jpg"]);
        assert!(report.tree.find(&dir.path().join("Photos/2024")).is_some());
        assert_eq!(report.snapshot, None);
        assert_eq!(stages.last(), Some(&Stage::FindingLargeFiles));
        assert!(stages.iter().any(|s| matches!(s, Stage::Walking(_))));
    }

    #[test]
    fn uses_the_mft_reader_on_ntfs() {
        let dir = sample();
        let drive = drive_at(dir.path(), DriveKind::Fixed, "NTFS");
        let mut calls = 0;
        let mut reader =
            |options: &ScanOptions, cancel: &CancelToken, progress: &mut dyn FnMut(&Progress)| {
                calls += 1;
                progress(&Progress::default());
                scan(options, cancel, |_| {}).map_err(|e| e.to_string())
            };
        let mut stages = Vec::new();
        let report = scan_drive(
            &drive,
            &ScanRequest::default(),
            Some(&mut reader),
            None,
            &CancelToken::new(),
            |s| stages.push(s),
        )
        .unwrap();
        assert_eq!(calls, 1);
        assert!(report.from_mft);
        assert_eq!(report.summary.scanned.files, 5);
        assert!(matches!(stages[0], Stage::ReadingMft(_)));
        assert!(!stages.iter().any(|s| matches!(s, Stage::Walking(_))));
    }

    #[test]
    fn falls_back_to_walking_when_the_mft_cannot_be_read() {
        let dir = sample();
        let drive = drive_at(dir.path(), DriveKind::Fixed, "NTFS");
        let mut reader = |_: &ScanOptions, _: &CancelToken, _: &mut dyn FnMut(&Progress)| {
            Err("reading the MFT needs administrator rights".to_string())
        };
        let report = scan_drive(
            &drive,
            &ScanRequest::default(),
            Some(&mut reader),
            None,
            &CancelToken::new(),
            |_| {},
        )
        .unwrap();
        assert!(!report.from_mft);
        assert_eq!(
            report.mft_skipped.as_deref(),
            Some("reading the MFT needs administrator rights")
        );
        assert_eq!(report.summary.scanned.files, 5);
    }

    #[test]
    fn does_not_try_the_mft_on_other_file_systems() {
        let dir = sample();
        let drive = drive_at(dir.path(), DriveKind::Removable, "FAT32");
        let mut reader = |_: &ScanOptions,
                          _: &CancelToken,
                          _: &mut dyn FnMut(&Progress)|
         -> Result<ScanOutput, String> { panic!("FAT32 has no MFT") };
        let report = scan_drive(
            &drive,
            &ScanRequest::default(),
            Some(&mut reader),
            None,
            &CancelToken::new(),
            |_| {},
        )
        .unwrap();
        assert!(!report.from_mft);
        assert!(report.mft_skipped.unwrap().contains("FAT32"));
    }

    #[test]
    fn refuses_network_and_optical_drives() {
        let dir = sample();
        for kind in [DriveKind::Network, DriveKind::Optical, DriveKind::Unknown] {
            let drive = drive_at(dir.path(), kind, "NTFS");
            let err = scan_drive(
                &drive,
                &ScanRequest::default(),
                None,
                None,
                &CancelToken::new(),
                |_| panic!("nothing is read"),
            )
            .unwrap_err();
            assert!(
                matches!(err, DriveScanError::NotScannable { kind: k, .. } if k == kind),
                "{err}"
            );
        }
    }

    #[test]
    fn saves_a_growth_snapshot_per_drive_letter() {
        let dir = sample();
        let store_dir = tempfile::tempdir().unwrap();
        let store = SnapshotStore::new(store_dir.path(), 10);
        // Big enough for the snapshot to keep the folder (1 MiB minimum).
        write(&dir.path().join("Video/movie.mkv"), 3 << 20);
        let drive = drive_at(dir.path(), DriveKind::Fixed, "NTFS");
        let report = scan_drive(
            &drive,
            &ScanRequest::default(),
            None,
            Some(&store),
            &CancelToken::new(),
            |_| {},
        )
        .unwrap();
        let path = report.snapshot.unwrap().unwrap();
        assert!(path.starts_with(store_dir.path()));

        let saved = store.recent('Q', 10).unwrap();
        assert_eq!(saved.len(), 1);
        assert_eq!(saved[0].drive(), 'Q');
        assert!(store.recent('C', 10).unwrap().is_empty());
        let video = (0..saved[0].folders().len()).any(|i| saved[0].path(i).ends_with("Video"));
        assert!(video);
    }

    #[test]
    fn cancelling_stops_the_scan() {
        let dir = sample();
        let drive = drive_at(dir.path(), DriveKind::Fixed, "NTFS");
        let cancel = CancelToken::new();
        cancel.cancel();
        let err =
            scan_drive(&drive, &ScanRequest::default(), None, None, &cancel, |_| {}).unwrap_err();
        assert!(matches!(err, DriveScanError::Cancelled), "{err}");

        let mut reader = |_: &ScanOptions, _: &CancelToken, _: &mut dyn FnMut(&Progress)| {
            Err("scan cancelled".to_string())
        };
        let err = scan_drive(
            &drive,
            &ScanRequest::default(),
            Some(&mut reader),
            None,
            &cancel,
            |_| {},
        )
        .unwrap_err();
        assert!(matches!(err, DriveScanError::Cancelled), "{err}");
    }

    #[test]
    fn unaccounted_space_is_used_minus_scanned() {
        let dir = sample();
        let tree = scan(&ScanOptions::new(dir.path()), &CancelToken::new(), |_| {})
            .unwrap()
            .tree;
        let scanned = tree.node(tree.root()).total.allocated;
        let mut drive = drive_at(dir.path(), DriveKind::Fixed, "NTFS");
        drive.total = Some(scanned + 10_000);
        drive.free = Some(4_000);
        let summary = summarize(&tree, &drive, 1);
        assert_eq!(summary.unaccounted, Some(6_000));
        assert_eq!(summary.top_folders.len(), 1);
        drive.total = None;
        assert_eq!(summarize(&tree, &drive, 1).unaccounted, None);
    }
}
