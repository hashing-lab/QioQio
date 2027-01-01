use std::{
    cell::Cell,
    rc::Rc,
    sync::LazyLock,
    time::{Duration, Instant},
};

use gpui_kit::{
    Bounds, Hsla, IntoElement, Pixels, Styled as _, Window, canvas, fill, point, px, size,
};

const DOT_COUNT: usize = 128;
const FADE_DURATION: Duration = Duration::from_millis(240);
/// Caps ambient empty-state drift so idle or RDP-hosted windows settle to 0% CPU.
const AMBIENT_SETTLE_DURATION: Duration = Duration::from_secs(10);

#[derive(Clone, Copy)]
struct Star {
    radius: f32,
    x: f32,
    y: f32,
    size: f32,
    shade: f32,
    phase: f32,
}

// The same seed and geometry as the approved round-dot preview.
static STARS: LazyLock<Vec<Star>> = LazyLock::new(|| {
    let mut state = 703_215_u32;
    let mut random = || {
        state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        f64::from(state) / 4_294_967_296.0
    };
    let mut stars = Vec::with_capacity(DOT_COUNT);
    for (radius, count, span, axis) in [(122.0, 72, 1.24, 0.80), (77.0, 56, 1.27, 0.74)] {
        for i in 0..count {
            let position = -1.0 + 2.0 * (i as f64 + 0.5 + (random() - 0.5) * 1.12) / count as f64;
            let weight = (1.0 - position.abs().powf(1.85)).max(0.0).powf(1.22);
            let angle = axis + span * position;
            let distance = 2.6 + (0.45 + random() * 8.9) * (0.28 + 0.72 * weight);
            stars.push(Star {
                radius,
                x: (angle.cos() * distance) as f32,
                y: (angle.sin() * distance) as f32,
                size: ((0.69 + 0.98 * weight) * (0.70 + 0.71 * random())) as f32,
                shade: ((0.22 + 0.65 * weight) * (0.71 + random() * 0.29)) as f32,
                phase: (random() * std::f64::consts::TAU) as f32,
            });
            // Keep the preview's two mark-shape samples in the seeded sequence.
            random();
            random();
        }
    }
    stars
});

fn paint_rings(bounds: Bounds<Pixels>, time: f32, opacity: f32, ink: Hsla, window: &mut Window) {
    let scale = (f32::from(bounds.size.width) / 328.0).min(f32::from(bounds.size.height) / 295.0);
    if scale <= 0.0 {
        return;
    }

    let center = bounds.center();
    let shift_x = 0.33 * (time * 0.66).sin();
    let shift_y = 0.33 * (time * 0.53).cos();
    for star in STARS.iter() {
        let x = star.x + shift_x + 0.055 * (time * 0.8 + star.phase).sin();
        let y = star.y + shift_y + 0.055 * (time * 0.8 + star.phase).cos();
        // A point-mass lens produces two images on opposite sides of the center.
        let lens = (0.25 + star.radius.powi(2) / (x * x + y * y).max(0.01)).sqrt();
        let shade = star.shade * (0.98 + 0.04 * (time * 0.77 + star.phase).sin());
        let radius = px(star.size * scale);
        let diameter = radius * 2.0;
        for (image, gain) in [(0.5 + lens, 1.0), (0.5 - lens, 0.88)] {
            let origin = point(
                center.x + px(x * image * scale) - radius,
                center.y + px(y * image * scale) - radius,
            );
            let dot = Bounds::new(origin, size(diameter, diameter));
            let mut quad = fill(dot, ink.opacity(shade * gain * opacity));
            quad.corner_radii = radius.into();
            window.paint_quad(quad);
        }
    }
}

#[derive(Clone, Copy)]
struct Frame {
    bounds: Bounds<Pixels>,
    time: f32,
    opacity: f32,
}

struct Motion {
    previous: Cell<Option<Instant>>,
    started_at: Cell<Option<Instant>>,
    last_drafting: Cell<Option<bool>>,
    frame: Cell<Option<Frame>>,
    pending: Cell<bool>,
}

fn should_continue_ambient_motion(
    window_active: bool,
    started_at: Option<Instant>,
    now: Instant,
    opacity: f32,
    target_opacity: f32,
) -> bool {
    if !window_active {
        return false;
    }
    let within_window =
        started_at.is_some_and(|start| now.saturating_duration_since(start) < AMBIENT_SETTLE_DURATION);
    within_window || (opacity - target_opacity).abs() >= 0.01
}

#[derive(Clone)]
pub(super) struct RingArtwork(Rc<Motion>);

impl Default for RingArtwork {
    fn default() -> Self {
        Self(Rc::new(Motion {
            previous: Cell::new(None),
            started_at: Cell::new(None),
            last_drafting: Cell::new(None),
            frame: Cell::new(None),
            pending: Cell::new(false),
        }))
    }
}

impl RingArtwork {
    pub(super) fn view(
        &self,
        ink: Hsla,
        height: Pixels,
        visible: bool,
        drafting: bool,
    ) -> impl IntoElement + use<> {
        let motion = self.0.clone();
        canvas(
            |_, _, _| (),
            move |bounds, (), window, cx| {
                if !visible {
                    motion.previous.set(None);
                    motion.started_at.set(None);
                    motion.last_drafting.set(None);
                    motion.frame.set(None);
                    return;
                }

                let now = Instant::now();
                let window_active = window.is_window_active() && !cx.reduce_motion();
                if !window_active {
                    motion.started_at.set(None);
                } else if motion.started_at.get().is_none()
                    || motion.last_drafting.get() != Some(drafting)
                {
                    motion.started_at.set(Some(now));
                }
                motion.last_drafting.set(Some(drafting));

                let target = if drafting { 0.48 } else { 1.0 };
                let (time, opacity) = if let Some(frame) = motion.frame.get() {
                    let elapsed = motion
                        .previous
                        .get()
                        .map_or(0.0, |last| (now - last).as_secs_f32().min(0.12));
                    let speed = if drafting { 0.2 } else { 1.0 };
                    if window_active {
                        let blend = 1.0 - (-elapsed * 17.0).exp();
                        (
                            frame.time + elapsed * speed,
                            frame.opacity + (target - frame.opacity) * blend,
                        )
                    } else {
                        (frame.time, target)
                    }
                } else {
                    (1.15, target)
                };
                let keep_animating = should_continue_ambient_motion(
                    window_active,
                    motion.started_at.get(),
                    now,
                    opacity,
                    target,
                );
                let final_opacity = if keep_animating { opacity } else { target };
                motion.previous.set(keep_animating.then_some(now));
                motion.frame.set(Some(Frame {
                    bounds,
                    time,
                    opacity: final_opacity,
                }));
                paint_rings(bounds, time, final_opacity, ink, window);

                if keep_animating && !motion.pending.replace(true) {
                    // Pace redraws and settle automatically so idle shells consume 0% CPU.
                    let weak = Rc::downgrade(&motion);
                    let view = window.current_view();
                    let interval = Duration::from_millis(if drafting { 100 } else { 66 });
                    let timer = cx.background_executor().timer(interval);
                    cx.spawn(async move |cx| {
                        timer.await;
                        if let Some(motion) = weak.upgrade() {
                            motion.pending.set(false);
                            if motion.previous.get().is_some() {
                                cx.update(|cx| cx.notify(view));
                            }
                        }
                    })
                    .detach();
                }
            },
        )
        .w_full()
        .h(height)
        .min_h(px(0.0))
    }
}

struct ActiveSession {
    thread: Option<String>,
    artwork: RingArtwork,
}

struct Fade {
    frame: Frame,
    thread: String,
    start: Instant,
}

#[derive(Default)]
pub(super) struct SessionRings {
    active: Option<ActiveSession>,
    fade: Option<Fade>,
}

impl SessionRings {
    pub(super) fn update(
        &mut self,
        thread: Option<&str>,
        show_empty: bool,
        begin_fade: bool,
        can_animate: bool,
    ) {
        if show_empty {
            self.fade = None;
            if self
                .active
                .as_ref()
                .is_none_or(|active| active.thread.as_deref() != thread)
            {
                self.active = Some(ActiveSession {
                    thread: thread.map(str::to_owned),
                    artwork: RingArtwork::default(),
                });
            }
            return;
        }

        if let Some(active) = self.active.take()
            && begin_fade
            && can_animate
            && (active.thread.is_none() || active.thread.as_deref() == thread)
            && let Some(thread) = thread
            && let Some(frame) = active.artwork.0.frame.get()
        {
            self.fade = Some(Fade {
                frame,
                thread: thread.to_owned(),
                start: Instant::now(),
            });
        }

        if !can_animate
            || self.fade.as_ref().is_some_and(|fade| {
                Some(fade.thread.as_str()) != thread || fade.start.elapsed() >= FADE_DURATION
            })
        {
            self.fade = None;
        }
    }

    pub(super) fn active(&self) -> Option<&RingArtwork> {
        self.active.as_ref().map(|active| &active.artwork)
    }

    pub(super) fn fading_view(&self, ink: Hsla) -> Option<impl IntoElement + use<>> {
        let Fade { frame, start, .. } = *self.fade.as_ref()?;
        Some(
            canvas(
                |_, _, _| (),
                move |_, (), window, cx| {
                    let progress = (start.elapsed().as_secs_f32() / FADE_DURATION.as_secs_f32())
                        .clamp(0.0, 1.0);
                    if !cx.reduce_motion() && progress < 1.0 {
                        let opacity = frame.opacity * (1.0 - progress).powi(2);
                        paint_rings(frame.bounds, frame.time, opacity, ink, window);
                        window.request_animation_frame();
                    }
                },
            )
            .absolute()
            .inset_0(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record_visible_frame(rings: &SessionRings) {
        let bounds = Bounds::new(point(px(10.0), px(10.0)), size(px(360.0), px(180.0)));
        rings.active().unwrap().0.frame.set(Some(Frame {
            bounds,
            time: 1.15,
            opacity: 0.48,
        }));
    }

    #[test]
    fn fades_after_the_first_prompt_creates_a_thread() {
        let mut rings = SessionRings::default();
        rings.update(None, true, false, true);
        record_visible_frame(&rings);
        rings.update(Some("new-thread"), false, true, true);
        assert!(rings.active().is_none());
        let fade = rings.fade.as_ref().unwrap();
        assert_eq!(fade.thread, "new-thread");
        assert_eq!(fade.frame.opacity, 0.48);

        rings.update(Some("other-thread"), false, false, true);
        assert!(rings.fade.is_none());
    }

    #[test]
    fn skips_fade_when_navigating_or_motion_is_disabled() {
        let mut rings = SessionRings::default();
        rings.update(Some("draft"), true, false, true);
        record_visible_frame(&rings);
        rings.update(Some("existing-thread"), false, false, true);
        assert!(rings.fade.is_none());

        rings.update(Some("draft"), true, false, false);
        record_visible_frame(&rings);
        rings.update(Some("draft"), false, true, false);
        assert!(rings.fade.is_none());
    }

    #[test]
    fn ambient_motion_settles_after_window_and_pauses_when_inactive() {
        let start = Instant::now();
        assert!(should_continue_ambient_motion(
            true,
            Some(start),
            start + Duration::from_secs(2),
            1.0,
            1.0
        ));
        assert!(!should_continue_ambient_motion(
            true,
            Some(start),
            start + AMBIENT_SETTLE_DURATION,
            1.0,
            1.0
        ));
        assert!(should_continue_ambient_motion(
            true,
            Some(start),
            start + AMBIENT_SETTLE_DURATION,
            0.8,
            0.48
        ));
        assert!(!should_continue_ambient_motion(
            false,
            Some(start),
            start + Duration::from_secs(1),
            0.8,
            0.48
        ));
    }
}
