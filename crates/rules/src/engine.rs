//! Resolving rules on this machine and matching them with scan results.

use std::path::{Component, Path, PathBuf};

use crate::detect::{command_exists, Environment};
use crate::model::{Action, Detect, Estimate, Risk, Rule, RuleSet};
use crate::pattern::PathPattern;

/// Space used by a path, as reported by the scanner.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Usage {
    /// Sum of file sizes.
    pub logical: u64,
    /// Space actually taken on disk (clusters, compression, sparse files).
    pub allocated: u64,
}

impl std::ops::AddAssign for Usage {
    fn add_assign(&mut self, other: Self) {
        self.logical = self.logical.saturating_add(other.logical);
        self.allocated = self.allocated.saturating_add(other.allocated);
    }
}

/// Looks up the size of a path (file or directory, including everything
/// below it) in the scan results. Returns `None` when the path was not
/// scanned.
pub trait SizeIndex {
    fn usage(&self, path: &Path) -> Option<Usage>;
}

impl<F: Fn(&Path) -> Option<Usage>> SizeIndex for F {
    fn usage(&self, path: &Path) -> Option<Usage> {
        self(path)
    }
}

/// A rule whose detection conditions hold, with the paths it matched on
/// this machine.
#[derive(Debug, Clone)]
pub struct ResolvedRule {
    pub rule: Rule,
    /// Existing paths, sorted, without duplicates and without paths that
    /// sit inside another path of the same rule. For a rule with a file
    /// filter, the files below those paths that pass the filter.
    pub paths: Vec<PathBuf>,
}

/// The result of [`RuleSet::resolve`].
#[derive(Debug, Clone, Default)]
pub struct Resolved {
    rules: Vec<ResolvedRule>,
    /// Paths of every forbidden rule, with the rule id. Collected even when
    /// a forbidden rule's detection conditions fail: protection never
    /// depends on detection.
    forbidden: Vec<(Vec<String>, String)>,
}

/// One matched path of a rule.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PathMatch {
    pub path: PathBuf,
    /// Size from the scan, `None` if the path was not scanned.
    pub usage: Option<Usage>,
    /// Id of the forbidden rule that protects this path. A blocked path is
    /// shown but no action may touch it.
    pub blocked_by: Option<String>,
}

/// A rule matched against scan results.
#[derive(Debug, Clone)]
pub struct RuleMatch<'a> {
    pub rule: &'a Rule,
    pub paths: Vec<PathMatch>,
    /// Size of all matched paths.
    pub total: Usage,
    /// Size that the rule's action can free: paths that are not blocked,
    /// for rules that have an action and are not forbidden. `None` when the
    /// sizes cannot tell, i.e. the rule's [`Estimate`] is not
    /// [`Estimate::Size`] (virtual disks, the component store).
    pub reclaimable: Option<Usage>,
}

impl RuleMatch<'_> {
    /// Whether any action may run for this rule.
    pub fn actionable(&self) -> bool {
        self.rule.risk != Risk::Forbidden
            && self.rule.action != Action::None
            && self.paths.iter().any(|p| p.blocked_by.is_none())
    }
}

impl RuleSet {
    /// Expands every rule's paths on this machine and checks detection
    /// conditions. Rules whose conditions fail are left out.
    pub fn resolve(&self, env: &dyn Environment) -> Resolved {
        let mut resolved = Resolved::default();
        for rule in self.rules() {
            let mut paths = resolve_paths(&rule.paths, env);
            if rule.risk == Risk::Forbidden {
                for path in &paths {
                    resolved.forbidden.push((path_key(path), rule.id.clone()));
                }
            }
            if detect_holds(&rule.detect, env) {
                if !rule.filter.is_empty() {
                    paths = rule.filter.files(&paths, env.now());
                }
                resolved.rules.push(ResolvedRule {
                    rule: rule.clone(),
                    paths,
                });
            }
        }
        resolved
    }
}

impl Resolved {
    /// Rules to show, in load order.
    pub fn rules(&self) -> &[ResolvedRule] {
        &self.rules
    }

    /// Id of the forbidden rule that protects `path`, if any. A path is
    /// protected when it is a forbidden path, lies inside one, or contains
    /// one (acting on it would touch the forbidden path). Comparison
    /// ignores case and `/` versus `\`.
    pub fn forbidden_by(&self, path: &Path) -> Option<&str> {
        let key = path_key(path);
        self.forbidden
            .iter()
            .find(|(forbidden, _)| key.starts_with(forbidden) || forbidden.starts_with(&key))
            .map(|(_, id)| id.as_str())
    }

    /// Looks up the size of every matched path and works out how much each
    /// rule can free.
    pub fn evaluate(&self, sizes: &dyn SizeIndex) -> Vec<RuleMatch<'_>> {
        self.rules
            .iter()
            .map(|resolved| {
                let rule = &resolved.rule;
                let mut total = Usage::default();
                let mut reclaimable = Usage::default();
                let paths = resolved
                    .paths
                    .iter()
                    .map(|path| {
                        let usage = sizes.usage(path);
                        let blocked_by = if rule.risk == Risk::Forbidden {
                            Some(rule.id.clone())
                        } else {
                            self.forbidden_by(path).map(str::to_string)
                        };
                        if let Some(usage) = usage {
                            total += usage;
                            if blocked_by.is_none() && rule.action != Action::None {
                                reclaimable += usage;
                            }
                        }
                        PathMatch {
                            path: path.clone(),
                            usage,
                            blocked_by,
                        }
                    })
                    .collect();
                RuleMatch {
                    rule,
                    paths,
                    total,
                    reclaimable: (rule.estimate == Estimate::Size).then_some(reclaimable),
                }
            })
            .collect()
    }
}

fn detect_holds(detect: &Detect, env: &dyn Environment) -> bool {
    detect.paths.iter().all(|p| !p.resolve(env).is_empty())
        && detect.commands.iter().all(|c| command_exists(c, env))
        && detect.registry.iter().all(|k| env.registry_key_exists(k))
}

/// Expands all patterns, then drops duplicates and paths nested inside
/// another matched path so that nothing is counted twice.
fn resolve_paths(patterns: &[PathPattern], env: &dyn Environment) -> Vec<PathBuf> {
    let mut paths: Vec<(Vec<String>, PathBuf)> = patterns
        .iter()
        .flat_map(|p| p.resolve(env))
        .map(|p| (path_key(&p), p))
        .collect();
    paths.sort_by(|a, b| a.0.cmp(&b.0));
    let mut kept: Vec<(Vec<String>, PathBuf)> = Vec::new();
    for (key, path) in paths {
        // Sorted order puts a parent right before its descendants.
        if kept.last().is_some_and(|(last, _)| key.starts_with(last)) {
            continue;
        }
        kept.push((key, path));
    }
    kept.into_iter().map(|(_, path)| path).collect()
}

/// Path split into lower-case components, for case-insensitive comparison
/// that ignores the kind of separator.
fn path_key(path: &Path) -> Vec<String> {
    path.components()
        .filter(|c| !matches!(c, Component::CurDir))
        .map(|c| c.as_os_str().to_string_lossy().to_lowercase())
        .collect()
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;
    use crate::detect::tests::FakeEnv;
    use crate::load::parse_rule;

    fn rule(id: &str, risk: &str, action: &str, paths: &[&str], detect: &str) -> Rule {
        let paths: Vec<String> = paths.iter().map(|p| format!("{p:?}")).collect();
        let text = format!(
            r#"
[rule]
id = "{id}"
group = "test"
risk = "{risk}"
{action}
paths = [{paths}]
{detect}
[rule.name]
zh = "名"
en = "name"
[rule.explain]
zh = "说明"
en = "explain"
"#,
            paths = paths.join(", "),
        );
        parse_rule(&text, id).unwrap()
    }

    const DELETE: &str = r#"action = { type = "delete" }"#;

    /// A temporary tree and an environment with `%ROOT%` pointing at it.
    fn tree(dirs: &[&str]) -> (tempfile::TempDir, FakeEnv) {
        let dir = tempfile::tempdir().unwrap();
        for d in dirs {
            std::fs::create_dir_all(dir.path().join(d)).unwrap();
        }
        let env = FakeEnv::new().var("ROOT", dir.path().to_str().unwrap());
        (dir, env)
    }

    fn ids(resolved: &Resolved) -> Vec<&str> {
        resolved
            .rules()
            .iter()
            .map(|r| r.rule.id.as_str())
            .collect()
    }

    #[test]
    fn detection_conditions_decide_which_rules_show() {
        let (dir, env) = tree(&["npm-cache", "bin"]);
        std::fs::write(dir.path().join("bin/npm.exe"), b"").unwrap();
        let env = env
            .var("PATH", dir.path().join("bin").to_str().unwrap())
            .var("PATHEXT", ".EXE")
            .key(r"HKCU\Software\Docker");

        let set = RuleSet::new(vec![
            rule("always", "safe", DELETE, &["%ROOT%/npm-cache"], ""),
            rule("has-npm", "safe", DELETE, &["%ROOT%/npm-cache"], r#"detect = { command = "npm" }"#),
            rule("has-pip", "safe", DELETE, &["%ROOT%/npm-cache"], r#"detect = { command = "pip" }"#),
            rule("has-path", "safe", DELETE, &["%ROOT%/npm-cache"], r#"detect = { path = "%ROOT%/b*" }"#),
            rule("no-path", "safe", DELETE, &["%ROOT%/npm-cache"], r#"detect = { path = "%ROOT%/nope" }"#),
            rule("has-key", "safe", DELETE, &["%ROOT%/npm-cache"], r#"detect = { registry = 'HKCU\Software\Docker' }"#),
            rule("no-key", "safe", DELETE, &["%ROOT%/npm-cache"], r#"detect = { registry = 'HKCU\Software\Nope' }"#),
            rule("all-hold", "safe", DELETE, &["%ROOT%/npm-cache"], r#"detect = { command = "npm", path = "%ROOT%/bin", registry = 'HKCU\Software\Docker' }"#),
            rule("one-fails", "safe", DELETE, &["%ROOT%/npm-cache"], r#"detect = { command = ["npm", "pip"] }"#),
            rule("no-var", "safe", DELETE, &["%ROOT%/npm-cache"], r#"detect = { path = "%UNSET%/x" }"#),
        ])
        .unwrap();

        let resolved = set.resolve(&env);
        assert_eq!(
            ids(&resolved),
            vec!["always", "has-npm", "has-path", "has-key", "all-hold"]
        );
    }

    #[test]
    fn rules_with_no_existing_path_still_resolve_with_no_paths() {
        let (_dir, env) = tree(&[]);
        let set = RuleSet::new(vec![rule("gone", "safe", DELETE, &["%ROOT%/gone"], "")]).unwrap();
        let resolved = set.resolve(&env);
        assert_eq!(ids(&resolved), vec!["gone"]);
        assert!(resolved.rules()[0].paths.is_empty());
    }

    #[test]
    fn nested_and_duplicate_paths_are_counted_once() {
        let (dir, env) = tree(&["cache/a", "cache/b"]);
        let set = RuleSet::new(vec![rule(
            "cache",
            "safe",
            DELETE,
            &[
                "%ROOT%/cache/*",
                "%ROOT%/cache",
                "%ROOT%/CACHE/a",
                "%ROOT%/cache",
            ],
            "",
        )])
        .unwrap();
        let resolved = set.resolve(&env);
        assert_eq!(resolved.rules()[0].paths, vec![dir.path().join("cache")]);
    }

    #[test]
    fn forbidden_paths_take_priority() {
        let (dir, env) = tree(&["Windows/System32/drivers", "Windows/Temp", "Users/me/Temp"]);
        let root = dir.path();
        let set = RuleSet::new(vec![
            rule(
                "inside",
                "safe",
                DELETE,
                &["%ROOT%/Windows/System32/drivers"],
                "",
            ),
            rule("contains", "confirm", DELETE, &["%ROOT%/Windows"], ""),
            rule(
                "sibling",
                "safe",
                DELETE,
                &["%ROOT%/Windows/Temp", "%ROOT%/Users/me/Temp"],
                "",
            ),
            rule("wild", "safe", DELETE, &["%ROOT%/Windows/*"], ""),
            // Detection fails, but the forbidden paths must still be protected.
            rule(
                "system32",
                "forbidden",
                "",
                &["%ROOT%/Windows/System32"],
                r#"detect = { command = "nope" }"#,
            ),
            rule("program-files", "forbidden", "", &["%ROOT%/Users/me"], ""),
        ])
        .unwrap();
        let resolved = set.resolve(&env);
        assert_eq!(
            ids(&resolved),
            vec!["inside", "contains", "sibling", "wild", "program-files"]
        );

        let sizes = |p: &Path| {
            Some(Usage {
                logical: 10 * p.components().count() as u64,
                allocated: 100,
            })
        };
        let matches = resolved.evaluate(&sizes);
        let by_id: HashMap<_, _> = matches.iter().map(|m| (m.rule.id.as_str(), m)).collect();

        let inside = by_id["inside"];
        assert_eq!(inside.paths[0].blocked_by.as_deref(), Some("system32"));
        assert_eq!(inside.total.allocated, 100);
        assert_eq!(inside.reclaimable, Some(Usage::default()));
        assert!(!inside.actionable());

        let contains = by_id["contains"];
        assert_eq!(contains.paths[0].blocked_by.as_deref(), Some("system32"));
        assert!(!contains.actionable());

        // Windows/Temp is fine; Users/me/Temp lies inside a forbidden path.
        let sibling = by_id["sibling"];
        assert_eq!(sibling.paths[0].path, root.join("Users/me/Temp"));
        assert_eq!(
            sibling.paths[0].blocked_by.as_deref(),
            Some("program-files")
        );
        assert_eq!(sibling.paths[1].path, root.join("Windows/Temp"));
        assert_eq!(sibling.paths[1].blocked_by, None);
        assert_eq!(sibling.total.allocated, 200);
        assert_eq!(sibling.reclaimable.unwrap().allocated, 100);
        assert!(sibling.actionable());

        // Wildcards: only the System32 match is blocked.
        let wild = by_id["wild"];
        let blocked: Vec<_> = wild
            .paths
            .iter()
            .map(|p| {
                (
                    p.path.file_name().unwrap().to_str().unwrap(),
                    p.blocked_by.is_some(),
                )
            })
            .collect();
        assert_eq!(blocked, vec![("System32", true), ("Temp", false)]);

        // The forbidden rule itself shows its size but frees nothing.
        let pf = by_id["program-files"];
        assert_eq!(pf.paths[0].blocked_by.as_deref(), Some("program-files"));
        assert_eq!(pf.total.allocated, 100);
        assert_eq!(pf.reclaimable, Some(Usage::default()));
        assert!(!pf.actionable());
    }

    #[test]
    fn forbidden_check_ignores_case_and_separators() {
        let (dir, env) = tree(&["Windows/System32"]);
        let set = RuleSet::new(vec![rule(
            "system32",
            "forbidden",
            "",
            &["%ROOT%/Windows/System32"],
            "",
        )])
        .unwrap();
        let resolved = set.resolve(&env);
        let root = dir.path().to_str().unwrap().to_uppercase();
        let sep = std::path::MAIN_SEPARATOR;
        let odd = PathBuf::from(format!("{root}{sep}WINDOWS{sep}system32{sep}x.dll"));
        // Upper-casing the temp dir only changes case, which is ignored.
        assert_eq!(resolved.forbidden_by(&odd), Some("system32"));
        assert_eq!(
            resolved.forbidden_by(&dir.path().join("Windows")),
            Some("system32")
        );
        assert_eq!(resolved.forbidden_by(&dir.path().join("Windowsx")), None);
        assert_eq!(
            resolved.forbidden_by(&dir.path().join("Program Files")),
            None
        );
    }

    #[test]
    fn reclaimable_space_follows_the_action_and_scan_results() {
        let (dir, env) = tree(&["a", "b", "c"]);
        let set = RuleSet::new(vec![
            rule("cleanable", "safe", DELETE, &["%ROOT%/*"], ""),
            rule("guide-only", "confirm", "", &["%ROOT%/a"], ""),
            rule(
                "command",
                "safe",
                r#"action = { type = "command", run = "x" }"#,
                &["%ROOT%/b"],
                "",
            ),
        ])
        .unwrap();
        let resolved = set.resolve(&env);
        let not_scanned = dir.path().join("c");
        let sizes = move |p: &Path| {
            (p != not_scanned).then_some(Usage {
                logical: 1_000,
                allocated: 4_096,
            })
        };
        let matches = resolved.evaluate(&sizes);

        let cleanable = &matches[0];
        assert_eq!(cleanable.paths.len(), 3);
        assert_eq!(cleanable.paths[2].usage, None);
        assert_eq!(
            cleanable.total,
            Usage {
                logical: 2_000,
                allocated: 8_192
            }
        );
        assert_eq!(cleanable.reclaimable, Some(cleanable.total));

        let guide = &matches[1];
        assert_eq!(guide.total.allocated, 4_096);
        assert_eq!(guide.reclaimable, Some(Usage::default()));
        assert!(!guide.actionable());

        let command = &matches[2];
        assert_eq!(command.reclaimable.unwrap().allocated, 4_096);
        assert!(command.actionable());
    }

    #[test]
    fn usage_and_reclaimable_space_are_separate_for_estimated_rules() {
        let (_dir, env) = tree(&["vdisk", "winsxs"]);
        let set = RuleSet::new(vec![
            rule(
                "vdisk",
                "confirm",
                r#"action = { type = "compact-vdisk" }"#,
                &["%ROOT%/vdisk"],
                r#"estimate = "after-action""#,
            ),
            rule(
                "winsxs",
                "confirm",
                r#"action = { type = "command", run = "x" }"#,
                &["%ROOT%/winsxs"],
                r#"estimate = "component-store""#,
            ),
        ])
        .unwrap();
        let resolved = set.resolve(&env);
        let sizes = |_: &Path| {
            Some(Usage {
                logical: 7,
                allocated: 8,
            })
        };
        for m in resolved.evaluate(&sizes) {
            // The usage is shown, but nothing can be said about what the
            // action frees.
            assert_eq!(m.total.allocated, 8, "{}", m.rule.id);
            assert_eq!(m.reclaimable, None, "{}", m.rule.id);
            assert!(m.actionable());
        }
    }

    #[test]
    fn file_filters_keep_only_matching_files() {
        use std::time::{Duration, SystemTime};

        use crate::filter::tests::make_file;

        let (dir, env) = tree(&["Windows/System32"]);
        let root = dir.path();
        let now = SystemTime::now();
        let env = env.now(now);
        let old = now - Duration::from_secs(60 * 24 * 60 * 60);
        make_file(&root.join("Downloads/old-big.iso"), 3000, old);
        make_file(&root.join("Downloads/sub/old-big.zip"), 2000, old);
        make_file(&root.join("Downloads/new-big.iso"), 3000, now);
        make_file(&root.join("Downloads/old-small.txt"), 10, old);
        make_file(&root.join("Windows/System32/old-big.dll"), 3000, old);

        let filtered = |id: &str, path: &str| {
            let mut r = rule(id, "confirm", DELETE, &[path], "");
            r.filter.min_size = Some(1000);
            r.filter.older_than_days = Some(30);
            r
        };
        let set = RuleSet::new(vec![
            filtered("downloads", "%ROOT%/Downloads"),
            filtered("windows", "%ROOT%/Windows"),
            rule(
                "system32",
                "forbidden",
                "",
                &["%ROOT%/Windows/System32"],
                "",
            ),
        ])
        .unwrap();
        let resolved = set.resolve(&env);
        assert_eq!(
            resolved.rules()[0].paths,
            vec![
                root.join("Downloads/old-big.iso"),
                root.join("Downloads/sub/old-big.zip"),
            ]
        );

        let sizes = |p: &Path| {
            let len = std::fs::metadata(p).ok()?.len();
            Some(Usage {
                logical: len,
                allocated: len,
            })
        };
        let matches = resolved.evaluate(&sizes);
        assert_eq!(matches[0].reclaimable.unwrap().logical, 5000);
        // A file inside a forbidden path is listed but blocked.
        let windows = &matches[1];
        assert_eq!(windows.paths.len(), 1);
        assert_eq!(windows.paths[0].blocked_by.as_deref(), Some("system32"));
        assert_eq!(windows.reclaimable, Some(Usage::default()));
    }

    #[test]
    fn usage_addition_saturates() {
        let mut usage = Usage {
            logical: u64::MAX,
            allocated: 1,
        };
        usage += Usage {
            logical: 1,
            allocated: 1,
        };
        assert_eq!(usage.logical, u64::MAX);
        assert_eq!(usage.allocated, 2);
    }
}
