//! File filters: `min_size` and `older_than_days`.
//!
//! A rule with a filter lists single files instead of whole folders: every
//! matched path is searched for files that pass all of the filter's
//! conditions, and only those files are kept.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

const SECONDS_PER_DAY: u64 = 24 * 60 * 60;

/// Conditions on single files. Every condition that is set must hold; a
/// filter with no conditions accepts everything and is not applied.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Filter {
    /// Keep files of at least this many bytes (logical size).
    pub min_size: Option<u64>,
    /// Keep files last modified at least this many days ago.
    pub older_than_days: Option<u32>,
}

impl Filter {
    /// Whether no condition is set.
    pub fn is_empty(&self) -> bool {
        self.min_size.is_none() && self.older_than_days.is_none()
    }

    /// Whether a file of `len` bytes, last modified at `modified`, passes.
    /// A file whose modification time is unknown, or lies in the future, is
    /// never old.
    pub fn accepts(&self, len: u64, modified: Option<SystemTime>, now: SystemTime) -> bool {
        if self.min_size.is_some_and(|min| len < min) {
            return false;
        }
        if let Some(days) = self.older_than_days {
            let min_age = Duration::from_secs(u64::from(days) * SECONDS_PER_DAY);
            let old_enough = modified
                .and_then(|m| now.duration_since(m).ok())
                .is_some_and(|age| age >= min_age);
            if !old_enough {
                return false;
            }
        }
        true
    }

    /// Files at or below `paths` that pass the filter, sorted. A matched
    /// file is checked itself; a matched directory is walked. The walk does
    /// not follow directory links or junctions, and unreadable directories
    /// are skipped.
    pub fn files(&self, paths: &[PathBuf], now: SystemTime) -> Vec<PathBuf> {
        let mut found = Vec::new();
        for path in paths {
            let Ok(metadata) = std::fs::symlink_metadata(path) else {
                continue;
            };
            if metadata.is_file() {
                if self.accepts(metadata.len(), metadata.modified().ok(), now) {
                    found.push(path.clone());
                }
            } else if metadata.is_dir() {
                self.walk(path, now, &mut found);
            }
        }
        found.sort();
        found.dedup();
        found
    }

    fn walk(&self, dir: &Path, now: SystemTime, found: &mut Vec<PathBuf>) {
        let mut stack = vec![dir.to_path_buf()];
        while let Some(dir) = stack.pop() {
            let Ok(entries) = std::fs::read_dir(&dir) else {
                continue;
            };
            for entry in entries.filter_map(Result::ok) {
                // `file_type` does not follow links: links and junctions are
                // neither files nor directories here.
                let Ok(file_type) = entry.file_type() else {
                    continue;
                };
                if file_type.is_dir() {
                    stack.push(entry.path());
                } else if file_type.is_file() {
                    let Ok(metadata) = entry.metadata() else {
                        continue;
                    };
                    if self.accepts(metadata.len(), metadata.modified().ok(), now) {
                        found.push(entry.path());
                    }
                }
            }
        }
    }
}

/// Parses a size such as `"1GB"`, `"500 MB"` or `"4096"` (bytes). Units are
/// `B`, `KB`, `MB`, `GB` and `TB`, case-insensitive, with 1 KB = 1024 bytes.
/// The number must be a whole number greater than 0.
pub(crate) fn parse_size(raw: &str) -> Result<u64, String> {
    let text = raw.trim();
    let split = text
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(text.len());
    let (number, unit) = text.split_at(split);
    let bad = || {
        format!(
            "`{raw}` is not a size; write a whole number with B, KB, MB, GB or TB, e.g. \"1GB\""
        )
    };
    let number: u64 = number.parse().map_err(|_| bad())?;
    let shift = match unit.trim().to_ascii_uppercase().as_str() {
        "" | "B" => 0,
        "KB" => 10,
        "MB" => 20,
        "GB" => 30,
        "TB" => 40,
        _ => return Err(bad()),
    };
    if number == 0 {
        return Err(format!("`{raw}` must be greater than 0"));
    }
    number
        .checked_mul(1u64 << shift)
        .ok_or_else(|| format!("`{raw}` is too large"))
}

#[cfg(test)]
pub(crate) mod tests {
    use std::fs::File;

    use super::*;

    const DAY: Duration = Duration::from_secs(SECONDS_PER_DAY);

    /// Creates `path` with `len` bytes (sparse where the file system allows)
    /// and the given modification time.
    pub(crate) fn make_file(path: &Path, len: u64, modified: SystemTime) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        let file = File::create(path).unwrap();
        file.set_len(len).unwrap();
        file.set_modified(modified).unwrap();
    }

    #[test]
    fn parses_sizes() {
        assert_eq!(parse_size("1GB"), Ok(1 << 30));
        assert_eq!(parse_size("1 gb"), Ok(1 << 30));
        assert_eq!(parse_size("500MB"), Ok(500 << 20));
        assert_eq!(parse_size("2kb"), Ok(2048));
        assert_eq!(parse_size("3TB"), Ok(3 << 40));
        assert_eq!(parse_size("4096"), Ok(4096));
        assert_eq!(parse_size("10B"), Ok(10));
        for bad in [
            "",
            "GB",
            "1.5GB",
            "-1GB",
            "1 PB",
            "1GiB",
            "0GB",
            "99999999999TB",
        ] {
            assert!(parse_size(bad).is_err(), "accepted `{bad}`");
        }
    }

    #[test]
    fn size_boundary_is_inclusive() {
        let now = SystemTime::now();
        let filter = Filter {
            min_size: Some(1000),
            older_than_days: None,
        };
        assert!(!filter.accepts(999, Some(now), now));
        assert!(filter.accepts(1000, Some(now), now));
        assert!(filter.accepts(1001, None, now));
    }

    #[test]
    fn age_boundary_is_inclusive() {
        let now = SystemTime::now();
        let filter = Filter {
            min_size: None,
            older_than_days: Some(30),
        };
        let thirty_days = 30 * DAY;
        assert!(!filter.accepts(0, Some(now - thirty_days + Duration::from_secs(1)), now));
        assert!(filter.accepts(0, Some(now - thirty_days), now));
        assert!(filter.accepts(0, Some(now - 31 * DAY), now));
        // Unknown or future times are never old.
        assert!(!filter.accepts(0, None, now));
        assert!(!filter.accepts(0, Some(now + DAY), now));
    }

    #[test]
    fn both_conditions_must_hold() {
        let now = SystemTime::now();
        let filter = Filter {
            min_size: Some(1000),
            older_than_days: Some(30),
        };
        let old = Some(now - 40 * DAY);
        let new = Some(now - DAY);
        assert!(filter.accepts(1000, old, now));
        assert!(!filter.accepts(999, old, now), "old but small");
        assert!(!filter.accepts(5000, new, now), "big but new");
        assert!(!filter.accepts(10, new, now));
        assert!(Filter::default().is_empty());
        assert!(Filter::default().accepts(0, None, now));
    }

    #[test]
    fn finds_matching_files_below_folders() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let now = SystemTime::now();
        let old = now - 100 * DAY;
        make_file(&root.join("a/big-old.iso"), 2000, old);
        make_file(&root.join("a/deep/er/big-old.zip"), 5000, old);
        make_file(&root.join("a/big-new.iso"), 2000, now);
        make_file(&root.join("a/small-old.txt"), 10, old);
        make_file(&root.join("single.bin"), 3000, old);
        make_file(&root.join("single-small.bin"), 3, old);

        let filter = Filter {
            min_size: Some(1000),
            older_than_days: Some(30),
        };
        let found = filter.files(
            &[
                root.join("a"),
                root.join("single.bin"),
                root.join("single-small.bin"),
                root.join("missing"),
                root.join("a/deep"),
            ],
            now,
        );
        assert_eq!(
            found,
            vec![
                root.join("a/big-old.iso"),
                root.join("a/deep/er/big-old.zip"),
                root.join("single.bin"),
            ]
        );
    }
}
