//! What each installed program takes up, largest first.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use diskmate_scan::{CancelToken, DirTree, ScanOptions};

use crate::paths::{is_shared_dir, is_within, path_key, SharedDirs};
use crate::InstalledApp;

/// Sizes of folders on disk. [`ScanSizes`] answers from scan results; tests
/// use a map.
pub trait DirSizes {
    /// Space the folder takes up on disk, in bytes, or `None` when it does
    /// not exist or cannot be measured.
    fn size_of(&self, dir: &Path) -> Option<u64>;
}

impl DirSizes for HashMap<PathBuf, u64> {
    fn size_of(&self, dir: &Path) -> Option<u64> {
        self.get(dir).copied()
    }
}

/// Sizes taken from finished scans, so nothing is walked twice. A folder
/// outside every scanned tree (a program installed on `D:` when only `C:`
/// was scanned) is walked on its own when `measure_outside` is set;
/// a folder inside a scanned tree that the scan did not see (it did not
/// exist, or was excluded or unreadable) has no size.
pub struct ScanSizes<'a> {
    trees: Vec<&'a DirTree>,
    measure_outside: bool,
}

impl<'a> ScanSizes<'a> {
    /// Sizes from these trees (usually the one of the last scan of `C:`).
    pub fn new(trees: impl IntoIterator<Item = &'a DirTree>) -> Self {
        ScanSizes {
            trees: trees.into_iter().collect(),
            measure_outside: true,
        }
    }

    /// Whether to walk folders outside every tree (default: yes).
    pub fn measure_outside(mut self, yes: bool) -> Self {
        self.measure_outside = yes;
        self
    }
}

impl DirSizes for ScanSizes<'_> {
    fn size_of(&self, dir: &Path) -> Option<u64> {
        for tree in &self.trees {
            let root = Path::new(&tree.node(tree.root()).name);
            if is_within(dir, root) {
                return tree.find(dir).map(|id| tree.node(id).total.allocated);
            }
        }
        if !self.measure_outside || !dir.is_dir() {
            return None;
        }
        let output =
            diskmate_scan::scan(&ScanOptions::new(dir), &CancelToken::new(), |_| {}).ok()?;
        Some(output.tree.node(output.tree.root()).total.allocated)
    }
}

/// Where a program's size comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SizeSource {
    /// Measured: the size of its install folder.
    Measured,
    /// The installer's `EstimatedSize`, because the install folder is
    /// unknown, shared, or could not be measured. Show it as an estimate.
    Estimated,
    /// Neither is available; the size is 0.
    Unknown,
}

/// An installed program and the space it takes up.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RankedApp {
    pub app: InstalledApp,
    /// Bytes on disk (or the estimate; see [`source`](Self::source)).
    pub size: u64,
    pub source: SizeSource,
    /// The folder that was measured, when [`SizeSource::Measured`].
    pub measured_dir: Option<PathBuf>,
    /// Another listed program has the same install folder (parts of one
    /// suite), so its size is counted for each of them. Do not add up
    /// these sizes.
    pub shared_dir: bool,
}

/// Works out each program's size and sorts the list, largest first
/// (programs of equal size by name).
///
/// A program's size is that of its install folder when the folder is
/// usable: absolute, not a drive root or shared folder such as
/// `C:\Program Files` (see [`SharedDirs`]), and measurable through
/// `sizes`. Otherwise its `EstimatedSize` is used and marked
/// [`SizeSource::Estimated`].
pub fn rank(apps: Vec<InstalledApp>, sizes: &dyn DirSizes, shared: &SharedDirs) -> Vec<RankedApp> {
    let mut usable: Vec<Option<PathBuf>> = apps
        .iter()
        .map(|app| {
            app.install_location
                .clone()
                .filter(|dir| dir.is_absolute() && !is_shared_dir(dir, shared))
        })
        .collect();
    let mut users: HashMap<String, usize> = HashMap::new();
    for dir in usable.iter().flatten() {
        *users.entry(path_key(dir)).or_default() += 1;
    }
    let mut ranked: Vec<RankedApp> = apps
        .into_iter()
        .zip(usable.iter_mut())
        .map(|(app, dir)| {
            let measured = dir
                .take()
                .and_then(|dir| sizes.size_of(&dir).map(|size| (dir, size)));
            match measured {
                Some((dir, size)) => RankedApp {
                    shared_dir: users.get(&path_key(&dir)).copied().unwrap_or(0) > 1,
                    app,
                    size,
                    source: SizeSource::Measured,
                    measured_dir: Some(dir),
                },
                None => {
                    let (size, source) = match app.estimated_size {
                        Some(size) => (size, SizeSource::Estimated),
                        None => (0, SizeSource::Unknown),
                    };
                    RankedApp {
                        app,
                        size,
                        source,
                        measured_dir: None,
                        shared_dir: false,
                    }
                }
            }
        })
        .collect();
    ranked.sort_by(|a, b| {
        b.size
            .cmp(&a.size)
            .then_with(|| a.app.name.to_lowercase().cmp(&b.app.name.to_lowercase()))
    });
    ranked
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::registry::Source;

    fn app(name: &str, location: Option<&str>, estimated: Option<u64>) -> InstalledApp {
        InstalledApp {
            source: Source::Machine,
            key_name: name.into(),
            name: name.into(),
            publisher: None,
            version: None,
            install_location: location.map(PathBuf::from),
            estimated_size: estimated,
            uninstall_command: Some("u.exe".into()),
            windows_installer: false,
            icon: None,
            install_date: None,
        }
    }

    fn shared() -> SharedDirs {
        SharedDirs::from_paths([r"C:\Program Files", r"C:\Windows"])
    }

    #[test]
    fn measures_install_folders_and_falls_back_to_estimates() {
        let sizes: HashMap<PathBuf, u64> = [
            (PathBuf::from(r"C:\Program Files\Big"), 900),
            (PathBuf::from(r"C:\Program Files\Small"), 10),
        ]
        .into();
        let apps = vec![
            app("Small", Some(r"C:\Program Files\Small"), Some(5_000)),
            app("Estimated", None, Some(500)),
            app("Gone", Some(r"C:\Program Files\Gone"), Some(50)),
            app("Nothing", None, None),
            app("Big", Some(r"C:\Program Files\Big"), None),
        ];
        let ranked = rank(apps, &sizes, &shared());
        let order: Vec<_> = ranked
            .iter()
            .map(|r| (r.app.name.as_str(), r.size, r.source))
            .collect();
        assert_eq!(
            order,
            [
                ("Big", 900, SizeSource::Measured),
                ("Estimated", 500, SizeSource::Estimated),
                ("Gone", 50, SizeSource::Estimated),
                ("Small", 10, SizeSource::Measured),
                ("Nothing", 0, SizeSource::Unknown),
            ]
        );
        assert_eq!(
            ranked[0].measured_dir,
            Some(PathBuf::from(r"C:\Program Files\Big"))
        );
        assert_eq!(ranked[1].measured_dir, None);
    }

    #[test]
    fn does_not_trust_shared_or_relative_install_folders() {
        let sizes: HashMap<PathBuf, u64> = [
            (PathBuf::from(r"C:\Program Files"), 1 << 40),
            (PathBuf::from(r"C:\"), 1 << 41),
            (PathBuf::from("relative"), 1 << 42),
        ]
        .into();
        let apps = vec![
            app("A", Some(r"C:\Program Files"), Some(7)),
            app("B", Some(r"C:\"), Some(8)),
            app("C", Some("relative"), Some(9)),
        ];
        let ranked = rank(apps, &sizes, &shared());
        if cfg!(windows) {
            assert!(ranked.iter().all(|r| r.source == SizeSource::Estimated));
            assert_eq!(ranked[0].size, 9);
        } else {
            // `C:\...` is not absolute outside Windows; nothing is measured.
            assert!(ranked.iter().all(|r| r.source == SizeSource::Estimated));
        }
    }

    #[test]
    fn marks_programs_sharing_a_folder() {
        let dir = if cfg!(windows) {
            r"C:\Suite"
        } else {
            "/opt/suite"
        };
        let sizes: HashMap<PathBuf, u64> = [(PathBuf::from(dir), 100)].into();
        let apps = vec![
            app("Suite A", Some(dir), None),
            app("Suite B", Some(dir), None),
        ];
        let ranked = rank(apps, &sizes, &shared());
        assert!(ranked.iter().all(|r| r.shared_dir && r.size == 100));
    }

    #[test]
    fn scan_sizes_reuse_the_tree() {
        use diskmate_scan::Usage;
        use std::ffi::OsString;
        let root = std::env::temp_dir();
        let usage = |n| Usage {
            files: 1,
            logical: n,
            allocated: n,
        };
        let tree = DirTree::from_nodes(
            &root,
            usage(1),
            [
                (0, OsString::from("App"), usage(40)),
                (1, OsString::from("bin"), usage(2)),
            ],
        )
        .unwrap();
        let sizes = ScanSizes::new([&tree]).measure_outside(false);
        assert_eq!(sizes.size_of(&root.join("App")), Some(42));
        assert_eq!(
            sizes.size_of(&root.join("app").join("BIN")).is_some(),
            cfg!(windows)
        );
        // Inside the tree but not seen by the scan: no size, no walk.
        assert_eq!(sizes.size_of(&root.join("Missing")), None);
    }

    #[test]
    fn scan_sizes_walk_folders_outside_the_trees() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("f.bin"), vec![0u8; 10_000]).unwrap();
        let tree = DirTree::from_nodes(
            Path::new(if cfg!(windows) {
                r"Q:\nowhere"
            } else {
                "/nowhere"
            }),
            Default::default(),
            [],
        )
        .unwrap();
        let sizes = ScanSizes::new([&tree]);
        assert!(sizes.size_of(dir.path()).unwrap() >= 10_000);
    }
}
