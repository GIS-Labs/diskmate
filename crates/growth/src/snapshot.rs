//! A size summary of one drive at one moment.

use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use diskmate_scan::{DirTree, Usage};
use serde::{Deserialize, Serialize};

use crate::{Error, Result};

/// Version of the snapshot file format. Files of any other version are
/// skipped, not converted.
pub const FORMAT_VERSION: u32 = 1;

/// Value of the `format` field, so a stray JSON file is not taken for a
/// snapshot.
const FORMAT: &str = "diskmate-snapshot";

/// Space used by a folder and everything below it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Size {
    /// Number of files.
    pub files: u64,
    /// Sum of file lengths ("Size" in Explorer).
    pub logical: u64,
    /// Space on disk ("Size on disk" in Explorer). Growth is measured in
    /// this.
    pub allocated: u64,
}

impl From<Usage> for Size {
    fn from(usage: Usage) -> Self {
        Size {
            files: usage.files,
            logical: usage.logical,
            allocated: usage.allocated,
        }
    }
}

/// Which folders of a drive a snapshot keeps.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// Deepest level kept; the drive root is level 0, `C:\Users` level 1.
    pub max_depth: u32,
    /// Folders whose on-disk size is below this are left out, together with
    /// everything below them. The drive root is always kept.
    pub min_bytes: u64,
}

impl Default for Limits {
    /// Six levels (`C:\Users\me\AppData\Local\Vendor\App`) and 1 MiB.
    fn default() -> Self {
        Limits {
            max_depth: 6,
            min_bytes: 1 << 20,
        }
    }
}

/// One folder in a [`Snapshot`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Folder {
    /// Index of the parent folder in [`Snapshot::folders`]; `None` for the
    /// drive root.
    pub parent: Option<usize>,
    /// File name of the folder; for the root, the drive such as `C:\`.
    pub name: String,
    /// Level below the drive root (0 for the root).
    pub depth: u32,
    /// The folder's size including everything below it.
    pub size: Size,
}

/// Folder sizes of one drive, taken at the end of a scan.
///
/// Folders are in depth-first pre-order: the drive root is folder 0 and every
/// folder comes after its parent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Snapshot {
    drive: char,
    taken_at_ms: u64,
    limits: Limits,
    folders: Vec<Folder>,
}

impl Snapshot {
    /// Summarises the tree of a whole drive, `drive` being its letter. Only
    /// folders within `limits` are kept; the sizes are the full ones from the
    /// tree, so the root's size is still the whole drive.
    pub fn from_tree(tree: &DirTree, drive: char, taken_at: SystemTime, limits: Limits) -> Self {
        let drive = drive.to_ascii_uppercase();
        let nodes = tree.nodes();
        let mut folders = vec![Folder {
            parent: None,
            name: root_name(drive),
            depth: 0,
            size: nodes[0].total.into(),
        }];
        // `kept[i]` is the folder index of tree node `i`, if it was kept.
        // Parents come before their children, so one pass is enough.
        let mut kept: Vec<Option<usize>> = vec![None; nodes.len()];
        kept[0] = Some(0);
        for (i, node) in nodes.iter().enumerate().skip(1) {
            let Some(parent) = node.parent.and_then(|p| kept[p.index()]) else {
                continue;
            };
            let depth = folders[parent].depth + 1;
            if depth > limits.max_depth || node.total.allocated < limits.min_bytes {
                continue;
            }
            kept[i] = Some(folders.len());
            folders.push(Folder {
                parent: Some(parent),
                name: node.name.to_string_lossy().into_owned(),
                depth,
                size: node.total.into(),
            });
        }
        Snapshot {
            drive,
            taken_at_ms: millis(taken_at),
            limits,
            folders,
        }
    }

    /// The drive letter, upper case.
    pub fn drive(&self) -> char {
        self.drive
    }

    /// When the snapshot was taken, in milliseconds since 1970-01-01 UTC.
    pub fn taken_at_ms(&self) -> u64 {
        self.taken_at_ms
    }

    /// When the snapshot was taken.
    pub fn taken_at(&self) -> SystemTime {
        UNIX_EPOCH + std::time::Duration::from_millis(self.taken_at_ms)
    }

    /// The limits the snapshot was taken with.
    pub fn limits(&self) -> Limits {
        self.limits
    }

    /// All folders, the drive root first.
    pub fn folders(&self) -> &[Folder] {
        &self.folders
    }

    /// Size of the whole drive (as far as the scan could read it).
    pub fn total(&self) -> Size {
        self.folders[0].size
    }

    /// Full path of folder `index`, such as `C:\Users\me`.
    pub fn path(&self, index: usize) -> String {
        let mut names = Vec::new();
        let mut current = Some(index);
        while let Some(i) = current {
            names.push(self.folders[i].name.as_str());
            current = self.folders[i].parent;
        }
        let mut path = String::new();
        for name in names.iter().rev() {
            if !path.is_empty() && !path.ends_with('\\') {
                path.push('\\');
            }
            path.push_str(name);
        }
        path
    }

    /// The snapshot as file contents.
    pub fn to_json(&self) -> Vec<u8> {
        let file = FileRef {
            format: FORMAT,
            version: FORMAT_VERSION,
            drive: self.drive,
            taken_at_ms: self.taken_at_ms,
            max_depth: self.limits.max_depth,
            min_bytes: self.limits.min_bytes,
            folders: self
                .folders
                .iter()
                .map(|f| {
                    (
                        f.parent.unwrap_or(0),
                        f.name.as_str(),
                        f.size.allocated,
                        f.size.logical,
                        f.size.files,
                    )
                })
                .collect(),
        };
        // Serialising plain data into memory cannot fail.
        serde_json::to_vec(&file).unwrap_or_default()
    }

    /// Reads file contents written by [`Snapshot::to_json`]. `path` is only
    /// used in errors.
    pub fn from_json(bytes: &[u8], path: &Path) -> Result<Snapshot> {
        let damaged = |reason: String| Error::Damaged {
            path: path.to_path_buf(),
            reason,
        };
        let header: Header = serde_json::from_slice(bytes).map_err(|e| damaged(e.to_string()))?;
        if header.format != FORMAT {
            return Err(damaged(format!("not a snapshot ({:?})", header.format)));
        }
        if header.version != FORMAT_VERSION {
            return Err(Error::Unsupported {
                path: path.to_path_buf(),
                version: header.version,
            });
        }
        let file: FileOwned = serde_json::from_slice(bytes).map_err(|e| damaged(e.to_string()))?;
        if !file.drive.is_ascii_alphabetic() {
            return Err(damaged(format!("invalid drive {:?}", file.drive)));
        }
        if file.folders.is_empty() {
            return Err(damaged("no folders".into()));
        }
        let mut folders: Vec<Folder> = Vec::with_capacity(file.folders.len());
        for (i, (parent, name, allocated, logical, files)) in file.folders.into_iter().enumerate() {
            let size = Size {
                files,
                logical,
                allocated,
            };
            let (parent, depth) = if i == 0 {
                (None, 0)
            } else if parent < i {
                (Some(parent), folders[parent].depth + 1)
            } else {
                return Err(damaged(format!(
                    "folder {i} names parent {parent}, which does not come before it"
                )));
            };
            folders.push(Folder {
                parent,
                name,
                depth,
                size,
            });
        }
        Ok(Snapshot {
            drive: file.drive.to_ascii_uppercase(),
            taken_at_ms: file.taken_at_ms,
            limits: Limits {
                max_depth: file.max_depth,
                min_bytes: file.min_bytes,
            },
            folders,
        })
    }
}

fn root_name(drive: char) -> String {
    format!("{drive}:\\")
}

fn millis(time: SystemTime) -> u64 {
    time.duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Read first, so a file of another version is reported as such even when
/// the rest of it would not parse.
#[derive(Deserialize)]
struct Header {
    format: String,
    version: u32,
}

/// Each folder is `[parent, name, allocated, logical, files]`, which keeps
/// the file about half the size of named fields. The root's parent is 0.
type Row<S> = (usize, S, u64, u64, u64);

#[derive(Serialize)]
struct FileRef<'a> {
    format: &'a str,
    version: u32,
    drive: char,
    taken_at_ms: u64,
    max_depth: u32,
    min_bytes: u64,
    folders: Vec<Row<&'a str>>,
}

#[derive(Deserialize)]
struct FileOwned {
    drive: char,
    taken_at_ms: u64,
    max_depth: u32,
    min_bytes: u64,
    folders: Vec<Row<String>>,
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::ffi::OsString;
    use std::path::Path;

    pub(crate) fn usage(allocated: u64) -> Usage {
        Usage {
            files: 1,
            logical: allocated,
            allocated,
        }
    }

    /// A tree of `C:\` from `(parent, name, own size)` rows.
    pub(crate) fn tree(rows: &[(usize, &str, u64)]) -> DirTree {
        DirTree::from_nodes(
            Path::new("C:\\"),
            Usage::default(),
            rows.iter()
                .map(|&(parent, name, own)| (parent, OsString::from(name), usage(own))),
        )
        .unwrap()
    }

    const MIB: u64 = 1 << 20;

    #[test]
    fn keeps_folders_within_the_limits() {
        // 1 Users, 2 Users\me, 3 Users\me\deep, 4 Users\tiny, 5 Windows
        let tree = tree(&[
            (0, "Users", 0),
            (1, "me", 5 * MIB),
            (2, "deep", 3 * MIB),
            (1, "tiny", 1000),
            (0, "Windows", 10 * MIB),
        ]);
        let limits = Limits {
            max_depth: 2,
            min_bytes: MIB,
        };
        let snap = Snapshot::from_tree(&tree, 'c', UNIX_EPOCH, limits);
        let paths: Vec<String> = (0..snap.folders().len()).map(|i| snap.path(i)).collect();
        assert_eq!(paths, ["C:\\", "C:\\Users", "C:\\Users\\me", "C:\\Windows"]);
        assert_eq!(snap.drive(), 'C');
        // Sizes include what was cut off below.
        assert_eq!(snap.folders()[2].size.allocated, 8 * MIB);
        assert_eq!(snap.total().allocated, 18 * MIB + 1000);
    }

    #[test]
    fn round_trips_through_json() {
        let tree = tree(&[(0, "Users", 2 * MIB), (1, "名字 with space", 3 * MIB)]);
        let taken = UNIX_EPOCH + std::time::Duration::from_millis(1_766_000_000_123);
        let snap = Snapshot::from_tree(&tree, 'D', taken, Limits::default());
        let back = Snapshot::from_json(&snap.to_json(), Path::new("x")).unwrap();
        assert_eq!(back, snap);
        assert_eq!(back.taken_at(), taken);
        assert_eq!(back.path(2), "D:\\Users\\名字 with space");
    }

    #[test]
    fn reports_other_versions_and_damage() {
        let path = Path::new("s.json");
        let newer = br#"{"format":"diskmate-snapshot","version":2,"whatever":true}"#;
        assert!(matches!(
            Snapshot::from_json(newer, path),
            Err(Error::Unsupported { version: 2, .. })
        ));
        for bad in [
            &b""[..],
            b"{not json",
            br#"{"format":"something-else","version":1}"#,
            br#"{"format":"diskmate-snapshot","version":1}"#,
            br#"{"format":"diskmate-snapshot","version":1,"drive":"C","taken_at_ms":0,"max_depth":6,"min_bytes":0,"folders":[]}"#,
            br#"{"format":"diskmate-snapshot","version":1,"drive":"C","taken_at_ms":0,"max_depth":6,"min_bytes":0,"folders":[[0,"C:\\",1,1,1],[1,"loop",1,1,1]]}"#,
            br#"{"format":"diskmate-snapshot","version":1,"drive":"1","taken_at_ms":0,"max_depth":6,"min_bytes":0,"folders":[[0,"C:\\",1,1,1]]}"#,
        ] {
            assert!(
                matches!(Snapshot::from_json(bad, path), Err(Error::Damaged { .. })),
                "{}",
                String::from_utf8_lossy(bad)
            );
        }
    }
}
