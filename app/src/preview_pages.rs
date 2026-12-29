//! Sample data of the growth, migrate, software and disks pages for
//! `DISKMATE_PREVIEW` (see [`crate::preview`]): the design's example
//! figures, so that the app and docs/design/v0.3 can be compared page by
//! page. Nothing is read or changed.

use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};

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
            data.set_note(s("C 盘 · 有 1 份快照"));
            data.set_empty_title(s("再拍一次才能对比增长"));
            data.set_empty_text(s(
                "已有一份快照（今天 09:12）。过几天再拍一次，或者再做一次能读到整个盘的扫描，这里就会列出涨得最多的文件夹。",
            ));
            Some(2)
        }
        "growth-taking" => {
            growth(w);
            let data = w.global::<GrowthData>();
            data.set_state(1);
            data.set_note(s("C 盘 · 还没有快照"));
            data.set_empty_title(s("还没有可以对比的快照"));
            data.set_empty_text(s(
                "普通扫描只读清理规则用到的文件夹，拿不到整个盘的目录树，所以不会留下快照。",
            ));
            data.set_taking(true);
            data.set_take_title(s(
                "没有授权，正在逐个文件夹读取 C 盘，要几分钟，可以随时取消",
            ));
            data.set_take_fraction(0.42);
            data.set_take_detail(s(
                r"41.2 万 个文件 · 82.1 GB · C:\Users\alex\AppData\Local\Microsoft\Edge",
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
            data.set_message(s("已卸载「Docker Desktop」，发现 2 个可能的残留"));
            data.set_message_ok(true);
            data.set_message_link(s("查看卸载残留"));
            Some(4)
        }
        "disks" => {
            disks(w);
            Some(5)
        }
        _ => None,
    }
}

fn growth(w: &AppWindow) {
    let data = w.global::<GrowthData>();
    data.set_state(3);
    data.set_note(s("C 盘 · 和上次快照对比"));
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
    data.set_pair(s("12月20日 18:30 → 今天 09:12"));
    data.set_used_delta(s("+5.9 GB"));
    data.set_used_range(s("189.9 GB → 195.8 GB"));
    data.set_top_name(s("Downloads"));
    data.set_top_detail(s("+2.1 GB，+9.9%"));
    data.set_new_count(s("1 个"));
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
    data.set_alert_label(s("剩余 20 GB 提醒线"));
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
    let folder = |name: &str, path: &str, files: &str, size: &str, checked, icon| FolderPick {
        name: s(name),
        path: s(path),
        files: s(files),
        size: s(size),
        checked,
        icon,
    };
    data.set_folders(model(vec![
        folder(
            "下载",
            r"C:\Users\alex\Downloads",
            "1,862 个文件",
            "23.4 GB",
            true,
            0,
        ),
        folder(
            "视频",
            r"C:\Users\alex\Videos",
            "214 个文件",
            "18.7 GB",
            true,
            1,
        ),
        folder(
            "文档",
            r"C:\Users\alex\Documents",
            "9,431 个文件",
            "12.8 GB",
            false,
            2,
        ),
        folder(
            "图片",
            r"C:\Users\alex\Pictures",
            "3,120 个文件",
            "6.2 GB",
            false,
            3,
        ),
        folder(
            "桌面",
            r"C:\Users\alex\Desktop",
            "96 个文件",
            "4.1 GB",
            false,
            4,
        ),
        folder(
            "音乐",
            r"C:\Users\alex\Music",
            "188 个文件",
            "900 MB",
            false,
            5,
        ),
    ]));
    let chat = |name: &str, path: &str, size: &str| ChatPick {
        name: s(name),
        path: s(path),
        size: s(size),
    };
    data.set_chats(model(vec![
        chat("微信", r"C:\Users\alex\Documents\WeChat Files", "8.4 GB"),
        chat("QQ", r"C:\Users\alex\Documents\Tencent Files", "1.2 GB"),
        chat("企业微信", r"C:\Users\alex\Documents\WXWork", "620 MB"),
    ]));
    data.set_picked(s("已选 2 个 · 42.1 GB"));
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
            "D: 数据",
            "剩余 612 GB / 931 GB",
            0.34,
            0.045,
            "迁移后剩余 570 GB",
            true,
            "",
            0,
        ),
        drive(
            "E: 工作",
            "剩余 88.5 GB / 465 GB",
            0.81,
            0.09,
            "迁移后剩余 46.4 GB",
            true,
            "",
            0,
        ),
        drive(
            "F: U 盘",
            "剩余 31 GB / 58.6 GB",
            0.47,
            0.0,
            "",
            false,
            "可移动盘拔掉后文件夹会找不到，不能作为目标",
            1,
        ),
        drive(
            r"Z: \\nas\share",
            "",
            0.49,
            0.0,
            "",
            false,
            "网络盘断开后文件夹会找不到，不能作为目标",
            2,
        ),
    ]));
    data.set_drive(0);
    data.set_need(s(
        r"需要 42.1 GB。迁移后的位置：D:\Users\alex\Downloads、D:\Users\alex\Videos，可以改。",
    ));
    data.set_names(model(vec![s("下载"), s("视频")]));
    data.set_destinations(model(vec![
        s(r"D:\Users\alex\Downloads"),
        s(r"D:\Users\alex\Videos"),
    ]));
    data.set_plans(model(vec![
        MovePlan {
            name: s("下载"),
            from: s(r"C:\Users\alex\Downloads"),
            to: s(r"D:\Users\alex\Downloads"),
            files: s("1,862"),
            size: s("23.4 GB"),
        },
        MovePlan {
            name: s("视频"),
            from: s(r"C:\Users\alex\Videos"),
            to: s(r"D:\Users\alex\Videos"),
            files: s("214"),
            size: s("18.7 GB"),
        },
    ]));
    data.set_system_free_label(s("C 盘剩余（清空回收站后）"));
    data.set_system_free(s("41.2 GB → 83.3 GB"));
    data.set_target_free_label(s("D 盘剩余"));
    data.set_target_free(s("612 GB → 570 GB"));
    data.set_eta(s("约 6 分钟"));
    data.set_how_copy(s("把文件复制到 D 盘，显示进度"));
    data.set_how_files(s("处理 C 盘上的原文件（下面选）；写入操作记录，可以撤销"));
    data.set_cleanup(0);
    data.set_close_hint(s("迁移中用到这些文件夹的程序最好先关掉"));
    data.set_safe_text(s(
        "取消或出错时会把文件夹位置改回去，并删除 D 盘上已复制的部分。",
    ));
    let state = |name: &str, detail: &str, size: &str, state, icon, path: &str| MoveState {
        name: s(name),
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
            data.set_progress(s("24.4 GB / 42.1 GB · 剩余约 3 分钟"));
            data.set_fraction(0.58);
            data.set_current(s("视频 · 正在复制 61 / 214"));
            data.set_states(model(vec![
                state("下载", "已复制并核对 1,862 个文件", "23.4 GB", 2, 0, ""),
                state("视频", "正在复制 61 / 214", "18.7 GB", 1, 1, ""),
            ]));
        }
        "migrate-5" => {
            data.set_step(5);
            data.set_done_title(s("已迁移 42.1 GB 到 D 盘"));
            data.set_done_free(s("C 盘剩余 41.2 GB → 83.3 GB"));
            data.set_done_gain(s("+42.1 GB（清空回收站后）"));
            data.set_done_note(s("C 盘上的原文件在回收站里，确认一切正常后再清空回收站。"));
            data.set_states(model(vec![
                state(
                    "下载",
                    r"D:\Users\alex\Downloads",
                    "23.4 GB",
                    2,
                    0,
                    r"D:\Users\alex\Downloads",
                ),
                state(
                    "视频",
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
            data.set_fail_title(s("迁移没有完成，已经回退"));
            data.set_fail_text(s(
                r"迁移「视频」时出错：C:\Users\alex\Videos\IMG_4417.MOV 被其他程序占用。所有文件夹仍在 C 盘原位置，文件完好；目标盘上复制了一半的文件已删除。",
            ));
            data.set_states(model(vec![
                state("下载", r"已改回 C:\Users\alex\Downloads", "", 4, 0, ""),
                state("视频", "未改动", "", 5, 1, ""),
            ]));
        }
        "migrate-chat" => {
            data.set_step(7);
            data.set_chat_title(s("微信：修改聊天文件的位置"));
            data.set_chat_subtitle(s(
                "diskmate 不直接改，避免微信找不到聊天记录。按下面几步在微信里改，约 2 分钟。",
            ));
            data.set_chat_current(s(r"C:\Users\alex\Documents\WeChat Files"));
            data.set_chat_current_detail(s("8.4 GB"));
            data.set_chat_suggest(s(r"D:\WeChat Files"));
            data.set_chat_suggest_detail(s("D 盘剩余 612 GB"));
            data.set_chat_steps(model(vec![
                s("在微信左下角点「≡」→「设置」→「文件管理」（4.x 版叫「存储空间」）→「更改」，选其他盘上的文件夹。"),
                s("微信会自己搬移聊天记录和文件，然后重启。"),
            ]));
            data.set_chat_caution(s("迁移完成前不要删除原文件夹"));
            data.set_chat_caution_detail(s("不要手动移动或删除原文件夹，否则聊天记录会丢失。"));
            data.set_chat_other(s(
                "QQ：设置 → 存储管理 → 更改目录。企业微信：设置 → 通用 → 文件存储 → 更改。",
            ));
        }
        _ => data.set_step(1),
    }
}

fn software(w: &AppWindow) {
    let data = w.global::<SoftwareData>();
    data.set_loading(false);
    data.set_installed_note(s("86 个已安装 · 共 47.3 GB"));
    data.set_leftover_note(s("卸载残留 · 5 个文件夹 · 共 5.4 GB"));
    data.set_app_count(s("86"));
    data.set_leftover_count(s("5"));
    data.set_sort_label(s("占用"));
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
            "微信",
            "4.0.2",
            "Tencent",
            "2026-12-01",
            "2.6 GB",
            false,
            0.14,
            "微",
            4,
        ),
        app(
            "Microsoft Office 专业增强版 2021",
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
            "钉钉",
            "7.6.15",
            "Alibaba",
            "2026-04-03",
            "1.1 GB",
            true,
            0.06,
            "钉",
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
        |name: &str, path: &str, reason: &str, modified: &str, size: &str, checked| LeftoverLine {
            name: s(name),
            path: s(path),
            reason: s(reason),
            modified: s(modified),
            size: s(size),
            checked,
        };
    let why = "名字对不上任何已安装的软件，最近没有改动";
    data.set_leftovers(model(vec![
        left(
            "Premiere Pro",
            r"C:\Users\alex\AppData\Roaming\Adobe\Premiere Pro",
            why,
            "1 年前",
            "2.3 GB",
            true,
        ),
        left(
            "Autodesk",
            r"C:\ProgramData\Autodesk",
            why,
            "2 年前",
            "1.4 GB",
            false,
        ),
        left(
            "QQMusic",
            r"C:\Users\alex\AppData\Local\QQMusic",
            why,
            "9 个月前",
            "860 MB",
            false,
        ),
        left(
            "Kingsoft",
            r"C:\Users\alex\AppData\Local\Kingsoft",
            why,
            "5 个月前",
            "640 MB",
            false,
        ),
        left(
            "Zoom",
            r"C:\Users\alex\AppData\Roaming\Zoom",
            why,
            "8 个月前",
            "212 MB",
            false,
        ),
    ]));
    data.set_picked(s("已选 1 项 · 2.3 GB"));
    data.set_picked_count(1);
}

fn disks(w: &AppWindow) {
    let data = w.global::<DisksData>();
    let card = |name: &str, detail: &str, used, free: &str, scanned: &str, removable| DiskCard {
        name: s(name),
        detail: s(detail),
        used,
        free: s(free),
        scanned: s(scanned),
        removable,
        low: false,
    };
    data.set_cards(model(vec![
        card(
            "C: 系统",
            "NTFS",
            0.83,
            "剩余 41.2 GB / 237 GB",
            "扫描于 今天 09:12",
            false,
        ),
        card(
            "D: 数据",
            "NTFS",
            0.34,
            "剩余 612 GB / 931 GB",
            "扫描于 12月20日 18:30",
            false,
        ),
        card(
            "E: 工作",
            "NTFS",
            0.81,
            "剩余 88.5 GB / 465 GB",
            "未扫描",
            false,
        ),
        card(
            "F: U 盘",
            "exFAT · 可移动",
            0.47,
            "剩余 31.0 GB / 58.6 GB",
            "默认不扫描",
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
    data.set_used(s("已用 319 GB / 931 GB"));
    data.set_scan_info(s("扫描于 12月20日 18:30 · MFT 快速扫描 9 秒"));
    data.set_state(1);
    data.set_map_ready(true);
    let folder = |path: &str, size: &str, bar| DiskFolder {
        path: s(path),
        size: s(size),
        bar,
    };
    data.set_folders(model(vec![
        folder(r"D:\Games\SteamLibrary", "214.6 GB", 1.0),
        folder(r"D:\Backup\手机备份", "61.2 GB", 0.53),
        folder(r"D:\Projects", "22.8 GB", 0.33),
        folder(r"D:\Users\alex\Videos", "18.7 GB", 0.3),
        folder(r"D:\VMs", "12.4 GB", 0.24),
    ]));
    let file = |path: &str, ago: &str, size: &str| DiskFile {
        path: s(path),
        ago: s(ago),
        size: s(size),
    };
    data.set_files(model(vec![
        file(r"D:\VMs\win11-dev.vhdx", "3 个月前", "12.4 GB"),
        file(r"D:\Backup\手机备份\2025-iPhone.zip", "1 年前", "9.7 GB"),
        file(
            r"D:\Games\SteamLibrary\steamapps\common\SomeGame\data\pak_04.pak",
            "6 个月前",
            "6.1 GB",
        ),
        file(
            r"D:\Downloads\ubuntu-22.04.4-live-server-amd64.iso",
            "2 年前",
            "2.1 GB",
        ),
    ]));
    data.set_files_note(SharedString::new());
}
