//! Running the actions the user chose, one rule at a time. Every action is
//! recorded in the journal (`diskmate_journal`) before it starts, so it can
//! be listed, undone where possible, and found again after a crash.

use std::path::{Path, PathBuf};
use std::time::Duration;

use diskmate_actions::{
    ActionError, CommandPlan, CommandStatus, CompactPlan, DeleteMode, DeletePlan, Guard,
    MigratePlan, MigrateRequest,
};
use diskmate_journal::{Journal, JournalError};
use diskmate_rules::{Action, Lang};

use crate::findings::{format_bytes, Finding};

/// One rule to act on.
#[derive(Debug, Clone)]
pub struct Task {
    pub rule_id: String,
    pub name: String,
    pub action: Action,
    pub paths: Vec<PathBuf>,
    /// For migrations: the folder that receives the migrated folders.
    pub destination: Option<PathBuf>,
}

impl Task {
    /// The task for a finding with its current ticks.
    pub fn from_finding(finding: &Finding, lang: Lang, destination: Option<PathBuf>) -> Self {
        Task {
            rule_id: finding.rule.id.clone(),
            name: finding.rule.name.get(lang).to_string(),
            action: finding.rule.action.clone(),
            paths: finding.chosen_paths(),
            destination,
        }
    }
}

/// How a task ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    /// Everything was done.
    Done,
    /// Done, but some files were left (in use, failed).
    Partial,
    /// Nothing was done.
    Failed,
}

impl Status {
    /// Index used by the UI (0 and 1 are "waiting" and "running").
    pub fn index(self) -> i32 {
        match self {
            Status::Done => 2,
            Status::Partial => 3,
            Status::Failed => 4,
        }
    }
}

/// Result of one task.
#[derive(Debug, Clone)]
pub struct Outcome {
    pub status: Status,
    /// Bytes gone from the rule's paths (moved to the recycle bin, cleaned
    /// by a command, moved to another drive).
    pub freed: u64,
    /// What happened, in the UI language.
    pub message: String,
    /// The action needs administrator rights.
    pub needs_admin: bool,
}

impl Outcome {
    fn failed(err: &JournalError, lang: Lang) -> Self {
        Outcome {
            status: Status::Failed,
            freed: 0,
            message: describe_error(err, lang),
            needs_admin: needs_admin(err),
        }
    }
}

/// Text in the UI language.
pub fn t(lang: Lang, zh: &str, en: &str) -> String {
    match lang {
        Lang::Zh => zh.to_string(),
        Lang::En => en.to_string(),
    }
}

fn needs_admin(err: &JournalError) -> bool {
    matches!(err, JournalError::Action(ActionError::NeedsAdmin))
}

/// Describes a failed action or undo in the UI language.
pub fn describe_error(err: &JournalError, lang: Lang) -> String {
    let err = match err {
        JournalError::Action(err) => err,
        JournalError::CannotUndo { reason, .. } => {
            return match lang {
                Lang::Zh => format!("不能撤销：{reason}"),
                Lang::En => format!("Cannot be undone: {reason}"),
            }
        }
        other => {
            return match lang {
                Lang::Zh => format!("操作记录读写失败，没有执行：{other}"),
                Lang::En => format!("The operation journal failed, nothing was run: {other}"),
            }
        }
    };
    match err {
        ActionError::NeedsAdmin => t(
            lang,
            "需要管理员权限：请以管理员身份重新启动 diskmate。",
            "Needs administrator rights: restart diskmate as administrator.",
        ),
        ActionError::ProcessesRunning(names) => match lang {
            Lang::Zh => format!("请先退出这些程序：{}", names.join("、")),
            Lang::En => format!("Close these programs first: {}", names.join(", ")),
        },
        ActionError::NotEnoughSpace {
            needed, available, ..
        } => match lang {
            Lang::Zh => format!(
                "目标盘空间不够：需要 {}，只有 {}。没有改动任何文件。",
                format_bytes(*needed),
                format_bytes(*available)
            ),
            Lang::En => format!(
                "Not enough space on the destination: {} needed, {} free. Nothing was changed.",
                format_bytes(*needed),
                format_bytes(*available)
            ),
        },
        ActionError::Forbidden { .. } | ActionError::UnsafePath { .. } => match lang {
            Lang::Zh => format!("已拒绝：{err}"),
            Lang::En => format!("Refused: {err}"),
        },
        other => match lang {
            Lang::Zh => format!("失败：{other}"),
            Lang::En => format!("Failed: {other}"),
        },
    }
}

/// Programs that must be closed before migrating a rule's folders.
fn processes_for(rule_id: &str) -> &'static [&'static str] {
    match rule_id {
        "wechat-files" | "wechat-xwechat-files" => &["WeChat.exe", "Weixin.exe"],
        "qq-files" => &["QQ.exe", "QQNT.exe"],
        "wecom-files" => &["WXWork.exe"],
        _ => &[],
    }
}

/// Runs one task and records it in `journal`. Blocks; call it on a worker
/// thread.
pub fn run(task: &Task, journal: &Journal, guard: &dyn Guard, lang: Lang) -> Outcome {
    if task.paths.is_empty() {
        return Outcome {
            status: Status::Failed,
            freed: 0,
            message: t(lang, "没有选中的路径。", "No paths selected."),
            needs_admin: false,
        };
    }
    let result = match &task.action {
        Action::None => Ok(Outcome {
            status: Status::Failed,
            freed: 0,
            message: t(
                lang,
                "这一项没有自动操作，请按说明手动处理。",
                "Nothing to run for this item; follow its explanation.",
            ),
            needs_admin: false,
        }),
        Action::Delete => delete(task, journal, guard, lang),
        Action::Command { run, timeout_secs } => {
            command(task, run, *timeout_secs, journal, guard, lang)
        }
        Action::Migrate => migrate(task, journal, guard, lang),
        Action::CompactVdisk => compact(task, journal, guard, lang),
    };
    result.unwrap_or_else(|err| Outcome::failed(&err, lang))
}

fn delete(
    task: &Task,
    journal: &Journal,
    guard: &dyn Guard,
    lang: Lang,
) -> Result<Outcome, JournalError> {
    let plan = DeletePlan::new(task.paths.clone(), guard)?;
    let (_, report) =
        journal.run_delete(Some(&task.rule_id), &plan, DeleteMode::RecycleBin, guard)?;
    let left = report.skipped_in_use.len() + report.failed.len();
    for (path, reason) in &report.failed {
        tracing::warn!(rule = %task.rule_id, path = %path.display(), %reason, "delete failed");
    }
    let mut message = match lang {
        Lang::Zh => format!("已移到回收站 {}。", format_bytes(report.freed)),
        Lang::En => format!("Moved {} to the Recycle Bin.", format_bytes(report.freed)),
    };
    if left > 0 {
        message.push(' ');
        message.push_str(&match lang {
            Lang::Zh => format!("{left} 个文件正在使用或无法删除，已跳过。"),
            Lang::En => format!("Skipped {left} files that are in use or could not be deleted."),
        });
    }
    Ok(Outcome {
        status: if left == 0 {
            Status::Done
        } else {
            Status::Partial
        },
        freed: report.freed,
        message,
        needs_admin: false,
    })
}

fn command(
    task: &Task,
    run: &str,
    timeout_secs: Option<u64>,
    journal: &Journal,
    guard: &dyn Guard,
    lang: Lang,
) -> Result<Outcome, JournalError> {
    let plan = CommandPlan::new(
        run,
        timeout_secs.map(Duration::from_secs),
        task.paths.clone(),
        guard,
    )?;
    let (_, report) = journal.run_command(Some(&task.rule_id), &plan, guard)?;
    let output = &report.output;
    if !output.success() {
        let detail = last_line(&output.stderr).or_else(|| last_line(&output.stdout));
        tracing::warn!(rule = %task.rule_id, status = ?output.status, ?detail, "command failed");
        let reason = match output.status {
            CommandStatus::TimedOut => t(lang, "超时", "timed out"),
            CommandStatus::Exited(code) => match lang {
                Lang::Zh => format!("返回码 {code}"),
                Lang::En => format!("exit code {code}"),
            },
        };
        let mut message = match lang {
            Lang::Zh => format!("命令失败（{reason}）。"),
            Lang::En => format!("The command failed ({reason})."),
        };
        if let Some(detail) = detail {
            message.push(' ');
            message.push_str(&detail);
        }
        return Ok(Outcome {
            status: if report.freed > 0 {
                Status::Partial
            } else {
                Status::Failed
            },
            freed: report.freed,
            message,
            needs_admin: false,
        });
    }
    Ok(Outcome {
        status: Status::Done,
        freed: report.freed,
        message: match lang {
            Lang::Zh => format!("命令已完成，释放 {}。", format_bytes(report.freed)),
            Lang::En => format!(
                "The command finished and freed {}.",
                format_bytes(report.freed)
            ),
        },
        needs_admin: false,
    })
}

fn migrate(
    task: &Task,
    journal: &Journal,
    guard: &dyn Guard,
    lang: Lang,
) -> Result<Outcome, JournalError> {
    let Some(root) = task
        .destination
        .as_ref()
        .filter(|d| !d.as_os_str().is_empty())
    else {
        return Err(JournalError::Action(ActionError::Invalid(t(
            lang,
            "请先在详情里填写迁移到哪个文件夹。",
            "Choose a destination folder in the details first.",
        ))));
    };
    let mut freed = 0u64;
    let mut moved = Vec::new();
    let mut errors = Vec::new();
    for source in &task.paths {
        let name = source.file_name().unwrap_or(source.as_os_str());
        let request = MigrateRequest::new(source, root.join(name))
            .processes(processes_for(&task.rule_id).iter().copied());
        let result = MigratePlan::new(request, guard)
            .map_err(JournalError::from)
            .and_then(|plan| journal.run_migrate(Some(&task.rule_id), &plan, guard));
        match result.map(|(_, report)| report) {
            Ok(report) => {
                freed = freed.saturating_add(report.copied.bytes);
                moved.push(report.destination.display().to_string());
            }
            Err(err) => errors.push(err),
        }
    }
    if moved.is_empty() {
        let first = errors.remove(0);
        return Err(first);
    }
    let mut message = match lang {
        Lang::Zh => format!(
            "已迁移 {} 到 {}，原位置留有目录链接。",
            format_bytes(freed),
            moved.join("、")
        ),
        Lang::En => format!(
            "Moved {} to {}; a link was left in the old place.",
            format_bytes(freed),
            moved.join(", ")
        ),
    };
    for err in &errors {
        message.push(' ');
        message.push_str(&describe_error(err, lang));
    }
    Ok(Outcome {
        status: if errors.is_empty() {
            Status::Done
        } else {
            Status::Partial
        },
        freed,
        message,
        needs_admin: errors.iter().any(needs_admin),
    })
}

fn compact(
    task: &Task,
    journal: &Journal,
    guard: &dyn Guard,
    lang: Lang,
) -> Result<Outcome, JournalError> {
    let mut freed = 0u64;
    for path in &task.paths {
        let plan = CompactPlan::new(path, guard)?;
        let (_, report) = journal.run_compact(Some(&task.rule_id), &plan, guard, None)?;
        freed = freed.saturating_add(report.freed);
    }
    Ok(Outcome {
        status: Status::Done,
        freed,
        message: match lang {
            Lang::Zh => format!("虚拟磁盘已压缩，释放 {}。", format_bytes(freed)),
            Lang::En => format!(
                "Compacted the virtual disk and freed {}.",
                format_bytes(freed)
            ),
        },
        needs_admin: false,
    })
}

fn last_line(text: &str) -> Option<String> {
    text.lines()
        .map(str::trim)
        .rfind(|l| !l.is_empty())
        .map(|l| l.chars().take(200).collect())
}

/// Default folder for migrations: `diskmate-migrated` on the fixed drive
/// other than the system drive with the most free space. `None` when there
/// is no other drive.
pub fn default_migration_root(system_drive: &Path) -> Option<PathBuf> {
    let system = system_drive.to_string_lossy().to_ascii_uppercase();
    ('D'..='Z')
        .filter(|letter| !system.starts_with(*letter))
        .map(|letter| PathBuf::from(format!("{letter}:\\")))
        .filter(|root| root.is_dir())
        .filter_map(|root| {
            diskmate_actions::available_space(&root)
                .ok()
                .map(|free| (free, root))
        })
        .max_by_key(|(free, _)| *free)
        .map(|(_, root)| root.join("diskmate-migrated"))
}

#[cfg(test)]
mod tests {
    use diskmate_actions::NoForbiddenRules;

    use super::*;

    fn journal() -> (tempfile::TempDir, Journal) {
        let dir = tempfile::tempdir().unwrap();
        let journal = Journal::open(dir.path().join("journal")).unwrap();
        (dir, journal)
    }

    fn task(action: Action, paths: Vec<PathBuf>) -> Task {
        Task {
            rule_id: "test".into(),
            name: "test".into(),
            action,
            paths,
            destination: None,
        }
    }

    #[test]
    fn nothing_selected_fails_without_touching_anything() {
        let (_dir, journal) = journal();
        let outcome = run(
            &task(Action::Delete, vec![]),
            &journal,
            &NoForbiddenRules,
            Lang::En,
        );
        assert_eq!(outcome.status, Status::Failed);
    }

    #[test]
    fn refused_paths_are_reported() {
        let (_dir, journal) = journal();
        let outcome = run(
            &task(Action::Delete, vec![PathBuf::from("relative")]),
            &journal,
            &NoForbiddenRules,
            Lang::Zh,
        );
        assert_eq!(outcome.status, Status::Failed);
        assert!(outcome.message.starts_with("已拒绝"), "{}", outcome.message);
    }

    #[test]
    fn migration_needs_a_destination() {
        let dir = tempfile::tempdir().unwrap();
        let (_jdir, journal) = journal();
        let outcome = run(
            &task(Action::Migrate, vec![dir.path().to_path_buf()]),
            &journal,
            &NoForbiddenRules,
            Lang::En,
        );
        assert_eq!(outcome.status, Status::Failed);
        assert!(
            outcome.message.contains("destination"),
            "{}",
            outcome.message
        );
        assert!(dir.path().exists());
    }

    #[test]
    fn migrates_into_the_destination_folder() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("Chat Files");
        std::fs::create_dir_all(source.join("sub")).unwrap();
        std::fs::write(source.join("sub/a.txt"), b"hello").unwrap();
        let mut t = task(Action::Migrate, vec![source.clone()]);
        t.destination = Some(dir.path().join("dest"));
        let journal = Journal::open(dir.path().join("journal")).unwrap();
        let outcome = run(&t, &journal, &NoForbiddenRules, Lang::En);
        assert_eq!(outcome.status, Status::Done, "{}", outcome.message);
        assert_eq!(outcome.freed, 5);
        assert_eq!(
            std::fs::read(dir.path().join("dest/Chat Files/sub/a.txt")).unwrap(),
            b"hello"
        );
        // The old path still works through the junction.
        assert_eq!(std::fs::read(source.join("sub/a.txt")).unwrap(), b"hello");

        // The migration is in the journal and can be undone from there.
        let entries = journal.recent(10).unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].rule.as_deref(), Some("test"));
        assert!(entries[0].can_undo());
        let undone = journal.undo(&entries[0].id, &NoForbiddenRules).unwrap();
        assert!(undone.undo_error.is_none(), "{:?}", undone.undo_error);
        assert!(!dir.path().join("dest/Chat Files").exists());
        assert_eq!(std::fs::read(source.join("sub/a.txt")).unwrap(), b"hello");
    }

    #[test]
    fn last_line_skips_blank_lines() {
        assert_eq!(last_line("a\nb\n\n  \n"), Some("b".to_string()));
        assert_eq!(last_line(""), None);
    }
}
