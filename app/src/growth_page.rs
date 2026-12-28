//! The growth page: compares two snapshots of a drive
//! ([`diskmate_growth`]) and lists the folders that grew the most, each with
//! a way to deal with it.
//!
//! A scan leaves a snapshot only when it could read the whole drive from
//! its master file table (diskmate or its helper has administrator rights),
//! so most users have none at first. "Take a snapshot now" asks for the
//! rights once (the helper's UAC prompt): granted, the drive is read from
//! its MFT in seconds; refused, it is read folder by folder, which takes
//! minutes, in the background, with progress and a cancel button. Either
//! way the result is saved with [`SnapshotStore::save`].
//!
//! Snapshots are only ever compared with snapshots of the same drive: the
//! list comes from [`SnapshotStore::recent`] for one letter, and the pair is
//! checked again before [`compare`] (which does not look at the drive).

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use diskmate_actions::{chat_storage, KnownFolder, KnownFolders, SystemKnownFolders};
use diskmate_growth::{compare, CompareOptions, Growth, Limits, Snapshot, SnapshotStore};
use diskmate_rules::Lang;
use diskmate_scan::{CancelToken, ScanError};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};

use crate::exec::{t, Elevator};
use crate::findings::format_bytes;
use crate::low_space::GB;
use crate::overview::signed_bytes;
use crate::{
    elevated, history, migrate_page, scan_job, ui, when, AppSettings, AppWindow,
    BackgroundSettings, ChartDot, GrowthData, GrowthLine, MenuItem,
};

/// How many snapshots the chart and the pair menu show.
const RECENT: usize = 10;
/// Progress reaches the page at most this often.
const PROGRESS_INTERVAL: Duration = Duration::from_millis(100);

/// What a folder of the table leads to.
#[derive(Debug, Clone, PartialEq)]
enum Target {
    None,
    /// A cleaning rule, by id.
    Clean(String),
    Migrate(KnownFolder),
    /// A chat program, by its index in [`diskmate_actions::ChatApp::ALL`].
    Chat(usize),
}

/// Folders the table can lead somewhere from, as comparison keys.
#[derive(Debug, Default, Clone)]
struct Targets {
    rules: Vec<(String, String)>,
    known: Vec<(String, KnownFolder)>,
    chats: Vec<(String, usize)>,
}

impl Targets {
    /// The known folders and chat folders of this computer. Reads the
    /// registry and a few files; call it on a worker thread.
    fn detect(rules: Vec<(String, String)>) -> Targets {
        let folders = SystemKnownFolders;
        let known = KnownFolder::ALL
            .iter()
            .filter_map(|&f| Some((scan_job::key(&folders.location(f).ok()?), f)))
            .collect();
        let chats = chat_storage(&folders)
            .into_iter()
            .enumerate()
            .flat_map(|(i, s)| s.locations.into_iter().map(move |p| (scan_job::key(&p), i)))
            .collect();
        Targets {
            rules,
            known,
            chats,
        }
    }

    /// A known folder itself leads to the migration wizard, a chat folder to
    /// its guide, a folder a cleaning rule covers to the clean page, and a
    /// folder inside a known folder to the wizard again.
    fn of(&self, path: &str) -> Target {
        let key = scan_job::key(Path::new(path));
        if let Some((_, f)) = self.known.iter().find(|(k, _)| *k == key) {
            return Target::Migrate(*f);
        }
        if let Some((_, i)) = self.chats.iter().find(|(k, _)| inside(&key, k)) {
            return Target::Chat(*i);
        }
        if let Some((_, id)) = self.rules.iter().find(|(k, _)| inside(&key, k)) {
            return Target::Clean(id.clone());
        }
        if let Some((_, f)) = self.known.iter().find(|(k, _)| inside(&key, k)) {
            return Target::Migrate(*f);
        }
        Target::None
    }
}

/// Whether comparison key `path` is `base` or lies inside it.
fn inside(path: &str, base: &str) -> bool {
    path == base
        || (path.len() > base.len()
            && path.starts_with(base)
            && path.as_bytes()[base.len()] == b'\\')
}

/// Everything the page shows; lives on the UI thread.
struct Page {
    lang: Lang,
    store: SnapshotStore,
    exclude_dirs: Vec<PathBuf>,
    drive: char,
    drives: Vec<char>,
    /// Readable snapshots of `drive`, newest first.
    snapshots: Vec<Snapshot>,
    /// The pair compared, as indexes into `snapshots` (`from` is older).
    from: usize,
    to: usize,
    rows: Vec<(String, Target)>,
    rules: Vec<(String, String)>,
    targets: Targets,
    loaded: bool,
    cancel: Option<CancelToken>,
    /// Counts loads, so that an older load finishing late is dropped.
    generation: u64,
}

thread_local! {
    static PAGE: RefCell<Option<Page>> = const { RefCell::new(None) };
}

fn with_page<R>(f: impl FnOnce(&mut Page) -> R) -> Option<R> {
    PAGE.with(|p| p.borrow_mut().as_mut().map(f))
}

/// Wires up the page.
pub fn install(window: &AppWindow, lang: Lang, store: SnapshotStore, exclude_dirs: Vec<PathBuf>) {
    let drive = ui::system_letter();
    PAGE.with(|p| {
        *p.borrow_mut() = Some(Page {
            lang,
            store,
            exclude_dirs,
            drive,
            drives: vec![drive],
            snapshots: Vec::new(),
            from: 1,
            to: 0,
            rows: Vec::new(),
            rules: Vec::new(),
            targets: Targets::default(),
            loaded: false,
            cancel: None,
            generation: 0,
        })
    });
    let data = window.global::<GrowthData>();

    let weak = window.as_weak();
    data.on_take_snapshot(move || {
        if let Some(w) = weak.upgrade() {
            take_snapshot(&w);
        }
    });
    data.on_cancel_snapshot(|| {
        with_page(|p| {
            if let Some(cancel) = &p.cancel {
                cancel.cancel();
            }
        });
    });
    let weak = window.as_weak();
    data.on_pick_drive(move |i| {
        let Some(w) = weak.upgrade() else { return };
        let changed = with_page(|p| match p.drives.get(i as usize) {
            Some(&d) if d != p.drive => {
                p.drive = d;
                true
            }
            _ => false,
        });
        if changed == Some(true) {
            load(&w);
        }
    });
    let weak = window.as_weak();
    data.on_pick_pair(move |i| {
        let Some(w) = weak.upgrade() else { return };
        with_page(|p| {
            let n = p.snapshots.len();
            let i = i.max(0) as usize;
            if i < n {
                // "From": an older snapshot than "to".
                if i >= 1 {
                    p.from = i;
                    if p.to >= i {
                        p.to = i - 1;
                    }
                }
            } else if i - n + 1 < n {
                let j = i - n;
                p.to = j;
                if p.from <= j {
                    p.from = j + 1;
                }
            }
        });
        show(&w);
    });
    let weak = window.as_weak();
    data.on_row_action(move |i| {
        let Some(w) = weak.upgrade() else { return };
        let Some(target) = with_page(|p| p.rows.get(i as usize).map(|r| r.1.clone())).flatten()
        else {
            return;
        };
        match target {
            Target::Clean(id) => w.invoke_reveal_rule(id.into()),
            Target::Migrate(folder) => migrate_page::open_with(&w, folder),
            Target::Chat(index) => migrate_page::open_chat(&w, index),
            Target::None => {}
        }
    });
    let weak = window.as_weak();
    data.on_row_menu(move |i, action| {
        let Some(w) = weak.upgrade() else { return };
        let Some(path) = with_page(|p| p.rows.get(i as usize).map(|r| r.0.clone())).flatten()
        else {
            return;
        };
        match action {
            0 => ui::show_in_explorer(Path::new(&path)),
            1 => w.invoke_copy_text(path.into()),
            _ => w.global::<AppSettings>().invoke_add_exclude(path.into()),
        }
    });
}

/// Rules that found something in the last scan, with their paths, so that
/// folders they cover lead to the clean page.
pub fn set_rules(w: &AppWindow, rules: Vec<(PathBuf, String)>) {
    let rules: Vec<(String, String)> = rules
        .into_iter()
        .map(|(path, id)| (scan_job::key(&path), id))
        .collect();
    with_page(|p| {
        p.rules = rules.clone();
        p.targets.rules = rules;
    });
    show(w);
}

/// The store after "Keep the last N scans" changed in Settings.
pub fn set_store(store: SnapshotStore) {
    with_page(|p| p.store = store);
}

/// Folders a snapshot taken from now on leaves out.
pub fn set_excludes(dirs: Vec<PathBuf>) {
    with_page(|p| p.exclude_dirs = dirs);
}

/// Reads the snapshots again when the page is opened (a scan may have
/// left a new one).
pub fn page_shown(w: &AppWindow) {
    load(w);
}

/// Reads the snapshot list and the snapshots of the current drive on a
/// worker thread, then shows them.
fn load(w: &AppWindow) {
    let Some((store, drive, rules, generation, first)) = with_page(|p| {
        p.generation += 1;
        (
            p.store.clone(),
            p.drive,
            p.rules.clone(),
            p.generation,
            !p.loaded,
        )
    }) else {
        return;
    };
    if first {
        w.global::<GrowthData>().set_state(0);
    }
    let weak = w.as_weak();
    std::thread::spawn(move || {
        let mut drives: Vec<char> = ('A'..='Z')
            .filter(|&d| store.list(d).is_ok_and(|l| !l.is_empty()))
            .collect();
        let system = ui::system_letter();
        if !drives.contains(&system) {
            drives.insert(0, system);
        }
        let snapshots = store.recent(drive, RECENT).unwrap_or_else(|err| {
            tracing::warn!(%err, "cannot read the growth snapshots");
            Vec::new()
        });
        let targets = Targets::detect(rules);
        let _ = weak.upgrade_in_event_loop(move |w| {
            let current = with_page(|p| {
                if p.generation != generation {
                    return false;
                }
                p.drives = drives;
                p.snapshots = snapshots;
                p.from = 1;
                p.to = 0;
                p.targets = targets;
                p.loaded = true;
                true
            });
            if current == Some(true) {
                show(&w);
            }
        });
    });
}

/// Fills in the page from the loaded snapshots.
fn show(w: &AppWindow) {
    let threshold = u64::try_from(w.global::<BackgroundSettings>().get_low_space_gb()).unwrap_or(0);
    let data = w.global::<GrowthData>();
    let Some(view) = with_page(|p| view(p, threshold)) else {
        return;
    };
    if let Some(rows) = &view.rows {
        with_page(|p| p.rows = rows.iter().map(|r| (r.0.clone(), r.2.clone())).collect());
    }
    data.set_drive(view.drive.into());
    data.set_drives(model(view.drives));
    data.set_note(view.note.into());
    if !view.loaded {
        return;
    }
    data.set_state(view.state);
    data.set_empty_title(view.empty_title.into());
    data.set_empty_text(view.empty_text.into());
    data.set_pair(view.pair.into());
    data.set_pairs(model(view.pairs));
    if let Some(figures) = view.figures {
        data.set_used_delta(figures.used_delta.into());
        data.set_used_range(figures.used_range.into());
        data.set_top_name(figures.top_name.into());
        data.set_top_detail(figures.top_detail.into());
        data.set_new_count(figures.new_count.into());
        data.set_new_detail(figures.new_detail.into());
    }
    data.set_chart_dots(model(view.chart.dots));
    data.set_chart_labels(model(
        view.chart
            .labels
            .into_iter()
            .map(SharedString::from)
            .collect(),
    ));
    data.set_alert_y(view.chart.alert_y);
    data.set_alert_label(view.alert_label.into());
    data.set_rows(model(
        view.rows
            .unwrap_or_default()
            .into_iter()
            .map(|r| r.1)
            .collect(),
    ));
}

struct Figures {
    used_delta: String,
    used_range: String,
    top_name: String,
    top_detail: String,
    new_count: String,
    new_detail: String,
}

struct View {
    loaded: bool,
    state: i32,
    drive: String,
    drives: Vec<MenuItem>,
    note: String,
    empty_title: String,
    empty_text: String,
    pair: String,
    pairs: Vec<MenuItem>,
    figures: Option<Figures>,
    chart: Chart,
    alert_label: String,
    rows: Option<Vec<(String, GrowthLine, Target)>>,
}

fn item(text: String, checked: bool, separated: bool, enabled: bool) -> MenuItem {
    MenuItem {
        text: text.into(),
        checked,
        separated,
        enabled,
    }
}

fn view(p: &Page, threshold_gb: u64) -> View {
    let lang = p.lang;
    let now = history::now_ms();
    let letter = p.drive;
    let drive = format!("{letter}:");
    let drives = p
        .drives
        .iter()
        .map(|&d| item(format!("{d}:"), d == p.drive, false, true))
        .collect();
    let n = p.snapshots.len();
    let mut v = View {
        loaded: p.loaded,
        state: match n {
            0 => 1,
            1 => 2,
            _ => 3,
        },
        drive,
        drives,
        note: String::new(),
        empty_title: String::new(),
        empty_text: String::new(),
        pair: String::new(),
        pairs: Vec::new(),
        figures: None,
        chart: Chart::default(),
        alert_label: match lang {
            Lang::Zh => format!("剩余 {threshold_gb} GB 提醒线"),
            Lang::En => format!("{threshold_gb} GB free alert line"),
        },
        rows: None,
    };
    let walk = t(
        lang,
        "普通扫描只读清理规则用到的文件夹，拿不到整个盘的目录树，所以不会留下快照。点「立即拍快照」读一遍整个盘：同意管理员授权后读主文件表，几秒钟；不授权就逐个文件夹读取，要几分钟，可以随时取消。",
        "A normal scan only reads the folders the cleaning rules need, not the whole drive, so it leaves no snapshot. \"Take a snapshot now\" reads the whole drive: with administrator rights from the master file table in seconds, without them folder by folder in a few minutes (you can cancel).",
    );
    match n {
        0 => {
            v.note = match lang {
                Lang::Zh => format!("{letter} 盘 · 还没有快照"),
                Lang::En => format!("{letter}: · no snapshot yet"),
            };
            v.empty_title = t(lang, "还没有可以对比的快照", "No snapshot to compare yet");
            v.empty_text = walk;
            return v;
        }
        1 => {
            let when = when::day_time(p.snapshots[0].taken_at_ms(), now, lang);
            v.note = match lang {
                Lang::Zh => format!("{letter} 盘 · 有 1 份快照"),
                Lang::En => format!("{letter}: · 1 snapshot"),
            };
            v.empty_title = t(
                lang,
                "再拍一次才能对比增长",
                "Take one more snapshot to see the growth",
            );
            v.empty_text = match lang {
                Lang::Zh => format!(
                    "已有一份快照（{when}）。过几天再拍一次，或者再做一次能读到整个盘的扫描，这里就会列出涨得最多的文件夹。"
                ),
                Lang::En => format!(
                    "There is one snapshot ({when}). Take another in a few days, or scan with administrator rights, and the folders that grew the most show here."
                ),
            };
            v.chart = chart(&p.snapshots, None);
            return v;
        }
        _ => {}
    }

    let (from, to) = (p.from.min(n - 1), p.to.min(n - 2));
    let (older, newer) = (&p.snapshots[from], &p.snapshots[to]);
    let label = |s: &Snapshot| when::day_time(s.taken_at_ms(), now, lang);
    v.pair = format!("{} → {}", label(older), label(newer));
    v.note = match (lang, from == 1 && to == 0) {
        (Lang::Zh, true) => format!("{letter} 盘 · 和上次快照对比"),
        (Lang::Zh, false) => format!("{letter} 盘 · 对比两份快照"),
        (Lang::En, true) => format!("{letter}: · compared with the previous snapshot"),
        (Lang::En, false) => format!("{letter}: · comparing two snapshots"),
    };
    let (from_word, to_word) = match lang {
        Lang::Zh => ("从", "到"),
        Lang::En => ("From", "To"),
    };
    for (i, s) in p.snapshots.iter().enumerate() {
        v.pairs.push(item(
            format!("{from_word}  {}", label(s)),
            i == from,
            false,
            i >= 1,
        ));
    }
    for (i, s) in p.snapshots.iter().enumerate() {
        v.pairs.push(item(
            format!("{to_word}  {}", label(s)),
            i == to,
            i == 0,
            i + 1 < n,
        ));
    }

    // compare() matches folders by path only; never compare two drives.
    if older.drive() != newer.drive() {
        tracing::warn!(
            older = %older.drive(),
            newer = %newer.drive(),
            "snapshots of different drives; not compared"
        );
        return v;
    }
    let growth = compare(older, newer, &CompareOptions::default());
    v.figures = Some(figures(&growth, lang));
    let total = disk_total(letter);
    let alert = (threshold_gb > 0)
        .then(|| total.map(|t| t.saturating_sub(threshold_gb.saturating_mul(GB))))
        .flatten();
    v.chart = chart(&p.snapshots, alert);
    v.rows = Some(rows(&growth, &p.targets));
    v
}

fn figures(growth: &Growth, lang: Lang) -> Figures {
    let zh = lang == Lang::Zh;
    let top = growth.top.iter().find(|f| f.delta() > 0);
    let biggest_new = growth.new_folders.first();
    Figures {
        used_delta: signed_bytes(growth.total.delta()),
        used_range: format!(
            "{} → {}",
            format_bytes(growth.total.before),
            format_bytes(growth.total.after)
        ),
        top_name: top.map_or_else(|| "—".into(), |f| leaf(&f.path)),
        top_detail: top.map_or_else(
            || t(lang, "没有变大的文件夹", "No folder grew"),
            |f| match f.percent() {
                Some(pct) if zh => format!("{}，{}", signed_bytes(f.delta()), percent(pct)),
                Some(pct) => format!("{}, {}", signed_bytes(f.delta()), percent(pct)),
                None if zh => format!("{}，新出现", signed_bytes(f.delta())),
                None => format!("{}, new", signed_bytes(f.delta())),
            },
        ),
        new_count: if zh {
            format!("{} 个", growth.new_folders.len())
        } else {
            growth.new_folders.len().to_string()
        },
        // Not "created": a folder below 1 MiB in the older snapshot also
        // counts as new.
        new_detail: biggest_new.map_or_else(
            || t(lang, "没有 100 MB 以上的新文件夹", "None of 100 MB or more"),
            |f| format!("{} {}", leaf(&f.path), format_bytes(f.change.after)),
        ),
    }
}

fn rows(growth: &Growth, targets: &Targets) -> Vec<(String, GrowthLine, Target)> {
    let shown: Vec<_> = growth.top.iter().filter(|f| f.delta() > 0).collect();
    let max = shown.iter().map(|f| f.delta()).max().unwrap_or(1).max(1);
    shown
        .into_iter()
        .map(|f| {
            let target = targets.of(&f.path);
            let line = GrowthLine {
                path: f.path.as_str().into(),
                before: format_bytes(f.change.before).into(),
                after: format_bytes(f.change.after).into(),
                delta: signed_bytes(f.delta()).into(),
                bar: f.delta() as f32 / max as f32,
                percent: f.percent().map(percent).unwrap_or_default().into(),
                is_new: f.is_new,
                action: match target {
                    Target::None => 0,
                    Target::Clean(_) => 1,
                    Target::Migrate(_) => 2,
                    Target::Chat(_) => 3,
                },
            };
            (f.path.clone(), line, target)
        })
        .collect()
}

/// `+9.9%`, `+458%`.
fn percent(pct: f64) -> String {
    if pct.abs() < 100.0 {
        format!("{pct:+.1}%")
    } else {
        format!("{pct:+.0}%")
    }
}

/// The last component of a path: `C:\Users\me\Downloads` → `Downloads`.
fn leaf(path: &str) -> String {
    path.trim_end_matches('\\')
        .rsplit('\\')
        .next()
        .unwrap_or(path)
        .to_string()
}

fn disk_total(letter: char) -> Option<u64> {
    diskmate_actions::disk_space(Path::new(&format!("{letter}:\\")))
        .ok()
        .map(|(_, total)| total)
}

/// The chart of used space: the points as fractions of the chart's box,
/// the date under each, and the alert line.
#[derive(Debug, Default, Clone, PartialEq)]
struct Chart {
    dots: Vec<ChartDot>,
    labels: Vec<String>,
    alert_y: f32,
}

/// `snapshots` newest first; `alert` is the used space at which the drive
/// is below the alert line.
fn chart(snapshots: &[Snapshot], alert: Option<u64>) -> Chart {
    let mut points: Vec<(u64, u64)> = snapshots
        .iter()
        .take(RECENT)
        .map(|s| (s.taken_at_ms(), s.total().allocated))
        .collect();
    points.reverse();
    chart_of(&points, alert)
}

fn chart_of(points: &[(u64, u64)], alert: Option<u64>) -> Chart {
    let mut chart = Chart {
        alert_y: -1.0,
        ..Chart::default()
    };
    if points.is_empty() {
        return chart;
    }
    let mut low = points.iter().map(|p| p.1).min().unwrap_or(0) as f64;
    let mut high = points.iter().map(|p| p.1).max().unwrap_or(0) as f64;
    if let Some(a) = alert {
        low = low.min(a as f64);
        high = high.max(a as f64);
    }
    // Some room above and below, so a flat line sits in the middle.
    let pad = ((high - low) * 0.12).max(GB as f64);
    let (low, high) = (low - pad, high + pad);
    let y = |v: f64| 1.0 - (v - low) / (high - low);
    let step = if points.len() > 1 {
        1.0 / (points.len() - 1) as f64
    } else {
        0.0
    };
    // A single point sits in the middle.
    let x = |i: usize| {
        if points.len() > 1 {
            i as f64 * step
        } else {
            0.5
        }
    };
    for (i, &(_, used)) in points.iter().enumerate() {
        chart.dots.push(ChartDot {
            x: x(i) as f32,
            y: y(used as f64) as f32,
        });
    }
    chart.labels = points.iter().map(|p| when::short_day(p.0)).collect();
    if let Some(a) = alert {
        chart.alert_y = y(a as f64) as f32;
    }
    chart
}

fn model<T: Clone + 'static>(items: Vec<T>) -> ModelRc<T> {
    ModelRc::new(VecModel::from(items))
}

/// "Take a snapshot now": asks for administrator rights, reads the drive
/// (MFT when granted, folder by folder otherwise) and saves the snapshot.
fn take_snapshot(w: &AppWindow) {
    let Some((lang, store, excludes, letter, cancel)) = with_page(|p| {
        if p.cancel.is_some() {
            return None;
        }
        let cancel = CancelToken::new();
        p.cancel = Some(cancel.clone());
        Some((
            p.lang,
            p.store.clone(),
            p.exclude_dirs.clone(),
            p.drive,
            cancel,
        ))
    })
    .flatten() else {
        return;
    };
    let data = w.global::<GrowthData>();
    data.set_take_error(SharedString::new());
    data.set_take_fraction(-1.0);
    data.set_take_detail(SharedString::new());
    data.set_take_title(
        t(
            lang,
            "正在请求管理员授权…",
            "Asking for administrator rights…",
        )
        .into(),
    );
    data.set_taking(true);
    let weak = w.as_weak();
    std::thread::spawn(move || {
        let root = PathBuf::from(format!("{letter}:\\"));
        let granted = diskmate_actions::is_elevated()
            || elevated::is_running()
            || match elevated::Shared.ensure() {
                Ok(()) => true,
                Err(err) => {
                    tracing::info!(%err, "no administrator rights for the snapshot");
                    false
                }
            };
        let title = match (lang, granted) {
            (Lang::Zh, true) => format!("正在读取 {letter} 盘的主文件表，通常几秒钟"),
            (Lang::Zh, false) => {
                format!("没有授权，正在逐个文件夹读取 {letter} 盘，要几分钟，可以随时取消")
            }
            (Lang::En, true) => format!("Reading the master file table of {letter}: (seconds)"),
            (Lang::En, false) => format!(
                "No administrator rights: reading {letter}: folder by folder, this takes a few minutes"
            ),
        };
        let used = diskmate_actions::disk_space(&root)
            .ok()
            .map(|(free, total)| total.saturating_sub(free))
            .filter(|&u| u > 0);
        let _ = weak.upgrade_in_event_loop({
            let title = title.clone();
            move |w| w.global::<GrowthData>().set_take_title(title.into())
        });
        let mut last = Instant::now() - PROGRESS_INTERVAL;
        let progress_weak = weak.clone();
        let started = Instant::now();
        let result = scan_job::read_drive(&root, &excludes, &cancel, |progress| {
            if last.elapsed() < PROGRESS_INTERVAL {
                return;
            }
            last = Instant::now();
            let fraction = used.map_or(-1.0, |u| {
                (progress.allocated as f64 / u as f64).min(0.99) as f32
            });
            let detail = match lang {
                Lang::Zh => format!(
                    "{} 个文件 · {} · {}",
                    crate::space::count(progress.files, lang),
                    format_bytes(progress.allocated),
                    progress.current_dir.display()
                ),
                Lang::En => format!(
                    "{} files · {} · {}",
                    crate::space::count(progress.files, lang),
                    format_bytes(progress.allocated),
                    progress.current_dir.display()
                ),
            };
            let _ = progress_weak.upgrade_in_event_loop(move |w| {
                let data = w.global::<GrowthData>();
                data.set_take_fraction(fraction);
                data.set_take_detail(detail.into());
            });
        });
        let error = match result {
            Ok(drive) => {
                let snapshot =
                    Snapshot::from_tree(&drive.tree, letter, SystemTime::now(), Limits::default());
                match store.save(&snapshot) {
                    Ok(path) => {
                        tracing::info!(
                            path = %path.display(),
                            from_mft = drive.from_mft,
                            elapsed_ms = started.elapsed().as_millis() as u64,
                            folders = snapshot.folders().len(),
                            "snapshot taken from the growth page"
                        );
                        None
                    }
                    Err(err) => {
                        tracing::warn!(%err, "cannot save the snapshot");
                        Some(match lang {
                            Lang::Zh => format!("快照没能保存：{err}"),
                            Lang::En => format!("The snapshot could not be saved: {err}"),
                        })
                    }
                }
            }
            Err(ScanError::Cancelled) => None,
            Err(err) => {
                tracing::warn!(%err, "cannot read the drive for a snapshot");
                Some(match lang {
                    Lang::Zh => format!("没能读取 {letter} 盘：{err}"),
                    Lang::En => format!("Could not read {letter}: {err}"),
                })
            }
        };
        let _ = weak.upgrade_in_event_loop(move |w| {
            with_page(|p| p.cancel = None);
            let data = w.global::<GrowthData>();
            data.set_taking(false);
            data.set_take_error(error.unwrap_or_default().into());
            load(&w);
            w.invoke_snapshots_changed();
        });
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inside_compares_whole_components() {
        assert!(inside(r"c:\users\me\downloads", r"c:\users\me\downloads"));
        assert!(inside(r"c:\users\me\downloads\x", r"c:\users\me\downloads"));
        assert!(!inside(r"c:\users\me\downloads2", r"c:\users\me\downloads"));
        assert!(!inside(r"c:\users\me", r"c:\users\me\downloads"));
    }

    #[test]
    fn targets_prefer_known_folders_then_chat_then_rules() {
        let targets = Targets {
            rules: vec![
                (r"c:\users\me\downloads".into(), "downloads".into()),
                (r"c:\users\me\appdata\local\temp".into(), "user-temp".into()),
            ],
            known: vec![(r"c:\users\me\downloads".into(), KnownFolder::Downloads)],
            chats: vec![(r"c:\users\me\documents\wechat files".into(), 0)],
        };
        assert_eq!(
            targets.of(r"C:\Users\me\Downloads"),
            Target::Migrate(KnownFolder::Downloads)
        );
        assert_eq!(
            targets.of(r"C:\Users\me\AppData\Local\Temp\x"),
            Target::Clean("user-temp".into())
        );
        assert_eq!(
            targets.of(r"C:\Users\me\Documents\WeChat Files\wxid"),
            Target::Chat(0)
        );
        assert_eq!(targets.of(r"C:\ProgramData\Package Cache"), Target::None);
    }

    #[test]
    fn chart_puts_the_alert_line_on_the_same_scale() {
        let points = [(1, 190 * GB), (2, 192 * GB), (3, 196 * GB)];
        let chart = chart_of(&points, Some(217 * GB));
        assert_eq!(chart.dots.len(), 3);
        assert!(chart.alert_y >= 0.0 && chart.alert_y < chart.dots[2].y);
        assert!(chart.dots[0].y > chart.dots[2].y, "more used is higher");
        assert_eq!((chart.dots[0].x, chart.dots[2].x), (0.0, 1.0));
        assert_eq!(chart.labels.len(), 3);
        let none = chart_of(&points, None);
        assert!(none.alert_y < 0.0);
    }

    #[test]
    fn percents_and_names() {
        assert_eq!(percent(9.94), "+9.9%");
        assert_eq!(percent(458.3), "+458%");
        assert_eq!(leaf(r"C:\Users\me\Downloads"), "Downloads");
        assert_eq!(leaf(r"C:\"), "C:");
    }
}
