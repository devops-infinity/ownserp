use serde_json::Value;

use crate::utc::{SECONDS_PER_DAY, iso_day, rfc3339};

const ISO_DAY_CHARS: usize = 10;

// A search date such as "3 days ago", "Mar 1, 2026", or "2026-03-01", as the ISO day it names.
pub(crate) fn search_day(text: &str, now_unix: u64) -> Option<String> {
    let lowered = text.trim().to_ascii_lowercase();
    if let Some(day) = iso_day(&lowered) {
        return Some(day);
    }
    let names_a_day = lowered.split_whitespace().nth(1).is_some()
        || matches!(lowered.as_str(), "today" | "yesterday");
    if !names_a_day {
        return None;
    }
    let age = crate::eval::age_days(&lowered, now_unix)?;
    let back = age.checked_mul(i64::try_from(SECONDS_PER_DAY).ok()?)?;
    let seconds = i64::try_from(now_unix).ok()?.checked_sub(back)?;
    rfc3339(u64::try_from(seconds).ok()?)
        .get(..ISO_DAY_CHARS)
        .map(str::to_owned)
}

pub(crate) fn page_day(body: &Value) -> Option<String> {
    body.get("metadata")?
        .get("published")?
        .as_str()
        .and_then(iso_day)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    const NOW: u64 = 1_780_000_000;

    #[test]
    fn search_dates_become_iso_days() {
        let today = rfc3339(NOW).get(..10).map(str::to_owned);
        assert_eq!(search_day("today", NOW), today);
        assert_eq!(search_day("5 hours ago", NOW), today);
        let three_days = rfc3339(NOW - 3 * 86_400).get(..10).map(str::to_owned);
        assert_eq!(search_day("3 days ago", NOW), three_days);
        assert_eq!(search_day("a week ago", NOW).map(|day| day.len()), Some(10));
        assert_eq!(
            search_day("Mar 1, 2026", NOW).as_deref(),
            Some("2026-03-01")
        );
        assert_eq!(search_day("1 Mar 2026", NOW).as_deref(), Some("2026-03-01"));
        assert_eq!(search_day("2026-03-01", NOW).as_deref(), Some("2026-03-01"));
        for unreadable in ["", "soon", "2026", "Feb 30, 2026", "2026-13-01", "Q1 2026"] {
            assert_eq!(search_day(unreadable, NOW), None, "{unreadable}");
        }
    }

    #[test]
    fn a_page_date_is_the_iso_day_of_the_published_page_fact() {
        let dated = json!({"metadata": {"published": "2025-11-02T08:00:00+00:00"}});
        assert_eq!(page_day(&dated).as_deref(), Some("2025-11-02"));
        let unreadable = json!({"metadata": {"published": "March 3"}});
        assert_eq!(page_day(&unreadable), None);
        assert_eq!(page_day(&json!({"markdown": "text"})), None);
    }
}
