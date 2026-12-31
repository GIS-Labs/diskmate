//! The space map page: a treemap of a whole drive, coloured by the kind of
//! file that takes the space, with what the cleaning rules cover outlined
//! (see [`crate::treemap`]), and a panel with the details of the selected
//! block and the ten biggest items inside it.
//!
//! The drive's tree comes from the scan when it could read the master file
//! table, or from "Read all of C:" on the page. Everything here runs on the
//! UI thread except the reading, which runs on a worker thread.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::{Component, Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use diskmate_rules::{Lang, Resolved, Risk};
use diskmate_scan::{mft, CancelToken, DirTree, FileKind, KindSizes, NodeId, ScanError};
use slint::{ComponentHandle, ModelRc, Rgba8Pixel, SharedPixelBuffer, SharedString, VecModel};

use crate::exec::{t, Elevator};
use crate::findings::{format_bytes, shown_path, Category};
use crate::read_rights::{self, Access};
use crate::scan_job::{self, Drive};
use crate::treemap::{
    self, Block, Colours, FocusFile, Item, Kind, Palette, Params, Rect, NO_CLASS, NO_KIND,
};
use crate::{disks_page, elevated, when, AppWindow, MapLabel, MapPanel, MapRow, MapShare};

/// Page states, as `SpacePage.state`.
const EMPTY: i32 = 0;
const READING: i32 = 1;
const READY: i32 = 2;
const FAILED: i32 = 3;

/// The folder in focus lists its files one by one up to this many.
const MAX_FOCUS_FILES: u64 = 5_000;
/// At most this many names are drawn.
const MAX_LABELS: usize = 400;
/// The map is drawn again this long after the last size change.
const RESIZE_DELAY: Duration = Duration::from_millis(30);
/// Clicks this soon after going into a folder are ignored: they are the
/// rest of a double click on the map that was there before.
const CLICK_GRACE: Duration = Duration::from_millis(450);
/// Rows of the "biggest items" list.
const TOP_ROWS: usize = 10;
/// Width of the text in the details panel, logical pixels.
const PANEL_TEXT: f32 = 268.0;

/// A cleaning rule that covers folders of the map.
#[derive(Debug, Clone)]
pub struct RuleClass {
    pub id: String,
    pub name: String,
    pub category: Category,
}

/// A drive ready to be shown.
pub struct Data {
    tree: Arc<DirTree>,
    /// Rule class of every node.
    classes: Vec<u32>,
    /// Kind of file taking the most space in every node's subtree; empty
    /// when the reading did not record kinds.
    kinds: Vec<u8>,
    rules: Vec<RuleClass>,
    /// Rule class of paths rules match that are not folders of the tree
    /// (files such as `hiberfil.sys`), by [`scan_job::key`].
    file_rules: HashMap<String, u32>,
    from_mft: bool,
    /// Why the drive was read folder by folder, if it was for lack of
    /// rights: the hint under the toolbar says so.
    access: Access,
    elapsed: Duration,
    /// Whether the folders exist on this computer, so that the files of
    /// the folder in focus can be listed and dates looked up (not for
    /// made-up drives).
    real: bool,
}

impl Data {
    /// Colours `drive` by the rules in `resolved`. Forbidden rules colour
    /// nothing. Call it on a worker thread: it looks up every rule path.
    pub fn build(drive: Drive, resolved: &Resolved, lang: Lang) -> Data {
        let mut rules = Vec::new();
        let mut marks = Vec::new();
        let mut file_rules = HashMap::new();
        for rule in resolved.rules() {
            if rule.rule.risk == Risk::Forbidden || rule.paths.is_empty() {
                continue;
            }
            let class = rules.len() as u32;
            rules.push(RuleClass {
                id: rule.rule.id.clone(),
                name: rule.rule.name.get(lang).to_string(),
                category: Category::of(&rule.rule.group),
            });
            for path in &rule.paths {
                match drive.tree.find(path) {
                    Some(node) => marks.push((node.index(), class)),
                    None => {
                        file_rules.entry(scan_job::key(path)).or_insert(class);
                    }
                }
            }
        }
        Data::new(drive, rules, &marks, file_rules)
    }

    /// `marks` gives the rule class of matched folders (node index, class).
    pub fn new(
        drive: Drive,
        rules: Vec<RuleClass>,
        marks: &[(usize, u32)],
        file_rules: HashMap<String, u32>,
    ) -> Data {
        Data {
            classes: treemap::classify(&drive.tree, marks),
            kinds: treemap::dominant_kinds(&drive.tree),
            tree: drive.tree,
            rules,
            file_rules,
            from_mft: drive.from_mft,
            access: Access::Granted,
            elapsed: drive.elapsed,
            real: true,
        }
    }

    /// For a made-up drive: never looks at the real folders.
    pub fn made_up(mut self) -> Data {
        self.real = false;
        self
    }

    /// As if read folder by folder, as the user chose (for screenshots of
    /// the hint).
    pub fn walked(mut self) -> Data {
        self.from_mft = false;
        self.access = Access::Skipped;
        self
    }

    /// Records why the drive was read the way it was.
    pub fn with_access(mut self, access: Access) -> Data {
        self.access = access;
        self
    }

    fn colours(&self) -> Colours<'_> {
        Colours {
            classes: &self.classes,
            kinds: &self.kinds,
        }
    }

    fn rule(&self, class: u32) -> Option<&RuleClass> {
        (class != NO_CLASS)
            .then(|| self.rules.get(class as usize))
            .flatten()
    }
}

/// Everything the page shows; lives on the UI thread.
struct Map {
    lang: Lang,
    exclude_dirs: Vec<PathBuf>,
    data: Option<Rc<Data>>,
    /// From the drive's root down to the folder in focus.
    stack: Vec<NodeId>,
    /// Files of the folder in focus, when listed one by one.
    files: Option<Vec<FocusFile>>,
    blocks: Vec<Block>,
    /// Levels shown.
    depth: u16,
    /// Map size in logical pixels and the theme it was drawn for.
    size: (f32, f32),
    dark: bool,
    /// Size, theme and levels of the image on screen, to skip needless
    /// redraws.
    drawn: Option<(f32, f32, bool, f32, u16)>,
    hovered: Option<usize>,
    /// What the details panel shows; `None` for the folder in focus.
    selected: Option<Kind>,
    /// The rows of the "biggest" list.
    rows: Vec<Item>,
    /// When the focus last moved down by a click.
    entered_at: Option<Instant>,
    /// Space by kind of folders already looked at.
    kind_cache: HashMap<NodeId, KindSizes>,
    /// Rules that found something in the last scan: their blocks get a
    /// "Clean" button.
    with_findings: HashSet<String>,
    timer: slint::Timer,
    cancel: Option<CancelToken>,
    /// The folder to show once the reading under way is done.
    target: Option<PathBuf>,
}

thread_local! {
    static MAP: RefCell<Option<Map>> = const { RefCell::new(None) };
}

fn with_map<R>(f: impl FnOnce(&mut Map) -> R) -> Option<R> {
    MAP.with(|map| map.borrow_mut().as_mut().map(f))
}

/// Wires up the page's callbacks. "Clean" (`map-rule`) is wired in
/// `ui.rs`, which knows the findings.
pub fn install(window: &AppWindow, lang: Lang, exclude_dirs: Vec<PathBuf>) {
    MAP.with(|map| {
        *map.borrow_mut() = Some(Map {
            lang,
            exclude_dirs,
            data: None,
            stack: Vec::new(),
            files: None,
            blocks: Vec::new(),
            depth: treemap::DEFAULT_DEPTH,
            size: (0.0, 0.0),
            dark: true,
            drawn: None,
            hovered: None,
            selected: None,
            rows: Vec::new(),
            entered_at: None,
            kind_cache: HashMap::new(),
            with_findings: HashSet::new(),
            timer: slint::Timer::default(),
            cancel: None,
            target: None,
        })
    });
    window.set_map_labels(ModelRc::new(VecModel::<MapLabel>::default()));
    let panel = window.global::<MapPanel>();
    panel.set_depth(i32::from(treemap::DEFAULT_DEPTH));
    panel.set_max_depth(i32::from(treemap::MAX_DEPTH));
    let names: Vec<SharedString> = FileKind::ALL
        .iter()
        .map(|&k| kind_name(k, lang).into())
        .collect();
    panel.set_kind_names(ModelRc::new(VecModel::from(names)));

    let weak = window.as_weak();
    window.on_map_read(move || {
        if let Some(w) = weak.upgrade() {
            read(&w, crate::ui::system_root());
        }
    });
    window.on_map_cancel(|| {
        with_map(|m| {
            if let Some(cancel) = &m.cancel {
                cancel.cancel();
            }
        });
    });
    let weak = window.as_weak();
    window.on_map_resized(move |width, height, dark| {
        let weak = weak.clone();
        with_map(|m| {
            m.size = (width, height);
            m.dark = dark;
            // Resizing the window sends many sizes; draw the last one.
            m.timer
                .start(slint::TimerMode::SingleShot, RESIZE_DELAY, move || {
                    if let Some(w) = weak.upgrade() {
                        redraw(&w, false);
                    }
                });
        });
    });
    let weak = window.as_weak();
    window.on_map_hovered(move |x, y| {
        if let Some(w) = weak.upgrade() {
            hover(&w, x, y);
        }
    });
    let weak = window.as_weak();
    window.on_map_left(move || {
        if let Some(w) = weak.upgrade() {
            with_map(|m| m.hovered = None);
            w.set_map_hover(false);
            w.set_map_tip_hint(SharedString::new());
        }
    });
    let weak = window.as_weak();
    window.on_map_clicked(move |x, y| {
        if let Some(w) = weak.upgrade() {
            click(&w, x, y, false);
        }
    });
    let weak = window.as_weak();
    panel.on_double_clicked(move |x, y| {
        if let Some(w) = weak.upgrade() {
            click(&w, x, y, true);
        }
    });
    let weak = window.as_weak();
    window.on_map_up(move || {
        if let Some(w) = weak.upgrade() {
            go_to(&w, |stack| stack.len().saturating_sub(1));
        }
    });
    let weak = window.as_weak();
    window.on_map_crumb(move |i| {
        if let Some(w) = weak.upgrade() {
            go_to(&w, |_| i.max(0) as usize + 1);
        }
    });
    let weak = window.as_weak();
    panel.on_depth_changed(move |depth| {
        if let Some(w) = weak.upgrade() {
            let depth = depth.clamp(1, i32::from(treemap::MAX_DEPTH)) as u16;
            let changed = with_map(|m| std::mem::replace(&mut m.depth, depth) != depth);
            w.global::<MapPanel>().set_depth(i32::from(depth));
            if changed == Some(true) {
                redraw(&w, true);
            }
        }
    });
    let weak = window.as_weak();
    panel.on_row_hovered(move |row| {
        if let Some(w) = weak.upgrade() {
            mark_row(&w, row);
        }
    });
    let weak = window.as_weak();
    panel.on_row_clicked(move |row| {
        if let Some(w) = weak.upgrade() {
            let kind =
                with_map(|m| m.rows.get(usize::try_from(row).ok()?).map(|r| r.kind)).flatten();
            if let Some(kind) = kind {
                select(&w, Some(kind));
            }
        }
    });
    let weak = window.as_weak();
    panel.on_enter(move || {
        if let Some(w) = weak.upgrade() {
            enter_selected(&w);
        }
    });
    panel.on_open(|| {
        if let Some(path) = with_map(|m| selected_path(m)).flatten() {
            crate::ui::show_in_explorer(&path);
        }
    });
    let weak = window.as_weak();
    panel.on_authorize(move || {
        if let Some(w) = weak.upgrade() {
            authorize(&w);
        }
    });
}

/// Shows a newly read drive, from the root.
pub fn set_data(w: &AppWindow, data: Data) {
    let lang = with_map(|m| m.lang).unwrap_or(Lang::En);
    let root = data.tree.node(data.tree.root()).total;
    w.set_map_summary(summary(&data, lang).into());
    let (note, offer) = walk_note(&data, lang);
    tracing::info!(
        folders = data.tree.len(),
        files = root.files,
        bytes = root.allocated,
        rules = data.rules.len(),
        from_mft = data.from_mft,
        kinds = !data.kinds.is_empty(),
        "space map ready"
    );
    with_map(|m| {
        m.stack = vec![data.tree.root()];
        m.data = Some(Rc::new(data));
        m.files = None;
        m.drawn = None;
        m.kind_cache.clear();
    });
    let panel = w.global::<MapPanel>();
    panel.set_walk_note(note.into());
    panel.set_offer_authorize(offer);
    panel.set_authorizing(false);
    focus_changed(w);
    w.set_map_state(READY);
}

/// "This time every folder was read in turn, which took 93.9 s": shown
/// when the drive was not read from its MFT for lack of rights, and
/// whether to offer "Authorize and read again" (only when the user chose
/// to read folder by folder, not after a refused UAC prompt).
fn walk_note(data: &Data, lang: Lang) -> (String, bool) {
    if data.from_mft || (data.real && read_rights::has_rights()) {
        return (String::new(), false);
    }
    let seconds = data.elapsed.as_secs_f32();
    match (data.access, lang) {
        (Access::Granted, _) => (String::new(), false),
        (Access::Skipped, Lang::Zh) => (
            format!("这次逐个文件夹读取用了 {seconds:.1} 秒。授权后改读主文件表（MFT），几秒就能读完。"),
            true,
        ),
        (Access::Skipped, Lang::En) => (
            format!("Reading every folder in turn took {seconds:.1} s this time. With administrator rights the master file table is read instead, in seconds."),
            true,
        ),
        (Access::Refused, Lang::Zh) => (
            format!("没有获得管理员授权（Windows 的授权提示被拒绝或关闭），所以改为逐个文件夹读取，用了 {seconds:.1} 秒。"),
            false,
        ),
        (Access::Refused, Lang::En) => (
            format!("No administrator rights were granted (the Windows prompt was refused or closed), so every folder was read in turn, in {seconds:.1} s."),
            false,
        ),
    }
}

/// Folders the next reading of the drive skips (changed in Settings).
pub fn set_excludes(dirs: Vec<PathBuf>) {
    with_map(|m| m.exclude_dirs = dirs);
}

/// Rules that found something in the last scan.
pub fn set_findings<'a>(w: &AppWindow, ids: impl IntoIterator<Item = &'a str>) {
    let ids: HashSet<String> = ids.into_iter().map(str::to_string).collect();
    with_map(|m| m.with_findings = ids);
    redraw(w, true);
}

/// The rule behind a "Clean" button.
pub fn rule_id(class: i32) -> Option<String> {
    with_map(|m| {
        let data = m.data.as_ref()?;
        Some(data.rules.get(usize::try_from(class).ok()?)?.id.clone())
    })
    .flatten()
}

fn summary(data: &Data, lang: Lang) -> String {
    let root = data.tree.node(data.tree.root());
    let drive = shown_path(Path::new(&root.name));
    let letter = drive.trim_end_matches(['\\', ':']);
    let seconds = data.elapsed.as_secs_f32();
    let how = match (lang, data.from_mft) {
        (Lang::Zh, true) => "读主文件表",
        (Lang::Zh, false) => "逐个文件夹读取",
        (Lang::En, true) => "from the MFT",
        (Lang::En, false) => "folder by folder",
    };
    match lang {
        Lang::Zh => format!(
            "整个 {letter} 盘 {} · {} 个文件夹 · {} 个文件 · 用时 {seconds:.1} 秒（{how}）",
            format_bytes(root.total.allocated),
            count(data.tree.len() as u64, lang),
            count(root.total.files, lang),
        ),
        Lang::En => format!(
            "All of {letter}: {} · {} folders · {} files · read in {seconds:.1} s ({how})",
            format_bytes(root.total.allocated),
            count(data.tree.len() as u64, lang),
            count(root.total.files, lang),
        ),
    }
}

/// A count as people read it: `41.2 万` in Chinese, `412,345` in English.
pub fn count(n: u64, lang: Lang) -> String {
    match lang {
        Lang::Zh if n >= 100_000_000 => format!("{:.1} 亿", n as f64 / 1e8),
        Lang::Zh if n >= 10_000 => format!("{:.1} 万", n as f64 / 1e4),
        Lang::Zh => n.to_string(),
        Lang::En => {
            let digits = n.to_string();
            let mut out = String::new();
            for (i, c) in digits.chars().enumerate() {
                if i > 0 && (digits.len() - i) % 3 == 0 {
                    out.push(',');
                }
                out.push(c);
            }
            out
        }
    }
}

/// The name of a kind of file, as the legend shows it.
pub fn kind_name(kind: FileKind, lang: Lang) -> &'static str {
    match (kind, lang) {
        (FileKind::Video, Lang::Zh) => "视频",
        (FileKind::Image, Lang::Zh) => "图片",
        (FileKind::Audio, Lang::Zh) => "音频",
        (FileKind::Archive, Lang::Zh) => "压缩包和镜像",
        (FileKind::Installer, Lang::Zh) => "安装包",
        (FileKind::Program, Lang::Zh) => "程序",
        (FileKind::Cache, Lang::Zh) => "缓存和临时文件",
        (FileKind::Document, Lang::Zh) => "文档",
        (FileKind::Other, Lang::Zh) => "其他",
        (FileKind::Video, Lang::En) => "Video",
        (FileKind::Image, Lang::En) => "Images",
        (FileKind::Audio, Lang::En) => "Audio",
        (FileKind::Archive, Lang::En) => "Archives and disk images",
        (FileKind::Installer, Lang::En) => "Installers",
        (FileKind::Program, Lang::En) => "Programs",
        (FileKind::Cache, Lang::En) => "Caches and temp files",
        (FileKind::Document, Lang::En) => "Documents",
        (FileKind::Other, Lang::En) => "Other",
    }
}

/// Moves the focus to `stack[..keep(stack)]`.
fn go_to(w: &AppWindow, keep: impl FnOnce(&[NodeId]) -> usize) {
    let changed = with_map(|m| {
        let keep = keep(&m.stack).clamp(1, m.stack.len().max(1));
        if keep >= m.stack.len() {
            return false;
        }
        m.stack.truncate(keep);
        true
    });
    if changed == Some(true) {
        focus_changed(w);
    }
}

/// The breadcrumbs, the files of the new focus and the map.
fn focus_changed(w: &AppWindow) {
    let Some((crumbs, size)) = with_map(|m| {
        let data = m.data.clone()?;
        let focus = *m.stack.last()?;
        m.files = focus_files(&data, focus);
        m.drawn = None;
        m.selected = None;
        let crumbs: Vec<SharedString> = m
            .stack
            .iter()
            .map(|&id| {
                let name = data.tree.node(id).name.to_string_lossy().to_string();
                if id == data.tree.root() {
                    shown_path(Path::new(&name)).into()
                } else {
                    name.into()
                }
            })
            .collect();
        Some((crumbs, data.tree.node(focus).total.allocated))
    })
    .flatten() else {
        return;
    };
    w.set_map_crumbs(ModelRc::new(VecModel::from(crumbs)));
    w.set_map_focus_size(format_bytes(size).into());
    redraw(w, true);
}

/// Lists the files directly in `dir` so that each gets its own block; their
/// on-disk size is shared out by length. `None` for folders with too many
/// files, or none, or that cannot be read.
fn focus_files(data: &Data, dir: NodeId) -> Option<Vec<FocusFile>> {
    let own = data.tree.node(dir).own;
    if !data.real || own.files == 0 || own.files > MAX_FOCUS_FILES {
        return None;
    }
    let path = data.tree.path(dir);
    let mut files: Vec<(String, u64, u32, Option<u64>)> = Vec::new();
    for entry in std::fs::read_dir(&path).ok()? {
        let Ok(entry) = entry else { continue };
        let Ok(meta) = entry.metadata() else { continue };
        if !meta.is_file() {
            continue;
        }
        let class = data
            .file_rules
            .get(&scan_job::key(&entry.path()))
            .copied()
            .unwrap_or(NO_CLASS);
        files.push((
            entry.file_name().to_string_lossy().to_string(),
            meta.len(),
            class,
            meta.modified().ok().and_then(millis),
        ));
    }
    let lengths: u64 = files.iter().map(|f| f.1).sum();
    if files.is_empty() || lengths == 0 {
        return None;
    }
    let share = own.allocated as f64 / lengths as f64;
    Some(
        files
            .into_iter()
            .map(|(name, size, class, modified_ms)| FocusFile {
                file_kind: FileKind::of_name(name.as_ref()) as u8,
                name,
                size,
                area: (size as f64 * share).round() as u64,
                class,
                modified_ms,
            })
            .collect(),
    )
}

fn millis(time: SystemTime) -> Option<u64> {
    u64::try_from(time.duration_since(UNIX_EPOCH).ok()?.as_millis()).ok()
}

/// Lays out and draws the map, unless the same size, theme and levels are
/// already on screen (`force` draws anyway).
fn redraw(w: &AppWindow, force: bool) {
    let scale = w.window().scale_factor();
    let Some(Some((labels, image))) = with_map(|m| {
        let data = m.data.clone()?;
        let (width, height) = m.size;
        if width < 1.0 || height < 1.0 {
            return None;
        }
        let key = (width, height, m.dark, scale, m.depth);
        if !force && m.drawn == Some(key) {
            return None;
        }
        m.drawn = Some(key);
        let focus = *m.stack.last()?;
        let started = Instant::now();
        m.blocks = treemap::layout(
            &data.tree,
            focus,
            &data.colours(),
            m.files.as_deref(),
            Rect::new(0.0, 0.0, width, height),
            &Params {
                depth: m.depth,
                ..Params::default()
            },
        );
        let laid_out = started.elapsed();
        let (pw, ph) = (
            (width * scale).round() as u32,
            (height * scale).round() as u32,
        );
        let pixels = treemap::render(&m.blocks, pw, ph, scale, &Palette::new(m.dark));
        let mut buffer = SharedPixelBuffer::<Rgba8Pixel>::new(pw, ph);
        buffer.make_mut_bytes().copy_from_slice(&pixels.rgba);
        let drawn = started.elapsed();
        tracing::info!(
            folders = data.tree.len(),
            blocks = m.blocks.len(),
            depth = m.depth,
            width = pw,
            height = ph,
            layout_ms = laid_out.as_secs_f64() * 1000.0,
            draw_ms = (drawn - laid_out).as_secs_f64() * 1000.0,
            "space map drawn"
        );
        let labels = labels(m, &data);
        m.hovered = None;
        Some((labels, slint::Image::from_rgba8(buffer)))
    }) else {
        return;
    };
    w.set_map_image(image);
    w.set_map_labels(ModelRc::new(VecModel::from(labels)));
    w.set_map_hover(false);
    w.set_map_tip_hint(SharedString::new());
    w.global::<MapPanel>().set_mark(false);
    show_details(w);
}

/// The name of a block or item.
fn name(m: &Map, data: &Data, kind: &Kind) -> String {
    match kind {
        Kind::Dir(id) => data.tree.node(*id).name.to_string_lossy().to_string(),
        Kind::Files { count: n, .. } => match m.lang {
            Lang::Zh => format!("{} 个文件", count(*n, m.lang)),
            Lang::En => format!("{} files", count(*n, m.lang)),
        },
        Kind::File { file, .. } => m
            .files
            .as_ref()
            .and_then(|f| f.get(*file))
            .map(|f| f.name.clone())
            .unwrap_or_default(),
        Kind::Other { count: n, .. } => match m.lang {
            Lang::Zh => format!("其他 {n} 项"),
            Lang::En => format!("{n} more"),
        },
    }
}

/// The size shown for a block or item: a file's own length, else its
/// share.
fn size(m: &Map, kind: &Kind, share: u64) -> u64 {
    match kind {
        Kind::File { file, .. } => m
            .files
            .as_ref()
            .and_then(|f| f.get(*file))
            .map_or(share, |f| f.size),
        _ => share,
    }
}

/// Names and sizes on the blocks that have room for both: folders with a
/// name strip get them on one line in it, other blocks on two lines.
/// Long names keep their start and end.
fn labels(m: &Map, data: &Data) -> Vec<MapLabel> {
    m.blocks
        .iter()
        .filter(|b| b.label)
        .filter_map(|b| {
            let full = name(m, data, &b.kind);
            let size_text = format_bytes(size(m, &b.kind, b.size));
            let room = b.rect.w - 14.0;
            // "1653 files" shortened would read as another number: whole
            // or not at all.
            let min_chars = match b.kind {
                Kind::Files { .. } | Kind::Other { .. } => full.chars().count(),
                _ => 4,
            };
            let name = if b.header {
                // Name, a gap, the size.
                treemap::fit_middle(
                    &full,
                    room - treemap::text_width(&size_text) - 8.0,
                    min_chars,
                )?
            } else {
                if treemap::text_width(&size_text) > room {
                    return None;
                }
                treemap::fit_middle(&full, room, min_chars)?
            };
            Some(MapLabel {
                x: b.rect.x,
                y: b.rect.y,
                w: b.rect.w,
                h: b.rect.h,
                header: b.header,
                name: name.into(),
                size: size_text.into(),
            })
        })
        .take(MAX_LABELS)
        .collect()
}

/// The full path a block or item stands for, as shown.
fn shown(m: &Map, data: &Data, kind: &Kind) -> String {
    let lang = m.lang;
    match kind {
        Kind::Dir(id) => shown_path(&data.tree.path(*id)),
        Kind::Files { dir, .. } => match lang {
            Lang::Zh => format!("{} 里的文件", shown_path(&data.tree.path(*dir))),
            Lang::En => format!("Files in {}", shown_path(&data.tree.path(*dir))),
        },
        Kind::File { dir, .. } => shown_path(&data.tree.path(*dir).join(name(m, data, kind))),
        Kind::Other { dir, count: n } => match lang {
            Lang::Zh => format!("{} 里 {n} 个较小的项", shown_path(&data.tree.path(*dir))),
            Lang::En => format!("{n} smaller items in {}", shown_path(&data.tree.path(*dir))),
        },
    }
}

/// Space by kind of what `kind` stands for, if known.
fn kinds_of(m: &mut Map, data: &Data, kind: &Kind) -> Option<KindSizes> {
    if data.kinds.is_empty() {
        return None;
    }
    match kind {
        Kind::Dir(id) => Some(
            *m.kind_cache
                .entry(*id)
                .or_insert_with(|| treemap::subtree_kinds(&data.tree, *id)),
        ),
        Kind::Files { dir, .. } => Some(data.tree.kinds(*dir)),
        Kind::File { file, .. } => {
            let f = m.files.as_ref()?.get(*file)?;
            let mut k = KindSizes::default();
            k.add(
                FileKind::from_index(usize::from(f.file_kind))?,
                f.size.max(1),
            );
            Some(k)
        }
        Kind::Other { .. } => None,
    }
}

/// "Mostly video (62 %)".
fn kind_line(kinds: &KindSizes, lang: Lang) -> String {
    let ranked = kinds.ranked();
    let total: u64 = ranked.iter().map(|r| r.1).sum();
    let Some(&(kind, bytes)) = ranked.first() else {
        return String::new();
    };
    let percent = (bytes as f64 * 100.0 / total.max(1) as f64).round();
    match lang {
        Lang::Zh => format!("主要是{}（{percent:.0}%）", kind_name(kind, lang)),
        Lang::En => format!(
            "Mostly {} ({percent:.0} %)",
            kind_name(kind, lang).to_lowercase()
        ),
    }
}

/// When the file or folder changed last, looked up on disk.
fn modified(m: &Map, data: &Data, kind: &Kind) -> Option<String> {
    if !data.real {
        return None;
    }
    let ms = match kind {
        Kind::Dir(id) => millis(
            std::fs::metadata(data.tree.path(*id))
                .ok()?
                .modified()
                .ok()?,
        )?,
        Kind::File { file, .. } => m.files.as_ref()?.get(*file)?.modified_ms?,
        _ => return None,
    };
    let now = millis(SystemTime::now())?;
    let when = when::day_time(ms, now, m.lang);
    Some(match m.lang {
        Lang::Zh => format!("修改于 {when}"),
        Lang::En => format!("Changed {when}"),
    })
}

/// "1.2 GB · 3,456 files".
fn size_line(m: &Map, data: &Data, kind: &Kind, share: u64) -> String {
    let mut text = format_bytes(size(m, kind, share));
    let files = match kind {
        Kind::Dir(id) => Some(data.tree.node(*id).total.files),
        Kind::Files { count: n, .. } => Some(*n),
        _ => None,
    };
    if let Some(files) = files {
        text.push_str(&match m.lang {
            Lang::Zh => format!(" · {} 个文件", count(files, m.lang)),
            Lang::En => format!(" · {} files", count(files, m.lang)),
        });
    }
    text
}

fn hover(w: &AppWindow, x: f32, y: f32) {
    w.set_map_tip_x(x);
    w.set_map_tip_y(y);
    let i = with_map(|m| treemap::hit(&m.blocks, x, y)).flatten();
    show_tip(w, i);
}

/// What the tooltip of a block says.
struct Tip {
    rect: Rect,
    path: String,
    size: String,
    time: String,
    kind: String,
    file_kind: i32,
    rule: Option<(String, i32)>,
    hint: String,
}

/// Outlines block `i` and shows its tooltip; `None` hides them.
fn show_tip(w: &AppWindow, i: Option<usize>) {
    let shown_tip = with_map(|m| {
        let data = m.data.clone()?;
        if i == m.hovered {
            return None;
        }
        m.hovered = i;
        let Some(i) = i else {
            return Some(None);
        };
        let block = m.blocks[i].clone();
        let lang = m.lang;
        let kinds = kinds_of(m, &data, &block.kind);
        let rule = data
            .rule(block.class)
            .filter(|_| !matches!(block.kind, Kind::Other { .. }));
        let hint = match (block.more, block.enterable(&data.tree)) {
            (true, _) => t(lang, "单击进入", "Click to go in"),
            (false, true) => t(
                lang,
                "单击查看详情，双击进入",
                "Click for details, double-click to go in",
            ),
            (false, false) => t(lang, "单击查看详情", "Click for details"),
        };
        Some(Some(Tip {
            rect: block.rect,
            path: shown(m, &data, &block.kind),
            size: size_line(m, &data, &block.kind, block.size),
            time: modified(m, &data, &block.kind).unwrap_or_default(),
            kind: kinds.map(|k| kind_line(&k, lang)).unwrap_or_default(),
            file_kind: i32::from(block.file_kind),
            rule: rule.map(|r| {
                let text = match lang {
                    Lang::Zh => format!("清理规则：{}", r.name),
                    Lang::En => format!("Cleaning rule: {}", r.name),
                };
                (text, r.category.index() as i32)
            }),
            hint: hint.to_string(),
        }))
    })
    .flatten();
    let Some(tip) = shown_tip else { return };
    match tip {
        None => {
            w.set_map_hover(false);
            w.set_map_tip_hint(SharedString::new());
        }
        Some(tip) => {
            w.set_map_hover_x(tip.rect.x);
            w.set_map_hover_y(tip.rect.y);
            w.set_map_hover_w(tip.rect.w);
            w.set_map_hover_h(tip.rect.h);
            w.set_map_tip_path(tip.path.into());
            w.set_map_tip_size(tip.size.into());
            let panel = w.global::<MapPanel>();
            panel.set_tip_time(tip.time.into());
            panel.set_tip_kind(tip.kind.into());
            panel.set_tip_file_kind(if tip.file_kind == i32::from(NO_KIND) {
                -1
            } else {
                tip.file_kind
            });
            let (rule, category) = tip.rule.unwrap_or_default();
            w.set_map_tip_rule(rule.into());
            w.set_map_tip_category(category);
            w.set_map_tip_hint(tip.hint.into());
            w.set_map_hover(true);
        }
    }
}

/// Selects `kind` (`None`: the folder in focus) for the details panel.
fn select(w: &AppWindow, kind: Option<Kind>) {
    with_map(|m| m.selected = kind);
    show_details(w);
}

/// The block on the map that stands for `kind`.
fn block_of(m: &Map, kind: &Kind) -> Option<usize> {
    m.blocks.iter().position(|b| b.kind == *kind)
}

/// Fills the details panel: the selected block (or the folder in focus),
/// its kinds of files, its rule, and the biggest items inside it.
fn show_details(w: &AppWindow) {
    struct Details {
        name: String,
        path: String,
        size: String,
        time: String,
        file_kind: i32,
        shares: Vec<MapShare>,
        rule: String,
        category: i32,
        clean: i32,
        can_enter: bool,
        can_open: bool,
        is_focus: bool,
        outline: Option<Rect>,
        list_title: String,
        rows: Vec<MapRow>,
    }
    let details = with_map(|m| {
        let data = m.data.clone()?;
        let focus = *m.stack.last()?;
        let lang = m.lang;
        let selected = m.selected.unwrap_or(Kind::Dir(focus));
        let block = block_of(m, &selected);
        let share = match selected {
            Kind::Dir(id) => data.tree.node(id).total.allocated,
            Kind::Files { dir, .. } => data.tree.node(dir).own.allocated,
            _ => block.map_or(0, |b| m.blocks[b].size),
        };
        let class = match selected {
            Kind::Dir(id) => data.classes.get(id.index()).copied().unwrap_or(NO_CLASS),
            _ => block.map_or(NO_CLASS, |b| m.blocks[b].class),
        };
        let kinds = kinds_of(m, &data, &selected);
        let file_kind = kinds
            .as_ref()
            .map_or(NO_KIND, treemap::kind_of);
        let shares = kinds.map(|k| shares(&k, lang)).unwrap_or_default();
        let rule = data.rule(class).filter(|_| !matches!(selected, Kind::Other { .. }));
        let clean = rule
            .filter(|r| m.with_findings.contains(&r.id))
            .map_or(-1, |_| class as i32);
        let path = shown(m, &data, &selected);
        // The list: inside the selected folder, else inside the focus.
        let list_dir = match selected {
            Kind::Dir(id) => id,
            _ => focus,
        };
        let files = (list_dir == focus).then_some(m.files.as_deref()).flatten();
        let list_class = data.classes.get(list_dir.index()).copied().unwrap_or(NO_CLASS);
        let mut rows = treemap::items(&data.tree, list_dir, &data.colours(), list_class, files, 0.0);
        rows.truncate(TOP_ROWS);
        let biggest = rows.first().map_or(1, |r| r.size.max(1));
        let list = rows
            .iter()
            .map(|r| {
                let full = name(m, &data, &r.kind);
                MapRow {
                    name: treemap::fit_middle(&full, 150.0, 4)
                        .unwrap_or(full)
                        .into(),
                    size: format_bytes(size(m, &r.kind, r.size)).into(),
                    bar: (r.size as f64 / biggest as f64) as f32,
                    kind: if r.file_kind == NO_KIND {
                        -1
                    } else {
                        i32::from(r.file_kind)
                    },
                    cleanable: r.class != NO_CLASS && r.class != list_class,
                    selected: m.selected == Some(r.kind),
                }
            })
            .collect();
        let list_name = name(m, &data, &Kind::Dir(list_dir));
        let list_name = if list_dir == data.tree.root() {
            shown_path(Path::new(&list_name))
        } else {
            list_name
        };
        let list_name = treemap::fit_middle(&list_name, 120.0, 4).unwrap_or(list_name);
        let list_title = match lang {
            Lang::Zh => format!("「{list_name}」里最大的 {} 个", rows.len()),
            Lang::En => format!("Biggest {} in {list_name}", rows.len()),
        };
        m.rows = rows;
        let full_name = if selected == Kind::Dir(data.tree.root()) {
            shown_path(&data.tree.path(data.tree.root()))
        } else {
            name(m, &data, &selected)
        };
        // A drive's root: the name says it all.
        let path = if path == full_name {
            String::new()
        } else {
            fit_path(&path)
        };
        Some(Details {
            name: full_name,
            path,
            size: size_line(m, &data, &selected, share),
            time: modified(m, &data, &selected).unwrap_or_default(),
            file_kind: if file_kind == NO_KIND {
                -1
            } else {
                i32::from(file_kind)
            },
            shares,
            rule: rule.map(|r| r.name.clone()).unwrap_or_default(),
            category: rule.map_or(-1, |r| r.category.index() as i32),
            clean,
            can_enter: matches!(selected, Kind::Dir(id) if id != focus && treemap::enterable(&data.tree, id)),
            can_open: data.real && !matches!(selected, Kind::Other { .. }),
            is_focus: selected == Kind::Dir(focus),
            outline: m.selected.and(block).map(|b| m.blocks[b].rect),
            list_title,
            rows: list,
        })
    })
    .flatten();
    let Some(d) = details else { return };
    let p = w.global::<MapPanel>();
    p.set_name(d.name.into());
    p.set_path(d.path.into());
    p.set_size(d.size.into());
    p.set_time(d.time.into());
    p.set_file_kind(d.file_kind);
    let (legend, legend_2) = legend(&d.shares);
    p.set_shares(ModelRc::new(VecModel::from(d.shares)));
    p.set_legend(ModelRc::new(VecModel::from(legend)));
    p.set_legend_2(ModelRc::new(VecModel::from(legend_2)));
    p.set_rule(d.rule.into());
    p.set_category(d.category);
    p.set_clean_class(d.clean);
    p.set_can_enter(d.can_enter);
    p.set_can_open(d.can_open);
    p.set_is_focus(d.is_focus);
    match d.outline {
        Some(r) => {
            p.set_sel_x(r.x);
            p.set_sel_y(r.y);
            p.set_sel_w(r.w);
            p.set_sel_h(r.h);
            p.set_sel(true);
        }
        None => p.set_sel(false),
    }
    p.set_list_title(d.list_title.into());
    p.set_rows(ModelRc::new(VecModel::from(d.rows)));
}

/// A path for the details panel: whole when it fits on two lines, else
/// its start and end.
fn fit_path(path: &str) -> String {
    // Cascadia Mono 12 px: about 7.2 px a character, wide ones double.
    let per_line = (PANEL_TEXT / 7.2) as usize;
    let budget = per_line * 2 - 2;
    let width = |c: char| if (c as u32) < 0x1100 { 1 } else { 2 };
    let total: usize = path.chars().map(width).sum();
    if total <= budget {
        return path.to_string();
    }
    let chars: Vec<char> = path.chars().collect();
    let mut head = String::new();
    let mut used = 0;
    for &c in &chars {
        if used + width(c) > budget * 2 / 5 {
            break;
        }
        used += width(c);
        head.push(c);
    }
    let mut tail = Vec::new();
    for &c in chars.iter().rev() {
        if used + width(c) > budget - 1 {
            break;
        }
        used += width(c);
        tail.push(c);
    }
    tail.reverse();
    format!("{head}…{}", tail.into_iter().collect::<String>())
}

/// The kinds of files as parts of a bar, largest first; small ones are
/// merged into "other".
fn shares(kinds: &KindSizes, lang: Lang) -> Vec<MapShare> {
    let ranked = kinds.ranked();
    let total: u64 = ranked.iter().map(|r| r.1).sum();
    if total == 0 {
        return Vec::new();
    }
    let mut out: Vec<MapShare> = Vec::new();
    let mut rest = 0u64;
    for (i, &(kind, bytes)) in ranked.iter().enumerate() {
        let share = bytes as f64 / total as f64;
        if i < 3 && share >= 0.02 && kind != FileKind::Other {
            out.push(MapShare {
                kind: kind.index() as i32,
                share: share as f32,
                text: format!("{} {:.0}%", kind_name(kind, lang), share * 100.0).into(),
            });
        } else {
            rest += bytes;
        }
    }
    if rest > 0 {
        let share = rest as f64 / total as f64;
        out.push(MapShare {
            kind: FileKind::Other.index() as i32,
            share: share as f32,
            text: format!("{} {:.0}%", kind_name(FileKind::Other, lang), share * 100.0).into(),
        });
    }
    out
}

/// The parts of the bar named under it, in order, on up to two lines: as
/// many as fit on the first line, then on the second. Two lines leave room
/// for the longer English names ("Archives and disk images").
fn legend(shares: &[MapShare]) -> (Vec<MapShare>, Vec<MapShare>) {
    let line = |parts: &[MapShare]| -> Vec<MapShare> {
        let mut used = 0.0;
        parts
            .iter()
            .take_while(|part| {
                // Swatch and gap, the text at 11 px, the gap to the next.
                used += 12.0 + treemap::text_width(&part.text) * 11.0 / 12.0 + 12.0;
                used <= PANEL_TEXT + 12.0
            })
            .cloned()
            .collect()
    };
    let first = line(shares);
    let second = line(&shares[first.len()..]);
    (first, second)
}

/// Outlines the block of list row `row` on the map (-1: none).
fn mark_row(w: &AppWindow, row: i32) {
    let rect = with_map(|m| {
        let item = m.rows.get(usize::try_from(row).ok()?)?;
        let b = block_of(m, &item.kind)?;
        Some(m.blocks[b].rect)
    })
    .flatten();
    let p = w.global::<MapPanel>();
    match rect {
        Some(r) => {
            p.set_mark_x(r.x);
            p.set_mark_y(r.y);
            p.set_mark_w(r.w);
            p.set_mark_h(r.h);
            p.set_mark(true);
        }
        None => p.set_mark(false),
    }
}

/// Where "Open in Explorer" goes for the selection.
fn selected_path(m: &Map) -> Option<PathBuf> {
    let data = m.data.as_ref()?;
    let focus = *m.stack.last()?;
    match m.selected.unwrap_or(Kind::Dir(focus)) {
        Kind::Dir(id) => Some(data.tree.path(id)),
        Kind::Files { dir, .. } | Kind::Other { dir, .. } => Some(data.tree.path(dir)),
        Kind::File { dir, file } => {
            let name = &m.files.as_ref()?.get(file)?.name;
            Some(data.tree.path(dir).join(name))
        }
    }
}

/// Goes into the selected folder.
fn enter_selected(w: &AppWindow) {
    let entered = with_map(|m| {
        let data = m.data.clone()?;
        let focus = *m.stack.last()?;
        let Some(Kind::Dir(target)) = m.selected else {
            return None;
        };
        // The folders from below the focus down to the target.
        let mut path = vec![target];
        let mut at = target;
        while let Some(parent) = data.tree.node(at).parent {
            if parent == focus {
                break;
            }
            path.push(parent);
            at = parent;
        }
        if data.tree.node(at).parent != Some(focus) {
            return None;
        }
        path.reverse();
        m.stack.extend(path);
        Some(())
    })
    .flatten();
    if entered.is_some() {
        focus_changed(w);
    }
}

/// A click on the map: a textured block (more inside) is entered, others
/// are selected; a double click goes into the folder clicked.
fn click(w: &AppWindow, x: f32, y: f32, double: bool) {
    enum Then {
        Enter,
        Select(Kind),
    }
    let then = with_map(|m| {
        if m.entered_at.is_some_and(|t| t.elapsed() < CLICK_GRACE) {
            return None;
        }
        let data = m.data.clone()?;
        let i = treemap::hit(&m.blocks, x, y)?;
        let block = &m.blocks[i];
        if block.more || double {
            let mut path = treemap::path_to(&m.blocks, i);
            // A double click on files goes into the folder around them.
            if let Some(&last) = path.last() {
                if !treemap::enterable(&data.tree, last) {
                    path.pop();
                }
            }
            if path.is_empty() {
                return None;
            }
            m.stack.extend(path);
            m.entered_at = Some(Instant::now());
            Some(Then::Enter)
        } else {
            Some(Then::Select(block.kind))
        }
    })
    .flatten();
    match then {
        Some(Then::Enter) => focus_changed(w),
        Some(Then::Select(kind)) => select(w, Some(kind)),
        None => {}
    }
}

/// Goes into the folder at `path` below the drive's root, as far as it
/// exists (for screenshots).
pub fn go_into<'a>(w: &AppWindow, path: impl IntoIterator<Item = &'a str>) {
    with_map(|m| descend(m, path));
    focus_changed(w);
}

/// The folder names of `path` below its drive's root (`C:\Users\alex`
/// gives `Users`, `alex`).
fn names_below_root(path: &Path) -> Vec<String> {
    path.components()
        .filter_map(|c| match c {
            Component::Normal(name) => Some(name.to_string_lossy().into_owned()),
            _ => None,
        })
        .collect()
}

/// Shows the folder at `path` (on the drive on screen), starting from the
/// drive's root and going as far down as it exists.
pub fn show_folder(w: &AppWindow, path: &Path) {
    let names = names_below_root(path);
    with_map(|m| {
        m.stack.truncate(1);
        descend(m, names.iter().map(String::as_str));
    });
    focus_changed(w);
}

/// The root of the drive on screen, if one was read.
pub fn shown_root() -> Option<PathBuf> {
    with_map(|m| {
        let data = m.data.as_ref()?;
        Some(data.tree.path(data.tree.root()))
    })
    .flatten()
}

/// The tree of the drive on screen, if one was read.
pub fn shown_tree() -> Option<Arc<DirTree>> {
    with_map(|m| Some(Arc::clone(&m.data.as_ref()?.tree))).flatten()
}

/// Whether a drive is being read for the map.
pub fn is_reading() -> bool {
    with_map(|m| m.cancel.is_some()).unwrap_or(false)
}

/// Reads all of the drive at `root`, then shows the folder at `folder`.
pub fn read_and_show(w: &AppWindow, root: PathBuf, folder: PathBuf) {
    with_map(|m| m.target = Some(folder));
    read(w, root);
}

/// Pushes the folders called `path`, one level each, onto the focus.
fn descend<'a>(m: &mut Map, path: impl IntoIterator<Item = &'a str>) {
    let Some(data) = m.data.clone() else { return };
    for name in path {
        let Some(&here) = m.stack.last() else { return };
        let child = data.tree.node(here).children.iter().copied().find(|&c| {
            data.tree
                .node(c)
                .name
                .to_string_lossy()
                .eq_ignore_ascii_case(name)
        });
        match child {
            Some(child) => m.stack.push(child),
            None => return,
        }
    }
}

/// Shows the tooltip of the first block called `name`, and selects it
/// (for screenshots).
pub fn hover_named(w: &AppWindow, name: &str) {
    let found = with_map(|m| {
        let data = m.data.clone()?;
        let i = m
            .blocks
            .iter()
            .position(|b| self::name(m, &data, &b.kind) == name)?;
        let r = m.blocks[i].rect;
        Some((i, m.blocks[i].kind, r.x + r.w / 2.0, r.y + r.h / 2.0))
    })
    .flatten();
    if let Some((i, kind, x, y)) = found {
        select(w, Some(kind));
        w.set_map_tip_x(x);
        w.set_map_tip_y(y);
        show_tip(w, Some(i));
    }
}

/// Shows `depth` levels (for screenshots).
pub fn set_depth(w: &AppWindow, depth: u16) {
    w.global::<MapPanel>()
        .invoke_depth_changed(i32::from(depth));
}

/// "Authorize": asks for administrator rights (UAC) through the helper,
/// then reads the drive on screen again, from its MFT.
fn authorize(w: &AppWindow) {
    let Some((lang, root)) = with_map(|m| {
        let data = m.data.as_ref()?;
        Some((m.lang, data.tree.path(data.tree.root())))
    })
    .flatten() else {
        return;
    };
    let panel = w.global::<MapPanel>();
    if panel.get_authorizing() {
        return;
    }
    panel.set_authorizing(true);
    let weak = w.as_weak();
    std::thread::spawn(move || {
        let granted = match elevated::Shared.ensure() {
            Ok(()) => true,
            Err(err) => {
                tracing::info!(%err, "no administrator rights for the space map");
                false
            }
        };
        let _ = weak.upgrade_in_event_loop(move |w| {
            let panel = w.global::<MapPanel>();
            panel.set_authorizing(false);
            if granted {
                read(&w, root);
            } else {
                panel.set_walk_note(
                    t(
                        lang,
                        "没有获得管理员授权，下面仍是逐个文件夹读取的结果。",
                        "No administrator rights were granted; the map below is still from reading every folder.",
                    )
                    .into(),
                );
            }
        });
    });
}

/// Reads all of the drive at `root`, once administrator rights are settled
/// (see [`read_rights`]).
fn read(w: &AppWindow, root: PathBuf) {
    if with_map(|m| m.cancel.is_some()).unwrap_or(true) {
        return;
    }
    let lang = with_map(|m| m.lang).unwrap_or(Lang::En);
    let previous = w.get_map_state();
    read_rights::then_read(
        w,
        move |w| {
            w.set_map_state(READING);
            w.set_map_progress(
                t(
                    lang,
                    "正在等待 Windows 的管理员授权提示…",
                    "Waiting for the Windows administrator prompt…",
                )
                .into(),
            );
            w.set_map_current(SharedString::new());
        },
        move |w, access| read_now(w, root, access, previous),
    );
}

/// Reads all of the drive at `root` on a worker thread; `previous` is the
/// page state to go back to if the reading is cancelled.
fn read_now(w: &AppWindow, root: PathBuf, access: Access, previous: i32) {
    let Some((lang, excludes, cancel)) = with_map(|m| {
        if m.cancel.is_some() {
            return None;
        }
        let cancel = CancelToken::new();
        m.cancel = Some(cancel.clone());
        Some((m.lang, m.exclude_dirs.clone(), cancel))
    })
    .flatten() else {
        return;
    };
    w.set_map_state(READING);
    let refused = access == Access::Refused;
    let starting = if refused {
        t(
            lang,
            "没有获得管理员授权，改为逐个文件夹读取…",
            "No administrator rights: reading folder by folder…",
        )
    } else {
        t(lang, "正在读取…", "Reading…")
    };
    w.set_map_progress(starting.into());
    w.set_map_current(SharedString::new());
    let weak = w.as_weak();
    std::thread::spawn(move || {
        let progress_weak = weak.clone();
        let result = scan_job::read_drive(&root, &excludes, &cancel, |progress| {
            let text = match lang {
                Lang::Zh if refused => format!(
                    "没有获得管理员授权，改为逐个文件夹读取 · 已读取 {} 个文件夹、{} 个文件，共 {}",
                    count(progress.dirs, lang),
                    count(progress.files, lang),
                    format_bytes(progress.allocated)
                ),
                Lang::En if refused => format!(
                    "No administrator rights, reading folder by folder · {} folders and {} files, {} in all",
                    count(progress.dirs, lang),
                    count(progress.files, lang),
                    format_bytes(progress.allocated)
                ),
                Lang::Zh => format!(
                    "已读取 {} 个文件夹、{} 个文件，共 {}",
                    count(progress.dirs, lang),
                    count(progress.files, lang),
                    format_bytes(progress.allocated)
                ),
                Lang::En => format!(
                    "Read {} folders and {} files, {} in all",
                    count(progress.dirs, lang),
                    count(progress.files, lang),
                    format_bytes(progress.allocated)
                ),
            };
            let current = shown_path(&progress.current_dir);
            let _ = progress_weak.upgrade_in_event_loop(move |w| {
                w.set_map_progress(text.into());
                w.set_map_current(current.into());
            });
        });
        // A whole drive goes to the disks page too, once its big files
        // are listed (after the map is shown, so it costs the map no time).
        let mut for_disks = None;
        let result = result.map(|drive| {
            if let Some(letter) = mft::drive_letter(&root) {
                for_disks = Some((letter, drive.clone()));
            }
            let resolved = scan_job::bundled_rules()
                .0
                .resolve(&diskmate_rules::SystemEnvironment);
            Data::build(drive, &resolved, lang).with_access(access)
        });
        let _ = weak.upgrade_in_event_loop(move |w| {
            let target = with_map(|m| {
                m.cancel = None;
                m.target.take()
            })
            .flatten();
            match result {
                Ok(data) => {
                    set_data(&w, data);
                    if let Some(folder) = target {
                        show_folder(&w, &folder);
                    }
                }
                Err(ScanError::Cancelled) => {
                    w.set_map_state(if previous == READY { READY } else { EMPTY })
                }
                Err(err) => {
                    tracing::warn!(%err, "cannot read the drive for the space map");
                    let message = match lang {
                        Lang::Zh => format!("读取失败：{err}"),
                        Lang::En => format!("Reading failed: {err}"),
                    };
                    w.set_map_message(message.into());
                    w.set_map_state(FAILED);
                }
            }
        });
        let Some((letter, drive)) = for_disks else {
            return;
        };
        match disks_page::Report::of_reading(drive, &CancelToken::new()) {
            Ok(report) => {
                let report = report.with_access(access);
                let _ = weak.upgrade_in_event_loop(move |w| disks_page::adopt(&w, letter, report));
            }
            Err(err) => tracing::warn!(%err, "cannot list the big files for the disks page"),
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_read_naturally() {
        assert_eq!(count(9_999, Lang::Zh), "9999");
        assert_eq!(count(412_345, Lang::Zh), "41.2 万");
        assert_eq!(count(312_000_000, Lang::Zh), "3.1 亿");
        assert_eq!(count(0, Lang::En), "0");
        assert_eq!(count(999, Lang::En), "999");
        assert_eq!(count(1_000, Lang::En), "1,000");
        assert_eq!(count(412_345, Lang::En), "412,345");
    }

    #[test]
    fn rules_colour_their_folders_and_files() {
        use diskmate_scan::Usage;
        let usage = |bytes| Usage {
            files: 1,
            logical: bytes,
            allocated: bytes,
        };
        let tree = DirTree::from_nodes(
            Path::new(r"C:\"),
            usage(1),
            vec![
                (0, "cache".into(), usage(10)),
                (1, "inner".into(), usage(5)),
                (0, "other".into(), usage(7)),
            ],
        )
        .unwrap();
        let drive = Drive {
            tree: Arc::new(tree),
            from_mft: false,
            elapsed: Duration::from_millis(93_900),
            skipped: 0,
        };
        let rules = vec![RuleClass {
            id: "cache".into(),
            name: "Cache".into(),
            category: Category::Dev,
        }];
        let files = HashMap::from([(r"c:\big.sys".to_string(), 0)]);
        let data = Data::new(drive, rules, &[(1, 0)], files).made_up();
        assert_eq!(data.classes, vec![NO_CLASS, 0, 0, NO_CLASS]);
        assert_eq!(data.file_rules.get(r"c:\big.sys"), Some(&0));
        assert!(data.kinds.is_empty(), "no kinds were recorded");
        let text = summary(&data, Lang::En);
        assert!(text.contains("4 folders"), "{text}");
        assert!(text.contains("4 files"), "{text}");
        // Nothing to say about the way it was read, unless rights were
        // missing.
        assert_eq!(walk_note(&data, Lang::Zh), (String::new(), false));
        // Read folder by folder as chosen: the hint offers the faster way.
        let data = data.walked();
        let (note, offer) = walk_note(&data, Lang::Zh);
        assert!(note.contains("93.9 秒"), "{note}");
        assert!(offer);
        // A refused prompt: the hint says why, without the offer.
        let data = data.with_access(Access::Refused);
        let (note, offer) = walk_note(&data, Lang::En);
        assert!(note.contains("93.9 s"), "{note}");
        assert!(!offer);
    }

    #[test]
    fn kinds_become_a_bar_and_a_line() {
        let mut k = KindSizes::default();
        k.add(FileKind::Video, 62 << 20);
        k.add(FileKind::Image, 30 << 20);
        k.add(FileKind::Audio, 1 << 20);
        k.add(FileKind::Other, 7 << 20);
        let parts = shares(&k, Lang::Zh);
        assert_eq!(parts[0].kind, FileKind::Video.index() as i32);
        assert_eq!(parts[0].text.as_str(), "视频 62%");
        // Audio (1 %) goes into "other".
        assert_eq!(parts.len(), 3);
        assert_eq!(parts[2].text.as_str(), "其他 8%");
        let total: f32 = parts.iter().map(|p| p.share).sum();
        assert!((total - 1.0).abs() < 0.001);
        assert_eq!(kind_line(&k, Lang::Zh), "主要是视频（62%）");
        assert_eq!(kind_line(&k, Lang::En), "Mostly video (62 %)");
        assert!(shares(&KindSizes::default(), Lang::En).is_empty());
        // Under the bar: what fits on one line, then the rest on a second.
        assert_eq!(legend(&parts).0.len(), 3);
        assert!(legend(&parts).1.is_empty());
        let long: Vec<MapShare> = (0..4)
            .map(|_| MapShare {
                kind: 6,
                share: 0.25,
                text: "缓存和临时文件 25%".into(),
            })
            .collect();
        let (first, second) = legend(&long);
        assert_eq!((first.len(), second.len()), (2, 2));
    }

    #[test]
    fn folder_paths_become_names_below_the_root() {
        assert_eq!(
            names_below_root(Path::new(r"C:\Users\alex")),
            ["Users", "alex"]
        );
        assert_eq!(names_below_root(Path::new(r"D:\Games")), ["Games"]);
        assert_eq!(
            names_below_root(Path::new(r"\\?\D:\Games\Steam")),
            ["Games", "Steam"]
        );
        assert!(names_below_root(Path::new(r"C:\")).is_empty());
    }

    #[test]
    fn long_paths_keep_both_ends() {
        let short = r"C:\Users\alex\Videos";
        assert_eq!(fit_path(short), short);
        let long = format!(
            r"C:\Users\alex\AppData\Local\{}\cache\final",
            "x".repeat(80)
        );
        let fitted = fit_path(&long);
        assert!(fitted.starts_with(r"C:\Users\alex") && fitted.ends_with(r"cache\final"));
        assert!(fitted.chars().count() < long.chars().count());
    }
}
