//! Dates and times as the pages show them, in local time: "今天 09:12",
//! "12月20日 18:30", "12/20".

use chrono::{DateTime, Datelike, Local, TimeZone, Timelike};
use diskmate_rules::Lang;

const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

fn local(ms: u64) -> Option<DateTime<Local>> {
    Local.timestamp_millis_opt(i64::try_from(ms).ok()?).single()
}

/// Day and time, with "today" for today: `今天 09:12`, `12月20日 18:30`;
/// `Today 09:12`, `Dec 20 18:30`.
pub fn day_time(ms: u64, now_ms: u64, lang: Lang) -> String {
    let (Some(t), Some(now)) = (local(ms), local(now_ms)) else {
        return String::new();
    };
    let clock = format!("{:02}:{:02}", t.hour(), t.minute());
    let today = t.date_naive() == now.date_naive();
    match (lang, today) {
        (Lang::Zh, true) => format!("今天 {clock}"),
        (Lang::En, true) => format!("Today {clock}"),
        (Lang::Zh, false) if t.year() == now.year() => {
            format!("{}月{}日 {clock}", t.month(), t.day())
        }
        (Lang::Zh, false) => format!("{}年{}月{}日", t.year(), t.month(), t.day()),
        (Lang::En, false) if t.year() == now.year() => {
            format!("{} {} {clock}", MONTHS[t.month0() as usize], t.day())
        }
        (Lang::En, false) => format!("{} {}, {}", MONTHS[t.month0() as usize], t.day(), t.year()),
    }
}

/// Month and day for a chart axis: `12/20`.
pub fn short_day(ms: u64) -> String {
    local(ms)
        .map(|t| format!("{}/{}", t.month(), t.day()))
        .unwrap_or_default()
}

/// A calendar date: `2025-03-02`.
pub fn date(year: u16, month: u8, day: u8) -> String {
    format!("{year:04}-{month:02}-{day:02}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn today_is_named() {
        let now = 1_766_912_345_678;
        assert!(day_time(now, now, Lang::Zh).starts_with("今天 "));
        assert!(day_time(now, now, Lang::En).starts_with("Today "));
        let week_ago = now - 7 * 24 * 3_600_000;
        let zh = day_time(week_ago, now, Lang::Zh);
        assert!(zh.contains('月') && zh.contains('日'), "{zh}");
    }

    #[test]
    fn dates_are_padded() {
        assert_eq!(date(2025, 3, 2), "2025-03-02");
        assert!(short_day(1_766_912_345_678).contains('/'));
    }
}
