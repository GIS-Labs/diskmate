//! What the results page shows: rules matched on this machine, grouped and
//! sized, with the user's selection.

use std::path::{Path, PathBuf};

use diskmate_rules::{Action, Deletion, Estimate, Lang, Risk, Rule, RuleMatch};

use crate::component_store::{Analysis, Unavailable};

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
    /// The group for a rule's risk; forbidden rules are not shown.
    pub fn of(risk: Risk) -> Option<Group> {
        match risk {
            Risk::Safe => Some(Group::Safe),
            Risk::Migrate => Some(Group::Migrate),
            Risk::Confirm => Some(Group::Confirm),
            Risk::Forbidden => None,
        }
    }
}

/// The five categories the interface colours items by (the rule's
/// `group`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Category {
    System,
    Browser,
    Dev,
    Personal,
    Chat,
}

impl Category {
    pub const COUNT: usize = 5;
    /// All categories, in the order the interface shows them.
    pub const ALL: [Category; Category::COUNT] = [
        Category::System,
        Category::Browser,
        Category::Dev,
        Category::Personal,
        Category::Chat,
    ];

    /// The category of a rule group; unknown groups count as system.
    pub fn of(group: &str) -> Self {
        match group {
            "browser" => Category::Browser,
            "dev" => Category::Dev,
            "personal" => Category::Personal,
            "chat" => Category::Chat,
            _ => Category::System,
        }
    }

    /// Index used by the UI, and position in [`Category::ALL`].
    pub fn index(self) -> usize {
        match self {
            Category::System => 0,
            Category::Browser => 1,
            Category::Dev => 2,
            Category::Personal => 3,
            Category::Chat => 4,
        }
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

    /// Whether the user can pick single paths. A command or a virtual disk
    /// compaction always covers all of the rule's paths.
    pub fn per_path(self) -> bool {
        matches!(self, ActionKind::Delete | ActionKind::Migrate)
    }
}

/// What is known about the space a finding's action frees.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reclaim {
    /// The size of its paths: deleting or moving them frees all of it.
    Measured,
    /// Only known after the action has run (compacting a virtual disk).
    AfterAction,
    /// The component store analysis has not run.
    Pending,
    /// From DISM's component store analysis.
    Analyzed(Analysis),
    /// The component store analysis could not run.
    Unavailable(Unavailable),
}

impl Reclaim {
    /// The starting point for a rule's estimate, before any analysis.
    pub fn of(estimate: Estimate) -> Self {
        match estimate {
            Estimate::Size => Reclaim::Measured,
            Estimate::AfterAction => Reclaim::AfterAction,
            Estimate::ComponentStore => Reclaim::Pending,
        }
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
    /// On-disk size of all paths: the space it takes, which is not always
    /// the space its action frees (see `reclaim`).
    pub total: u64,
    /// What is known about the space its action frees.
    pub reclaim: Reclaim,
    /// Whether any action may run.
    pub actionable: bool,
    /// Ticked on its card: included in "clean selected". Items that need
    /// confirming are only ticked once the user confirmed them.
    pub selected: bool,
    /// An item that needs confirming was confirmed in the details drawer.
    pub confirmed: bool,
}

impl Finding {
    /// The category the interface colours it by.
    pub fn category(&self) -> Category {
        Category::of(&self.rule.group)
    }

    /// How the action deletes, for rules whose action is `delete`; `None`
    /// for every other action.
    pub fn deletion(&self) -> Option<Deletion> {
        (self.rule.action == Action::Delete).then_some(self.rule.deletion)
    }

    /// Paths the action will touch, given the current ticks.
    pub fn chosen_paths(&self) -> Vec<PathBuf> {
        self.paths
            .iter()
            .filter(|p| !p.blocked && (p.checked || !self.kind.per_path()))
            .map(|p| p.path.clone())
            .collect()
    }

    /// Expected space freed by the chosen paths. `None` when it cannot be
    /// known before the action runs.
    pub fn chosen_size(&self) -> Option<u64> {
        if !self.actionable {
            return Some(0);
        }
        match self.reclaim {
            Reclaim::Measured => Some(
                self.paths
                    .iter()
                    .filter(|p| !p.blocked && (p.checked || !self.kind.per_path()))
                    .filter_map(|p| p.size)
                    .fold(0u64, u64::saturating_add),
            ),
            Reclaim::Analyzed(analysis) => Some(analysis.reclaimable()),
            Reclaim::AfterAction | Reclaim::Pending | Reclaim::Unavailable(_) => None,
        }
    }

    /// Space the rule's action could free if every path were ticked, as far
    /// as it is known now; what is not known counts as nothing.
    pub fn reclaimable(&self) -> u64 {
        if !self.actionable {
            return 0;
        }
        match self.reclaim {
            Reclaim::Measured => self
                .paths
                .iter()
                .filter(|p| !p.blocked)
                .filter_map(|p| p.size)
                .fold(0u64, u64::saturating_add),
            Reclaim::Analyzed(analysis) => analysis.reclaimable(),
            Reclaim::AfterAction | Reclaim::Pending | Reclaim::Unavailable(_) => 0,
        }
    }

    /// A line telling the space it takes apart from the space its action
    /// frees, for findings where the two differ. `None` when they are the
    /// same.
    pub fn note(&self, lang: Lang) -> Option<String> {
        let used = format_bytes(self.total);
        let text = match self.reclaim {
            Reclaim::Measured => return None,
            Reclaim::AfterAction if self.kind == ActionKind::Compact => match lang {
                Lang::Zh => format!("占用 {used}，可回收量压缩后才知道。"),
                Lang::En => {
                    format!("Uses {used}; how much compacting frees is only known afterwards.")
                }
            },
            Reclaim::AfterAction => match lang {
                Lang::Zh => format!("占用 {used}，能释放多少要执行后才知道。"),
                Lang::En => format!("Uses {used}; how much is freed is only known afterwards."),
            },
            Reclaim::Analyzed(analysis) => {
                let freed = analysis.reclaimable();
                match (lang, freed) {
                    (Lang::Zh, 0) => format!(
                        "占用 {used}（含与系统共享的文件），DISM 分析认为暂时没有可清理的旧组件。"
                    ),
                    (Lang::Zh, _) => format!(
                        "占用 {used}（含与系统共享的文件），DISM 估算最多可释放 {}。",
                        format_bytes(freed)
                    ),
                    (Lang::En, 0) => format!(
                        "Uses {used} (including files shared with Windows); DISM finds nothing to clean up for now."
                    ),
                    (Lang::En, _) => format!(
                        "Uses {used} (including files shared with Windows); DISM estimates up to {} can be freed.",
                        format_bytes(freed)
                    ),
                }
            }
            Reclaim::Unavailable(Unavailable::NeedsAdmin) => match lang {
                Lang::Zh => format!(
                    "占用 {used}（含与系统共享的文件），需要管理员权限才能估算可释放空间。"
                ),
                Lang::En => format!(
                    "Uses {used} (including files shared with Windows); estimating what can be freed needs administrator rights."
                ),
            },
            Reclaim::Unavailable(Unavailable::Failed) | Reclaim::Pending => match lang {
                Lang::Zh => format!(
                    "占用 {used}（含与系统共享的文件），DISM 分析没有完成，无法估算可释放空间。"
                ),
                Lang::En => format!(
                    "Uses {used} (including files shared with Windows); the DISM analysis did not finish, so what can be freed is unknown."
                ),
            },
        };
        Some(text)
    }

    /// Whether running the action now would do anything.
    pub fn runnable(&self) -> bool {
        self.actionable && !self.chosen_paths().is_empty()
    }
}

/// A path as shown to the user: with `\` separators, as Windows shows it.
pub fn shown_path(path: &Path) -> String {
    path.display().to_string().replace('/', "\\")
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
                reclaim: Reclaim::of(m.rule.estimate),
                actionable,
                selected: group == Group::Safe && actionable,
                confirmed: false,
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

/// [`format_bytes`] split into number and unit, for the large figures
/// whose unit is set smaller: `("12.4", "GB")`.
pub fn split_bytes(bytes: u64) -> (String, String) {
    let text = format_bytes(bytes);
    match text.split_once(' ') {
        Some((number, unit)) => (number.to_string(), unit.to_string()),
        None => (text, String::new()),
    }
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

    use diskmate_rules::{parse_rule, PathMatch, RuleSet, SystemEnvironment, Usage};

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
        assert_eq!(mine.chosen_size(), Some(0));

        let safe = &findings[2];
        assert_eq!(safe.group, Group::Safe);
        assert!(safe.selected);
        assert_eq!(safe.chosen_size(), Some(20));
        assert!(safe.runnable());

        assert_eq!(findings[1].group, Group::Migrate);
        assert!(!findings[1].selected);
    }

    #[test]
    fn deletion_is_known_for_delete_rules_only() {
        let finding = |action: &str| {
            let rule = rule("r", "system", "safe", action, &[Path::new("C:/x")]);
            Finding {
                kind: ActionKind::of(&rule.action),
                rule,
                group: Group::Safe,
                paths: vec![],
                total: 0,
                reclaim: Reclaim::Measured,
                actionable: true,
                selected: true,
                confirmed: false,
            }
        };
        let recycle = finding(DELETE);
        assert_eq!(recycle.deletion(), Some(Deletion::Recycle));

        let permanent = finding("action = { type = \"delete\" }\ndelete = \"permanent\"");
        assert_eq!(permanent.deletion(), Some(Deletion::Permanent));

        let command = finding(r#"action = { type = "command", run = "x" }"#);
        assert_eq!(command.deletion(), None);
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
            reclaim: Reclaim::Measured,
            actionable: true,
            selected: true,
            confirmed: false,
        };
        assert_eq!(finding.chosen_paths(), vec![PathBuf::from("ticked")]);
        assert_eq!(finding.chosen_size(), Some(5));

        finding.kind = ActionKind::Command;
        assert_eq!(
            finding.chosen_paths(),
            vec![PathBuf::from("ticked"), PathBuf::from("unticked")]
        );
        assert_eq!(finding.chosen_size(), Some(10));

        finding.actionable = false;
        assert_eq!(finding.chosen_size(), Some(0));
        assert!(!finding.runnable());
    }

    #[test]
    fn usage_and_reclaimable_space_are_counted_apart() {
        // Built by hand rather than resolved on the file system, so that the
        // test does not depend on what an absolute path looks like.
        let cache = rule("cache", "dev", "safe", DELETE, &[Path::new("C:/cache")]);
        let mut vdisk = rule(
            "vdisk",
            "dev",
            "confirm",
            r#"action = { type = "compact-vdisk" }"#,
            &[Path::new("C:/vdisk")],
        );
        vdisk.estimate = Estimate::AfterAction;
        let mut winsxs = rule(
            "winsxs",
            "system",
            "confirm",
            r#"action = { type = "command", run = "x" }"#,
            &[Path::new("C:/winsxs")],
        );
        winsxs.estimate = Estimate::ComponentStore;
        let rules = [(cache, 100), (vdisk, 11_000), (winsxs, 17_000)];
        let matches: Vec<RuleMatch<'_>> = rules
            .iter()
            .map(|(rule, size)| {
                let usage = Usage {
                    logical: *size,
                    allocated: *size,
                };
                RuleMatch {
                    rule,
                    paths: vec![PathMatch {
                        path: PathBuf::from(format!("C:\\{}", rule.id)),
                        usage: Some(usage),
                        blocked_by: None,
                    }],
                    total: usage,
                    reclaimable: (rule.estimate == Estimate::Size).then_some(usage),
                }
            })
            .collect();
        let total_reclaimable =
            |findings: &[Finding]| findings.iter().map(Finding::reclaimable).sum::<u64>();
        let mut findings = build(&matches);
        let at =
            |findings: &[Finding], id: &str| findings.iter().position(|f| f.rule.id == id).unwrap();
        let (v, w) = (at(&findings, "vdisk"), at(&findings, "winsxs"));

        // Both still show what they take...
        assert_eq!(findings[v].total, 11_000);
        assert_eq!(findings[w].total, 17_000);
        // ...but neither counts towards the total until it is known.
        assert_eq!(findings[v].reclaim, Reclaim::AfterAction);
        assert_eq!(findings[v].reclaimable(), 0);
        assert_eq!(findings[v].chosen_size(), None);
        assert_eq!(findings[w].reclaim, Reclaim::Pending);
        assert_eq!(findings[w].reclaimable(), 0);
        assert_eq!(total_reclaimable(&findings), 100);

        let note = findings[v].note(Lang::Zh).unwrap();
        assert!(note.contains("占用 10.7 KB"), "{note}");
        assert!(note.contains("压缩后才知道"), "{note}");
        assert_eq!(findings[at(&findings, "cache")].note(Lang::Zh), None);

        findings[w].reclaim = Reclaim::Unavailable(Unavailable::NeedsAdmin);
        assert_eq!(total_reclaimable(&findings), 100);
        let note = findings[w].note(Lang::Zh).unwrap();
        assert!(note.contains("含与系统共享的文件"), "{note}");
        assert!(note.contains("需要管理员权限"), "{note}");

        // With DISM's analysis, its estimate counts instead of the size.
        let analysis = Analysis {
            backups: 3_000,
            cache: 500,
            reclaimable_packages: 1,
            cleanup_recommended: true,
        };
        findings[w].reclaim = Reclaim::Analyzed(analysis);
        assert_eq!(findings[w].reclaimable(), 3_500);
        assert_eq!(findings[w].chosen_size(), Some(3_500));
        assert_eq!(total_reclaimable(&findings), 3_600);
        let note = findings[w].note(Lang::En).unwrap();
        assert!(note.contains("up to 3.4 KB"), "{note}");
    }

    #[test]
    fn shown_paths_use_backslashes() {
        assert_eq!(
            shown_path(Path::new(r"C:/Windows\WinSxS\Backup")),
            r"C:\Windows\WinSxS\Backup"
        );
        assert_eq!(shown_path(Path::new("D:/a/b")), r"D:\a\b");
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
    fn splits_sizes_into_number_and_unit() {
        assert_eq!(split_bytes(0), ("0".to_string(), "B".to_string()));
        assert_eq!(
            split_bytes(1536 * 1024 * 1024),
            ("1.5".to_string(), "GB".to_string())
        );
    }

    #[test]
    fn categories_follow_rule_groups() {
        assert_eq!(Category::of("browser"), Category::Browser);
        assert_eq!(Category::of("chat"), Category::Chat);
        assert_eq!(Category::of("something-new"), Category::System);
        for (i, category) in Category::ALL.into_iter().enumerate() {
            assert_eq!(category.index(), i);
        }
    }
}
