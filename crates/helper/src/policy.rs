//! What the helper is allowed to do: the whitelist.
//!
//! A [`Request::Run`](crate::Request::Run) names a rule and paths, nothing
//! else. It is allowed only when
//!
//! 1. the rule is in the helper's own copy of the rules (compiled into
//!    `diskmate-helper.exe`, never read from the request or from disk),
//! 2. the rule is marked `admin = true` and its action is `delete`,
//!    `command` or `compact-vdisk` (never `migrate`, never a forbidden rule),
//! 3. every path is one of the paths the rule matches on this machine, as
//!    the helper resolves it itself, and
//! 4. no path is protected by a forbidden rule.
//!
//! What runs is the rule's own action: a command rule runs the command
//! line from the helper's rule file, never one from the request.

use std::collections::HashSet;
use std::path::{Component, Path, PathBuf};

use diskmate_rules::{Action, Environment, Resolved, Risk, Rule, RuleSet};

/// Most paths one request may name.
pub const MAX_PATHS: usize = 10_000;

/// Why a request was refused. Nothing was touched.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Refusal {
    #[error("unknown rule `{0}`")]
    UnknownRule(String),
    #[error("rule `{0}` is not one the helper may run (it does not need administrator rights)")]
    NotAdmin(String),
    #[error("rule `{0}` has no action the helper may run")]
    ActionNotAllowed(String),
    #[error("rule `{0}` does not apply on this machine")]
    NotDetected(String),
    #[error("no paths given")]
    NoPaths,
    #[error("too many paths ({0})")]
    TooManyPaths(usize),
    #[error("{} is not a path rule `{rule}` matches", .path.display())]
    OutOfRange { rule: String, path: PathBuf },
    #[error("{} is protected by forbidden rule `{by}`", .path.display())]
    Forbidden { path: PathBuf, by: String },
}

/// A request that passed every check.
#[derive(Debug, Clone)]
pub struct Approved {
    /// The helper's copy of the rule.
    pub rule: Rule,
    /// The requested paths, each once, in request order.
    pub paths: Vec<PathBuf>,
    /// The forbidden rules (and the approved rule), resolved on this
    /// machine; the guard every action checks again right before touching
    /// a path.
    pub guard: Resolved,
}

/// The rules the helper knows.
#[derive(Debug, Clone)]
pub struct Policy {
    rules: RuleSet,
}

impl Policy {
    /// A policy over `rules`, normally [`diskmate_rules::bundled_rules`].
    pub fn new(rules: RuleSet) -> Self {
        Policy { rules }
    }

    /// The rules shipped with diskmate.
    pub fn bundled() -> Self {
        Policy::new(diskmate_rules::bundled_rules().0)
    }

    /// Checks a run request. `env` is the helper's environment, used to
    /// resolve the rule's paths.
    pub fn approve(
        &self,
        rule_id: &str,
        paths: &[PathBuf],
        env: &dyn Environment,
    ) -> Result<Approved, Refusal> {
        let rule = self
            .rules
            .get(rule_id)
            .ok_or_else(|| Refusal::UnknownRule(rule_id.to_string()))?;
        if !rule.admin {
            return Err(Refusal::NotAdmin(rule.id.clone()));
        }
        let runnable = matches!(
            rule.action,
            Action::Delete | Action::Command { .. } | Action::CompactVdisk
        );
        if rule.risk == Risk::Forbidden || !runnable {
            return Err(Refusal::ActionNotAllowed(rule.id.clone()));
        }
        if paths.is_empty() {
            return Err(Refusal::NoPaths);
        }
        if paths.len() > MAX_PATHS {
            return Err(Refusal::TooManyPaths(paths.len()));
        }

        // Only this rule and the forbidden ones: resolving every rule would
        // walk folders (file filters, `**`) that have nothing to do with the
        // request.
        let mut subset = vec![rule.clone()];
        subset.extend(
            self.rules
                .rules()
                .iter()
                .filter(|r| r.risk == Risk::Forbidden && r.id != rule.id)
                .cloned(),
        );
        let subset = RuleSet::new(subset).expect("ids are unique in the full set");
        let guard = subset.resolve(env);
        let resolved = guard
            .rules()
            .iter()
            .find(|r| r.rule.id == rule.id)
            .ok_or_else(|| Refusal::NotDetected(rule.id.clone()))?;
        let matched: HashSet<Vec<String>> = resolved.paths.iter().map(|p| key(p)).collect();

        let mut seen = HashSet::new();
        let mut approved = Vec::new();
        for path in paths {
            let k = key(path);
            if !path.is_absolute() || !matched.contains(&k) {
                return Err(Refusal::OutOfRange {
                    rule: rule.id.clone(),
                    path: path.clone(),
                });
            }
            if let Some(by) = guard.forbidden_by(path) {
                return Err(Refusal::Forbidden {
                    path: path.clone(),
                    by: by.to_string(),
                });
            }
            if seen.insert(k) {
                approved.push(path.clone());
            }
        }
        Ok(Approved {
            rule: rule.clone(),
            paths: approved,
            guard,
        })
    }
}

/// Path split into lower-case components, so that case and `/` versus `\`
/// do not matter. `.` is dropped; `..` is kept, so it never matches a
/// resolved path.
fn key(path: &Path) -> Vec<String> {
    path.components()
        .filter(|c| !matches!(c, Component::CurDir))
        .map(|c| c.as_os_str().to_string_lossy().to_lowercase())
        .collect()
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::fs;

    use diskmate_rules::{parse_rule, RegistryKey};

    use super::*;

    struct Env(HashMap<&'static str, String>);

    impl Environment for Env {
        fn var(&self, name: &str) -> Option<String> {
            self.0.get(name).cloned()
        }

        fn registry_key_exists(&self, _key: &RegistryKey) -> bool {
            false
        }
    }

    fn rule(id: &str, risk: &str, extra: &str, paths: &[&str]) -> Rule {
        let paths: Vec<String> = paths.iter().map(|p| format!("{p:?}")).collect();
        let text = format!(
            r#"
[rule]
id = "{id}"
group = "system"
risk = "{risk}"
{extra}
paths = [{paths}]

[rule.name]
zh = "名"
en = "name"

[rule.explain]
zh = "说明"
en = "explain"
"#,
            paths = paths.join(", ")
        );
        parse_rule(&text, id).unwrap()
    }

    /// A fake system: `%ROOT%/Windows/Temp/{a,b}` (admin, delete),
    /// `%ROOT%/Windows/Temp/keep` (forbidden), `%ROOT%/Users/me/cache/x`
    /// (delete, not admin), `%ROOT%/hiberfil.sys` (admin, command),
    /// `%ROOT%/Users/me/chat` (admin flag impossible on migrate, so a plain
    /// migrate rule).
    struct Fixture {
        dir: tempfile::TempDir,
        policy: Policy,
        env: Env,
    }

    impl Fixture {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path();
            for d in [
                "Windows/Temp/a",
                "Windows/Temp/b",
                "Windows/Temp/keep",
                "Windows/System32",
                "Users/me/cache/x",
                "Users/me/chat",
            ] {
                fs::create_dir_all(root.join(d)).unwrap();
            }
            fs::write(root.join("hiberfil.sys"), b"x").unwrap();
            let rules = RuleSet::new(vec![
                rule(
                    "windows-temp",
                    "safe",
                    "action = { type = \"delete\" }\nadmin = true\ndelete = \"permanent\"",
                    &["%ROOT%/Windows/Temp/*"],
                ),
                rule(
                    "user-cache",
                    "safe",
                    "action = { type = \"delete\" }",
                    &["%ROOT%/Users/me/cache/*"],
                ),
                rule(
                    "hibernation-file",
                    "confirm",
                    "action = { type = \"command\", run = \"powercfg /hibernate off\" }\nadmin = true",
                    &["%ROOT%/hiberfil.sys"],
                ),
                rule(
                    "chat",
                    "migrate",
                    "action = { type = \"migrate\" }",
                    &["%ROOT%/Users/me/chat"],
                ),
                rule(
                    "forbidden-keep",
                    "forbidden",
                    "",
                    &["%ROOT%/Windows/Temp/keep", "%ROOT%/Windows/System32"],
                ),
            ])
            .unwrap();
            let env = Env(HashMap::from([(
                "ROOT",
                root.to_string_lossy().into_owned(),
            )]));
            Fixture {
                dir,
                policy: Policy::new(rules),
                env,
            }
        }

        fn path(&self, rel: &str) -> PathBuf {
            self.dir.path().join(rel)
        }

        fn approve(&self, rule: &str, paths: &[PathBuf]) -> Result<Approved, Refusal> {
            self.policy.approve(rule, paths, &self.env)
        }
    }

    #[test]
    fn approves_paths_the_admin_rule_matches() {
        let f = Fixture::new();
        let a = f.path("Windows/Temp/a");
        let b = f.path("Windows/Temp/b");
        let approved = f
            .approve("windows-temp", &[a.clone(), b.clone(), a.clone()])
            .unwrap();
        assert_eq!(approved.rule.id, "windows-temp");
        assert_eq!(approved.paths, vec![a.clone(), b], "duplicates dropped");
        // The guard knows the forbidden paths.
        assert_eq!(
            approved.guard.forbidden_by(&f.path("Windows/Temp/keep")),
            Some("forbidden-keep")
        );

        let cmd = f
            .approve("hibernation-file", &[f.path("hiberfil.sys")])
            .unwrap();
        assert!(matches!(cmd.rule.action, Action::Command { .. }));
    }

    #[cfg(windows)]
    #[test]
    fn case_and_separators_do_not_matter() {
        let f = Fixture::new();
        let shouted = f
            .path("Windows/Temp/a")
            .to_string_lossy()
            .to_uppercase()
            .replace('/', "\\");
        assert!(f.approve("windows-temp", &[PathBuf::from(shouted)]).is_ok());
    }

    #[test]
    fn whitelist_refuses_rules_that_are_unknown_or_not_admin() {
        let f = Fixture::new();
        assert_eq!(
            f.approve("no-such-rule", &[f.path("Windows/Temp/a")])
                .unwrap_err(),
            Refusal::UnknownRule("no-such-rule".into())
        );
        // A real rule and a real path, but the rule does not need
        // administrator rights.
        assert_eq!(
            f.approve("user-cache", &[f.path("Users/me/cache/x")])
                .unwrap_err(),
            Refusal::NotAdmin("user-cache".into())
        );
        assert_eq!(
            f.approve("chat", &[f.path("Users/me/chat")]).unwrap_err(),
            Refusal::NotAdmin("chat".into())
        );
        assert_eq!(
            f.approve("forbidden-keep", &[f.path("Windows/Temp/keep")])
                .unwrap_err(),
            Refusal::NotAdmin("forbidden-keep".into())
        );
    }

    #[test]
    fn whitelist_refuses_empty_and_oversized_requests() {
        let f = Fixture::new();
        assert_eq!(
            f.approve("windows-temp", &[]).unwrap_err(),
            Refusal::NoPaths
        );
        let many = vec![f.path("Windows/Temp/a"); MAX_PATHS + 1];
        assert_eq!(
            f.approve("windows-temp", &many).unwrap_err(),
            Refusal::TooManyPaths(MAX_PATHS + 1)
        );
    }

    #[test]
    fn paths_outside_the_rule_are_refused() {
        let f = Fixture::new();
        let outside = [
            // Another rule's path.
            f.path("Users/me/cache/x"),
            // The rule's folder itself, not a match of `Temp/*`.
            f.path("Windows/Temp"),
            // Below a match: the rule acts on whole matches only.
            f.path("Windows/Temp/a/inner"),
            // Climbing out of a match.
            f.path("Windows/Temp/a/../../System32"),
            // Does not exist, so it is no match either.
            f.path("Windows/Temp/c"),
            // Relative.
            PathBuf::from("Windows/Temp/a"),
        ];
        for path in outside {
            assert!(
                matches!(
                    f.approve("windows-temp", &[f.path("Windows/Temp/b"), path.clone()]),
                    Err(Refusal::OutOfRange { .. })
                ),
                "{}",
                path.display()
            );
        }
    }

    #[test]
    fn forbidden_paths_are_refused_even_when_the_rule_matches_them() {
        let f = Fixture::new();
        // `Temp/*` matches `Temp/keep`, but a forbidden rule protects it.
        let err = f
            .approve(
                "windows-temp",
                &[f.path("Windows/Temp/a"), f.path("Windows/Temp/keep")],
            )
            .unwrap_err();
        assert_eq!(
            err,
            Refusal::Forbidden {
                path: f.path("Windows/Temp/keep"),
                by: "forbidden-keep".into(),
            }
        );
    }

    #[test]
    fn nothing_matches_when_the_rule_variables_are_unset() {
        let f = Fixture::new();
        let env = Env(HashMap::new());
        assert!(matches!(
            f.policy
                .approve("windows-temp", &[f.path("Windows/Temp/a")], &env),
            Err(Refusal::OutOfRange { .. })
        ));
    }

    #[test]
    fn bundled_policy_knows_the_admin_rules() {
        let policy = Policy::bundled();
        assert!(policy.rules.get("windows-temp").is_some_and(|r| r.admin));
        assert!(policy.rules.get("user-temp").is_some_and(|r| !r.admin));
    }
}
