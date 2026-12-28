//! Connects the Slint window to the scan, the findings and the actions.
//!
//! The window only ever runs on the UI thread. Scans and actions run on
//! worker threads and send their updates back with
//! [`slint::Weak::upgrade_in_event_loop`], so the window never blocks.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime};

use anyhow::Result;
use diskmate_rules::{Action, Deletion, Lang, Resolved};
use diskmate_scan::CancelToken;
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel, Weak};

use diskmate_growth::SnapshotStore;
use diskmate_journal::Journal;
use diskmate_rules::SystemEnvironment;

use crate::component_store::Unavailable;
use crate::exec::{self, t, Task};
use crate::findings::{
    format_bytes, shown_path, split_bytes, ActionKind, Category, Finding, Group, Reclaim,
};
use crate::scan_job::{self, Update};
use crate::space;
use crate::{
    history, AppWindow, Card, CategoryChip, ExecRow, HistoryRow, LegendItem, PathRow, Segment,
};

/// Progress updates reach the window at most this often (20 a second).
const PROGRESS_INTERVAL: Duration = Duration::from_millis(50);

/// State shared between the UI thread and the workers.
struct State {
    lang: Lang,
    exclude_dirs: Vec<PathBuf>,
    logs_dir: PathBuf,
    journal_dir: PathBuf,
    /// Where each scan leaves a snapshot of the drive for growth tracking.
    snapshots: SnapshotStore,
    /// Rule names by id, for the history page.
    rule_names: HashMap<String, String>,
    findings: Vec<Finding>,
    resolved: Option<Arc<Resolved>>,
    rule_errors: Vec<String>,
    /// Finding shown in the details drawer.
    drawer: Option<usize>,
    /// Its path ticks when the drawer opened, restored on "Cancel".
    drawer_ticks: Vec<bool>,
    /// Category the results list is filtered to.
    filter: Option<Category>,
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
    pub snapshots: SnapshotStore,
}

/// The drive Windows is installed on, e.g. `C:\`.
pub(crate) fn system_root() -> PathBuf {
    let drive = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".to_string());
    PathBuf::from(format!("{}\\", drive.trim_end_matches(['\\', '/'])))
}

fn free_space() -> Option<u64> {
    diskmate_actions::available_space(&system_root()).ok()
}

/// Wires up the callbacks of `window`.
pub fn install(window: &AppWindow, options: Options) {
    space::install(window, options.lang, options.exclude_dirs.clone());
    let default_destination = exec::default_migration_root(&system_root())
        .map(|p| shown_path(&p))
        .unwrap_or_default();
    let state: Shared = Arc::new(Mutex::new(State {
        lang: options.lang,
        exclude_dirs: options.exclude_dirs,
        logs_dir: options.logs_dir,
        journal_dir: options.journal_dir,
        snapshots: options.snapshots,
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
        drawer_ticks: Vec::new(),
        filter: None,
        destinations: HashMap::new(),
        default_destination,
        pending: Vec::new(),
        cancel: None,
        busy: false,
    }));

    window.set_version(env!("CARGO_PKG_VERSION").into());
    // Models the window keeps for its whole life, updated in place so that
    // the ring segments animate between values.
    window.set_scan_segments(model(empty_segments()));
    window.set_result_segments(model(empty_segments()));
    window.set_exec_segments(model(empty_segments()));
    window.set_chips(model(chips(None)));
    window.set_cards(ModelRc::new(VecModel::<Card>::default()));
    show_disk(window);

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
    window.on_open_card(move |id| {
        if let Some(w) = weak.upgrade() {
            open_drawer(&w, &mut lock(&s), id as usize);
        }
    });

    let weak = window.as_weak();
    let s = state.clone();
    window.on_toggle_card(move |id| {
        let Some(w) = weak.upgrade() else { return };
        let mut st = lock(&s);
        let i = id as usize;
        let Some(f) = st.findings.get_mut(i) else {
            return;
        };
        if f.cleaned() {
            return;
        }
        // An item that needs confirming is ticked from its details, and so
        // is one whose paths are all unticked (left from an earlier clean).
        let nothing_ticked = f.kind.per_path() && f.chosen_paths().is_empty();
        if !f.selected && (nothing_ticked || f.group == Group::Confirm && !f.confirmed) {
            open_drawer(&w, &mut st, i);
            return;
        }
        f.selected = !f.selected;
        refresh_results(&w, &st);
    });

    let weak = window.as_weak();
    let s = state.clone();
    window.on_set_filter(move |category| {
        let Some(w) = weak.upgrade() else { return };
        let mut st = lock(&s);
        let picked = Category::ALL.get(category as usize).copied();
        st.filter = if st.filter == picked { None } else { picked };
        w.set_filter(st.filter.map_or(-1, |c| c.index() as i32));
        refresh_results(&w, &st);
    });

    let weak = window.as_weak();
    let s = state.clone();
    window.on_path_toggled(move |row, on| {
        let Some(w) = weak.upgrade() else { return };
        let mut st = lock(&s);
        let lang = st.lang;
        let Some(i) = st.drawer else { return };
        let Some(path) = st.findings[i].paths.get_mut(row as usize) else {
            return;
        };
        if path.blocked {
            return;
        }
        path.checked = on;
        let row_data = path_row(path, lang, SystemTime::now());
        w.get_drawer_paths().set_row_data(row as usize, row_data);
        update_drawer_selection(&w, &st.findings[i], st.lang);
    });

    let weak = window.as_weak();
    let s = state.clone();
    window.on_drawer_cancel(move || {
        let Some(w) = weak.upgrade() else { return };
        let mut st = lock(&s);
        if let Some(i) = st.drawer.take() {
            let ticks = std::mem::take(&mut st.drawer_ticks);
            for (path, checked) in st.findings[i].paths.iter_mut().zip(ticks) {
                path.checked = checked;
            }
        }
        w.set_drawer_open(false);
        refresh_results(&w, &st);
    });

    let weak = window.as_weak();
    let s = state.clone();
    window.on_drawer_accept(move || {
        let Some(w) = weak.upgrade() else { return };
        let mut st = lock(&s);
        let Some(i) = st.drawer else { return };
        if st.findings[i].kind == ActionKind::Migrate {
            // Moving runs right away, after the confirmation dialog.
            let destination = w.get_drawer_destination().trim().to_string();
            let rule_id = st.findings[i].rule.id.clone();
            st.destinations.insert(rule_id, destination.clone());
            let finding = &st.findings[i];
            let task = Task::from_finding(finding, st.lang, Some(PathBuf::from(destination)));
            let size = finding.chosen_size();
            ask_confirmation(&w, &mut st, vec![task], size);
            return;
        }
        let f = &mut st.findings[i];
        f.selected = f.runnable();
        if f.group == Group::Confirm && f.selected {
            f.confirmed = true;
        }
        st.drawer = None;
        st.drawer_ticks.clear();
        w.set_drawer_open(false);
        refresh_results(&w, &st);
    });

    let weak = window.as_weak();
    let s = state.clone();
    window.on_clean(move || {
        let Some(w) = weak.upgrade() else { return };
        let mut st = lock(&s);
        let lang = st.lang;
        let chosen: Vec<&Finding> = st.findings.iter().filter(|f| cleans(f)).collect();
        let tasks: Vec<Task> = chosen
            .iter()
            .map(|f| Task::from_finding(f, lang, None))
            .collect();
        let size: Option<u64> = chosen
            .iter()
            .map(|f| f.chosen_size())
            .try_fold(0u64, |sum, size| size.map(|s| sum.saturating_add(s)));
        ask_confirmation(&w, &mut st, tasks, size);
    });

    let weak = window.as_weak();
    let s = state.clone();
    window.on_confirm_accepted(move || start_actions(&weak, &s));

    // "Details" on the space map: the rule's details on the results page.
    let weak = window.as_weak();
    let s = state.clone();
    window.on_map_rule(move |class| {
        let Some(w) = weak.upgrade() else { return };
        let Some(id) = space::rule_id(class) else {
            return;
        };
        let mut st = lock(&s);
        if let Some(i) = st.findings.iter().position(|f| f.rule.id == id) {
            w.set_page(1);
            open_drawer(&w, &mut st, i);
        }
    });

    window.on_restart_admin(restart_as_admin);

    // After cleaning, back to the results with what is left, so that the
    // rest can be cleaned without a new scan.
    let weak = window.as_weak();
    let s = state.clone();
    window.on_finish(move || {
        let Some(w) = weak.upgrade() else { return };
        show_disk(&w);
        let st = lock(&s);
        if st.findings.is_empty() {
            w.set_page(0);
        } else {
            refresh_results(&w, &st);
            w.set_page(1);
        }
    });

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

fn model<T: Clone + 'static>(items: Vec<T>) -> ModelRc<T> {
    ModelRc::new(VecModel::from(items))
}

/// Replaces the rows of a model the window keeps, row by row, so that
/// unchanged rows stay as they are and changed ones animate.
fn update_rows<T: Clone + PartialEq + 'static>(model: &ModelRc<T>, rows: Vec<T>) {
    if model.row_count() != rows.len() {
        if let Some(vec) = model.as_any().downcast_ref::<VecModel<T>>() {
            vec.set_vec(rows);
        }
        return;
    }
    for (i, row) in rows.into_iter().enumerate() {
        if model.row_data(i).as_ref() != Some(&row) {
            model.set_row_data(i, row);
        }
    }
}

/// Reads the system drive's free space again for the home page.
pub fn refresh_disk(w: &AppWindow) {
    show_disk(w);
}

/// Free and used space of the system drive, for the home page.
fn show_disk(w: &AppWindow) {
    let space = diskmate_actions::disk_space(&system_root()).ok();
    let (free, total) = space.unwrap_or((0, 0));
    let (number, unit) = match space {
        Some(_) => split_bytes(free),
        None => ("—".to_string(), String::new()),
    };
    w.set_free_number(number.into());
    w.set_free_unit(unit.into());
    let used = total.saturating_sub(free);
    w.set_disk_used(space.map(|_| format_bytes(used)).unwrap_or_default().into());
    w.set_disk_total(
        space
            .map(|_| format_bytes(total))
            .unwrap_or_default()
            .into(),
    );
    let fraction = if total > 0 {
        used as f32 / total as f32
    } else {
        0.0
    };
    w.set_disk_segments(model(vec![Segment {
        start: 0.0,
        length: fraction,
        category: -1,
    }]));
}

fn empty_segments() -> Vec<Segment> {
    Category::ALL
        .iter()
        .map(|c| Segment {
            start: 0.0,
            length: 0.0,
            category: c.index() as i32,
        })
        .collect()
}

/// Ring segments for amounts per category: each takes its share of
/// `scale` (the part of the circle to fill), one after the other.
fn segments(amounts: &[u64; Category::COUNT], scale: f32) -> Vec<Segment> {
    let total: u64 = amounts.iter().sum();
    let mut start = 0.0;
    Category::ALL
        .iter()
        .map(|c| {
            let length = if total > 0 {
                amounts[c.index()] as f32 / total as f32 * scale
            } else {
                0.0
            };
            let segment = Segment {
                start,
                length,
                category: c.index() as i32,
            };
            start += length;
            segment
        })
        .collect()
}

/// The category labels under the ring. With a scan update, they show which
/// categories are done and what each found.
fn chips(scan: Option<(&[u64; Category::COUNT], Category, bool)>) -> Vec<CategoryChip> {
    Category::ALL
        .iter()
        .map(|c| {
            let (state, size) = match scan {
                None => (0, String::new()),
                Some((found, current, finished)) => {
                    let state = if finished || c.index() < current.index() {
                        2
                    } else if *c == current {
                        1
                    } else {
                        0
                    };
                    (state, format_bytes(found[c.index()]))
                }
            };
            CategoryChip {
                category: c.index() as i32,
                state,
                size: size.into(),
            }
        })
        .collect()
}

/// Group index of the items cleaned in this session, shown last.
const CLEANED_GROUP: i32 = 3;

/// Group index used by the results list: safe, needs confirming, better
/// moved, in the order the list shows them.
fn ui_group(group: Group) -> i32 {
    match group {
        Group::Safe => 0,
        Group::Confirm => 1,
        Group::Migrate => 2,
    }
}

/// How an item is handled, as `Card.how` in the UI.
fn how(f: &Finding) -> i32 {
    match f.kind {
        ActionKind::None => 0,
        ActionKind::Delete => match f.rule.deletion {
            Deletion::Permanent => 1,
            Deletion::Recycle => 2,
        },
        ActionKind::Command => 3,
        ActionKind::Compact => 4,
        ActionKind::Migrate => 5,
    }
}

/// Icon of an item (see `Icons.item` in theme.slint).
fn item_icon(f: &Finding) -> i32 {
    let id = f.rule.id.as_str();
    let has = |words: &[&str]| words.iter().any(|w| id.contains(w));
    if has(&["npm", "pip", "gradle", "maven", "nuget", "node-modules"]) {
        5
    } else if has(&["thumbnail"]) {
        6
    } else if has(&["crash", "error-report"]) {
        7
    } else if has(&["temp"]) {
        8
    } else if has(&["download", "delivery", "update"]) {
        9
    } else if has(&["winsxs"]) {
        10
    } else if has(&["vdisk"]) {
        11
    } else if has(&["hibernation"]) {
        12
    } else if has(&["recycle"]) {
        13
    } else if has(&["windows-old", "large-files"]) {
        14
    } else {
        f.category().index() as i32
    }
}

/// Whether "clean selected" covers the finding.
fn cleans(f: &Finding) -> bool {
    f.selected && f.kind != ActionKind::Migrate && f.runnable()
}

/// How the last cleaning ended, as `Card.state` in the UI: 0 not cleaned
/// yet, 1 cleaned, 2 partly cleaned (something is left), 3 failed.
fn run_state(f: &Finding) -> i32 {
    match &f.last_run {
        None => 0,
        Some(_) if f.cleaned() => 1,
        Some(run) if run.status == exec::Status::Failed => 3,
        Some(_) => 2,
    }
}

/// Space a ticked finding frees, when known.
fn chosen_known(f: &Finding) -> u64 {
    if cleans(f) {
        f.chosen_size().unwrap_or(0)
    } else {
        0
    }
}

fn card(f: &Finding, id: usize, header: i32, max_total: u64, elevated: bool, lang: Lang) -> Card {
    // The figure is what it frees with the current ticks, or what it could
    // free when it is not ticked; what it takes when neither is known.
    let frees = if f.selected {
        f.chosen_size()
    } else {
        match f.reclaim {
            Reclaim::Measured | Reclaim::Analyzed(_) => Some(f.reclaimable()),
            _ => None,
        }
    };
    let state = run_state(f);
    let removed = f.last_run.as_ref().map_or(0, |run| run.removed);
    let (size, size_kind) = match frees {
        _ if state == 1 && f.kind == ActionKind::Migrate => (removed, 7),
        _ if state == 1 => (removed, 6),
        _ if f.kind == ActionKind::Migrate => (f.total, 5),
        Some(_) if !f.actionable => (f.total, 0),
        Some(bytes) if bytes < f.total => (bytes, 1),
        Some(bytes) => (bytes, 0),
        None => match f.reclaim {
            Reclaim::AfterAction if f.kind == ActionKind::Compact => (f.total, 2),
            Reclaim::Unavailable(Unavailable::NeedsAdmin) => (f.total, 3),
            _ => (f.total, 4),
        },
    };
    let bar = if max_total > 0 {
        (f.total as f64 / max_total as f64).sqrt() as f32
    } else {
        0.0
    };
    Card {
        id: id as i32,
        header,
        name: f.rule.name.get(lang).into(),
        category: f.category().index() as i32,
        icon: item_icon(f),
        how: how(f),
        checkable: f.actionable
            && state != 1
            && !matches!(f.kind, ActionKind::Migrate | ActionKind::None),
        checked: f.selected,
        confirmed: f.group == Group::Confirm && f.confirmed && f.selected,
        admin: f.rule.admin && !elevated,
        size: format_bytes(size).into(),
        size_kind,
        used: format_bytes(f.total).into(),
        bar,
        state,
        note: f
            .last_run
            .as_ref()
            .map(|run| run.message.as_str())
            .unwrap_or_default()
            .into(),
    }
}

/// Rebuilds everything on the results page from the findings.
fn refresh_results(w: &AppWindow, st: &State) {
    let elevated = diskmate_actions::is_elevated();
    let max_total = st.findings.iter().map(|f| f.total).max().unwrap_or(0);
    let mut cards = Vec::new();
    // What was cleaned in this session goes last, in a group of its own.
    let groups = [Group::Safe, Group::Confirm, Group::Migrate]
        .map(|g| (Some(g), ui_group(g)))
        .into_iter()
        .chain([(None, CLEANED_GROUP)]);
    for (group, ui) in groups {
        let mut first = true;
        for (i, f) in st.findings.iter().enumerate() {
            let in_group = match group {
                Some(g) => f.group == g && !f.cleaned(),
                None => f.cleaned(),
            };
            if !in_group || st.filter.is_some_and(|c| c != f.category()) {
                continue;
            }
            let header = if first { ui } else { -1 };
            first = false;
            cards.push(card(f, i, header, max_total, elevated, st.lang));
        }
    }
    update_rows(&w.get_cards(), cards);
    w.set_any_results(!st.findings.is_empty());

    let mut by_category = [0u64; Category::COUNT];
    let mut movable = [0u64; Category::COUNT];
    let mut present = [false; Category::COUNT];
    let (mut direct, mut recycled, mut count) = (0u64, 0u64, 0);
    for f in &st.findings {
        let c = f.category().index();
        present[c] = true;
        if f.kind == ActionKind::Migrate {
            movable[c] = movable[c].saturating_add(f.total);
        }
        if !cleans(f) {
            continue;
        }
        count += 1;
        let bytes = chosen_known(f);
        by_category[c] = by_category[c].saturating_add(bytes);
        if f.deletion() == Some(Deletion::Recycle) {
            recycled = recycled.saturating_add(bytes);
        } else {
            direct = direct.saturating_add(bytes);
        }
    }
    let chosen = direct.saturating_add(recycled);
    let (number, unit) = split_bytes(chosen);
    w.set_chosen_number(number.into());
    w.set_chosen_unit(unit.into());
    w.set_chosen(format_bytes(chosen).into());
    w.set_chosen_count(count);
    w.set_chosen_direct(format_bytes(direct).into());
    w.set_chosen_recycled(format_bytes(recycled).into());
    w.set_runnable(st.findings.iter().any(cleans));
    update_rows(&w.get_result_segments(), segments(&by_category, 1.0));
    let legend: Vec<LegendItem> = Category::ALL
        .iter()
        .filter(|c| present[c.index()])
        .map(|c| {
            let i = c.index();
            let migrate = by_category[i] == 0 && movable[i] > 0;
            LegendItem {
                category: i as i32,
                value: format_bytes(if migrate { movable[i] } else { by_category[i] }).into(),
                migrate,
            }
        })
        .collect();
    w.set_legend(model(legend));
    let unknown: Vec<String> = st
        .findings
        .iter()
        .filter(|f| f.actionable && !f.cleaned() && f.chosen_size().is_none())
        .map(|f| short_name(f.rule.name.get(st.lang)))
        .collect();
    let separator = if st.lang == Lang::Zh { "、" } else { ", " };
    w.set_unknown_names(unknown.join(separator).into());
}

/// A rule name without its explanation in brackets: "WinSxS" for
/// "系统组件存储（WinSxS）".
fn short_name(name: &str) -> String {
    for (open, close) in [('（', '）'), ('(', ')')] {
        if let (Some(a), Some(b)) = (name.find(open), name.rfind(close)) {
            if a < b {
                return name[a + open.len_utf8()..b].trim().to_string();
            }
        }
    }
    name.to_string()
}

fn path_row(path: &crate::findings::FoundPath, lang: Lang, now: SystemTime) -> PathRow {
    let age = std::fs::symlink_metadata(&path.path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|modified| {
            let now = now.duration_since(SystemTime::UNIX_EPOCH).ok()?;
            let then = modified.duration_since(SystemTime::UNIX_EPOCH).ok()?;
            Some(history::ago(
                now.as_millis() as u64,
                then.as_millis() as u64,
                lang,
            ))
        })
        .unwrap_or_default();
    PathRow {
        path: shown_path(&path.path).into(),
        age: age.into(),
        size: path.size.map(format_bytes).unwrap_or_default().into(),
        checked: path.checked,
        blocked: path.blocked,
    }
}

fn open_drawer(w: &AppWindow, st: &mut State, i: usize) {
    if i >= st.findings.len() || st.busy {
        return;
    }
    st.drawer = Some(i);
    st.drawer_ticks = st.findings[i].paths.iter().map(|p| p.checked).collect();
    let lang = st.lang;
    let destination = st
        .destinations
        .get(&st.findings[i].rule.id)
        .cloned()
        .unwrap_or_else(|| st.default_destination.clone());
    let f = &st.findings[i];
    w.set_drawer_name(f.rule.name.get(lang).into());
    w.set_drawer_category(f.category().index() as i32);
    w.set_drawer_icon(item_icon(f));
    w.set_drawer_group(ui_group(f.group));
    w.set_drawer_how(how(f));
    w.set_drawer_used(format_bytes(f.total).into());
    let explain = match f.note(lang) {
        Some(note) => format!("{}\n\n{note}", f.rule.explain.get(lang)),
        None => f.rule.explain.get(lang).to_string(),
    };
    w.set_drawer_explain(explain.into());
    w.set_drawer_command(match &f.rule.action {
        Action::Command { run, .. } => run.as_str().into(),
        _ => SharedString::new(),
    });
    w.set_drawer_per_path(f.kind.per_path());
    w.set_drawer_actionable(f.actionable && f.kind != ActionKind::None && !f.cleaned());
    let now = SystemTime::now();
    w.set_drawer_paths(model(
        f.paths.iter().map(|p| path_row(p, lang, now)).collect(),
    ));
    w.set_drawer_destination(destination.into());
    update_drawer_selection(w, f, lang);
    w.set_drawer_open(true);
}

fn update_drawer_selection(w: &AppWindow, f: &Finding, lang: Lang) {
    w.set_drawer_chosen(
        match f.chosen_size() {
            Some(bytes) => format_bytes(bytes),
            None => t(lang, "执行后才知道", "Known afterwards"),
        }
        .into(),
    );
    let checked = f.paths.iter().filter(|p| p.checked && !p.blocked).count();
    w.set_drawer_checked_count(i32::try_from(checked).unwrap_or(i32::MAX));
    // Saving no ticks is allowed for the safe group: it unticks the item.
    w.set_drawer_runnable(f.runnable() || f.group == Group::Safe);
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
    st.filter = None;
    let cancel = CancelToken::new();
    st.cancel = Some(cancel.clone());
    let excludes = st.exclude_dirs.clone();
    let snapshots = st.snapshots.clone();
    let lang = st.lang;
    drop(st);

    w.set_drawer_open(false);
    w.set_filter(-1);
    w.set_page(0);
    w.set_scan_error(SharedString::new());
    w.set_scanning(true);
    w.set_resolving(true);
    w.set_scan_progress(0.0);
    let (number, unit) = split_bytes(0);
    w.set_scan_found_number(number.into());
    w.set_scan_found_unit(unit.into());
    w.set_scan_current(SharedString::new());
    update_rows(&w.get_scan_segments(), empty_segments());
    update_rows(&w.get_chips(), chips(None));
    show_disk(&w);

    let weak = weak.clone();
    let state = state.clone();
    std::thread::spawn(move || {
        let mut last = Instant::now() - Duration::from_secs(1);
        let progress_weak = weak.clone();
        let mut outcome = scan_job::run(&excludes, Some(&snapshots), &cancel, |update| {
            // At most 20 updates a second reach the UI thread; the last
            // measurement and the start of the analysis always do.
            let must_show = matches!(update, Update::Measuring { fraction, .. } if fraction >= 1.0)
                || update == Update::AnalyzingComponentStore;
            if !must_show && last.elapsed() < PROGRESS_INTERVAL {
                return;
            }
            last = Instant::now();
            let _ = progress_weak.upgrade_in_event_loop(move |w| match update {
                Update::Resolving => w.set_resolving(true),
                Update::Measuring {
                    fraction,
                    found,
                    found_by_category,
                    category,
                    current,
                } => {
                    w.set_resolving(false);
                    w.set_scan_progress(fraction);
                    let (number, unit) = split_bytes(found);
                    w.set_scan_found_number(number.into());
                    w.set_scan_found_unit(unit.into());
                    w.set_scan_current(shown_path(&current).into());
                    update_rows(
                        &w.get_scan_segments(),
                        segments(&found_by_category, fraction),
                    );
                    update_rows(
                        &w.get_chips(),
                        chips(Some((&found_by_category, category, fraction >= 1.0))),
                    );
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
        // The whole drive, when the scan read it from its MFT, for the
        // space map; colouring it takes a moment, so it is done here.
        let map = outcome.as_mut().and_then(|o| {
            let drive = o.drive.take()?;
            Some(space::Data::build(drive, &o.resolved, lang))
        });
        let _ = weak.upgrade_in_event_loop(move |w| {
            if let Some(map) = map {
                space::set_data(&w, map);
            }
            let mut st = lock(&state);
            st.busy = false;
            st.cancel = None;
            w.set_scanning(false);
            match outcome {
                Some(outcome) => {
                    st.findings = outcome.findings;
                    // Items that need administrator rights are not ticked
                    // for the user unless diskmate already has them.
                    if !diskmate_actions::is_elevated() {
                        for f in st.findings.iter_mut().filter(|f| f.rule.admin) {
                            f.selected = false;
                        }
                    }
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
                    space::set_findings(&w, st.findings.iter().map(|f| f.rule.id.as_str()));
                    refresh_results(&w, &st);
                    w.set_page(1);
                }
                None => w.set_page(0),
            }
        });
    });
}

fn exec_row(task: &Task, category: Category, icon: i32) -> ExecRow {
    ExecRow {
        name: task.name.as_str().into(),
        category: category.index() as i32,
        icon,
        status: 0,
        message: SharedString::new(),
        freed: SharedString::new(),
        recycled: false,
    }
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
    let exclude_dirs = st.exclude_dirs.clone();
    let looks: Vec<(Category, i32)> = tasks
        .iter()
        .map(|task| {
            st.findings
                .iter()
                .find(|f| f.rule.id == task.rule_id)
                .map(|f| (f.category(), item_icon(f)))
                .unwrap_or((Category::System, 0))
        })
        .collect();
    drop(st);

    let rows: Vec<ExecRow> = tasks
        .iter()
        .zip(&looks)
        .map(|(task, (category, icon))| exec_row(task, *category, *icon))
        .collect();
    w.set_drawer_open(false);
    w.set_exec_rows(model(rows));
    w.set_exec_running(true);
    w.set_exec_progress(0.0);
    w.set_exec_done(0);
    update_rows(&w.get_exec_segments(), empty_segments());
    w.set_exec_freed_value(0.0);
    w.set_exec_freed_unit("B".into());
    w.set_exec_recycled(SharedString::new());
    w.set_exec_skipped(0);
    w.set_exec_free_before(SharedString::new());
    w.set_exec_free_after(SharedString::new());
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
        let mut freed_by_category = [0u64; Category::COUNT];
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
            record_outcome(&state, task, &outcome, &exclude_dirs);
            let slot = &mut freed_by_category[looks[i].0.index()];
            *slot = slot.saturating_add(outcome.freed);
            needs_admin |= outcome.needs_admin;
            let progress = (i + 1) as f32 / count as f32;
            let by_category = freed_by_category;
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
                w.set_exec_done(i32::try_from(i + 1).unwrap_or(i32::MAX));
                update_rows(&w.get_exec_segments(), segments(&by_category, 1.0));
                w.set_exec_skipped(i32::try_from(totals.skipped_in_use).unwrap_or(i32::MAX));
            });
        }
        let after = free_space();
        let _ = weak.upgrade_in_event_loop(move |w| {
            let mut st = lock(&state);
            st.busy = false;
            // The results page behind the finish page shows what is left.
            refresh_results(&w, &st);
            drop(st);
            let (number, unit) = split_bytes(totals.freed);
            w.set_exec_freed_value(number.parse().unwrap_or(0.0));
            w.set_exec_freed_unit(unit.into());
            w.set_exec_recycled(match totals.recycled {
                0 => SharedString::new(),
                bytes => format_bytes(bytes).into(),
            });
            if let (Some(before), Some(after)) = (before, after) {
                w.set_exec_free_before(format_bytes(before).into());
                w.set_exec_free_after(format_bytes(after).into());
                let change = if after >= before {
                    format!("+{}", format_bytes(after - before))
                } else {
                    format!("-{}", format_bytes(before - after))
                };
                w.set_exec_free_change(change.into());
            }
            w.set_exec_needs_admin(needs_admin);
            w.set_exec_running(false);
        });
    });
}

/// Writes what a task did back into its finding, measuring its paths again
/// when the action works per path. Runs on the worker thread.
fn record_outcome(state: &Shared, task: &Task, outcome: &exec::Outcome, exclude_dirs: &[PathBuf]) {
    let per_path = matches!(task.action, Action::Delete | Action::Migrate);
    let remaining: Vec<(PathBuf, Option<u64>)> =
        if per_path && outcome.status != exec::Status::Failed {
            task.paths
                .iter()
                .map(|p| (p.clone(), scan_job::size_now(p, exclude_dirs)))
                .collect()
        } else {
            Vec::new()
        };
    let mut st = lock(state);
    if let Some(f) = st.findings.iter_mut().find(|f| f.rule.id == task.rule_id) {
        f.record_run(
            outcome.status,
            outcome.removed(),
            outcome.message.clone(),
            &remaining,
        );
    }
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
            show_disk(&w);
        });
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn segments_share_the_scale_by_amount() {
        let s = segments(&[300, 100, 0, 0, 0], 0.5);
        assert_eq!(s.len(), Category::COUNT);
        assert!((s[0].length - 0.375).abs() < 1e-6);
        assert!((s[1].start - 0.375).abs() < 1e-6);
        assert!((s[1].length - 0.125).abs() < 1e-6);
        assert_eq!(s[2].length, 0.0);
        assert!(segments(&[0; Category::COUNT], 1.0)
            .iter()
            .all(|s| s.length == 0.0));
    }

    #[test]
    fn chips_follow_the_category_being_scanned() {
        let found = [10, 20, 0, 0, 0];
        let states: Vec<i32> = chips(Some((&found, Category::Dev, false)))
            .iter()
            .map(|c| c.state)
            .collect();
        assert_eq!(states, vec![2, 2, 1, 0, 0]);
        assert!(chips(Some((&found, Category::Chat, true)))
            .iter()
            .all(|c| c.state == 2));
    }

    #[test]
    fn short_names_drop_the_explanation() {
        assert_eq!(short_name("系统组件存储（WinSxS）"), "WinSxS");
        assert_eq!(short_name("Component store (WinSxS)"), "WinSxS");
        assert_eq!(
            short_name("Docker Desktop 虚拟磁盘"),
            "Docker Desktop 虚拟磁盘"
        );
    }
}
