//! Reading rule files.

use std::path::{Path, PathBuf};

use serde::Deserialize;

use crate::detect::RegistryKey;
use crate::error::RuleError;
use crate::filter::{parse_size, Filter};
use crate::model::{
    Action, Deletion, Detect, Estimate, LocalizedText, Recover, Risk, Rule, RuleSet, Verdict,
};
use crate::pattern::PathPattern;

/// Result of loading a directory: the rules that loaded fine, and a list of
/// problems with the others.
#[derive(Debug, Default)]
pub struct LoadReport {
    pub rules: RuleSet,
    pub errors: Vec<RuleError>,
}

/// Loads every `*.toml` file under `dir` (including subdirectories), in
/// path order. A broken file is reported in [`LoadReport::errors`] and
/// skipped; the others still load. A rule whose id is already taken is
/// skipped as well.
pub fn load_dir(dir: &Path) -> LoadReport {
    let mut report = LoadReport::default();
    let mut files = Vec::new();
    collect_toml_files(dir, &mut files, &mut report.errors);
    files.sort();
    for file in files {
        match load_file(&file).and_then(|rule| report.rules.insert(rule)) {
            Ok(()) => {}
            Err(err) => report.errors.push(err),
        }
    }
    report
}

fn collect_toml_files(dir: &Path, files: &mut Vec<PathBuf>, errors: &mut Vec<RuleError>) {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(source) => {
            errors.push(RuleError::Io {
                path: dir.to_path_buf(),
                source,
            });
            return;
        }
    };
    for entry in entries {
        let entry = match entry {
            Ok(entry) => entry,
            Err(source) => {
                errors.push(RuleError::Io {
                    path: dir.to_path_buf(),
                    source,
                });
                continue;
            }
        };
        let path = entry.path();
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if file_type.is_dir() {
            collect_toml_files(&path, files, errors);
        } else if file_type.is_file()
            && path
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("toml"))
        {
            files.push(path);
        }
    }
}

/// Loads one rule file.
pub fn load_file(path: &Path) -> Result<Rule, RuleError> {
    let text = std::fs::read_to_string(path).map_err(|source| RuleError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    parse_rule(&text, &path.display().to_string())
}

/// Parses and validates the text of one rule file. `origin` names the
/// source in error messages (usually the file path).
pub fn parse_rule(text: &str, origin: &str) -> Result<Rule, RuleError> {
    let raw: RawFile = toml::from_str(text).map_err(|err| RuleError::Parse {
        origin: origin.to_string(),
        message: err.to_string().trim_end().to_string(),
    })?;
    let id = raw.rule.id.clone();
    raw.rule
        .validate(origin)
        .map_err(|message| RuleError::Invalid {
            origin: origin.to_string(),
            id,
            message,
        })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawFile {
    rule: RawRule,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawRule {
    id: String,
    group: String,
    risk: Risk,
    #[serde(default)]
    action: Option<RawAction>,
    paths: Vec<String>,
    #[serde(default)]
    detect: Option<RawDetect>,
    #[serde(default)]
    min_size: Option<String>,
    #[serde(default)]
    older_than_days: Option<u32>,
    #[serde(default)]
    estimate: Option<String>,
    #[serde(default)]
    delete: Option<String>,
    #[serde(default)]
    admin: bool,
    #[serde(default)]
    verdict: Option<Verdict>,
    #[serde(default)]
    recover: Option<Recover>,
    #[serde(default)]
    classify: bool,
    name: LocalizedText,
    explain: LocalizedText,
    #[serde(default)]
    effect: Option<LocalizedText>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawAction {
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    run: Option<String>,
    #[serde(default)]
    timeout_secs: Option<u64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawDetect {
    #[serde(default)]
    path: Option<OneOrMany>,
    #[serde(default)]
    command: Option<OneOrMany>,
    #[serde(default)]
    registry: Option<OneOrMany>,
}

/// A string or a list of strings.
#[derive(Deserialize)]
#[serde(untagged, expecting = "a string or a list of strings")]
enum OneOrMany {
    One(String),
    Many(Vec<String>),
}

fn into_vec(value: Option<OneOrMany>) -> Vec<String> {
    match value {
        None => Vec::new(),
        Some(OneOrMany::One(s)) => vec![s],
        Some(OneOrMany::Many(v)) => v,
    }
}

impl RawRule {
    fn validate(self, origin: &str) -> Result<Rule, String> {
        check_slug("id", &self.id)?;
        check_slug("group", &self.group)?;

        let action = match self.action {
            None => Action::None,
            Some(raw) => raw.validate()?,
        };
        if self.risk == Risk::Forbidden && action != Action::None {
            return Err(
                "a rule with risk = \"forbidden\" must not have an action (omit `action` or use type = \"none\")"
                    .into(),
            );
        }

        if self.paths.is_empty() {
            return Err("`paths` must list at least one path".into());
        }
        let paths = self
            .paths
            .iter()
            .map(|p| PathPattern::parse(p).map_err(|e| format!("`paths`: {e}")))
            .collect::<Result<Vec<_>, _>>()?;

        let detect = match self.detect {
            None => Detect::default(),
            Some(raw) => raw.validate()?,
        };

        let filter = Filter {
            min_size: self
                .min_size
                .as_deref()
                .map(parse_size)
                .transpose()
                .map_err(|e| format!("`min_size`: {e}"))?,
            older_than_days: self.older_than_days,
        };
        if filter.older_than_days == Some(0) {
            return Err("`older_than_days` must be greater than 0".into());
        }
        if !filter.is_empty() {
            if self.risk == Risk::Forbidden {
                return Err(
                    "a rule with risk = \"forbidden\" must not use `min_size` or `older_than_days`: protection never depends on file size or age"
                        .into(),
                );
            }
            if !matches!(action, Action::None | Action::Delete) {
                return Err(
                    "`min_size` and `older_than_days` only work with action type \"delete\" or \"none\", which act on single files"
                        .into(),
                );
            }
        }

        let estimate = match self.estimate.as_deref() {
            None | Some("size") => Estimate::Size,
            Some("after-action") => Estimate::AfterAction,
            Some("component-store") => Estimate::ComponentStore,
            Some(other) => {
                return Err(format!(
                    "`estimate`: unknown value \"{other}\", expected one of size, after-action, component-store"
                ))
            }
        };
        if estimate != Estimate::Size && action == Action::None {
            return Err(
                "`estimate` other than \"size\" needs an action: a rule without one frees nothing"
                    .into(),
            );
        }

        let deletion = match self.delete.as_deref() {
            None | Some("recycle") => Deletion::Recycle,
            Some("permanent") => Deletion::Permanent,
            Some(other) => {
                return Err(format!(
                    "`delete`: unknown value \"{other}\", expected recycle or permanent"
                ))
            }
        };
        if self.delete.is_some() && action != Action::Delete {
            return Err("`delete` only applies to action type \"delete\"".into());
        }

        if self.admin
            && !matches!(
                action,
                Action::Delete | Action::Command { .. } | Action::CompactVdisk
            )
        {
            return Err(
                "`admin` only applies to action type \"delete\", \"command\" or \"compact-vdisk\""
                    .into(),
            );
        }

        for (field, text) in [
            ("name", Some(&self.name)),
            ("explain", Some(&self.explain)),
            ("effect", self.effect.as_ref()),
        ] {
            if text.is_some_and(|t| t.zh.trim().is_empty() || t.en.trim().is_empty()) {
                return Err(format!("`{field}` needs non-empty `zh` and `en` text"));
            }
        }

        if self.risk == Risk::Forbidden
            && (self.verdict.is_some()
                || self.effect.is_some()
                || self.recover.is_some()
                || self.classify)
        {
            return Err(
                "a rule with risk = \"forbidden\" is never cleaned: leave out `verdict`, `effect`, `recover` and `classify`"
                    .into(),
            );
        }
        if let Some(recover) = self.recover {
            let fits = match recover {
                Recover::RecycleBin => action == Action::Delete && deletion == Deletion::Recycle,
                // A deletion to the Recycle Bin may still be for good: a
                // folder too large for the Recycle Bin.
                Recover::None => matches!(action, Action::Delete | Action::Command { .. }),
                Recover::MoveBack => action == Action::Migrate,
                Recover::Unchanged => action == Action::CompactVdisk,
                Recover::ReEnable => matches!(action, Action::Command { .. }),
            };
            if !fits {
                return Err(format!(
                    "`recover` = \"{}\" does not fit the action: recycle-bin needs delete to the Recycle Bin, none delete or command, move-back migrate, unchanged compact-vdisk, re-enable command",
                    recover_name(recover)
                ));
            }
        }
        if self.classify && action != Action::Delete {
            return Err(
                "`classify` only applies to action type \"delete\", which acts on single entries"
                    .into(),
            );
        }

        Ok(Rule {
            id: self.id,
            group: self.group,
            risk: self.risk,
            action,
            paths,
            detect,
            filter,
            estimate,
            deletion,
            admin: self.admin,
            name: self.name,
            explain: self.explain,
            verdict: self.verdict,
            effect: self.effect,
            recover: self.recover,
            classify: self.classify,
            origin: origin.to_string(),
        })
    }
}

fn recover_name(recover: Recover) -> &'static str {
    match recover {
        Recover::RecycleBin => "recycle-bin",
        Recover::None => "none",
        Recover::MoveBack => "move-back",
        Recover::Unchanged => "unchanged",
        Recover::ReEnable => "re-enable",
    }
}

impl RawAction {
    fn validate(self) -> Result<Action, String> {
        let kind = self.kind.as_str();
        if kind != "command" && (self.run.is_some() || self.timeout_secs.is_some()) {
            return Err(format!(
                "`action`: `run` and `timeout_secs` only apply to type = \"command\", not \"{kind}\""
            ));
        }
        match kind {
            "none" => Ok(Action::None),
            "delete" => Ok(Action::Delete),
            "migrate" => Ok(Action::Migrate),
            "compact-vdisk" => Ok(Action::CompactVdisk),
            "command" => {
                let run = self
                    .run
                    .filter(|r| !r.trim().is_empty())
                    .ok_or("`action`: type = \"command\" needs a non-empty `run`")?;
                if self.timeout_secs == Some(0) {
                    return Err("`action`: `timeout_secs` must be greater than 0".into());
                }
                Ok(Action::Command {
                    run,
                    timeout_secs: self.timeout_secs,
                })
            }
            other => Err(format!(
                "`action`: unknown type \"{other}\", expected one of none, delete, command, migrate, compact-vdisk"
            )),
        }
    }
}

impl RawDetect {
    fn validate(self) -> Result<Detect, String> {
        let paths = into_vec(self.path)
            .iter()
            .map(|p| PathPattern::parse(p).map_err(|e| format!("`detect.path`: {e}")))
            .collect::<Result<Vec<_>, _>>()?;

        let commands = into_vec(self.command);
        for command in &commands {
            if command.trim().is_empty() || command.contains(['/', '\\', ' ']) {
                return Err(format!(
                    "`detect.command`: `{command}` must be a bare program name such as `npm`"
                ));
            }
        }

        let registry = into_vec(self.registry)
            .iter()
            .map(|k| RegistryKey::parse(k).map_err(|e| format!("`detect.registry`: {e}")))
            .collect::<Result<Vec<_>, _>>()?;

        Ok(Detect {
            paths,
            commands,
            registry,
        })
    }
}

fn check_slug(field: &str, value: &str) -> Result<(), String> {
    let ok = !value.is_empty()
        && value
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
        && !value.starts_with('-')
        && !value.ends_with('-');
    if ok {
        Ok(())
    } else {
        Err(format!(
            "`{field}` = \"{value}\" may only use lower-case letters, digits and `-`"
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The example from the design (GT-150), verbatim.
    const NPM_CACHE: &str = r#"
[rule]
id = "npm-cache"
group = "dev"
risk = "safe"            # safe / confirm / migrate / forbidden
action = { type = "command", run = "npm cache clean --force" }
paths = ["%LOCALAPPDATA%/npm-cache"]
detect = { command = "npm" }

[rule.name]
zh = "npm 缓存"
en = "npm cache"

[rule.explain]
zh = "npm 下载过的包副本，删除后需要时会重新下载。"
en = "Copies of downloaded npm packages; re-downloaded when needed."
"#;

    fn rule_with(extra: &str) -> String {
        format!(
            r#"
[rule]
id = "x"
group = "dev"
{extra}

[rule.name]
zh = "名"
en = "name"

[rule.explain]
zh = "说明"
en = "explain"
"#
        )
    }

    fn invalid_message(text: &str) -> String {
        match parse_rule(text, "test.toml") {
            Err(RuleError::Invalid { message, .. }) => message,
            other => panic!("expected Invalid, got {other:?}"),
        }
    }

    #[test]
    fn parses_the_design_example() {
        let rule = parse_rule(NPM_CACHE, "npm-cache.toml").unwrap();
        assert_eq!(rule.id, "npm-cache");
        assert_eq!(rule.group, "dev");
        assert_eq!(rule.risk, Risk::Safe);
        assert_eq!(
            rule.action,
            Action::Command {
                run: "npm cache clean --force".into(),
                timeout_secs: None
            }
        );
        assert_eq!(rule.paths[0].as_str(), "%LOCALAPPDATA%/npm-cache");
        assert_eq!(rule.detect.commands, vec!["npm".to_string()]);
        assert_eq!(rule.name.get(crate::Lang::Zh), "npm 缓存");
        assert_eq!(
            rule.explain.get(crate::Lang::En),
            "Copies of downloaded npm packages; re-downloaded when needed."
        );
        assert_eq!(rule.origin, "npm-cache.toml");
    }

    #[test]
    fn parses_all_action_types_and_detect_lists() {
        let text = rule_with(
            r#"risk = "migrate"
action = { type = "migrate" }
paths = ["%APPDATA%/Tencent", 'C:\Data\*']
detect = { path = ["%APPDATA%/Tencent"], command = ["a", "b"], registry = 'HKCU\Software\Tencent' }"#,
        );
        let rule = parse_rule(&text, "t").unwrap();
        assert_eq!(rule.action, Action::Migrate);
        assert_eq!(rule.paths.len(), 2);
        assert_eq!(rule.detect.paths.len(), 1);
        assert_eq!(rule.detect.commands.len(), 2);
        assert_eq!(rule.detect.registry.len(), 1);

        for (ty, expected) in [
            ("none", Action::None),
            ("delete", Action::Delete),
            ("compact-vdisk", Action::CompactVdisk),
        ] {
            let text = rule_with(&format!(
                "risk = \"confirm\"\naction = {{ type = \"{ty}\" }}\npaths = [\"C:/x\"]"
            ));
            assert_eq!(parse_rule(&text, "t").unwrap().action, expected);
        }

        let text = rule_with(
            r#"risk = "safe"
action = { type = "command", run = "pip cache purge", timeout_secs = 60 }
paths = ["C:/x"]"#,
        );
        assert_eq!(
            parse_rule(&text, "t").unwrap().action,
            Action::Command {
                run: "pip cache purge".into(),
                timeout_secs: Some(60)
            }
        );
    }

    #[test]
    fn parses_estimates() {
        for (value, expected) in [
            ("", Estimate::Size),
            ("estimate = \"size\"", Estimate::Size),
            ("estimate = \"after-action\"", Estimate::AfterAction),
            ("estimate = \"component-store\"", Estimate::ComponentStore),
        ] {
            let text = rule_with(&format!(
                "risk = \"confirm\"\naction = {{ type = \"compact-vdisk\" }}\npaths = [\"C:/x\"]\n{value}"
            ));
            assert_eq!(
                parse_rule(&text, "t").unwrap().estimate,
                expected,
                "{value}"
            );
        }
    }

    #[test]
    fn parses_the_deletion() {
        for (value, expected) in [
            ("", Deletion::Recycle),
            ("delete = \"recycle\"", Deletion::Recycle),
            ("delete = \"permanent\"", Deletion::Permanent),
        ] {
            let text = rule_with(&format!(
                "risk = \"safe\"
action = {{ type = \"delete\" }}
paths = [\"C:/x\"]
{value}"
            ));
            assert_eq!(
                parse_rule(&text, "t").unwrap().deletion,
                expected,
                "{value}"
            );
        }
        // Rules without a delete action default to recycle as well.
        let plain = parse_rule(
            &rule_with(
                "risk = \"safe\"
paths = [\"C:/x\"]",
            ),
            "t",
        )
        .unwrap();
        assert_eq!(plain.deletion, Deletion::Recycle);
    }

    #[test]
    fn parses_the_admin_flag() {
        for (action, value, expected) in [
            ("{ type = \"delete\" }", "", false),
            ("{ type = \"delete\" }", "admin = true", true),
            ("{ type = \"command\", run = \"x\" }", "admin = true", true),
            ("{ type = \"compact-vdisk\" }", "admin = true", true),
        ] {
            let text = rule_with(&format!(
                "risk = \"confirm\"
action = {action}
paths = [\"C:/x\"]
{value}"
            ));
            assert_eq!(
                parse_rule(&text, "t").unwrap().admin,
                expected,
                "{action} {value}"
            );
        }
        // Nothing to run, or a migration (which never needs it): refused.
        for action in ["", "action = { type = \"migrate\" }"] {
            let text = rule_with(&format!(
                "risk = \"migrate\"
{action}
paths = [\"C:/x\"]
admin = true"
            ));
            assert!(
                invalid_message(&text).contains("`admin` only applies"),
                "{action}"
            );
        }
    }

    #[test]
    fn parses_file_filters() {
        let rule = parse_rule(
            &rule_with(
                "risk = \"confirm\"\naction = { type = \"delete\" }\npaths = [\"C:/x\"]\nmin_size = \"1GB\"\nolder_than_days = 30",
            ),
            "x.toml",
        )
        .unwrap();
        assert_eq!(
            rule.filter,
            Filter {
                min_size: Some(1 << 30),
                older_than_days: Some(30),
            }
        );

        let plain =
            parse_rule(&rule_with("risk = \"safe\"\npaths = [\"C:/x\"]"), "x.toml").unwrap();
        assert!(plain.filter.is_empty());

        // A negative number of days is a type error.
        let negative = rule_with("risk = \"confirm\"\npaths = [\"C:/x\"]\nolder_than_days = -1");
        assert!(matches!(
            parse_rule(&negative, "x.toml"),
            Err(RuleError::Parse { .. })
        ));
    }

    #[test]
    fn parses_the_verdict_effect_and_recovery() {
        let text = format!(
            "{}\n[rule.effect]\nzh = \"没有影响\"\nen = \"No effect\"\n",
            rule_with(
                "risk = \"safe\"\naction = { type = \"delete\" }\ndelete = \"permanent\"\npaths = [\"C:/x\"]\nverdict = \"clean\"\nrecover = \"none\"\nclassify = true"
            )
        );
        let rule = parse_rule(&text, "t").unwrap();
        assert_eq!(rule.verdict, Some(Verdict::Clean));
        assert_eq!(rule.recover, Some(Recover::None));
        assert!(rule.classify);
        assert_eq!(rule.effect.unwrap().get(crate::Lang::Zh), "没有影响");

        // Without them, the risk and the action stand in.
        let text =
            rule_with("risk = \"confirm\"\naction = { type = \"delete\" }\npaths = [\"C:/x\"]");
        let rule = parse_rule(&text, "t").unwrap();
        assert_eq!(rule.verdict(), Verdict::Depends);
        assert_eq!(rule.recover(), Some(Recover::RecycleBin));
        assert!(rule.effect.is_none() && !rule.classify);
        let text = rule_with("risk = \"safe\"\naction = { type = \"delete\" }\ndelete = \"permanent\"\npaths = [\"C:/x\"]");
        let rule = parse_rule(&text, "t").unwrap();
        assert_eq!(rule.verdict(), Verdict::Clean);
        assert_eq!(rule.recover(), Some(Recover::None));
    }

    #[test]
    fn verdict_fields_are_checked() {
        let cases = [
            // a deletion for good cannot be got back from the Recycle Bin
            ("risk = \"safe\"\naction = { type = \"delete\" }\ndelete = \"permanent\"\npaths = [\"C:/x\"]\nrecover = \"recycle-bin\"", "recover"),
            ("risk = \"migrate\"\naction = { type = \"migrate\" }\npaths = [\"C:/x\"]\nrecover = \"none\"", "recover"),
            ("risk = \"safe\"\naction = { type = \"command\", run = \"x\" }\npaths = [\"C:/x\"]\nclassify = true", "classify"),
            ("risk = \"forbidden\"\npaths = [\"C:/x\"]\nverdict = \"keep\"", "forbidden"),
        ];
        for (extra, word) in cases {
            let message = invalid_message(&rule_with(extra));
            assert!(message.contains(word), "{extra}: {message}");
        }
        let unknown = rule_with("risk = \"safe\"\npaths = [\"C:/x\"]\nverdict = \"maybe\"");
        assert!(matches!(
            parse_rule(&unknown, "t"),
            Err(RuleError::Parse { .. })
        ));
        let empty = format!(
            "{}\n[rule.effect]\nzh = \" \"\nen = \"x\"\n",
            rule_with("risk = \"safe\"\npaths = [\"C:/x\"]")
        );
        assert!(invalid_message(&empty).contains("effect"));
    }

    #[test]
    fn forbidden_rule_without_action() {
        let text = rule_with("risk = \"forbidden\"\npaths = [\"%WINDIR%/System32\"]");
        let rule = parse_rule(&text, "t").unwrap();
        assert_eq!(rule.risk, Risk::Forbidden);
        assert_eq!(rule.action, Action::None);
    }

    #[test]
    fn forbidden_rule_with_action_is_rejected() {
        let text = rule_with(
            "risk = \"forbidden\"\naction = { type = \"delete\" }\npaths = [\"%WINDIR%/System32\"]",
        );
        assert!(invalid_message(&text).contains("forbidden"));
    }

    #[test]
    fn syntax_errors_name_the_file_and_line() {
        let err = parse_rule("[rule\nid = 1", "broken.toml").unwrap_err();
        let RuleError::Parse { origin, message } = &err else {
            panic!("expected Parse, got {err:?}");
        };
        assert_eq!(origin, "broken.toml");
        assert!(message.contains("line 1"), "{message}");
        assert!(err.to_string().starts_with("broken.toml: "));
    }

    #[test]
    fn shape_errors_are_reported() {
        let cases = [
            // missing field
            rule_with("risk = \"safe\""),
            // unknown field
            rule_with("risk = \"safe\"\npaths = [\"C:/x\"]\ncolour = \"red\""),
            // unknown risk
            rule_with("risk = \"maybe\"\npaths = [\"C:/x\"]"),
            // wrong type
            rule_with("risk = \"safe\"\npaths = \"C:/x\""),
            // unknown field in action
            rule_with(
                "risk = \"safe\"\naction = { type = \"delete\", force = true }\npaths = [\"C:/x\"]",
            ),
            // unknown detect kind
            rule_with("risk = \"safe\"\npaths = [\"C:/x\"]\ndetect = { process = \"x\" }"),
        ];
        for text in cases {
            let err = parse_rule(&text, "t.toml").unwrap_err();
            assert!(matches!(err, RuleError::Parse { .. }), "{err:?}");
        }
        // missing language
        let text = r#"
[rule]
id = "x"
group = "dev"
risk = "safe"
paths = ["C:/x"]
[rule.name]
zh = "名"
[rule.explain]
zh = "说明"
en = "explain"
"#;
        let err = parse_rule(text, "t.toml").unwrap_err();
        assert!(err.to_string().contains("en"), "{err}");
    }

    #[test]
    fn value_errors_are_reported() {
        let cases = [
            ("risk = \"safe\"\npaths = []", "at least one path"),
            ("risk = \"safe\"\npaths = [\"npm-cache\"]", "absolute"),
            ("risk = \"safe\"\npaths = [\"%TEMP\"]", "unclosed"),
            ("risk = \"safe\"\naction = { type = \"zap\" }\npaths = [\"C:/x\"]", "unknown type"),
            ("risk = \"safe\"\naction = { type = \"command\" }\npaths = [\"C:/x\"]", "`run`"),
            ("risk = \"safe\"\naction = { type = \"delete\", run = \"x\" }\npaths = [\"C:/x\"]", "only apply"),
            ("risk = \"safe\"\naction = { type = \"command\", run = \"x\", timeout_secs = 0 }\npaths = [\"C:/x\"]", "greater than 0"),
            ("risk = \"safe\"\npaths = [\"C:/x\"]\ndetect = { command = \"C:/bin/npm\" }", "bare program"),
            ("risk = \"safe\"\npaths = [\"C:/x\"]\ndetect = { registry = \"HKXX/a\" }", "HKLM"),
            ("risk = \"safe\"\npaths = [\"C:/x\"]\ndetect = { path = \"rel\" }", "detect.path"),
            ("risk = \"confirm\"\npaths = [\"C:/x\"]\nmin_size = \"1.5GB\"", "`min_size`"),
            ("risk = \"confirm\"\npaths = [\"C:/x\"]\nolder_than_days = 0", "greater than 0"),
            ("risk = \"forbidden\"\npaths = [\"C:/x\"]\nmin_size = \"1GB\"", "protection never depends"),
            ("risk = \"safe\"\naction = { type = \"command\", run = \"x\" }\npaths = [\"C:/x\"]\nolder_than_days = 3", "single files"),
            ("risk = \"migrate\"\naction = { type = \"migrate\" }\npaths = [\"C:/x\"]\nmin_size = \"1GB\"", "single files"),
            ("risk = \"confirm\"\naction = { type = \"delete\" }\npaths = [\"C:/x\"]\nestimate = \"guess\"", "`estimate`"),
            ("risk = \"confirm\"\npaths = [\"C:/x\"]\nestimate = \"after-action\"", "needs an action"),
        ];
        for (extra, needle) in cases {
            let message = invalid_message(&rule_with(extra));
            assert!(message.contains(needle), "`{needle}` not in `{message}`");
        }

        let bad_id = rule_with("risk = \"safe\"\npaths = [\"C:/x\"]")
            .replace("id = \"x\"", "id = \"Bad Id\"");
        assert!(invalid_message(&bad_id).contains("`id`"));

        let empty_text =
            rule_with("risk = \"safe\"\npaths = [\"C:/x\"]").replace("en = \"name\"", "en = \" \"");
        assert!(invalid_message(&empty_text).contains("`name`"));
    }

    #[test]
    fn load_dir_keeps_good_files_and_reports_bad_ones() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir(root.join("dev")).unwrap();
        std::fs::write(root.join("dev/npm-cache.toml"), NPM_CACHE).unwrap();
        std::fs::write(root.join("broken.toml"), "[rule\n").unwrap();
        std::fs::write(root.join("dup.toml"), NPM_CACHE).unwrap();
        std::fs::write(root.join("readme.md"), "not a rule").unwrap();
        let other = rule_with("risk = \"safe\"\npaths = [\"C:/x\"]");
        std::fs::write(root.join("x.TOML"), other).unwrap();

        let report = load_dir(root);
        let ids: Vec<_> = report.rules.rules().iter().map(|r| r.id.as_str()).collect();
        // Sorted by path: broken.toml, dev/npm-cache.toml, dup.toml, x.TOML.
        assert_eq!(ids, vec!["npm-cache", "x"]);
        assert_eq!(report.errors.len(), 2, "{:?}", report.errors);
        assert!(matches!(report.errors[0], RuleError::Parse { .. }));
        assert!(matches!(report.errors[1], RuleError::DuplicateId { .. }));
        assert!(report.errors[1].to_string().contains("npm-cache.toml"));
    }

    #[test]
    fn load_dir_on_missing_directory_reports_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let report = load_dir(&dir.path().join("nope"));
        assert!(report.rules.is_empty());
        assert!(matches!(report.errors[..], [RuleError::Io { .. }]));
    }
}
