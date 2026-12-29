//! The software page: installed programs by the space they take
//! ([`diskmate_software::rank`]), each with its own uninstaller, and the
//! folders uninstalled programs seem to have left behind
//! ([`diskmate_software::find_leftovers`]).
//!
//! Nothing is uninstalled silently: "Uninstall" starts the program's own
//! uninstaller (or opens Settings > Apps). Leftovers are only a guess, so
//! none is ticked; ticked ones go to the Recycle Bin.
//!
//! The list is read once, on a worker thread, the first time the page is
//! opened; program folders outside a scanned tree are measured one by one,
//! which takes a while on the first visit. "Refresh" reads it again while
//! the old list stays shown.
//!
//! After "Uninstall", the row says "Uninstalling…" and a worker thread
//! waits for the uninstaller and checks the program's registry entry every
//! few seconds ([`UninstallWatch`] decides when it is over). When the
//! window gets the focus back, the entries are checked at once. A program
//! whose entry is gone leaves the list and the leftovers are looked for
//! again.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, UNIX_EPOCH};

use diskmate_rules::{Lang, Resolved, SystemEnvironment};
use diskmate_software::{
    default_roots, find_leftovers, installed_apps, launch_uninstaller,
    open_installed_apps_settings, program_folders, rank, recycle_leftovers, uninstall_launch,
    InstalledApp, InstalledIndex, Leftover, LeftoverOptions, RankedApp, ScanSizes, SharedDirs,
    SizeSource, Source, UninstallError, UninstallState, UninstallWatch,
};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};

use crate::exec::t;
use crate::findings::format_bytes;
use crate::{history, scan_job, ui, when, AppLine, AppWindow, LeftoverLine, SoftwareData};

struct Page {
    lang: Lang,
    exclude_dirs: Vec<PathBuf>,
    apps: Vec<RankedApp>,
    leftovers: Vec<(Leftover, bool)>,
    /// Indexes into `apps` of the rows shown, in order.
    shown: Vec<usize>,
    search: String,
    sort: i32,
    loaded: bool,
    loading: bool,
    /// "Refresh" is reading the lists again.
    refreshing: bool,
    /// Programs whose uninstaller is running.
    uninstalling: Vec<Key>,
    guard: Option<Arc<Resolved>>,
}

/// Identifies a program: where its registry entry is and the entry's name.
type Key = (Source, String);

fn key(app: &InstalledApp) -> Key {
    (app.source, app.key_name.clone())
}

/// Whether the registry entry `key` is among `apps`.
fn listed(apps: &[InstalledApp], key: &Key) -> bool {
    apps.iter()
        .any(|a| a.source == key.0 && a.key_name == key.1)
}

/// How often a running uninstall is checked.
const POLL: Duration = Duration::from_secs(3);

impl Page {
    fn new(lang: Lang, exclude_dirs: Vec<PathBuf>) -> Self {
        Self {
            lang,
            exclude_dirs,
            apps: Vec::new(),
            leftovers: Vec::new(),
            shown: Vec::new(),
            search: String::new(),
            sort: 0,
            loaded: false,
            loading: false,
            refreshing: false,
            uninstalling: Vec::new(),
            guard: None,
        }
    }

    /// Ends the watch on `key` in `state` ([`UninstallState::Gone`] drops
    /// the program from the list). Returns the program's name, or `None`
    /// if the watch had already ended.
    fn finish_uninstall(&mut self, key: &Key, state: UninstallState) -> Option<String> {
        let at = self.uninstalling.iter().position(|k| k == key)?;
        if state == UninstallState::Running {
            return None;
        }
        self.uninstalling.remove(at);
        let name = self
            .apps
            .iter()
            .find(|a| a.app.source == key.0 && a.app.key_name == key.1)
            .map(|a| a.app.name.clone())
            .unwrap_or_else(|| key.1.clone());
        if state == UninstallState::Gone {
            self.apps
                .retain(|a| a.app.source != key.0 || a.app.key_name != key.1);
        }
        Some(name)
    }

    /// Replaces the leftovers with `found`, keeping the ticks of those
    /// still there. Returns how many were not listed before.
    fn merge_leftovers(&mut self, found: Vec<Leftover>) -> usize {
        let old = std::mem::take(&mut self.leftovers);
        let mut new = 0;
        self.leftovers = found
            .into_iter()
            .map(|l| match old.iter().find(|(o, _)| o.path == l.path) {
                Some((_, checked)) => (l, *checked),
                None => {
                    new += 1;
                    (l, false)
                }
            })
            .collect();
        new
    }
}

thread_local! {
    static PAGE: RefCell<Option<Page>> = const { RefCell::new(None) };
}

fn with<R>(f: impl FnOnce(&mut Page) -> R) -> Option<R> {
    PAGE.with(|p| p.borrow_mut().as_mut().map(f))
}

/// Shows `text` under the list: good news in green (`ok`), otherwise in
/// amber, with an optional `link` to the leftovers tab after it.
fn say(data: &SoftwareData, text: impl Into<SharedString>, ok: bool, link: &str) {
    data.set_message(text.into());
    data.set_message_ok(ok);
    data.set_message_link(link.into());
}

pub fn install(window: &AppWindow, lang: Lang, exclude_dirs: Vec<PathBuf>) {
    PAGE.with(|p| *p.borrow_mut() = Some(Page::new(lang, exclude_dirs)));
    let data = window.global::<SoftwareData>();
    data.set_sort_label(sort_label(0, lang).into());

    let weak = window.as_weak();
    data.on_search_edited(move |text| {
        let Some(w) = weak.upgrade() else { return };
        with(|p| p.search = text.trim().to_lowercase());
        show(&w);
    });
    let weak = window.as_weak();
    data.on_set_sort(move |kind| {
        let Some(w) = weak.upgrade() else { return };
        with(|p| p.sort = kind);
        w.global::<SoftwareData>()
            .set_sort_label(sort_label(kind, lang).into());
        show(&w);
    });
    let weak = window.as_weak();
    data.on_uninstall(move |row| {
        if let Some(w) = weak.upgrade() {
            uninstall(&w, row);
        }
    });
    let weak = window.as_weak();
    data.on_refresh(move || {
        let Some(w) = weak.upgrade() else { return };
        let start = with(|p| {
            let start = p.loaded && !p.loading && !p.refreshing;
            p.refreshing |= start;
            start
        });
        if start == Some(true) {
            w.global::<SoftwareData>().set_refreshing(true);
            load(&w, true);
        }
    });
    let weak = window.as_weak();
    data.on_show_leftovers(move || {
        let Some(w) = weak.upgrade() else { return };
        let data = w.global::<SoftwareData>();
        say(&data, "", false, "");
        data.set_tab(1);
    });
    let weak = window.as_weak();
    data.on_app_menu(move |row, action| {
        let Some(w) = weak.upgrade() else { return };
        let Some(app) = app_at(row) else { return };
        let lang = with(|p| p.lang).unwrap_or(Lang::En);
        let data = w.global::<SoftwareData>();
        say(&data, "", false, "");
        match action {
            0 => match app
                .measured_dir
                .as_ref()
                .or(app.app.install_location.as_ref())
            {
                Some(dir) if dir.is_dir() => ui::open_folder(dir),
                _ => say(
                    &data,
                    t(
                        lang,
                        "这个软件没有登记安装目录。",
                        "This program did not register its install folder.",
                    ),
                    false,
                    "",
                ),
            },
            1 => match uninstall_launch(
                &app.app,
                diskmate_actions::system_dir().as_deref(),
                &|p: &Path| p.exists(),
            ) {
                Ok(launch) => w.invoke_copy_text(
                    format!("\"{}\" {}", launch.program.display(), launch.args)
                        .trim_end()
                        .into(),
                ),
                Err(_) => match &app.app.uninstall_command {
                    Some(command) => w.invoke_copy_text(command.as_str().into()),
                    None => say(
                        &data,
                        t(
                            lang,
                            "这个软件没有卸载命令。",
                            "This program has no uninstall command.",
                        ),
                        false,
                        "",
                    ),
                },
            },
            _ => {
                if let Err(err) = open_installed_apps_settings() {
                    tracing::warn!(%err, "cannot open Settings > Apps");
                }
            }
        }
    });
    let weak = window.as_weak();
    data.on_toggle_leftover(move |i| {
        let Some(w) = weak.upgrade() else { return };
        with(|p| {
            if let Some(l) = p.leftovers.get_mut(i as usize) {
                l.1 = !l.1;
            }
        });
        show(&w);
    });
    data.on_open_leftover(|i| {
        if let Some(path) =
            with(|p| p.leftovers.get(i as usize).map(|l| l.0.path.clone())).flatten()
        {
            ui::open_folder(&path);
        }
    });
    data.on_open_picked(|| {
        let path = with(|p| {
            let picked: Vec<&PathBuf> = p
                .leftovers
                .iter()
                .filter(|l| l.1)
                .map(|l| &l.0.path)
                .collect();
            (picked.len() == 1).then(|| picked[0].clone())
        })
        .flatten();
        if let Some(path) = path {
            ui::open_folder(&path);
        }
    });
    let weak = window.as_weak();
    data.on_recycle(move || {
        if let Some(w) = weak.upgrade() {
            recycle(&w);
        }
    });
}

/// Folders the leftover search leaves out (changed in Settings).
pub fn set_excludes(dirs: Vec<PathBuf>) {
    with(|p| p.exclude_dirs = dirs);
}

/// Reads the list the first time the page is opened.
pub fn page_shown(w: &AppWindow) {
    let start = with(|p| {
        let start = !p.loaded && !p.loading;
        p.loading |= start;
        start
    });
    if start == Some(true) {
        load(w, false);
    }
}

fn app_at(row: i32) -> Option<RankedApp> {
    with(|p| {
        let i = *p.shown.get(usize::try_from(row).ok()?)?;
        p.apps.get(i).cloned()
    })
    .flatten()
}

fn sort_label(kind: i32, lang: Lang) -> String {
    match kind {
        1 => t(lang, "名称", "Name"),
        2 => t(lang, "安装日期", "Installed on"),
        _ => t(lang, "占用", "Space"),
    }
}

/// The leftover search, with the folders excluded in Settings left out.
fn detect_leftovers(apps: &[InstalledApp], excludes: &[PathBuf]) -> Vec<Leftover> {
    let sizes = ScanSizes::new(std::iter::empty());
    let index = InstalledIndex::new(apps, &program_folders());
    let options = LeftoverOptions {
        extra_ignored: excludes
            .iter()
            .filter_map(|d| Some(d.file_name()?.to_string_lossy().into_owned()))
            .collect(),
        ..LeftoverOptions::default()
    };
    find_leftovers(&default_roots(), &index, &sizes, &options)
}

/// Reads the installed programs and the leftovers on a worker thread. The
/// first time (`refresh` false) the page shows a spinner instead of the
/// lists; a refresh keeps the old lists (and the search, the order and the
/// scroll position) until the new ones are ready.
fn load(w: &AppWindow, refresh: bool) {
    let Some((lang, excludes)) = with(|p| (p.lang, p.exclude_dirs.clone())) else {
        return;
    };
    let data = w.global::<SoftwareData>();
    if !refresh {
        data.set_loading(true);
        data.set_loading_text(
            t(
                lang,
                "正在统计已安装软件的占用，第一次要几十秒…",
                "Measuring the installed programs; the first time takes a little while…",
            )
            .into(),
        );
    }
    let weak = w.as_weak();
    std::thread::spawn(move || {
        let started = Instant::now();
        let apps = installed_apps();
        let leftovers = detect_leftovers(&apps, &excludes);
        let ranked = rank(
            apps,
            &ScanSizes::new(std::iter::empty()),
            &SharedDirs::system(),
        );
        tracing::info!(
            programs = ranked.len(),
            leftovers = leftovers.len(),
            refresh,
            elapsed_ms = started.elapsed().as_millis() as u64,
            "software list ready"
        );
        let _ = weak.upgrade_in_event_loop(move |w| {
            with(|p| {
                p.apps = ranked;
                p.merge_leftovers(leftovers);
                p.loaded = true;
                p.loading = false;
                p.refreshing = false;
            });
            let data = w.global::<SoftwareData>();
            data.set_loading(false);
            data.set_refreshing(false);
            show(&w);
        });
    });
}

/// "Uninstall" on row `row`: starts the program's uninstaller and watches
/// it until the program's registry entry is gone or the uninstall looks
/// over (see [`UninstallWatch`]).
fn uninstall(w: &AppWindow, row: i32) {
    let Some(app) = app_at(row) else { return };
    let key = key(&app.app);
    let Some(lang) = with(|p| {
        if p.uninstalling.contains(&key) {
            return None;
        }
        p.uninstalling.push(key.clone());
        Some(p.lang)
    })
    .flatten() else {
        return;
    };
    say(&w.global::<SoftwareData>(), "", false, "");
    show(w);
    let weak = w.as_weak();
    // Starting it may wait for the administrator prompt.
    std::thread::spawn(move || {
        let name = app.app.name.clone();
        let started = match launch_uninstaller(&app.app) {
            Ok(uninstaller) => Ok(Some(uninstaller)),
            // The user may uninstall it there; keep watching the entry.
            Err(UninstallError::NoCommand(_)) | Err(UninstallError::NotFound(_)) => {
                open_installed_apps_settings().map(|()| None)
            }
            Err(err) => Err(err),
        };
        let uninstaller = match started {
            Ok(uninstaller) => uninstaller,
            Err(err) => {
                tracing::warn!(program = %name, %err, "cannot start the uninstaller");
                let message = match lang {
                    Lang::Zh => format!("没能启动「{name}」的卸载程序：{err}"),
                    Lang::En => format!("Could not start the uninstaller of {name}: {err}"),
                };
                let _ = weak.upgrade_in_event_loop(move |w| {
                    with(|p| p.uninstalling.retain(|k| k != &key));
                    say(&w.global::<SoftwareData>(), message, false, "");
                    show(&w);
                });
                return;
            }
        };
        tracing::info!(program = %name, "uninstaller started");
        let since = Instant::now();
        let mut watch = UninstallWatch::new();
        let mut exited = false;
        let state = loop {
            match &uninstaller {
                Some(u) if !exited => {
                    if u.wait(POLL) {
                        exited = true;
                        watch.exited(since.elapsed());
                        tracing::info!(
                            program = %name,
                            after_ms = since.elapsed().as_millis() as u64,
                            "uninstaller exited"
                        );
                    }
                }
                _ => std::thread::sleep(POLL),
            }
            let state = watch.state(since.elapsed(), listed(&installed_apps(), &key));
            if state != UninstallState::Running {
                break state;
            }
        };
        tracing::info!(program = %name, ?state, "uninstall watch over");
        let _ = weak.upgrade_in_event_loop(move |w| uninstall_over(&w, &key, state));
    });
}

/// Shows how an uninstall ended; after a successful one, looks for the
/// leftovers again.
fn uninstall_over(w: &AppWindow, key: &Key, state: UninstallState) {
    let Some((name, lang)) = with(|p| Some((p.finish_uninstall(key, state)?, p.lang))).flatten()
    else {
        return;
    };
    let data = w.global::<SoftwareData>();
    if state == UninstallState::Gone {
        let done = match lang {
            Lang::Zh => format!("已卸载「{name}」"),
            Lang::En => format!("Uninstalled {name}"),
        };
        say(&data, done.clone(), true, "");
        rescan_leftovers(w, Some(done));
        ui::refresh_disk(w);
    } else {
        say(
            &data,
            match lang {
                Lang::Zh => format!("「{name}」卸载未完成或已取消"),
                Lang::En => format!("Uninstalling {name} did not finish or was cancelled"),
            },
            false,
            "",
        );
    }
    show(w);
}

/// Looks for the leftovers again on a worker thread. With `done` (the
/// message about the uninstall that just ended), tells how many new ones
/// turned up, with a link to the leftovers tab.
fn rescan_leftovers(w: &AppWindow, done: Option<String>) {
    let Some((lang, excludes)) = with(|p| (p.lang, p.exclude_dirs.clone())) else {
        return;
    };
    let weak = w.as_weak();
    std::thread::spawn(move || {
        let leftovers = detect_leftovers(&installed_apps(), &excludes);
        let _ = weak.upgrade_in_event_loop(move |w| {
            let Some(new) = with(|p| p.merge_leftovers(leftovers)) else {
                return;
            };
            if let (Some(done), true) = (done, new > 0) {
                let data = w.global::<SoftwareData>();
                // Unless something else was said in the meantime.
                if data.get_message() == done.as_str() {
                    let (text, link) = match lang {
                        Lang::Zh => (format!("{done}，发现 {new} 个可能的残留"), "查看卸载残留"),
                        Lang::En => (
                            format!("{done}. Found {new} possible leftovers"),
                            "Show leftovers",
                        ),
                    };
                    say(&data, text, true, link);
                }
            }
            show(&w);
        });
    });
}

/// The window got the focus back (the user may have just closed an
/// uninstaller): checks the registry entries at once instead of waiting
/// for the next poll. Programs uninstalled some other way leave the list
/// too.
pub fn window_focused(w: &AppWindow) {
    if with(|p| p.loaded && !p.refreshing) != Some(true) {
        return;
    }
    let weak = w.as_weak();
    std::thread::spawn(move || {
        let apps = installed_apps();
        let _ = weak.upgrade_in_event_loop(move |w| {
            let Some((pending, others)) = with(|p| {
                let gone = |k: &Key| !listed(&apps, k);
                let pending: Vec<Key> =
                    p.uninstalling.iter().filter(|k| gone(k)).cloned().collect();
                let before = p.apps.len();
                p.apps.retain(|a| {
                    let k = key(&a.app);
                    p.uninstalling.contains(&k) || !gone(&k)
                });
                (pending, before - p.apps.len())
            }) else {
                return;
            };
            for k in &pending {
                uninstall_over(&w, k, UninstallState::Gone);
            }
            if others > 0 {
                tracing::info!(programs = others, "programs uninstalled elsewhere");
                show(&w);
                if pending.is_empty() {
                    rescan_leftovers(&w, None);
                }
            }
        });
    });
}

/// "VS" for Visual Studio, "微" for 微信: stands in for the icon.
fn initials(name: &str) -> String {
    let words: Vec<&str> = name
        .split(|c: char| c.is_whitespace() || c == '-' || c == '_')
        .filter(|w| !w.is_empty() && !w.eq_ignore_ascii_case("microsoft"))
        .collect();
    let Some(first) = words.first().and_then(|w| w.chars().next()) else {
        return "?".into();
    };
    if !first.is_ascii() {
        return first.to_string();
    }
    match words
        .get(1)
        .and_then(|w| w.chars().next())
        .filter(|c| c.is_ascii_alphabetic())
    {
        Some(second) => format!(
            "{}{}",
            first.to_ascii_uppercase(),
            second.to_ascii_uppercase()
        ),
        None => {
            let mut chars = words[0].chars();
            let a = chars.next().unwrap_or('?').to_ascii_uppercase();
            match chars.next().filter(|c| c.is_ascii_alphabetic()) {
                Some(b) => format!("{a}{}", b.to_ascii_lowercase()),
                None => a.to_string(),
            }
        }
    }
}

fn hue(name: &str) -> i32 {
    (name
        .bytes()
        .fold(0u32, |h, b| h.wrapping_mul(31).wrapping_add(u32::from(b)))
        % 5) as i32
}

/// Indexes of the programs matching `search`, in `sort` order.
fn order(apps: &[RankedApp], search: &str, sort: i32) -> Vec<usize> {
    let mut shown: Vec<usize> = (0..apps.len())
        .filter(|&i| {
            search.is_empty()
                || apps[i].app.name.to_lowercase().contains(search)
                || apps[i]
                    .app
                    .publisher
                    .as_deref()
                    .is_some_and(|p| p.to_lowercase().contains(search))
        })
        .collect();
    match sort {
        1 => shown.sort_by_key(|&i| apps[i].app.name.to_lowercase()),
        2 => shown.sort_by_key(|&i| std::cmp::Reverse(apps[i].app.install_date)),
        _ => shown.sort_by_key(|&i| std::cmp::Reverse(apps[i].size)),
    }
    shown
}

fn show(w: &AppWindow) {
    let data = w.global::<SoftwareData>();
    let Some(()) = with(|p| {
        let lang = p.lang;
        if !p.loaded {
            return;
        }
        p.shown = order(&p.apps, &p.search, p.sort);
        let max = p.apps.iter().map(|a| a.size).max().unwrap_or(1).max(1);
        let lines: Vec<AppLine> = p
            .shown
            .iter()
            .map(|&i| {
                let a = &p.apps[i];
                AppLine {
                    name: a.app.name.as_str().into(),
                    version: a.app.version.clone().unwrap_or_default().into(),
                    publisher: a.app.publisher.clone().unwrap_or_default().into(),
                    date: a
                        .app
                        .install_date
                        .map(|(y, m, d)| when::date(y, m, d))
                        .unwrap_or_default()
                        .into(),
                    size: if a.source == SizeSource::Unknown {
                        "—".into()
                    } else {
                        format_bytes(a.size).into()
                    },
                    estimated: a.source == SizeSource::Estimated,
                    bar: a.size as f32 / max as f32,
                    letter: initials(&a.app.name).into(),
                    hue: hue(&a.app.name),
                    uninstalling: p.uninstalling.contains(&key(&a.app)),
                }
            })
            .collect();
        data.set_apps(ModelRc::new(VecModel::from(lines)));
        data.set_app_count(p.apps.len().to_string().into());
        // Programs sharing a folder are counted once.
        let mut seen = std::collections::HashSet::new();
        let total: u64 = p
            .apps
            .iter()
            .filter(|a| {
                !a.shared_dir
                    || a.measured_dir
                        .as_ref()
                        .is_none_or(|d| seen.insert(scan_job::key(d)))
            })
            .map(|a| a.size)
            .sum();
        let left_total: u64 = p.leftovers.iter().map(|l| l.0.size).sum();
        data.set_installed_note(
            match lang {
                Lang::Zh => format!("{} 个已安装 · 共 {}", p.apps.len(), format_bytes(total)),
                Lang::En => format!(
                    "{} installed · {} in all",
                    p.apps.len(),
                    format_bytes(total)
                ),
            }
            .into(),
        );
        data.set_leftover_note(
            match lang {
                Lang::Zh => format!(
                    "卸载残留 · {} 个文件夹 · 共 {}",
                    p.leftovers.len(),
                    format_bytes(left_total)
                ),
                Lang::En => format!(
                    "Leftovers · {} folders · {} in all",
                    p.leftovers.len(),
                    format_bytes(left_total)
                ),
            }
            .into(),
        );
        let now = history::now_ms();
        let leftovers: Vec<LeftoverLine> = p
            .leftovers
            .iter()
            .map(|(l, checked)| {
                let modified = l
                    .modified
                    .and_then(|m| m.duration_since(UNIX_EPOCH).ok())
                    .map(|d| d.as_millis() as u64);
                LeftoverLine {
                    name: l
                        .path
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_default()
                        .into(),
                    path: l.path.to_string_lossy().into_owned().into(),
                    reason: reason(l, now, lang).into(),
                    modified: modified
                        .map(|m| history::ago(now, m, lang))
                        .unwrap_or_default()
                        .into(),
                    size: format_bytes(l.size).into(),
                    checked: *checked,
                }
            })
            .collect();
        data.set_leftovers(ModelRc::new(VecModel::from(leftovers)));
        data.set_leftover_count(p.leftovers.len().to_string().into());
        let picked: Vec<&Leftover> = p.leftovers.iter().filter(|l| l.1).map(|l| &l.0).collect();
        let bytes: u64 = picked.iter().map(|l| l.size).sum();
        data.set_picked_count(picked.len() as i32);
        data.set_picked(
            match lang {
                Lang::Zh => format!("已选 {} 项 · {}", picked.len(), format_bytes(bytes)),
                Lang::En => format!("{} picked · {}", picked.len(), format_bytes(bytes)),
            }
            .into(),
        );
    }) else {
        return;
    };
}

/// Why a folder is listed: its name matches no installed program, and
/// nothing in it changed lately.
fn reason(l: &Leftover, now_ms: u64, lang: Lang) -> String {
    let quiet = l
        .modified
        .and_then(|m| m.duration_since(UNIX_EPOCH).ok())
        .map(|d| history::ago(now_ms, d.as_millis() as u64, lang));
    match (lang, quiet) {
        (Lang::Zh, Some(_)) => "名字对不上任何已安装的软件，最近没有改动".into(),
        (Lang::Zh, None) => "名字对不上任何已安装的软件".into(),
        (Lang::En, Some(_)) => "Matches no installed program; unchanged lately".into(),
        (Lang::En, None) => "Matches no installed program".into(),
    }
}

/// Moves the ticked leftovers to the Recycle Bin.
fn recycle(w: &AppWindow) {
    let Some((paths, lang, guard)) = with(|p| {
        let paths: Vec<PathBuf> = p
            .leftovers
            .iter()
            .filter(|l| l.1)
            .map(|l| l.0.path.clone())
            .collect();
        let guard = p
            .guard
            .get_or_insert_with(|| {
                Arc::new(scan_job::bundled_rules().0.resolve(&SystemEnvironment))
            })
            .clone();
        (paths, p.lang, guard)
    }) else {
        return;
    };
    if paths.is_empty() {
        return;
    }
    let data = w.global::<SoftwareData>();
    data.set_busy(true);
    say(&data, "", false, "");
    let weak = w.as_weak();
    std::thread::spawn(move || {
        let result = recycle_leftovers(&paths, &default_roots(), guard.as_ref());
        let (gone, message) = match result {
            Ok(report) => {
                let failed = report.skipped_in_use.len() + report.failed.len();
                let message = match (lang, failed) {
                    (_, 0) => String::new(),
                    (Lang::Zh, n) => format!("有 {n} 个文件被占用或没能删除，留在原处。"),
                    (Lang::En, n) => format!("{n} files were in use or could not be removed."),
                };
                tracing::info!(
                    folders = paths.len(),
                    freed = report.freed,
                    "leftovers recycled"
                );
                (paths, message)
            }
            Err(err) => {
                tracing::warn!(%err, "cannot recycle leftovers");
                (
                    Vec::new(),
                    match lang {
                        Lang::Zh => format!("没有删除：{err}"),
                        Lang::En => format!("Nothing was removed: {err}"),
                    },
                )
            }
        };
        let _ = weak.upgrade_in_event_loop(move |w| {
            with(|p| {
                p.leftovers
                    .retain(|l| !gone.iter().any(|g| g == &l.0.path) || l.0.path.exists());
                for l in &mut p.leftovers {
                    l.1 = false;
                }
            });
            let data = w.global::<SoftwareData>();
            data.set_busy(false);
            say(&data, message, false, "");
            show(&w);
            ui::refresh_disk(&w);
        });
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use diskmate_software::{InstalledApp, Source};

    #[test]
    fn initials_stand_in_for_icons() {
        assert_eq!(initials("Microsoft Visual Studio 2022"), "VS");
        assert_eq!(initials("Android Studio"), "AS");
        assert_eq!(initials("Steam"), "St");
        assert_eq!(initials("微信"), "微");
        assert_eq!(initials(""), "?");
    }

    fn ranked(name: &str, size: u64, date: Option<(u16, u8, u8)>) -> RankedApp {
        RankedApp {
            app: InstalledApp {
                source: Source::Machine,
                key_name: name.into(),
                name: name.into(),
                publisher: Some("Pub".into()),
                version: None,
                install_location: None,
                estimated_size: None,
                uninstall_command: None,
                windows_installer: false,
                icon: None,
                install_date: date,
            },
            size,
            source: SizeSource::Measured,
            measured_dir: None,
            shared_dir: false,
        }
    }

    #[test]
    fn programs_sort_and_filter() {
        let apps = vec![
            ranked("Beta", 10, Some((2024, 1, 1))),
            ranked("alpha", 30, None),
            ranked("Gamma", 20, Some((2025, 6, 1))),
        ];
        assert_eq!(order(&apps, "", 0), [1, 2, 0]);
        assert_eq!(order(&apps, "", 1), [1, 0, 2]);
        assert_eq!(order(&apps, "", 2), [2, 0, 1]);
        assert_eq!(order(&apps, "gam", 0), [2]);
        assert_eq!(order(&apps, "pub", 0).len(), 3);
    }

    fn page_with(names: &[&str]) -> Page {
        let mut page = Page::new(Lang::En, Vec::new());
        page.apps = names.iter().map(|n| ranked(n, 1, None)).collect();
        page.loaded = true;
        page
    }

    fn k(name: &str) -> Key {
        (Source::Machine, name.into())
    }

    #[test]
    fn a_vanished_entry_removes_the_program() {
        let mut page = page_with(&["Beta", "alpha"]);
        page.uninstalling.push(k("Beta"));
        // Still running: nothing changes.
        assert_eq!(
            page.finish_uninstall(&k("Beta"), UninstallState::Running),
            None
        );
        assert_eq!(page.uninstalling, [k("Beta")]);
        assert_eq!(
            page.finish_uninstall(&k("Beta"), UninstallState::Gone),
            Some("Beta".to_string())
        );
        assert!(page.uninstalling.is_empty());
        let names: Vec<&str> = page.apps.iter().map(|a| a.app.name.as_str()).collect();
        assert_eq!(names, ["alpha"]);
        // The poll and the focus check may both report it: only once counts.
        assert_eq!(
            page.finish_uninstall(&k("Beta"), UninstallState::Gone),
            None
        );
    }

    #[test]
    fn an_unfinished_uninstall_keeps_the_program() {
        let mut page = page_with(&["Beta", "alpha"]);
        page.uninstalling.push(k("Beta"));
        assert_eq!(
            page.finish_uninstall(&k("Beta"), UninstallState::Unfinished),
            Some("Beta".to_string())
        );
        assert!(page.uninstalling.is_empty());
        assert_eq!(page.apps.len(), 2);
    }

    #[test]
    fn registry_entries_are_matched_by_source_and_name() {
        let apps = vec![ranked("Beta", 1, None).app];
        assert!(listed(&apps, &k("Beta")));
        assert!(!listed(&apps, &(Source::User, "Beta".into())));
        assert!(!listed(&apps, &k("alpha")));
    }

    fn leftover(path: &str) -> Leftover {
        Leftover {
            path: PathBuf::from(path),
            root: diskmate_software::RootKind::LocalAppData,
            size: 1,
            modified: None,
            risk: diskmate_rules::Risk::Confirm,
        }
    }

    #[test]
    fn found_leftovers_keep_their_ticks_and_count_new_ones() {
        let mut page = page_with(&[]);
        page.leftovers = vec![(leftover("a"), true), (leftover("b"), false)];
        let new = page.merge_leftovers(vec![leftover("a"), leftover("c"), leftover("d")]);
        assert_eq!(new, 2);
        let got: Vec<(&str, bool)> = page
            .leftovers
            .iter()
            .map(|(l, c)| (l.path.to_str().unwrap(), *c))
            .collect();
        assert_eq!(got, [("a", true), ("c", false), ("d", false)]);
    }
}
