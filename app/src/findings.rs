//! What the results page shows: rules matched on this machine, grouped and
//! sized, with the user's selection.

use std::path::PathBuf;

use diskmate_rules::{Action, Risk, Rule, RuleMatch};

/// The three groups of cards on the results page.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Group {
    /// Can be cleaned without worry; covered by the one-click button.
    Safe,
    /// Better moved to another drive.
    Migrate,
    /// The user should look first.
    Confirm,
}

impl Group {
    /// All groups, in the order the page shows them.
    pub const ALL: [Group; 3] = [Group::Safe, Group::Migrate, Group::Confirm];

    /// The group for a rule's risk; forbidden rules are not shown.
    pub fn of(risk: Risk) -> Option<Group> {
        match risk {
            Risk::Safe => Some(Group::Safe),
            Risk::Migrate => Some(Group::Migrate),
            Risk::Confirm => Some(Group::Confirm),
            Risk::Forbidden => None,
        }
    }

    /// Index used by the UI.
    pub fn index(self) -> i32 {
        match self {
            Group::Safe => 0,
            Group::Migrate => 1,
            Group::Confirm => 2,
        }
    }

    /// Inverse of [`Group::index`].
    pub fn from_index(index: i32) -> Option<Group> {
        Group::ALL.into_iter().find(|g| g.index() == index)
    }
}

/// Kind of action, as the UI shows it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActionKind {
    None,
    Delete,
    Command,
    Migrate,
    Compact,
}

impl ActionKind {
    pub fn of(action: &Action) -> Self {
        match action {
            Action::None => ActionKind::None,
            Action::Delete => ActionKind::Delete,
            Action::Command { .. } => ActionKind::Command,
            Action::Migrate => ActionKind::Migrate,
            Action::CompactVdisk => ActionKind::Compact,
        }
    }

    /// Index used by the UI.
    pub fn index(self) -> i32 {
        match self {
            ActionKind::None => 0,
            ActionKind::Delete => 1,
            ActionKind::Command => 2,
            ActionKind::Migrate => 3,
            ActionKind::Compact => 4,
        }
    }

    /// Whether the user can pick single paths. A command or a virtual disk
    /// compaction always covers all of the rule's paths.
    pub fn per_path(self) -> bool {
        matches!(self, ActionKind::Delete | ActionKind::Migrate)
    }
}

/// One matched path of a finding.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FoundPath {
    pub path: PathBuf,
    /// On-disk size; `None` when it could not be measured.
    pub size: Option<u64>,
    /// Protected by a forbidden rule: shown, never acted on.
    pub blocked: bool,
    /// Ticked in the details drawer.
    pub checked: bool,
}

/// A rule with what it found on this machine.
#[derive(Debug, Clone)]
pub struct Finding {
    pub rule: Rule,
    pub group: Group,
    pub kind: ActionKind,
    /// Largest first.
    pub paths: Vec<FoundPath>,
    /// On-disk size of all paths.
    pub total: u64,
    /// Whether any action may run.
    pub actionable: bool,
    /// Ticked on its card (only the "safe" group has card checkboxes).
    pub selected: bool,
}

impl Finding {
    /// Paths the action will touch, given the current ticks.
    pub fn chosen_paths(&self) -> Vec<PathBuf> {
        self.paths
            .iter()
            .filter(|p| !p.blocked && (p.checked || !self.kind.per_path()))
            .map(|p| p.path.clone())
            .collect()
    }

    /// Expected space freed by the chosen paths.
    pub fn chosen_size(&self) -> u64 {
        if !self.actionable {
            return 0;
        }
        self.paths
            .iter()
            .filter(|p| !p.blocked && (p.checked || !self.kind.per_path()))
            .filter_map(|p| p.size)
            .fold(0u64, u64::saturating_add)
    }

    /// Space the rule's action could free if every path were ticked.
    pub fn reclaimable(&self) -> u64 {
        if !self.actionable {
            return 0;
        }
        self.paths
            .iter()
            .filter(|p| !p.blocked)
            .filter_map(|p| p.size)
            .fold(0u64, u64::saturating_add)
    }

    /// Whether running the action now would do anything.
    pub fn runnable(&self) -> bool {
        self.actionable && !self.chosen_paths().is_empty()
    }
}

/// Turns rule matches into findings: forbidden rules and rules that found
/// nothing are left out; the rest is sorted largest first.
pub fn build(matches: &[RuleMatch<'_>]) -> Vec<Finding> {
    let mut findings: Vec<Finding> = matches
        .iter()
        .filter_map(|m| {
            let group = Group::of(m.rule.risk)?;
            let kind = ActionKind::of(&m.rule.action);
            // Personal files are listed, never ticked for the user.
            let tick = m.rule.group != "personal";
            let mut paths: Vec<FoundPath> = m
                .paths
                .iter()
                .map(|p| FoundPath {
                    path: p.path.clone(),
                    size: p.usage.map(|u| u.allocated),
                    blocked: p.blocked_by.is_some(),
                    checked: tick && p.blocked_by.is_none(),
                })
                .collect();
            paths.sort_by(|a, b| b.size.cmp(&a.size).then_with(|| a.path.cmp(&b.path)));
            let total = m.total.allocated;
            if paths.is_empty() || total == 0 {
                return None;
            }
            let actionable = m.actionable();
            Some(Finding {
                rule: m.rule.clone(),
                group,
                kind,
                paths,
                total,
                actionable,
                selected: group == Group::Safe && actionable,
            })
        })
        .collect();
    findings.sort_by(|a, b| {
        b.total
            .cmp(&a.total)
            .then_with(|| a.rule.id.cmp(&b.rule.id))
    });
    findings
}

/// First sentence of an explanation, for the one-line card summary.
pub fn first_sentence(text: &str) -> &str {
    let text = text.trim();
    for (i, c) in text.char_indices() {
        let end = i + c.len_utf8();
        let next = text[end..].chars().next();
        if matches!(c, '。' | '！' | '？' | '；')
            || (matches!(c, '.' | '!' | '?' | ';') && next.is_none_or(char::is_whitespace))
        {
            return &text[..end];
        }
    }
    text
}

/// Human-readable size with binary units: `0 B`, `512 KB`, `1.5 GB`.
pub fn format_bytes(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if value >= 100.0 {
        format!("{value:.0} {}", UNITS[unit])
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use diskmate_rules::{parse_rule, RuleSet, SystemEnvironment, Usage};

    use super::*;

    fn rule(id: &str, group: &str, risk: &str, action: &str, paths: &[&Path]) -> Rule {
        let paths: Vec<String> = paths.iter().map(|p| format!("'{}'", p.display())).collect();
        let text = format!(
            r#"
[rule]
id = "{id}"
group = "{group}"
risk = "{risk}"
{action}
paths = [{}]
[rule.name]
zh = "名"
en = "name"
[rule.explain]
zh = "说明"
en = "explain"
"#,
            paths.join(", ")
        );
        parse_rule(&text, id).unwrap()
    }

    const DELETE: &str = r#"action = { type = "delete" }"#;

    #[test]
    fn groups_sorts_and_drops_what_is_not_shown() {
        let dir = tempfile::tempdir().unwrap();
        let p = |name: &str| {
            let path = dir.path().join(name);
            std::fs::create_dir_all(&path).unwrap();
            path
        };
        let (a, b, c, d, e) = (p("a"), p("b"), p("c"), p("d"), p("e"));
        let empty = p("empty");
        let set = RuleSet::new(vec![
            rule("small-safe", "system", "safe", DELETE, &[&a]),
            rule("big-safe", "system", "safe", DELETE, &[&b]),
            rule(
                "move",
                "chat",
                "migrate",
                r#"action = { type = "migrate" }"#,
                &[&c],
            ),
            rule("mine", "personal", "confirm", DELETE, &[&d]),
            rule("nothing", "system", "safe", DELETE, &[&empty]),
            rule("never", "system", "forbidden", "", &[&e]),
        ])
        .unwrap();
        let resolved = set.resolve(&SystemEnvironment);
        let sizes = |path: &Path| {
            let size = match path.file_name()?.to_str()? {
                "a" => 10,
                "b" => 20,
                "c" => 30,
                "d" => 40,
                "e" => 50,
                _ => 0,
            };
            Some(Usage {
                logical: size,
                allocated: size,
            })
        };
        let findings = build(&resolved.evaluate(&sizes));
        let ids: Vec<_> = findings.iter().map(|f| f.rule.id.as_str()).collect();
        assert_eq!(ids, vec!["mine", "move", "big-safe", "small-safe"]);

        let mine = &findings[0];
        assert_eq!(mine.group, Group::Confirm);
        assert!(!mine.selected);
        assert!(
            !mine.paths[0].checked,
            "personal files are never pre-ticked"
        );
        assert_eq!(mine.chosen_size(), 0);

        let safe = &findings[2];
        assert_eq!(safe.group, Group::Safe);
        assert!(safe.selected);
        assert_eq!(safe.chosen_size(), 20);
        assert!(safe.runnable());

        assert_eq!(findings[1].group, Group::Migrate);
        assert!(!findings[1].selected);
    }

    #[test]
    fn chosen_paths_follow_ticks_for_per_path_actions_only() {
        let path = |name: &str| FoundPath {
            path: PathBuf::from(name),
            size: Some(5),
            blocked: name == "blocked",
            checked: name == "ticked",
        };
        let rule = rule("r", "system", "safe", DELETE, &[Path::new("C:/x")]);
        let mut finding = Finding {
            rule,
            group: Group::Safe,
            kind: ActionKind::Delete,
            paths: vec![path("ticked"), path("unticked"), path("blocked")],
            total: 15,
            actionable: true,
            selected: true,
        };
        assert_eq!(finding.chosen_paths(), vec![PathBuf::from("ticked")]);
        assert_eq!(finding.chosen_size(), 5);

        finding.kind = ActionKind::Command;
        assert_eq!(
            finding.chosen_paths(),
            vec![PathBuf::from("ticked"), PathBuf::from("unticked")]
        );
        assert_eq!(finding.chosen_size(), 10);

        finding.actionable = false;
        assert_eq!(finding.chosen_size(), 0);
        assert!(!finding.runnable());
    }

    #[test]
    fn formats_sizes() {
        assert_eq!(format_bytes(0), "0 B");
        assert_eq!(format_bytes(1023), "1023 B");
        assert_eq!(format_bytes(1024), "1.0 KB");
        assert_eq!(format_bytes(1536 * 1024), "1.5 MB");
        assert_eq!(format_bytes(250 * 1024 * 1024 * 1024), "250 GB");
        assert_eq!(format_bytes(3 * (1u64 << 40)), "3.0 TB");
        assert_eq!(format_bytes(u64::MAX), "16777216 TB");
    }

    #[test]
    fn summaries_are_the_first_sentence() {
        assert_eq!(first_sentence("临时文件。删了没事。"), "临时文件。");
        assert_eq!(first_sentence("Temp files. Safe."), "Temp files.");
        assert_eq!(first_sentence("Version 1.5 cache"), "Version 1.5 cache");
        assert_eq!(first_sentence("  no stop  "), "no stop");
    }

    #[test]
    fn group_indices_round_trip() {
        for group in Group::ALL {
            assert_eq!(Group::from_index(group.index()), Some(group));
        }
        assert_eq!(Group::from_index(7), None);
    }
}
