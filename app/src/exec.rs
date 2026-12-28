//! Running the actions the user chose, one rule at a time. Every action is
//! recorded in the journal (`diskmate_journal`) before it starts, so it can
//! be listed, undone where possible, and found again after a crash.

use std::path::{Path, PathBuf};
use std::time::Duration;

use diskmate_actions::{
    ActionError, CommandPlan, CompactPlan, DeleteMode, DeletePlan, Guard, MigratePlan,
    MigrateRequest,
};
use diskmate_helper::{ClientError, FailureKind, Response, RunResult};
use diskmate_journal::{Details, Journal, JournalError};
use diskmate_rules::{Action, Deletion, Lang};

use crate::findings::{format_bytes, Finding};

/// One rule to act on.
#[derive(Debug, Clone)]
pub struct Task {
    pub rule_id: String,
    pub name: String,
    pub action: Action,
    /// How action `delete` deletes.
    pub deletion: Deletion,
    pub paths: Vec<PathBuf>,
    /// For migrations: the folder that receives the migrated folders.
    pub destination: Option<PathBuf>,
    /// The rule's action needs administrator rights: without them it runs
    /// through the elevated helper.
    pub admin: bool,
}

impl Task {
    /// The task for a finding with its current ticks.
    pub fn from_finding(finding: &Finding, lang: Lang, destination: Option<PathBuf>) -> Self {
        Task {
            rule_id: finding.rule.id.clone(),
            name: finding.rule.name.get(lang).to_string(),
            action: finding.rule.action.clone(),
            deletion: finding.rule.deletion,
            paths: finding.chosen_paths(),
            destination,
            admin: finding.rule.admin,
        }
    }
}

/// How a task ended.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Status {
    /// Everything was done.
    Done,
    /// Done, but some files were left (in use, failed).
    Partial,
    /// Nothing was done.
    #[default]
    Failed,
}

/// Result of one task.
#[derive(Debug, Clone, Default)]
pub struct Outcome {
    pub status: Status,
    /// Bytes really freed on the rule's drive: deleted directly, cleaned by
    /// a command, moved to another drive, given back by a virtual disk.
    pub freed: u64,
    /// Bytes moved to the recycle bin: gone from the rule's paths, but
    /// still on the drive until the recycle bin is emptied.
    pub recycled: u64,
    /// Files and folders left in place because another program has them
    /// open.
    pub skipped_in_use: usize,
    /// What happened, in the UI language.
    pub message: String,
    /// The action needs administrator rights.
    pub needs_admin: bool,
}

impl Outcome {
    fn failed(err: &JournalError, lang: Lang) -> Self {
        Outcome {
            message: describe_error(err, lang),
            needs_admin: needs_admin(err),
            ..Outcome::default()
        }
    }

    /// Bytes gone from the rule's paths, however they went.
    pub fn removed(&self) -> u64 {
        self.freed.saturating_add(self.recycled)
    }
}

/// What a run of several tasks did, for the finish page.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Totals {
    /// Bytes really freed (see [`Outcome::freed`]).
    pub freed: u64,
    /// Bytes moved to the recycle bin (see [`Outcome::recycled`]).
    pub recycled: u64,
    /// Files and folders skipped because they were in use.
    pub skipped_in_use: usize,
}

impl Totals {
    pub fn add(&mut self, outcome: &Outcome) {
        self.freed = self.freed.saturating_add(outcome.freed);
        self.recycled = self.recycled.saturating_add(outcome.recycled);
        self.skipped_in_use += outcome.skipped_in_use;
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
        ActionError::InUse { path } => match lang {
            Lang::Zh => format!("{} 被其他程序占用。", path.display()),
            Lang::En => format!("{} is in use by another program.", path.display()),
        },
        ActionError::VerifyFailed { .. } => t(
            lang,
            "复制后的文件数或大小和原文件对不上，已删除复制的部分。",
            "The copy did not match the original files; it was deleted.",
        ),
        ActionError::Cancelled => t(
            lang,
            "已取消，没有改动任何文件。",
            "Cancelled; nothing was changed.",
        ),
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
/// thread. A task that needs administrator rights runs through the elevated
/// helper unless diskmate already runs as administrator; starting the
/// helper shows the UAC prompt.
pub fn run(task: &Task, journal: &Journal, guard: &dyn Guard, lang: Lang) -> Outcome {
    if task.admin && !diskmate_actions::is_elevated() {
        return run_elevated(task, journal, &crate::elevated::Shared, lang);
    }
    run_here(task, journal, guard, lang)
}

/// Runs the task in this process.
fn run_here(task: &Task, journal: &Journal, guard: &dyn Guard, lang: Lang) -> Outcome {
    if task.paths.is_empty() {
        return no_paths(lang);
    }
    let result = match &task.action {
        Action::None => Ok(Outcome {
            message: t(
                lang,
                "这一项没有自动操作，请按说明手动处理。",
                "Nothing to run for this item; follow its explanation.",
            ),
            ..Outcome::default()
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
    // The rule itself says its files are regenerated and may be deleted for
    // good, and the confirmation dialog told the user so. Files in use are
    // skipped, never sent to the recycle bin instead.
    let mode = match task.deletion {
        Deletion::Recycle => DeleteMode::RecycleBin,
        Deletion::Permanent => DeleteMode::Permanent(plan.confirm_permanent()),
    };
    let (_, report) = journal.run_delete(Some(&task.rule_id), &plan, mode, guard)?;
    Ok(delete_outcome(
        &task.rule_id,
        task.deletion,
        &diskmate_journal::delete_details(&report),
        lang,
    ))
}

/// What a deletion did, in the UI language.
fn delete_outcome(rule: &str, deletion: Deletion, details: &Details, lang: Lang) -> Outcome {
    for failed in &details.failed {
        tracing::warn!(rule, path = %failed.path.display(), reason = %failed.reason, "delete failed");
    }
    let in_use = details.skipped_in_use.len();
    let failed = details.failed.len();
    let size = format_bytes(details.freed);
    let mut message = match (deletion, lang) {
        (Deletion::Recycle, Lang::Zh) => format!("已移到回收站 {size}。"),
        (Deletion::Recycle, Lang::En) => format!("Moved {size} to the Recycle Bin."),
        (Deletion::Permanent, Lang::Zh) => format!("已直接删除，释放 {size}。"),
        (Deletion::Permanent, Lang::En) => format!("Deleted directly and freed {size}."),
    };
    if in_use > 0 {
        message.push(' ');
        message.push_str(&match lang {
            Lang::Zh => format!("{in_use} 个文件正在使用，已跳过。"),
            Lang::En => format!("Skipped {in_use} files in use."),
        });
    }
    if failed > 0 {
        message.push(' ');
        message.push_str(&match lang {
            Lang::Zh => format!("{failed} 个文件无法删除，详情见日志。"),
            Lang::En => format!("{failed} files could not be deleted; see the log."),
        });
    }
    let (freed, recycled) = match deletion {
        Deletion::Recycle => (0, details.freed),
        Deletion::Permanent => (details.freed, 0),
    };
    Outcome {
        status: if in_use + failed == 0 {
            Status::Done
        } else {
            Status::Partial
        },
        freed,
        recycled,
        skipped_in_use: in_use,
        message,
        needs_admin: false,
    }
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
    let (details, _) = diskmate_journal::command_details(&report);
    let output = &report.output;
    let tail = last_line(&output.stderr).or_else(|| last_line(&output.stdout));
    Ok(command_outcome(&task.rule_id, &details, tail, lang))
}

/// What a command did, in the UI language. `tail` is the last line it
/// printed, shown when it failed.
fn command_outcome(rule: &str, details: &Details, tail: Option<String>, lang: Lang) -> Outcome {
    if details.exit_code != Some(0) {
        tracing::warn!(
            rule,
            exit_code = ?details.exit_code,
            timed_out = details.timed_out,
            detail = ?tail,
            "command failed"
        );
        let reason = match details.exit_code {
            Some(code) if !details.timed_out => match lang {
                Lang::Zh => format!("返回码 {code}"),
                Lang::En => format!("exit code {code}"),
            },
            _ => t(lang, "超时", "timed out"),
        };
        let mut message = match lang {
            Lang::Zh => format!("命令失败（{reason}）。"),
            Lang::En => format!("The command failed ({reason})."),
        };
        if let Some(tail) = tail {
            message.push(' ');
            message.push_str(&tail);
        }
        return Outcome {
            status: if details.freed > 0 {
                Status::Partial
            } else {
                Status::Failed
            },
            freed: details.freed,
            message,
            ..Outcome::default()
        };
    }
    Outcome {
        status: Status::Done,
        freed: details.freed,
        message: match lang {
            Lang::Zh => format!("命令已完成，释放 {}。", format_bytes(details.freed)),
            Lang::En => format!(
                "The command finished and freed {}.",
                format_bytes(details.freed)
            ),
        },
        ..Outcome::default()
    }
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
        ..Outcome::default()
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
    Ok(compact_outcome(freed, lang))
}

fn compact_outcome(freed: u64, lang: Lang) -> Outcome {
    Outcome {
        status: Status::Done,
        freed,
        message: match lang {
            Lang::Zh => format!("虚拟磁盘已压缩，释放 {}。", format_bytes(freed)),
            Lang::En => format!(
                "Compacted the virtual disk and freed {}.",
                format_bytes(freed)
            ),
        },
        ..Outcome::default()
    }
}

fn no_paths(lang: Lang) -> Outcome {
    Outcome {
        message: t(lang, "没有选中的路径。", "No paths selected."),
        ..Outcome::default()
    }
}

/// Runs actions with administrator rights. The app uses the elevated helper
/// ([`crate::elevated::Shared`]); tests substitute a fake.
pub trait Elevator {
    /// Makes sure the helper runs, starting it (UAC prompt) if needed.
    fn ensure(&self) -> Result<(), ClientError>;
    /// Asks the running helper to run rule `rule` on `paths`.
    fn run(&self, rule: &str, paths: &[PathBuf]) -> Result<Response, ClientError>;
}

/// Runs the task through the elevated helper and records it in the journal
/// here, in the user's data folder, like any other action. The journal
/// entry is written before the helper is asked to act.
fn run_elevated(task: &Task, journal: &Journal, elevator: &dyn Elevator, lang: Lang) -> Outcome {
    if task.paths.is_empty() {
        return no_paths(lang);
    }
    let recorded = match &task.action {
        Action::Delete => match task.deletion {
            Deletion::Recycle => diskmate_journal::Action::Recycle,
            Deletion::Permanent => diskmate_journal::Action::DeletePermanently,
        },
        Action::Command { run, .. } => diskmate_journal::Action::Command { run: run.clone() },
        Action::CompactVdisk => diskmate_journal::Action::CompactVdisk,
        // Rules with these actions cannot be marked `admin`.
        Action::None | Action::Migrate => {
            return failed_outcome(
                t(
                    lang,
                    "这一项不能用管理员权限执行。",
                    "This item cannot run with administrator rights.",
                ),
                false,
            )
        }
    };
    if let Err(err) = elevator.ensure() {
        tracing::warn!(rule = %task.rule_id, %err, "the elevated helper is not available");
        return helper_unavailable(&err, lang);
    }
    let mut entry = match journal.begin(Some(&task.rule_id), recorded, task.paths.clone(), 0) {
        Ok(entry) => entry,
        Err(err) => return Outcome::failed(&err, lang),
    };
    let (recorded, outcome) = match elevator.run(&task.rule_id, &task.paths) {
        Ok(Response::Done(result)) => {
            let outcome = elevated_outcome(task, &result, lang);
            entry.size = result.size;
            let RunResult { details, error, .. } = *result;
            let recorded = match error {
                None => Ok(details),
                Some(error) => {
                    entry.details = details;
                    Err(error)
                }
            };
            (recorded, outcome)
        }
        Ok(Response::Refused { reason }) => {
            tracing::warn!(rule = %task.rule_id, %reason, "the helper refused the action");
            let message = match lang {
                Lang::Zh => format!("已拒绝：{reason}"),
                Lang::En => format!("Refused: {reason}"),
            };
            (Err(reason), failed_outcome(message, false))
        }
        Ok(Response::Failed { kind, message }) => {
            let text = match (kind, lang) {
                (FailureKind::Forbidden | FailureKind::UnsafePath, Lang::Zh) => {
                    format!("已拒绝：{message}")
                }
                (FailureKind::Forbidden | FailureKind::UnsafePath, Lang::En) => {
                    format!("Refused: {message}")
                }
                (_, Lang::Zh) => format!("失败：{message}"),
                (_, Lang::En) => format!("Failed: {message}"),
            };
            let needs_admin = kind == FailureKind::NeedsAdmin;
            (Err(message), failed_outcome(text, needs_admin))
        }
        Ok(other) => {
            let message = format!("unexpected answer from the helper: {other:?}");
            (Err(message.clone()), failed_outcome(message, false))
        }
        Err(err) => (Err(err.to_string()), helper_unavailable(&err, lang)),
    };
    if let Err(err) = journal.finish(&mut entry, recorded) {
        tracing::error!(rule = %task.rule_id, %err, "cannot record the end of an elevated action");
    }
    outcome
}

fn failed_outcome(message: String, needs_admin: bool) -> Outcome {
    Outcome {
        message,
        needs_admin,
        ..Outcome::default()
    }
}

/// The outcome of an action the helper ran, in the UI language.
fn elevated_outcome(task: &Task, result: &RunResult, lang: Lang) -> Outcome {
    match &task.action {
        Action::Delete => delete_outcome(&task.rule_id, task.deletion, &result.details, lang),
        Action::Command { .. } => command_outcome(
            &task.rule_id,
            &result.details,
            result.output_tail.clone(),
            lang,
        ),
        _ => compact_outcome(result.details.freed, lang),
    }
}

/// The helper could not be started or reached. Restarting diskmate as
/// administrator stays available as the fallback.
fn helper_unavailable(err: &ClientError, lang: Lang) -> Outcome {
    let message = match (err, lang) {
        (ClientError::Declined, Lang::Zh) => {
            "没有获得管理员权限，未执行。可以再试一次，或以管理员身份重新启动 diskmate。"
                .to_string()
        }
        (ClientError::Declined, Lang::En) => {
            "Administrator rights were not granted; nothing was run. Try again, or restart diskmate as administrator."
                .to_string()
        }
        (_, Lang::Zh) => {
            format!("无法使用提权辅助程序（{err}）：请以管理员身份重新启动 diskmate。")
        }
        (_, Lang::En) => format!(
            "The elevated helper is not available ({err}): restart diskmate as administrator."
        ),
    };
    failed_outcome(message, true)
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
            deletion: Deletion::Recycle,
            paths,
            destination: None,
            admin: false,
        }
    }

    /// A stand-in for the elevated helper.
    struct FakeHelper {
        start: Result<(), fn() -> ClientError>,
        answer: fn() -> Result<Response, ClientError>,
        asked: std::cell::RefCell<Vec<(String, Vec<PathBuf>)>>,
    }

    impl FakeHelper {
        fn answering(answer: fn() -> Result<Response, ClientError>) -> Self {
            FakeHelper {
                start: Ok(()),
                answer,
                asked: Default::default(),
            }
        }
    }

    impl Elevator for FakeHelper {
        fn ensure(&self) -> Result<(), ClientError> {
            self.start.map_err(|e| e())
        }

        fn run(&self, rule: &str, paths: &[PathBuf]) -> Result<Response, ClientError> {
            self.asked
                .borrow_mut()
                .push((rule.to_string(), paths.to_vec()));
            (self.answer)()
        }
    }

    fn admin_task(action: Action, deletion: Deletion) -> Task {
        Task {
            rule_id: "windows-temp".into(),
            deletion,
            admin: true,
            ..task(action, vec![PathBuf::from(r"C:\Windows\Temp\a")])
        }
    }

    #[test]
    fn elevated_deletion_is_recorded_here() {
        let (_dir, journal) = journal();
        let helper = FakeHelper::answering(|| {
            Ok(Response::Done(Box::new(RunResult {
                action: diskmate_journal::Action::DeletePermanently,
                size: 5000,
                details: Details {
                    freed: 4000,
                    skipped_in_use: vec![PathBuf::from(r"C:\Windows\Temp\a\busy")],
                    ..Details::default()
                },
                error: None,
                output_tail: None,
            })))
        });
        let t = admin_task(Action::Delete, Deletion::Permanent);
        let outcome = run_elevated(&t, &journal, &helper, Lang::En);

        assert_eq!(outcome.status, Status::Partial, "{}", outcome.message);
        assert_eq!(outcome.freed, 4000);
        assert_eq!(outcome.skipped_in_use, 1);
        assert!(!outcome.needs_admin);
        // Only the rule id and the paths go to the helper.
        assert_eq!(
            helper.asked.borrow().as_slice(),
            &[("windows-temp".to_string(), t.paths.clone())]
        );
        let entries = journal.recent(10).unwrap();
        assert_eq!(entries.len(), 1);
        let entry = &entries[0];
        assert_eq!(entry.rule.as_deref(), Some("windows-temp"));
        assert_eq!(entry.action, diskmate_journal::Action::DeletePermanently);
        assert_eq!(entry.status, diskmate_journal::Status::Succeeded);
        assert_eq!(entry.size, 5000);
        assert_eq!(entry.details.freed, 4000);
        assert_eq!(entry.paths, t.paths);
    }

    #[test]
    fn elevated_command_failure_is_recorded_as_failed() {
        let (_dir, journal) = journal();
        let helper = FakeHelper::answering(|| {
            Ok(Response::Done(Box::new(RunResult {
                action: diskmate_journal::Action::Command { run: "x".into() },
                size: 0,
                details: Details {
                    exit_code: Some(5),
                    ..Details::default()
                },
                error: Some("the command exited with code 5".into()),
                output_tail: Some("Access is denied.".into()),
            })))
        });
        let t = admin_task(
            Action::Command {
                run: "powercfg /hibernate off".into(),
                timeout_secs: None,
            },
            Deletion::Recycle,
        );
        let outcome = run_elevated(&t, &journal, &helper, Lang::En);
        assert_eq!(outcome.status, Status::Failed);
        assert!(
            outcome.message.contains("exit code 5"),
            "{}",
            outcome.message
        );
        assert!(
            outcome.message.contains("Access is denied."),
            "{}",
            outcome.message
        );
        let entry = &journal.recent(10).unwrap()[0];
        assert!(matches!(
            entry.status,
            diskmate_journal::Status::Failed { .. }
        ));
        assert_eq!(entry.details.exit_code, Some(5));
    }

    #[test]
    fn refusals_are_shown_and_recorded() {
        let (_dir, journal) = journal();
        let helper = FakeHelper::answering(|| {
            Ok(Response::Refused {
                reason: "not a path rule `windows-temp` matches".into(),
            })
        });
        let outcome = run_elevated(
            &admin_task(Action::Delete, Deletion::Permanent),
            &journal,
            &helper,
            Lang::Zh,
        );
        assert_eq!(outcome.status, Status::Failed);
        assert!(outcome.message.starts_with("已拒绝"), "{}", outcome.message);
        assert!(!outcome.needs_admin);
        let entry = &journal.recent(10).unwrap()[0];
        assert!(matches!(
            entry.status,
            diskmate_journal::Status::Failed { .. }
        ));
    }

    #[test]
    fn declined_uac_runs_nothing_and_offers_the_restart() {
        let (_dir, journal) = journal();
        let helper = FakeHelper {
            start: Err(|| ClientError::Declined),
            ..FakeHelper::answering(|| unreachable!("nothing is sent"))
        };
        let outcome = run_elevated(
            &admin_task(Action::Delete, Deletion::Permanent),
            &journal,
            &helper,
            Lang::Zh,
        );
        assert_eq!(outcome.status, Status::Failed);
        assert!(outcome.needs_admin, "the restart button stays as fallback");
        assert!(
            outcome.message.contains("没有获得管理员权限"),
            "{}",
            outcome.message
        );
        assert!(helper.asked.borrow().is_empty());
        assert!(journal.recent(10).unwrap().is_empty(), "nothing ran");
    }

    #[test]
    fn permanent_delete_frees_the_space_at_once() {
        let dir = tempfile::tempdir().unwrap();
        let cache = dir.path().join("cache");
        std::fs::create_dir_all(cache.join("sub")).unwrap();
        std::fs::write(cache.join("a.bin"), vec![0u8; 3000]).unwrap();
        std::fs::write(cache.join("sub/b.bin"), vec![0u8; 2000]).unwrap();
        let (_jdir, journal) = journal();
        let mut t = task(Action::Delete, vec![cache.clone()]);
        t.deletion = Deletion::Permanent;

        let outcome = run(&t, &journal, &NoForbiddenRules, Lang::Zh);
        assert_eq!(outcome.status, Status::Done, "{}", outcome.message);
        assert!(!cache.exists());
        assert!(outcome.freed >= 5000, "{outcome:?}");
        assert_eq!(outcome.recycled, 0);
        assert_eq!(outcome.skipped_in_use, 0);
        assert!(
            outcome.message.starts_with("已直接删除"),
            "{}",
            outcome.message
        );

        // Recorded as a permanent deletion, which cannot be undone.
        let entries = journal.recent(10).unwrap();
        assert_eq!(
            entries[0].action,
            diskmate_journal::Action::DeletePermanently
        );
        assert!(!entries[0].can_undo());
    }

    /// Windows only: elsewhere an open file does not block deletion.
    #[cfg(windows)]
    #[test]
    fn permanent_delete_skips_and_counts_files_in_use() {
        use std::os::windows::fs::OpenOptionsExt;

        let dir = tempfile::tempdir().unwrap();
        let cache = dir.path().join("cache");
        std::fs::create_dir_all(&cache).unwrap();
        std::fs::write(cache.join("free.bin"), vec![0u8; 1000]).unwrap();
        let busy = cache.join("busy.bin");
        std::fs::write(&busy, vec![0u8; 1000]).unwrap();
        // No sharing at all, like a program holding the file open.
        let _lock = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&busy)
            .unwrap();
        let (_jdir, journal) = journal();
        let mut t = task(Action::Delete, vec![cache.clone()]);
        t.deletion = Deletion::Permanent;

        let outcome = run(&t, &journal, &NoForbiddenRules, Lang::En);
        assert_eq!(outcome.status, Status::Partial, "{}", outcome.message);
        assert_eq!(outcome.skipped_in_use, 1);
        assert_eq!(outcome.recycled, 0, "never falls back to the recycle bin");
        assert!(busy.exists());
        assert!(!cache.join("free.bin").exists());
        assert!(
            outcome.message.contains("Skipped 1 files in use"),
            "{}",
            outcome.message
        );
    }

    #[test]
    fn totals_keep_freed_and_recycled_apart() {
        let mut totals = Totals::default();
        totals.add(&Outcome {
            freed: 100,
            ..Outcome::default()
        });
        totals.add(&Outcome {
            recycled: 40,
            skipped_in_use: 2,
            ..Outcome::default()
        });
        totals.add(&Outcome {
            freed: 5,
            skipped_in_use: 1,
            ..Outcome::default()
        });
        assert_eq!(
            totals,
            Totals {
                freed: 105,
                recycled: 40,
                skipped_in_use: 3,
            }
        );
        let both = Outcome {
            freed: 1,
            recycled: 2,
            ..Outcome::default()
        };
        assert_eq!(both.removed(), 3);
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
