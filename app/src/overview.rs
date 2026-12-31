//! The overview page: the suggestions taken from the last scan, how fast
//! the system drive grows (from the growth snapshots) and the forecast.
//!
//! Everything here is plain data; `ui.rs` puts it into the window.

use diskmate_growth::{compare, CompareOptions, Snapshot};
use diskmate_rules::{Lang, Verdict};

use crate::findings::{format_bytes, ActionKind, Finding, Group};

const DAY_MS: u64 = 24 * 60 * 60 * 1000;
const WEEK_MS: u64 = 7 * DAY_MS;
const GB: u64 = 1 << 30;

/// The overview shows at most this many suggestions.
pub const MAX_SUGGESTIONS: usize = 3;
/// And this many folders that grew.
pub const TOP_GROWTH: usize = 3;
/// The chart covers this many snapshots.
pub const CHART_POINTS: usize = 6;
/// Size of the chart in logical pixels (see `viewbox-*` in overview.slint).
pub const CHART_W: f64 = 292.0;
pub const CHART_H: f64 = 56.0;

/// What a suggestion's button does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    /// Cleans these findings (safe items) after the usual confirmation.
    CleanSafe(Vec<usize>),
    /// Opens the finding on the clean page, expanded.
    Review(usize),
    /// Opens the finding on the clean page to move it to another drive.
    Move(usize),
}

/// One suggestion.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    pub action: Action,
    pub title: String,
    pub detail: String,
    /// Space it frees or moves off the drive.
    pub size: u64,
    /// The finding it is about, for the icon; the first one for a group.
    pub finding: usize,
}

impl Plan {
    /// `Suggestion.kind` in the UI.
    pub fn kind(&self) -> i32 {
        match self.action {
            Action::CleanSafe(_) => 0,
            Action::Review(_) => 1,
            Action::Move(_) => 2,
        }
    }
}

/// Space the one-click cleaning frees from a safe item: its ticked paths,
/// so files judged "better keep" (changed in the last 24 hours) are left
/// out.
fn default_size(f: &Finding) -> u64 {
    f.chosen_size().unwrap_or(0)
}

/// The first sentence of a text.
fn first_sentence(text: &str) -> String {
    let end = text
        .char_indices()
        .find(|(_, c)| matches!(c, '。' | '！' | '？' | '\n'))
        .map(|(i, c)| i + c.len_utf8())
        .or_else(|| text.find(". ").map(|i| i + 1))
        .unwrap_or(text.len());
    text[..end].trim().to_string()
}

/// Up to [`MAX_SUGGESTIONS`] suggestions from the findings of the last
/// scan, the one that frees the most space first: all safe items cleaned
/// together, each item that needs confirming, each item better moved.
pub fn suggestions(findings: &[Finding], ignored: &[String], lang: Lang) -> Vec<Plan> {
    let open = |f: &Finding| f.actionable && !f.cleaned() && !ignored.contains(&f.rule.id);
    let mut plans = Vec::new();

    let safe: Vec<usize> = findings
        .iter()
        .enumerate()
        .filter(|(_, f)| {
            f.group == Group::Safe
                && f.rule.verdict() == Verdict::Clean
                && open(f)
                && default_size(f) > 0
        })
        .map(|(i, _)| i)
        .collect();
    if let Some(&first) = safe.first() {
        let size = safe
            .iter()
            .map(|&i| default_size(&findings[i]))
            .fold(0u64, u64::saturating_add);
        let names: Vec<&str> = safe
            .iter()
            .take(4)
            .map(|&i| findings[i].rule.name.get(lang))
            .collect();
        let more = safe.len() > names.len();
        let (title, detail) = match lang {
            Lang::Zh => (
                format!("清理 {} 项缓存", safe.len()),
                format!(
                    "{}{}。缓存直接删除，需要时会自动重新生成。",
                    names.join("、"),
                    if more { " 等" } else { "" }
                ),
            ),
            Lang::En => (
                format!("Clean {} caches", safe.len()),
                format!(
                    "{}{}. Caches are deleted directly and rebuilt when needed.",
                    names.join(", "),
                    if more { " and more" } else { "" }
                ),
            ),
        };
        plans.push(Plan {
            action: Action::CleanSafe(safe),
            title,
            detail,
            size,
            finding: first,
        });
    }

    for (i, f) in findings.iter().enumerate() {
        if !open(f) {
            continue;
        }
        let explain = first_sentence(f.rule.explain.get(lang));
        let name = f.rule.name.get(lang);
        match f.group {
            Group::Confirm if f.reclaimable() > 0 => plans.push(Plan {
                action: Action::Review(i),
                title: name.to_string(),
                detail: explain,
                size: f.reclaimable(),
                finding: i,
            }),
            Group::Migrate if f.kind == ActionKind::Migrate && f.total > 0 => plans.push(Plan {
                action: Action::Move(i),
                title: match lang {
                    Lang::Zh => format!("把「{name}」迁到其他盘"),
                    Lang::En => format!("Move \"{name}\" to another drive"),
                },
                detail: explain,
                size: f.total,
                finding: i,
            }),
            _ => {}
        }
    }

    plans.sort_by_key(|p| std::cmp::Reverse(p.size));
    plans.truncate(MAX_SUGGESTIONS);
    plans
}

/// How the system drive changed, from its growth snapshots.
#[derive(Debug, Clone, PartialEq)]
pub struct Growth {
    /// Used space added since the baseline (negative when it shrank).
    pub delta: i64,
    /// The same, per week.
    pub per_week: f64,
    /// When the baseline snapshot was taken (ms since 1970).
    pub since_ms: u64,
    /// Used space of the last snapshots, oldest first, for the chart.
    pub points: Vec<u64>,
    /// The folders that grew the most: path and growth.
    pub top: Vec<(String, i64)>,
}

/// The snapshot to compare the newest with: the oldest one from the last
/// week, or the one before the newest when there is none. `times` are the
/// snapshots' times, newest first.
pub fn baseline(times: &[u64]) -> Option<usize> {
    let (&newest, older) = times.split_first()?;
    if older.is_empty() {
        return None;
    }
    let week_ago = newest.saturating_sub(WEEK_MS);
    let in_week = older
        .iter()
        .enumerate()
        .filter(|(_, &t)| t >= week_ago)
        .map(|(i, _)| i + 1)
        .next_back();
    Some(in_week.unwrap_or(1))
}

/// Growth from snapshots of one drive, newest first; `None` with fewer
/// than two.
pub fn growth(snapshots: &[Snapshot]) -> Option<Growth> {
    let times: Vec<u64> = snapshots.iter().map(Snapshot::taken_at_ms).collect();
    let base = &snapshots[baseline(&times)?];
    let newest = &snapshots[0];
    let result = compare(base, newest, &CompareOptions::default());
    let delta = result.total.delta();
    let span = newest.taken_at_ms().saturating_sub(base.taken_at_ms());
    let per_week = if span > 0 {
        delta as f64 * WEEK_MS as f64 / span as f64
    } else {
        0.0
    };
    let mut points: Vec<u64> = snapshots
        .iter()
        .take(CHART_POINTS)
        .map(|s| s.total().allocated)
        .collect();
    points.reverse();
    let top = result
        .top
        .iter()
        .filter(|f| f.delta() > 0)
        .take(TOP_GROWTH)
        .map(|f| (f.path.clone(), f.delta()))
        .collect();
    Some(Growth {
        delta,
        per_week,
        since_ms: base.taken_at_ms(),
        points,
        top,
    })
}

/// Path commands for the chart in a [`CHART_W`] x [`CHART_H`] box (the
/// chart's size on the overview, so it is not scaled): the line, and the area
/// under it.
pub fn chart(points: &[u64]) -> (String, String) {
    if points.len() < 2 {
        return (String::new(), String::new());
    }
    let min = *points.iter().min().unwrap_or(&0) as f64;
    let max = *points.iter().max().unwrap_or(&0) as f64;
    let range = (max - min).max(1.0);
    let step = CHART_W / (points.len() - 1) as f64;
    let xy: Vec<(f64, f64)> = points
        .iter()
        .enumerate()
        .map(|(i, &p)| {
            let y = CHART_H - 4.0 - (p as f64 - min) / range * (CHART_H - 10.0);
            (i as f64 * step, y)
        })
        .collect();
    let mut line = String::new();
    for (i, (x, y)) in xy.iter().enumerate() {
        line.push_str(&format!(
            "{} {x:.1} {y:.1} ",
            if i == 0 { "M" } else { "L" }
        ));
    }
    let area = format!("{line}L {CHART_W} {CHART_H} L 0 {CHART_H} Z");
    (line.trim_end().to_string(), area)
}

/// "+5.9 GB" or "-1.2 GB".
pub fn signed_bytes(delta: i64) -> String {
    if delta < 0 {
        format!("-{}", format_bytes(delta.unsigned_abs()))
    } else {
        format!("+{}", format_bytes(delta as u64))
    }
}

/// The line under the chart: when, at this speed, the drive goes below the
/// alert line.
pub fn forecast(free: u64, threshold_gb: u64, per_week: f64, lang: Lang) -> String {
    let zh = lang == Lang::Zh;
    if threshold_gb == 0 {
        return if per_week > 0.0 {
            if zh {
                format!("最近一周涨了 {}。", format_bytes(per_week as u64))
            } else {
                format!(
                    "Grew by {} in the last week.",
                    format_bytes(per_week as u64)
                )
            }
        } else if zh {
            "最近一周没有变多。".into()
        } else {
            "It did not grow in the last week.".into()
        };
    }
    let line = threshold_gb.saturating_mul(GB);
    if free < line {
        return if zh {
            format!("剩余已经低于 {threshold_gb} GB（提醒线）。")
        } else {
            format!("Free space is already below {threshold_gb} GB (the alert line).")
        };
    }
    if per_week <= 0.0 {
        return if zh {
            "最近一周没有变多。".into()
        } else {
            "It did not grow in the last week.".into()
        };
    }
    let weeks = (free - line) as f64 / per_week;
    if weeks < 1.0 {
        if zh {
            format!("按这个速度，不到 1 周剩余就会低于 {threshold_gb} GB（提醒线）。")
        } else {
            format!("At this speed, free space drops below {threshold_gb} GB (the alert line) within a week.")
        }
    } else if weeks > 52.0 {
        if zh {
            format!("按这个速度，一年内不会低于 {threshold_gb} GB（提醒线）。")
        } else {
            format!("At this speed, free space stays above {threshold_gb} GB (the alert line) for over a year.")
        }
    } else {
        let n = weeks.round() as u64;
        if zh {
            format!("按这个速度，约 {n} 周后剩余低于 {threshold_gb} GB（提醒线）。")
        } else {
            format!(
                "At this speed, free space drops below {threshold_gb} GB (the alert line) in about {n} week{}.",
                if n == 1 { "" } else { "s" }
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn baseline_is_the_oldest_snapshot_of_the_last_week() {
        let now = 100 * DAY_MS;
        let times = [now, now - DAY_MS, now - 6 * DAY_MS, now - 9 * DAY_MS];
        assert_eq!(baseline(&times), Some(2));
        // Nothing within the week: the one before the newest.
        assert_eq!(baseline(&[now, now - 20 * DAY_MS]), Some(1));
        assert_eq!(baseline(&[now]), None);
        assert_eq!(baseline(&[]), None);
    }

    #[test]
    fn chart_spans_the_box() {
        let (line, area) = chart(&[10, 20, 15]);
        assert_eq!(line, "M 0.0 52.0 L 146.0 6.0 L 292.0 29.0");
        assert!(area.starts_with(&line) && area.ends_with("Z"));
        assert_eq!(chart(&[5]), (String::new(), String::new()));
        // A flat line stays inside the box.
        let (flat, _) = chart(&[7, 7]);
        assert_eq!(flat, "M 0.0 52.0 L 292.0 52.0");
    }

    #[test]
    fn forecast_counts_weeks_to_the_alert_line() {
        let gb = |n: u64| n * GB;
        assert_eq!(
            forecast(gb(41), 20, gb(5) as f64, Lang::Zh),
            "按这个速度，约 4 周后剩余低于 20 GB（提醒线）。"
        );
        assert_eq!(forecast(gb(41), 20, 0.0, Lang::Zh), "最近一周没有变多。");
        assert!(forecast(gb(18), 20, 1.0, Lang::En).contains("already below 20 GB"));
        assert!(forecast(gb(21), 20, gb(3) as f64, Lang::En).contains("within a week"));
        assert!(forecast(gb(400), 20, gb(1) as f64, Lang::En).contains("over a year"));
    }

    #[test]
    fn signed_sizes() {
        assert_eq!(signed_bytes(0), "+0 B");
        assert_eq!(signed_bytes(-(3 * GB as i64)), "-3.0 GB");
    }

    #[test]
    fn first_sentences() {
        assert_eq!(first_sentence("缓存文件。删掉没事。"), "缓存文件。");
        assert_eq!(
            first_sentence("Cache files. Safe to delete."),
            "Cache files."
        );
        assert_eq!(first_sentence("No full stop"), "No full stop");
    }
}
