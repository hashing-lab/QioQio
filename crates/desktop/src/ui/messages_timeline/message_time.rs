//! Conversation time dividers; historical time-only strings are display-only.

use chrono::{DateTime, Local, TimeDelta};

use crate::i18n::{Locale, tr};

const SESSION_GAP_MINUTES: i64 = 15;

#[derive(Default)]
pub(super) struct MessageTimelineClock {
    previous: Option<DateTime<Local>>,
}

impl MessageTimelineClock {
    pub(super) fn observe(&mut self, value: &str) -> Option<DateTime<Local>> {
        let current = timestamp(value);
        let previous = std::mem::replace(&mut self.previous, current);
        let (previous, current) = (previous?, current?);
        (current > previous
            && (current.date_naive() != previous.date_naive()
                || current.signed_duration_since(previous)
                    >= TimeDelta::minutes(SESSION_GAP_MINUTES)))
        .then_some(current)
    }
}

fn timestamp(value: &str) -> Option<DateTime<Local>> {
    DateTime::parse_from_rfc3339(value)
        .ok()
        .map(|time| time.with_timezone(&Local))
}

pub(super) fn marker_label(value: &str) -> Option<String> {
    if let Some(time) = timestamp(value) {
        return Some(time.format("%Y-%m-%d %H:%M").to_string());
    }
    let clock = chrono::NaiveTime::parse_from_str(value, "%H:%M").ok()?;
    Some(clock.format("%H:%M").to_string())
}

pub(super) fn clock_label(value: &str) -> String {
    timestamp(value).map_or_else(|| value.to_owned(), |t| t.format("%H:%M").to_string())
}

pub(super) fn divider_label(time: DateTime<Local>, now: DateTime<Local>, locale: Locale) -> String {
    let date = time.date_naive();
    let today = now.date_naive();
    if date == today {
        format!("{} {}", tr(locale, "Today", "今天"), time.format("%H:%M"))
    } else if today.pred_opt() == Some(date) {
        format!(
            "{} {}",
            tr(locale, "Yesterday", "昨天"),
            time.format("%H:%M")
        )
    } else {
        time.format("%Y-%m-%d %H:%M").to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_gap_does_not_guess_for_time_only_history() {
        let mut clock = MessageTimelineClock::default();
        assert!(clock.observe("13:04").is_none());
        assert!(clock.observe("2026-12-11T13:04:00Z").is_none());
        assert!(clock.observe("2026-12-11T13:18:59Z").is_none());
        assert!(clock.observe("2026-12-11T13:33:59Z").is_some());
        assert!(clock.observe("2026-12-11T13:31:00Z").is_none());
        assert_eq!(clock_label("13:04"), "13:04");
    }

    #[test]
    fn captions_use_local_day_boundaries() {
        let now = timestamp("2026-12-11T14:30:00Z").unwrap();
        let yesterday = now - TimeDelta::days(1);
        assert!(divider_label(now, now, Locale::ZhCn).starts_with("今天 "));
        assert!(divider_label(yesterday, now, Locale::ZhCn).starts_with("昨天 "));
        let earlier = now - TimeDelta::days(4);
        assert!(
            divider_label(earlier, now, Locale::EnUs)
                .starts_with(&earlier.format("%Y-%m-%d").to_string())
        );
    }
}
