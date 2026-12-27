//! Sample data for screenshots: `DISKMATE_PREVIEW=<page>` fills the window
//! with the example figures of the design (docs/design), so that the app
//! and the design can be compared page by page. Nothing is scanned or
//! changed. `DISKMATE_SNAPSHOT=<file.png>` saves what the window shows just
//! before `DISKMATE_EXIT_AFTER_MS` closes it.
//!
//! The sample names are Chinese, like the design's.

use std::path::Path;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};

use crate::{AppWindow, Card, CategoryChip, ExecRow, LegendItem, PathRow, Segment, Theme};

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

/// Applies the preview settings from the environment, if any.
pub fn apply(window: &AppWindow) {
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
    home(window);
    match page.as_str() {
        "scanning" => scanning(window),
        "results" => results(window),
        "drawer" => {
            results(window);
            drawer(window);
        }
        "done" => done(window),
        // The results page after "Done" on the finish page.
        "after" => after(window),
        "menu" => {
            results(window);
            window.set_menu_open(true);
        }
        "about" => window.set_page(3),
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

fn home(w: &AppWindow) {
    w.set_free_number(s("311"));
    w.set_free_unit(s("GB"));
    w.set_disk_used(s("165 GB"));
    w.set_disk_total(s("476 GB"));
    w.set_disk_segments(model(vec![Segment {
        start: 0.0,
        length: 165.0 / 476.0,
        category: -1,
    }]));
}

fn scanning(w: &AppWindow) {
    w.set_scanning(true);
    w.set_resolving(false);
    w.set_scan_progress(0.62);
    w.set_scan_found_number(s("13.4"));
    w.set_scan_found_unit(s("GB"));
    w.set_scan_current(s(r"C:\Users\zhou\Downloads\ubuntu-24.04-desktop-amd64.iso"));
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

/// A results row: name, category, icon, how, ticked, size, size kind,
/// space taken, space taken in GB (for the bar).
type Row = (
    &'static str,
    i32,
    i32,
    i32,
    bool,
    &'static str,
    i32,
    &'static str,
    f32,
);

const SAFE: [Row; 8] = [
    ("npm 缓存", 2, 5, 1, true, "3.8 GB", 0, "", 3.8),
    ("Edge 缓存", 1, 1, 1, true, "1.1 GB", 0, "", 1.1),
    ("Chrome 缓存", 1, 1, 1, true, "687 MB", 0, "", 0.67),
    ("pip 缓存", 2, 5, 1, true, "248 MB", 0, "", 0.24),
    ("缩略图缓存", 0, 6, 1, true, "231 MB", 0, "", 0.23),
    ("崩溃转储", 0, 7, 1, true, "146 MB", 0, "", 0.14),
    ("用户临时文件", 0, 8, 1, true, "38 MB", 0, "", 0.04),
    (
        "Windows 更新下载缓存",
        0,
        9,
        1,
        false,
        "8.5 MB",
        0,
        "",
        0.01,
    ),
];
const CONFIRM: [Row; 3] = [
    (
        "系统组件存储（WinSxS）",
        0,
        10,
        3,
        false,
        "17.3 GB",
        3,
        "",
        17.3,
    ),
    (
        "Docker Desktop 虚拟磁盘",
        2,
        11,
        4,
        false,
        "11.1 GB",
        2,
        "",
        11.1,
    ),
    (
        "下载文件夹里的大文件",
        3,
        9,
        2,
        true,
        "6.1 GB",
        1,
        "7.5 GB",
        7.5,
    ),
];
const MIGRATE: [Row; 1] = [("微信文件", 4, 4, 5, false, "9.6 GB", 5, "", 9.6)];

fn results(w: &AppWindow) {
    w.set_page(1);
    let mut cards = Vec::new();
    for (group, rows) in [(0, &SAFE[..]), (1, &CONFIRM[..]), (2, &MIGRATE[..])] {
        for (i, &(name, category, icon, how, checked, size, size_kind, used, gb)) in
            rows.iter().enumerate()
        {
            cards.push(Card {
                id: cards.len() as i32,
                header: if i == 0 { group } else { -1 },
                name: s(name),
                category,
                icon,
                how,
                checkable: how != 5,
                checked,
                confirmed: group == 1 && checked,
                admin: how != 5 && (name.starts_with("Windows") || name.contains("WinSxS")),
                size: s(size),
                size_kind,
                used: s(used),
                bar: (gb / 17.3f32).sqrt(),
                state: 0,
                note: s(""),
            });
        }
    }
    w.set_cards(model(cards));
    w.set_any_results(true);
    w.set_chosen_number(s("12.4"));
    w.set_chosen_unit(s("GB"));
    w.set_chosen(s("12.4 GB"));
    w.set_chosen_count(8);
    w.set_chosen_direct(s("6.3 GB"));
    w.set_chosen_recycled(s("6.1 GB"));
    w.set_unknown_names(s("WinSxS、Docker"));
    w.set_runnable(true);
    w.set_result_segments(segments([0.415, 1.8, 4.05, 6.1, 0.0], 1.0));
    let legend = |category, value: &str, migrate| LegendItem {
        category,
        value: s(value),
        migrate,
    };
    w.set_legend(model(vec![
        legend(0, "415 MB", false),
        legend(1, "1.8 GB", false),
        legend(2, "4.0 GB", false),
        legend(3, "6.1 GB", false),
        legend(4, "9.6 GB", true),
    ]));
}

fn drawer(w: &AppWindow) {
    w.set_drawer_name(s("下载文件夹里的大文件"));
    w.set_drawer_category(3);
    w.set_drawer_icon(9);
    w.set_drawer_group(1);
    w.set_drawer_how(2);
    w.set_drawer_used(s("7.5 GB"));
    w.set_drawer_chosen(s("6.1 GB"));
    w.set_drawer_explain(s("超过 500 MB 或半年没有打开过的下载文件。安装包、镜像这类下载完就用不上的可以删；里面也可能有你自己的资料，请逐个看过再勾选。"));
    w.set_drawer_per_path(true);
    w.set_drawer_actionable(true);
    w.set_drawer_runnable(true);
    w.set_drawer_checked_count(3);
    let row = |path: &str, age: &str, size: &str, checked| PathRow {
        path: s(path),
        age: s(age),
        size: s(size),
        checked,
        blocked: false,
    };
    w.set_drawer_paths(model(vec![
        row(
            r"C:\Users\zhou\Downloads\ubuntu-24.04-desktop-amd64.iso",
            "8 个月前",
            "5.8 GB",
            true,
        ),
        row(
            r"C:\Users\zhou\Downloads\项目资料-2025.zip",
            "2 个月前",
            "1.4 GB",
            false,
        ),
        row(
            r"C:\Users\zhou\Downloads\WeChatSetup.exe",
            "1 年前",
            "212 MB",
            true,
        ),
        row(
            r"C:\Users\zhou\Downloads\VSCodeUserSetup-x64.exe",
            "7 个月前",
            "96 MB",
            true,
        ),
    ]));
    w.set_drawer_open(true);
}

fn done(w: &AppWindow) {
    w.set_page(2);
    let row = |name: &str, category, icon, message: &str, freed: &str, recycled| ExecRow {
        name: s(name),
        category,
        icon,
        status: 2,
        message: s(message),
        freed: s(freed),
        recycled,
    };
    w.set_exec_rows(model(vec![
        row("npm 缓存", 2, 5, "已删除", "3.8 GB", false),
        row(
            "Edge 缓存",
            1,
            1,
            "已删除，3 个正在使用的文件已跳过",
            "1.1 GB",
            false,
        ),
        row("Chrome 缓存", 1, 1, "已删除", "687 MB", false),
        row("pip 缓存", 2, 5, "已删除", "248 MB", false),
        row("缩略图缓存", 0, 6, "已删除", "231 MB", false),
        row("崩溃转储", 0, 7, "已删除", "146 MB", false),
        row("用户临时文件", 0, 8, "已删除", "38 MB", false),
        row(
            "下载文件夹里的大文件",
            3,
            9,
            "3 个文件已移到回收站",
            "6.1 GB",
            true,
        ),
    ]));
    w.set_exec_done(8);
    w.set_exec_progress(1.0);
    w.set_exec_segments(segments([0.415, 1.8, 4.05, 0.0, 0.0], 1.0));
    w.set_exec_freed_value(6.3);
    w.set_exec_freed_unit(s("GB"));
    w.set_exec_recycled(s("6.1 GB"));
    w.set_exec_free_before(s("311 GB"));
    w.set_exec_free_after(s("317.3 GB"));
    w.set_exec_free_change(s("+6.3 GB"));
    w.set_exec_running(false);
}

/// The results page once the cleaning of the finish page above is done:
/// what was cleaned moved to the last group, Edge cache kept with what
/// is left, the rest as it was.
fn after(w: &AppWindow) {
    results(w);
    let cards = w.get_cards();
    // Each row with its group, read from the headings before they move.
    let mut group = -1;
    let rows: Vec<(Card, i32)> = (0..cards.row_count())
        .filter_map(|i| cards.row_data(i))
        .map(|card| {
            if card.header >= 0 {
                group = card.header;
            }
            (card, group)
        })
        .collect();
    let (done, left): (Vec<_>, Vec<_>) = rows
        .into_iter()
        .partition(|(card, _)| card.checked && card.name.as_str() != "Edge 缓存");
    let mut cards = Vec::new();
    let mut previous = -1;
    for (mut card, group) in left {
        if card.name.as_str() == "Edge 缓存" {
            card.checked = false;
            card.state = 2;
            card.note = s("已直接删除，释放 1.0 GB。3 个文件正在使用，已跳过。");
            card.size = s("96 MB");
            card.bar = (0.09f32 / 17.3).sqrt();
        }
        card.header = if group != previous { group } else { -1 };
        previous = group;
        cards.push(card);
    }
    for (i, (mut card, _)) in done.into_iter().enumerate() {
        card.header = if i == 0 { 3 } else { -1 };
        card.checkable = false;
        card.checked = false;
        card.confirmed = false;
        card.state = 1;
        card.size_kind = 6;
        card.bar = 0.0;
        card.note = s(if card.how == 2 {
            "已移到回收站 6.1 GB。"
        } else {
            "已直接删除。"
        });
        cards.push(card);
    }
    for (i, card) in cards.iter_mut().enumerate() {
        card.id = i as i32;
    }
    w.set_cards(model(cards));
    w.set_chosen_number(s("0"));
    w.set_chosen_unit(s("B"));
    w.set_chosen(s("0 B"));
    w.set_chosen_count(0);
    w.set_chosen_direct(s("0 B"));
    w.set_chosen_recycled(s("0 B"));
    w.set_runnable(false);
    w.set_result_segments(model(
        (0..5)
            .map(|category| Segment {
                start: 0.0,
                length: 0.0,
                category,
            })
            .collect(),
    ));
    let legend = |category, value: &str, migrate| LegendItem {
        category,
        value: s(value),
        migrate,
    };
    w.set_legend(model(vec![
        legend(0, "0 B", false),
        legend(1, "0 B", false),
        legend(2, "0 B", false),
        legend(3, "0 B", false),
        legend(4, "9.6 GB", true),
    ]));
}
