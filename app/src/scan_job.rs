//! The scan behind the scan page: load the rules, resolve them on this
//! machine, measure every matched path and build the findings.
//!
//! Only the paths the rules matched are measured, not the whole drive. That
//! is what the results page needs, it is much faster than walking all of
//! C:, and it lets the scan page show a real progress bar and the space
//! found so far.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use diskmate_rules::{Action, Estimate, Resolved, Risk, SystemEnvironment, Usage};
use diskmate_scan::{scan, CancelToken, ScanError, ScanOptions};

use crate::component_store;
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
}

/// Runs a scan. Blocks; call it on a worker thread. Returns `None` when
/// cancelled.
pub fn run(
    exclude_dirs: &[PathBuf],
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

    let sizes = measure(&paths, exclude_dirs, cancel, &mut on_update)?;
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
    Some(Outcome {
        findings,
        resolved: Arc::new(resolved),
        rule_errors,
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

fn measure(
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
        let usage = match measure_one(path, exclude_dirs, cancel, |current| {
            on_update(Update::Measuring {
                fraction,
                found,
                found_by_category: by_category,
                category,
                current: current.to_path_buf(),
            })
        }) {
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
fn key(path: &Path) -> String {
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
