//! Connects the Slint window to the scan, the findings and the actions.
//!
//! The window only ever runs on the UI thread. Scans and actions run on
//! worker threads and send their updates back with
//! [`slint::Weak::upgrade_in_event_loop`], so the window never blocks.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use anyhow::Result;
use diskmate_rules::{Action, Deletion, Lang, Resolved};
use diskmate_scan::CancelToken;
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel, Weak};

use diskmate_journal::Journal;
use diskmate_rules::SystemEnvironment;

use crate::exec::{self, t, Task};
use crate::findings::{
    first_sentence, format_bytes, shown_path, total_reclaimable, ActionKind, Finding, Group,
};
use crate::scan_job::{self, Update};
use crate::{history, AppWindow, Card, ExecRow, HistoryRow, PathRow};

/// State shared between the UI thread and the workers.
struct State {
    lang: Lang,
    exclude_dirs: Vec<PathBuf>,
    logs_dir: PathBuf,
    journal_dir: PathBuf,
    /// Rule names by id, for the history page.
    rule_names: HashMap<String, String>,
    findings: Vec<Finding>,
    resolved: Option<Arc<Resolved>>,
    rule_errors: Vec<String>,
    /// Finding shown in the details drawer.
    drawer: Option<usize>,
    /// Migration destination per rule id, as last typed.
    destinations: HashMap<String, String>,
    default_destination: String,
    /// Tasks waiting for the user's confirmation.
    pending: Vec<Task>,
    cancel: Option<CancelToken>,
    /// A scan or actions are running.
    busy: bool,
}

type Shared = Arc<Mutex<State>>;

fn lock(state: &Shared) -> MutexGuard<'_, State> {
    // A panic on another thread must not take the UI down with it.
    state.lock().unwrap_or_else(|e| e.into_inner())
}

/// Settings the window starts with.
pub struct Options {
    pub lang: Lang,
    pub exclude_dirs: Vec<PathBuf>,
    pub logs_dir: PathBuf,
    pub journal_dir: PathBuf,
}

/// The drive Windows is installed on, e.g. `C:\`.
fn system_root() -> PathBuf {
    let drive = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".to_string());
    PathBuf::from(format!("{}\\", drive.trim_end_matches(['\\', '/'])))
}

fn free_space() -> Option<u64> {
    diskmate_actions::available_space(&system_root()).ok()
}

/// Wires up the callbacks of `window`.
pub fn install(window: &AppWindow, options: Options) {
    let default_destination = exec::default_migration_root(&system_root())
        .map(|p| shown_path(&p))
        .unwrap_or_default();
    let state: Shared = Arc::new(Mutex::new(State {
        lang: options.lang,
        exclude_dirs: options.exclude_dirs,
        logs_dir: options.logs_dir,
        journal_dir: options.journal_dir,
        rule_names: scan_job::bundled_rules()
            .0
            .rules()
            .iter()
            .map(|r| (r.id.clone(), r.name.get(options.lang).to_string()))
            .collect(),
        findings: Vec::new(),
        resolved: None,
        rule_errors: Vec::new(),
        drawer: None,
        destinations: HashMap::new(),
        default_destination,
        pending: Vec::new(),
        cancel: None,
        busy: false,
    }));

    window.set_version(env!("CARGO_PKG_VERSION").into());
    window.set_free_space(free_space().map(format_bytes).unwrap_or_default().into());

    let weak = window.as_weak();
    let s = state.clone();
    window.on_start_scan(move || start_scan(&weak, &s));

    let s = state.clone();
    window.on_cancel_scan(move || {
        if let Some(cancel) = &lock(&s).cancel {
            cancel.cancel();
        }
    });

    let weak = window.as_weak();
    let s = state.clone();
    window.on_open_card(move |group, index| {
        if let Some(w) = weak.upgrade() {
            open_drawer(&w, &s, group, index);
        }
    });

    let weak = window.as_weak();
    let s = state.clone();
    window.on_select_card(move |group, index, on| {
        let Some(w) = weak.upgrade() else { return };
        let mut st = lock(&s);
        let Some(i) = finding_at(&st, group, index) else {
            return;
        };
        st.findings[i].selected = on;
        update_totals(&w, &st);
    });

    let weak = window.as_weak();
    let s = state.clone();
    window.on_path_toggled(move |row, on| {
        let Some(w) = weak.upgrade() else { return };
        let mut st = lock(&s);
        let Some(i) = st.drawer else { return };
        let Some(path) = st.findings[i].paths.get_mut(row as usize) else {
            return;
        };
        path.checked = on;
        let row_data = path_row(path);
        w.get_drawer_paths().set_row_data(row as usize, row_data);
        update_drawer_selection(&w, &st.findings[i]);
        refresh_cards(&w, &st);
    });

    let weak = window.as_weak();
    let s = state.clone();
    window.on_clean_safe(move || {
        let Some(w) = weak.upgrade() else { return };
        let mut st = lock(&s);
        let lang = st.lang;
        let tasks: Vec<Task> = st
            .findings
            .iter()
            .filter(|f| f.group == Group::Safe && f.selected && f.runnable())
            .map(|f| Task::from_finding(f, lang, None))
            .collect();
        let size: u64 = st
            .findings
            .iter()
            .filter(|f| f.group == Group::Safe && f.selected)
            .filter_map(Finding::chosen_size)
            .sum();
        ask_confirmation(&w, &mut st, tasks, Some(size));
    });

    let weak = window.as_weak();
    let s = state.clone();
    window.on_run_drawer(move || {
        let Some(w) = weak.upgrade() else { return };
        let mut st = lock(&s);
        let Some(i) = st.drawer else { return };
        let destination = w.get_drawer_destination().trim().to_string();
        let rule_id = st.findings[i].rule.id.clone();
        st.destinations.insert(rule_id, destination.clone());
        let finding = &st.findings[i];
        let destination = (finding.kind == ActionKind::Migrate).then(|| PathBuf::from(destination));
        let task = Task::from_finding(finding, st.lang, destination);
        let size = finding.chosen_size();
        ask_confirmation(&w, &mut st, vec![task], size);
    });

    let weak = window.as_weak();
    let s = state.clone();
    window.on_confirm_accepted(move || start_actions(&weak, &s));

    window.on_restart_admin(restart_as_admin);

    let s = state.clone();
    window.on_open_logs(move || open_folder(&lock(&s).logs_dir));

    let weak = window.as_weak();
    let s = state.clone();
    window.on_open_history(move || {
        if let Some(w) = weak.upgrade() {
            w.set_history_message(SharedString::new());
            load_history(&w, &s);
        }
    });

    let weak = window.as_weak();
    let s = state;
    window.on_undo(move |id| undo(&weak, &s, id.to_string()));
}

fn open_folder(path: &Path) {
    if let Err(err) = std::process::Command::new("explorer.exe").arg(path).spawn() {
        tracing::warn!(path = %path.display(), %err, "cannot open folder");
    }
}

/// Index into `findings` of the `index`-th card of `group`.
fn finding_at(st: &State, group: i32, index: i32) -> Option<usize> {
    let group = Group::from_index(group)?;
    st.findings
        .iter()
        .enumerate()
        .filter(|(_, f)| f.group == group)
        .map(|(i, _)| i)
        .nth(usize::try_from(index).ok()?)
}

fn card(finding: &Finding, lang: Lang) -> Card {
    // Where the space taken and the space freed differ, the card says so
    // instead of summing up the explanation.
    let summary = finding
        .note(lang)
        .unwrap_or_else(|| first_sentence(finding.rule.explain.get(lang)).to_string());
    Card {
        name: finding.rule.name.get(lang).into(),
        summary: summary.into(),
        size: format_bytes(finding.total).into(),
        selectable: finding.group == Group::Safe && finding.actionable,
        selected: finding.selected,
        actionable: finding.actionable,
        deletion: finding.deletion_index(),
    }
}

fn path_row(path: &crate::findings::FoundPath) -> PathRow {
    PathRow {
        path: shown_path(&path.path).into(),
        size: path.size.map(format_bytes).unwrap_or_default().into(),
        checked: path.checked,
        blocked: path.blocked,
    }
}

fn model<T: Clone + 'static>(items: Vec<T>) -> ModelRc<T> {
    ModelRc::new(VecModel::from(items))
}

fn refresh_cards(w: &AppWindow, st: &State) {
    let cards = |group: Group| {
        model(
            st.findings
                .iter()
                .filter(|f| f.group == group)
                .map(|f| card(f, st.lang))
                .collect(),
        )
    };
    w.set_safe_cards(cards(Group::Safe));
    w.set_migrate_cards(cards(Group::Migrate));
    w.set_confirm_cards(cards(Group::Confirm));
    update_totals(w, st);
}

fn update_totals(w: &AppWindow, st: &State) {
    let reclaimable = total_reclaimable(&st.findings);
    let safe = st
        .findings
        .iter()
        .filter(|f| f.group == Group::Safe && f.selected);
    let chosen: u64 = safe.clone().filter_map(Finding::chosen_size).sum();
    w.set_reclaimable(format_bytes(reclaimable).into());
    w.set_safe_chosen(format_bytes(chosen).into());
    w.set_safe_runnable(safe.into_iter().any(Finding::runnable));
}

fn open_drawer(w: &AppWindow, state: &Shared, group: i32, index: i32) {
    let mut st = lock(state);
    let Some(i) = finding_at(&st, group, index) else {
        return;
    };
    st.drawer = Some(i);
    let lang = st.lang;
    let destination = st
        .destinations
        .get(&st.findings[i].rule.id)
        .cloned()
        .unwrap_or_else(|| st.default_destination.clone());
    let f = &st.findings[i];
    w.set_drawer_name(f.rule.name.get(lang).into());
    let explain = match f.note(lang) {
        Some(note) => format!("{}\n\n{note}", f.rule.explain.get(lang)),
        None => f.rule.explain.get(lang).to_string(),
    };
    w.set_drawer_explain(explain.into());
    w.set_drawer_size(format_bytes(f.total).into());
    w.set_drawer_action(f.kind.index());
    w.set_drawer_deletion(f.deletion_index());
    w.set_drawer_command(match &f.rule.action {
        Action::Command { run, .. } => run.as_str().into(),
        _ => SharedString::new(),
    });
    w.set_drawer_per_path(f.kind.per_path());
    w.set_drawer_actionable(f.actionable);
    w.set_drawer_paths(model(f.paths.iter().map(path_row).collect()));
    w.set_drawer_destination(destination.into());
    update_drawer_selection(w, f);
    w.set_drawer_open(true);
}

fn update_drawer_selection(w: &AppWindow, f: &Finding) {
    // Only shown for actions on single paths, whose size is always known.
    w.set_drawer_chosen(format_bytes(f.chosen_size().unwrap_or(0)).into());
    w.set_drawer_runnable(f.runnable());
}

/// `size` is the space expected to be freed, `None` when it is only known
/// afterwards.
fn ask_confirmation(w: &AppWindow, st: &mut State, tasks: Vec<Task>, size: Option<u64>) {
    if tasks.is_empty() || st.busy {
        return;
    }
    let lang = st.lang;
    let mut lines = vec![match (lang, size) {
        (Lang::Zh, Some(size)) => format!(
            "将处理 {} 项，预计释放 {}。",
            tasks.len(),
            format_bytes(size)
        ),
        (Lang::Zh, None) => format!("将处理 {} 项，能释放多少要执行后才知道。", tasks.len()),
        (Lang::En, Some(size)) => format!(
            "{} item(s) will be processed, freeing about {}.",
            tasks.len(),
            format_bytes(size)
        ),
        (Lang::En, None) => format!(
            "{} item(s) will be processed; how much is freed is only known afterwards.",
            tasks.len()
        ),
    }];
    let deletes = |deletion: Deletion| {
        tasks
            .iter()
            .any(|t| t.action == Action::Delete && t.deletion == deletion)
    };
    if deletes(Deletion::Permanent) {
        lines.push(t(
            lang,
            "缓存和临时文件会直接删除，不进回收站，空间立即释放；需要时会自动重新生成。正在使用的文件会跳过。",
            "Caches and temporary files are deleted directly, not moved to the Recycle Bin, so the space is freed at once; they are regenerated when needed. Files in use are skipped.",
        ));
    }
    if deletes(Deletion::Recycle) {
        lines.push(t(
            lang,
            "其他删除的文件会移到回收站，可以还原。",
            "Other deleted files go to the Recycle Bin and can be restored.",
        ));
    }
    // No prompt when running as administrator or the helper is still up.
    if !diskmate_actions::is_elevated() && !crate::elevated::is_running() {
        let admin: Vec<&str> = tasks
            .iter()
            .filter(|t| t.admin)
            .map(|t| t.name.as_str())
            .collect();
        if !admin.is_empty() {
            lines.push(match lang {
                Lang::Zh => format!(
                    "「{}」需要管理员权限：开始后 Windows 会弹出一次授权窗口。",
                    admin.join("」「")
                ),
                Lang::En => format!(
                    "\"{}\" need(s) administrator rights: Windows asks once when they start.",
                    admin.join("\", \"")
                ),
            });
        }
    }
    for task in &tasks {
        match &task.action {
            Action::Command { run, .. } => lines.push(match lang {
                Lang::Zh => format!("「{}」会运行命令：{run}", task.name),
                Lang::En => format!("\"{}\" runs: {run}", task.name),
            }),
            Action::Migrate => {
                let dest = task
                    .destination
                    .as_ref()
                    .map(|d| shown_path(d))
                    .unwrap_or_default();
                lines.push(match lang {
                    Lang::Zh => format!("选中的文件夹会迁移到 {dest}，原位置留下目录链接。"),
                    Lang::En => format!(
                        "The ticked folders move to {dest}; a link is left in the old place."
                    ),
                });
            }
            Action::CompactVdisk => lines.push(t(
                lang,
                "压缩虚拟磁盘前请先退出 Docker Desktop，或运行 wsl --shutdown。",
                "Quit Docker Desktop or run wsl --shutdown before compacting.",
            )),
            Action::None | Action::Delete => {}
        }
    }
    st.pending = tasks;
    w.set_confirm_message(lines.join("\n").into());
    w.set_confirm_open(true);
}

fn start_scan(weak: &Weak<AppWindow>, state: &Shared) {
    let Some(w) = weak.upgrade() else { return };
    let mut st = lock(state);
    if st.busy {
        return;
    }
    st.busy = true;
    st.drawer = None;
    let cancel = CancelToken::new();
    st.cancel = Some(cancel.clone());
    let excludes = st.exclude_dirs.clone();
    let lang = st.lang;
    drop(st);

    w.set_drawer_open(false);
    w.set_page(0);
    w.set_scan_error(SharedString::new());
    w.set_scanning(true);
    w.set_resolving(true);
    w.set_scan_progress(0.0);
    w.set_scan_found(format_bytes(0).into());
    w.set_scan_current(SharedString::new());
    w.set_free_space(free_space().map(format_bytes).unwrap_or_default().into());

    let weak = weak.clone();
    let state = state.clone();
    std::thread::spawn(move || {
        let mut last = Instant::now() - Duration::from_secs(1);
        let progress_weak = weak.clone();
        let outcome = scan_job::run(&excludes, &cancel, |update| {
            // At most ~12 updates a second reach the UI thread; the last
            // measurement and the start of the analysis always do.
            let must_show = matches!(update, Update::Measuring { fraction, .. } if fraction >= 1.0)
                || update == Update::AnalyzingComponentStore;
            if !must_show && last.elapsed() < Duration::from_millis(80) {
                return;
            }
            last = Instant::now();
            let _ = progress_weak.upgrade_in_event_loop(move |w| match update {
                Update::Resolving => w.set_resolving(true),
                Update::Measuring {
                    fraction,
                    found,
                    current,
                } => {
                    w.set_resolving(false);
                    w.set_scan_progress(fraction);
                    w.set_scan_found(format_bytes(found).into());
                    w.set_scan_current(shown_path(&current).into());
                }
                Update::AnalyzingComponentStore => {
                    w.set_resolving(false);
                    w.set_scan_current(
                        t(
                            lang,
                            "正在用 DISM 分析系统组件存储能释放多少空间，可能要几分钟…",
                            "Asking DISM how much the component store can free; this can take a few minutes…",
                        )
                        .into(),
                    );
                }
            });
        });
        let _ = weak.upgrade_in_event_loop(move |w| {
            let mut st = lock(&state);
            st.busy = false;
            st.cancel = None;
            w.set_scanning(false);
            match outcome {
                Some(outcome) => {
                    st.findings = outcome.findings;
                    st.resolved = Some(outcome.resolved);
                    st.rule_errors = outcome.rule_errors;
                    let notice = if st.rule_errors.is_empty() {
                        String::new()
                    } else {
                        match st.lang {
                            Lang::Zh => format!(
                                "有 {} 条规则读取失败，已跳过，详情见日志。",
                                st.rule_errors.len()
                            ),
                            Lang::En => format!(
                                "{} rule(s) could not be read and were skipped; see the log.",
                                st.rule_errors.len()
                            ),
                        }
                    };
                    w.set_notice(notice.into());
                    refresh_cards(&w, &st);
                    w.set_page(1);
                }
                None => w.set_page(0),
            }
        });
    });
}

fn start_actions(weak: &Weak<AppWindow>, state: &Shared) {
    let Some(w) = weak.upgrade() else { return };
    let mut st = lock(state);
    if st.busy || st.pending.is_empty() {
        return;
    }
    let Some(resolved) = st.resolved.clone() else {
        return;
    };
    st.busy = true;
    st.drawer = None;
    let tasks = std::mem::take(&mut st.pending);
    let lang = st.lang;
    let journal_dir = st.journal_dir.clone();
    drop(st);

    let rows: Vec<ExecRow> = tasks
        .iter()
        .map(|task| ExecRow {
            name: task.name.as_str().into(),
            status: 0,
            message: SharedString::new(),
            freed: SharedString::new(),
            recycled: false,
        })
        .collect();
    w.set_drawer_open(false);
    w.set_exec_rows(model(rows));
    w.set_exec_running(true);
    w.set_exec_progress(0.0);
    w.set_exec_freed(format_bytes(0).into());
    w.set_exec_recycled(format_bytes(0).into());
    w.set_exec_skipped(0);
    w.set_exec_free_change(SharedString::new());
    w.set_exec_needs_admin(false);
    w.set_page(2);

    let weak = weak.clone();
    let state = state.clone();
    std::thread::spawn(move || {
        let before = free_space();
        let journal = Journal::open(&journal_dir);
        if let Err(err) = &journal {
            tracing::error!(%err, "cannot open the journal; no action will run");
        }
        let count = tasks.len();
        let mut totals = exec::Totals::default();
        let mut needs_admin = false;
        for (i, task) in tasks.iter().enumerate() {
            let _ = weak.upgrade_in_event_loop(move |w| {
                let rows = w.get_exec_rows();
                if let Some(mut row) = rows.row_data(i) {
                    row.status = 1;
                    rows.set_row_data(i, row);
                }
            });
            tracing::info!(rule = %task.rule_id, paths = task.paths.len(), "running action");
            let outcome = match &journal {
                Ok(journal) => exec::run(task, journal, resolved.as_ref(), lang),
                Err(err) => exec::Outcome {
                    message: exec::describe_error(err, lang),
                    ..exec::Outcome::default()
                },
            };
            tracing::info!(
                rule = %task.rule_id,
                status = ?outcome.status,
                freed = outcome.freed,
                recycled = outcome.recycled,
                skipped_in_use = outcome.skipped_in_use,
                message = %outcome.message,
                "action finished"
            );
            totals.add(&outcome);
            needs_admin |= outcome.needs_admin;
            let progress = (i + 1) as f32 / count as f32;
            let _ = weak.upgrade_in_event_loop(move |w| {
                let rows = w.get_exec_rows();
                if let Some(mut row) = rows.row_data(i) {
                    row.status = outcome.status.index();
                    row.freed = match outcome.removed() {
                        0 => SharedString::new(),
                        bytes => format_bytes(bytes).into(),
                    };
                    row.recycled = outcome.recycled > 0;
                    row.message = outcome.message.into();
                    rows.set_row_data(i, row);
                }
                w.set_exec_progress(progress);
                w.set_exec_freed(format_bytes(totals.freed).into());
                w.set_exec_recycled(format_bytes(totals.recycled).into());
                w.set_exec_skipped(i32::try_from(totals.skipped_in_use).unwrap_or(i32::MAX));
            });
        }
        let after = free_space();
        let _ = weak.upgrade_in_event_loop(move |w| {
            lock(&state).busy = false;
            let change = match (before, after) {
                (Some(before), Some(after)) if after >= before => {
                    format!("+{}", format_bytes(after - before))
                }
                (Some(before), Some(after)) => format!("-{}", format_bytes(before - after)),
                _ => String::new(),
            };
            w.set_exec_free_change(change.into());
            w.set_free_space(after.map(format_bytes).unwrap_or_default().into());
            w.set_exec_needs_admin(needs_admin);
            w.set_exec_running(false);
        });
    });
}

/// Starts a new elevated copy of diskmate (after the UAC prompt) and closes
/// this one. Does nothing when the user declines the prompt.
fn restart_as_admin() {
    std::thread::spawn(|| {
        if let Err(err) = try_restart_as_admin() {
            tracing::warn!(error = %format!("{err:#}"), "cannot restart as administrator");
        }
    });
}

fn try_restart_as_admin() -> Result<()> {
    let exe = std::env::current_exe()?;
    let exe = exe.display().to_string().replace('\'', "''");
    let status = std::process::Command::new("powershell.exe")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            &format!("Start-Process -FilePath '{exe}' -Verb RunAs"),
        ])
        .status()?;
    if !status.success() {
        anyhow::bail!("the elevated start was cancelled or failed ({status})");
    }
    slint::invoke_from_event_loop(|| {
        let _ = slint::quit_event_loop();
    })?;
    Ok(())
}

fn history_row(row: history::Row) -> HistoryRow {
    HistoryRow {
        id: row.id.into(),
        when: row.when.into(),
        name: row.name.into(),
        action: row.action,
        paths: row.paths.into(),
        size: row.size.into(),
        status: row.status,
        detail: row.detail.into(),
        can_undo: row.can_undo,
        undone: row.undone,
    }
}

/// Reads the newest journal entries into the history page. The files are
/// small, so this runs on the UI thread.
fn load_history(w: &AppWindow, state: &Shared) {
    let st = lock(state);
    let entries = Journal::open(&st.journal_dir).and_then(|j| j.recent(history::LIMIT));
    match entries {
        Ok(entries) => {
            let rows = history::rows(&entries, &st.rule_names, history::now_ms(), st.lang);
            w.set_history_rows(model(rows.into_iter().map(history_row).collect()));
        }
        Err(err) => {
            tracing::warn!(%err, "cannot read the journal");
            w.set_history_rows(model(Vec::new()));
            w.set_history_message(exec::describe_error(&err, st.lang).into());
        }
    }
}

/// Undoes a journal entry on a worker thread, then reloads the page.
fn undo(weak: &Weak<AppWindow>, state: &Shared, id: String) {
    let Some(w) = weak.upgrade() else { return };
    let mut st = lock(state);
    if st.busy {
        return;
    }
    st.busy = true;
    let lang = st.lang;
    let journal_dir = st.journal_dir.clone();
    let resolved = st.resolved.clone();
    drop(st);
    w.set_history_busy(true);
    w.set_history_message(t(lang, "正在撤销…", "Undoing…").into());

    let weak = weak.clone();
    let state = state.clone();
    std::thread::spawn(move || {
        // Forbidden paths are refused during an undo too.
        let resolved = resolved
            .unwrap_or_else(|| Arc::new(scan_job::bundled_rules().0.resolve(&SystemEnvironment)));
        let result = Journal::open(&journal_dir).and_then(|j| j.undo(&id, resolved.as_ref()));
        let message = match &result {
            Ok(entry) => match &entry.undo_error {
                None => t(lang, "已撤销。", "Undone."),
                Some(error) => match lang {
                    Lang::Zh => format!("撤销没有完全成功：{error}"),
                    Lang::En => format!("The undo did not fully work: {error}"),
                },
            },
            Err(err) => exec::describe_error(err, lang),
        };
        tracing::info!(%id, %message, "undo finished");
        let _ = weak.upgrade_in_event_loop(move |w| {
            lock(&state).busy = false;
            w.set_history_busy(false);
            load_history(&w, &state);
            w.set_history_message(message.into());
            w.set_free_space(free_space().map(format_bytes).unwrap_or_default().into());
        });
    });
}
