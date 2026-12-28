//! Snapshot files on disk.

use std::fs;
use std::path::{Path, PathBuf};

use crate::{io_err, Error, Result, Snapshot};

/// How many snapshots per drive are kept unless configured otherwise.
pub const DEFAULT_KEEP: usize = 10;

/// A snapshot file found in the store.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stored {
    pub path: PathBuf,
    /// Drive letter, upper case.
    pub drive: char,
    /// When it was taken, from the file name.
    pub taken_at_ms: u64,
}

/// The snapshot directory. Files are named `<drive>-<time>.json`, such as
/// `C-1766912345678.json`, the time in milliseconds since 1970.
#[derive(Debug, Clone)]
pub struct SnapshotStore {
    dir: PathBuf,
    keep: usize,
}

impl SnapshotStore {
    /// A store in `dir` (created when the first snapshot is saved) that keeps
    /// the newest `keep` snapshots of each drive; at least 1.
    pub fn new(dir: impl Into<PathBuf>, keep: usize) -> Self {
        SnapshotStore {
            dir: dir.into(),
            keep: keep.max(1),
        }
    }

    /// The directory.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// How many snapshots per drive are kept.
    pub fn keep(&self) -> usize {
        self.keep
    }

    /// Writes `snapshot` and then deletes the oldest snapshots of its drive
    /// beyond [`keep`](Self::keep). Returns the file written.
    ///
    /// The file is written under a temporary name and renamed, so a crash
    /// never leaves half a snapshot. A failure to delete old snapshots is
    /// logged, not returned.
    pub fn save(&self, snapshot: &Snapshot) -> Result<PathBuf> {
        fs::create_dir_all(&self.dir).map_err(io_err("create", &self.dir))?;
        let name = file_name(snapshot.drive(), snapshot.taken_at_ms());
        let path = self.dir.join(&name);
        let tmp = self.dir.join(format!("{name}.tmp"));
        fs::write(&tmp, snapshot.to_json()).map_err(io_err("write", &tmp))?;
        if let Err(err) = fs::rename(&tmp, &path) {
            let _ = fs::remove_file(&tmp);
            return Err(io_err("rename", &path)(err));
        }
        self.prune(snapshot.drive());
        Ok(path)
    }

    /// Snapshot files of `drive`, oldest first. Only file names are read, so
    /// damaged files are listed too. An absent directory has no snapshots.
    pub fn list(&self, drive: char) -> Result<Vec<Stored>> {
        let drive = drive.to_ascii_uppercase();
        let entries = match fs::read_dir(&self.dir) {
            Ok(entries) => entries,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(err) => return Err(io_err("list", &self.dir)(err)),
        };
        let mut found: Vec<Stored> = entries
            .flatten()
            .filter_map(|entry| {
                let (d, taken_at_ms) = parse_name(entry.file_name().to_str()?)?;
                (d == drive).then(|| Stored {
                    path: entry.path(),
                    drive: d,
                    taken_at_ms,
                })
            })
            .collect();
        found.sort_by_key(|s| s.taken_at_ms);
        Ok(found)
    }

    /// Reads one snapshot file.
    pub fn load(path: &Path) -> Result<Snapshot> {
        let bytes = fs::read(path).map_err(io_err("read", path))?;
        Snapshot::from_json(&bytes, path)
    }

    /// The newest `count` readable snapshots of `drive`, newest first. Files
    /// that cannot be read, are damaged or have another format version are
    /// logged and skipped.
    pub fn recent(&self, drive: char, count: usize) -> Result<Vec<Snapshot>> {
        let mut snapshots = Vec::new();
        for stored in self.list(drive)?.into_iter().rev() {
            if snapshots.len() >= count {
                break;
            }
            match Self::load(&stored.path) {
                Ok(snapshot) => snapshots.push(snapshot),
                Err(err) => tracing::warn!(%err, "skipping snapshot"),
            }
        }
        Ok(snapshots)
    }

    /// The two newest readable snapshots of `drive` as `(older, newer)`, if
    /// there are two.
    pub fn latest_pair(&self, drive: char) -> Result<Option<(Snapshot, Snapshot)>> {
        let mut recent = self.recent(drive, 2)?;
        Ok(match (recent.pop(), recent.pop()) {
            (Some(older), Some(newer)) => Some((older, newer)),
            _ => None,
        })
    }

    /// Deletes the oldest snapshots of `drive` beyond `keep`, damaged ones
    /// included.
    fn prune(&self, drive: char) {
        let stored = match self.list(drive) {
            Ok(stored) => stored,
            Err(err) => {
                tracing::warn!(%err, "cannot list snapshots to delete old ones");
                return;
            }
        };
        let excess = stored.len().saturating_sub(self.keep);
        for old in &stored[..excess] {
            if let Err(err) = fs::remove_file(&old.path) {
                let err = Error::Io {
                    op: "delete",
                    path: old.path.clone(),
                    source: err,
                };
                tracing::warn!(%err, "cannot delete old snapshot");
            }
        }
    }
}

fn file_name(drive: char, taken_at_ms: u64) -> String {
    format!("{}-{taken_at_ms:013}.json", drive.to_ascii_uppercase())
}

/// `C-1766912345678.json` → `('C', 1766912345678)`.
fn parse_name(name: &str) -> Option<(char, u64)> {
    let stem = name.strip_suffix(".json")?;
    let (drive, time) = stem.split_once('-')?;
    let mut chars = drive.chars();
    let letter = chars.next().filter(char::is_ascii_alphabetic)?;
    if chars.next().is_some() || time.is_empty() || !time.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    Some((letter.to_ascii_uppercase(), time.parse().ok()?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::snapshot::tests::tree;
    use crate::Limits;
    use std::time::{Duration, UNIX_EPOCH};

    fn snapshot(drive: char, at_ms: u64, users: u64) -> Snapshot {
        Snapshot::from_tree(
            &tree(&[(0, "Users", users)]),
            drive,
            UNIX_EPOCH + Duration::from_millis(at_ms),
            Limits {
                max_depth: 6,
                min_bytes: 0,
            },
        )
    }

    #[test]
    fn saves_and_loads() {
        let dir = tempfile::tempdir().unwrap();
        let store = SnapshotStore::new(dir.path().join("snapshots"), 10);
        assert!(store.list('C').unwrap().is_empty());
        assert!(store.latest_pair('C').unwrap().is_none());

        let snap = snapshot('C', 1_000, 42);
        let path = store.save(&snap).unwrap();
        assert_eq!(path.file_name().unwrap(), "C-0000000001000.json");
        assert_eq!(SnapshotStore::load(&path).unwrap(), snap);
        assert_eq!(store.recent('c', 5).unwrap(), vec![snap]);
        // No temporary file is left behind.
        assert_eq!(fs::read_dir(store.dir()).unwrap().count(), 1);
    }

    #[test]
    fn keeps_the_newest_per_drive() {
        let dir = tempfile::tempdir().unwrap();
        let store = SnapshotStore::new(dir.path(), 3);
        for at in [5, 1, 4, 2, 3] {
            store.save(&snapshot('C', at * 1000, at)).unwrap();
        }
        store.save(&snapshot('D', 100, 1)).unwrap();
        let times: Vec<u64> = store
            .list('C')
            .unwrap()
            .iter()
            .map(|s| s.taken_at_ms)
            .collect();
        assert_eq!(times, [3000, 4000, 5000]);
        assert_eq!(store.list('D').unwrap().len(), 1, "drives are kept apart");

        let (older, newer) = store.latest_pair('C').unwrap().unwrap();
        assert_eq!((older.taken_at_ms(), newer.taken_at_ms()), (4000, 5000));
        assert_eq!(SnapshotStore::new(dir.path(), 0).keep(), 1);
    }

    #[test]
    fn skips_damaged_and_unsupported_files() {
        let dir = tempfile::tempdir().unwrap();
        let store = SnapshotStore::new(dir.path(), 10);
        store.save(&snapshot('C', 1000, 1)).unwrap();
        store.save(&snapshot('C', 2000, 2)).unwrap();
        fs::write(dir.path().join("C-0000000003000.json"), b"{\"trunc").unwrap();
        fs::write(
            dir.path().join("C-0000000004000.json"),
            br#"{"format":"diskmate-snapshot","version":99}"#,
        )
        .unwrap();
        // Files that are not snapshots at all are ignored.
        fs::write(dir.path().join("notes.json"), b"{}").unwrap();
        fs::write(dir.path().join("C-0000000005000.json.tmp"), b"").unwrap();

        assert_eq!(store.list('C').unwrap().len(), 4);
        let (older, newer) = store.latest_pair('C').unwrap().unwrap();
        assert_eq!((older.taken_at_ms(), newer.taken_at_ms()), (1000, 2000));
        assert!(matches!(
            SnapshotStore::load(&dir.path().join("C-0000000003000.json")),
            Err(Error::Damaged { .. })
        ));
    }

    #[test]
    fn damaged_files_are_pruned_like_others() {
        let dir = tempfile::tempdir().unwrap();
        let store = SnapshotStore::new(dir.path(), 2);
        fs::write(dir.path().join("C-0000000000001.json"), b"garbage").unwrap();
        store.save(&snapshot('C', 1000, 1)).unwrap();
        store.save(&snapshot('C', 2000, 2)).unwrap();
        let times: Vec<u64> = store
            .list('C')
            .unwrap()
            .iter()
            .map(|s| s.taken_at_ms)
            .collect();
        assert_eq!(times, [1000, 2000]);
    }

    #[test]
    fn parses_file_names() {
        assert_eq!(
            parse_name("C-1766912345678.json"),
            Some(('C', 1766912345678))
        );
        assert_eq!(parse_name("d-0000000000001.json"), Some(('D', 1)));
        for bad in [
            "C-.json",
            "CD-1.json",
            "C-1x.json",
            "C-1.json.tmp",
            "1-1.json",
            "C1.json",
        ] {
            assert_eq!(parse_name(bad), None, "{bad}");
        }
    }
}
