//! The space map page: a treemap of the whole system drive, coloured by
//! the cleaning rules that cover each folder (see [`crate::treemap`]).
//!
//! The drive's tree comes from the scan when it could read the master file
//! table, or from "Read all of C:" on the page. Everything here runs on the
//! UI thread except the reading, which runs on a worker thread.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant};

use diskmate_rules::{Lang, Resolved, Risk};
use diskmate_scan::{CancelToken, DirTree, NodeId, ScanError};
use slint::{ComponentHandle, ModelRc, Rgba8Pixel, SharedPixelBuffer, SharedString, VecModel};

use crate::exec::t;
use crate::findings::{format_bytes, shown_path, Category};
use crate::scan_job::{self, Drive};
use crate::treemap::{self, Block, FocusFile, Kind, Palette, Params, Rect, NO_CLASS};
use crate::{AppWindow, MapLabel};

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

/// A cleaning rule that covers folders of the map.
#[derive(Debug, Clone)]
pub struct RuleClass {
    pub id: String,
    pub name: String,
    pub category: Category,
}

/// A drive ready to be shown.
pub struct Data {
    tree: DirTree,
    /// Rule class of every node.
    classes: Vec<u32>,
    rules: Vec<RuleClass>,
    /// Rule class of paths rules match that are not folders of the tree
    /// (files such as `hiberfil.sys`), by [`scan_job::key`].
    file_rules: HashMap<String, u32>,
    from_mft: bool,
    elapsed: Duration,
    /// Whether the folders exist on this computer, so that the files of
    /// the folder in focus can be listed (not for made-up drives).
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
            tree: drive.tree,
            rules,
            file_rules,
            from_mft: drive.from_mft,
            elapsed: drive.elapsed,
            real: true,
        }
    }

    /// For a made-up drive: never looks at the real folders.
    pub fn made_up(mut self) -> Data {
        self.real = false;
        self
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
    /// Map size in logical pixels and the theme it was drawn for.
    size: (f32, f32),
    dark: bool,
    /// Size and theme of the image on screen, to skip needless redraws.
    drawn: Option<(f32, f32, bool, f32)>,
    hovered: Option<usize>,
    /// Rules that found something in the last scan: their blocks get a
    /// "Details" link.
    with_findings: HashSet<String>,
    timer: slint::Timer,
    cancel: Option<CancelToken>,
}

thread_local! {
    static MAP: RefCell<Option<Map>> = const { RefCell::new(None) };
}

fn with_map<R>(f: impl FnOnce(&mut Map) -> R) -> Option<R> {
    MAP.with(|map| map.borrow_mut().as_mut().map(f))
}

/// Wires up the page's callbacks. "Details" (`map-rule`) is wired in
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
            size: (0.0, 0.0),
            dark: true,
            drawn: None,
            hovered: None,
            with_findings: HashSet::new(),
            timer: slint::Timer::default(),
            cancel: None,
        })
    });
    window.set_map_labels(ModelRc::new(VecModel::<MapLabel>::default()));

    let weak = window.as_weak();
    window.on_map_read(move || {
        if let Some(w) = weak.upgrade() {
            read(&w);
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
            enter(&w, x, y);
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
}

/// Shows a newly read drive, from the root.
pub fn set_data(w: &AppWindow, data: Data) {
    let lang = with_map(|m| m.lang).unwrap_or(Lang::En);
    let root = data.tree.node(data.tree.root()).total;
    w.set_map_summary(summary(&data, lang).into());
    tracing::info!(
        folders = data.tree.len(),
        files = root.files,
        bytes = root.allocated,
        rules = data.rules.len(),
        from_mft = data.from_mft,
        "space map ready"
    );
    with_map(|m| {
        m.stack = vec![data.tree.root()];
        m.data = Some(Rc::new(data));
        m.files = None;
        m.drawn = None;
    });
    focus_changed(w);
    w.set_map_state(READY);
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

/// The rule behind a "Details" link.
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
    let mut files: Vec<(String, u64, u32)> = Vec::new();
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
            .map(|(name, size, class)| FocusFile {
                name,
                size,
                area: (size as f64 * share).round() as u64,
                class,
            })
            .collect(),
    )
}

/// Lays out and draws the map, unless the same size and theme is already
/// on screen (`force` draws anyway).
fn redraw(w: &AppWindow, force: bool) {
    let scale = w.window().scale_factor();
    let Some(Some((labels, image))) = with_map(|m| {
        let data = m.data.clone()?;
        let (width, height) = m.size;
        if width < 1.0 || height < 1.0 {
            return None;
        }
        let key = (width, height, m.dark, scale);
        if !force && m.drawn == Some(key) {
            return None;
        }
        m.drawn = Some(key);
        let focus = *m.stack.last()?;
        let started = Instant::now();
        m.blocks = treemap::layout(
            &data.tree,
            focus,
            &data.classes,
            m.files.as_deref(),
            Rect::new(0.0, 0.0, width, height),
            &Params::default(),
        );
        let laid_out = started.elapsed();
        let (pw, ph) = (
            (width * scale).round() as u32,
            (height * scale).round() as u32,
        );
        let pixels = treemap::render(&m.blocks, pw, ph, scale, &Palette::new(m.dark), |c| {
            data.rules.get(c as usize).map(|r| r.category.index())
        });
        let mut buffer = SharedPixelBuffer::<Rgba8Pixel>::new(pw, ph);
        buffer.make_mut_bytes().copy_from_slice(&pixels.rgba);
        let drawn = started.elapsed();
        tracing::info!(
            folders = data.tree.len(),
            blocks = m.blocks.len(),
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
}

/// The name shown for a block.
fn name(m: &Map, data: &Data, block: &Block) -> String {
    match &block.kind {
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

/// The size shown for a block: a file's own length, else its share.
fn size(m: &Map, block: &Block) -> u64 {
    match &block.kind {
        Kind::File { file, .. } => m
            .files
            .as_ref()
            .and_then(|f| f.get(*file))
            .map_or(block.size, |f| f.size),
        _ => block.size,
    }
}

/// The rule class to link to from a block, or -1.
fn link(m: &Map, data: &Data, block: &Block) -> i32 {
    if block.class == NO_CLASS || matches!(block.kind, Kind::Other { .. }) {
        return -1;
    }
    // Only the block where the rule starts, not every folder inside it.
    let parent_class = match block.parent {
        Some(p) => m.blocks[p].class,
        None => m.stack.last().map_or(NO_CLASS, |f| data.classes[f.index()]),
    };
    let rule = data.rules.get(block.class as usize);
    match rule {
        Some(rule) if parent_class != block.class && m.with_findings.contains(&rule.id) => {
            block.class as i32
        }
        _ => -1,
    }
}

fn labels(m: &Map, data: &Data) -> Vec<MapLabel> {
    m.blocks
        .iter()
        .filter(|b| b.label)
        .take(MAX_LABELS)
        .map(|b| MapLabel {
            x: b.rect.x,
            y: b.rect.y,
            w: b.rect.w,
            h: b.rect.h,
            header: b.header,
            name: name(m, data, b).into(),
            size: format_bytes(size(m, b)).into(),
            rule: link(m, data, b),
        })
        .collect()
}

fn hover(w: &AppWindow, x: f32, y: f32) {
    w.set_map_tip_x(x);
    w.set_map_tip_y(y);
    let i = with_map(|m| treemap::hit(&m.blocks, x, y)).flatten();
    show_tip(w, i);
}

/// Outlines block `i` and shows its tooltip; `None` hides them.
fn show_tip(w: &AppWindow, i: Option<usize>) {
    let shown = with_map(|m| {
        let data = m.data.clone()?;
        if i == m.hovered {
            return None;
        }
        m.hovered = i;
        let Some(i) = i else {
            return Some(None);
        };
        let block = &m.blocks[i];
        let lang = m.lang;
        let (path, files) = match &block.kind {
            Kind::Dir(id) => (
                shown_path(&data.tree.path(*id)),
                Some(data.tree.node(*id).total.files),
            ),
            Kind::Files { dir, count: n } => (
                match lang {
                    Lang::Zh => format!("{} 里的文件", shown_path(&data.tree.path(*dir))),
                    Lang::En => format!("Files in {}", shown_path(&data.tree.path(*dir))),
                },
                Some(*n),
            ),
            Kind::File { dir, .. } => (
                shown_path(&data.tree.path(*dir).join(name(m, &data, block))),
                None,
            ),
            Kind::Other { dir, count: n } => (
                match lang {
                    Lang::Zh => format!("{} 里 {n} 个较小的项", shown_path(&data.tree.path(*dir))),
                    Lang::En => {
                        format!("{n} smaller items in {}", shown_path(&data.tree.path(*dir)))
                    }
                },
                None,
            ),
        };
        let mut size_text = format_bytes(size(m, block));
        if let Some(files) = files {
            size_text.push_str(&match lang {
                Lang::Zh => format!(" · {} 个文件", count(files, lang)),
                Lang::En => format!(" · {} files", count(files, lang)),
            });
        }
        let rule = (block.class != NO_CLASS && !matches!(block.kind, Kind::Other { .. }))
            .then(|| data.rules.get(block.class as usize))
            .flatten();
        let top = &m.blocks[treemap::top_level(&m.blocks, i)];
        let hint = if top.enterable(&data.tree) {
            let target = name(m, &data, top);
            match lang {
                Lang::Zh => format!("点击进入「{target}」"),
                Lang::En => format!("Click to go into {target}"),
            }
        } else {
            String::new()
        };
        Some(Some((
            block.rect,
            path,
            size_text,
            rule.map(|r| {
                let text = match lang {
                    Lang::Zh => format!("清理规则：{}", r.name),
                    Lang::En => format!("Cleaning rule: {}", r.name),
                };
                (text, r.category.index() as i32)
            }),
            hint,
        )))
    })
    .flatten();
    let Some(shown) = shown else { return };
    match shown {
        None => {
            w.set_map_hover(false);
            w.set_map_tip_hint(SharedString::new());
        }
        Some((rect, path, size, rule, hint)) => {
            w.set_map_hover_x(rect.x);
            w.set_map_hover_y(rect.y);
            w.set_map_hover_w(rect.w);
            w.set_map_hover_h(rect.h);
            w.set_map_tip_path(path.into());
            w.set_map_tip_size(size.into());
            let (rule, category) = rule.unwrap_or_default();
            w.set_map_tip_rule(rule.into());
            w.set_map_tip_category(category);
            w.set_map_tip_hint(hint.into());
            w.set_map_hover(true);
        }
    }
}

/// Goes into the folder at `path` below the drive's root, as far as it
/// exists (for screenshots).
pub fn go_into<'a>(w: &AppWindow, path: impl IntoIterator<Item = &'a str>) {
    with_map(|m| {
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
    });
    focus_changed(w);
}

/// Shows the tooltip of the first block called `name` (for screenshots).
pub fn hover_named(w: &AppWindow, name: &str) {
    let found = with_map(|m| {
        let data = m.data.clone()?;
        let i = m
            .blocks
            .iter()
            .position(|b| self::name(m, &data, b) == name)?;
        let r = m.blocks[i].rect;
        Some((i, r.x + r.w / 2.0, r.y + r.h / 2.0))
    })
    .flatten();
    if let Some((i, x, y)) = found {
        w.set_map_tip_x(x);
        w.set_map_tip_y(y);
        show_tip(w, Some(i));
    }
}

/// Goes one level down, into the top-level block at `(x, y)`.
fn enter(w: &AppWindow, x: f32, y: f32) {
    let entered = with_map(|m| {
        let data = m.data.clone()?;
        let i = treemap::hit(&m.blocks, x, y)?;
        let top = &m.blocks[treemap::top_level(&m.blocks, i)];
        match top.kind {
            Kind::Dir(id) if top.enterable(&data.tree) => {
                m.stack.push(id);
                Some(())
            }
            _ => None,
        }
    })
    .flatten();
    if entered.is_some() {
        focus_changed(w);
    }
}

/// Reads all of the system drive on a worker thread.
fn read(w: &AppWindow) {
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
    let previous = w.get_map_state();
    w.set_map_state(READING);
    w.set_map_progress(t(lang, "正在读取…", "Reading…").into());
    w.set_map_current(SharedString::new());
    let root = crate::ui::system_root();
    let weak = w.as_weak();
    std::thread::spawn(move || {
        let progress_weak = weak.clone();
        let result = scan_job::read_drive(&root, &excludes, &cancel, |progress| {
            let text = match lang {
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
        let result = result.map(|drive| {
            let resolved = scan_job::bundled_rules()
                .0
                .resolve(&diskmate_rules::SystemEnvironment);
            Data::build(drive, &resolved, lang)
        });
        let _ = weak.upgrade_in_event_loop(move |w| {
            with_map(|m| m.cancel = None);
            match result {
                Ok(data) => set_data(&w, data),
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
            tree,
            from_mft: false,
            elapsed: Duration::ZERO,
        };
        let rules = vec![RuleClass {
            id: "cache".into(),
            name: "Cache".into(),
            category: Category::Dev,
        }];
        let files = HashMap::from([(r"c:\big.sys".to_string(), 0)]);
        let data = Data::new(drive, rules, &[(1, 0)], files);
        assert_eq!(data.classes, vec![NO_CLASS, 0, 0, NO_CLASS]);
        assert_eq!(data.file_rules.get(r"c:\big.sys"), Some(&0));
        let text = summary(&data, Lang::En);
        assert!(text.contains("4 folders"), "{text}");
        assert!(text.contains("4 files"), "{text}");
    }
}
