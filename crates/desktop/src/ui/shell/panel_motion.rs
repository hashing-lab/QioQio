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

/// Target for a smooth ease-out vertical scroll transition.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum SmoothScrollTarget {
    /// Dynamically tracks `-cur_max_y` on every frame (even as live output grows).
    Bottom,
    /// Glides smoothly to a specific scroll offset `y` (clamped within `[-cur_max_y, 0.0]`).
    OffsetY(f32),
}

/// Smooth cubic ease-out transition for programmatic scroll jumps (`220..=460ms`),
/// honoring `reduce_motion` and dynamically tracking growing targets during live streaming.
#[derive(Clone, Copy, Debug)]
pub(crate) struct SmoothScrollTo {
    start_y: f32,
    target: SmoothScrollTarget,
    start_time: Instant,
    duration_ms: f32,
}

impl SmoothScrollTo {
    pub(crate) fn to_bottom(cur_off_y: f32, cur_max_y: f32, now: Instant) -> Self {
        let distance = (cur_max_y + cur_off_y).max(0.0);
        let duration_ms = (280.0 + (distance / 10.0)).clamp(280.0, 460.0);
        Self {
            start_y: cur_off_y,
            target: SmoothScrollTarget::Bottom,
            start_time: now,
            duration_ms,
        }
    }

    pub(crate) fn to_offset_y(
        cur_off_y: f32,
        target_y: f32,
        cur_max_y: f32,
        now: Instant,
    ) -> Self {
        let clamped_target = if cur_max_y <= 0.0 {
            0.0
        } else {
            target_y.clamp(-cur_max_y, 0.0)
        };
        let distance = (clamped_target - cur_off_y).abs();
        let duration_ms = (220.0 + (distance / 10.0)).clamp(220.0, 420.0);
        Self {
            start_y: cur_off_y,
            target: SmoothScrollTarget::OffsetY(clamped_target),
            start_time: now,
            duration_ms,
        }
    }

    pub(crate) fn is_bottom(self) -> bool {
        matches!(self.target, SmoothScrollTarget::Bottom)
    }

    /// Samples the next scroll offset toward the active target.
    /// Returns `(next_offset_y, finished)`.
    pub(crate) fn sample(self, cur_max_y: f32, now: Instant, reduced: bool) -> (f32, bool) {
        let target_y = match self.target {
            SmoothScrollTarget::Bottom => -cur_max_y,
            SmoothScrollTarget::OffsetY(y) => {
                if cur_max_y <= 0.0 {
                    0.0
                } else {
                    y.clamp(-cur_max_y, 0.0)
                }
            }
        };
        if reduced || (target_y - self.start_y).abs() <= 1.0 {
            return (target_y, true);
        }
        let elapsed_ms = now.saturating_duration_since(self.start_time).as_secs_f32() * 1000.0;
        let t = (elapsed_ms / self.duration_ms).clamp(0.0, 1.0);
        if t >= 1.0 {
            return (target_y, true);
        }
        // Cubic ease-out: smooth responsive takeoff with a cushioned landing.
        let eased = 1.0 - (1.0 - t).powi(3);
        let next_y = self.start_y + (target_y - self.start_y) * eased;
        let done = (target_y - next_y).abs() <= 0.75;
        (if done { target_y } else { next_y }, done)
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

    #[test]
    fn smooth_scroll_to_bottom_eases_monotonically_and_tracks_growing_target() {
        let t0 = Instant::now();
        let anim = SmoothScrollTo::to_bottom(-200.0, 1200.0, t0);
        assert!(anim.is_bottom());
        let (y0, done0) = anim.sample(1200.0, t0, false);
        assert!(!done0);
        assert!((y0 - (-200.0)).abs() < 0.01);

        let (y_q1, done_q1) = anim.sample(1200.0, t0 + Duration::from_millis(95), false);
        assert!(!done_q1);
        assert!(y_q1 < -200.0 && y_q1 > -1200.0);

        let (y_q2, done_q2) = anim.sample(1200.0, t0 + Duration::from_millis(190), false);
        assert!(!done_q2);
        assert!(y_q2 < y_q1 && y_q2 > -1200.0);

        // Target grows mid-flight (streaming response) -> final landing hits new -1500.0 cleanly.
        let (y_end, done_end) = anim.sample(1500.0, t0 + Duration::from_millis(500), false);
        assert!(done_end);
        assert_eq!(y_end, -1500.0);

        // Reduced motion completes immediately.
        let (y_red, done_red) = anim.sample(1200.0, t0, true);
        assert!(done_red);
        assert_eq!(y_red, -1200.0);
    }

    #[test]
    fn smooth_scroll_to_offset_y_eases_upward_and_clamps_to_bounds() {
        let t0 = Instant::now();
        let anim = SmoothScrollTo::to_offset_y(-1100.0, -250.0, 1400.0, t0);
        assert!(!anim.is_bottom());
        let (y_mid, done_mid) = anim.sample(1400.0, t0 + Duration::from_millis(90), false);
        assert!(!done_mid);
        assert!(y_mid > -1100.0 && y_mid < -250.0);

        let (y_end, done_end) = anim.sample(1400.0, t0 + Duration::from_millis(500), false);
        assert!(done_end);
        assert_eq!(y_end, -250.0);

        // Reduced motion jumps straight to clamped target.
        let (y_red, done_red) = anim.sample(1400.0, t0, true);
        assert!(done_red);
        assert_eq!(y_red, -250.0);
    }
}
