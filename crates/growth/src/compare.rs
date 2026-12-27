//! What grew between two snapshots.

use std::collections::HashMap;

use crate::Snapshot;

/// How [`compare`] picks folders.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CompareOptions {
    /// Length of [`Growth::top`] and of [`Growth::new_folders`].
    pub top: usize,
    /// A new folder is listed in [`Growth::new_folders`] only from this
    /// on-disk size on.
    pub new_folder_min: u64,
    /// A folder is left out of [`Growth::top`] when one of its subfolders
    /// accounts for at least this share (0.0 to 1.0) of its growth: that
    /// subfolder is the one to show. Otherwise every parent of a growing
    /// folder would fill the list.
    pub dominant_share: f64,
}

impl Default for CompareOptions {
    /// Top 10, new folders from 100 MiB, dominant subfolder from 90 %.
    fn default() -> Self {
        CompareOptions {
            top: 10,
            new_folder_min: 100 << 20,
            dominant_share: 0.9,
        }
    }
}

/// On-disk size before and after.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Change {
    pub before: u64,
    pub after: u64,
}

impl Change {
    /// Growth in bytes; negative when it shrank.
    pub fn delta(&self) -> i64 {
        (i128::from(self.after) - i128::from(self.before)).clamp(i64::MIN.into(), i64::MAX.into())
            as i64
    }

    /// Growth in percent of `before`; `None` when `before` is 0.
    pub fn percent(&self) -> Option<f64> {
        (self.before > 0).then(|| self.delta() as f64 / self.before as f64 * 100.0)
    }
}

/// A folder that grew or appeared.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FolderChange {
    /// Full path, as in the newer snapshot.
    pub path: String,
    pub change: Change,
    /// The folder is not in the older snapshot: it did not exist then, or
    /// was smaller than that snapshot's [`Limits::min_bytes`](crate::Limits)
    /// (`before` is 0 either way).
    pub is_new: bool,
}

impl FolderChange {
    /// Growth in bytes.
    pub fn delta(&self) -> i64 {
        self.change.delta()
    }

    /// Growth in percent; `None` for a new folder.
    pub fn percent(&self) -> Option<f64> {
        self.change.percent()
    }
}

/// Result of [`compare`].
#[derive(Debug, Clone, PartialEq)]
pub struct Growth {
    /// Drive of the newer snapshot.
    pub drive: char,
    /// Times of the older and the newer snapshot (ms since 1970).
    pub from_ms: u64,
    pub to_ms: u64,
    /// The whole drive.
    pub total: Change,
    /// Folders that grew the most, biggest growth first; see
    /// [`CompareOptions::dominant_share`].
    pub top: Vec<FolderChange>,
    /// Folders of at least [`CompareOptions::new_folder_min`] that are not
    /// in the older snapshot, biggest first. Only the topmost new folder of a
    /// new branch is listed.
    pub new_folders: Vec<FolderChange>,
}

/// Compares two snapshots of the same drive, `older` taken before `newer`.
///
/// Folders are matched by path, ignoring case. Only levels both snapshots
/// kept are compared. Folders that shrank or disappeared are not listed;
/// they show in [`Growth::total`].
pub fn compare(older: &Snapshot, newer: &Snapshot, options: &CompareOptions) -> Growth {
    let max_depth = older.limits().max_depth.min(newer.limits().max_depth);
    let before: HashMap<String, u64> = paths(older)
        .into_iter()
        .zip(older.folders())
        .filter(|(_, f)| f.depth <= max_depth)
        .map(|(path, f)| (path.to_lowercase(), f.size.allocated))
        .collect();

    let folders = newer.folders();
    let paths = paths(newer);
    let keys: Vec<String> = paths.iter().map(|p| p.to_lowercase()).collect();
    let changes: Vec<Change> = folders
        .iter()
        .zip(&keys)
        .map(|(f, key)| Change {
            before: before.get(key).copied().unwrap_or(0),
            after: f.size.allocated,
        })
        .collect();
    let compared = |i: usize| i > 0 && folders[i].depth <= max_depth;

    // Largest growth among each folder's subfolders.
    let mut child_max = vec![0i64; folders.len()];
    for i in (1..folders.len()).filter(|&i| compared(i)) {
        if let Some(parent) = folders[i].parent {
            child_max[parent] = child_max[parent].max(changes[i].delta());
        }
    }

    let change_at = |i: usize| FolderChange {
        path: paths[i].clone(),
        change: changes[i],
        is_new: !before.contains_key(&keys[i]),
    };

    let mut top: Vec<FolderChange> = (1..folders.len())
        .filter(|&i| compared(i))
        .filter(|&i| {
            let delta = changes[i].delta();
            delta > 0 && (child_max[i] as f64) < options.dominant_share * delta as f64
        })
        .map(change_at)
        .collect();
    top.sort_by(|a, b| b.delta().cmp(&a.delta()).then_with(|| a.path.cmp(&b.path)));
    top.truncate(options.top);

    let mut new_folders: Vec<FolderChange> = (1..folders.len())
        .filter(|&i| compared(i))
        .filter(|&i| {
            let parent = folders[i].parent.unwrap_or(0);
            !before.contains_key(&keys[i])
                && changes[i].after >= options.new_folder_min
                && (parent == 0 || before.contains_key(&keys[parent]))
        })
        .map(change_at)
        .collect();
    new_folders.sort_by(|a, b| {
        b.change
            .after
            .cmp(&a.change.after)
            .then_with(|| a.path.cmp(&b.path))
    });
    new_folders.truncate(options.top);

    Growth {
        drive: newer.drive(),
        from_ms: older.taken_at_ms(),
        to_ms: newer.taken_at_ms(),
        total: Change {
            before: older.total().allocated,
            after: newer.total().allocated,
        },
        top,
        new_folders,
    }
}

/// Full paths of all folders, built in one pass (parents come first).
fn paths(snapshot: &Snapshot) -> Vec<String> {
    let mut paths: Vec<String> = Vec::with_capacity(snapshot.folders().len());
    for folder in snapshot.folders() {
        let path = match folder.parent {
            None => folder.name.clone(),
            Some(parent) => {
                let base = &paths[parent];
                if base.ends_with('\\') {
                    format!("{base}{}", folder.name)
                } else {
                    format!("{base}\\{}", folder.name)
                }
            }
        };
        paths.push(path);
    }
    paths
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::snapshot::tests::tree;
    use crate::Limits;
    use std::time::{Duration, UNIX_EPOCH};

    const MIB: u64 = 1 << 20;

    fn snap(at_ms: u64, rows: &[(usize, &str, u64)]) -> Snapshot {
        Snapshot::from_tree(
            &tree(rows),
            'C',
            UNIX_EPOCH + Duration::from_millis(at_ms),
            Limits {
                max_depth: 6,
                min_bytes: MIB,
            },
        )
    }

    fn summary(list: &[FolderChange]) -> Vec<(&str, i64)> {
        list.iter()
            .map(|f| (f.path.as_str(), f.delta() / MIB as i64))
            .collect()
    }

    #[test]
    fn ranks_growth_and_skips_parents_explained_by_one_child() {
        // 1 Users, 2 Users\me, 3 Users\me\Downloads, 4 Users\me\Videos,
        // 5 Windows, 6 Windows\Temp, 7 ProgramData
        let older = snap(
            1,
            &[
                (0, "Users", 0),
                (1, "me", 0),
                (2, "Downloads", 100 * MIB),
                (2, "Videos", 50 * MIB),
                (0, "Windows", 1000 * MIB),
                (5, "Temp", 10 * MIB),
                (0, "ProgramData", 200 * MIB),
            ],
        );
        let newer = snap(
            2,
            &[
                (0, "users", 0), // case differs: still the same folder
                (1, "me", 0),
                (2, "Downloads", 400 * MIB),
                (2, "Videos", 50 * MIB),
                (0, "Windows", 1000 * MIB),
                (5, "Temp", 60 * MIB),
                (0, "ProgramData", 150 * MIB),
            ],
        );
        let growth = compare(&older, &newer, &CompareOptions::default());
        // Users and Users\me grew only because of Downloads; Windows only
        // because of Temp. ProgramData shrank.
        assert_eq!(
            summary(&growth.top),
            [("C:\\users\\me\\Downloads", 300), ("C:\\Windows\\Temp", 50)]
        );
        assert_eq!(growth.top[0].percent(), Some(300.0));
        assert!(!growth.top[0].is_new);
        assert_eq!(growth.total.delta(), 300 * MIB as i64);
        assert!(growth.new_folders.is_empty());
        assert_eq!((growth.from_ms, growth.to_ms, growth.drive), (1, 2, 'C'));
    }

    #[test]
    fn keeps_a_parent_whose_growth_is_spread_over_children() {
        let older = snap(
            1,
            &[(0, "Cache", 0), (1, "a", 10 * MIB), (1, "b", 10 * MIB)],
        );
        let newer = snap(
            2,
            &[(0, "Cache", 0), (1, "a", 60 * MIB), (1, "b", 40 * MIB)],
        );
        let growth = compare(&older, &newer, &CompareOptions::default());
        assert_eq!(
            summary(&growth.top),
            [
                ("C:\\Cache", 80),
                ("C:\\Cache\\a", 50),
                ("C:\\Cache\\b", 30)
            ]
        );
        let top1 = CompareOptions {
            top: 1,
            ..CompareOptions::default()
        };
        assert_eq!(compare(&older, &newer, &top1).top.len(), 1);
    }

    #[test]
    fn lists_the_topmost_new_folders() {
        let older = snap(1, &[(0, "Users", 10 * MIB)]);
        let newer = snap(
            2,
            &[
                (0, "Users", 10 * MIB),
                (1, "Games", 0),
                (2, "Big", 500 * MIB),
                (1, "small", 5 * MIB),
                (0, "NewRoot", 200 * MIB),
            ],
        );
        let growth = compare(&older, &newer, &CompareOptions::default());
        let new: Vec<(&str, u64)> = growth
            .new_folders
            .iter()
            .map(|f| (f.path.as_str(), f.change.after / MIB))
            .collect();
        // Games\Big is inside the new Games; small is below 100 MiB.
        assert_eq!(new, [("C:\\Users\\Games", 500), ("C:\\NewRoot", 200)]);
        assert!(growth
            .new_folders
            .iter()
            .all(|f| f.is_new && f.percent().is_none()));
        // New folders also count as growth.
        assert_eq!(growth.top[0].path, "C:\\Users\\Games\\Big");
    }

    #[test]
    fn compares_only_levels_both_snapshots_kept() {
        let rows = &[(0, "a", 0), (1, "b", 0), (2, "c", 0), (3, "d", 0)];
        let shallow = Snapshot::from_tree(
            &tree(&[(0, "a", 0), (1, "b", 0), (2, "c", 0), (3, "d", 10 * MIB)]),
            'C',
            UNIX_EPOCH,
            Limits {
                max_depth: 2,
                min_bytes: 0,
            },
        );
        let mut deep_rows = rows.to_vec();
        deep_rows[3].2 = 300 * MIB;
        let deep = Snapshot::from_tree(
            &tree(&deep_rows),
            'C',
            UNIX_EPOCH,
            Limits {
                max_depth: 6,
                min_bytes: 0,
            },
        );
        let growth = compare(&shallow, &deep, &CompareOptions::default());
        // a\b\c is level 3, which the older snapshot did not keep: it is
        // neither new nor in the list; its growth shows on a\b.
        assert_eq!(summary(&growth.top), [("C:\\a\\b", 290)]);
        assert!(growth.new_folders.is_empty());
    }

    #[test]
    fn change_arithmetic() {
        let shrink = Change {
            before: 200,
            after: 50,
        };
        assert_eq!(shrink.delta(), -150);
        assert_eq!(shrink.percent(), Some(-75.0));
        assert_eq!(
            Change {
                before: 0,
                after: 5
            }
            .percent(),
            None
        );
        assert_eq!(
            Change {
                before: 0,
                after: u64::MAX
            }
            .delta(),
            i64::MAX
        );
    }
}
