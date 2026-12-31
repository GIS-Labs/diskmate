//! The migration wizard: moves known folders (Downloads, Videos,
//! Documents, Pictures, Desktop, Music) to another drive with
//! [`RelocatePlan`], recorded in the journal so it can be undone.
//!
//! Steps: pick folders → pick a drive → preview → move → done. The
//! originals go to the Recycle Bin by default ("Delete" is the other
//! choice). When a folder fails or the user cancels, the backend rolls that
//! folder back, and the folders already moved in this run are moved back
//! too, so the user ends up where they started.
//!
//! WeChat, QQ and WeCom are not moved: their page shows where their files
//! are and how to change that in the program itself.
//!
//! Everything slow (measuring, checking, moving, undoing) runs on worker
//! threads; the page state lives on the UI thread.

use std::cell::RefCell;
use std::collections::HashMap;
use std::ops::ControlFlow;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use diskmate_actions::{
    chat_storage, ActionError, ChatApp, Cleanup, KnownFolder, KnownFolders, Phase, RelocatePlan,
    RelocateRequest, SystemKnownFolders,
};
use diskmate_drives::{DriveInfo, DriveKind};
use diskmate_growth::SnapshotStore;
use diskmate_journal::{Journal, JournalError};
use diskmate_rules::{Lang, Resolved, SystemEnvironment};
use diskmate_scan::{scan, CancelToken, ScanOptions};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};

use crate::exec::{describe_error, t};
use crate::findings::format_bytes;
use crate::{
    background, scan_job, space, ui, AppWindow, ChatPick, DrivePick, FolderPick, MigrateData,
    MovePlan, MoveState,
};

/// Progress reaches the page at most this often.
const PROGRESS_INTERVAL: Duration = Duration::from_millis(50);
/// A drive needs this much more free space than the folders take.
const SPACE_MARGIN: f64 = 1.1;
/// Assumed copy speed for the estimate before the move starts.
const COPY_SPEED: f64 = 120.0 * 1024.0 * 1024.0;

/// Wizard steps, as `MigrateData.step`.
const PICK: i32 = 1;
const DRIVE: i32 = 2;
const PREVIEW: i32 = 3;
const MOVING: i32 = 4;
const DONE: i32 = 5;
const FAILED: i32 = 6;
const CHAT: i32 = 7;

/// Move states, as `MoveState.state`.
const WAITING: i32 = 0;
const RUNNING: i32 = 1;
const MOVED: i32 = 2;
const BROKEN: i32 = 3;
const MOVED_BACK: i32 = 4;
const UNTOUCHED: i32 = 5;

/// A known folder on the system drive.
#[derive(Debug, Clone)]
struct Folder {
    folder: KnownFolder,
    path: PathBuf,
    /// Files and bytes, once measured.
    size: Option<(u64, u64)>,
    checked: bool,
}

/// Where a chat program keeps its files.
#[derive(Debug, Clone)]
struct Chat {
    app: ChatApp,
    path: PathBuf,
    size: Option<u64>,
}

/// A folder moved in this run.
#[derive(Debug, Clone)]
struct Moved {
    folder: KnownFolder,
    entry: String,
    source: PathBuf,
    destination: PathBuf,
    bytes: u64,
    /// Originals that could not be removed (in use, or failed).
    left: usize,
}

struct Wizard {
    lang: Lang,
    journal_dir: PathBuf,
    store: SnapshotStore,
    step: i32,
    folders: Vec<Folder>,
    chats: Vec<Chat>,
    /// The user ticked or unticked something since the list was loaded.
    touched: bool,
    /// Tick only this folder once the list is loaded (growth page,
    /// overview), and go on to this step.
    preselect: Option<(KnownFolder, i32)>,
    drives: Vec<DriveInfo>,
    drive: Option<usize>,
    /// New location per ticked folder, as typed.
    destinations: HashMap<KnownFolder, String>,
    cleanup: Cleanup,
    moved: Vec<Moved>,
    free_before: Option<u64>,
    cancel: Arc<AtomicBool>,
    chat: Option<usize>,
    guard: Option<Arc<Resolved>>,
    /// Counts list loads and checks, so that late results are dropped.
    generation: u64,
    busy: bool,
}

thread_local! {
    static WIZARD: RefCell<Option<Wizard>> = const { RefCell::new(None) };
}

fn with<R>(f: impl FnOnce(&mut Wizard) -> R) -> Option<R> {
    WIZARD.with(|w| w.borrow_mut().as_mut().map(f))
}

/// Folder names as Windows shows them in the user's language.
fn folder_name(folder: KnownFolder, lang: Lang) -> &'static str {
    let (zh, en) = match folder {
        KnownFolder::Downloads => ("下载", "Downloads"),
        KnownFolder::Desktop => ("桌面", "Desktop"),
        KnownFolder::Documents => ("文档", "Documents"),
        KnownFolder::Pictures => ("图片", "Pictures"),
        KnownFolder::Videos => ("视频", "Videos"),
        KnownFolder::Music => ("音乐", "Music"),
    };
    match lang {
        Lang::Zh => zh,
        Lang::En => en,
    }
}

/// See `FolderPick.icon`.
fn folder_icon(folder: KnownFolder) -> i32 {
    match folder {
        KnownFolder::Downloads => 0,
        KnownFolder::Videos => 1,
        KnownFolder::Documents => 2,
        KnownFolder::Pictures => 3,
        KnownFolder::Desktop => 4,
        KnownFolder::Music => 5,
    }
}

/// Programs that keep files in the folder open: the chat programs store
/// their data in Documents by default.
fn processes_for(folder: KnownFolder) -> Vec<String> {
    if folder != KnownFolder::Documents {
        return Vec::new();
    }
    ChatApp::ALL
        .iter()
        .flat_map(|app| app.processes().iter().map(|p| p.to_string()))
        .collect()
}

/// The default new location: the same place on the other drive, e.g.
/// `C:\Users\me\Downloads` → `D:\Users\me\Downloads` (the folder keeps its
/// own name; Explorer shows its localized name from `desktop.ini` there
/// too). Without a user folder above it, `D:\<folder name>`.
pub fn default_destination(current: &Path, drive_root: &Path) -> Option<PathBuf> {
    let name = current.file_name()?;
    let user = current
        .parent()
        .filter(|p| {
            p.parent()
                .and_then(Path::file_name)
                .is_some_and(|n| n.eq_ignore_ascii_case("Users"))
        })
        .and_then(Path::file_name);
    Some(match user {
        Some(user) => drive_root.join("Users").join(user).join(name),
        None => drive_root.join(name),
    })
}

/// Whether a drive can take folders, and why not.
fn eligibility(drive: &DriveInfo, needed: u64, lang: Lang) -> Result<(), String> {
    let zh = lang == Lang::Zh;
    match drive.kind {
        DriveKind::Fixed => {}
        DriveKind::Removable => {
            return Err(t(
                lang,
                "可移动盘拔掉后文件夹会找不到，不能作为目标",
                "A removable drive: unplugged, the folders would be gone",
            ))
        }
        DriveKind::Network => {
            return Err(t(
                lang,
                "网络盘断开后文件夹会找不到，不能作为目标",
                "A network drive: disconnected, the folders would be gone",
            ))
        }
        DriveKind::RamDisk => {
            return Err(t(
                lang,
                "内存盘重启后会清空，不能作为目标",
                "A RAM disk is emptied at every restart",
            ))
        }
        _ => {
            return Err(t(
                lang,
                "这块盘不能作为目标",
                "This drive cannot be a target",
            ))
        }
    }
    let Some(free) = drive.free else {
        return Err(t(
            lang,
            "读不到这块盘的剩余空间",
            "Its free space cannot be read",
        ));
    };
    if (free as f64) < needed as f64 * SPACE_MARGIN {
        return Err(if zh {
            format!(
                "空间不够：需要 {}，剩余 {}",
                format_bytes(needed),
                format_bytes(free)
            )
        } else {
            format!(
                "Not enough space: {} needed, {} free",
                format_bytes(needed),
                format_bytes(free)
            )
        });
    }
    Ok(())
}

/// Drives listed on step 2: every drive but the system one, except
/// optical drives and letters without a volume.
fn listed(drives: Vec<DriveInfo>) -> Vec<DriveInfo> {
    drives
        .into_iter()
        .filter(|d| !d.system && !matches!(d.kind, DriveKind::Optical | DriveKind::Unknown))
        .collect()
}

fn drive_title(d: &DriveInfo) -> String {
    match d.label.as_deref().filter(|l| !l.is_empty()) {
        Some(label) => format!("{} {label}", d.name()),
        None => d.name(),
    }
}

pub fn install(window: &AppWindow, lang: Lang, journal_dir: PathBuf, store: SnapshotStore) {
    WIZARD.with(|w| {
        *w.borrow_mut() = Some(Wizard {
            lang,
            journal_dir,
            store,
            step: PICK,
            folders: Vec::new(),
            chats: Vec::new(),
            touched: false,
            preselect: None,
            drives: Vec::new(),
            drive: None,
            destinations: HashMap::new(),
            cleanup: Cleanup::RecycleBin,
            moved: Vec::new(),
            free_before: None,
            cancel: Arc::new(AtomicBool::new(false)),
            chat: None,
            guard: None,
            generation: 0,
            busy: false,
        })
    });
    let data = window.global::<MigrateData>();
    // Room for the longest folder name: "Downloads" / "Documents" in
    // English, two characters in Chinese.
    data.set_name_width(match lang {
        Lang::Zh => 64.0,
        Lang::En => 96.0,
    });

    let weak = window.as_weak();
    data.on_toggle_folder(move |i| {
        let Some(w) = weak.upgrade() else { return };
        with(|z| {
            if let Some(f) = z.folders.get_mut(i as usize) {
                f.checked = !f.checked;
                z.touched = true;
            }
        });
        show(&w);
    });
    let weak = window.as_weak();
    data.on_next(move || {
        let Some(w) = weak.upgrade() else { return };
        match with(|z| z.step) {
            Some(PICK) => go_to_drives(&w),
            Some(DRIVE) => go_to_preview(&w),
            _ => {}
        }
    });
    let weak = window.as_weak();
    data.on_back(move || {
        let Some(w) = weak.upgrade() else { return };
        with(|z| {
            z.generation += 1;
            z.step = match z.step {
                PREVIEW => DRIVE,
                _ => PICK,
            };
        });
        show(&w);
    });
    let weak = window.as_weak();
    data.on_cancel(move || {
        if let Some(w) = weak.upgrade() {
            reset(&w);
        }
    });
    let weak = window.as_weak();
    data.on_pick_drive(move |i| {
        let Some(w) = weak.upgrade() else { return };
        with(|z| {
            z.drive = Some(i.max(0) as usize);
            set_default_destinations(z);
        });
        show(&w);
    });
    data.on_set_destination(|i, text| {
        with(|z| {
            let picked: Vec<KnownFolder> = z
                .folders
                .iter()
                .filter(|f| f.checked)
                .map(|f| f.folder)
                .collect();
            if let Some(folder) = picked.get(i as usize) {
                z.destinations.insert(*folder, text.trim().to_string());
            }
        });
    });
    let weak = window.as_weak();
    data.on_set_cleanup(move |c| {
        let Some(w) = weak.upgrade() else { return };
        with(|z| {
            z.cleanup = if c == 1 {
                Cleanup::Permanent
            } else {
                Cleanup::RecycleBin
            }
        });
        show(&w);
    });
    let weak = window.as_weak();
    data.on_start(move || {
        if let Some(w) = weak.upgrade() {
            start(&w);
        }
    });
    let weak = window.as_weak();
    data.on_cancel_run(move || {
        let Some(w) = weak.upgrade() else { return };
        with(|z| z.cancel.store(true, Ordering::Relaxed));
        w.global::<MigrateData>().set_cancelling(true);
    });
    let weak = window.as_weak();
    data.on_undo(move || {
        if let Some(w) = weak.upgrade() {
            undo(&w);
        }
    });
    let weak = window.as_weak();
    data.on_finish(move || {
        if let Some(w) = weak.upgrade() {
            reset(&w);
        }
    });
    let weak = window.as_weak();
    data.on_retry(move || {
        if let Some(w) = weak.upgrade() {
            go_to_preview(&w);
        }
    });
    data.on_open_path(|path| ui::open_folder(Path::new(path.as_str())));
    let weak = window.as_weak();
    data.on_open_logs(move || {
        if let Some(w) = weak.upgrade() {
            w.invoke_open_logs();
        }
    });
    let weak = window.as_weak();
    data.on_open_chat(move |i| {
        let Some(w) = weak.upgrade() else { return };
        let app = with(|z| z.chats.get(i as usize).map(|c| c.app)).flatten();
        if let Some(index) = app.and_then(|a| ChatApp::ALL.iter().position(|&x| x == a)) {
            open_chat(&w, index);
        }
    });
    let weak = window.as_weak();
    data.on_close_chat(move || {
        let Some(w) = weak.upgrade() else { return };
        with(|z| {
            z.chat = None;
            z.step = PICK;
        });
        show(&w);
    });
    let weak = window.as_weak();
    data.on_recheck_chat(move || {
        if let Some(w) = weak.upgrade() {
            load(&w);
        }
    });
    let weak = window.as_weak();
    data.on_copy_suggestion(move || {
        let Some(w) = weak.upgrade() else { return };
        let text = w.global::<MigrateData>().get_chat_suggest();
        w.invoke_copy_text(text);
    });
    let weak = window.as_weak();
    data.on_go_clean(move || {
        if let Some(w) = weak.upgrade() {
            w.invoke_go(ui::page::CLEAN);
        }
    });
}

/// Loads the folders when the page is opened on the first step.
pub fn page_shown(w: &AppWindow) {
    let reload = with(|z| (z.step == PICK || z.step == CHAT) && !z.busy).unwrap_or(false);
    if reload {
        load(w);
    }
}

/// Opens the wizard with only `folder` ticked, at the drive step (growth
/// page "Migrate").
pub fn open_with(w: &AppWindow, folder: KnownFolder) {
    open_at(w, folder, DRIVE);
}

/// Opens the wizard with `folder` ticked and the roomiest drive picked, at
/// the preview, so that nothing starts before "Start moving" (overview
/// suggestion).
pub fn open_preview(w: &AppWindow, folder: KnownFolder) {
    open_at(w, folder, PREVIEW);
}

fn open_at(w: &AppWindow, folder: KnownFolder, step: i32) {
    let busy = with(|z| z.busy).unwrap_or(true);
    if !busy {
        with(|z| {
            z.step = PICK;
            z.chat = None;
            z.preselect = Some((folder, step));
        });
        load(w);
    }
    w.invoke_go(ui::page::MIGRATE);
}

/// Opens the guide of chat program `index` (in [`ChatApp::ALL`]).
pub fn open_chat(w: &AppWindow, index: usize) {
    if with(|z| z.busy).unwrap_or(true) {
        w.invoke_go(ui::page::MIGRATE);
        return;
    }
    with(|z| {
        z.chat = Some(index);
        z.step = CHAT;
    });
    load(w);
    w.invoke_go(ui::page::MIGRATE);
}

/// Back to the first step, with the folders measured again.
fn reset(w: &AppWindow) {
    with(|z| {
        z.step = PICK;
        z.moved.clear();
        z.touched = false;
        z.drive = None;
        z.destinations.clear();
        z.cleanup = Cleanup::RecycleBin;
        z.chat = None;
    });
    let data = w.global::<MigrateData>();
    data.set_undo_message(SharedString::new());
    data.set_problem(SharedString::new());
    load(w);
}

/// Finds the known folders on the system drive and the chat folders,
/// measures them one by one on a worker thread and shows each as it is
/// measured.
fn load(w: &AppWindow) {
    let Some((store, generation)) = with(|z| {
        z.generation += 1;
        (z.store.clone(), z.generation)
    }) else {
        return;
    };
    w.global::<MigrateData>().set_measuring(true);
    show(w);
    let weak = w.as_weak();
    std::thread::spawn(move || {
        let known = SystemKnownFolders;
        let system = ui::system_letter();
        let folders: Vec<Folder> = KnownFolder::ALL
            .iter()
            .filter_map(|&folder| {
                let path = known.location(folder).ok()?;
                (drive_of(&path) == Some(system) && path.is_dir()).then_some(Folder {
                    folder,
                    path,
                    size: None,
                    checked: false,
                })
            })
            .collect();
        let chats: Vec<Chat> = chat_storage(&known)
            .into_iter()
            .filter_map(|s| {
                let path = s
                    .locations
                    .into_iter()
                    .find(|p| drive_of(p) == Some(system))?;
                Some(Chat {
                    app: s.app,
                    path,
                    size: None,
                })
            })
            .collect();
        let post = |weak: &slint::Weak<AppWindow>, folders: Vec<Folder>, chats: Vec<Chat>| {
            let _ = weak.upgrade_in_event_loop(move |w| {
                let current = with(|z| {
                    if z.generation != generation {
                        return false;
                    }
                    // Keep the ticks the user already set.
                    let ticks: HashMap<KnownFolder, bool> =
                        z.folders.iter().map(|f| (f.folder, f.checked)).collect();
                    z.folders = folders
                        .into_iter()
                        .map(|mut f| {
                            f.checked = ticks.get(&f.folder).copied().unwrap_or(false);
                            f
                        })
                        .collect();
                    z.chats = chats;
                    true
                });
                if current == Some(true) {
                    show(&w);
                }
            });
        };
        post(&weak, folders.clone(), chats.clone());

        let mut folders = folders;
        let mut chats = chats;
        for i in 0..folders.len() {
            folders[i].size = measure(&folders[i].path);
            post(&weak, folders.clone(), chats.clone());
        }
        for chat in &mut chats {
            chat.size = measure(&chat.path).map(|s| s.1);
        }
        let growth = growth_of(&store, system, &folders);
        let _ = weak.upgrade_in_event_loop(move |w| {
            let current = with(|z| {
                if z.generation != generation {
                    return false;
                }
                let ticks: HashMap<KnownFolder, bool> =
                    z.folders.iter().map(|f| (f.folder, f.checked)).collect();
                z.folders = folders;
                z.chats = chats;
                for f in &mut z.folders {
                    f.checked = ticks.get(&f.folder).copied().unwrap_or(false);
                }
                // Biggest first.
                z.folders
                    .sort_by_key(|f| std::cmp::Reverse(f.size.map_or(0, |s| s.1)));
                if let Some((folder, _)) = z.preselect {
                    for f in &mut z.folders {
                        f.checked = f.folder == folder;
                    }
                    z.touched = true;
                } else if !z.touched {
                    default_ticks(&mut z.folders, &growth);
                }
                true
            });
            if current != Some(true) {
                return;
            }
            w.global::<MigrateData>().set_measuring(false);
            let goto = with(|z| z.preselect.take()).flatten();
            match goto {
                Some((_, DRIVE)) => go_to_drives(&w),
                Some((_, PREVIEW)) => go_to_drives_then_preview(&w),
                _ => show(&w),
            }
        });
    });
}

/// Ticks the two folders that grew the most since the previous snapshot,
/// or the two biggest when that is not known.
fn default_ticks(folders: &mut [Folder], growth: &HashMap<KnownFolder, i64>) {
    let mut by_growth: Vec<(KnownFolder, i64)> = folders
        .iter()
        .filter_map(|f| Some((f.folder, *growth.get(&f.folder)?)))
        .filter(|(_, d)| *d > 0)
        .collect();
    by_growth.sort_by_key(|(_, d)| std::cmp::Reverse(*d));
    let picked: Vec<KnownFolder> = if by_growth.is_empty() {
        folders
            .iter()
            .filter(|f| f.size.is_some_and(|s| s.1 > 0))
            .take(2)
            .map(|f| f.folder)
            .collect()
    } else {
        by_growth.into_iter().take(2).map(|(f, _)| f).collect()
    };
    for f in folders {
        f.checked = picked.contains(&f.folder);
    }
}

/// How much each folder grew between the two newest snapshots of the
/// system drive.
fn growth_of(store: &SnapshotStore, drive: char, folders: &[Folder]) -> HashMap<KnownFolder, i64> {
    let Ok(Some((older, newer))) = store.latest_pair(drive) else {
        return HashMap::new();
    };
    let size_in = |snapshot: &diskmate_growth::Snapshot, path: &Path| {
        let key = scan_job::key(path);
        (0..snapshot.folders().len())
            .find(|&i| scan_job::key(Path::new(&snapshot.path(i))) == key)
            .map(|i| snapshot.folders()[i].size.allocated)
    };
    folders
        .iter()
        .filter_map(|f| {
            let after = size_in(&newer, &f.path)?;
            let before = size_in(&older, &f.path).unwrap_or(0);
            Some((f.folder, after as i64 - before as i64))
        })
        .collect()
}

fn drive_of(path: &Path) -> Option<char> {
    let text = path.to_str()?;
    let mut chars = text.chars();
    let letter = chars.next().filter(char::is_ascii_alphabetic)?;
    chars
        .as_str()
        .starts_with(':')
        .then(|| letter.to_ascii_uppercase())
}

/// Files and bytes on disk of a folder.
fn measure(path: &Path) -> Option<(u64, u64)> {
    let options = ScanOptions::new(path);
    let output = scan(&options, &CancelToken::new(), |_| {}).ok()?;
    let total = output.tree.node(output.tree.root()).total;
    Some((total.files, total.allocated))
}

fn picked(z: &Wizard) -> Vec<&Folder> {
    z.folders.iter().filter(|f| f.checked).collect()
}

fn needed(z: &Wizard) -> u64 {
    picked(z).iter().map(|f| f.size.map_or(0, |s| s.1)).sum()
}

/// Step 2: lists the drives (a quick volume query per letter).
fn go_to_drives(w: &AppWindow) {
    let drives = listed(diskmate_drives::list());
    with(|z| {
        let need = needed(z);
        // Keep the drive picked before when it is still usable, otherwise
        // pick the roomiest usable one.
        let previous = z.drive.and_then(|i| z.drives.get(i)).map(|d| d.letter);
        z.drives = drives;
        z.drive = previous
            .and_then(|l| z.drives.iter().position(|d| d.letter == l))
            .filter(|&i| eligibility(&z.drives[i], need, z.lang).is_ok())
            .or_else(|| {
                z.drives
                    .iter()
                    .enumerate()
                    .filter(|(_, d)| eligibility(d, need, z.lang).is_ok())
                    .max_by_key(|(_, d)| d.free.unwrap_or(0))
                    .map(|(i, _)| i)
            });
        set_default_destinations(z);
        z.step = DRIVE;
    });
    show(w);
}

fn go_to_drives_then_preview(w: &AppWindow) {
    go_to_drives(w);
    if with(|z| z.drive.is_some()).unwrap_or(false) {
        go_to_preview(w);
    }
}

/// New locations on the picked drive for the ticked folders; typed ones
/// on the same drive are kept.
fn set_default_destinations(z: &mut Wizard) {
    let Some(drive) = z.drive.and_then(|i| z.drives.get(i)) else {
        return;
    };
    let letter = drive.letter;
    let root = drive.root.clone();
    let folders: Vec<(KnownFolder, PathBuf)> = picked(z)
        .iter()
        .map(|f| (f.folder, f.path.clone()))
        .collect();
    for (folder, path) in folders {
        let keep = z
            .destinations
            .get(&folder)
            .is_some_and(|d| drive_of(Path::new(d)) == Some(letter));
        if !keep {
            if let Some(dest) = default_destination(&path, &root) {
                z.destinations
                    .insert(folder, dest.to_string_lossy().into_owned());
            }
        }
    }
}

/// The rules on this computer, the guard for every action.
fn guard_for(z: &mut Wizard) -> Arc<Resolved> {
    z.guard
        .get_or_insert_with(|| Arc::new(scan_job::bundled_rules().0.resolve(&SystemEnvironment)))
        .clone()
}

/// The requests for the ticked folders.
fn requests(z: &Wizard) -> Vec<RelocateRequest> {
    picked(z)
        .iter()
        .filter_map(|f| {
            let dest = z.destinations.get(&f.folder)?;
            Some(
                RelocateRequest::new(f.folder, PathBuf::from(dest))
                    .cleanup(z.cleanup)
                    .processes(processes_for(f.folder)),
            )
        })
        .collect()
}

/// Step 3: checks every folder against its destination on a worker thread
/// (the same checks the move does first) and shows what is wrong, if
/// anything.
fn go_to_preview(w: &AppWindow) {
    let Some((requests, lang, generation)) = with(|z| {
        z.generation += 1;
        z.step = PREVIEW;
        (requests(z), z.lang, z.generation)
    }) else {
        return;
    };
    let data = w.global::<MigrateData>();
    data.set_checking(true);
    data.set_problem(SharedString::new());
    show(w);
    let guard = with(guard_for);
    let weak = w.as_weak();
    std::thread::spawn(move || {
        let guard = guard
            .unwrap_or_else(|| Arc::new(scan_job::bundled_rules().0.resolve(&SystemEnvironment)));
        let mut problems = Vec::new();
        let mut running: Vec<String> = Vec::new();
        let mut needed: HashMap<char, (u64, u64)> = HashMap::new();
        for request in requests {
            match RelocatePlan::new(request, &SystemKnownFolders, guard.as_ref()) {
                Ok(plan) => {
                    for name in plan.running() {
                        if !running.contains(name) {
                            running.push(name.clone());
                        }
                    }
                    if let Some(letter) = drive_of(&plan.request().destination) {
                        let entry = needed.entry(letter).or_insert((0, plan.available()));
                        entry.0 += plan.needed();
                    }
                }
                Err(err) => problems.push(describe_error(&JournalError::Action(err), lang)),
            }
        }
        for (letter, (need, available)) in needed {
            if need > available {
                problems.push(match lang {
                    Lang::Zh => format!(
                        "{letter} 盘空间不够：需要 {}，剩余 {}。少选一个文件夹，或换一块盘。",
                        format_bytes(need),
                        format_bytes(available)
                    ),
                    Lang::En => format!(
                        "Not enough space on {letter}: {} needed, {} free. Pick fewer folders or another drive.",
                        format_bytes(need),
                        format_bytes(available)
                    ),
                });
            }
        }
        if !running.is_empty() {
            problems.push(match lang {
                Lang::Zh => format!("请先退出这些程序：{}", running.join("、")),
                Lang::En => format!("Close these programs first: {}", running.join(", ")),
            });
        }
        let _ = weak.upgrade_in_event_loop(move |w| {
            if with(|z| z.generation) != Some(generation) {
                return;
            }
            let data = w.global::<MigrateData>();
            data.set_checking(false);
            data.set_problem(problems.join(" ").into());
        });
    });
}

/// Step 4: moves the ticked folders one after the other.
fn start(w: &AppWindow) {
    let Some((requests, lang, journal_dir, guard, cancel)) = with(|z| {
        if z.busy {
            return None;
        }
        z.busy = true;
        z.generation += 1;
        z.step = MOVING;
        z.moved.clear();
        z.cancel.store(false, Ordering::Relaxed);
        z.free_before = diskmate_actions::available_space(&ui::system_root()).ok();
        Some((
            requests(z),
            z.lang,
            z.journal_dir.clone(),
            guard_for(z),
            z.cancel.clone(),
        ))
    })
    .flatten() else {
        return;
    };
    let names: Vec<KnownFolder> = requests.iter().map(|r| r.folder).collect();
    let sizes: Vec<(u64, u64)> = with(|z| {
        names
            .iter()
            .map(|n| {
                z.folders
                    .iter()
                    .find(|f| f.folder == *n)
                    .and_then(|f| f.size)
                    .unwrap_or((0, 0))
            })
            .collect()
    })
    .unwrap_or_default();
    let total: u64 = sizes.iter().map(|s| s.1).sum::<u64>().max(1);
    let states: Vec<MoveState> = names
        .iter()
        .zip(&sizes)
        .map(|(&f, &(files, bytes))| MoveState {
            name: folder_name(f, lang).into(),
            detail: match lang {
                Lang::Zh => format!("等待 · {} 个文件", space::count(files, lang)),
                Lang::En => format!("Waiting · {} files", space::count(files, lang)),
            }
            .into(),
            size: format_bytes(bytes).into(),
            state: WAITING,
            icon: folder_icon(f),
            path: SharedString::new(),
        })
        .collect();
    let data = w.global::<MigrateData>();
    data.set_cancelling(false);
    data.set_states(ModelRc::new(VecModel::from(states)));
    data.set_fraction(0.0);
    data.set_percent("0%".into());
    data.set_progress(SharedString::new());
    data.set_current(SharedString::new());
    show(w);

    let weak = w.as_weak();
    std::thread::spawn(move || {
        let journal = match Journal::open(&journal_dir) {
            Ok(j) => j,
            Err(err) => {
                let texts = failure_texts(
                    &Failure {
                        cause: Cause::NotStarted(describe_error(&err, lang)),
                        copy_started: false,
                        stuck: Vec::new(),
                    },
                    lang,
                );
                let _ = weak.upgrade_in_event_loop(move |w| fail(&w, texts));
                return;
            }
        };
        let started = Instant::now();
        let mut done_bytes = 0u64;
        let mut moved: Vec<Moved> = Vec::new();
        for (index, request) in requests.into_iter().enumerate() {
            let folder = request.folder;
            set_state(&weak, index, RUNNING, None);
            let plan = match RelocatePlan::new(request, &SystemKnownFolders, guard.as_ref()) {
                Ok(plan) => plan,
                Err(err) => {
                    let cause = Cause::Failed {
                        folder,
                        reason: describe_error(&JournalError::Action(err), lang),
                    };
                    roll_back(
                        &weak,
                        &journal,
                        guard.as_ref(),
                        moved,
                        index,
                        cause,
                        false,
                        lang,
                    );
                    return;
                }
            };
            let total_files = plan.preview().total.files;
            let mut last = Instant::now() - PROGRESS_INTERVAL;
            let progress_weak = weak.clone();
            // Progress comes only once copying runs: before that, a failure
            // left nothing on the target drive.
            let mut copy_started = false;
            let mut on_progress = |p: &diskmate_actions::Progress| {
                copy_started = true;
                if cancel.load(Ordering::Relaxed) {
                    return ControlFlow::Break(());
                }
                if last.elapsed() >= PROGRESS_INTERVAL || p.phase != Phase::Copying {
                    last = Instant::now();
                    let so_far = done_bytes + p.done.bytes;
                    let fraction = (so_far as f64 / total as f64).min(1.0) as f32;
                    let elapsed = started.elapsed().as_secs_f64();
                    let left = if so_far > 0 && elapsed > 2.0 {
                        Some((total.saturating_sub(so_far)) as f64 * elapsed / so_far as f64)
                    } else {
                        None
                    };
                    let progress = progress_text(so_far, total, left, lang);
                    let detail = phase_text(p, total_files, lang);
                    let current = format!("{} · {}", folder_name(folder, lang), detail);
                    let _ = progress_weak.upgrade_in_event_loop(move |w| {
                        let data = w.global::<MigrateData>();
                        data.set_fraction(fraction);
                        data.set_percent(format!("{:.0}%", fraction * 100.0).into());
                        data.set_progress(progress.into());
                        data.set_current(current.into());
                        update_state(&w, index, RUNNING, Some(detail), None);
                    });
                }
                ControlFlow::Continue(())
            };
            match journal.run_relocate(&plan, &SystemKnownFolders, guard.as_ref(), &mut on_progress)
            {
                Ok((entry, report)) => {
                    done_bytes += report.copied.bytes;
                    let left = report.skipped_in_use.len() + report.failed.len();
                    let detail = match lang {
                        Lang::Zh => format!(
                            "已复制并核对 {} 个文件",
                            space::count(report.copied.files, lang)
                        ),
                        Lang::En => format!(
                            "{} files copied and checked",
                            space::count(report.copied.files, lang)
                        ),
                    };
                    let path = report.destination.to_string_lossy().into_owned();
                    let _ = weak.upgrade_in_event_loop(move |w| {
                        update_state(&w, index, MOVED, Some(detail), Some(path));
                    });
                    moved.push(Moved {
                        folder,
                        entry,
                        source: report.source,
                        destination: report.destination,
                        bytes: report.copied.bytes,
                        left,
                    });
                }
                Err(err) => {
                    let cause = if matches!(err, JournalError::Action(ActionError::Cancelled)) {
                        Cause::Cancelled
                    } else {
                        Cause::Failed {
                            folder,
                            reason: describe_error(&err, lang),
                        }
                    };
                    roll_back(
                        &weak,
                        &journal,
                        guard.as_ref(),
                        moved,
                        index,
                        cause,
                        copy_started,
                        lang,
                    );
                    return;
                }
            }
        }
        let _ = weak.upgrade_in_event_loop(move |w| finished(&w, moved));
    });
}

fn progress_text(done: u64, total: u64, left: Option<f64>, lang: Lang) -> String {
    let amount = format!("{} / {}", format_bytes(done), format_bytes(total));
    match (left, lang) {
        (Some(s), Lang::Zh) => format!("{amount} · 剩余约 {}", duration_text(s, lang)),
        (Some(s), Lang::En) => format!("{amount} · about {} left", duration_text(s, lang)),
        (None, _) => amount,
    }
}

fn duration_text(seconds: f64, lang: Lang) -> String {
    let minutes = (seconds / 60.0).ceil() as u64;
    match lang {
        Lang::Zh if seconds < 60.0 => "1 分钟".into(),
        Lang::Zh => format!("{minutes} 分钟"),
        Lang::En if seconds < 60.0 => "1 minute".into(),
        Lang::En => format!("{minutes} minutes"),
    }
}

fn phase_text(p: &diskmate_actions::Progress, total_files: u64, lang: Lang) -> String {
    let (zh, en) = match p.phase {
        Phase::Copying => {
            return match lang {
                Lang::Zh => format!(
                    "正在复制 {} / {}",
                    space::count(p.done.files, lang),
                    space::count(total_files, lang)
                ),
                Lang::En => format!(
                    "Copying {} / {}",
                    space::count(p.done.files, lang),
                    space::count(total_files, lang)
                ),
            }
        }
        Phase::Verifying => ("正在核对文件数和大小", "Checking file counts and sizes"),
        Phase::Switching => ("正在修改文件夹位置", "Changing the folder's location"),
        Phase::CleaningUp => ("正在处理 C 盘上的原文件", "Handling the original files"),
    };
    t(lang, zh, en)
}

fn set_state(weak: &slint::Weak<AppWindow>, index: usize, state: i32, detail: Option<String>) {
    let _ = weak.upgrade_in_event_loop(move |w| update_state(&w, index, state, detail, None));
}

fn update_state(
    w: &AppWindow,
    index: usize,
    state: i32,
    detail: Option<String>,
    path: Option<String>,
) {
    let model = w.global::<MigrateData>().get_states();
    let Some(mut row) = slint::Model::row_data(&model, index) else {
        return;
    };
    row.state = state;
    if let Some(detail) = detail {
        row.detail = detail.into();
    }
    if let Some(path) = path {
        row.path = path.into();
    }
    slint::Model::set_row_data(&model, index, row);
}

/// Why a move ended before all folders were moved.
#[derive(Debug, Clone, PartialEq)]
enum Cause {
    /// Nothing started (the journal could not be opened).
    NotStarted(String),
    Cancelled,
    /// Moving this folder failed for this reason.
    Failed {
        folder: KnownFolder,
        reason: String,
    },
}

/// How a move that did not finish ended.
#[derive(Debug, Clone, PartialEq)]
struct Failure {
    cause: Cause,
    /// The folder that failed had started copying (and the backend deleted
    /// that partial copy again).
    copy_started: bool,
    /// Folders moved earlier in the run that could not be moved back:
    /// name and where they are now.
    stuck: Vec<(String, String)>,
}

/// What the failure page and the notification say.
#[derive(Debug, Clone, PartialEq)]
struct FailureTexts {
    title: String,
    text: String,
    notice_title: String,
    notice_text: String,
}

fn failure_texts(f: &Failure, lang: Lang) -> FailureTexts {
    let zh = lang == Lang::Zh;
    if let Cause::NotStarted(reason) = &f.cause {
        return FailureTexts {
            title: t(lang, "迁移没有开始", "The move did not start"),
            text: match lang {
                Lang::Zh => format!("{reason} 没有改动任何文件。"),
                Lang::En => format!("{reason} Nothing was changed."),
            },
            notice_title: t(lang, "迁移没有开始", "The move did not start"),
            notice_text: t(
                lang,
                "没有改动任何文件。打开 diskmate 看原因。",
                "Nothing was changed. Open diskmate to see why.",
            ),
        };
    }
    let cancelled = f.cause == Cause::Cancelled;
    let mut text = match (&f.cause, lang) {
        (Cause::Failed { folder, reason }, Lang::Zh) => {
            format!("迁移「{}」时出错：{reason} ", folder_name(*folder, lang))
        }
        (Cause::Failed { folder, reason }, Lang::En) => {
            format!("Moving {} failed: {reason} ", folder_name(*folder, lang))
        }
        _ => String::new(),
    };
    let partial = match (f.copy_started, cancelled, zh) {
        (false, _, _) => "",
        (true, true, true) => "目标盘上复制的部分已删除。",
        (true, false, true) => "目标盘上复制了一半的文件已删除。",
        (true, true, false) => " What was copied to the target drive was deleted.",
        (true, false, false) => " The half-finished copy on the target drive was deleted.",
    };
    if f.stuck.is_empty() {
        text.push_str(&t(
            lang,
            "所有文件夹都在 C 盘原位置，文件完好。",
            "Every folder is where it was on C:, its files intact.",
        ));
        text.push_str(partial);
        return FailureTexts {
            title: match cancelled {
                true => t(
                    lang,
                    "已取消迁移，已经回退",
                    "Move cancelled and rolled back",
                ),
                false => t(
                    lang,
                    "迁移没有完成，已经回退",
                    "The move did not finish and was rolled back",
                ),
            },
            text,
            notice_title: t(lang, "迁移没有完成", "The move did not finish"),
            notice_text: t(
                lang,
                "已经回退，文件都在原位置。打开 diskmate 看原因。",
                "It was rolled back; the files are where they were. Open diskmate to see why.",
            ),
        };
    }
    let list = f
        .stuck
        .iter()
        .map(|(name, at)| match lang {
            Lang::Zh => format!("{name}（{at}）"),
            Lang::En => format!("{name} ({at})"),
        })
        .collect::<Vec<_>>()
        .join(if zh { "、" } else { ", " });
    text.push_str(&match lang {
        Lang::Zh => format!(
            "这些文件夹没能搬回，仍在新位置，文件完好，可以在操作记录里撤销：{list}。其他文件夹在 C 盘原位置。"
        ),
        Lang::En => format!(
            "These folders could not be moved back and are still in their new place, files intact; undo them on the history page: {list}. The other folders are where they were on C:."
        ),
    });
    text.push_str(partial);
    FailureTexts {
        title: match cancelled {
            true => t(
                lang,
                "已取消迁移，部分文件夹没能搬回",
                "Move cancelled; some folders could not be moved back",
            ),
            false => t(
                lang,
                "迁移没有完成，部分文件夹没能搬回",
                "The move did not finish; some folders could not be moved back",
            ),
        },
        text,
        notice_title: t(lang, "迁移没有完成", "The move did not finish"),
        notice_text: t(
            lang,
            "有文件夹没能搬回原位置，打开 diskmate 查看。",
            "Some folders could not be moved back. Open diskmate to see which.",
        ),
    }
}

/// Folder `failed_index` did not move (the backend rolled it back): the
/// folders moved before it in this run are moved back as well.
#[allow(clippy::too_many_arguments)]
fn roll_back(
    weak: &slint::Weak<AppWindow>,
    journal: &Journal,
    guard: &Resolved,
    moved: Vec<Moved>,
    failed_index: usize,
    cause: Cause,
    copy_started: bool,
    lang: Lang,
) {
    let _ = weak.upgrade_in_event_loop(move |w| {
        let data = w.global::<MigrateData>();
        data.set_current(
            t(
                lang,
                "正在把已迁移的文件夹搬回原位置…",
                "Moving the folders already moved back…",
            )
            .into(),
        );
    });
    let mut results: Vec<(usize, i32, String)> = Vec::new();
    let mut stuck: Vec<(String, String)> = Vec::new();
    for (i, m) in moved.iter().enumerate().rev() {
        let error = match journal.undo(&m.entry, guard) {
            Ok(entry) => entry.undo_error,
            Err(err) => Some(describe_error(&err, lang)),
        };
        match error {
            None => results.push((
                i,
                MOVED_BACK,
                match lang {
                    Lang::Zh => format!("已改回 {}", m.source.display()),
                    Lang::En => format!("Back in {}", m.source.display()),
                },
            )),
            Some(why) => {
                stuck.push((
                    folder_name(m.folder, lang).to_string(),
                    m.destination.display().to_string(),
                ));
                results.push((i, BROKEN, undo_failed_text(m, &why, lang)));
            }
        }
    }
    stuck.reverse();
    let texts = failure_texts(
        &Failure {
            cause,
            copy_started,
            stuck,
        },
        lang,
    );
    let _ = weak.upgrade_in_event_loop(move |w| {
        for (i, state, detail) in results {
            update_state(&w, i, state, Some(detail), None);
        }
        let model = w.global::<MigrateData>().get_states();
        for i in failed_index..slint::Model::row_count(&model) {
            update_state(
                &w,
                i,
                UNTOUCHED,
                Some(t(lang, "未改动", "Not changed")),
                None,
            );
        }
        fail(&w, texts);
    });
}

fn undo_failed_text(m: &Moved, why: &str, lang: Lang) -> String {
    match lang {
        Lang::Zh => format!(
            "没能改回（{why}），仍在 {}，可以在操作记录里撤销",
            m.destination.display()
        ),
        Lang::En => format!(
            "Could not move it back ({why}); it is in {}, undo it on the history page",
            m.destination.display()
        ),
    }
}

/// Shows the failure page, and a notification when the window is hidden.
fn fail(w: &AppWindow, texts: FailureTexts) {
    with(|z| {
        z.busy = false;
        z.step = FAILED;
        z.moved.clear();
    });
    let data = w.global::<MigrateData>();
    data.set_fail_title(texts.title.into());
    data.set_fail_text(texts.text.into());
    data.set_cancelling(false);
    show(w);
    if !w.window().is_visible() || w.window().is_minimized() {
        background::notify(&texts.notice_title, &texts.notice_text, ui::page::MIGRATE);
    }
}

/// Step 5.
fn finished(w: &AppWindow, moved: Vec<Moved>) {
    let Some((lang, cleanup, free_before)) = with(|z| {
        z.busy = false;
        z.step = DONE;
        z.moved = moved.clone();
        (z.lang, z.cleanup, z.free_before)
    }) else {
        return;
    };
    let bytes: u64 = moved.iter().map(|m| m.bytes).sum();
    let drive = moved
        .first()
        .and_then(|m| drive_of(&m.destination))
        .unwrap_or('D');
    let free_now = diskmate_actions::available_space(&ui::system_root()).ok();
    let after = match cleanup {
        Cleanup::RecycleBin => free_before.map(|f| f + bytes),
        Cleanup::Permanent => free_now,
    };
    let data = w.global::<MigrateData>();
    data.set_done_title(
        match lang {
            Lang::Zh => format!("已迁移 {} 到 {drive} 盘", format_bytes(bytes)),
            Lang::En => format!("Moved {} to {drive}:", format_bytes(bytes)),
        }
        .into(),
    );
    let (before_text, after_text) = (
        free_before.map(format_bytes).unwrap_or_else(|| "—".into()),
        after.map(format_bytes).unwrap_or_else(|| "—".into()),
    );
    data.set_done_free(
        match lang {
            Lang::Zh => format!("C 盘剩余 {before_text} → {after_text}"),
            Lang::En => format!("Free on C: {before_text} → {after_text}"),
        }
        .into(),
    );
    let gain = match (free_before, after) {
        (Some(b), Some(a)) if a > b => format!("+{}", format_bytes(a - b)),
        _ => String::new(),
    };
    data.set_done_gain(
        match (cleanup, lang) {
            (Cleanup::RecycleBin, Lang::Zh) if !gain.is_empty() => {
                format!("{gain}（清空回收站后）")
            }
            (Cleanup::RecycleBin, Lang::En) if !gain.is_empty() => {
                format!("{gain} (once the Recycle Bin is emptied)")
            }
            _ => gain,
        }
        .into(),
    );
    let left: usize = moved.iter().map(|m| m.left).sum();
    let mut note = match cleanup {
        Cleanup::RecycleBin => t(
            lang,
            "C 盘上的原文件在回收站里，确认一切正常后再清空回收站。",
            "The original files on C: are in the Recycle Bin; empty it once everything works.",
        ),
        Cleanup::Permanent => t(
            lang,
            "C 盘上的原文件已删除。",
            "The original files on C: were deleted.",
        ),
    };
    if left > 0 {
        note.push(' ');
        note.push_str(&match lang {
            Lang::Zh => format!("有 {left} 个原文件被占用没能处理，留在原位置，可以以后手动删除。"),
            Lang::En => format!(
                "{left} original files were in use and stayed where they were; you can delete them later."
            ),
        });
    }
    data.set_done_note(note.into());
    data.set_undo_message(SharedString::new());
    data.set_undoing(false);
    let rows: Vec<MoveState> = moved
        .iter()
        .map(|m| MoveState {
            name: folder_name(m.folder, lang).into(),
            detail: m.destination.to_string_lossy().into_owned().into(),
            size: format_bytes(m.bytes).into(),
            state: MOVED,
            icon: folder_icon(m.folder),
            path: m.destination.to_string_lossy().into_owned().into(),
        })
        .collect();
    data.set_states(ModelRc::new(VecModel::from(rows)));
    show(w);
    ui::refresh_disk(w);
    if !w.window().is_visible() || w.window().is_minimized() {
        let names: Vec<&str> = moved.iter().map(|m| folder_name(m.folder, lang)).collect();
        let (title, text) = match lang {
            Lang::Zh => (
                "迁移完成".to_string(),
                format!(
                    "{}已移到 {drive} 盘。{}",
                    names.join("、"),
                    match cleanup {
                        Cleanup::RecycleBin => format!("清空回收站后 C 盘剩余 {after_text}。"),
                        Cleanup::Permanent => format!("C 盘剩余 {after_text}。"),
                    }
                ),
            ),
            Lang::En => (
                "Move finished".to_string(),
                format!(
                    "{} moved to {drive}:. Free on C: {after_text}.",
                    names.join(", ")
                ),
            ),
        };
        background::notify(&title, &text, ui::page::MIGRATE);
    }
}

/// "Undo the move": moves every folder of this run back, newest first.
fn undo(w: &AppWindow) {
    let Some((moved, journal_dir, guard, lang)) = with(|z| {
        if z.busy || z.moved.is_empty() {
            return None;
        }
        z.busy = true;
        Some((z.moved.clone(), z.journal_dir.clone(), guard_for(z), z.lang))
    })
    .flatten() else {
        return;
    };
    let data = w.global::<MigrateData>();
    data.set_undoing(true);
    data.set_undo_message(SharedString::new());
    let weak = w.as_weak();
    std::thread::spawn(move || {
        let mut errors = Vec::new();
        let mut remaining = Vec::new();
        match Journal::open(&journal_dir) {
            Ok(journal) => {
                for m in moved.iter().rev() {
                    let result = journal.undo(&m.entry, guard.as_ref());
                    let error = match result {
                        Ok(entry) => entry.undo_error,
                        Err(err) => Some(describe_error(&err, lang)),
                    };
                    if let Some(error) = error {
                        errors.push(format!("{}：{error}", folder_name(m.folder, lang)));
                        remaining.push(m.clone());
                    }
                }
            }
            Err(err) => {
                errors.push(describe_error(&err, lang));
                remaining = moved;
            }
        }
        let _ = weak.upgrade_in_event_loop(move |w| {
            with(|z| {
                z.busy = false;
                z.moved = remaining;
            });
            let data = w.global::<MigrateData>();
            data.set_undoing(false);
            ui::refresh_disk(&w);
            if errors.is_empty() {
                reset(&w);
            } else {
                data.set_undo_message(
                    match lang {
                        Lang::Zh => format!(
                            "有文件夹没能搬回：{}。可以在操作记录里再试。",
                            errors.join("；")
                        ),
                        Lang::En => format!(
                            "Some folders could not be moved back: {}. Try again on the history page.",
                            errors.join("; ")
                        ),
                    }
                    .into(),
                );
            }
        });
    });
}

/// Fills in the page from the wizard state.
fn show(w: &AppWindow) {
    let data = w.global::<MigrateData>();
    let Some(()) = with(|z| {
        let lang = z.lang;
        data.set_step(z.step);
        let folders: Vec<FolderPick> = z
            .folders
            .iter()
            .map(|f| FolderPick {
                name: folder_name(f.folder, lang).into(),
                path: f.path.to_string_lossy().into_owned().into(),
                files: f
                    .size
                    .map(|s| match lang {
                        Lang::Zh => format!("{} 个文件", space::count(s.0, lang)),
                        Lang::En => format!("{} files", space::count(s.0, lang)),
                    })
                    .unwrap_or_else(|| t(lang, "正在计算…", "Measuring…"))
                    .into(),
                size: f.size.map(|s| format_bytes(s.1)).unwrap_or_default().into(),
                checked: f.checked,
                icon: folder_icon(f.folder),
            })
            .collect();
        data.set_folders(ModelRc::new(VecModel::from(folders)));
        data.set_chats(ModelRc::new(VecModel::from(
            z.chats
                .iter()
                .map(|c| ChatPick {
                    name: c.app.name().get(lang).into(),
                    path: c.path.to_string_lossy().into_owned().into(),
                    size: c.size.map(format_bytes).unwrap_or_default().into(),
                })
                .collect::<Vec<_>>(),
        )));
        let ticked = picked(z);
        let need = needed(z);
        let all_measured = ticked.iter().all(|f| f.size.is_some());
        data.set_picked(
            match lang {
                Lang::Zh => format!("已选 {} 个 · {}", ticked.len(), format_bytes(need)),
                Lang::En => format!("{} picked · {}", ticked.len(), format_bytes(need)),
            }
            .into(),
        );

        let names: Vec<SharedString> = ticked
            .iter()
            .map(|f| folder_name(f.folder, lang).into())
            .collect();
        let destinations: Vec<SharedString> = ticked
            .iter()
            .map(|f| {
                z.destinations
                    .get(&f.folder)
                    .cloned()
                    .unwrap_or_default()
                    .into()
            })
            .collect();
        data.set_can_next(match z.step {
            PICK => !ticked.is_empty() && all_measured,
            DRIVE => {
                z.drive
                    .and_then(|i| z.drives.get(i))
                    .is_some_and(|d| eligibility(d, need, lang).is_ok())
                    && destinations.iter().all(|d| !d.is_empty())
            }
            _ => false,
        });
        let drives: Vec<DrivePick> = z
            .drives
            .iter()
            .map(|d| {
                let ok = eligibility(d, need, lang);
                let (free, total) = (d.free.unwrap_or(0), d.total.unwrap_or(0));
                DrivePick {
                    name: drive_title(d).into(),
                    free: match (d.free, d.total, lang) {
                        (Some(_), Some(_), Lang::Zh) => {
                            format!("剩余 {} / {}", format_bytes(free), format_bytes(total))
                        }
                        (Some(_), Some(_), Lang::En) => {
                            format!("{} free of {}", format_bytes(free), format_bytes(total))
                        }
                        _ => String::new(),
                    }
                    .into(),
                    used: if total > 0 {
                        total.saturating_sub(free) as f32 / total as f32
                    } else {
                        0.0
                    },
                    adds: if total > 0 {
                        need as f32 / total as f32
                    } else {
                        0.0
                    },
                    after: match lang {
                        Lang::Zh => {
                            format!("迁移后剩余 {}", format_bytes(free.saturating_sub(need)))
                        }
                        Lang::En => format!(
                            "{} free after the move",
                            format_bytes(free.saturating_sub(need))
                        ),
                    }
                    .into(),
                    enabled: ok.is_ok(),
                    reason: ok.err().unwrap_or_default().into(),
                    kind: match d.kind {
                        DriveKind::Fixed => 0,
                        DriveKind::Removable => 1,
                        DriveKind::Network => 2,
                        _ => 3,
                    },
                }
            })
            .collect();
        data.set_drives(ModelRc::new(VecModel::from(drives)));
        data.set_drive(z.drive.map_or(-1, |i| i as i32));
        let target = z.drive.and_then(|i| z.drives.get(i));
        let where_to = destinations
            .iter()
            .map(|d| d.to_string())
            .collect::<Vec<_>>()
            .join(if lang == Lang::Zh { "、" } else { ", " });
        data.set_need(
            match lang {
                Lang::Zh => format!(
                    "需要 {}。迁移后的位置：{where_to}，可以改。",
                    format_bytes(need)
                ),
                Lang::En => format!(
                    "{} needed. New locations: {where_to} (you can change them).",
                    format_bytes(need)
                ),
            }
            .into(),
        );
        data.set_names(ModelRc::new(VecModel::from(names)));
        data.set_destinations(ModelRc::new(VecModel::from(destinations.clone())));

        // Preview
        let plans: Vec<MovePlan> = ticked
            .iter()
            .zip(&destinations)
            .map(|(f, to)| MovePlan {
                name: folder_name(f.folder, lang).into(),
                from: f.path.to_string_lossy().into_owned().into(),
                to: to.clone(),
                files: f
                    .size
                    .map(|s| space::count(s.0, lang))
                    .unwrap_or_default()
                    .into(),
                size: f.size.map(|s| format_bytes(s.1)).unwrap_or_default().into(),
            })
            .collect();
        data.set_plans(ModelRc::new(VecModel::from(plans)));
        let system_free = diskmate_actions::available_space(&ui::system_root()).ok();
        let letter = target.map_or('D', |d| d.letter);
        let recycle = z.cleanup == Cleanup::RecycleBin;
        data.set_system_free_label(
            if recycle {
                t(
                    lang,
                    "C 盘剩余（清空回收站后）",
                    "Free on C: (after emptying the Recycle Bin)",
                )
            } else {
                t(lang, "C 盘剩余", "Free on C:")
            }
            .into(),
        );
        data.set_system_free(
            system_free
                .map(|f| format!("{} → {}", format_bytes(f), format_bytes(f + need)))
                .unwrap_or_default()
                .into(),
        );
        data.set_target_free_label(
            match lang {
                Lang::Zh => format!("{letter} 盘剩余"),
                Lang::En => format!("Free on {letter}:"),
            }
            .into(),
        );
        data.set_target_free(
            target
                .and_then(|d| d.free)
                .map(|f| {
                    format!(
                        "{} → {}",
                        format_bytes(f),
                        format_bytes(f.saturating_sub(need))
                    )
                })
                .unwrap_or_default()
                .into(),
        );
        data.set_eta(
            match lang {
                Lang::Zh => format!("约 {}", duration_text(need as f64 / COPY_SPEED, lang)),
                Lang::En => format!("about {}", duration_text(need as f64 / COPY_SPEED, lang)),
            }
            .into(),
        );
        data.set_how_copy(
            match lang {
                Lang::Zh => format!("把文件复制到 {letter} 盘，显示进度"),
                Lang::En => format!("Copy the files to {letter}:, with progress"),
            }
            .into(),
        );
        data.set_how_files(
            t(
                lang,
                "处理 C 盘上的原文件（下面选）；写入操作记录，可以撤销",
                "Handle the original files on C: (choose below); it goes into the history and can be undone",
            )
            .into(),
        );
        data.set_cleanup(if recycle { 0 } else { 1 });
        data.set_close_hint(
            match lang {
                Lang::Zh => format!(
                    "迁移中用到{}的程序最好先关掉",
                    if ticked.len() > 1 {
                        "这些文件夹"
                    } else {
                        "这个文件夹"
                    }
                ),
                Lang::En => "Close programs that use these folders first".to_string(),
            }
            .into(),
        );
        data.set_safe_text(
            match lang {
                Lang::Zh => format!(
                    "取消或出错时会把文件夹位置改回去，并删除 {letter} 盘上已复制的部分。"
                ),
                Lang::En => format!(
                    "Cancelling or an error changes the location back and deletes what was copied to {letter}:."
                ),
            }
            .into(),
        );

        // Chat guide
        if let Some(index) = z.chat {
            chat_guide(&data, z, index);
        }
    }) else {
        return;
    };
}

/// Fills in the chat program guide.
fn chat_guide(data: &MigrateData<'_>, z: &Wizard, index: usize) {
    let lang = z.lang;
    let Some(&app) = ChatApp::ALL.get(index) else {
        return;
    };
    let name = app.name().get(lang).to_string();
    let chat = z.chats.iter().find(|c| c.app == app);
    data.set_chat_title(
        match lang {
            Lang::Zh => format!("{name}：修改聊天文件的位置"),
            Lang::En => format!("{name}: change where the chat files are"),
        }
        .into(),
    );
    data.set_chat_subtitle(
        match lang {
            Lang::Zh => format!(
                "diskmate 不直接改，避免{name}找不到聊天记录。按下面几步在{name}里改，约 2 分钟。"
            ),
            Lang::En => format!(
                "diskmate does not change it itself, so {name} never loses its chat history. Follow these steps in {name}; it takes about 2 minutes."
            ),
        }
        .into(),
    );
    match chat {
        Some(c) => {
            data.set_chat_current(c.path.to_string_lossy().into_owned().into());
            data.set_chat_current_detail(c.size.map(format_bytes).unwrap_or_default().into());
        }
        None => {
            data.set_chat_current(t(lang, "没有在 C 盘上找到", "Not found on C:").into());
            data.set_chat_current_detail(SharedString::new());
        }
    }
    // Suggest the roomiest fixed drive other than the system one.
    let best = listed(diskmate_drives::list())
        .into_iter()
        .filter(|d| d.kind == DriveKind::Fixed)
        .max_by_key(|d| d.free.unwrap_or(0));
    match (best, chat) {
        (Some(d), Some(c)) => {
            let leaf = c
                .path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| name.clone());
            data.set_chat_suggest(d.root.join(leaf).to_string_lossy().into_owned().into());
            data.set_chat_suggest_detail(
                match lang {
                    Lang::Zh => {
                        format!("{} 盘剩余 {}", d.letter, format_bytes(d.free.unwrap_or(0)))
                    }
                    Lang::En => format!(
                        "{} free on {}:",
                        format_bytes(d.free.unwrap_or(0)),
                        d.letter
                    ),
                }
                .into(),
            );
        }
        _ => {
            data.set_chat_suggest(SharedString::new());
            data.set_chat_suggest_detail(
                t(
                    lang,
                    "没有其他本地磁盘可以放",
                    "There is no other local disk to move it to",
                )
                .into(),
            );
        }
    }
    let (steps, cautions) = split_guide(app.guide().get(lang), lang);
    data.set_chat_steps(ModelRc::new(VecModel::from(
        steps
            .into_iter()
            .map(SharedString::from)
            .collect::<Vec<_>>(),
    )));
    data.set_chat_caution(
        if cautions.is_empty() {
            String::new()
        } else {
            t(
                lang,
                "迁移完成前不要删除原文件夹",
                "Do not delete the old folder before the move is done",
            )
        }
        .into(),
    );
    data.set_chat_caution_detail(cautions.join(" ").into());
    let others: Vec<String> = ChatApp::ALL
        .iter()
        .filter(|&&a| a != app)
        .map(|a| short_guide(*a, lang))
        .collect();
    data.set_chat_other(others.join(if lang == Lang::Zh { "" } else { " " }).into());
}

/// Splits a guide into steps (one per sentence) and warnings (sentences
/// that say what not to do).
fn split_guide(text: &str, lang: Lang) -> (Vec<String>, Vec<String>) {
    let sentences: Vec<String> = match lang {
        Lang::Zh => text
            .split_inclusive('。')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect(),
        Lang::En => text
            .split_inclusive(". ")
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect(),
    };
    sentences
        .into_iter()
        .partition(|s| !(s.starts_with("不要") || s.starts_with("Do not")))
}

fn short_guide(app: ChatApp, lang: Lang) -> String {
    match (app, lang) {
        (ChatApp::WeChat, Lang::Zh) => "微信：设置 → 文件管理 → 更改。".into(),
        (ChatApp::Qq, Lang::Zh) => "QQ：设置 → 存储管理 → 更改目录。".into(),
        (ChatApp::WeCom, Lang::Zh) => "企业微信：设置 → 通用 → 文件存储 → 更改。".into(),
        (ChatApp::WeChat, Lang::En) => "WeChat: Settings > Manage Files > Change.".into(),
        (ChatApp::Qq, Lang::En) => "QQ: Settings > Storage > Change.".into(),
        (ChatApp::WeCom, Lang::En) => "WeCom: Settings > General > File storage > Change.".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn destinations_keep_the_user_folder_structure() {
        assert_eq!(
            default_destination(Path::new(r"C:\Users\me\Downloads"), Path::new(r"D:\")),
            Some(PathBuf::from(r"D:\Users\me\Downloads"))
        );
        assert_eq!(
            default_destination(Path::new(r"C:\Data\Music"), Path::new(r"E:\")),
            Some(PathBuf::from(r"E:\Music"))
        );
    }

    fn drive(kind: DriveKind, free: Option<u64>) -> DriveInfo {
        let mut d = DriveInfo::new('D', kind);
        d.free = free;
        d.total = Some(1000);
        d
    }

    #[test]
    fn only_fixed_drives_with_room_are_targets() {
        let lang = Lang::Zh;
        assert!(eligibility(&drive(DriveKind::Fixed, Some(1100)), 1000, lang).is_ok());
        assert!(
            eligibility(&drive(DriveKind::Fixed, Some(1099)), 1000, lang)
                .unwrap_err()
                .contains("空间不够")
        );
        assert!(
            eligibility(&drive(DriveKind::Removable, Some(10_000)), 1, lang)
                .unwrap_err()
                .contains("可移动盘")
        );
        assert!(
            eligibility(&drive(DriveKind::Network, Some(10_000)), 1, lang)
                .unwrap_err()
                .contains("网络盘")
        );
        assert!(eligibility(&drive(DriveKind::Fixed, None), 1, lang).is_err());
    }

    #[test]
    fn the_system_and_optical_drives_are_not_listed() {
        let mut c = DriveInfo::new('C', DriveKind::Fixed);
        c.system = true;
        let drives = listed(vec![
            c,
            DriveInfo::new('D', DriveKind::Fixed),
            DriveInfo::new('E', DriveKind::Optical),
            DriveInfo::new('F', DriveKind::Removable),
            DriveInfo::new('Z', DriveKind::Network),
        ]);
        let letters: Vec<char> = drives.iter().map(|d| d.letter).collect();
        assert_eq!(letters, ['D', 'F', 'Z']);
    }

    fn folder(f: KnownFolder, bytes: u64) -> Folder {
        Folder {
            folder: f,
            path: PathBuf::from(format!(r"C:\Users\me\{}", f.key())),
            size: Some((1, bytes)),
            checked: false,
        }
    }

    #[test]
    fn default_ticks_follow_growth_then_size() {
        let mut folders = vec![
            folder(KnownFolder::Documents, 300),
            folder(KnownFolder::Downloads, 200),
            folder(KnownFolder::Videos, 100),
        ];
        default_ticks(&mut folders, &HashMap::new());
        let ticked: Vec<_> = folders
            .iter()
            .filter(|f| f.checked)
            .map(|f| f.folder)
            .collect();
        assert_eq!(ticked, [KnownFolder::Documents, KnownFolder::Downloads]);

        let growth = HashMap::from([
            (KnownFolder::Videos, 50),
            (KnownFolder::Downloads, 80),
            (KnownFolder::Documents, -10),
        ]);
        default_ticks(&mut folders, &growth);
        let ticked: Vec<_> = folders
            .iter()
            .filter(|f| f.checked)
            .map(|f| f.folder)
            .collect();
        assert_eq!(ticked, [KnownFolder::Downloads, KnownFolder::Videos]);
    }

    fn failure(cause: Cause, copy_started: bool, stuck: &[(&str, &str)]) -> FailureTexts {
        let f = Failure {
            cause,
            copy_started,
            stuck: stuck
                .iter()
                .map(|(n, a)| (n.to_string(), a.to_string()))
                .collect(),
        };
        failure_texts(&f, Lang::Zh)
    }

    fn videos_failed() -> Cause {
        Cause::Failed {
            folder: KnownFolder::Videos,
            reason: "文件被占用。".into(),
        }
    }

    #[test]
    fn everything_moved_back_says_so() {
        let t = failure(videos_failed(), true, &[]);
        assert_eq!(t.title, "迁移没有完成，已经回退");
        assert!(
            t.text.starts_with("迁移「视频」时出错：文件被占用。"),
            "{}",
            t.text
        );
        assert!(t.text.contains("所有文件夹都在 C 盘原位置"));
        assert!(t.text.contains("复制了一半的文件已删除"));
        assert!(t.notice_text.contains("文件都在原位置"));

        let t = failure(Cause::Cancelled, true, &[]);
        assert_eq!(t.title, "已取消迁移，已经回退");
        assert!(t.text.contains("复制的部分已删除"));
    }

    #[test]
    fn folders_that_could_not_be_moved_back_are_named() {
        let t = failure(videos_failed(), true, &[("下载", r"D:\Users\me\Downloads")]);
        assert_eq!(t.title, "迁移没有完成，部分文件夹没能搬回");
        assert!(!t.text.contains("所有文件夹"), "{}", t.text);
        assert!(
            t.text.contains(r"下载（D:\Users\me\Downloads）"),
            "{}",
            t.text
        );
        assert!(t.text.contains("操作记录"));
        assert!(t.notice_text.contains("没能搬回"));
        assert!(!t.notice_text.contains("都在原位置"));

        let t = failure(Cause::Cancelled, true, &[("下载", r"D:\x")]);
        assert_eq!(t.title, "已取消迁移，部分文件夹没能搬回");
    }

    #[test]
    fn a_failure_before_copying_mentions_no_copy() {
        let t = failure(videos_failed(), false, &[]);
        assert!(!t.text.contains("复制"), "{}", t.text);
        let t = failure(Cause::NotStarted("操作记录读写失败。".into()), false, &[]);
        assert_eq!(t.title, "迁移没有开始");
        assert!(t.text.contains("没有改动任何文件"));
    }

    #[test]
    fn guides_split_into_steps_and_warnings() {
        let (steps, warnings) = split_guide(ChatApp::WeChat.guide().get(Lang::Zh), Lang::Zh);
        assert!(steps.len() >= 2, "{steps:?}");
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert!(warnings[0].starts_with("不要"));
        let (steps, warnings) = split_guide(ChatApp::Qq.guide().get(Lang::En), Lang::En);
        assert!(!steps.is_empty());
        assert!(warnings[0].starts_with("Do not"));
    }
}
