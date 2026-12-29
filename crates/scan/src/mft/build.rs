//! Turning parsed file records into a [`DirTree`] with the same contents
//! and sizes as the directory walk produces.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use super::record::{Record, Stream, FIRST_NORMAL, ROOT};
use crate::kinds::FileKind;
use crate::size::round_up;
use crate::tree::{DirTree, NodeId, Usage};
use crate::{Excludes, NOT_FULLY_ALLOCATED};

/// Reparse tags with this bit are links to somewhere else (symbolic links,
/// junctions, mount points). The walk neither follows nor sizes them.
const NAME_SURROGATE: u32 = 0x2000_0000;

const IN_USE: u8 = 1;
const DIRECTORY: u8 = 2;
const SURROGATE: u8 = 4;

/// What is kept of one file record until the tree is built. Kept small: a
/// system drive has a few million records.
#[derive(Debug, Clone, Copy, Default)]
struct Entry {
    flags: u8,
    /// [`FileKind`] index + 1 from the first name seen; 0 for none.
    kind: u8,
    attributes: u32,
    data: Option<Stream>,
    wof: Option<Stream>,
}

/// One name of a record.
#[derive(Debug, Clone, Copy)]
struct Link {
    record: u32,
    parent: u32,
    /// Range in [`Records::names`]; only kept for directories, whose
    /// names make up the tree.
    name: Option<(u32, u16)>,
}

/// Records collected while the master file table is read.
#[derive(Debug, Default)]
pub(crate) struct Records {
    entries: Vec<Entry>,
    links: Vec<Link>,
    names: Vec<u16>,
    /// Records that could not be parsed.
    pub(crate) damaged: u64,
    /// For progress: files and directories in use, and file sizes.
    pub(crate) files: u64,
    pub(crate) dirs: u64,
    pub(crate) logical: u64,
}

impl Records {
    /// Adds parsed record number `number`; extension records are merged
    /// into their base record.
    pub(crate) fn add(&mut self, number: u64, record: Record) {
        let target = record.base.unwrap_or(number);
        let Ok(index) = u32::try_from(target) else {
            self.damaged += 1;
            return;
        };
        let i = index as usize;
        if self.entries.len() <= i {
            self.entries.resize(i + 1, Entry::default());
        }
        let entry = &mut self.entries[i];
        if record.base.is_none() {
            entry.flags |= IN_USE;
            if record.is_dir {
                entry.flags |= DIRECTORY;
                self.dirs += 1;
            } else {
                self.files += 1;
            }
        }
        if let Some(attributes) = record.attributes {
            entry.attributes = attributes;
        }
        if record
            .reparse_tag
            .is_some_and(|tag| tag & NAME_SURROGATE != 0)
        {
            entry.flags |= SURROGATE;
        }
        if let Some(data) = record.data {
            entry.data = Some(data);
            self.logical += data.size;
        }
        if record.wof.is_some() {
            entry.wof = record.wof;
        }
        // Directory names are needed for the tree; an extension record
        // does not say whether the file is a directory, so keep its names.
        let keep_names = record.is_dir || record.base.is_some();
        for name in record.names {
            if entry.kind == 0 && !record.is_dir {
                entry.kind = FileKind::of_utf16(&name.name) as u8 + 1;
            }
            let Ok(parent) = u32::try_from(name.parent) else {
                continue;
            };
            let text = if keep_names && name.name.len() <= usize::from(u16::MAX) {
                let start = self.names.len() as u32;
                self.names.extend_from_slice(&name.name);
                Some((start, name.name.len() as u16))
            } else {
                None
            };
            self.links.push(Link {
                record: index,
                parent,
                name: text,
            });
        }
    }

    /// Marks a record that could not be parsed.
    pub(crate) fn add_damaged(&mut self) {
        self.damaged += 1;
    }

    fn entry(&self, record: u32) -> Entry {
        self.entries
            .get(record as usize)
            .copied()
            .unwrap_or_default()
    }

    fn name(&self, link: &Link) -> Option<OsString> {
        let (start, len) = link.name?;
        let raw = &self.names[start as usize..start as usize + len as usize];
        Some(os_string(raw))
    }

    /// Builds the tree of the volume mounted at `root`, leaving out
    /// `excludes`. Sizes are computed exactly as the directory walk
    /// computes them, with clusters of `cluster_size` bytes.
    pub(crate) fn into_tree(
        mut self,
        root: &Path,
        excludes: &[PathBuf],
        cluster_size: u64,
    ) -> DirTree {
        let excludes = Excludes::new(excludes);
        let mut tree = DirTree::new(root);
        // node_of[record] = tree node + 1; 0 means not in the tree.
        let mut node_of = vec![0u32; self.entries.len()];

        // Directory links grouped by parent.
        let mut dir_links: Vec<Link> = self
            .links
            .iter()
            .filter(|l| {
                let e = self.entry(l.record);
                e.flags & (IN_USE | DIRECTORY | SURROGATE) == IN_USE | DIRECTORY
                    && u64::from(l.record) >= FIRST_NORMAL
                    && l.name.is_some()
            })
            .copied()
            .collect();
        dir_links.sort_by_key(|l| l.parent);

        if (ROOT as usize) < node_of.len() {
            node_of[ROOT as usize] = 1;
            let mut stack: Vec<(u32, NodeId, Option<PathBuf>)> = vec![(
                ROOT as u32,
                tree.root(),
                (!excludes.is_empty()).then(|| root.to_path_buf()),
            )];
            while let Some((record, node, path)) = stack.pop() {
                let start = dir_links.partition_point(|l| l.parent < record);
                for link in dir_links[start..].iter().take_while(|l| l.parent == record) {
                    let child = link.record as usize;
                    if node_of[child] != 0 {
                        continue;
                    }
                    let Some(name) = self.name(link) else {
                        continue;
                    };
                    let child_path = path.as_ref().map(|p| p.join(&name));
                    if child_path.as_ref().is_some_and(|p| excludes.contains(p)) {
                        continue;
                    }
                    let id = tree.add_dir(node, name);
                    node_of[child] = id.index() as u32 + 1;
                    stack.push((link.record, id, child_path));
                }
            }
        }

        // Files, with all their links together.
        self.names = Vec::new();
        let mut links = std::mem::take(&mut self.links);
        links.retain(|l| {
            let e = self.entry(l.record);
            e.flags & (IN_USE | DIRECTORY | SURROGATE) == IN_USE
                && u64::from(l.record) >= FIRST_NORMAL
        });
        links.sort_by_key(|l| l.record);
        for group in links.chunk_by(|a, b| a.record == b.record) {
            // Counted once, in the deepest directory holding every link,
            // and only if every link is in the tree; as in the walk.
            let mut dir: Option<NodeId> = None;
            let mut complete = true;
            for link in group {
                match node_of.get(link.parent as usize).copied().unwrap_or(0) {
                    0 => {
                        complete = false;
                        break;
                    }
                    n => {
                        let node = NodeId(n as usize - 1);
                        dir = Some(dir.map_or(node, |d| tree.common_ancestor(d, node)));
                    }
                }
            }
            let (true, Some(dir)) = (complete, dir) else {
                continue;
            };
            let entry = self.entry(group[0].record);
            let usage = usage(&entry, cluster_size);
            tree.add_file(dir, &usage);
            let kind = FileKind::from_index(usize::from(entry.kind).wrapping_sub(1))
                .unwrap_or(FileKind::Other);
            tree.add_kind(dir, kind, usage.allocated);
        }
        tree.aggregate();
        tree
    }
}

/// Sizes of a file, computed as the directory walk does: the length, and
/// the bytes stored (for compressed, sparse and placeholder files) or the
/// length, rounded up to whole clusters.
fn usage(entry: &Entry, cluster_size: u64) -> Usage {
    let data = entry.data.unwrap_or_default();
    let stored = if let Some(wof) = entry.wof {
        // Files Windows compressed keep their data in another stream.
        wof.stored.min(data.size)
    } else if entry.attributes & NOT_FULLY_ALLOCATED != 0 {
        data.stored
    } else {
        data.size
    };
    Usage {
        files: 1,
        logical: data.size,
        allocated: round_up(stored, cluster_size),
    }
}

#[cfg(windows)]
fn os_string(raw: &[u16]) -> OsString {
    use std::os::windows::ffi::OsStringExt;
    OsString::from_wide(raw)
}

#[cfg(not(windows))]
fn os_string(raw: &[u16]) -> OsString {
    OsString::from(String::from_utf16_lossy(raw))
}

#[cfg(test)]
mod tests {
    use super::super::record::Name;
    use super::*;

    const CLUSTER: u64 = 4096;

    fn dir(parent: u64, name: &str) -> Record {
        Record {
            is_dir: true,
            names: vec![Name {
                parent,
                name: name.encode_utf16().collect(),
            }],
            ..Record::default()
        }
    }

    fn file(links: &[(u64, &str)], size: u64) -> Record {
        Record {
            attributes: Some(0x20),
            names: links
                .iter()
                .map(|(parent, name)| Name {
                    parent: *parent,
                    name: name.encode_utf16().collect(),
                })
                .collect(),
            data: Some(Stream { size, stored: size }),
            ..Record::default()
        }
    }

    /// R\
    ///   a\            (30)
    ///     b\          (31)  x.bin 5000, h (linked with a\h2)
    ///     h2
    ///   c\            (32)  y.mp4 100
    ///   link\         (33)  junction, holds z.bin
    ///   $Extend metadata (11) holding $UsnJrnl
    fn volume() -> Records {
        let mut r = Records::default();
        r.add(0, file(&[(5, "$MFT")], 1 << 20));
        r.add(5, dir(5, "."));
        r.add(11, dir(5, "$Extend"));
        r.add(40, file(&[(11, "$UsnJrnl")], 1 << 30));
        r.add(30, dir(5, "a"));
        r.add(31, dir(30, "b"));
        r.add(32, dir(5, "c"));
        r.add(
            33,
            Record {
                reparse_tag: Some(0xA000_0003),
                ..dir(5, "link")
            },
        );
        r.add(41, file(&[(31, "x.bin")], 5000));
        r.add(42, file(&[(31, "h"), (30, "h2")], 10_000));
        r.add(43, file(&[(32, "y.mp4")], 100));
        r.add(44, file(&[(33, "z.bin")], 7));
        r
    }

    fn total(tree: &DirTree, path: &str) -> Usage {
        let id = tree.find(&Path::new("R").join(path)).expect(path);
        tree.node(id).total
    }

    #[test]
    fn builds_the_tree_without_metadata_or_links() {
        let tree = volume().into_tree(Path::new("R"), &[], CLUSTER);
        // R, a, b, c: no $Extend, no junction.
        assert_eq!(tree.len(), 4);
        let all = tree.node(tree.root()).total;
        assert_eq!(all.files, 3, "x.bin, h (once), y.mp4");
        assert_eq!(all.logical, 5000 + 10_000 + 100);
        assert_eq!(all.allocated, 8192 + 12_288 + 4096);
        assert!(tree.find(Path::new(r"R/link")).is_none());
        // Kinds from the names: x.bin is a program file, h has none.
        let c = tree.find(Path::new("R/c")).unwrap();
        assert_eq!(tree.kinds(c).bytes(FileKind::Video), 4096);
        let b = tree.find(Path::new("R/a/b")).unwrap();
        assert_eq!(tree.kinds(b).bytes(FileKind::Program), 8192);
        let a = tree.find(Path::new("R/a")).unwrap();
        assert_eq!(tree.kinds(a).bytes(FileKind::Other), 12_288);
    }

    #[test]
    fn hard_links_count_once_in_their_common_directory() {
        let tree = volume().into_tree(Path::new("R"), &[], CLUSTER);
        let a = tree.find(Path::new("R/a")).unwrap();
        assert_eq!(tree.node(a).own.logical, 10_000, "h sits in a, not in b");
        assert_eq!(total(&tree, "a/b").logical, 5000);
        assert_eq!(total(&tree, "a").logical, 15_000);
    }

    #[test]
    fn excluded_directories_and_their_links_are_left_out() {
        let tree = volume().into_tree(Path::new("R"), &[PathBuf::from("R/a/b")], CLUSTER);
        assert!(tree.find(Path::new("R/a/b")).is_none());
        // h has a link inside the excluded directory: deleting a would not
        // free it, so it is not counted, as in the walk.
        assert_eq!(total(&tree, "a"), Usage::default());
        assert_eq!(tree.node(tree.root()).total.logical, 100);
    }

    #[test]
    fn extension_records_merge_into_their_base() {
        let mut r = Records::default();
        r.add(5, dir(5, "."));
        r.add(
            50,
            Record {
                attributes: Some(0x20),
                ..Record::default()
            },
        );
        // Name and data stored in an extension record.
        r.add(
            51,
            Record {
                base: Some(50),
                ..file(&[(5, "big.iso")], 9000)
            },
        );
        let tree = r.into_tree(Path::new("R"), &[], CLUSTER);
        let all = tree.node(tree.root()).total;
        assert_eq!((all.files, all.logical, all.allocated), (1, 9000, 12_288));
    }

    #[test]
    fn sizes_follow_the_walk() {
        let plain = Entry {
            kind: 0,
            flags: IN_USE,
            attributes: 0x20,
            data: Some(Stream {
                size: 100,
                stored: 100,
            }),
            wof: None,
        };
        assert_eq!(usage(&plain, CLUSTER).allocated, 4096);

        let sparse = Entry {
            attributes: 0x200,
            data: Some(Stream {
                size: 1 << 30,
                stored: 8192,
            }),
            ..plain
        };
        assert_eq!(usage(&sparse, CLUSTER).logical, 1 << 30);
        assert_eq!(usage(&sparse, CLUSTER).allocated, 8192);

        let compacted = Entry {
            // From outside such files look like ordinary files.
            attributes: 0x20,
            data: Some(Stream {
                size: 50_000,
                stored: 0,
            }),
            wof: Some(Stream {
                size: 20_000,
                stored: 20_000,
            }),
            ..plain
        };
        assert_eq!(usage(&compacted, CLUSTER).allocated, 20_480);

        let empty = Entry {
            data: None,
            ..plain
        };
        assert_eq!(
            usage(&empty, CLUSTER),
            Usage {
                files: 1,
                logical: 0,
                allocated: 0
            }
        );
    }

    #[test]
    fn counts_progress() {
        let r = volume();
        assert_eq!(r.dirs, 6);
        assert_eq!(r.files, 6);
    }
}
