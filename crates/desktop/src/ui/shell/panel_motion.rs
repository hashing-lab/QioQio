//! Splits and focus settle immediately; only incoming content fades.
use crate::ui::motion::NAVIGATION_MS;
use std::time::Instant;

#[derive(Default)]
pub(super) struct Reveal {
    last: Option<String>,
    start: Option<Instant>,
}

impl Reveal {
    pub(super) fn sample(&mut self, key: Option<&str>, now: Instant, reduced: bool) -> f32 {
        if self.last.as_deref() != key {
            self.last = key.map(str::to_owned);
            self.start = key.map(|_| now);
        }
        if reduced {
            self.start = None;
        }
        let Some(start) = self.start else { return 1.0 };
        let t =
            now.saturating_duration_since(start).as_secs_f32() * 1000.0 / NAVIGATION_MS as f32;
        if t >= 1.0 {
            self.start = None;
            return 1.0;
        }
        crate::ui::motion::navigation_alpha(t)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;
    #[test]
    fn shell_motion_keeps_stable_content_still() {
        let mut reveal = Reveal::default();
        let t = Instant::now();
        let end = t + Duration::from_millis(NAVIGATION_MS);
        let initial = reveal.sample(Some("a"), t, false);
        assert!(initial > 0.5 && initial < 1.0);
        assert!(reveal.sample(Some("a"), t + Duration::from_millis(20), false) > initial);
        let sample = reveal.sample(Some("a"), t + Duration::from_millis(100), false);
        assert!((0.85..=0.92).contains(&sample));
        assert_eq!(reveal.sample(Some("a"), end, false), 1.0);
        assert_eq!(reveal.sample(Some("b"), end, false), initial);
        assert_eq!(reveal.sample(None, end, false), 1.0);
        assert_eq!(reveal.sample(Some("b"), end, true), 1.0);
        assert_eq!(reveal.sample(Some("b"), end, false), 1.0);
    }
}
