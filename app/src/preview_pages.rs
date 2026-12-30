//! Sample data of the growth, migrate, software and disks pages for
//! `DISKMATE_PREVIEW` (see [`crate::preview`]): the design's example
//! figures, so that the app and docs/design/v0.3 can be compared page by
//! page. Nothing is read or changed. Texts with Chinese in them are
//! `(Chinese, English)` pairs, like in [`crate::preview`].

use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};

use crate::preview::{l, pick};
use crate::{
    AppLine, AppWindow, ChartDot, ChatPick, DiskCard, DiskFile, DiskFolder, DisksData, DrivePick,
    FolderPick, GrowthData, GrowthLine, LeftoverLine, MenuItem, MigrateData, MovePlan, MoveState,
    Segment, SoftwareData,
};

fn model<T: Clone + 'static>(items: Vec<T>) -> ModelRc<T> {
    ModelRc::new(VecModel::from(items))
}

fn s(text: &str) -> SharedString {
    text.into()
}

/// Fills in a page; returns the page number to show, if `page` is one of
/// these.
pub fn apply(w: &AppWindow, page: &str) -> Option<i32> {
    match page {
        "growth" => {
            growth(w);
            Some(2)
        }
        "growth-empty" => {
            growth(w);
            let data = w.global::<GrowthData>();
            data.set_state(2);
            data.set_note(l("C 盘 · 有 1 份快照", "C: · 1 snapshot"));
            data.set_empty_title(l(
                "再拍一次才能对比增长",
                "Take one more snapshot to see the growth",
            ));
            data.set_empty_text(l(
                "已有一份快照（今天 09:12）。过几天再拍一次，或者再做一次能读到整个盘的扫描，这里就会列出涨得最多的文件夹。",
                "There is one snapshot (Today 09:12). Take another in a few days, or scan with administrator rights, and the folders that grew the most show here.",
            ));
            Some(2)
        }
        "growth-taking" => {
            growth(w);
            let data = w.global::<GrowthData>();
            data.set_state(1);
            data.set_note(l("C 盘 · 还没有快照", "C: · no snapshot yet"));
            data.set_empty_title(l("还没有可以对比的快照", "No snapshot to compare yet"));
            data.set_empty_text(l(
                "普通扫描只读清理规则用到的文件夹，拿不到整个盘的目录树，所以不会留下快照。",
                "A normal scan only reads the folders the cleaning rules need, not the whole drive, so it leaves no snapshot.",
            ));
            data.set_taking(true);
            data.set_take_title(l(
                "没有授权，正在逐个文件夹读取 C 盘，要几分钟，可以随时取消",
                "No administrator rights: reading C: folder by folder, this takes a few minutes",
            ));
            data.set_take_fraction(0.42);
            data.set_take_detail(l(
                r"41.2 万 个文件 · 82.1 GB · C:\Users\alex\AppData\Local\Microsoft\Edge",
                r"412,000 files · 82.1 GB · C:\Users\alex\AppData\Local\Microsoft\Edge",
            ));
            Some(2)
        }
        p if p.starts_with("migrate") => {
            migrate(w, p);
            Some(3)
        }
        "software" => {
            software(w);
            Some(4)
        }
        "software-leftovers" => {
            software(w);
            w.global::<SoftwareData>().set_tab(1);
            Some(4)
        }
        // A program being uninstalled, and the note after another one was.
        "software-uninstall" => {
            software(w);
            let data = w.global::<SoftwareData>();
            if let Some(mut line) = data.get_apps().row_data(1) {
                line.uninstalling = true;
                data.get_apps().set_row_data(1, line);
            }
            data.set_message(l(
                "已卸载「Docker Desktop」，发现 2 个可能的残留",
                "Uninstalled Docker Desktop. Found 2 possible leftovers",
            ));
            data.set_message_ok(true);
            data.set_message_link(l("查看卸载残留", "Show leftovers"));
            Some(4)
        }
        "disks" => {
            disks(w);
            Some(5)
        }
        _ => None,
    }
}

/// A `(Chinese, English)` pair of sample texts.
type Pair = (&'static str, &'static str);

fn growth(w: &AppWindow) {
    let data = w.global::<GrowthData>();
    data.set_state(3);
    data.set_note(l(
        "C 盘 · 和上次快照对比",
        "C: · compared with the previous snapshot",
    ));
    data.set_drive(s("C:"));
    data.set_drives(model(vec![
        MenuItem {
            text: s("C:"),
            checked: true,
            separated: false,
            enabled: true,
        },
        MenuItem {
            text: s("D:"),
            checked: false,
            separated: false,
            enabled: true,
        },
    ]));
    data.set_pair(l(
        "12月20日 18:30 → 今天 09:12",
        "Dec 20 18:30 → Today 09:12",
    ));
    data.set_used_delta(s("+5.9 GB"));
    data.set_used_range(s("189.9 GB → 195.8 GB"));
    data.set_top_name(s("Downloads"));
    data.set_top_detail(l("+2.1 GB，+9.9%", "+2.1 GB, +9.9%"));
    data.set_new_count(l("1 个", "1"));
    data.set_new_detail(s("ms-playwright 980 MB"));
    let used = [
        186.0, 186.4, 186.9, 187.6, 188.0, 188.9, 189.3, 189.9, 191.0, 195.8,
    ];
    let alert = 217.0;
    let (low, high) = (186.0 - 4.0, alert + 4.0);
    let y = |v: f64| 1.0 - (v - low) / (high - low);
    let dots: Vec<ChartDot> = used
        .iter()
        .enumerate()
        .map(|(i, v)| ChartDot {
            x: i as f32 / 9.0,
            y: y(*v) as f32,
        })
        .collect();
    data.set_chart_dots(model(dots));
    data.set_chart_labels(model(
        [
            "10/18", "10/25", "11/1", "11/8", "11/15", "11/22", "11/29", "12/6", "12/20", "12/27",
        ]
        .iter()
        .map(|l| s(l))
        .collect(),
    ));
    data.set_alert_y(y(alert) as f32);
    data.set_alert_label(l("剩余 20 GB 提醒线", "20 GB free alert line"));
    let row = |path: &str, before: &str, after: &str, delta: &str, bar, pct: &str, new, action| {
        GrowthLine {
            path: s(path),
            before: s(before),
            after: s(after),
            delta: s(delta),
            bar,
            percent: s(pct),
            is_new: new,
            action,
        }
    };
    data.set_rows(model(vec![
        row(
            r"C:\Users\alex\Downloads",
            "21.3 GB",
            "23.4 GB",
            "+2.1 GB",
            1.0,
            "+9.9%",
            false,
            2,
        ),
        row(
            r"C:\Users\alex\AppData\Local\Docker\wsl",
            "9.7 GB",
            "11.1 GB",
            "+1.4 GB",
            0.67,
            "+14%",
            false,
            1,
        ),
        row(
            r"C:\Users\alex\AppData\Local\ms-playwright",
            "",
            "980 MB",
            "+980 MB",
            0.46,
            "",
            true,
            0,
        ),
        row(
            r"C:\Users\alex\Documents\WeChat Files",
            "7.5 GB",
            "8.4 GB",
            "+900 MB",
            0.42,
            "+12%",
            false,
            3,
        ),
        row(
            r"C:\Users\alex\AppData\Local\npm-cache",
            "3.2 GB",
            "3.8 GB",
            "+620 MB",
            0.29,
            "+19%",
            false,
            1,
        ),
        row(
            r"C:\Windows\SoftwareDistribution\Download",
            "120 MB",
            "670 MB",
            "+550 MB",
            0.26,
            "+458%",
            false,
            1,
        ),
        row(
            r"C:\Users\alex\AppData\Local\Microsoft\Edge\User Data",
            "1.4 GB",
            "1.7 GB",
            "+310 MB",
            0.15,
            "+22%",
            false,
            1,
        ),
        row(
            r"C:\Users\alex\AppData\Local\Temp",
            "310 MB",
            "580 MB",
            "+270 MB",
            0.13,
            "+87%",
            false,
            1,
        ),
        row(
            r"C:\Users\alex\AppData\Roaming\Code",
            "860 MB",
            "1.0 GB",
            "+180 MB",
            0.09,
            "+21%",
            false,
            0,
        ),
        row(
            r"C:\ProgramData\Package Cache",
            "2.2 GB",
            "2.4 GB",
            "+150 MB",
            0.07,
            "+7%",
            false,
            0,
        ),
    ]));
}

fn migrate(w: &AppWindow, page: &str) {
    let data = w.global::<MigrateData>();
    let folder = |name, path: &str, files, size: &str, checked, icon| FolderPick {
        name: s(pick(name)),
        path: s(path),
        files: s(pick(files)),
        size: s(size),
        checked,
        icon,
    };
    data.set_folders(model(vec![
        folder(
            ("下载", "Downloads"),
            r"C:\Users\alex\Downloads",
            ("1,862 个文件", "1,862 files"),
            "23.4 GB",
            true,
            0,
        ),
        folder(
            ("视频", "Videos"),
            r"C:\Users\alex\Videos",
            ("214 个文件", "214 files"),
            "18.7 GB",
            true,
            1,
        ),
        folder(
            ("文档", "Documents"),
            r"C:\Users\alex\Documents",
            ("9,431 个文件", "9,431 files"),
            "12.8 GB",
            false,
            2,
        ),
        folder(
            ("图片", "Pictures"),
            r"C:\Users\alex\Pictures",
            ("3,120 个文件", "3,120 files"),
            "6.2 GB",
            false,
            3,
        ),
        folder(
            ("桌面", "Desktop"),
            r"C:\Users\alex\Desktop",
            ("96 个文件", "96 files"),
            "4.1 GB",
            false,
            4,
        ),
        folder(
            ("音乐", "Music"),
            r"C:\Users\alex\Music",
            ("188 个文件", "188 files"),
            "900 MB",
            false,
            5,
        ),
    ]));
    let chat = |name, path: &str, size: &str| ChatPick {
        name: s(pick(name)),
        path: s(path),
        size: s(size),
    };
    data.set_chats(model(vec![
        chat(
            ("微信", "WeChat"),
            r"C:\Users\alex\Documents\WeChat Files",
            "8.4 GB",
        ),
        chat(
            ("QQ", "QQ"),
            r"C:\Users\alex\Documents\Tencent Files",
            "1.2 GB",
        ),
        chat(
            ("企业微信", "WeCom"),
            r"C:\Users\alex\Documents\WXWork",
            "620 MB",
        ),
    ]));
    data.set_picked(l("已选 2 个 · 42.1 GB", "2 picked · 42.1 GB"));
    data.set_can_next(true);
    let drive =
        |name: &str, free: &str, used, adds, after: &str, enabled, reason: &str, kind| DrivePick {
            name: s(name),
            free: s(free),
            used,
            adds,
            after: s(after),
            enabled,
            reason: s(reason),
            kind,
        };
    data.set_drives(model(vec![
        drive(
            pick(("D: 数据", "D: Data")),
            pick(("剩余 612 GB / 931 GB", "612 GB free of 931 GB")),
            0.34,
            0.045,
            pick(("迁移后剩余 570 GB", "570 GB free after the move")),
            true,
            "",
            0,
        ),
        drive(
            pick(("E: 工作", "E: Work")),
            pick(("剩余 88.5 GB / 465 GB", "88.5 GB free of 465 GB")),
            0.81,
            0.09,
            pick(("迁移后剩余 46.4 GB", "46.4 GB free after the move")),
            true,
            "",
            0,
        ),
        drive(
            pick(("F: U 盘", "F: USB drive")),
            pick(("剩余 31 GB / 58.6 GB", "31 GB free of 58.6 GB")),
            0.47,
            0.0,
            "",
            false,
            pick((
                "可移动盘拔掉后文件夹会找不到，不能作为目标",
                "A removable drive cannot be the target: the folders are lost when it is unplugged",
            )),
            1,
        ),
        drive(
            r"Z: \\nas\share",
            "",
            0.49,
            0.0,
            "",
            false,
            pick((
                "网络盘断开后文件夹会找不到，不能作为目标",
                "A network drive cannot be the target: the folders are lost when it disconnects",
            )),
            2,
        ),
    ]));
    data.set_drive(0);
    data.set_need(l(
        r"需要 42.1 GB。迁移后的位置：D:\Users\alex\Downloads、D:\Users\alex\Videos，可以改。",
        r"42.1 GB needed. New locations: D:\Users\alex\Downloads, D:\Users\alex\Videos (you can change them).",
    ));
    data.set_names(model(vec![l("下载", "Downloads"), l("视频", "Videos")]));
    data.set_destinations(model(vec![
        s(r"D:\Users\alex\Downloads"),
        s(r"D:\Users\alex\Videos"),
    ]));
    data.set_plans(model(vec![
        MovePlan {
            name: l("下载", "Downloads"),
            from: s(r"C:\Users\alex\Downloads"),
            to: s(r"D:\Users\alex\Downloads"),
            files: s("1,862"),
            size: s("23.4 GB"),
        },
        MovePlan {
            name: l("视频", "Videos"),
            from: s(r"C:\Users\alex\Videos"),
            to: s(r"D:\Users\alex\Videos"),
            files: s("214"),
            size: s("18.7 GB"),
        },
    ]));
    data.set_system_free_label(l(
        "C 盘剩余（清空回收站后）",
        "Free on C: (after emptying the Recycle Bin)",
    ));
    data.set_system_free(s("41.2 GB → 83.3 GB"));
    data.set_target_free_label(l("D 盘剩余", "Free on D:"));
    data.set_target_free(s("612 GB → 570 GB"));
    data.set_eta(l("约 6 分钟", "about 6 minutes"));
    data.set_how_copy(l(
        "把文件复制到 D 盘，显示进度",
        "Copy the files to D:, with progress",
    ));
    data.set_how_files(l(
        "处理 C 盘上的原文件（下面选）；写入操作记录，可以撤销",
        "Handle the original files on C: (choose below); it goes into the history and can be undone",
    ));
    data.set_cleanup(0);
    data.set_close_hint(l(
        "迁移中用到这些文件夹的程序最好先关掉",
        "Close programs that use these folders first",
    ));
    data.set_safe_text(l(
        "取消或出错时会把文件夹位置改回去，并删除 D 盘上已复制的部分。",
        "Cancelling or an error changes the location back and deletes what was copied to D:.",
    ));
    let state = |name: Pair, detail: &str, size: &str, state, icon, path: &str| MoveState {
        name: s(pick(name)),
        detail: s(detail),
        size: s(size),
        state,
        icon,
        path: s(path),
    };
    match page {
        "migrate-2" => data.set_step(2),
        "migrate-3" => data.set_step(3),
        "migrate-4" => {
            data.set_step(4);
            data.set_percent(s("58%"));
            data.set_progress(l(
                "24.4 GB / 42.1 GB · 剩余约 3 分钟",
                "24.4 GB / 42.1 GB · about 3 minutes left",
            ));
            data.set_fraction(0.58);
            data.set_current(l("视频 · 正在复制 61 / 214", "Videos · Copying 61 / 214"));
            data.set_states(model(vec![
                state(
                    ("下载", "Downloads"),
                    pick((
                        "已复制并核对 1,862 个文件",
                        "1,862 files copied and checked",
                    )),
                    "23.4 GB",
                    2,
                    0,
                    "",
                ),
                state(
                    ("视频", "Videos"),
                    pick(("正在复制 61 / 214", "Copying 61 / 214")),
                    "18.7 GB",
                    1,
                    1,
                    "",
                ),
            ]));
        }
        "migrate-5" => {
            data.set_step(5);
            data.set_done_title(l("已迁移 42.1 GB 到 D 盘", "Moved 42.1 GB to D:"));
            data.set_done_free(l(
                "C 盘剩余 41.2 GB → 83.3 GB",
                "Free on C: 41.2 GB → 83.3 GB",
            ));
            data.set_done_gain(l(
                "+42.1 GB（清空回收站后）",
                "+42.1 GB (once the Recycle Bin is emptied)",
            ));
            data.set_done_note(l("C 盘上的原文件在回收站里，确认一切正常后再清空回收站。", "The original files from C: are in the Recycle Bin; empty it once everything works."));
            data.set_states(model(vec![
                state(
                    ("下载", "Downloads"),
                    r"D:\Users\alex\Downloads",
                    "23.4 GB",
                    2,
                    0,
                    r"D:\Users\alex\Downloads",
                ),
                state(
                    ("视频", "Videos"),
                    r"D:\Users\alex\Videos",
                    "18.7 GB",
                    2,
                    1,
                    r"D:\Users\alex\Videos",
                ),
            ]));
        }
        "migrate-fail" => {
            data.set_step(6);
            data.set_fail_title(l(
                "迁移没有完成，已经回退",
                "The move did not finish and was rolled back",
            ));
            data.set_fail_text(l(
                r"迁移「视频」时出错：C:\Users\alex\Videos\IMG_4417.MOV 被其他程序占用。所有文件夹仍在 C 盘原位置，文件完好；目标盘上复制了一半的文件已删除。",
                r"Moving Videos failed: C:\Users\alex\Videos\IMG_4417.MOV is in use by another program. Every folder is where it was on C:, its files intact; the files half copied to the target drive were deleted.",
            ));
            data.set_states(model(vec![
                state(
                    ("下载", "Downloads"),
                    pick((
                        r"已改回 C:\Users\alex\Downloads",
                        r"Back in C:\Users\alex\Downloads",
                    )),
                    "",
                    4,
                    0,
                    "",
                ),
                state(
                    ("视频", "Videos"),
                    pick(("未改动", "Not changed")),
                    "",
                    5,
                    1,
                    "",
                ),
            ]));
        }
        "migrate-chat" => {
            data.set_step(7);
            data.set_chat_title(l(
                "微信：修改聊天文件的位置",
                "WeChat: change where the chat files are",
            ));
            data.set_chat_subtitle(l(
                "diskmate 不直接改，避免微信找不到聊天记录。按下面几步在微信里改，约 2 分钟。",
                "diskmate does not change it itself, so WeChat never loses its chat history. Follow these steps in WeChat; it takes about 2 minutes.",
            ));
            data.set_chat_current(s(r"C:\Users\alex\Documents\WeChat Files"));
            data.set_chat_current_detail(s("8.4 GB"));
            data.set_chat_suggest(s(r"D:\WeChat Files"));
            data.set_chat_suggest_detail(l("D 盘剩余 612 GB", "612 GB free on D:"));
            data.set_chat_steps(model(vec![
                l(
                    "在微信左下角点「≡」→「设置」→「文件管理」（4.x 版叫「存储空间」）→「更改」，选其他盘上的文件夹。",
                    "In WeChat, click \"≡\" at the bottom left > Settings > Manage Files (Storage in version 4.x) > Change, and pick a folder on another drive.",
                ),
                l(
                    "微信会自己搬移聊天记录和文件，然后重启。",
                    "WeChat moves the chat history and files itself, then restarts.",
                ),
            ]));
            data.set_chat_caution(l(
                "迁移完成前不要删除原文件夹",
                "Do not delete the old folder before the move finishes",
            ));
            data.set_chat_caution_detail(l(
                "不要手动移动或删除原文件夹，否则聊天记录会丢失。",
                "Do not move or delete the old folder by hand, or the chat history is lost.",
            ));
            data.set_chat_other(l(
                "QQ：设置 → 存储管理 → 更改目录。企业微信：设置 → 通用 → 文件存储 → 更改。",
                "QQ: Settings > Storage > Change. WeCom: Settings > General > File storage > Change.",
            ));
        }
        _ => data.set_step(1),
    }
}

fn software(w: &AppWindow) {
    let data = w.global::<SoftwareData>();
    data.set_loading(false);
    data.set_installed_note(l(
        "86 个已安装 · 共 47.3 GB",
        "86 installed · 47.3 GB in all",
    ));
    data.set_leftover_note(l(
        "卸载残留 · 5 个文件夹 · 共 5.4 GB",
        "Leftovers · 5 folders · 5.4 GB in all",
    ));
    data.set_app_count(s("86"));
    data.set_leftover_count(s("5"));
    data.set_sort_label(l("占用", "Size"));
    let app = |name: &str,
               version: &str,
               publisher: &str,
               date: &str,
               size: &str,
               est,
               bar,
               letter: &str,
               hue| {
        AppLine {
            name: s(name),
            version: s(version),
            publisher: s(publisher),
            date: s(date),
            size: s(size),
            estimated: est,
            bar,
            letter: s(letter),
            hue,
            uninstalling: false,
        }
    };
    data.set_apps(model(vec![
        app(
            "Microsoft Visual Studio 2022",
            "17.12.3",
            "Microsoft Corporation",
            "2025-03-02",
            "18.6 GB",
            false,
            1.0,
            "VS",
            2,
        ),
        app(
            "Android Studio",
            "2024.2.1",
            "Google LLC",
            "2025-08-14",
            "6.2 GB",
            false,
            0.33,
            "AS",
            4,
        ),
        app(
            "Adobe Photoshop 2025",
            "26.1.0",
            "Adobe Inc.",
            "2025-11-30",
            "4.8 GB",
            false,
            0.26,
            "Ps",
            0,
        ),
        app(
            "Docker Desktop",
            "4.37.1",
            "Docker Inc.",
            "2026-10-09",
            "3.1 GB",
            false,
            0.17,
            "Dk",
            0,
        ),
        app(
            pick(("微信", "WeChat")),
            "4.0.2",
            "Tencent",
            "2026-12-01",
            "2.6 GB",
            false,
            0.14,
            pick(("微", "W")),
            4,
        ),
        app(
            pick((
                "Microsoft Office 专业增强版 2021",
                "Microsoft Office Professional Plus 2021",
            )),
            "16.0.18227",
            "Microsoft Corporation",
            "2024-06-21",
            "2.4 GB",
            true,
            0.13,
            "O",
            3,
        ),
        app(
            "Steam",
            "2.10.91",
            "Valve Corporation",
            "2025-01-12",
            "1.9 GB",
            false,
            0.1,
            "St",
            1,
        ),
        app(
            pick(("钉钉", "DingTalk")),
            "7.6.15",
            "Alibaba",
            "2026-04-03",
            "1.1 GB",
            true,
            0.06,
            pick(("钉", "DT")),
            0,
        ),
        app(
            "Visual Studio Code",
            "1.96.2",
            "Microsoft Corporation",
            "2026-12-18",
            "420 MB",
            false,
            0.02,
            "VC",
            0,
        ),
    ]));
    let left =
        |name: &str, path: &str, reason: &str, modified: Pair, size: &str, checked| LeftoverLine {
            name: s(name),
            path: s(path),
            reason: s(reason),
            modified: s(pick(modified)),
            size: s(size),
            checked,
        };
    let why = pick((
        "名字对不上任何已安装的软件，最近没有改动",
        "Matches no installed program; unchanged lately",
    ));
    data.set_leftovers(model(vec![
        left(
            "Premiere Pro",
            r"C:\Users\alex\AppData\Roaming\Adobe\Premiere Pro",
            why,
            ("1 年前", "1 year ago"),
            "2.3 GB",
            true,
        ),
        left(
            "Autodesk",
            r"C:\ProgramData\Autodesk",
            why,
            ("2 年前", "2 years ago"),
            "1.4 GB",
            false,
        ),
        left(
            "QQMusic",
            r"C:\Users\alex\AppData\Local\QQMusic",
            why,
            ("9 个月前", "9 months ago"),
            "860 MB",
            false,
        ),
        left(
            "Kingsoft",
            r"C:\Users\alex\AppData\Local\Kingsoft",
            why,
            ("5 个月前", "5 months ago"),
            "640 MB",
            false,
        ),
        left(
            "Zoom",
            r"C:\Users\alex\AppData\Roaming\Zoom",
            why,
            ("8 个月前", "8 months ago"),
            "212 MB",
            false,
        ),
    ]));
    data.set_picked(l("已选 1 项 · 2.3 GB", "1 picked · 2.3 GB"));
    data.set_picked_count(1);
}

fn disks(w: &AppWindow) {
    let data = w.global::<DisksData>();
    let card = |name: Pair, detail: &str, used, free: Pair, scanned: Pair, removable| DiskCard {
        name: s(pick(name)),
        detail: s(detail),
        used,
        free: s(pick(free)),
        scanned: s(pick(scanned)),
        removable,
        low: false,
    };
    data.set_cards(model(vec![
        card(
            ("C: 系统", "C: System"),
            "NTFS",
            0.83,
            ("剩余 41.2 GB / 237 GB", "41.2 GB free of 237 GB"),
            ("扫描于 今天 09:12", "scanned Today 09:12"),
            false,
        ),
        card(
            ("D: 数据", "D: Data"),
            "NTFS",
            0.34,
            ("剩余 612 GB / 931 GB", "612 GB free of 931 GB"),
            ("扫描于 12月20日 18:30", "scanned Dec 20 18:30"),
            false,
        ),
        card(
            ("E: 工作", "E: Work"),
            "NTFS",
            0.81,
            ("剩余 88.5 GB / 465 GB", "88.5 GB free of 465 GB"),
            ("未扫描", "not scanned"),
            false,
        ),
        card(
            ("F: U 盘", "F: USB drive"),
            pick(("exFAT · 可移动", "exFAT · removable")),
            0.47,
            ("剩余 31.0 GB / 58.6 GB", "31.0 GB free of 58.6 GB"),
            ("默认不扫描", "not scanned by default"),
            true,
        ),
    ]));
    data.set_selected(1);
    data.set_letter(s("D"));
    data.set_segments(model(vec![Segment {
        start: 0.0,
        length: 0.34,
        category: -1,
    }]));
    data.set_free_number(s("612"));
    data.set_free_unit(s("GB"));
    data.set_used(l("已用 319 GB / 931 GB", "Used 319 GB / 931 GB"));
    data.set_scan_info(l(
        "扫描于 12月20日 18:30 · MFT 快速扫描 9 秒",
        "Scanned Dec 20 18:30 · fast MFT scan, 9 s",
    ));
    data.set_state(1);
    data.set_map_ready(true);
    let folder = |path: &str, size: &str, bar| DiskFolder {
        path: s(path),
        size: s(size),
        bar,
    };
    data.set_folders(model(vec![
        folder(r"D:\Games\SteamLibrary", "214.6 GB", 1.0),
        folder(
            pick((r"D:\Backup\手机备份", r"D:\Backup\Phone backup")),
            "61.2 GB",
            0.53,
        ),
        folder(r"D:\Projects", "22.8 GB", 0.33),
        folder(r"D:\Users\alex\Videos", "18.7 GB", 0.3),
        folder(r"D:\VMs", "12.4 GB", 0.24),
    ]));
    let file = |path: &str, ago: Pair, size: &str| DiskFile {
        path: s(path),
        ago: s(pick(ago)),
        size: s(size),
    };
    data.set_files(model(vec![
        file(
            r"D:\VMs\win11-dev.vhdx",
            ("3 个月前", "3 months ago"),
            "12.4 GB",
        ),
        file(
            pick((
                r"D:\Backup\手机备份\2025-iPhone.zip",
                r"D:\Backup\Phone backup\2025-iPhone.zip",
            )),
            ("1 年前", "1 year ago"),
            "9.7 GB",
        ),
        file(
            r"D:\Games\SteamLibrary\steamapps\common\SomeGame\data\pak_04.pak",
            ("6 个月前", "6 months ago"),
            "6.1 GB",
        ),
        file(
            r"D:\Downloads\ubuntu-22.04.4-live-server-amd64.iso",
            ("2 年前", "2 years ago"),
            "2.1 GB",
        ),
    ]));
    data.set_files_note(SharedString::new());
}
