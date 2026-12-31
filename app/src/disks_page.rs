//! The disks page: every local drive with its space; for the picked one
//! its biggest folders and files ([`diskmate_drives::scan_drive`]) and the
//! space map. The cleaning rules stay about the system drive.
//!
//! A drive is scanned only when the user asks. The rights are settled
//! first ([`read_rights`]: asked, or the UAC prompt right away when the
//! setting says so); the scan reads the MFT when diskmate or its helper
//! has administrator rights and walks the folders otherwise; it also
//! leaves a growth snapshot.
//! Until a drive is scanned in this session, its biggest folders come from
//! its newest snapshot, if there is one.
//!
//! A drive is read once for both pages: a scan here goes to the space map
//! too, and a drive read whole on the space map comes here with its big
//! files ([`Report::of_reading`], [`adopt`]), as if it had been scanned
//! here.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use diskmate_drives::{scan_drive, DriveInfo, DriveKind, ScanRequest, Stage};
use diskmate_growth::{Snapshot, SnapshotStore};
use diskmate_rules::{Lang, SystemEnvironment};
use diskmate_scan::{
    largest_files, CancelToken, DirTree, LargeFile, LargestFiles, Progress, ScanError, ScanOptions,
    ScanOutput,
};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};

use crate::exec::t;
use crate::findings::{format_bytes, split_bytes};
use crate::low_space::GB;
use crate::read_rights::{self, Access};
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
/// How many of the biggest files a reading lists before keeping those of
/// [`BIG_FILE`] and more.
const LARGE_FILES: usize = 60;

/// What a reading of a whole drive in this session found: a scan here, or
/// a reading on the space map.
pub struct Report {
    scanned_ms: u64,
    from_mft: bool,
    /// Why the drive was read folder by folder, if for lack of rights.
    access: Access,
    elapsed: Duration,
    folders: Vec<(PathBuf, u64)>,
    files: Vec<(PathBuf, u64, Option<SystemTime>)>,
    unreadable: usize,
    tree: Arc<DirTree>,
}

impl Report {
    /// The page's view of `drive`, read whole, whose biggest files are
    /// `large` (listed in `large_elapsed`); `modified` gives a file's last
    /// change. A scan here and a reading on the space map both end here,
    /// so the page shows them the same way.
    fn new(
        drive: Drive,
        large: &LargestFiles,
        large_elapsed: Duration,
        scanned_ms: u64,
        modified: impl Fn(&Path) -> Option<SystemTime>,
    ) -> Report {
        let files = large
            .files
            .iter()
            .filter(|f| f.allocated >= BIG_FILE)
            .take(MAX_FILES)
            .map(|f| (f.path.clone(), f.allocated, modified(&f.path)))
            .collect();
        Report {
            scanned_ms,
            from_mft: drive.from_mft,
            access: Access::Granted,
            elapsed: drive.elapsed + large_elapsed,
            folders: biggest_folders(&drive.tree),
            files,
            unreadable: large.unreadable.len() + drive.skipped,
            tree: drive.tree,
        }
    }

    /// For a drive read whole on the space map: lists its big files the
    /// way a scan here does. Blocks; run it on a worker thread once the
    /// map is shown (after reading every folder this takes well under a
    /// second; after an MFT reading of a cold disk, a few seconds).
    pub fn of_reading(drive: Drive, cancel: &CancelToken) -> Result<Report, ScanError> {
        let started = Instant::now();
        let large = largest_files(&drive.tree, LARGE_FILES, cancel)?;
        Ok(Report::new(
            drive,
            &large,
            started.elapsed(),
            history::now_ms(),
            modified_on_disk,
        ))
    }

    /// Records why the drive was read the way it was.
    pub fn with_access(mut self, access: Access) -> Report {
        self.access = access;
        self
    }

    /// Sample data for screenshots: `files` as the biggest files of
    /// `drive`, each `(path, bytes, days since its last change)`.
    pub fn sample(drive: Drive, files: &[(&str, u64, u64)]) -> Report {
        let large = LargestFiles {
            files: files
                .iter()
                .map(|&(path, bytes, _)| LargeFile {
                    path: PathBuf::from(path),
                    logical: bytes,
                    allocated: bytes,
                })
                .collect(),
            ..LargestFiles::default()
        };
        let now = SystemTime::now();
        Report::new(drive, &large, Duration::ZERO, history::now_ms(), |path| {
            let days = files.iter().find(|f| Path::new(f.0) == path)?.2;
            now.checked_sub(Duration::from_secs(days * 86_400))
        })
    }
}

fn modified_on_disk(path: &Path) -> Option<SystemTime> {
    std::fs::metadata(path).and_then(|m| m.modified()).ok()
}

/// The biggest folders directly in the root of `tree`, by on-disk size.
fn biggest_folders(tree: &DirTree) -> Folders {
    let root = tree.node(tree.root());
    let mut folders: Folders = root
        .children
        .iter()
        .map(|&id| (tree.path(id), tree.node(id).total.allocated))
        .collect();
    folders.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    folders.truncate(MAX_FOLDERS);
    folders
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
    /// Drives read on the space map before the page listed them.
    adopted: HashMap<char, Report>,
    /// The drive to pick when the page is next listed: the one last read
    /// on the space map.
    prefer: Option<char>,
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
            adopted: HashMap::new(),
            prefer: None,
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
        p.list(drives);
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

impl Page {
    /// Sets the drives on the page, keeping what is known of those already
    /// there and taking the drives read on the space map meanwhile.
    fn list(&mut self, drives: Vec<DriveInfo>) {
        let selected = self
            .prefer
            .take()
            .or(self.disks.get(self.selected).map(|d| d.info.letter));
        let mut old: HashMap<char, Disk> =
            self.disks.drain(..).map(|d| (d.info.letter, d)).collect();
        self.disks = drives
            .into_iter()
            .map(|info| {
                let mut d = match old.remove(&info.letter) {
                    Some(mut d) => {
                        d.info = info;
                        d
                    }
                    None => Disk {
                        info,
                        snapshot: None,
                        report: None,
                    },
                };
                if let Some(report) = self.adopted.remove(&d.info.letter) {
                    d.report = Some(report);
                }
                d
            })
            .collect();
        self.selected = selected
            .and_then(|l| self.disks.iter().position(|d| d.info.letter == l))
            .or_else(|| self.disks.iter().position(|d| !d.info.system))
            .unwrap_or(0);
    }

    /// Takes a reading of drive `letter` on the space map as if the drive
    /// had been scanned here, and picks the drive.
    fn adopt(&mut self, letter: char, report: Report) {
        self.prefer = Some(letter);
        match self.disks.iter().position(|d| d.info.letter == letter) {
            Some(i) => {
                self.disks[i].report = Some(report);
                self.selected = i;
                self.error.clear();
            }
            None => {
                self.adopted.insert(letter, report);
            }
        }
    }
}

/// A drive read whole on the space map: its biggest folders, big files and
/// reading time replace what the page had for it.
pub fn adopt(w: &AppWindow, letter: char, report: Report) {
    with(|p| p.adopt(letter, report));
    show(w);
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
                        let why = refused_note(r, lang);
                        match lang {
                            Lang::Zh => format!(
                                "扫描于 {} · {how} {secs:.0} 秒{why}",
                                when::day_time(r.scanned_ms, now, lang)
                            ),
                            Lang::En => format!(
                                "Scanned {} · {how}, {secs:.0} s{why}",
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

/// After the scan line: why the drive was read folder by folder, when the
/// UAC prompt was refused.
fn refused_note(r: &Report, lang: Lang) -> &'static str {
    if r.from_mft || r.access != Access::Refused {
        return "";
    }
    match lang {
        Lang::Zh => "（没有获得管理员授权）",
        Lang::En => " (no administrator rights were granted)",
    }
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

/// Scans the picked drive, once administrator rights are settled (only
/// NTFS drives have a master file table to read with them).
fn scan(w: &AppWindow) {
    let Some((letter, ntfs)) = with(|p| {
        if p.scanning.is_some() {
            return None;
        }
        let d = p.disks.get(p.selected)?;
        Some((d.info.letter, d.info.is_ntfs()))
    })
    .flatten() else {
        return;
    };
    if !ntfs {
        scan_now(w, letter, Access::Granted);
        return;
    }
    read_rights::then_read(w, |_| {}, move |w, access| scan_now(w, letter, access));
}

/// Scans drive `letter` on a worker thread.
fn scan_now(w: &AppWindow, letter: char, access: Access) {
    let Some((info, lang, store, excludes, cancel)) = with(|p| {
        if p.scanning.is_some() {
            return None;
        }
        let d = p.disks.iter().find(|d| d.info.letter == letter)?;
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
    let refused = access == Access::Refused;
    let data = w.global::<DisksData>();
    data.set_fraction(-1.0);
    data.set_current(SharedString::new());
    data.set_progress(
        match lang {
            Lang::Zh if refused => {
                format!("没有获得管理员授权，改为逐个文件夹扫描 {letter} 盘…")
            }
            Lang::En if refused => {
                format!("No administrator rights: scanning {letter}: folder by folder…")
            }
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
            large_files: LARGE_FILES,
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
                    (Stage::Walking(p), Lang::Zh) if refused => (
                        format!("没有获得管理员授权，正在逐个文件夹读取 {letter} 盘…"),
                        Some(p),
                    ),
                    (Stage::Walking(p), Lang::En) if refused => (
                        format!("No administrator rights: reading {letter}: folder by folder…"),
                        Some(p),
                    ),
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
            tracing::info!(
                drive = %letter,
                from_mft = report.from_mft,
                elapsed_ms = report.read_elapsed.as_millis() as u64,
                snapshot = ?report.snapshot,
                "drive scanned from the disks page"
            );
            let drive = Drive {
                tree: Arc::new(report.tree),
                from_mft: report.from_mft,
                elapsed: report.read_elapsed,
                skipped: report.skipped.len(),
            };
            let report = Report::new(
                drive,
                &report.large_files,
                report.large_files_elapsed,
                history::now_ms(),
                modified_on_disk,
            )
            .with_access(access);
            // The space map shows this reading too. Colouring it by the
            // rules looks up every rule path, so not on the UI thread.
            let map = map_data(&report, info.system, lang);
            (report, map)
        });
        let _ = weak.upgrade_in_event_loop(move |w| {
            let mut map = None;
            let target = with(|p| {
                p.scanning = None;
                p.cancel = None;
                let target = p.target.take().filter(|t| t.0 == letter);
                match outcome {
                    Ok((report, data)) => {
                        if let Some(d) = p.disks.iter_mut().find(|d| d.info.letter == letter) {
                            d.report = Some(report);
                            map = Some((d.info.root.clone(), data));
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
            // The space map shows the drive from now on, unless it shows
            // another drive or is reading one.
            if let Some((root, data)) = map {
                if !space::is_reading() && space::shown_root().is_none_or(|r| same_path(&r, &root))
                {
                    space::set_data(&w, data);
                }
            }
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
        tree: Arc::clone(&report.tree),
        from_mft: report.from_mft,
        elapsed: report.elapsed,
        skipped: report.unreadable,
    };
    if system {
        // The system drive is coloured by the cleaning rules.
        let resolved = scan_job::bundled_rules().0.resolve(&SystemEnvironment);
        space::Data::build(drive, &resolved, lang).with_access(report.access)
    } else {
        space::Data::new(drive, Vec::new(), &[], HashMap::new()).with_access(report.access)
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

    fn usage(allocated: u64) -> diskmate_scan::Usage {
        diskmate_scan::Usage {
            files: 1,
            logical: allocated,
            allocated,
        }
    }

    /// C: as read on the space map: `Users` (40 GB), `Windows` (25 GB),
    /// and five smaller folders.
    fn reading() -> Drive {
        let mut nodes = vec![
            (0, "Users".into(), usage(40 * GB)),
            (0, "Windows".into(), usage(25 * GB)),
        ];
        for (i, gb) in [7, 6, 5, 4, 3].into_iter().enumerate() {
            nodes.push((0, format!("f{i}").into(), usage(gb * GB)));
        }
        let tree = DirTree::from_nodes(Path::new(r"C:\"), usage(GB), nodes).unwrap();
        Drive {
            tree: Arc::new(tree),
            from_mft: true,
            elapsed: Duration::from_secs(6),
            skipped: 2,
        }
    }

    fn large(files: &[(&str, u64)]) -> LargestFiles {
        LargestFiles {
            files: files
                .iter()
                .map(|&(path, allocated)| LargeFile {
                    path: PathBuf::from(path),
                    logical: allocated,
                    allocated,
                })
                .collect(),
            unreadable: vec![diskmate_scan::Skipped {
                path: PathBuf::from(r"C:\System Volume Information"),
                reason: "Access is denied.".into(),
            }],
            ..LargestFiles::default()
        }
    }

    #[test]
    fn a_reading_on_the_space_map_fills_the_big_files() {
        let files = large(&[
            (r"C:\pagefile.sys", 9 * GB),
            (r"C:\Users\a\disk.vhdx", 8 * GB),
            (r"C:\Users\a\x.iso", 5 * GB),
            (r"C:\hiberfil.sys", 4 * GB),
            (r"C:\Users\a\b.zip", 3 * GB),
            (r"C:\Users\a\c.zip", 2 * GB),
            (r"C:\Users\a\small.mp4", GB - 1),
        ]);
        let changed = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        let report = Report::new(reading(), &files, Duration::from_secs(1), 42, |path| {
            (path == Path::new(r"C:\pagefile.sys")).then_some(changed)
        });

        // The five biggest files of 1 GB or more, biggest first.
        let listed: Vec<_> = report.files.iter().map(|f| f.0.clone()).collect();
        assert_eq!(
            listed,
            [
                r"C:\pagefile.sys",
                r"C:\Users\a\disk.vhdx",
                r"C:\Users\a\x.iso",
                r"C:\hiberfil.sys",
                r"C:\Users\a\b.zip",
            ]
            .map(PathBuf::from)
        );
        assert_eq!(report.files[0].1, 9 * GB);
        assert_eq!(report.files[0].2, Some(changed));
        assert_eq!(report.files[1].2, None);
        // The five biggest folders in the root, biggest first.
        let folders: Vec<_> = report.folders.iter().map(|f| f.0.clone()).collect();
        assert_eq!(
            folders,
            [r"C:\Users", r"C:\Windows", r"C:\f0", r"C:\f1", r"C:\f2"].map(PathBuf::from)
        );
        assert_eq!(report.folders[0].1, 40 * GB);
        // As a scan here would show it: when, how and how long.
        assert_eq!(report.scanned_ms, 42);
        assert!(report.from_mft);
        assert_eq!(report.elapsed, Duration::from_secs(7));
        assert_eq!(report.unreadable, 3);
    }

    #[test]
    fn a_reading_of_real_folders_lists_their_files() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("Games")).unwrap();
        std::fs::write(dir.path().join("Games/big.pak"), vec![1u8; 300_000]).unwrap();
        std::fs::write(dir.path().join("notes.txt"), b"hi").unwrap();
        let output =
            diskmate_scan::scan(&ScanOptions::new(dir.path()), &CancelToken::new(), |_| {})
                .unwrap();
        let drive = Drive {
            tree: Arc::new(output.tree),
            from_mft: false,
            elapsed: output.elapsed,
            skipped: 0,
        };
        let report = Report::of_reading(drive, &CancelToken::new()).unwrap();
        assert_eq!(report.folders.len(), 1);
        assert!(report.folders[0].0.ends_with("Games"));
        // Nothing reaches 1 GB here.
        assert!(report.files.is_empty());
        assert!(!report.from_mft);
        assert!(report.scanned_ms > 0);
    }

    fn page() -> (Page, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let page = Page {
            lang: Lang::En,
            store: SnapshotStore::new(dir.path(), 10),
            exclude_dirs: Vec::new(),
            disks: Vec::new(),
            selected: 0,
            scanning: None,
            cancel: None,
            error: String::new(),
            target: None,
            adopted: HashMap::new(),
            prefer: None,
        };
        (page, dir)
    }

    fn drives() -> Vec<DriveInfo> {
        let mut c = DriveInfo::new('C', DriveKind::Fixed);
        c.system = true;
        vec![c, DriveInfo::new('D', DriveKind::Fixed)]
    }

    fn report_of(page: &Page, letter: char) -> Option<&Report> {
        page.disks
            .iter()
            .find(|d| d.info.letter == letter)?
            .report
            .as_ref()
    }

    #[test]
    fn a_reading_before_the_page_was_opened_waits_for_it() {
        let (mut page, _dir) = page();
        let report = Report::new(reading(), &large(&[]), Duration::ZERO, 7, |_| None);
        page.adopt('C', report);
        page.list(drives());
        assert_eq!(report_of(&page, 'C').map(|r| r.scanned_ms), Some(7));
        assert!(report_of(&page, 'D').is_none());
        // The drive just read is picked, not the first other drive.
        assert_eq!(page.disks[page.selected].info.letter, 'C');
        assert!(page.adopted.is_empty());
        // Listing again keeps the reading and the pick.
        page.list(drives());
        assert_eq!(report_of(&page, 'C').map(|r| r.scanned_ms), Some(7));
        assert_eq!(page.disks[page.selected].info.letter, 'C');
    }

    #[test]
    fn a_reading_replaces_what_the_page_had() {
        let (mut page, _dir) = page();
        page.list(drives());
        assert_eq!(page.disks[page.selected].info.letter, 'D');
        page.error = "old error".into();
        let report = Report::new(reading(), &large(&[]), Duration::ZERO, 9, |_| None);
        page.adopt('C', report);
        assert_eq!(report_of(&page, 'C').map(|r| r.scanned_ms), Some(9));
        assert_eq!(page.disks[page.selected].info.letter, 'C');
        assert!(page.error.is_empty());
        assert!(page.adopted.is_empty());
    }

    #[test]
    fn same_path_ignores_case_and_the_last_backslash() {
        assert!(same_path(Path::new(r"C:\"), Path::new("c:")));
        assert!(same_path(Path::new(r"C:\"), Path::new(r"c:\")));
        assert!(!same_path(Path::new(r"C:\"), Path::new(r"D:\")));
    }
}
