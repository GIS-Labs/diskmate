//! The history page: recent journal entries, shown with undo buttons where
//! the journal allows it.

use std::collections::HashMap;
use std::time::{SystemTime, UNIX_EPOCH};

use diskmate_journal::{Action, Entry, Status, Undo};
use diskmate_rules::Lang;

use crate::findings::{format_bytes, shown_path};

/// How many entries the history page lists.
pub const LIMIT: usize = 100;

/// One journal entry, ready for the UI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    pub id: String,
    /// "5 minutes ago".
    pub when: String,
    /// Rule name, or the rule id when the rule is unknown.
    pub name: String,
    /// 1 recycle bin, 2 permanent delete, 3 command, 4 migrate, 5 compact.
    pub action: i32,
    /// First path, plus how many more.
    pub paths: String,
    pub size: String,
    /// 0 running, 1 done, 2 failed, 3 interrupted.
    pub status: i32,
    /// Error, leftover folder or undo state, in the UI language.
    pub detail: String,
    pub can_undo: bool,
    pub undone: bool,
}

/// Milliseconds since the Unix epoch.
pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Rough age of a time, e.g. "3 小时前" / "3 hours ago".
pub fn ago(now_ms: u64, then_ms: u64, lang: Lang) -> String {
    let secs = now_ms.saturating_sub(then_ms) / 1000;
    let (n, zh, en) = match secs {
        0..=59 => {
            return match lang {
                Lang::Zh => "刚才".into(),
                Lang::En => "just now".into(),
            }
        }
        60..=3599 => (secs / 60, "分钟", "minute"),
        3600..=86_399 => (secs / 3600, "小时", "hour"),
        86_400..=2_591_999 => (secs / 86_400, "天", "day"),
        2_592_000..=31_535_999 => (secs / 2_592_000, "个月", "month"),
        _ => (secs / 31_536_000, "年", "year"),
    };
    match lang {
        Lang::Zh => format!("{n} {zh}前"),
        Lang::En if n == 1 => format!("1 {en} ago"),
        Lang::En => format!("{n} {en}s ago"),
    }
}

/// Turns journal entries into rows. `names` maps rule ids to rule names.
pub fn rows(entries: &[Entry], names: &HashMap<String, String>, now: u64, lang: Lang) -> Vec<Row> {
    entries.iter().map(|e| row(e, names, now, lang)).collect()
}

fn row(e: &Entry, names: &HashMap<String, String>, now: u64, lang: Lang) -> Row {
    let name = match &e.rule {
        Some(id) => names.get(id).cloned().unwrap_or_else(|| id.clone()),
        None => String::new(),
    };
    let action = match e.action {
        Action::Recycle => 1,
        Action::DeletePermanently => 2,
        Action::Command { .. } => 3,
        Action::Migrate { .. } | Action::RelocateKnownFolder { .. } => 4,
        Action::CompactVdisk => 5,
    };
    let paths = match e.paths.as_slice() {
        [] => String::new(),
        [one] => shown_path(one),
        [first, rest @ ..] => match lang {
            Lang::Zh => format!("{} 等 {} 项", shown_path(first), rest.len() + 1),
            Lang::En => format!("{} and {} more", shown_path(first), rest.len()),
        },
    };
    let interrupted = e.interrupted();
    let status = if interrupted {
        3
    } else {
        match e.status {
            Status::Running => 0,
            Status::Succeeded => 1,
            Status::Failed { .. } => 2,
            Status::Interrupted => 3,
        }
    };

    let mut detail = Vec::new();
    if interrupted {
        detail.push(match lang {
            Lang::Zh => "diskmate 在执行途中退出了，请手动检查这些路径。".to_string(),
            Lang::En => "diskmate quit while this was running; check these paths by hand.".into(),
        });
    }
    if let Status::Failed { error } = &e.status {
        detail.push(error.clone());
    }
    if let Some(leftover) = &e.details.leftover {
        detail.push(match lang {
            Lang::Zh => format!("留下的文件夹可以手动删除：{}", shown_path(leftover)),
            Lang::En => format!("Leftover folder you can delete: {}", shown_path(leftover)),
        });
    }
    if let Some(error) = &e.undo_error {
        detail.push(match lang {
            Lang::Zh => format!("撤销没有完全成功：{error}"),
            Lang::En => format!("Undo did not fully work: {error}"),
        });
    }

    Row {
        id: e.id.clone(),
        when: ago(now, e.started_at, lang),
        name,
        action,
        paths,
        size: format_bytes(if e.details.freed > 0 {
            e.details.freed
        } else {
            e.size
        }),
        status,
        detail: detail.join(" "),
        can_undo: e.can_undo(),
        undone: matches!(e.undo, Undo::Done { .. }),
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use diskmate_journal::Details;

    use super::*;

    fn entry(action: Action, status: Status, undo: Undo) -> Entry {
        Entry {
            id: "0000000000001-1-0001".into(),
            pid: std::process::id(),
            started_at: 1_000_000,
            finished_at: Some(1_000_500),
            rule: Some("user-temp".into()),
            action,
            paths: vec![PathBuf::from(r"C:\a"), PathBuf::from(r"C:\b")],
            size: 2048,
            status,
            details: Details::default(),
            undo,
            undo_error: None,
        }
    }

    #[test]
    fn ages() {
        let min = 60_000;
        assert_eq!(ago(10 * min, 10 * min - 5_000, Lang::Zh), "刚才");
        assert_eq!(ago(10 * min, 9 * min, Lang::En), "1 minute ago");
        assert_eq!(ago(200 * min, 20 * min, Lang::En), "3 hours ago");
        assert_eq!(ago(5 * 1440 * min, 0, Lang::Zh), "5 天前");
        assert_eq!(ago(250 * 1440 * min, 0, Lang::Zh), "8 个月前");
        assert_eq!(ago(400 * 1440 * min, 0, Lang::En), "1 year ago");
        assert_eq!(ago(0, 10, Lang::En), "just now");
    }

    #[test]
    fn rows_show_names_state_and_undo() {
        let names = HashMap::from([("user-temp".to_string(), "临时文件".to_string())]);
        let ok = entry(Action::Recycle, Status::Succeeded, Undo::Available);
        let failed = entry(
            Action::Command { run: "x".into() },
            Status::Failed {
                error: "the command timed out".into(),
            },
            Undo::Unavailable {
                reason: "commands cannot be undone".into(),
            },
        );
        let mut unknown = entry(
            Action::Migrate {
                destination: PathBuf::from(r"D:\x"),
                processes: vec![],
            },
            Status::Succeeded,
            Undo::Done { at: 5 },
        );
        unknown.rule = Some("gone".into());
        unknown.paths.truncate(1);

        let rows = rows(&[ok, failed, unknown], &names, 1_000_000, Lang::Zh);
        assert_eq!(rows[0].name, "临时文件");
        assert_eq!(rows[0].action, 1);
        assert_eq!(rows[0].paths, r"C:\a 等 2 项");
        assert_eq!(rows[0].status, 1);
        assert_eq!(rows[0].size, "2.0 KB");
        assert!(rows[0].can_undo);

        assert_eq!(rows[1].status, 2);
        assert_eq!(rows[1].detail, "the command timed out");
        assert!(!rows[1].can_undo);

        assert_eq!(rows[2].name, "gone");
        assert_eq!(rows[2].paths, r"C:\a");
        assert!(rows[2].undone);
        assert!(!rows[2].can_undo);
    }

    #[test]
    fn running_entries_of_other_processes_show_as_interrupted() {
        let mut e = entry(Action::Recycle, Status::Running, Undo::Available);
        e.pid = u32::MAX;
        // `Journal` turns such a file into `Interrupted` when reading it.
        e.status = Status::Interrupted;
        let rows = rows(&[e], &HashMap::new(), 0, Lang::En);
        assert_eq!(rows[0].status, 3);
        assert!(rows[0].detail.starts_with("diskmate quit"));
    }
}
