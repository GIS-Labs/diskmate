//! The disks page: every local drive with its space; for the picked one
//! its biggest folders and files ([`diskmate_drives::scan_drive`]) and the
//! space map. The cleaning rules stay about the system drive.
//!
//! A drive is scanned only when the user asks. The scan reads the MFT when
//! diskmate or its helper has administrator rights (no UAC prompt from
//! here) and walks the folders otherwise; it also leaves a growth snapshot.
//! Until a drive is scanned in this session, its biggest folders come from
//! its newest snapshot, if there is one.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use diskmate_drives::{scan_drive, DriveInfo, DriveKind, ScanRequest, Stage};
use diskmate_growth::{Snapshot, SnapshotStore};
use diskmate_rules::{Lang, SystemEnvironment};
use diskmate_scan::{CancelToken, DirTree, Progress, ScanOptions, ScanOutput};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};

use crate::exec::t;
use crate::findings::{format_bytes, split_bytes};
use crate::low_space::GB;
use crate::scan_job::{self, Drive};
use crate::{
    history, space, ui, when, AppWindow, BackgroundSettings, DiskCard, DiskFile, DiskFolder,
    DisksData, Segment,
};

/// Progress reaches the page at most this often.
const PROGRESS_INTERVAL: Duration = Duration::from_millis(100);
/// Files from this size on are listed.
const BIG_FILE: u64 = GB;
/// At most this many big files and top folders are listed.
const MAX_FILES: usize = 5;
const MAX_FOLDERS: usize = 5;

/// What a scan of a drive in this session found.
struct Report {
    scanned_ms: u64,
    from_mft: bool,
    elapsed: Duration,
    folders: Vec<(PathBuf, u64)>,
    files: Vec<(PathBuf, u64, Option<SystemTime>)>,
    unreadable: usize,
    tree: DirTree,
}

/// Folders with their on-disk size.
type Folders = Vec<(PathBuf, u64)>;

struct Disk {
    info: DriveInfo,
    /// Newest snapshot: when, and its biggest top-level folders.
    snapshot: Option<(u64, Folders)>,
    report: Option<Report>,
}

struct Page {
    lang: Lang,
    store: SnapshotStore,
    exclude_dirs: Vec<PathBuf>,
    disks: Vec<Disk>,
    selected: usize,
    scanning: Option<char>,
    cancel: Option<CancelToken>,
    error: String,
    /// A folder row clicked on a drive not scanned in this session: the
    /// drive and folder to show on the space map once the scan is done.
    target: Option<(char, PathBuf)>,
}

thread_local! {
    static PAGE: RefCell<Option<Page>> = const { RefCell::new(None) };
}

fn with<R>(f: impl FnOnce(&mut Page) -> R) -> Option<R> {
    PAGE.with(|p| p.borrow_mut().as_mut().map(f))
}

pub fn install(window: &AppWindow, lang: Lang, store: SnapshotStore, exclude_dirs: Vec<PathBuf>) {
    PAGE.with(|p| {
        *p.borrow_mut() = Some(Page {
            lang,
            store,
            exclude_dirs,
            disks: Vec::new(),
            selected: 0,
            scanning: None,
            cancel: None,
            error: String::new(),
            target: None,
        })
    });
    let data = window.global::<DisksData>();
    let weak = window.as_weak();
    data.on_pick(move |i| {
        let Some(w) = weak.upgrade() else { return };
        with(|p| {
            if (i as usize) < p.disks.len() {
                p.selected = i as usize;
                p.error.clear();
            }
        });
        show(&w);
    });
    let weak = window.as_weak();
    data.on_scan(move || {
        if let Some(w) = weak.upgrade() {
            scan(&w);
        }
    });
    data.on_cancel(|| {
        with(|p| {
            if let Some(c) = &p.cancel {
                c.cancel();
            }
        });
    });
    let weak = window.as_weak();
    data.on_open_map(move || {
        if let Some(w) = weak.upgrade() {
            open_map(&w);
        }
    });
    let weak = window.as_weak();
    data.on_open_folder(move |path| {
        if let Some(w) = weak.upgrade() {
            open_folder(&w, PathBuf::from(path.as_str()));
        }
    });
    data.on_open_path(|path| ui::show_in_explorer(Path::new(path.as_str())));
    let weak = window.as_weak();
    data.on_copy_path(move |path| {
        if let Some(w) = weak.upgrade() {
            w.invoke_copy_text(path);
        }
    });
}

pub fn set_store(store: SnapshotStore) {
    with(|p| p.store = store);
}

pub fn set_excludes(dirs: Vec<PathBuf>) {
    with(|p| p.exclude_dirs = dirs);
}

/// Drives on the page: local fixed and removable drives and RAM disks;
/// network and optical drives are left out.
fn shown_drives(drives: Vec<DriveInfo>) -> Vec<DriveInfo> {
    drives
        .into_iter()
        .filter(|d| {
            matches!(
                d.kind,
                DriveKind::Fixed | DriveKind::Removable | DriveKind::RamDisk
            )
        })
        .collect()
}

/// Lists the drives again (and their newest snapshots, on a worker
/// thread) when the page is opened.
pub fn page_shown(w: &AppWindow) {
    let drives = shown_drives(diskmate_drives::list());
    let Some(store) = with(|p| {
        let selected = p.disks.get(p.selected).map(|d| d.info.letter);
        let mut old: HashMap<char, Disk> = p.disks.drain(..).map(|d| (d.info.letter, d)).collect();
        p.disks = drives
            .into_iter()
            .map(|info| match old.remove(&info.letter) {
                Some(mut d) => {
                    d.info = info;
                    d
                }
                None => Disk {
                    info,
                    snapshot: None,
                    report: None,
                },
            })
            .collect();
        p.selected = selected
            .and_then(|l| p.disks.iter().position(|d| d.info.letter == l))
            .or_else(|| p.disks.iter().position(|d| !d.info.system))
            .unwrap_or(0);
        p.store.clone()
    }) else {
        return;
    };
    show(w);
    let letters: Vec<char> =
        with(|p| p.disks.iter().map(|d| d.info.letter).collect()).unwrap_or_default();
    let weak = w.as_weak();
    std::thread::spawn(move || {
        let found: Vec<(char, u64, Folders)> = letters
            .into_iter()
            .filter_map(|l| {
                let snapshot = store.recent(l, 1).ok()?.into_iter().next()?;
                Some((l, snapshot.taken_at_ms(), top_folders(&snapshot)))
            })
            .collect();
        let _ = weak.upgrade_in_event_loop(move |w| {
            with(|p| {
                for (letter, at, folders) in found {
                    if let Some(d) = p.disks.iter_mut().find(|d| d.info.letter == letter) {
                        d.snapshot = Some((at, folders));
                    }
                }
            });
            show(&w);
        });
    });
}

/// The biggest folders directly in the drive's root.
fn top_folders(snapshot: &Snapshot) -> Vec<(PathBuf, u64)> {
    let mut folders: Vec<(PathBuf, u64)> = snapshot
        .folders()
        .iter()
        .enumerate()
        .filter(|(_, f)| f.depth == 1)
        .map(|(i, f)| (PathBuf::from(snapshot.path(i)), f.size.allocated))
        .collect();
    folders.sort_by_key(|f| std::cmp::Reverse(f.1));
    folders.truncate(MAX_FOLDERS);
    folders
}

fn show(w: &AppWindow) {
    let threshold = u64::try_from(w.global::<BackgroundSettings>().get_low_space_gb()).unwrap_or(0);
    let data = w.global::<DisksData>();
    let Some(()) =
        with(|p| {
            let lang = p.lang;
            let now = history::now_ms();
            let low = |d: &DriveInfo| {
                threshold > 0 && d.free.is_some_and(|f| f < threshold.saturating_mul(GB))
            };
            let cards: Vec<DiskCard> = p
                .disks
                .iter()
                .map(|d| {
                    let i = &d.info;
                    let (free, total) = (i.free.unwrap_or(0), i.total.unwrap_or(0));
                    let scanned = d
                        .report
                        .as_ref()
                        .map(|r| r.scanned_ms)
                        .or(d.snapshot.as_ref().map(|s| s.0));
                    DiskCard {
                        name: card_name(i, lang).into(),
                        detail: match (i.file_system.as_deref(), i.kind, lang) {
                            (fs, DriveKind::Removable, Lang::Zh) => {
                                format!("{} · 可移动", fs.unwrap_or("—"))
                            }
                            (fs, DriveKind::Removable, Lang::En) => {
                                format!("{} · removable", fs.unwrap_or("—"))
                            }
                            (fs, _, _) => fs.unwrap_or("").to_string(),
                        }
                        .into(),
                        used: if total > 0 {
                            total.saturating_sub(free) as f32 / total as f32
                        } else {
                            0.0
                        },
                        free: match (i.total, lang) {
                            (Some(_), Lang::Zh) => {
                                format!("剩余 {} / {}", format_bytes(free), format_bytes(total))
                            }
                            (Some(_), Lang::En) => {
                                format!("{} free of {}", format_bytes(free), format_bytes(total))
                            }
                            (None, _) => t(lang, "没有介质", "No media"),
                        }
                        .into(),
                        scanned: match (scanned, i.kind, lang) {
                            (Some(ms), _, Lang::Zh) => {
                                format!("扫描于 {}", when::day_time(ms, now, lang))
                            }
                            (Some(ms), _, Lang::En) => {
                                format!("scanned {}", when::day_time(ms, now, lang))
                            }
                            (None, DriveKind::Removable, _) => {
                                t(lang, "默认不扫描", "not scanned by default")
                            }
                            (None, _, _) => t(lang, "未扫描", "not scanned"),
                        }
                        .into(),
                        removable: i.kind == DriveKind::Removable,
                        low: low(i),
                    }
                })
                .collect();
            data.set_cards(ModelRc::new(VecModel::from(cards)));
            data.set_selected(p.selected as i32);
            data.set_only_system(p.disks.iter().all(|d| d.info.system));
            data.set_error(p.error.as_str().into());
            let Some(d) = p.disks.get(p.selected) else {
                return;
            };
            let i = &d.info;
            let (free, total) = (i.free.unwrap_or(0), i.total.unwrap_or(0));
            let letter = i.letter.to_string();
            data.set_letter(letter.into());
            let (number, unit) = match i.free {
                Some(f) => split_bytes(f),
                None => ("—".into(), String::new()),
            };
            data.set_free_number(number.into());
            data.set_free_unit(unit.into());
            data.set_used(
                match (i.total, lang) {
                    (Some(_), Lang::Zh) => format!(
                        "已用 {} / {}",
                        format_bytes(total.saturating_sub(free)),
                        format_bytes(total)
                    ),
                    (Some(_), Lang::En) => format!(
                        "Used {} / {}",
                        format_bytes(total.saturating_sub(free)),
                        format_bytes(total)
                    ),
                    _ => String::new(),
                }
                .into(),
            );
            data.set_low(low(i));
            data.set_segments(ModelRc::new(VecModel::from(vec![Segment {
                start: 0.0,
                length: if total > 0 {
                    total.saturating_sub(free) as f32 / total as f32
                } else {
                    0.0
                },
                category: -1,
            }])));
            let scanning = p.scanning == Some(i.letter);
            let folders: &[(PathBuf, u64)] = match (&d.report, &d.snapshot) {
                (Some(r), _) => &r.folders,
                (None, Some(s)) => &s.1,
                _ => &[],
            };
            data.set_state(if scanning {
                2
            } else if d.report.is_some() || !folders.is_empty() {
                1
            } else {
                0
            });
            let max = folders.iter().map(|f| f.1).max().unwrap_or(1).max(1) as f64;
            data.set_folders(ModelRc::new(VecModel::from(
                folders
                    .iter()
                    .map(|(path, size)| DiskFolder {
                        path: path.to_string_lossy().into_owned().into(),
                        size: format_bytes(*size).into(),
                        bar: ((*size as f64).sqrt() / max.sqrt()) as f32,
                    })
                    .collect::<Vec<_>>(),
            )));
            let files: Vec<DiskFile> = d
                .report
                .as_ref()
                .map(|r| {
                    r.files
                        .iter()
                        .map(|(path, size, modified)| DiskFile {
                            path: path.to_string_lossy().into_owned().into(),
                            ago: modified
                                .and_then(|m| m.duration_since(UNIX_EPOCH).ok())
                                .map(|m| history::ago(now, m.as_millis() as u64, lang))
                                .unwrap_or_default()
                                .into(),
                            size: format_bytes(*size).into(),
                        })
                        .collect()
                })
                .unwrap_or_default();
            data.set_files_note(
            match (&d.report, files.is_empty(), lang) {
                (None, _, _) => t(
                    lang,
                    "大文件要扫描后才列出；上面的文件夹来自上次的快照。",
                    "Big files show after a scan; the folders above come from the last snapshot.",
                ),
                (Some(r), true, Lang::Zh) if r.unreadable > 0 => format!(
                    "没有超过 1 GB 的文件（有 {} 个文件夹没有权限读取）。",
                    r.unreadable
                ),
                (Some(r), true, Lang::En) if r.unreadable > 0 => format!(
                    "No file over 1 GB ({} folders could not be read).",
                    r.unreadable
                ),
                (Some(_), true, _) => t(lang, "没有超过 1 GB 的文件。", "No file over 1 GB."),
                (Some(r), false, Lang::Zh) if r.unreadable > 0 => {
                    format!("有 {} 个文件夹没有权限读取，里面的文件没有列出。", r.unreadable)
                }
                (Some(r), false, Lang::En) if r.unreadable > 0 => format!(
                    "{} folders could not be read; files in them are not listed.",
                    r.unreadable
                ),
                _ => String::new(),
            }
            .into(),
        );
            data.set_files(ModelRc::new(VecModel::from(files)));
            data.set_scan_info(
                match (&d.report, &d.snapshot) {
                    (Some(r), _) => {
                        let how = match (r.from_mft, lang) {
                            (true, Lang::Zh) => "MFT 快速扫描",
                            (false, Lang::Zh) => "逐个文件夹读取",
                            (true, Lang::En) => "fast MFT scan",
                            (false, Lang::En) => "folder by folder",
                        };
                        let secs = r.elapsed.as_secs_f32();
                        match lang {
                            Lang::Zh => format!(
                                "扫描于 {} · {how} {secs:.0} 秒",
                                when::day_time(r.scanned_ms, now, lang)
                            ),
                            Lang::En => format!(
                                "Scanned {} · {how}, {secs:.0} s",
                                when::day_time(r.scanned_ms, now, lang)
                            ),
                        }
                    }
                    (None, Some(s)) => match lang {
                        Lang::Zh => format!("上次快照：{}", when::day_time(s.0, now, lang)),
                        Lang::En => format!("Last snapshot: {}", when::day_time(s.0, now, lang)),
                    },
                    _ => t(lang, "还没扫描", "Not scanned yet"),
                }
                .into(),
            );
            // C: can always be read from the space map page itself.
            data.set_map_ready(i.system || d.report.is_some());
        })
    else {
        return;
    };
}

fn card_name(i: &DriveInfo, lang: Lang) -> String {
    let label = i
        .label
        .clone()
        .filter(|l| !l.is_empty())
        .unwrap_or_else(|| match (i.system, i.kind, lang) {
            (true, _, Lang::Zh) => "系统".into(),
            (true, _, Lang::En) => "System".into(),
            (_, DriveKind::Removable, Lang::Zh) => "U 盘".into(),
            (_, DriveKind::Removable, Lang::En) => "USB drive".into(),
            _ => String::new(),
        });
    if label.is_empty() {
        i.name()
    } else {
        format!("{} {label}", i.name())
    }
}

/// Reads the MFT in this process or through a running helper; never asks
/// for rights.
fn read_mft(
    options: &ScanOptions,
    cancel: &CancelToken,
    on_progress: &mut dyn FnMut(&Progress),
) -> Result<ScanOutput, String> {
    scan_job::read_mft(options, cancel, on_progress)
}

fn scan(w: &AppWindow) {
    let Some((info, lang, store, excludes, cancel)) = with(|p| {
        if p.scanning.is_some() {
            return None;
        }
        let d = p.disks.get(p.selected)?;
        let cancel = CancelToken::new();
        p.scanning = Some(d.info.letter);
        p.cancel = Some(cancel.clone());
        p.error.clear();
        Some((
            d.info.clone(),
            p.lang,
            p.store.clone(),
            p.exclude_dirs.clone(),
            cancel,
        ))
    })
    .flatten() else {
        return;
    };
    let letter = info.letter;
    let data = w.global::<DisksData>();
    data.set_fraction(-1.0);
    data.set_current(SharedString::new());
    data.set_progress(
        match lang {
            Lang::Zh => format!("正在扫描 {letter} 盘…"),
            Lang::En => format!("Scanning {letter}:…"),
        }
        .into(),
    );
    show(w);
    let weak = w.as_weak();
    std::thread::spawn(move || {
        let request = ScanRequest {
            exclude_dirs: excludes,
            large_files: 60,
            top_folders: MAX_FOLDERS,
            ..ScanRequest::default()
        };
        let used = info.used().filter(|&u| u > 0);
        let mut last = Instant::now() - PROGRESS_INTERVAL;
        let progress_weak = weak.clone();
        let mut reader = read_mft;
        let result = scan_drive(
            &info,
            &request,
            Some(&mut reader),
            Some(&store),
            &cancel,
            |stage| {
                if last.elapsed() < PROGRESS_INTERVAL {
                    return;
                }
                last = Instant::now();
                let (title, progress) = match (&stage, lang) {
                    (Stage::ReadingMft(p), Lang::Zh) => {
                        (format!("正在读取 {letter} 盘的主文件表…"), Some(p))
                    }
                    (Stage::ReadingMft(p), Lang::En) => {
                        (format!("Reading the MFT of {letter}:…"), Some(p))
                    }
                    (Stage::Walking(p), Lang::Zh) => {
                        (format!("正在逐个文件夹读取 {letter} 盘…"), Some(p))
                    }
                    (Stage::Walking(p), Lang::En) => {
                        (format!("Reading {letter}: folder by folder…"), Some(p))
                    }
                    (Stage::FindingLargeFiles, _) => {
                        (t(lang, "正在找大文件…", "Looking for big files…"), None)
                    }
                };
                let fraction = match (progress, used) {
                    (Some(p), Some(u)) => (p.allocated as f64 / u as f64).min(0.99) as f32,
                    _ => -1.0,
                };
                let current = progress
                    .map(|p| p.current_dir.to_string_lossy().into_owned())
                    .unwrap_or_default();
                let _ = progress_weak.upgrade_in_event_loop(move |w| {
                    let data = w.global::<DisksData>();
                    data.set_progress(title.into());
                    data.set_fraction(fraction);
                    data.set_current(current.into());
                });
            },
        );
        let outcome = result.map(|report| {
            let files = report
                .large_files
                .files
                .iter()
                .filter(|f| f.allocated >= BIG_FILE)
                .take(MAX_FILES)
                .map(|f| {
                    let modified = std::fs::metadata(&f.path).and_then(|m| m.modified()).ok();
                    (f.path.clone(), f.allocated, modified)
                })
                .collect();
            tracing::info!(
                drive = %letter,
                from_mft = report.from_mft,
                elapsed_ms = report.read_elapsed.as_millis() as u64,
                snapshot = ?report.snapshot,
                "drive scanned from the disks page"
            );
            Report {
                scanned_ms: history::now_ms(),
                from_mft: report.from_mft,
                elapsed: report.read_elapsed + report.large_files_elapsed,
                folders: report
                    .summary
                    .top_folders
                    .iter()
                    .map(|f| (f.path.clone(), f.usage.allocated))
                    .collect(),
                files,
                unreadable: report.large_files.unreadable.len() + report.skipped.len(),
                tree: report.tree,
            }
        });
        let _ = weak.upgrade_in_event_loop(move |w| {
            let target = with(|p| {
                p.scanning = None;
                p.cancel = None;
                let target = p.target.take().filter(|t| t.0 == letter);
                match outcome {
                    Ok(report) => {
                        if let Some(d) = p.disks.iter_mut().find(|d| d.info.letter == letter) {
                            d.report = Some(report);
                        }
                        target
                    }
                    Err(diskmate_drives::DriveScanError::Cancelled) => None,
                    Err(err) => {
                        tracing::warn!(drive = %letter, %err, "drive scan failed");
                        p.error = match p.lang {
                            Lang::Zh => format!("扫描 {letter} 盘没有完成：{err}"),
                            Lang::En => format!("The scan of {letter}: did not finish: {err}"),
                        };
                        None
                    }
                }
            })
            .flatten();
            show(&w);
            w.invoke_snapshots_changed();
            // A folder row started the scan: show that folder, unless the
            // page was left meanwhile.
            if let Some((letter, folder)) = target {
                if w.get_page() == ui::page::DISKS {
                    open_folder_on(&w, letter, folder);
                }
            }
        });
    });
}

/// The space map's data for a drive scanned here.
fn map_data(report: &Report, system: bool, lang: Lang) -> space::Data {
    let drive = Drive {
        tree: report.tree.clone(),
        from_mft: report.from_mft,
        elapsed: report.elapsed,
    };
    if system {
        // The system drive is coloured by the cleaning rules.
        let resolved = scan_job::bundled_rules().0.resolve(&SystemEnvironment);
        space::Data::build(drive, &resolved, lang)
    } else {
        space::Data::new(drive, Vec::new(), &[], HashMap::new())
    }
}

/// "Open the space map": the scanned drive's tree on the space map page;
/// C: without a scan here is read on that page.
fn open_map(w: &AppWindow) {
    let Some(data) = with(|p| {
        let d = p.disks.get(p.selected)?;
        Some(
            d.report
                .as_ref()
                .map(|r| map_data(r, d.info.system, p.lang)),
        )
    })
    .flatten() else {
        return;
    };
    if let Some(data) = data {
        space::set_data(w, data);
    }
    w.invoke_go(ui::page::SPACE_MAP);
}

/// A row of the biggest folders: the space map of the picked drive, at
/// that folder.
fn open_folder(w: &AppWindow, folder: PathBuf) {
    let Some(letter) = with(|p| p.disks.get(p.selected).map(|d| d.info.letter)).flatten() else {
        return;
    };
    open_folder_on(w, letter, folder);
}

/// The space map of drive `letter` at `folder`. Without a scan of the
/// drive in this session it is read first, the way it would be without a
/// folder: C: on the space map page, other drives by a scan here.
fn open_folder_on(w: &AppWindow, letter: char, folder: PathBuf) {
    let Some((data, system)) = with(|p| {
        let d = p.disks.iter().find(|d| d.info.letter == letter)?;
        Some((
            d.report
                .as_ref()
                .map(|r| map_data(r, d.info.system, p.lang)),
            d.info.system,
        ))
    })
    .flatten() else {
        return;
    };
    match data {
        Some(data) => {
            space::set_data(w, data);
            space::show_folder(w, &folder);
            w.invoke_go(ui::page::SPACE_MAP);
        }
        None if system => {
            let root = ui::system_root();
            w.invoke_go(ui::page::SPACE_MAP);
            if space::shown_root().is_some_and(|r| same_path(&r, &root)) {
                space::show_folder(w, &folder);
            } else if !w.get_scanning() && !w.get_exec_running() {
                space::read_and_show(w, root, folder);
            }
            // While a scan or a cleaning runs, the page says to wait.
        }
        None => {
            with(|p| p.target = Some((letter, folder)));
            scan(w);
        }
    }
}

/// Whether two paths name the same folder, ignoring case.
fn same_path(a: &Path, b: &Path) -> bool {
    a.to_string_lossy()
        .trim_end_matches(['\\', '/'])
        .eq_ignore_ascii_case(b.to_string_lossy().trim_end_matches(['\\', '/']))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn network_and_optical_drives_are_not_shown() {
        let drives = shown_drives(vec![
            DriveInfo::new('C', DriveKind::Fixed),
            DriveInfo::new('E', DriveKind::Optical),
            DriveInfo::new('F', DriveKind::Removable),
            DriveInfo::new('Z', DriveKind::Network),
        ]);
        let letters: Vec<char> = drives.iter().map(|d| d.letter).collect();
        assert_eq!(letters, ['C', 'F']);
    }

    #[test]
    fn cards_name_the_drive() {
        let mut c = DriveInfo::new('C', DriveKind::Fixed);
        c.system = true;
        assert_eq!(card_name(&c, Lang::Zh), "C: 系统");
        let mut d = DriveInfo::new('D', DriveKind::Fixed);
        d.label = Some("Data".into());
        assert_eq!(card_name(&d, Lang::En), "D: Data");
        assert_eq!(
            card_name(&DriveInfo::new('E', DriveKind::Fixed), Lang::En),
            "E:"
        );
    }

    #[test]
    fn same_path_ignores_case_and_the_last_backslash() {
        assert!(same_path(Path::new(r"C:\"), Path::new("c:")));
        assert!(same_path(Path::new(r"C:\"), Path::new(r"c:\")));
        assert!(!same_path(Path::new(r"C:\"), Path::new(r"D:\")));
    }
}
