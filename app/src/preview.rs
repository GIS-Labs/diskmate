//! Sample data for screenshots: `DISKMATE_PREVIEW=<page>` fills the window
//! with the example figures of the design (docs/design), so that the app
//! and the design can be compared page by page. Nothing is scanned or
//! changed. `DISKMATE_SNAPSHOT=<file.png>` saves what the window shows just
//! before `DISKMATE_EXIT_AFTER_MS` closes it.
//!
//! The sample texts follow the interface language: Chinese like the
//! design's, or English with the same figures. Every text with Chinese in
//! it is written as a `(Chinese, English)` pair, picked with [`l`] or
//! [`pick`]; `app/tests/preview_text.rs` checks that the English ones have
//! no Chinese characters.

use std::cell::Cell;
use std::collections::HashMap;
use std::ffi::OsString;
use std::path::Path;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};

use diskmate_rules::{Lang, Recover, Rule, RuleSet, Verdict};
use diskmate_scan::{DirTree, FileKind, KindSizes, NodeId, Usage};

use crate::findings::Category;
use crate::scan_job::Drive;
use crate::space::{self, RuleClass};
use crate::{
    AppSettings, AppWindow, BackgroundSettings, Card, CategoryChip, DriveRow, GrowthRow,
    IgnoredItem, LegendItem, PathRow, Segment, Suggestion, Theme,
};

/// Environment variable naming the page to preview.
pub const PREVIEW_ENV: &str = "DISKMATE_PREVIEW";
/// Environment variable with the file a snapshot is saved to.
pub const SNAPSHOT_ENV: &str = "DISKMATE_SNAPSHOT";
/// Environment variable with the window size, `1280x800` (logical pixels).
pub const SIZE_ENV: &str = "DISKMATE_WINDOW_SIZE";
/// Environment variable forcing the theme: `dark` or `light`.
pub const THEME_ENV: &str = "DISKMATE_THEME";
/// When set, the number of frames drawn is logged every second.
pub const FPS_ENV: &str = "DISKMATE_FPS";
/// Space map previews: the folder to show (`Users/alex`) and the block to
/// show the tooltip of.
pub const MAP_PATH_ENV: &str = "DISKMATE_MAP_PATH";
pub const MAP_HOVER_ENV: &str = "DISKMATE_MAP_HOVER";
/// Levels the space map shows (1 to 5).
pub const MAP_DEPTH_ENV: &str = "DISKMATE_MAP_DEPTH";
/// The sample drive as if read folder by folder.
pub const MAP_WALK_ENV: &str = "DISKMATE_MAP_WALK";

thread_local! {
    /// The language of the sample texts, set by [`apply`].
    static LANG: Cell<Lang> = const { Cell::new(Lang::Zh) };
}

/// The text of a `(Chinese, English)` pair in the interface language.
pub(crate) fn pick<'a>(pair: (&'a str, &'a str)) -> &'a str {
    match LANG.with(Cell::get) {
        Lang::Zh => pair.0,
        Lang::En => pair.1,
    }
}

/// Sample text in the interface language.
pub(crate) fn l(zh: &str, en: &str) -> SharedString {
    pick((zh, en)).into()
}

fn model<T: Clone + 'static>(items: Vec<T>) -> ModelRc<T> {
    ModelRc::new(VecModel::from(items))
}

fn s(text: &str) -> SharedString {
    text.into()
}

/// Segments for amounts in GB per category, filling `scale` of the ring.
fn segments(amounts: [f32; 5], scale: f32) -> ModelRc<Segment> {
    let total: f32 = amounts.iter().sum();
    let mut start = 0.0;
    model(
        amounts
            .iter()
            .enumerate()
            .map(|(i, a)| {
                let length = a / total * scale;
                let segment = Segment {
                    start,
                    length,
                    category: i as i32,
                };
                start += length;
                segment
            })
            .collect(),
    )
}

/// Applies the preview settings from the environment, if any; sample texts
/// are in `lang`.
pub fn apply(window: &AppWindow, lang: Lang) {
    LANG.with(|l| l.set(lang));
    if let Ok(size) = std::env::var(SIZE_ENV) {
        if let Some((w, h)) = size.split_once('x') {
            if let (Ok(w), Ok(h)) = (w.trim().parse::<f32>(), h.trim().parse::<f32>()) {
                window.window().set_size(slint::LogicalSize::new(w, h));
            }
        }
    }
    match std::env::var(THEME_ENV).as_deref() {
        Ok("dark") => window.global::<Theme>().set_mode(1),
        Ok("light") => window.global::<Theme>().set_mode(2),
        _ => {}
    }
    let Ok(page) = std::env::var(PREVIEW_ENV) else {
        return;
    };
    tracing::info!(%page, "showing sample data");
    window.set_onboarding_open(false);
    disk(window);
    overview(window);
    if let Some(shown) = crate::preview_pages::apply(window, &page) {
        window.set_page(shown);
        return;
    }
    match page.as_str() {
        "overview" => window.set_page(0),
        "scanning" => scanning(window),
        "clean" | "results" => {
            results(window);
            expanded(window);
        }
        "clean-menu" => {
            results(window);
            window.set_context_kind(1);
            window.set_context_x(766.0);
            window.set_context_y(446.0);
            window.set_context_open(true);
        }
        "clean-running" => running(window),
        "clean-after" => after(window),
        // Clean page states: no scan yet, nothing found for a search.
        "clean-empty" => {
            window.set_page(1);
            window.set_has_scan(false);
        }
        "clean-search" => {
            results(window);
            window.set_search(s("steam"));
            window.set_filtered(true);
            window.set_cards(model(Vec::new()));
        }
        "settings" => settings(window),
        p if p.starts_with("onboard-") => {
            window.set_page(0);
            let step = p.trim_start_matches("onboard-").parse().unwrap_or(1);
            window.set_onboarding_step(step - 1);
            window.set_onboarding_open(true);
        }
        "shortcuts" => {
            results(window);
            expanded(window);
            window.set_shortcuts_open(true);
        }
        "theme-menu" => {
            window.set_page(0);
            window.set_menu_open(true);
        }
        "about" => window.set_page(8),
        "history" => window.set_page(6),
        // The space map of the real system drive, read as if the button
        // had been clicked.
        "treemap-scan" => {
            window.set_page(9);
            let weak = window.as_weak();
            slint::Timer::single_shot(Duration::from_millis(500), move || {
                if let Some(w) = weak.upgrade() {
                    w.invoke_map_read();
                }
            });
        }
        // The question before reading a whole drive without administrator
        // rights (the space map's "Read", a scan on the disks page).
        "read-ask" => {
            window.set_page(9);
            window.set_read_ask_open(true);
        }
        // The disks page after the made-up drive was read whole on the
        // space map: its folders and big files come from that reading.
        "disks-after-map" => disks_after_map(window),
        // The space map of a made-up drive: `treemap` with 400 000
        // folders, `treemap-<n>` with n.
        p if p.starts_with("treemap") => {
            let folders = p
                .strip_prefix("treemap-")
                .and_then(|n| n.parse().ok())
                .unwrap_or(400_000);
            treemap(window, folders);
        }
        // The growth, migrate, software or disks page with this computer's
        // data, opened as if from the navigation; `live-disks-scan` also
        // scans the first drive other than C: (no UAC prompt).
        p if p.starts_with("live-") => {
            let target = match p.trim_start_matches("live-") {
                "growth" | "growth-2" => 2,
                "migrate" => 3,
                "software" => 4,
                "disks" | "disks-scan" => 5,
                _ => 0,
            };
            let scan = p == "live-disks-scan";
            // `live-growth-2`: the second drive in the drive menu.
            let second = p == "live-growth-2";
            let weak = window.as_weak();
            slint::Timer::single_shot(Duration::from_millis(300), move || {
                if let Some(w) = weak.upgrade() {
                    w.invoke_go(target);
                    if scan {
                        w.global::<crate::DisksData>().invoke_scan();
                    }
                    if second {
                        let weak = w.as_weak();
                        slint::Timer::single_shot(Duration::from_millis(1500), move || {
                            if let Some(w) = weak.upgrade() {
                                w.global::<crate::GrowthData>().invoke_pick_drive(1);
                            }
                        });
                    }
                }
            });
        }
        // A real scan, started as if the button had been clicked.
        "scan" => {
            let weak = window.as_weak();
            slint::Timer::single_shot(Duration::from_millis(500), move || {
                if let Some(w) = weak.upgrade() {
                    w.invoke_start_scan();
                }
            });
        }
        _ => {}
    }
}

/// Logs the time from `started` to the first frame on screen (the cold
/// start), and with `DISKMATE_FPS` set, the frames drawn each second.
pub fn measure(window: &AppWindow, started: Instant) {
    let fps = std::env::var_os(FPS_ENV).is_some();
    let mut first_frame = true;
    let mut second = Instant::now();
    let mut frames = 0u32;
    let notifier = window.window().set_rendering_notifier(move |state, _| {
        if !matches!(state, slint::RenderingState::AfterRendering) {
            return;
        }
        if first_frame {
            first_frame = false;
            tracing::info!(
                ms = started.elapsed().as_millis() as u64,
                "first frame rendered"
            );
        }
        if fps {
            frames += 1;
            if second.elapsed() >= Duration::from_secs(1) {
                tracing::info!(frames, "frames in the last second");
                frames = 0;
                second = Instant::now();
            }
        }
    });
    if let Err(err) = notifier {
        tracing::debug!(%err, "no rendering notifier");
    }
}

/// Saves the window's contents as a PNG file.
pub fn snapshot(window: &AppWindow, path: &Path) -> Result<()> {
    let buffer = window
        .window()
        .take_snapshot()
        .map_err(|err| anyhow::anyhow!("cannot take a snapshot: {err}"))?;
    let file =
        std::fs::File::create(path).with_context(|| format!("cannot create {}", path.display()))?;
    let mut encoder = png::Encoder::new(
        std::io::BufWriter::new(file),
        buffer.width(),
        buffer.height(),
    );
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder
        .write_header()
        .context("cannot write the PNG header")?;
    writer
        .write_image_data(buffer.as_bytes())
        .context("cannot write the PNG data")?;
    writer.finish().context("cannot finish the PNG file")?;
    Ok(())
}

/// The design's system drive: 237 GB, 41.2 GB free.
fn disk(w: &AppWindow) {
    w.set_free_number(s("41.2"));
    w.set_free_unit(s("GB"));
    w.set_free_gb(41.2);
    w.set_disk_used(s("195.8 GB"));
    w.set_disk_total(s("237 GB"));
    w.set_disk_segments(model(vec![Segment {
        start: 0.0,
        length: 195.8 / 237.0,
        category: -1,
    }]));
    w.set_drives(model(vec![
        DriveRow {
            name: l("D: 数据", "D: Data"),
            free: s("612 GB"),
            used: 0.35,
        },
        DriveRow {
            name: l("E: 工作", "E: Work"),
            free: s("88.5 GB"),
            used: 0.82,
        },
    ]));
}

fn overview(w: &AppWindow) {
    w.set_has_scan(true);
    w.set_scanned_at(l("上次扫描：2 小时前", "Last scan: 2 hours ago"));
    w.set_scanned(l(
        "C 盘 · 扫描于2 小时前 · 13 项",
        "C: · scanned 2 hours ago · 13 items",
    ));
    w.set_growth_known(true);
    w.set_growth_week(s("+5.9 GB"));
    w.set_growth_forecast(l(
        "按这个速度，约 4 周后剩余低于 20 GB（提醒线）。",
        "At this speed, free space drops below 20 GB (the alert line) in about 4 weeks.",
    ));
    let (line, area) = crate::overview::chart(&[180, 183, 184, 186, 189, 196]);
    w.set_chart_line(line.into());
    w.set_chart_area(area.into());
    w.set_growth_note(l("和7 天前的扫描对比", "compared with the scan 7 days ago"));
    let row = |path: &str, delta: &str, bar| GrowthRow {
        path: s(path),
        delta: s(delta),
        bar,
    };
    w.set_growth_top(model(vec![
        row(r"C:\Users\alex\Downloads", "+2.1 GB", 1.0),
        row(r"C:\Users\alex\AppData\Local\Docker\wsl", "+1.4 GB", 0.67),
        row(
            r"C:\Users\alex\AppData\Local\ms-playwright",
            "+980 MB",
            0.46,
        ),
    ]));
    let item = |kind, title: Pair, detail: Pair, size: &str, category, icon| Suggestion {
        kind,
        title: s(pick(title)),
        detail: s(pick(detail)),
        size: s(size),
        category,
        icon,
    };
    w.set_suggestions(model(vec![
        item(
            2,
            ("把「微信聊天文件」迁到其他盘", "Move \"WeChat files\" to another drive"),
            (
                "微信收发的文件、图片和视频。迁移后原位置留下链接，微信照常能找到。",
                "Files, pictures and videos sent or received in WeChat. A link is left in the old place, so WeChat still finds them.",
            ),
            "9.6 GB",
            4,
            4,
        ),
        item(
            0,
            ("清理 5 项缓存", "Clean 5 caches"),
            (
                "用户临时文件、Edge 缓存、Chrome 缓存、缩略图缓存 等。缓存直接删除，需要时会自动重新生成。",
                "User temporary files, Edge cache, Chrome cache, Thumbnail cache and more. Caches are deleted directly and rebuilt when needed.",
            ),
            "5.5 GB",
            2,
            5,
        ),
        item(
            1,
            ("下载文件夹里的大文件", "Large files in Downloads"),
            (
                "超过 500 MB 或半年没有打开过的下载文件，移到回收站，可找回。",
                "Downloads over 500 MB or not opened for six months. They go to the Recycle Bin and can be restored.",
            ),
            "6.1 GB",
            3,
            9,
        ),
    ]));
}

fn scanning(w: &AppWindow) {
    w.set_page(1);
    w.set_scanning(true);
    w.set_resolving(false);
    w.set_scan_progress(0.62);
    w.set_scan_found_number(s("13.4"));
    w.set_scan_found_unit(s("GB"));
    w.set_scan_current(s(r"C:\Users\alex\Downloads\ubuntu-24.04-desktop-amd64.iso"));
    w.set_scan_segments(segments([6.8, 1.8, 4.0, 0.75, 0.0], 0.62));
    let chip = |category, state, size: &str| CategoryChip {
        category,
        state,
        size: s(size),
    };
    w.set_chips(model(vec![
        chip(0, 2, "6.8 GB"),
        chip(1, 2, "1.8 GB"),
        chip(2, 2, "4.0 GB"),
        chip(3, 1, "750 MB"),
        chip(4, 0, "0 B"),
    ]));
}

/// A `(Chinese, English)` pair of sample texts.
type Pair = (&'static str, &'static str);

/// A results row: name, category, icon, how, ticked, size, size kind,
/// space taken, space taken in GB (for the bar).
type Row = (
    Pair,
    i32,
    i32,
    i32,
    bool,
    &'static str,
    i32,
    &'static str,
    f32,
);

// Ticked as the verdicts of the bundled rules say: the package caches
// ("depends") are not; the temporary files only partly (entries changed in
// the last 24 hours are kept).
#[rustfmt::skip]
const SAFE: [Row; 7] = [
    (("用户临时文件", "User temporary files"), 0, 8, 1, true, "3.4 GB", 1, "4.2 GB", 4.2),
    (("npm 缓存", "npm cache"), 2, 5, 1, false, "3.8 GB", 0, "", 3.8),
    (("Edge 缓存", "Edge cache"), 1, 1, 1, true, "1.1 GB", 0, "", 1.1),
    (("Chrome 缓存", "Chrome cache"), 1, 1, 1, true, "687 MB", 0, "", 0.67),
    (("pip 缓存", "pip cache"), 2, 5, 1, false, "248 MB", 0, "", 0.24),
    (("缩略图缓存", "Thumbnail cache"), 0, 6, 1, true, "231 MB", 0, "", 0.23),
    (("崩溃转储", "Crash dumps"), 0, 7, 1, true, "146 MB", 0, "", 0.14),
];
#[rustfmt::skip]
const CONFIRM: [Row; 4] = [
    (("系统组件存储（WinSxS）", "Component store (WinSxS)"), 0, 10, 3, false, "17.3 GB", 3, "", 17.3),
    (("Docker Desktop 虚拟磁盘", "Docker Desktop virtual disk"), 2, 11, 4, false, "11.1 GB", 2, "", 11.1),
    (("下载文件夹里的大文件", "Large files in Downloads"), 3, 9, 2, true, "6.1 GB", 1, "7.5 GB", 7.5),
    (("休眠文件", "Hibernation file"), 0, 12, 3, false, "6.4 GB", 0, "", 6.4),
];
#[rustfmt::skip]
const MIGRATE: [Row; 2] = [
    (("微信聊天文件", "WeChat files"), 4, 4, 5, false, "8.4 GB", 5, "", 8.4),
    (("QQ 聊天文件", "QQ files"), 4, 4, 5, false, "1.2 GB", 5, "", 1.2),
];

/// The bundled rule a sample row stands for, by its English name.
fn sample_rule(name: &str) -> Option<&'static Rule> {
    static RULES: OnceLock<RuleSet> = OnceLock::new();
    let id = match name {
        "User temporary files" => "user-temp",
        "npm cache" => "npm-cache",
        "Edge cache" => "edge-cache",
        "Chrome cache" => "chrome-cache",
        "pip cache" => "pip-cache",
        "Thumbnail cache" => "thumbnail-cache",
        "Crash dumps" => "crash-dumps",
        "Component store (WinSxS)" => "winsxs",
        "Docker Desktop virtual disk" => "docker-vdisk",
        "Large files in Downloads" => "downloads-large-old",
        "Hibernation file" => "hibernation-file",
        "WeChat files" => "wechat-xwechat-files",
        "QQ files" => "qq-files",
        _ => return None,
    };
    RULES
        .get_or_init(|| diskmate_rules::bundled_rules().0)
        .get(id)
}

fn sample_card(id: usize, header: i32, row: &Row, group: i32) -> Card {
    let &(name, category, icon, how, checked, size, size_kind, used, gb) = row;
    let rule = sample_rule(name.1);
    let lang = LANG.with(Cell::get);
    Card {
        id: id as i32,
        header,
        hidden: false,
        name: s(pick(name)),
        category,
        icon,
        how,
        verdict: match rule.map(Rule::verdict) {
            Some(Verdict::Depends) => 1,
            Some(Verdict::Keep) => 2,
            _ => 0,
        },
        effect: rule
            .and_then(|r| r.effect.as_ref())
            .map(|e| s(e.get(lang)))
            .unwrap_or_default(),
        recover: match rule.and_then(Rule::recover) {
            Some(Recover::RecycleBin) => 0,
            Some(Recover::None) => 1,
            Some(Recover::MoveBack) => 2,
            Some(Recover::Unchanged) => 3,
            Some(Recover::ReEnable) => 4,
            None => -1,
        },
        checkable: how != 5,
        checked,
        confirmed: group == 1 && checked,
        admin: how == 3 && name.1.contains("WinSxS"),
        size: s(size),
        size_kind,
        used: s(used),
        bar: (gb / 17.3f32).sqrt(),
        state: 0,
        note: s(""),
        run: 0,
        restorable: false,
        expanded: false,
        top: 0.0,
    }
}

fn results(w: &AppWindow) {
    w.set_page(1);
    let mut cards = Vec::new();
    for (group, rows) in [(0, &SAFE[..]), (1, &CONFIRM[..]), (2, &MIGRATE[..])] {
        for (i, row) in rows.iter().enumerate() {
            let header = if i == 0 { group } else { -1 };
            cards.push(sample_card(cards.len(), header, row, group));
        }
    }
    w.set_cards(model(cards));
    let ticked = SAFE.iter().filter(|row| row.4).count();
    w.set_safe_ticked(ticked as i32);
    w.set_safe_total(SAFE.len() as i32);
    w.set_any_results(true);
    w.set_chosen_number(s("11.6"));
    w.set_chosen_unit(s("GB"));
    w.set_chosen(s("11.6 GB"));
    w.set_chosen_count(6);
    w.set_chosen_direct(s("5.5 GB"));
    w.set_chosen_recycled(s("6.1 GB"));
    w.set_unknown_names(s(""));
    w.set_runnable(true);
    w.set_result_segments(segments([3.77, 1.8, 0.0, 6.1, 0.0], 1.0));
    let legend = |category, value: &str, migrate| LegendItem {
        category,
        value: s(value),
        migrate,
    };
    w.set_legend(model(vec![
        legend(0, "3.8 GB", false),
        legend(1, "1.8 GB", false),
        legend(2, "0 B", false),
        legend(3, "6.1 GB", false),
        legend(4, "9.6 GB", true),
    ]));
    w.set_ignored(model(vec![
        IgnoredItem {
            id: s("docker-vdisk"),
            name: l("Docker Desktop 虚拟磁盘", "Docker Desktop virtual disk"),
        },
        IgnoredItem {
            id: s("hibernation-file"),
            name: l("休眠文件", "Hibernation file"),
        },
    ]));
}

/// The user's temporary files expanded in place, grouped by source: what
/// changed in the last 24 hours is kept, WeChat's files depend.
fn expanded(w: &AppWindow) {
    let cards = w.get_cards();
    if let Some(mut card) = cards.row_data(0) {
        card.expanded = true;
        cards.set_row_data(0, card);
    }
    let lang = LANG.with(Cell::get);
    w.set_drawer_group(0);
    w.set_drawer_explain(
        sample_rule("User temporary files")
            .map(|r| s(r.explain.get(lang)))
            .unwrap_or_default(),
    );
    w.set_drawer_per_path(true);
    w.set_drawer_actionable(true);
    w.set_drawer_runnable(true);
    w.set_drawer_checked_count(9);
    w.set_drawer_path_total(12);
    w.set_drawer_chosen(l("可释放 3.4 GB", "frees 3.4 GB"));
    let header = |name: Pair, explain: Pair, size: Pair, checked, verdict| PathRow {
        header: true,
        path: s(pick(name)),
        age: s(pick(explain)),
        size: s(pick(size)),
        checked,
        blocked: false,
        verdict,
    };
    let row = |path: &str, age: Pair, size: &str, checked| PathRow {
        header: false,
        path: s(&format!(r"C:\Users\alex\AppData\Local\Temp\{path}")),
        age: s(pick(age)),
        size: s(size),
        checked,
        blocked: false,
        // Changed in the last 24 hours: better keep, not ticked.
        verdict: if checked || path.starts_with("WeChat") {
            -1
        } else {
            2
        },
    };
    let unknown = (
        "来源不明，只按改动时间判断：24 小时内改过的建议保留，更早的可以清。",
        "Source unknown, judged by age only: changed in the last 24 hours, better keep; older, safe to clean.",
    );
    w.set_drawer_paths(model(vec![
        header(
            ("安装程序临时文件（GUID 命名）", "Installer files (GUID names)"),
            (
                "安装程序和更新程序解压用的临时文件，名字是一串随机编号，装完就不再需要。",
                "Files that installers and updaters unpack, named with a random ID; not needed once installed.",
            ),
            ("2 项 · 2.1 GB", "2 items · 2.1 GB"),
            false,
            0,
        ),
        row("{6E2F1A0B-7C3D-4E5F-9A1B-2C3D4E5F6A7B}", ("2 周前", "2 weeks ago"), "2.1 GB", true),
        row("037106fa-4e50-4887-a7ec-c56d200d5291.tmp", ("2 分钟前", "2 minutes ago"), "11.0 MB", false),
        header(
            ("其他文件夹", "Other folders"),
            unknown,
            ("2 项 · 1.1 GB", "2 items · 1.1 GB"),
            false,
            0,
        ),
        row("WinGet", ("3 周前", "3 weeks ago"), "1.1 GB", true),
        row("hhdl", ("18 小时前", "18 hours ago"), "9.0 MB", false),
        header(
            ("微信、QQ 临时文件", "WeChat and QQ temporary files"),
            (
                "微信、QQ 等腾讯软件收发和打开文件时用的临时文件，可能有还没另存的图片或文件。",
                "Files WeChat, QQ and other Tencent apps use while sending and opening files; may hold pictures or files not saved elsewhere.",
            ),
            ("1 项 · 820 MB", "1 item · 820 MB"),
            false,
            1,
        ),
        row("WeChatOCR", ("5 天前", "5 days ago"), "820 MB", false),
        header(
            ("其他 .log 文件", "Other .log files"),
            unknown,
            ("2 项 · 120 MB", "2 items · 120 MB"),
            true,
            0,
        ),
        row("setup-20261202.log", ("4 周前", "4 weeks ago"), "96 MB", true),
        row("MpCmdRun.log", ("3 天前", "3 days ago"), "24 MB", true),
        header(
            ("Claude Code 会话临时文件", "Claude Code session files"),
            (
                "Claude Code 运行时为会话留下的临时文件，会话结束后就不再需要。",
                "Temporary files Claude Code keeps for its sessions; not needed once a session ends.",
            ),
            ("3 项 · 19.5 MB", "3 items · 19.5 MB"),
            true,
            0,
        ),
        row("claude-session-monitor-AzCvcX", ("1 个月前", "1 month ago"), "6.5 MB", true),
        row("claude-session-monitor-LSxZlL", ("1 个月前", "1 month ago"), "6.5 MB", true),
        row("claude-session-monitor-HRv3ZG", ("1 个月前", "1 month ago"), "6.5 MB", true),
        header(
            ("Bun 运行时解压的库", "Libraries unpacked by Bun"),
            (
                "用 Bun 打包的程序（如 Claude Code）启动时解压的库，下次启动会重新解压。",
                "Libraries that programs built with Bun (such as Claude Code) unpack when they start; unpacked again next time.",
            ),
            ("2 项 · 12.0 MB", "2 items · 12.0 MB"),
            true,
            0,
        ),
        row(".bun-1440683196-ec0fa178f1aa34c.dll", ("2 天前", "2 days ago"), "6.0 MB", true),
        row(".bun-1440683196-7d2e91b04c5a3f1.dll", ("3 天前", "3 days ago"), "6.0 MB", true),
    ]));
}

/// Cleaning in place: four done, one running, three waiting.
fn running(w: &AppWindow) {
    results(w);
    let cards = w.get_cards();
    let mut ticked = 0;
    for i in 0..cards.row_count() {
        let Some(mut card) = cards.row_data(i) else {
            continue;
        };
        if card.checked {
            card.run = match ticked {
                0..=3 => 3,
                4 => 2,
                _ => 1,
            };
            if ticked < 4 {
                card.state = 1;
            }
            ticked += 1;
            cards.set_row_data(i, card);
        }
    }
    w.set_exec_running(true);
    w.set_exec_progress(0.58);
    w.set_exec_done(4);
    w.set_exec_total(8);
}

/// The clean page after cleaning: what was cleaned in the last group, the
/// success note in the summary and the result bar at the bottom.
fn after(w: &AppWindow) {
    w.set_page(1);
    let mut cards = Vec::new();
    // The safe items left unticked ("depends") are still there.
    for (n, row) in SAFE.iter().filter(|r| !r.4).enumerate() {
        cards.push(sample_card(
            cards.len(),
            if n == 0 { 0 } else { -1 },
            row,
            0,
        ));
    }
    for (n, row) in CONFIRM.iter().enumerate() {
        if row.0 .1.starts_with("Large files") {
            continue;
        }
        let mut card = sample_card(cards.len(), if n == 0 { 1 } else { -1 }, row, 1);
        if row.0 .1 == "Hibernation file" {
            card.checked = true;
            card.confirmed = true;
        }
        cards.push(card);
    }
    for (n, row) in MIGRATE.iter().enumerate() {
        cards.push(sample_card(
            cards.len(),
            if n == 0 { 2 } else { -1 },
            row,
            2,
        ));
    }
    let cleaned: Vec<&Row> = SAFE
        .iter()
        .filter(|r| r.4)
        .chain(CONFIRM.iter().filter(|r| r.0 .1.starts_with("Large files")))
        .collect();
    for (n, row) in cleaned.iter().enumerate() {
        let mut card = sample_card(cards.len(), if n == 0 { 3 } else { -1 }, row, 0);
        card.checked = false;
        card.checkable = false;
        card.confirmed = false;
        card.state = 1;
        card.size_kind = 6;
        card.restorable = row.3 == 2;
        card.note = if row.3 == 2 {
            l("3 个文件已移到回收站", "3 files moved to the Recycle Bin")
        } else {
            l("已直接删除", "Deleted directly")
        };
        cards.push(card);
    }
    w.set_cards(model(cards));
    w.set_safe_ticked(0);
    w.set_safe_total(2);
    w.set_cleaned_open(true);
    w.set_cleaned_count(6);
    w.set_any_results(true);
    w.set_chosen_number(s("6.4"));
    w.set_chosen_unit(s("GB"));
    w.set_chosen(s("6.4 GB"));
    w.set_chosen_count(1);
    w.set_chosen_direct(s("6.4 GB"));
    w.set_chosen_recycled(s("0 B"));
    w.set_runnable(true);
    w.set_result_segments(segments([6.4, 0.0, 0.0, 0.0, 0.0], 1.0));
    let legend = |category, value: &str, migrate| LegendItem {
        category,
        value: s(value),
        migrate,
    };
    w.set_legend(model(vec![
        legend(0, "6.4 GB", false),
        legend(1, "0 B", false),
        legend(2, "0 B", false),
        legend(3, "0 B", false),
        legend(4, "9.6 GB", true),
    ]));
    w.set_free_number(s("46.7"));
    w.set_free_gb(46.7);
    w.set_session(l("本次已清理 11.6 GB", "Cleaned 11.6 GB this time"));
    w.set_session_detail(l(
        "C 盘剩余 41.2 GB → 46.7 GB · 6.1 GB 在回收站",
        "Free on C: 41.2 GB → 46.7 GB · 6.1 GB in the Recycle Bin",
    ));
    w.set_toast_text(l(
        "已清理 11.6 GB：5.5 GB 已直接删除（缓存，可自动重新生成），6.1 GB 在回收站",
        "Cleaned 11.6 GB: 5.5 GB deleted directly (caches), 6.1 GB in the Recycle Bin",
    ));
    w.set_toast_restore(l(
        "恢复回收站中的 6.1 GB",
        "Restore the 6.1 GB in the Recycle Bin",
    ));
    w.set_toast_shown(true);
}

fn settings(w: &AppWindow) {
    w.set_page(7);
    let settings = w.global::<AppSettings>();
    settings.set_exclude_dirs(model(vec![
        s(r"D:\Projects\datasets"),
        s(r"C:\Users\alex\VirtualBox VMs"),
    ]));
    settings.set_ignored(model(vec![
        IgnoredItem {
            id: s("docker-vdisk"),
            name: l("Docker Desktop 虚拟磁盘", "Docker Desktop virtual disk"),
        },
        IgnoredItem {
            id: s("hibernation-file"),
            name: l("休眠文件", "Hibernation file"),
        },
    ]));
    settings.set_version(s("0.3.0"));
    settings.set_snapshot_keep(10);
    settings.set_snapshot_size(s("266 KB"));
    let background = w.global::<BackgroundSettings>();
    background.set_tray(true);
    background.set_close_to_tray(true);
    background.set_autostart(false);
    background.set_low_space_gb(20);
}

/// Folders of the made-up drive: path under `C:\` (English names, see
/// [`FOLDER_NAMES`]), size in GB, and the rule that covers it (id, name,
/// category).
type SampleFolder = (&'static str, f64, Option<(&'static str, Pair, Category)>);

/// Folder names of [`DRIVE`] that the Chinese sample shows in Chinese.
const FOLDER_NAMES: [Pair; 1] = [("项目", "Projects")];

/// A folder name of [`DRIVE`] in the interface language.
fn folder_name(name: &str) -> &str {
    FOLDER_NAMES
        .iter()
        .find(|pair| pair.1 == name)
        .map_or(name, |&pair| pick(pair))
}

const DRIVE: [SampleFolder; 37] = [
    (
        "Users/alex/AppData/Local/Docker",
        11.1,
        Some((
            "docker-vdisk",
            ("Docker Desktop 虚拟磁盘", "Docker Desktop virtual disk"),
            Category::Dev,
        )),
    ),
    ("Users/alex/AppData/Local/Programs", 4.5, None),
    (
        "Users/alex/AppData/Local/npm-cache",
        3.8,
        Some(("npm-cache", ("npm 缓存", "npm cache"), Category::Dev)),
    ),
    ("Users/alex/AppData/Local/Packages", 3.2, None),
    ("Users/alex/AppData/Local/JetBrains", 2.4, None),
    (
        "Users/alex/AppData/Local/Microsoft/Edge",
        1.1,
        Some(("edge-cache", ("Edge 缓存", "Edge cache"), Category::Browser)),
    ),
    ("Users/alex/AppData/Local/Microsoft/OneDrive", 0.9, None),
    (
        "Users/alex/AppData/Local/Google/Chrome",
        0.69,
        Some((
            "chrome-cache",
            ("Chrome 缓存", "Chrome cache"),
            Category::Browser,
        )),
    ),
    (
        "Users/alex/AppData/Local/Temp",
        0.6,
        Some((
            "user-temp",
            ("用户临时文件", "User temporary files"),
            Category::System,
        )),
    ),
    (
        "Users/alex/AppData/Local/pip",
        0.25,
        Some(("pip-cache", ("pip 缓存", "pip cache"), Category::Dev)),
    ),
    ("Users/alex/AppData/Roaming/Tencent", 2.1, None),
    ("Users/alex/AppData/Roaming/Code", 1.6, None),
    (
        "Users/alex/Documents/WeChat Files",
        8.4,
        Some((
            "wechat-files",
            ("微信聊天文件", "WeChat files"),
            Category::Chat,
        )),
    ),
    (
        "Users/alex/Documents/Tencent Files",
        1.2,
        Some(("qq-files", ("QQ 聊天文件", "QQ files"), Category::Chat)),
    ),
    ("Users/alex/Documents/Projects", 3.1, None),
    (
        "Users/alex/Downloads",
        9.2,
        Some((
            "downloads-large",
            ("下载文件夹里的大文件", "Large files in Downloads"),
            Category::Personal,
        )),
    ),
    (
        "Users/alex/.gradle",
        2.2,
        Some((
            "gradle-cache",
            ("Gradle 缓存", "Gradle cache"),
            Category::Dev,
        )),
    ),
    (
        "Users/alex/.m2",
        1.1,
        Some((
            "maven-repo",
            ("Maven 本地仓库", "Maven local repository"),
            Category::Dev,
        )),
    ),
    ("Users/alex/Pictures", 3.0, None),
    ("Users/alex/Videos", 2.2, None),
    ("Users/alex/Desktop", 1.4, None),
    (
        "Windows/WinSxS",
        17.3,
        Some((
            "winsxs",
            ("系统组件存储（WinSxS）", "Component store (WinSxS)"),
            Category::System,
        )),
    ),
    ("Windows/System32", 9.8, None),
    ("Windows/Installer", 4.2, None),
    ("Windows/SysWOW64", 2.6, None),
    (
        "Windows/SoftwareDistribution",
        1.6,
        Some((
            "windows-update-cache",
            ("Windows 更新缓存", "Windows Update download cache"),
            Category::System,
        )),
    ),
    ("Windows/Fonts", 0.6, None),
    (
        "Windows/Temp",
        0.4,
        Some((
            "windows-temp",
            ("Windows 临时文件", "Windows temporary files"),
            Category::System,
        )),
    ),
    ("Program Files/Adobe", 5.2, None),
    ("Program Files/Microsoft Office", 3.8, None),
    ("Program Files/JetBrains", 3.4, None),
    ("Program Files/Docker", 2.6, None),
    ("Program Files/WindowsApps", 2.4, None),
    ("Program Files/NVIDIA Corporation", 2.1, None),
    ("Program Files (x86)", 6.5, None),
    ("ProgramData/Microsoft", 3.1, None),
    ("ProgramData/Package Cache", 1.9, None),
];

const NAMES: [&str; 12] = [
    "cache",
    "data",
    "bin",
    "lib",
    "assets",
    "logs",
    "x64",
    "resources",
    "packages",
    "modules",
    "res",
    "v2",
];

/// What a sample folder holds: kinds of files with weights.
type Mix = &'static [(FileKind, u64)];

/// The kinds of files in the sample folder at `path`.
fn mix_for(path: &str) -> Mix {
    use FileKind::*;
    const RULES: [(&str, Mix); 22] = [
        ("Videos", &[(Video, 90), (Image, 10)]),
        ("Pictures", &[(Image, 85), (Video, 15)]),
        (
            "Downloads",
            &[(Installer, 35), (Archive, 30), (Video, 20), (Document, 15)],
        ),
        ("Desktop", &[(Document, 50), (Image, 30), (Archive, 20)]),
        (
            "WeChat Files",
            &[(Image, 40), (Video, 35), (Document, 15), (Archive, 10)],
        ),
        ("Tencent Files", &[(Image, 45), (Video, 30), (Document, 25)]),
        ("Projects", &[(Document, 45), (Image, 25), (Other, 30)]),
        ("Docker", &[(Archive, 85), (Program, 15)]),
        ("npm-cache", &[(Cache, 75), (Archive, 25)]),
        ("Temp", &[(Cache, 80), (Installer, 20)]),
        ("pip", &[(Cache, 60), (Archive, 40)]),
        ("Edge", &[(Cache, 85), (Other, 15)]),
        ("Chrome", &[(Cache, 85), (Other, 15)]),
        (".gradle", &[(Archive, 80), (Cache, 20)]),
        (".m2", &[(Archive, 90), (Other, 10)]),
        ("Installer", &[(Installer, 90), (Other, 10)]),
        ("Package Cache", &[(Installer, 80), (Program, 20)]),
        ("SoftwareDistribution", &[(Cache, 50), (Installer, 50)]),
        ("Fonts", &[(Other, 100)]),
        ("Tencent", &[(Program, 40), (Cache, 40), (Image, 20)]),
        ("Packages", &[(Cache, 50), (Program, 30), (Image, 20)]),
        ("OneDrive", &[(Document, 50), (Image, 30), (Program, 20)]),
    ];
    for (end, mix) in RULES {
        if path.ends_with(end) {
            return mix;
        }
    }
    &[(Program, 65), (Other, 25), (Image, 10)]
}

/// A made-up drive: the folders of [`DRIVE`], each filled with random
/// subfolders.
struct SampleDrive {
    /// `(parent, name, own usage)`, parents first; index + 1 is the node.
    nodes: Vec<(usize, OsString, Usage)>,
    /// Space of each node's files by kind, as `nodes`.
    kinds: Vec<KindSizes>,
    seed: u64,
}

impl SampleDrive {
    fn random(&mut self) -> u64 {
        // xorshift64: the same drive every time.
        self.seed ^= self.seed << 13;
        self.seed ^= self.seed >> 7;
        self.seed ^= self.seed << 17;
        self.seed
    }

    fn add(&mut self, parent: usize, name: impl Into<OsString>) -> usize {
        self.nodes.push((parent, name.into(), Usage::default()));
        self.kinds.push(KindSizes::default());
        self.nodes.len()
    }

    /// Puts `bytes` of files in `node`: most of one kind of `mix` (picked
    /// by weight), the rest of another.
    fn add_files(&mut self, node: usize, bytes: u64, mix: Mix) {
        if node == 0 || bytes == 0 {
            return;
        }
        let own = &mut self.nodes[node - 1].2;
        own.files += bytes / 300_000 + 1;
        own.logical += bytes;
        own.allocated += bytes;
        let total: u64 = mix.iter().map(|m| m.1).sum::<u64>().max(1);
        let mut pick = || {
            let mut r = self.random() % total;
            for &(kind, weight) in mix {
                if r < weight {
                    return kind;
                }
                r -= weight;
            }
            FileKind::Other
        };
        let (main, second) = (pick(), pick());
        let kinds = &mut self.kinds[node - 1];
        kinds.add(main, bytes * 4 / 5);
        kinds.add(second, bytes - bytes * 4 / 5);
    }

    /// Fills `node` with `bytes` in about `budget` subfolders.
    fn fill(&mut self, node: usize, bytes: u64, budget: usize, depth: u32, mix: Mix) {
        if budget == 0 || depth > 9 || bytes < 256 * 1024 {
            self.add_files(node, bytes, mix);
            return;
        }
        let own = bytes * (5 + self.random() % 25) / 100;
        self.add_files(node, own, mix);
        let count = (2 + self.random() as usize % 14).min(budget);
        // Uneven shares, like real folders: a few large, many small.
        let weights: Vec<f64> = (0..count)
            .map(|_| ((self.random() % 1000) as f64 / 1000.0 + 0.02).powi(3))
            .collect();
        let total: f64 = weights.iter().sum();
        let rest = (budget - count) as f64;
        for (i, weight) in weights.iter().enumerate() {
            let share = weight / total;
            let name = format!("{}-{i}", NAMES[self.random() as usize % NAMES.len()]);
            let child = self.add(node, name);
            let child_budget = (rest * share).round() as usize;
            let child_bytes = ((bytes - own) as f64 * share) as u64;
            self.fill(child, child_bytes, child_budget, depth + 1, mix);
        }
    }
}

/// The made-up drive read on the space map, then the disks page as opened
/// from the navigation (the cards are this computer's drives).
fn disks_after_map(w: &AppWindow) {
    treemap(w, 20_000);
    let Some(tree) = space::shown_tree() else {
        return;
    };
    let gb = |size: f64| (size * 1024.0 * 1024.0 * 1024.0) as u64;
    let drive = Drive {
        tree,
        from_mft: true,
        elapsed: Duration::from_millis(6200),
        skipped: 0,
    };
    let report = crate::disks_page::Report::sample(
        drive,
        &[
            (r"C:\pagefile.sys", gb(9.6), 0),
            (
                r"C:\Users\alex\AppData\Local\Docker\wsl\disk\docker_data.vhdx",
                gb(8.7),
                2,
            ),
            (
                r"C:\Users\alex\Downloads\ubuntu-24.04-desktop-amd64.iso",
                gb(5.7),
                95,
            ),
            (r"C:\hiberfil.sys", gb(4.8), 0),
            (
                pick((
                    r"C:\Users\alex\Documents\WeChat Files\wxid_a1\FileStorage\Video\家庭聚会.mp4",
                    r"C:\Users\alex\Documents\WeChat Files\wxid_a1\FileStorage\Video\family-dinner.mp4",
                )),
                gb(1.3),
                40,
            ),
            // Under 1 GB: not listed.
            (r"C:\Users\alex\Videos\clip.mp4", gb(0.6), 3),
        ],
    );
    crate::disks_page::adopt(w, 'C', report);
    let weak = w.as_weak();
    slint::Timer::single_shot(Duration::from_millis(300), move || {
        if let Some(w) = weak.upgrade() {
            w.invoke_go(crate::ui::page::DISKS);
        }
    });
}

/// Shows the space map of a made-up drive with about `folders` folders.
fn treemap(w: &AppWindow, folders: usize) {
    let started = Instant::now();
    let mut drive = SampleDrive {
        nodes: Vec::with_capacity(folders),
        kinds: Vec::with_capacity(folders),
        seed: 0x2545_F491_4F6C_DD1D,
    };
    let gb = |size: f64| (size * 1024.0 * 1024.0 * 1024.0) as u64;
    let total_gb: f64 = DRIVE.iter().map(|d| d.1).sum();
    let mut index: HashMap<String, usize> = HashMap::new();
    let mut rules: Vec<RuleClass> = Vec::new();
    let mut marks = Vec::new();
    let mut leaves = Vec::new();
    for (path, size, rule) in DRIVE {
        let mut parent = 0;
        let mut so_far = String::new();
        for part in path.split('/') {
            so_far.push('/');
            so_far.push_str(part);
            parent = match index.get(&so_far) {
                Some(&node) => node,
                None => {
                    let node = drive.add(parent, folder_name(part));
                    index.insert(so_far.clone(), node);
                    node
                }
            };
        }
        if let Some((id, name, category)) = rule {
            marks.push((parent, rules.len() as u32));
            rules.push(RuleClass {
                id: id.to_string(),
                name: pick(name).to_string(),
                category,
            });
        }
        leaves.push((
            parent,
            gb(size),
            (folders as f64 * size / total_gb) as usize,
            mix_for(path),
        ));
    }
    for (node, bytes, budget, mix) in leaves {
        drive.fill(node, bytes, budget, 0, mix);
    }
    // pagefile.sys and hiberfil.sys.
    let root_files = Usage {
        files: 2,
        logical: gb(14.4),
        allocated: gb(14.4),
    };
    let mut tree = match DirTree::from_nodes(Path::new(r"C:\"), root_files, drive.nodes) {
        Ok(tree) => tree,
        Err(err) => {
            tracing::error!(%err, "cannot build the sample drive");
            return;
        }
    };
    let ids: Vec<NodeId> = tree.ids().collect();
    let mut root_kinds = KindSizes::default();
    root_kinds.add(FileKind::Program, root_files.allocated);
    tree.set_kinds(ids[0], root_kinds);
    for (id, kinds) in ids.into_iter().skip(1).zip(drive.kinds) {
        tree.set_kinds(id, kinds);
    }
    tracing::info!(
        folders = tree.len(),
        ms = started.elapsed().as_millis() as u64,
        "sample drive built"
    );
    let ids: Vec<String> = rules.iter().map(|r| r.id.clone()).collect();
    // `DISKMATE_MAP_WALK=1`: as if read folder by folder, with the hint.
    let walked = std::env::var_os(MAP_WALK_ENV).is_some();
    let data = space::Data::new(
        Drive {
            tree: std::sync::Arc::new(tree),
            from_mft: !walked,
            elapsed: Duration::from_millis(if walked { 93_900 } else { 6200 }),
            skipped: 0,
        },
        rules,
        &marks,
        HashMap::new(),
    )
    .made_up();
    let data = if walked { data.walked() } else { data };
    space::set_data(w, data);
    space::set_findings(w, ids.iter().map(String::as_str));
    if let Ok(path) = std::env::var(MAP_PATH_ENV) {
        space::go_into(w, path.split(['/', '\\']));
    }
    if let Some(depth) = std::env::var(MAP_DEPTH_ENV)
        .ok()
        .and_then(|d| d.parse().ok())
    {
        space::set_depth(w, depth);
    }
    w.set_page(9);
    if let Ok(name) = std::env::var(MAP_HOVER_ENV) {
        // Once the map has its size and is drawn.
        let weak = w.as_weak();
        slint::Timer::single_shot(Duration::from_millis(400), move || {
            if let Some(w) = weak.upgrade() {
                space::hover_named(&w, &name);
            }
        });
    }
}
