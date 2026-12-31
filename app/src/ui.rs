//! Connects the Slint window to the scan, the findings and the actions.
//!
//! The window only ever runs on the UI thread. Scans and actions run on
//! worker threads and send their updates back with
//! [`slint::Weak::upgrade_in_event_loop`], so the window never blocks.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime};

use anyhow::Result;
use diskmate_rules::{Action, Deletion, Lang, Recover, Resolved, Verdict};
use diskmate_scan::CancelToken;
use slint::{ComponentHandle, Model, ModelRc, SharedString, Timer, VecModel, Weak};

use diskmate_growth::SnapshotStore;
use diskmate_journal::Journal;
use diskmate_rules::SystemEnvironment;

use crate::component_store::Unavailable;
use crate::config::{self, Store};
use crate::exec::{self, t, Task};
use crate::findings::{
    detail_rows, format_bytes, select_all, select_all_count, shown_path, split_bytes, ActionKind,
    Category, DetailRow, Finding, FoundPath, Group, Reclaim,
};
use crate::low_space;
use crate::overview::{self, Plan};
use crate::scan_job::{self, Update};
use crate::space;
use crate::{disks_page, growth_page, migrate_page, read_rights, software_page};
use crate::{
    history, AppSettings, AppWindow, Card, CategoryChip, DriveRow, GrowthRow, HistoryRow,
    IgnoredItem, LegendItem, PathRow, Segment, Suggestion,
};

/// Progress updates reach the window at most this often (20 a second).
const PROGRESS_INTERVAL: Duration = Duration::from_millis(50);

/// The cleaning result bar stays this long (longer while the mouse is on
/// it).
const TOAST_TIME: Duration = Duration::from_secs(10);

/// Where "See new versions" leads.
const RELEASES_URL: &str = "https://github.com/GIS-Labs/diskmate/releases";

/// Page numbers (see `Pages` in shell.slint).
pub mod page {
    pub const OVERVIEW: i32 = 0;
    pub const CLEAN: i32 = 1;
    pub const GROWTH: i32 = 2;
    pub const MIGRATE: i32 = 3;
    pub const SOFTWARE: i32 = 4;
    pub const DISKS: i32 = 5;
    pub const SETTINGS: i32 = 7;
    pub const SPACE_MAP: i32 = 9;
}

/// What the cleaning done in this session added up to, for the summary
/// card of the clean page.
#[derive(Debug, Clone, Copy, Default)]
struct Session {
    freed: u64,
    recycled: u64,
    free_before: Option<u64>,
    free_after: Option<u64>,
}

/// State shared between the UI thread and the workers.
struct State {
    lang: Lang,
    exclude_dirs: Vec<PathBuf>,
    logs_dir: PathBuf,
    journal_dir: PathBuf,
    /// Where each scan leaves a snapshot of the drive for growth tracking.
    snapshots: SnapshotStore,
    /// Rule names by id, for the history page and ignored items.
    rule_names: HashMap<String, String>,
    findings: Vec<Finding>,
    resolved: Option<Arc<Resolved>>,
    rule_errors: Vec<String>,
    /// When the findings were found.
    scanned_at: Option<SystemTime>,
    /// Finding expanded on the clean page.
    expanded: Option<usize>,
    /// Its path ticks when it opened, restored when it folds unsaved.
    expanded_ticks: Vec<bool>,
    /// What each row of its list of files shows.
    detail_rows: Vec<DetailRow>,
    /// Category picked in the legend of the summary card.
    filter: Option<Category>,
    /// Toolbar of the clean page.
    search: String,
    sort: i32,
    categories: [bool; Category::COUNT],
    risks: [bool; 3],
    /// Rules the user ignores (config.toml `ignored_rules`).
    ignored: Vec<String>,
    /// The finding behind each row of the list; `None` for a heading
    /// without a row.
    rows: Vec<Option<usize>>,
    cleaned_open: bool,
    /// Right-click menu: the finding, and the path row for a file.
    context: Option<(usize, Option<usize>)>,
    /// Migration destination per rule id, as last typed.
    destinations: HashMap<String, String>,
    default_destination: String,
    /// Tasks waiting for the user's confirmation.
    pending: Vec<Task>,
    cancel: Option<CancelToken>,
    /// Stops a cleaning after the item that is running.
    cancel_clean: Arc<AtomicBool>,
    /// A scan or actions are running.
    busy: bool,
    /// While cleaning: 1 waiting, 2 running, 3 finished, by rule id.
    running: HashMap<String, i32>,
    /// Journal entries of what went to the Recycle Bin in this session, by
    /// rule id, and the bytes per rule: "Restore" puts them back.
    restorable: HashMap<String, Vec<String>>,
    recycled_by_rule: HashMap<String, u64>,
    /// Rules whose Recycle Bin part the toast puts back.
    last_recycled: Vec<String>,
    session: Option<Session>,
    needs_admin: bool,
    /// What the overview's buttons do, in the order shown.
    plans: Vec<Plan>,
}

type Shared = Arc<Mutex<State>>;

fn lock(state: &Shared) -> MutexGuard<'_, State> {
    // A panic on another thread must not take the UI down with it.
    state.lock().unwrap_or_else(|e| e.into_inner())
}

thread_local! {
    /// Hides the cleaning result bar; lives on the UI thread.
    static TOAST_TIMER: Timer = Timer::default();
}

/// Settings the window starts with.
pub struct Options {
    pub lang: Lang,
    pub logs_dir: PathBuf,
    pub journal_dir: PathBuf,
    pub snapshots_dir: PathBuf,
}

/// The drive Windows is installed on, e.g. `C:\`.
pub(crate) fn system_root() -> PathBuf {
    let drive = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".to_string());
    PathBuf::from(format!("{}\\", drive.trim_end_matches(['\\', '/'])))
}

/// The letter of the system drive, for its snapshots.
pub(crate) fn system_letter() -> char {
    system_root()
        .to_string_lossy()
        .chars()
        .next()
        .unwrap_or('C')
        .to_ascii_uppercase()
}

fn free_space() -> Option<u64> {
    diskmate_actions::available_space(&system_root()).ok()
}

/// Wires up the callbacks of `window`.
pub fn install(window: &AppWindow, options: Options, store: Rc<Store>) {
    let config = store.get();
    space::install(window, options.lang, config.exclude_dirs.clone());
    read_rights::install(window);
    read_rights::set_always_authorize(config.always_authorize);
    let snapshots = SnapshotStore::new(options.snapshots_dir.clone(), config.snapshot_keep);
    growth_page::install(
        window,
        options.lang,
        snapshots.clone(),
        config.exclude_dirs.clone(),
    );
    migrate_page::install(
        window,
        options.lang,
        options.journal_dir.clone(),
        snapshots.clone(),
    );
    software_page::install(window, options.lang, config.exclude_dirs.clone());
    disks_page::install(window, options.lang, snapshots, config.exclude_dirs.clone());
    let default_destination = exec::default_migration_root(&system_root())
        .map(|p| shown_path(&p))
        .unwrap_or_default();
    let state: Shared = Arc::new(Mutex::new(State {
        lang: options.lang,
        exclude_dirs: config.exclude_dirs.clone(),
        logs_dir: options.logs_dir,
        journal_dir: options.journal_dir,
        snapshots: SnapshotStore::new(options.snapshots_dir, config.snapshot_keep),
        rule_names: scan_job::bundled_rules()
            .0
            .rules()
            .iter()
            .map(|r| (r.id.clone(), r.name.get(options.lang).to_string()))
            .collect(),
        findings: Vec::new(),
        resolved: None,
        rule_errors: Vec::new(),
        scanned_at: None,
        expanded: None,
        expanded_ticks: Vec::new(),
        detail_rows: Vec::new(),
        filter: None,
        search: String::new(),
        sort: 0,
        categories: [true; Category::COUNT],
        risks: [true; 3],
        ignored: config.ignored_rules.clone(),
        rows: Vec::new(),
        cleaned_open: false,
        context: None,
        destinations: HashMap::new(),
        default_destination,
        pending: Vec::new(),
        cancel: None,
        cancel_clean: Arc::new(AtomicBool::new(false)),
        busy: false,
        running: HashMap::new(),
        restorable: HashMap::new(),
        recycled_by_rule: HashMap::new(),
        last_recycled: Vec::new(),
        session: None,
        needs_admin: false,
        plans: Vec::new(),
    }));

    window.set_version(env!("CARGO_PKG_VERSION").into());
    // Models the window keeps for its whole life, updated in place so that
    // the ring segments animate between values.
    window.set_scan_segments(model(empty_segments()));
    window.set_result_segments(model(empty_segments()));
    window.set_chips(model(chips(None)));
    window.set_cards(ModelRc::new(VecModel::<Card>::default()));
    show_disk(window);
    publish_settings(window, &store, &lock(&state));
    window.set_onboarding_open(!config.onboarded);
    // Sample data for screenshots stays as it is.
    if std::env::var_os(crate::preview::PREVIEW_ENV).is_none() {
        load_growth(&window.as_weak(), &state);
    }

    install_clean(window, &state);
    install_menus(window, &state, &store);
    install_settings(window, &state, &store);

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
    window.on_confirm_accepted(move || start_actions(&weak, &s));

    // "Details" on the space map: the rule, expanded on the clean page.
    let weak = window.as_weak();
    let s = state.clone();
    window.on_map_rule(move |class| {
        let Some(w) = weak.upgrade() else { return };
        let Some(id) = space::rule_id(class) else {
            return;
        };
        let mut st = lock(&s);
        if let Some(i) = st.findings.iter().position(|f| f.rule.id == id) {
            reveal_finding(&w, &mut st, i);
        }
    });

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
    let s = state.clone();
    window.on_undo(move |id| undo(&weak, &s, id.to_string()));

    // The overview's suggestions.
    let weak = window.as_weak();
    let s = state.clone();
    window.on_suggestion(move |index| {
        let Some(w) = weak.upgrade() else { return };
        let mut st = lock(&s);
        let Some(plan) = st.plans.get(index as usize).cloned() else {
            return;
        };
        match plan.action {
            overview::Action::CleanSafe(items) => {
                let lang = st.lang;
                let picked: Vec<&Finding> = items
                    .iter()
                    .filter_map(|&i| st.findings.get(i))
                    .filter(|f| f.runnable())
                    .collect();
                let tasks = picked
                    .iter()
                    .map(|f| Task::from_finding(f, lang, None))
                    .collect();
                let size = picked
                    .iter()
                    .map(|f| f.chosen_size())
                    .try_fold(0u64, |sum, size| size.map(|s| sum.saturating_add(s)));
                ask_confirmation(&w, &mut st, tasks, size);
            }
            overview::Action::Move(i) => {
                // A known folder (Downloads, ...) moves with the wizard,
                // which stops at its preview; other folders on the clean
                // page.
                match st.findings.get(i).and_then(known_folder_of) {
                    Some(folder) => {
                        drop(st);
                        migrate_page::open_preview(&w, folder);
                    }
                    None => reveal_finding(&w, &mut st, i),
                }
            }
            overview::Action::Review(i) => {
                reveal_finding(&w, &mut st, i);
            }
        }
    });

    let s = store.clone();
    window.on_onboarding_done(move || s.update(|c| c.onboarded = true));

    // Free space and growth are read again when the overview is shown;
    // the other pages read what they show when they are opened.
    let weak = window.as_weak();
    let s = state.clone();
    window.on_page_shown(move |shown| {
        let Some(w) = weak.upgrade() else { return };
        match shown {
            page::OVERVIEW | page::CLEAN => {
                show_disk(&w);
                show_scan_time(&w, &lock(&s));
            }
            page::GROWTH => growth_page::page_shown(&w),
            page::MIGRATE => migrate_page::page_shown(&w),
            page::SOFTWARE => software_page::page_shown(&w),
            page::DISKS => disks_page::page_shown(&w),
            _ => {}
        }
    });

    // "Clean" on the growth page.
    let weak = window.as_weak();
    let s = state.clone();
    window.on_reveal_rule(move |id| {
        let Some(w) = weak.upgrade() else { return };
        let mut st = lock(&s);
        if let Some(i) = st.findings.iter().position(|f| f.rule.id == id.as_str()) {
            reveal_finding(&w, &mut st, i);
        } else {
            w.invoke_go(page::CLEAN);
        }
    });

    let weak = window.as_weak();
    let s = state.clone();
    window.on_snapshots_changed(move || load_growth(&weak, &s));

    let weak = window.as_weak();
    let s = state;
    window.on_toast_restore_clicked(move || {
        let rules = std::mem::take(&mut lock(&s).last_recycled);
        restore(&weak, &s, rules);
    });
}

/// The clean page: ticking, expanding, cleaning, restoring.
fn install_clean(window: &AppWindow, state: &Shared) {
    let weak = window.as_weak();
    let s = state.clone();
    window.on_open_card(move |id| {
        let Some(w) = weak.upgrade() else { return };
        let mut st = lock(&s);
        let i = id as usize;
        if st.expanded == Some(i) {
            collapse(&mut st);
            refresh_results(&w, &mut st);
        } else {
            expand(&w, &mut st, i);
        }
    });

    let weak = window.as_weak();
    let s = state.clone();
    window.on_collapse_card(move || {
        let Some(w) = weak.upgrade() else { return };
        let mut st = lock(&s);
        if st.expanded.is_some() {
            collapse(&mut st);
            refresh_results(&w, &mut st);
        }
    });

    let weak = window.as_weak();
    let s = state.clone();
    window.on_toggle_card(move |id| {
        let Some(w) = weak.upgrade() else { return };
        let mut st = lock(&s);
        if st.busy {
            return;
        }
        let i = id as usize;
        let Some(f) = st.findings.get_mut(i) else {
            return;
        };
        if f.cleaned() || !f.actionable || matches!(f.kind, ActionKind::Migrate | ActionKind::None)
        {
            return;
        }
        // An item that needs confirming is ticked from its details, and so
        // is one whose paths are all unticked (left from an earlier clean).
        let nothing_ticked = f.kind.per_path() && f.chosen_paths().is_empty();
        if !f.selected && (nothing_ticked || f.group == Group::Confirm && !f.confirmed) {
            if st.expanded != Some(i) {
                expand(&w, &mut st, i);
            }
            return;
        }
        f.selected = !f.selected;
        if !f.selected && f.group == Group::Confirm {
            f.confirmed = false;
        }
        refresh_results(&w, &mut st);
    });

    let weak = window.as_weak();
    let s = state.clone();
    window.on_toggle_safe(move || {
        let Some(w) = weak.upgrade() else { return };
        let mut st = lock(&s);
        if st.busy {
            return;
        }
        let shown = shown_safe(&st);
        select_all(&mut st.findings, &shown);
        refresh_results(&w, &mut st);
    });

    let weak = window.as_weak();
    let s = state.clone();
    window.on_set_filter(move |category| {
        let Some(w) = weak.upgrade() else { return };
        let mut st = lock(&s);
        let picked = Category::ALL.get(category as usize).copied();
        st.filter = if st.filter == picked { None } else { picked };
        w.set_filter(st.filter.map_or(-1, |c| c.index() as i32));
        refresh_results(&w, &mut st);
    });

    let weak = window.as_weak();
    let s = state.clone();
    window.on_search_edited(move |text| {
        let Some(w) = weak.upgrade() else { return };
        let mut st = lock(&s);
        st.search = text.trim().to_string();
        refresh_results(&w, &mut st);
    });

    let weak = window.as_weak();
    let s = state.clone();
    window.on_set_sort(move |kind| {
        let Some(w) = weak.upgrade() else { return };
        let mut st = lock(&s);
        st.sort = kind;
        w.set_sort(kind);
        refresh_results(&w, &mut st);
    });

    let weak = window.as_weak();
    let s = state.clone();
    window.on_toggle_category(move |c| {
        let Some(w) = weak.upgrade() else { return };
        let mut st = lock(&s);
        if let Some(on) = st.categories.get_mut(c as usize) {
            *on = !*on;
        }
        w.set_categories(model(st.categories.to_vec()));
        refresh_results(&w, &mut st);
    });

    let weak = window.as_weak();
    let s = state.clone();
    window.on_toggle_risk(move |r| {
        let Some(w) = weak.upgrade() else { return };
        let mut st = lock(&s);
        if let Some(on) = st.risks.get_mut(r as usize) {
            *on = !*on;
        }
        w.set_risks(model(st.risks.to_vec()));
        refresh_results(&w, &mut st);
    });

    let weak = window.as_weak();
    let s = state.clone();
    window.on_clear_filters(move || {
        let Some(w) = weak.upgrade() else { return };
        let mut st = lock(&s);
        clear_filters(&w, &mut st);
        refresh_results(&w, &mut st);
    });

    let weak = window.as_weak();
    let s = state.clone();
    window.on_toggle_cleaned(move || {
        let Some(w) = weak.upgrade() else { return };
        let mut st = lock(&s);
        st.cleaned_open = !st.cleaned_open;
        w.set_cleaned_open(st.cleaned_open);
        refresh_results(&w, &mut st);
    });

    let weak = window.as_weak();
    let s = state.clone();
    window.on_move_cursor(move |delta| {
        let Some(w) = weak.upgrade() else { return };
        let st = lock(&s);
        if let Some(next) = next_row(&st.rows, w.get_cursor(), delta) {
            w.set_cursor(next);
        }
    });

    let weak = window.as_weak();
    let s = state.clone();
    window.on_path_toggled(move |row, on| {
        let Some(w) = weak.upgrade() else { return };
        let mut st = lock(&s);
        let lang = st.lang;
        let Some(i) = st.expanded else { return };
        let st = &mut *st;
        let Some(clicked) = st.detail_rows.get(row as usize) else {
            return;
        };
        // A group heading ticks or unticks the whole group.
        let targets: std::collections::HashSet<usize> = match clicked {
            DetailRow::Path(p) => [*p].into(),
            DetailRow::Header { paths, .. } => paths.iter().copied().collect(),
        };
        let f = &mut st.findings[i];
        for &p in &targets {
            if let Some(path) = f.paths.get_mut(p) {
                if !path.blocked {
                    path.checked = on;
                }
            }
        }
        let f = &st.findings[i];
        let now = SystemTime::now();
        let model = w.get_drawer_paths();
        for (r, detail) in st.detail_rows.iter().enumerate() {
            // Headings show whether all of their group is ticked.
            let changed = match detail {
                DetailRow::Header { .. } => true,
                DetailRow::Path(p) => targets.contains(p),
            };
            if changed {
                model.set_row_data(r, detail_row(f, detail, lang, now));
            }
        }
        update_detail_selection(&w, f, lang);
    });

    let weak = window.as_weak();
    let s = state.clone();
    window.on_drawer_accept(move || {
        let Some(w) = weak.upgrade() else { return };
        let mut st = lock(&s);
        let Some(i) = st.expanded else { return };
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
        // Saved: folding no longer puts the old ticks back.
        st.expanded = None;
        st.expanded_ticks.clear();
        refresh_results(&w, &mut st);
    });

    let weak = window.as_weak();
    let s = state.clone();
    window.on_clean(move || {
        let Some(w) = weak.upgrade() else { return };
        let mut st = lock(&s);
        let lang = st.lang;
        let ignored = st.ignored.clone();
        let chosen: Vec<&Finding> = st
            .findings
            .iter()
            .filter(|f| cleans(f) && !is_ignored(&ignored, f))
            .collect();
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
    window.on_retry_card(move |id| {
        let Some(w) = weak.upgrade() else { return };
        let mut st = lock(&s);
        let lang = st.lang;
        let Some(f) = st.findings.get(id as usize) else {
            return;
        };
        if !f.runnable() {
            return;
        }
        let task = Task::from_finding(f, lang, None);
        let size = f.chosen_size();
        ask_confirmation(&w, &mut st, vec![task], size);
    });

    let s = state.clone();
    window.on_cancel_clean(move || lock(&s).cancel_clean.store(true, Ordering::Relaxed));

    let s = state.clone();
    window.on_open_folder(move |id| {
        let st = lock(&s);
        if let Some(path) = st.findings.get(id as usize).and_then(|f| f.paths.first()) {
            show_in_explorer(&path.path);
        }
    });

    let weak = window.as_weak();
    let s = state.clone();
    window.on_copy_path(move |id| {
        let Some(w) = weak.upgrade() else { return };
        let st = lock(&s);
        if let Some(text) = st.findings.get(id as usize).map(paths_text) {
            w.invoke_copy_text(text.into());
        }
    });

    let weak = window.as_weak();
    let s = state.clone();
    window.on_restore_card(move |id| {
        let rule = lock(&s)
            .findings
            .get(id as usize)
            .map(|f| f.rule.id.clone());
        if let Some(rule) = rule {
            restore(&weak, &s, vec![rule]);
        }
    });
}

/// Right-click menus and ignoring items.
fn install_menus(window: &AppWindow, state: &Shared, store: &Rc<Store>) {
    let weak = window.as_weak();
    let s = state.clone();
    window.on_card_menu(move |id, x, y| {
        let Some(w) = weak.upgrade() else { return };
        let mut st = lock(&s);
        if (id as usize) < st.findings.len() {
            st.context = Some((id as usize, None));
            w.set_context_kind(1);
            w.set_context_x(x);
            w.set_context_y(y);
            w.set_context_open(true);
        }
    });

    let weak = window.as_weak();
    let s = state.clone();
    window.on_path_menu(move |row, x, y| {
        let Some(w) = weak.upgrade() else { return };
        let mut st = lock(&s);
        let path = match st.detail_rows.get(row as usize) {
            Some(DetailRow::Path(p)) => *p,
            // A group heading: its first entry.
            Some(DetailRow::Header { paths, .. }) => match paths.first() {
                Some(p) => *p,
                None => return,
            },
            None => return,
        };
        if let Some(i) = st.expanded {
            st.context = Some((i, Some(path)));
            w.set_context_kind(2);
            w.set_context_x(x);
            w.set_context_y(y);
            w.set_context_open(true);
        }
    });

    let weak = window.as_weak();
    let s = state.clone();
    let store = store.clone();
    window.on_context_picked(move |action| {
        let Some(w) = weak.upgrade() else { return };
        let mut st = lock(&s);
        let Some((i, row)) = st.context.take() else {
            return;
        };
        let Some(f) = st.findings.get(i) else { return };
        let path = match row {
            Some(row) => f.paths.get(row).map(|p| p.path.clone()),
            None => f.paths.first().map(|p| p.path.clone()),
        };
        match action {
            0 => {
                if let Some(path) = path {
                    show_in_explorer(&path);
                }
            }
            1 => {
                let text = match (row, path) {
                    (Some(_), Some(path)) => shown_path(&path),
                    _ => paths_text(f),
                };
                w.invoke_copy_text(text.into());
            }
            2 => {
                if st.expanded != Some(i) {
                    expand(&w, &mut st, i);
                }
            }
            3 => {
                let id = f.rule.id.clone();
                tracing::info!(rule = %id, "item ignored");
                if st.expanded == Some(i) {
                    collapse(&mut st);
                }
                let f = &mut st.findings[i];
                f.selected = false;
                f.confirmed = false;
                if !st.ignored.contains(&id) {
                    st.ignored.push(id);
                }
                let ignored = st.ignored.clone();
                store.update(|c| c.ignored_rules = ignored);
                refresh_results(&w, &mut st);
                publish_ignored(&w, &st);
            }
            _ => {}
        }
    });
}

/// The settings page, apart from the background settings (`background.rs`)
/// and the theme (`window.rs`).
fn install_settings(window: &AppWindow, state: &Shared, store: &Rc<Store>) {
    let settings = window.global::<AppSettings>();

    let weak = window.as_weak();
    let st = store.clone();
    settings.on_set_language(move |index| {
        let language = match index {
            1 => config::Language::Zh,
            2 => config::Language::En,
            _ => config::Language::Auto,
        };
        tracing::info!(?language, "language changed; applies after a restart");
        st.update(|c| c.language = language);
        if let Some(w) = weak.upgrade() {
            w.global::<AppSettings>().set_language(index);
        }
    });

    let weak = window.as_weak();
    let s = state.clone();
    let st = store.clone();
    settings.on_add_exclude(move |text| {
        let Some(w) = weak.upgrade() else { return };
        let mut state = lock(&s);
        let lang = state.lang;
        match parse_exclude(&text, &state.exclude_dirs, lang) {
            Ok(dir) => {
                tracing::info!(dir = %dir.display(), "folder excluded");
                state.exclude_dirs.push(dir);
                let dirs = state.exclude_dirs.clone();
                st.update(|c| c.exclude_dirs = dirs.clone());
                excludes_changed(dirs);
                w.global::<AppSettings>()
                    .set_exclude_error(SharedString::new());
            }
            Err(message) => w.global::<AppSettings>().set_exclude_error(message.into()),
        }
        publish_settings(&w, &st, &state);
    });

    let weak = window.as_weak();
    let s = state.clone();
    let st = store.clone();
    settings.on_remove_exclude(move |index| {
        let Some(w) = weak.upgrade() else { return };
        let mut state = lock(&s);
        if (index as usize) < state.exclude_dirs.len() {
            let dir = state.exclude_dirs.remove(index as usize);
            tracing::info!(dir = %dir.display(), "folder no longer excluded");
            let dirs = state.exclude_dirs.clone();
            st.update(|c| c.exclude_dirs = dirs.clone());
            excludes_changed(dirs);
        }
        w.global::<AppSettings>()
            .set_exclude_error(SharedString::new());
        publish_settings(&w, &st, &state);
    });

    let weak = window.as_weak();
    let s = state.clone();
    let st = store.clone();
    let restore_ignored = move |id: SharedString| {
        let Some(w) = weak.upgrade() else { return };
        let mut state = lock(&s);
        state.ignored.retain(|i| i != id.as_str());
        let ignored = state.ignored.clone();
        st.update(|c| c.ignored_rules = ignored);
        tracing::info!(rule = %id, "ignored item restored");
        refresh_results(&w, &mut state);
        publish_ignored(&w, &state);
    };
    let restore_too = restore_ignored.clone();
    settings.on_restore_ignored(restore_ignored);
    window.on_restore_ignored(restore_too);

    let weak = window.as_weak();
    let s = state.clone();
    let st = store.clone();
    settings.on_set_snapshot_keep(move |keep| {
        let Some(w) = weak.upgrade() else { return };
        let keep = keep.clamp(2, 50) as usize;
        st.update(|c| c.snapshot_keep = keep);
        let mut state = lock(&s);
        state.snapshots = SnapshotStore::new(state.snapshots.dir().to_path_buf(), keep);
        growth_page::set_store(state.snapshots.clone());
        disks_page::set_store(state.snapshots.clone());
        publish_settings(&w, &st, &state);
    });

    let weak = window.as_weak();
    let st = store.clone();
    settings.on_set_always_authorize(move |on| {
        tracing::info!(
            on,
            "always ask for administrator rights before reading a drive"
        );
        st.update(|c| c.always_authorize = on);
        read_rights::set_always_authorize(on);
        if let Some(w) = weak.upgrade() {
            w.global::<AppSettings>().set_always_authorize(on);
        }
    });

    settings.on_check_update(|| open_url(RELEASES_URL));
}

/// Tells every page that reads drives about the excluded folders.
fn excludes_changed(dirs: Vec<PathBuf>) {
    space::set_excludes(dirs.clone());
    growth_page::set_excludes(dirs.clone());
    software_page::set_excludes(dirs.clone());
    disks_page::set_excludes(dirs);
}

/// The known folder a finding is about, when its only path is where
/// Windows keeps that folder now.
fn known_folder_of(f: &Finding) -> Option<diskmate_actions::KnownFolder> {
    use diskmate_actions::{KnownFolder, KnownFolders, SystemKnownFolders};
    let [only] = f.paths.as_slice() else {
        return None;
    };
    let key = scan_job::key(&only.path);
    KnownFolder::ALL.iter().copied().find(|&k| {
        SystemKnownFolders
            .location(k)
            .is_ok_and(|p| scan_job::key(&p) == key)
    })
}

/// Checks a folder typed into "Excluded folders".
fn parse_exclude(text: &str, existing: &[PathBuf], lang: Lang) -> Result<PathBuf, String> {
    let text = text.trim().trim_matches('"').trim();
    if text.is_empty() {
        return Err(String::new());
    }
    let dir = PathBuf::from(text);
    if !dir.is_absolute() {
        return Err(t(
            lang,
            "请填完整路径，例如 D:\\Projects\\datasets。",
            "Enter a full path, such as D:\\Projects\\datasets.",
        ));
    }
    if existing.iter().any(|d| {
        d.to_string_lossy()
            .eq_ignore_ascii_case(&dir.to_string_lossy())
    }) {
        return Err(t(
            lang,
            "这个文件夹已经在列表里了。",
            "This folder is already in the list.",
        ));
    }
    if !dir.is_dir() {
        return Err(t(
            lang,
            "找不到这个文件夹，请检查路径。",
            "This folder cannot be found; check the path.",
        ));
    }
    Ok(dir)
}

/// Shows the settings kept in config.toml on the settings page.
fn publish_settings(w: &AppWindow, store: &Store, st: &State) {
    let config = store.get();
    let settings = w.global::<AppSettings>();
    settings.set_language(match config.language {
        config::Language::Auto => 0,
        config::Language::Zh => 1,
        config::Language::En => 2,
    });
    settings.set_exclude_dirs(model(
        st.exclude_dirs
            .iter()
            .map(|d| SharedString::from(shown_path(d)))
            .collect(),
    ));
    settings.set_snapshot_keep(i32::try_from(config.snapshot_keep).unwrap_or(10));
    settings.set_always_authorize(config.always_authorize);
    settings.set_version(env!("CARGO_PKG_VERSION").into());
    publish_ignored(w, st);
}

/// The ignored items, for the toolbar menu and the settings page.
fn publish_ignored(w: &AppWindow, st: &State) {
    let items: Vec<IgnoredItem> = st
        .ignored
        .iter()
        .map(|id| IgnoredItem {
            id: id.as_str().into(),
            name: st
                .rule_names
                .get(id)
                .map(String::as_str)
                .unwrap_or(id)
                .into(),
        })
        .collect();
    w.global::<AppSettings>().set_ignored(model(items.clone()));
    w.set_ignored(model(items));
}

fn is_ignored(ignored: &[String], f: &Finding) -> bool {
    ignored.contains(&f.rule.id)
}

/// The paths of a finding, one per line, for "Copy path".
fn paths_text(f: &Finding) -> String {
    f.paths
        .iter()
        .map(|p| shown_path(&p.path))
        .collect::<Vec<_>>()
        .join("\r\n")
}

pub(crate) fn open_folder(path: &Path) {
    if let Err(err) = std::process::Command::new("explorer.exe").arg(path).spawn() {
        tracing::warn!(path = %path.display(), %err, "cannot open folder");
    }
}

/// Opens a folder in Explorer, or the folder of a file with the file
/// selected.
pub(crate) fn show_in_explorer(path: &Path) {
    if path.is_dir() {
        open_folder(path);
        return;
    }
    let mut select = std::ffi::OsString::from("/select,");
    select.push(path.as_os_str());
    if let Err(err) = std::process::Command::new("explorer.exe")
        .arg(select)
        .spawn()
    {
        tracing::warn!(path = %path.display(), %err, "cannot show the file");
    }
}

fn open_url(url: &str) {
    if let Err(err) = std::process::Command::new("explorer.exe").arg(url).spawn() {
        tracing::warn!(url, %err, "cannot open the browser");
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

/// Reads the system drive's free space again.
pub fn refresh_disk(w: &AppWindow) {
    show_disk(w);
}

/// Free and used space of the system drive, and the other fixed drives.
fn show_disk(w: &AppWindow) {
    let space = diskmate_actions::disk_space(&system_root()).ok();
    let (free, total) = space.unwrap_or((0, 0));
    let (number, unit) = match space {
        Some(_) => split_bytes(free),
        None => ("—".to_string(), String::new()),
    };
    w.set_free_number(number.into());
    w.set_free_unit(unit.into());
    w.set_free_gb(match space {
        Some(_) => free as f32 / (1u64 << 30) as f32,
        None => -1.0,
    });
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
    let system = system_root();
    let drives: Vec<DriveRow> = low_space::fixed_drives()
        .into_iter()
        .filter(|d| d.root != system)
        .map(|d| DriveRow {
            name: d.name().into(),
            free: format_bytes(d.free).into(),
            used: if d.total > 0 {
                1.0 - d.free as f32 / d.total as f32
            } else {
                0.0
            },
        })
        .collect();
    w.set_drives(model(drives));
}

/// "Last scan: 5 minutes ago" on the overview, "C: · scanned 5 minutes
/// ago · 13 items" on the clean page.
fn show_scan_time(w: &AppWindow, st: &State) {
    let Some(at) = st.scanned_at else {
        w.set_scanned_at(t(st.lang, "还没有扫描", "Not scanned yet").into());
        w.set_scanned(SharedString::new());
        return;
    };
    let then = at
        .duration_since(SystemTime::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    let ago = history::ago(history::now_ms(), then, st.lang);
    let drive = system_root().display().to_string();
    let drive = drive.trim_end_matches('\\');
    let count = st
        .findings
        .iter()
        .filter(|f| !is_ignored(&st.ignored, f))
        .count();
    match st.lang {
        Lang::Zh => {
            w.set_scanned_at(format!("上次扫描：{ago}").into());
            w.set_scanned(
                format!(
                    "{} 盘 · 扫描于{ago} · {count} 项",
                    drive.trim_end_matches(':')
                )
                .into(),
            );
        }
        Lang::En => {
            w.set_scanned_at(format!("Last scan: {ago}").into());
            w.set_scanned(format!("{drive} · scanned {ago} · {count} items").into());
        }
    }
}

/// Reads the snapshots of the system drive on a worker thread and shows
/// the growth on the overview and the size of one snapshot in settings.
fn load_growth(weak: &Weak<AppWindow>, state: &Shared) {
    let (store, lang) = {
        let st = lock(state);
        (st.snapshots.clone(), st.lang)
    };
    let weak = weak.clone();
    std::thread::spawn(move || {
        let snapshots = match store.recent(system_letter(), overview::CHART_POINTS.max(8)) {
            Ok(snapshots) => snapshots,
            Err(err) => {
                tracing::warn!(%err, "cannot read the growth snapshots");
                Vec::new()
            }
        };
        let growth = overview::growth(&snapshots);
        let size = latest_snapshot_bytes(&store, system_letter()).map(format_bytes);
        let _ = weak.upgrade_in_event_loop(move |w| {
            w.global::<AppSettings>()
                .set_snapshot_size(size.unwrap_or_default().into());
            show_growth(&w, growth, lang);
        });
    });
}

/// The size of the newest snapshot file of `drive`, for the settings page;
/// `None` when there is none yet.
fn latest_snapshot_bytes(store: &SnapshotStore, drive: char) -> Option<u64> {
    let newest = store.list(drive).ok()?.pop()?;
    let bytes = std::fs::metadata(&newest.path).ok()?.len();
    (bytes > 0).then_some(bytes)
}

fn show_growth(w: &AppWindow, growth: Option<overview::Growth>, lang: Lang) {
    let threshold =
        u64::try_from(w.global::<crate::BackgroundSettings>().get_low_space_gb()).unwrap_or(0);
    let free = free_space().unwrap_or(0);
    let Some(growth) = growth else {
        w.set_growth_known(false);
        w.set_growth_forecast(
            t(
                lang,
                "还没有可以对比的记录：读到整个 C 盘的扫描会保存一份摘要，再扫一次后这里显示增长和预估。",
                "Nothing to compare yet: a scan that reads the whole drive keeps a summary; after the next one, growth and a forecast show here.",
            )
            .into(),
        );
        w.set_growth_top(model(Vec::new()));
        w.set_growth_note(SharedString::new());
        return;
    };
    w.set_growth_known(true);
    w.set_growth_week(overview::signed_bytes(growth.delta).into());
    w.set_growth_forecast(overview::forecast(free, threshold, growth.per_week, lang).into());
    let (line, area) = overview::chart(&growth.points);
    w.set_chart_line(line.into());
    w.set_chart_area(area.into());
    let max = growth.top.iter().map(|(_, d)| *d).max().unwrap_or(1).max(1);
    w.set_growth_top(model(
        growth
            .top
            .iter()
            .map(|(path, delta)| GrowthRow {
                path: path.as_str().into(),
                delta: overview::signed_bytes(*delta).into(),
                bar: *delta as f32 / max as f32,
            })
            .collect(),
    ));
    let ago = history::ago(history::now_ms(), growth.since_ms, lang);
    w.set_growth_note(
        match lang {
            Lang::Zh => format!("和{ago}的扫描对比"),
            Lang::En => format!("compared with the scan {ago}"),
        }
        .into(),
    );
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

/// The category labels under the ring while scanning: which categories
/// are done and what each found.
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
/// Headings of the category groups are 10 + the category.
const CATEGORY_GROUP: i32 = 10;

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
pub(crate) fn item_icon(f: &Finding) -> i32 {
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

/// How a row looks besides the finding itself.
struct RowLook {
    id: usize,
    header: i32,
    max_total: u64,
    elevated: bool,
    run: i32,
    restorable: bool,
    expanded: bool,
    top: f32,
}

fn card(f: &Finding, look: &RowLook, lang: Lang) -> Card {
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
    let bar_bytes = if state == 1 { removed } else { f.total };
    let bar = if look.max_total > 0 {
        (bar_bytes as f64 / look.max_total as f64).sqrt() as f32
    } else {
        0.0
    };
    Card {
        id: look.id as i32,
        header: look.header,
        hidden: false,
        name: f.rule.name.get(lang).into(),
        category: f.category().index() as i32,
        icon: item_icon(f),
        how: how(f),
        verdict: verdict_index(f.rule.verdict()),
        effect: f
            .rule
            .effect
            .as_ref()
            .map(|e| e.get(lang))
            .unwrap_or_default()
            .into(),
        recover: f.rule.recover().map_or(-1, recover_index),
        checkable: f.actionable
            && state != 1
            && !matches!(f.kind, ActionKind::Migrate | ActionKind::None),
        checked: f.selected,
        confirmed: f.group == Group::Confirm && f.confirmed && f.selected,
        admin: f.rule.admin && !look.elevated,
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
        run: look.run,
        restorable: look.restorable,
        expanded: look.expanded,
        top: look.top,
    }
}

/// Whether the toolbar's search and filters let the finding through.
fn shown(st: &State, f: &Finding) -> bool {
    if is_ignored(&st.ignored, f)
        || !st.categories[f.category().index()]
        || !st.risks[ui_group(f.group) as usize]
        || st.filter.is_some_and(|c| c != f.category())
    {
        return false;
    }
    if st.search.is_empty() {
        return true;
    }
    let needle = st.search.to_lowercase();
    f.rule.name.get(st.lang).to_lowercase().contains(&needle)
        || f.paths
            .iter()
            .any(|p| shown_path(&p.path).to_lowercase().contains(&needle))
}

fn filtered(st: &State) -> bool {
    !st.search.is_empty()
        || st.filter.is_some()
        || st.categories.iter().any(|on| !on)
        || st.risks.iter().any(|on| !on)
}

fn clear_filters(w: &AppWindow, st: &mut State) {
    st.search.clear();
    st.filter = None;
    st.categories = [true; Category::COUNT];
    st.risks = [true; 3];
    w.set_search(SharedString::new());
    w.set_filter(-1);
    w.set_categories(model(st.categories.to_vec()));
    w.set_risks(model(st.risks.to_vec()));
}

/// Groups of the list and their findings, in order, for the current sort.
fn grouped(st: &State) -> Vec<(i32, Vec<usize>)> {
    let open: Vec<usize> = (0..st.findings.len())
        .filter(|&i| !st.findings[i].cleaned() && shown(st, &st.findings[i]))
        .collect();
    let by_size = |a: &usize, b: &usize| st.findings[*b].total.cmp(&st.findings[*a].total);
    let mut groups: Vec<(i32, Vec<usize>)> = match st.sort {
        1 => Category::ALL
            .iter()
            .map(|c| {
                let mut items: Vec<usize> = open
                    .iter()
                    .copied()
                    .filter(|&i| st.findings[i].category() == *c)
                    .collect();
                items.sort_by(by_size);
                (CATEGORY_GROUP + c.index() as i32, items)
            })
            .collect(),
        sort => [Group::Safe, Group::Confirm, Group::Migrate]
            .iter()
            .map(|g| {
                let mut items: Vec<usize> = open
                    .iter()
                    .copied()
                    .filter(|&i| st.findings[i].group == *g)
                    .collect();
                if sort == 2 {
                    // By risk: what is deleted for good first, then what
                    // can be restored, commands, disks; by size within.
                    items.sort_by(|a, b| {
                        how(&st.findings[*a])
                            .cmp(&how(&st.findings[*b]))
                            .then_with(|| by_size(a, b))
                    });
                } else {
                    items.sort_by(by_size);
                }
                (ui_group(*g), items)
            })
            .collect(),
    };
    let cleaned: Vec<usize> = (0..st.findings.len())
        .filter(|&i| st.findings[i].cleaned() && shown(st, &st.findings[i]))
        .collect();
    groups.push((CLEANED_GROUP, cleaned));
    groups.retain(|(_, items)| !items.is_empty());
    groups
}

/// The findings listed under "safe to clean" with the current search,
/// filters and sort; none when the list is sorted by category.
fn shown_safe(st: &State) -> Vec<usize> {
    grouped(st)
        .into_iter()
        .find(|(header, _)| *header == ui_group(Group::Safe))
        .map(|(_, items)| items)
        .unwrap_or_default()
}

/// Rough height of an expanded row's details, for keyboard scrolling.
fn details_height(f: &Finding) -> f32 {
    let rows = f.paths.len().min(8) as f32;
    let migrate = if f.kind == ActionKind::Migrate {
        42.0
    } else {
        0.0
    };
    90.0 + rows * 36.0 + migrate
}

/// Rebuilds everything on the clean page and the overview's suggestions
/// from the findings.
fn refresh_results(w: &AppWindow, st: &mut State) {
    let elevated = diskmate_actions::is_elevated();
    let max_total = st.findings.iter().map(|f| f.total).max().unwrap_or(0);
    let mut cards = Vec::new();
    let mut rows = Vec::new();
    let mut top = 0.0f32;
    let mut cleaned_count = 0;
    let mut safe = (0, 0);
    for (header, items) in grouped(st) {
        if header == CLEANED_GROUP {
            cleaned_count = items.len();
        }
        if header == ui_group(Group::Safe) {
            safe = select_all_count(&st.findings, &items);
        }
        let folded = header == CLEANED_GROUP && !st.cleaned_open;
        for (n, &i) in items.iter().enumerate() {
            let f = &st.findings[i];
            let first = n == 0;
            if folded && !first {
                break;
            }
            if first {
                top += 40.0;
            }
            let look = RowLook {
                id: i,
                header: if first { header } else { -1 },
                max_total,
                elevated,
                run: st.running.get(&f.rule.id).copied().unwrap_or(0),
                restorable: st.restorable.contains_key(&f.rule.id),
                expanded: st.expanded == Some(i),
                top: top - if first { 40.0 } else { 0.0 },
            };
            let mut c = card(f, &look, st.lang);
            c.hidden = folded;
            rows.push((!folded).then_some(i));
            if !folded {
                top += 70.0;
                if look.expanded {
                    top += details_height(f);
                }
            }
            cards.push(c);
        }
    }
    update_rows(&w.get_cards(), cards);
    // Keep the keyboard on the same finding when rows move.
    let cursor = w.get_cursor();
    let on = usize::try_from(cursor)
        .ok()
        .and_then(|c| st.rows.get(c).copied().flatten());
    st.rows = rows;
    let cursor = match on {
        Some(i) => st
            .rows
            .iter()
            .position(|r| *r == Some(i))
            .map_or(-1, |p| p as i32),
        None => -1,
    };
    w.set_cursor(cursor);
    w.set_cleaned_count(i32::try_from(cleaned_count).unwrap_or(0));
    w.set_safe_ticked(i32::try_from(safe.0).unwrap_or(0));
    w.set_safe_total(i32::try_from(safe.1).unwrap_or(0));
    w.set_any_results(!st.findings.is_empty());
    w.set_filtered(filtered(st));
    let safe_left = st.findings.iter().any(|f| {
        f.group == Group::Safe && f.actionable && !f.cleaned() && !is_ignored(&st.ignored, f)
    });
    w.set_all_safe_cleaned(!safe_left && st.session.is_some());

    let mut by_category = [0u64; Category::COUNT];
    let mut movable = [0u64; Category::COUNT];
    let mut present = [false; Category::COUNT];
    let (mut direct, mut recycled, mut count) = (0u64, 0u64, 0);
    for f in st.findings.iter().filter(|f| !is_ignored(&st.ignored, f)) {
        let c = f.category().index();
        present[c] = true;
        if f.kind == ActionKind::Migrate && !f.cleaned() {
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
    w.set_runnable(
        st.findings
            .iter()
            .any(|f| cleans(f) && !is_ignored(&st.ignored, f)),
    );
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
        .filter(|f| {
            f.actionable && !f.cleaned() && f.chosen_size().is_none() && !is_ignored(&st.ignored, f)
        })
        .map(|f| short_name(f.rule.name.get(st.lang)))
        .collect();
    let separator = if st.lang == Lang::Zh { "、" } else { ", " };
    w.set_unknown_names(unknown.join(separator).into());
    show_session(w, st);
    show_scan_time(w, st);
    refresh_overview(w, st);
}

/// The success note at the top of the summary card.
fn show_session(w: &AppWindow, st: &State) {
    let Some(session) = st.session else {
        w.set_session(SharedString::new());
        w.set_session_detail(SharedString::new());
        return;
    };
    let total = session.freed.saturating_add(session.recycled);
    let mut detail = Vec::new();
    if let (Some(before), Some(after)) = (session.free_before, session.free_after) {
        detail.push(match st.lang {
            Lang::Zh => format!(
                "C 盘剩余 {} → {}",
                format_bytes(before),
                format_bytes(after)
            ),
            Lang::En => format!(
                "Free on C: {} → {}",
                format_bytes(before),
                format_bytes(after)
            ),
        });
    }
    if session.recycled > 0 {
        detail.push(match st.lang {
            Lang::Zh => format!("{} 在回收站", format_bytes(session.recycled)),
            Lang::En => format!("{} in the Recycle Bin", format_bytes(session.recycled)),
        });
    }
    w.set_session(
        match st.lang {
            Lang::Zh => format!("本次已清理 {}", format_bytes(total)),
            Lang::En => format!("Cleaned {} this time", format_bytes(total)),
        }
        .into(),
    );
    w.set_session_detail(detail.join(" · ").into());
}

/// The overview's suggestions, from the findings.
fn refresh_overview(w: &AppWindow, st: &mut State) {
    w.set_has_scan(st.scanned_at.is_some());
    st.plans = overview::suggestions(&st.findings, &st.ignored, st.lang);
    let items: Vec<Suggestion> = st
        .plans
        .iter()
        .map(|plan| {
            let f = &st.findings[plan.finding];
            Suggestion {
                kind: plan.kind(),
                title: plan.title.as_str().into(),
                detail: plan.detail.as_str().into(),
                size: format_bytes(plan.size).into(),
                category: f.category().index() as i32,
                icon: if plan.kind() == 0 { 5 } else { item_icon(f) },
            }
        })
        .collect();
    update_rows(&w.get_suggestions(), items);
}

/// The next row with something in it, `delta` rows away from `cursor`.
fn next_row(rows: &[Option<usize>], cursor: i32, delta: i32) -> Option<i32> {
    let len = i32::try_from(rows.len()).ok()?;
    if len == 0 {
        return None;
    }
    let mut at = if cursor < 0 {
        if delta > 0 {
            -1
        } else {
            len
        }
    } else {
        cursor
    };
    loop {
        at += delta.signum();
        if at < 0 || at >= len {
            return None;
        }
        if rows[at as usize].is_some() {
            return Some(at);
        }
    }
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

/// `Card.verdict` and `PathRow.verdict` in the UI.
fn verdict_index(verdict: Verdict) -> i32 {
    match verdict {
        Verdict::Clean => 0,
        Verdict::Depends => 1,
        Verdict::Keep => 2,
    }
}

/// `Card.recover` in the UI.
fn recover_index(recover: Recover) -> i32 {
    match recover {
        Recover::RecycleBin => 0,
        Recover::None => 1,
        Recover::MoveBack => 2,
        Recover::Unchanged => 3,
        Recover::ReEnable => 4,
    }
}

/// One row of the expanded item's list: a group heading or a path.
fn detail_row(f: &Finding, row: &DetailRow, lang: Lang, now: SystemTime) -> PathRow {
    match row {
        DetailRow::Path(p) => path_row(&f.paths[*p], lang, now),
        DetailRow::Header { bucket, paths } => {
            let members = || paths.iter().filter_map(|&p| f.paths.get(p));
            let size = members()
                .filter_map(|p| p.size)
                .fold(0u64, u64::saturating_add);
            let count = paths.len();
            let open: Vec<&FoundPath> = members().filter(|p| !p.blocked).collect();
            PathRow {
                header: true,
                path: bucket.name(lang).into(),
                age: bucket.explain(lang).into(),
                size: match lang {
                    Lang::Zh => format!("{count} 项 · {}", format_bytes(size)),
                    Lang::En if count == 1 => format!("1 item · {}", format_bytes(size)),
                    Lang::En => format!("{count} items · {}", format_bytes(size)),
                }
                .into(),
                checked: !open.is_empty() && open.iter().all(|p| p.checked),
                blocked: open.is_empty(),
                verdict: verdict_index(bucket.verdict(f.rule.verdict())),
            }
        }
    }
}

fn path_row(path: &FoundPath, lang: Lang, now: SystemTime) -> PathRow {
    let modified = match &path.entry {
        Some(entry) => entry.modified,
        None => std::fs::symlink_metadata(&path.path)
            .and_then(|m| m.modified())
            .ok(),
    };
    let age = modified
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
        header: false,
        path: shown_path(&path.path).into(),
        age: age.into(),
        size: path.size.map(format_bytes).unwrap_or_default().into(),
        checked: path.checked,
        blocked: path.blocked,
        // Only "better keep" is tagged on single entries; the rest follow
        // their group heading.
        verdict: match &path.entry {
            Some(entry) if entry.verdict == Verdict::Keep => verdict_index(Verdict::Keep),
            _ => -1,
        },
    }
}

/// Folds the expanded item; ticks not saved go back to what they were.
fn collapse(st: &mut State) {
    if let Some(i) = st.expanded.take() {
        let ticks = std::mem::take(&mut st.expanded_ticks);
        if let Some(f) = st.findings.get_mut(i) {
            for (path, checked) in f.paths.iter_mut().zip(ticks) {
                path.checked = checked;
            }
        }
    }
}

/// Expands a finding in place (one at a time) and fills in its details.
fn expand(w: &AppWindow, st: &mut State, i: usize) {
    if i >= st.findings.len() {
        return;
    }
    collapse(st);
    st.expanded = Some(i);
    st.expanded_ticks = st.findings[i].paths.iter().map(|p| p.checked).collect();
    let lang = st.lang;
    let destination = st
        .destinations
        .get(&st.findings[i].rule.id)
        .cloned()
        .unwrap_or_else(|| st.default_destination.clone());
    let f = &st.findings[i];
    w.set_drawer_group(ui_group(f.group));
    let explain = match f.note(lang) {
        Some(note) => format!("{} {note}", f.rule.explain.get(lang)),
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
    let rows = detail_rows(f);
    w.set_drawer_paths(model(
        rows.iter().map(|r| detail_row(f, r, lang, now)).collect(),
    ));
    w.set_drawer_path_total(i32::try_from(f.paths.len()).unwrap_or(i32::MAX));
    st.detail_rows = rows;
    let f = &st.findings[i];
    w.set_drawer_destination(destination.into());
    update_detail_selection(w, f, lang);
    refresh_results(w, st);
    if let Some(row) = st.rows.iter().position(|r| *r == Some(i)) {
        w.set_cursor(row as i32);
    }
}

/// Shows a finding expanded on the clean page, clearing filters that would
/// hide it.
fn reveal_finding(w: &AppWindow, st: &mut State, i: usize) {
    let Some(f) = st.findings.get(i) else { return };
    if !shown(st, f) {
        clear_filters(w, st);
    }
    w.invoke_go(page::CLEAN);
    expand(w, st, i);
}

fn update_detail_selection(w: &AppWindow, f: &Finding, lang: Lang) {
    w.set_drawer_chosen(
        match f.chosen_size() {
            Some(bytes) => match lang {
                Lang::Zh => format!("可释放 {}", format_bytes(bytes)),
                Lang::En => format!("frees {}", format_bytes(bytes)),
            },
            None => t(lang, "执行后才知道能释放多少", "known afterwards"),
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
    collapse(&mut st);
    let cancel = CancelToken::new();
    st.cancel = Some(cancel.clone());
    let excludes = st.exclude_dirs.clone();
    let snapshots = st.snapshots.clone();
    let lang = st.lang;
    drop(st);

    w.set_context_open(false);
    w.set_toast_shown(false);
    w.invoke_go(page::CLEAN);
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
        let weak_growth = weak.clone();
        let state_growth = state.clone();
        let _ = weak.upgrade_in_event_loop(move |w| {
            if let Some(map) = map {
                space::set_data(&w, map);
            }
            let mut st = lock(&state);
            st.busy = false;
            st.cancel = None;
            w.set_scanning(false);
            if let Some(outcome) = outcome {
                st.findings = outcome.findings;
                st.scanned_at = Some(SystemTime::now());
                // A new scan measures everything afresh.
                st.restorable.clear();
                st.recycled_by_rule.clear();
                st.last_recycled.clear();
                st.session = None;
                st.needs_admin = false;
                w.set_exec_needs_admin(false);
                // Items that need administrator rights are not ticked
                // for the user unless diskmate already has them; ignored
                // items are never ticked.
                let elevated = diskmate_actions::is_elevated();
                let ignored = st.ignored.clone();
                for f in st.findings.iter_mut() {
                    if (f.rule.admin && !elevated) || is_ignored(&ignored, f) {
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
                growth_page::set_rules(
                    &w,
                    st.findings
                        .iter()
                        .flat_map(|f| f.paths.iter().map(|p| (p.path.clone(), f.rule.id.clone())))
                        .collect(),
                );
                w.set_cursor(-1);
                refresh_results(&w, &mut st);
            }
            drop(st);
            // The scan may have left a new snapshot.
            load_growth(&weak_growth, &state_growth);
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
    collapse(&mut st);
    let tasks = std::mem::take(&mut st.pending);
    let lang = st.lang;
    let journal_dir = st.journal_dir.clone();
    let exclude_dirs = st.exclude_dirs.clone();
    let cancel = st.cancel_clean.clone();
    cancel.store(false, Ordering::Relaxed);
    st.running = tasks.iter().map(|t| (t.rule_id.clone(), 1)).collect();
    let count = tasks.len();
    w.set_context_open(false);
    w.set_toast_shown(false);
    w.set_exec_running(true);
    w.set_exec_progress(0.0);
    w.set_exec_done(0);
    w.set_exec_total(i32::try_from(count).unwrap_or(i32::MAX));
    refresh_results(&w, &mut st);
    drop(st);

    let weak = weak.clone();
    let state = state.clone();
    std::thread::spawn(move || {
        let before = free_space();
        let started_ms = history::now_ms();
        let journal = Journal::open(&journal_dir);
        if let Err(err) = &journal {
            tracing::error!(%err, "cannot open the journal; no action will run");
        }
        let mut totals = exec::Totals::default();
        let mut needs_admin = false;
        let mut recycled_rules = Vec::new();
        for (i, task) in tasks.iter().enumerate() {
            if cancel.load(Ordering::Relaxed) {
                tracing::info!(left = count - i, "cleaning cancelled");
                break;
            }
            set_running(&weak, &state, &task.rule_id, 2);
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
            let entries = match (&journal, outcome.recycled) {
                (Ok(journal), recycled) if recycled > 0 => {
                    recycle_entries(journal, &task.rule_id, started_ms)
                }
                _ => Vec::new(),
            };
            if !entries.is_empty() {
                recycled_rules.push(task.rule_id.clone());
            }
            record_outcome(&state, task, &outcome, &exclude_dirs, entries);
            let progress = (i + 1) as f32 / count as f32;
            let done = i32::try_from(i + 1).unwrap_or(i32::MAX);
            let rule = task.rule_id.clone();
            let state = state.clone();
            let _ = weak.upgrade_in_event_loop(move |w| {
                let mut st = lock(&state);
                st.running.insert(rule, 3);
                w.set_exec_progress(progress);
                w.set_exec_done(done);
                refresh_results(&w, &mut st);
            });
        }
        let after = free_space();
        let _ = weak.upgrade_in_event_loop(move |w| {
            let mut st = lock(&state);
            st.busy = false;
            st.running.clear();
            let session = st.session.get_or_insert_with(Session::default);
            session.freed = session.freed.saturating_add(totals.freed);
            session.recycled = session.recycled.saturating_add(totals.recycled);
            if session.free_before.is_none() {
                session.free_before = before;
            }
            session.free_after = after.or(session.free_after);
            st.needs_admin |= needs_admin;
            st.last_recycled = recycled_rules;
            w.set_exec_needs_admin(st.needs_admin);
            w.set_exec_running(false);
            refresh_results(&w, &mut st);
            show_toast(&w, &toast_text(totals, st.lang), &restore_label(&st));
            drop(st);
            show_disk(&w);
        });
    });
}

fn set_running(weak: &Weak<AppWindow>, state: &Shared, rule: &str, run: i32) {
    let rule = rule.to_string();
    let state = state.clone();
    let _ = weak.upgrade_in_event_loop(move |w| {
        let mut st = lock(&state);
        st.running.insert(rule, run);
        refresh_results(&w, &mut st);
    });
}

/// The journal entries a rule's action left in the Recycle Bin since
/// `since_ms`, newest first.
fn recycle_entries(journal: &Journal, rule: &str, since_ms: u64) -> Vec<String> {
    match journal.recent(50) {
        Ok(entries) => entries
            .into_iter()
            .filter(|e| {
                e.rule.as_deref() == Some(rule)
                    && e.started_at >= since_ms
                    && e.action == diskmate_journal::Action::Recycle
                    && e.can_undo()
            })
            .map(|e| e.id)
            .collect(),
        Err(err) => {
            tracing::warn!(%err, "cannot read the journal back");
            Vec::new()
        }
    }
}

/// "Cleaned 12.4 GB: 6.3 GB deleted directly (caches), 6.1 GB in the
/// Recycle Bin".
fn toast_text(totals: exec::Totals, lang: Lang) -> String {
    let total = totals.freed.saturating_add(totals.recycled);
    match (lang, totals.freed, totals.recycled) {
        (Lang::Zh, _, _) if total == 0 => "没有释放空间，原因写在各项下面。".into(),
        (Lang::En, _, _) if total == 0 => "No space was freed; each item says why.".into(),
        (Lang::Zh, freed, 0) => format!("已清理 {}（缓存，可自动重新生成）", format_bytes(freed)),
        (Lang::En, freed, 0) => format!(
            "Cleaned {} (caches, rebuilt when needed)",
            format_bytes(freed)
        ),
        (Lang::Zh, 0, recycled) => format!("已清理 {}，都在回收站", format_bytes(recycled)),
        (Lang::En, 0, recycled) => {
            format!("Cleaned {}, all in the Recycle Bin", format_bytes(recycled))
        }
        (Lang::Zh, freed, recycled) => format!(
            "已清理 {}：{} 已直接删除（缓存，可自动重新生成），{} 在回收站",
            format_bytes(total),
            format_bytes(freed),
            format_bytes(recycled)
        ),
        (Lang::En, freed, recycled) => format!(
            "Cleaned {}: {} deleted directly (caches), {} in the Recycle Bin",
            format_bytes(total),
            format_bytes(freed),
            format_bytes(recycled)
        ),
    }
}

/// "Restore the 6.1 GB in the Recycle Bin", when the last cleaning put
/// something there.
fn restore_label(st: &State) -> String {
    let bytes = st
        .last_recycled
        .iter()
        .filter_map(|r| st.recycled_by_rule.get(r))
        .fold(0u64, |a, b| a.saturating_add(*b));
    if bytes == 0 {
        return String::new();
    }
    match st.lang {
        Lang::Zh => format!("恢复回收站中的 {}", format_bytes(bytes)),
        Lang::En => format!("Restore the {} in the Recycle Bin", format_bytes(bytes)),
    }
}

/// Shows the bar at the bottom; it goes after [`TOAST_TIME`], or later
/// while the mouse is on it.
fn show_toast(w: &AppWindow, text: &str, restore: &str) {
    w.set_toast_text(text.into());
    w.set_toast_restore(restore.into());
    w.set_toast_shown(true);
    schedule_toast_hide(w.as_weak(), TOAST_TIME);
}

fn schedule_toast_hide(weak: Weak<AppWindow>, after: Duration) {
    TOAST_TIMER.with(|timer| {
        timer.start(slint::TimerMode::SingleShot, after, move || {
            let Some(w) = weak.upgrade() else { return };
            if w.get_toast_hovered() {
                schedule_toast_hide(w.as_weak(), Duration::from_secs(2));
            } else {
                w.set_toast_shown(false);
            }
        });
    });
}

/// Writes what a task did back into its finding, measuring its paths again
/// when the action works per path. Runs on the worker thread.
fn record_outcome(
    state: &Shared,
    task: &Task,
    outcome: &exec::Outcome,
    exclude_dirs: &[PathBuf],
    recycle_entries: Vec<String>,
) {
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
    if !recycle_entries.is_empty() {
        st.restorable
            .entry(task.rule_id.clone())
            .or_default()
            .extend(recycle_entries);
        let slot = st.recycled_by_rule.entry(task.rule_id.clone()).or_default();
        *slot = slot.saturating_add(outcome.recycled);
    }
    if let Some(f) = st.findings.iter_mut().find(|f| f.rule.id == task.rule_id) {
        f.record_run(
            outcome.status,
            outcome.removed(),
            outcome.message.clone(),
            &remaining,
        );
    }
}

/// Puts what these rules moved to the Recycle Bin in this session back,
/// then measures their paths again: they return to their groups.
fn restore(weak: &Weak<AppWindow>, state: &Shared, rules: Vec<String>) {
    let Some(w) = weak.upgrade() else { return };
    let mut st = lock(state);
    if st.busy || rules.is_empty() {
        return;
    }
    let ids: Vec<(String, String)> = rules
        .iter()
        .flat_map(|rule| {
            st.restorable
                .get(rule)
                .into_iter()
                .flatten()
                .map(move |id| (rule.clone(), id.clone()))
        })
        .collect();
    if ids.is_empty() {
        return;
    }
    st.busy = true;
    let lang = st.lang;
    let journal_dir = st.journal_dir.clone();
    let exclude_dirs = st.exclude_dirs.clone();
    let resolved = st.resolved.clone();
    drop(st);
    w.set_toast_shown(false);

    let weak = weak.clone();
    let state = state.clone();
    std::thread::spawn(move || {
        let resolved = resolved
            .unwrap_or_else(|| Arc::new(scan_job::bundled_rules().0.resolve(&SystemEnvironment)));
        let mut errors = Vec::new();
        let mut restored_rules = Vec::new();
        match Journal::open(&journal_dir) {
            Ok(journal) => {
                for (rule, id) in &ids {
                    match journal.undo(id, resolved.as_ref()) {
                        Ok(entry) => {
                            if let Some(error) = entry.undo_error {
                                errors.push(error);
                            }
                            if !restored_rules.contains(rule) {
                                restored_rules.push(rule.clone());
                            }
                        }
                        Err(err) => errors.push(exec::describe_error(&err, lang)),
                    }
                }
            }
            Err(err) => errors.push(exec::describe_error(&err, lang)),
        }
        tracing::info!(rules = ?restored_rules, errors = errors.len(), "restored from the Recycle Bin");
        // Measure the restored paths again.
        let mut sizes: HashMap<String, Vec<(PathBuf, Option<u64>)>> = HashMap::new();
        {
            let st = lock(&state);
            for rule in &restored_rules {
                if let Some(f) = st.findings.iter().find(|f| &f.rule.id == rule) {
                    sizes.insert(
                        rule.clone(),
                        f.paths.iter().map(|p| (p.path.clone(), None)).collect(),
                    );
                }
            }
        }
        for paths in sizes.values_mut() {
            for (path, size) in paths.iter_mut() {
                *size = scan_job::size_now(path, &exclude_dirs);
            }
        }
        let _ = weak.upgrade_in_event_loop(move |w| {
            let mut st = lock(&state);
            st.busy = false;
            let mut restored_bytes = 0u64;
            for rule in &restored_rules {
                st.restorable.remove(rule);
                restored_bytes = restored_bytes
                    .saturating_add(st.recycled_by_rule.remove(rule).unwrap_or(0));
                st.last_recycled.retain(|r| r != rule);
                if let Some(f) = st.findings.iter_mut().find(|f| &f.rule.id == rule) {
                    if let Some(paths) = sizes.get(rule) {
                        for (path, size) in paths {
                            if let Some(p) = f.paths.iter_mut().find(|p| &p.path == path) {
                                p.size = *size;
                            }
                        }
                        f.total = f
                            .paths
                            .iter()
                            .filter_map(|p| p.size)
                            .fold(0u64, u64::saturating_add);
                    }
                    f.last_run = None;
                    f.selected = false;
                    f.confirmed = false;
                }
            }
            if let Some(session) = st.session.as_mut() {
                session.recycled = session.recycled.saturating_sub(restored_bytes);
                session.free_after = free_space().or(session.free_after);
            }
            refresh_results(&w, &mut st);
            let text = if errors.is_empty() {
                match lang {
                    Lang::Zh => format!("已把 {} 放回原处", format_bytes(restored_bytes)),
                    Lang::En => format!("Put {} back where it was", format_bytes(restored_bytes)),
                }
            } else {
                match lang {
                    Lang::Zh => format!(
                        "有 {} 处没能放回原处：回收站里可能已经找不到它们。其他文件已放回。",
                        errors.len()
                    ),
                    Lang::En => format!(
                        "{} could not be put back; they may be gone from the Recycle Bin. The rest is back.",
                        errors.len()
                    ),
                }
            };
            drop(st);
            show_toast(&w, &text, "");
            show_disk(&w);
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
            let mut st = lock(&state);
            st.busy = false;
            // An entry undone here can no longer be restored from the
            // clean page.
            for ids in st.restorable.values_mut() {
                ids.retain(|i| *i != id);
            }
            st.restorable.retain(|_, ids| !ids.is_empty());
            drop(st);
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
    fn snapshot_size_is_the_newest_file_of_the_drive() {
        let dir = tempfile::tempdir().unwrap();
        let store = SnapshotStore::new(dir.path(), 10);
        assert_eq!(latest_snapshot_bytes(&store, 'C'), None);
        std::fs::write(dir.path().join("C-0000000001000.json"), [0u8; 10]).unwrap();
        std::fs::write(dir.path().join("C-0000000002000.json"), [0u8; 30]).unwrap();
        std::fs::write(dir.path().join("D-0000000003000.json"), [0u8; 50]).unwrap();
        assert_eq!(latest_snapshot_bytes(&store, 'C'), Some(30));
        assert_eq!(latest_snapshot_bytes(&store, 'E'), None);
    }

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

    #[test]
    fn cursor_skips_folded_headings() {
        let rows = [Some(0), Some(3), None, Some(5)];
        assert_eq!(next_row(&rows, -1, 1), Some(0));
        assert_eq!(next_row(&rows, 1, 1), Some(3));
        assert_eq!(next_row(&rows, 3, -1), Some(1));
        assert_eq!(next_row(&rows, 3, 1), None);
        assert_eq!(next_row(&rows, -1, -1), Some(3));
        assert_eq!(next_row(&[], -1, 1), None);
    }

    #[test]
    fn toast_tells_direct_deletion_and_recycle_bin_apart() {
        let gb = 1u64 << 30;
        let both = exec::Totals {
            freed: 6 * gb,
            recycled: 3 * gb,
            skipped_in_use: 0,
        };
        assert_eq!(
            toast_text(both, Lang::Zh),
            "已清理 9.0 GB：6.0 GB 已直接删除（缓存，可自动重新生成），3.0 GB 在回收站"
        );
        let direct = exec::Totals {
            recycled: 0,
            ..both
        };
        assert_eq!(
            toast_text(direct, Lang::En),
            "Cleaned 6.0 GB (caches, rebuilt when needed)"
        );
        assert!(toast_text(exec::Totals::default(), Lang::En).starts_with("No space"));
    }

    #[test]
    fn excluded_folders_must_be_full_paths_of_existing_folders() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().to_path_buf();
        let text = path.display().to_string();
        assert_eq!(
            parse_exclude(&format!("  \"{text}\" "), &[], Lang::En),
            Ok(path.clone())
        );
        assert!(parse_exclude(&text, std::slice::from_ref(&path), Lang::En)
            .unwrap_err()
            .contains("already"));
        assert!(parse_exclude("relative\\dir", &[], Lang::En)
            .unwrap_err()
            .contains("full path"));
        let missing = path.join("missing");
        assert!(parse_exclude(&missing.display().to_string(), &[], Lang::En)
            .unwrap_err()
            .contains("cannot be found"));
        assert_eq!(parse_exclude("   ", &[], Lang::En), Err(String::new()));
    }
}
