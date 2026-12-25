//! Composable GPUI animation and transition helpers for QioQio Desktop.
//!
//! Built directly on `gpui_kit::Animation`, `AnimationExt`, `ease_out_quint`, `ease_in_out`,
//! and `pulsating_between`. All entrance animations start above zero opacity (`>= 0.18`) and
//! never animate box dimensions from zero so layout bounds remain non-zero on frame 0 and
//! automatically honor `App::reduce_motion`.

use std::path::Path;
use std::time::Duration;

use gpui_kit::{
    Animation, AnimationExt as _, AnyElement, Easing, ElementId, Hsla, IntoElement,
    ParentElement as _, Styled as _, TimedTransformation, Transformation, div, ease_in_out,
    ease_out_quint, pulsating_between, px, size, svg,
};

use crate::domain::SessionStatus;
use crate::state::app_state::SchedulePage;
use crate::state::{DesktopStore, IntegrationsTab, PrimaryMode, ResourcesTab, SettingsTab};

/// Only navigation enters the animation key. Never include a timer, filter,
/// selected provider, edited string, record ID or other changing content.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Section {
    #[default]
    Root,
    Settings(SettingsTab),
    Resources(ResourcesTab),
    Integrations(IntegrationsTab),
    Plans,
    History,
    Create,
    Edit,
}

impl Section {
    fn schedules(page: SchedulePage, editing: bool) -> Self {
        match page {
            SchedulePage::List => Self::Plans,
            SchedulePage::History => Self::History,
            SchedulePage::Editor if editing => Self::Edit,
            SchedulePage::Editor => Self::Create,
        }
    }

    fn settings(tab: SettingsTab) -> Self {
        Self::Settings(match tab {
            SettingsTab::Appearance => SettingsTab::General,
            other => other,
        })
    }
}

/// Unit circle SVG with anti-aliasing padding (`r=10.5` in `24x24`, `0.875` fill):
/// `8px` box -> `7.0px` core dot; `20px`/`18px` boxes -> crisp breathing halos with zero clipping.
const STATUS_DOT_CIRCLE_SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><circle cx="12" cy="12" r="10.5" fill="currentColor"/></svg>"#;

pub const DURATION_FAST_MS: u64 = 140;
pub const DURATION_NORMAL_MS: u64 = 200;
// Structural changes should still be perceptible 100 ms after navigation.
pub(crate) const NAVIGATION_MS: u64 = 260;
const NAVIGATION_START: f32 = 0.55;

fn navigation_progress(t: f32) -> f32 {
    1.0 - (1.0 - t).powi(3)
}

pub(crate) fn navigation_alpha(t: f32) -> f32 {
    incoming_opacity(navigation_progress(t))
}

pub(crate) fn navigation_fade(reduced: bool) -> Animation {
    if reduced {
        return Animation::new(Duration::from_millis(1)).with_easing(|_| 1.0);
    }
    Animation::new(Duration::from_millis(NAVIGATION_MS)).with_easing(navigation_progress)
}

pub(crate) fn incoming_opacity(delta: f32) -> f32 {
    NAVIGATION_START + (1.0 - NAVIGATION_START) * delta
}

pub const DURATION_PULSE_MS: u64 = 1500;

/// Smooth dim backdrop fade-in for centered modals (`160ms` quintic ease-out).
pub fn animate_modal_backdrop(
    el: impl IntoElement,
    anim_id: impl Into<ElementId>,
) -> impl IntoElement {
    let inner: AnyElement = el.into_any_element();
    div()
        .absolute()
        .inset_0()
        .child(inner)
        .with_animation(
            anim_id,
            Animation::new(Duration::from_millis(160)).with_easing(ease_out_quint()),
            |this, delta| this.opacity(0.2 + 0.8 * delta),
        )
}

/// Upward float-in transition for modal cards (`210ms` quintic ease-out).
pub fn animate_modal_card(
    el: impl IntoElement,
    anim_id: impl Into<ElementId>,
) -> impl IntoElement {
    let inner: AnyElement = el.into_any_element();
    div().child(inner).with_animation(
        anim_id,
        Animation::new(Duration::from_millis(210)).with_easing(ease_out_quint()),
        |this, delta| this.opacity(0.2 + 0.8 * delta).mt(px(10.0 * (1.0 - delta))),
    )
}

/// Crisp popover float entrance (`150ms` quintic ease-out), sliding downward out of the trigger.
///
/// Uses `relative().top(...)` rather than margin so `Positioner` layout bounds stay invariant.
pub fn animate_popover(el: impl IntoElement, anim_id: impl Into<ElementId>) -> impl IntoElement {
    animate_popover_for(el, anim_id, gpui_kit::base::Placement::Bottom)
}

/// Directional popover float entrance (`150ms` quintic ease-out).
///
/// Slides smoothly away from the trigger edge (`-5px -> 0` when opening below, `+5px -> 0` when
/// opening above) without mutating layout size inside `Positioner`.
pub fn animate_popover_for(
    el: impl IntoElement,
    anim_id: impl Into<ElementId>,
    placement: gpui_kit::base::Placement,
) -> impl IntoElement {
    let (dx, dy) = match placement {
        gpui_kit::base::Placement::Bottom => (0.0, -3.5),
        gpui_kit::base::Placement::Top => (0.0, 3.5),
        gpui_kit::base::Placement::Right => (-4.0, 0.0),
        gpui_kit::base::Placement::Left => (4.0, 0.0),
    };
    let inner: AnyElement = el.into_any_element();
    div().relative().child(inner).with_animation(
        anim_id,
        Animation::new(Duration::from_millis(150)).with_easing(ease_out_quint()),
        move |this, delta| {
            this.opacity(0.25 + 0.75 * delta)
                .left(px(dx * (1.0 - delta)))
                .top(px(dy * (1.0 - delta)))
        },
    )
}

/// Snappy right-click context menu entrance (`120ms` quintic ease-out, subtle `4px` settle).
pub fn animate_context_menu(
    el: impl IntoElement,
    anim_id: impl Into<ElementId>,
) -> impl IntoElement {
    let inner: AnyElement = el.into_any_element();
    div().relative().child(inner).with_animation(
        anim_id,
        Animation::new(Duration::from_millis(120)).with_easing(ease_out_quint()),
        |this, delta| {
            this.opacity(0.35 + 0.65 * delta)
                .top(px(-4.0 * (1.0 - delta)))
        },
    )
}

/// Right-edge engineering drawer slide-in (navigation timing).
///
/// Preserves the drawer's intrinsic width inside horizontal split rows so sibling primary
/// surfaces never collapse to `0px`, and slides via relative offset so sibling layout stays
/// invariant during the entrance animation.
pub fn animate_drawer_right(
    el: impl IntoElement,
    anim_id: impl Into<ElementId>,
    reduced: bool,
) -> impl IntoElement {
    let inner: AnyElement = el.into_any_element();
    div()
        .h_full()
        .min_h_0()
        .flex()
        .flex_col()
        .flex_shrink_0()
        .relative()
        .child(inner)
        .with_animation(
            anim_id,
            navigation_fade(reduced),
            |this, delta| {
                this.opacity(incoming_opacity(delta))
                    .left(px(16.0 * (1.0 - delta)))
            },
        )
}

/// Right-dock tab pane transition inside a full-width resizable panel body.
pub fn animate_dock_pane(
    el: impl IntoElement,
    anim_id: impl Into<ElementId>,
    reduced: bool,
) -> impl IntoElement {
    let inner: AnyElement = el.into_any_element();
    div()
        .flex_1()
        .size_full()
        .min_w_0()
        .min_h_0()
        .flex()
        .flex_col()
        .relative()
        .child(inner)
        .with_animation(
            anim_id,
            navigation_fade(reduced),
            |this, delta| {
                this.opacity(incoming_opacity(delta))
                    .left(px(16.0 * (1.0 - delta)))
            },
        )
}

/// Keep one entrance per surface. Retain the key across redraws so typing,
/// scrolling, and preference updates never restart a transition.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct PageMotion {
    mode: Option<PrimaryMode>,
    section: Section,
    local: bool,
}

impl PageMotion {
    pub(crate) fn update(&mut self, store: &DesktopStore) {
        let section = match store.primary_mode {
            PrimaryMode::Settings => Section::settings(store.settings_tab),
            PrimaryMode::Schedules => Section::schedules(
                store.schedule_page,
                store.schedule_draft.editing_id.is_some(),
            ),
            PrimaryMode::Resources => Section::Resources(store.resources_tab),
            PrimaryMode::Integrations => Section::Integrations(store.integrations_tab),
            PrimaryMode::Workspace
            | PrimaryMode::CallTrace
            | PrimaryMode::FactCloud
            | PrimaryMode::Assets
            | PrimaryMode::RemoteAccess => {
                Section::Root
            }
        };
        self.enter(store.primary_mode, section);
    }

    fn enter(&mut self, mode: PrimaryMode, section: Section) {
        if self.mode != Some(mode) || self.section != section {
            self.local = self.mode == Some(mode);
            self.mode = Some(mode);
            self.section = section;
        }
    }

    fn style(self, reduced: bool) -> (u64, f32, f32) {
        if reduced {
            (0, 1.0, 0.0)
        } else if self.local {
            (NAVIGATION_MS, NAVIGATION_START, 0.0)
        } else {
            (NAVIGATION_MS, NAVIGATION_START, 5.0)
        }
    }
}

pub(crate) fn animate_page_enter(
    el: impl IntoElement,
    page: PageMotion,
    reduced: bool,
) -> impl IntoElement {
    let anim_id = ElementId::Name(format!("anim-page-{:?}-{:?}", page.mode, page.section).into());
    let (duration, opacity, offset) = page.style(reduced);
    let inner: AnyElement = el.into_any_element();
    div()
        .flex_1()
        .size_full()
        .min_w_0()
        .min_h_0()
        .flex()
        .flex_col()
        .child(inner)
        .with_animation(
            anim_id,
            Animation::new(Duration::from_millis(duration.max(1))).with_easing(navigation_progress),
            move |this, delta| {
                let this = this.opacity(opacity + (1.0 - opacity) * delta);
                if offset == 0.0 { this } else { this.mt(px(offset * (1.0 - delta))) }
            },
        )
}

/// Subtle timeline message entrance (`190ms` quintic ease-out).
pub fn animate_message_enter(
    el: impl IntoElement,
    anim_id: impl Into<ElementId>,
) -> impl IntoElement {
    let inner: AnyElement = el.into_any_element();
    div()
        .w_full()
        .min_w_0()
        .child(inner)
        .with_animation(
            anim_id,
            Animation::new(Duration::from_millis(190)).with_easing(ease_out_quint()),
            |this, delta| this.opacity(0.25 + 0.75 * delta).mt(px(8.0 * (1.0 - delta))),
        )
}

/// Toast entrance slide-in (`220ms` quintic ease-out, vertical-only so centered stacks never drift sideways).
pub fn animate_toast_enter(
    el: impl IntoElement,
    anim_id: impl Into<ElementId>,
) -> impl IntoElement {
    let inner: AnyElement = el.into_any_element();
    div().w_full().child(inner).with_animation(
        anim_id,
        Animation::new(Duration::from_millis(220)).with_easing(ease_out_quint()),
        |this, delta| {
            this.opacity(0.2 + 0.8 * delta)
                .mt(px(6.0 * (1.0 - delta)))
        },
    )
}

/// Smooth inset rounded countdown bar for auto-dismissing toasts (capped at 30 FPS).
pub fn animate_toast_progress(
    color: gpui_kit::Hsla,
    duration_ms: u64,
    anim_id: impl Into<ElementId>,
) -> impl IntoElement {
    div()
        .w_full()
        .px_3p5()
        .pb_2()
        .child(
            div()
                .w_full()
                .h(px(2.0))
                .rounded_full()
                .bg(color.opacity(0.12))
                .overflow_hidden()
                .child(
                    div()
                        .h_full()
                        .rounded_full()
                        .bg(color.opacity(0.48))
                        .with_animation(
                            anim_id,
                            Animation::new(Duration::from_millis(duration_ms.max(400)))
                                .with_max_fps(30.0),
                            |this, delta| {
                                this.w(gpui_kit::relative((1.0 - delta).clamp(0.001, 1.0)))
                            },
                        ),
                ),
        )
}

/// Smooth disclosure reveal for collapsible panels (`160ms` ease-in-out).
pub fn animate_expand_reveal(
    el: impl IntoElement,
    anim_id: impl Into<ElementId>,
) -> impl IntoElement {
    let inner: AnyElement = el.into_any_element();
    div()
        .w_full()
        .min_w_0()
        .child(inner)
        .with_animation(
            anim_id,
            Animation::new(Duration::from_millis(160)).with_easing(ease_in_out),
            |this, delta| this.opacity(0.3 + 0.7 * delta).mt(px(-4.0 * (1.0 - delta))),
        )
}

/// Top-right floating Summary Card entrance (`200ms` quintic ease-out, gentle settle from top-right).
/// Starts above `0.22` opacity with invariant box dimensions so headless UI tests read true bounds.
pub fn animate_summary_card_enter(
    el: impl IntoElement,
    anim_id: impl Into<ElementId>,
) -> impl IntoElement {
    let inner: AnyElement = el.into_any_element();
    div()
        .relative()
        .max_h_full()
        .min_h_0()
        .flex()
        .flex_col()
        .child(inner)
        .with_animation(
        anim_id,
        Animation::new(Duration::from_millis(DURATION_NORMAL_MS)).with_easing(ease_out_quint()),
        |this, delta| {
            this.opacity(0.22 + 0.78 * delta)
                .top(px(-6.0 * (1.0 - delta)))
                .right(px(-8.0 * (1.0 - delta)))
        },
    )
}

/// Top-right compact Summary Pill morph entrance (`170ms` quintic ease-out).
pub fn animate_summary_pill_enter(
    el: impl IntoElement,
    anim_id: impl Into<ElementId>,
) -> impl IntoElement {
    let inner: AnyElement = el.into_any_element();
    div().relative().child(inner).with_animation(
        anim_id,
        Animation::new(Duration::from_millis(170)).with_easing(ease_out_quint()),
        |this, delta| {
            this.opacity(0.25 + 0.75 * delta)
                .top(px(-4.0 * (1.0 - delta)))
                .right(px(-4.0 * (1.0 - delta)))
        },
    )
}

/// Smoothly interpolates the timeline scroll container's right gutter (`24px <-> 328px`)
/// when the Summary Panel expands, folds to pill, or hides, keeping right-aligned user bubbles clear.
pub fn animate_summary_gutter<E>(
    el: E,
    from_pr: f32,
    to_pr: f32,
    anim_id: impl Into<ElementId>,
) -> impl IntoElement
where
    E: IntoElement + gpui_kit::Styled + 'static,
{
    el.with_animation(
        anim_id,
        Animation::new(Duration::from_millis(DURATION_NORMAL_MS)).with_easing(ease_out_quint()),
        move |this, delta| {
            let cur = from_pr + (to_pr - from_pr) * delta;
            this.pr(px(cur))
        },
    )
}

/// Calm breathing pulse for active status indicators & streaming cursors (capped at 30 FPS).
pub fn animate_pulse(
    el: impl IntoElement,
    anim_id: impl Into<ElementId>,
    min_opacity: f32,
    duration_ms: u64,
) -> impl IntoElement {
    let inner: AnyElement = el.into_any_element();
    div().child(inner).with_animation(
        anim_id,
        Animation::new(Duration::from_millis(duration_ms))
            .repeat()
            .with_easing(pulsating_between(min_opacity.clamp(0.15, 0.95), 1.0))
            .with_max_fps(30.0),
        gpui_kit::Styled::opacity,
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SessionDotKind {
    Running,
    Waiting,
    Error,
}

impl SessionDotKind {
    #[must_use]
    pub const fn from_status(status: SessionStatus) -> Option<Self> {
        match status {
            SessionStatus::Thinking | SessionStatus::Streaming | SessionStatus::RunningTools => {
                Some(Self::Running)
            }
            SessionStatus::PendingApproval
            | SessionStatus::WaitingUserInput
            | SessionStatus::PlanReview => Some(Self::Waiting),
            SessionStatus::Error => Some(Self::Error),
            SessionStatus::Idle | SessionStatus::Completed => None,
        }
    }
}

fn breathing_circle(
    diameter_px: f32,
    color: Hsla,
    period_ms: u64,
    from: Transformation,
    to: Transformation,
) -> AnyElement {
    let timed = TimedTransformation::new(Duration::from_millis(period_ms))
        .from(from)
        .to(to)
        .with_easing(Easing::EaseInOut)
        .alternate()
        .with_max_fps(30.0);
    div()
        .absolute()
        .inset_0()
        .flex()
        .items_center()
        .justify_center()
        .child(
            svg()
                .data(STATUS_DOT_CIRCLE_SVG)
                .size(px(diameter_px))
                .text_color(color)
                .with_timed_transformation(timed),
        )
        .into_any_element()
}

/// Renders a zero-layout-shift, GPU-composited session status dot (`Running`, `Waiting`, `Error`).
///
/// Uses `Svg::with_timed_transformation` so GPUI updates only the scene sprite transform & alpha
/// on present without re-rendering `Sidebar` / `DesktopShell`, automatically skips sprites clipped
/// outside the scroll viewport (`content_mask`), and falls back to static rendering when
/// `App::reduce_motion()` is enabled.
pub fn render_session_status_dot(kind: SessionDotKind, color: Hsla) -> AnyElement {
    let container = div()
        .size(px(20.0))
        .relative()
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_center();

    match kind {
        SessionDotKind::Running => container
            .child(breathing_circle(
                20.0,
                color,
                2400,
                Transformation::scale(size(0.62, 0.62)).with_alpha(0.10),
                Transformation::scale(size(1.0, 1.0)).with_alpha(0.22),
            ))
            .child(breathing_circle(
                8.0,
                color,
                2400,
                Transformation::alpha(0.88),
                Transformation::alpha(1.0),
            ))
            .into_any_element(),
        SessionDotKind::Waiting => container
            .child(breathing_circle(
                18.0,
                color,
                3200,
                Transformation::scale(size(0.62, 0.62)).with_alpha(0.09),
                Transformation::scale(size(1.0, 1.0)).with_alpha(0.18),
            ))
            .child(breathing_circle(
                8.0,
                color,
                3200,
                Transformation::alpha(0.88),
                Transformation::alpha(1.0),
            ))
            .into_any_element(),
        SessionDotKind::Error => container
            .child(div().size(px(7.0)).rounded_full().bg(color))
            .into_any_element(),
    }
}

fn parse_bool_flag(raw: &str) -> Option<bool> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Some(true),
        "0" | "false" | "no" | "off" => Some(false),
        _ => None,
    }
}

pub(crate) fn parse_reduce_motion_env(
    qioqio_val: Option<&str>,
    gtk_val: Option<&str>,
) -> Option<bool> {
    if let Some(raw) = qioqio_val
        && let Some(b) = parse_bool_flag(raw)
    {
        return Some(b);
    }
    if let Some(raw) = gtk_val
        && let Some(enabled) = parse_bool_flag(raw)
    {
        return Some(!enabled);
    }
    None
}

pub(crate) fn parse_gtk_settings_reduce_motion(content: &str) -> Option<bool> {
    for line in content.lines() {
        let trimmed = line.split(['#', ';']).next().unwrap_or("").trim();
        let Some((key, val)) = trimmed.split_once('=') else {
            continue;
        };
        if key.trim().eq_ignore_ascii_case("gtk-enable-animations")
            && let Some(enabled) = parse_bool_flag(val)
        {
            return Some(!enabled);
        }
    }
    None
}

pub(crate) fn parse_kdeglobals_reduce_motion(content: &str) -> Option<bool> {
    for line in content.lines() {
        let trimmed = line.split(['#', ';']).next().unwrap_or("").trim();
        let Some((key, val)) = trimmed.split_once('=') else {
            continue;
        };
        if key.trim().eq_ignore_ascii_case("AnimationDurationFactor")
            && let Ok(factor) = val.trim().parse::<f32>()
        {
            return Some(factor <= 0.0);
        }
    }
    None
}

fn read_reduce_motion_from_config_file(
    path: &Path,
    parser: fn(&str) -> Option<bool>,
) -> Option<bool> {
    std::fs::read_to_string(path).ok().and_then(|s| parser(&s))
}

/// Detects OS or environment reduced-motion preference (`prefers-reduced-motion`).
#[must_use]
pub fn detect_system_reduce_motion() -> bool {
    let qioqio_env = std::env::var("QIOQIO_REDUCE_MOTION").ok();
    let gtk_env = std::env::var("GTK_ENABLE_ANIMATIONS").ok();
    if let Some(pref) = parse_reduce_motion_env(qioqio_env.as_deref(), gtk_env.as_deref()) {
        return pref;
    }

    #[cfg(target_os = "macos")]
    {
        if let Ok(out) = std::process::Command::new("defaults")
            .args(["read", "com.apple.universalaccess", "reduceMotion"])
            .output()
            && out.status.success()
            && String::from_utf8_lossy(&out.stdout).trim() == "1"
        {
            return true;
        }
    }

    #[cfg(target_os = "linux")]
    {
        if let Ok(home) = std::env::var("HOME")
            && !home.trim().is_empty()
        {
            let cfg_dir = Path::new(home.trim()).join(".config");
            for rel in ["gtk-4.0/settings.ini", "gtk-3.0/settings.ini"] {
                if let Some(reduce) = read_reduce_motion_from_config_file(
                    &cfg_dir.join(rel),
                    parse_gtk_settings_reduce_motion,
                ) {
                    return reduce;
                }
            }
            if let Some(reduce) = read_reduce_motion_from_config_file(
                &cfg_dir.join("kdeglobals"),
                parse_kdeglobals_reduce_motion,
            ) {
                return reduce;
            }
        }
        let desktop = format!(
            "{} {}",
            std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default(),
            std::env::var("DESKTOP_SESSION").unwrap_or_default()
        )
        .to_ascii_lowercase();
        if ["gnome", "cinnamon", "mate", "budgie", "pantheon"]
            .iter()
            .any(|k| desktop.contains(k))
            && let Ok(out) = std::process::Command::new("gsettings")
                .args(["get", "org.gnome.desktop.interface", "enable-animations"])
                .output()
            && out.status.success()
            && String::from_utf8_lossy(&out.stdout).trim() == "false"
        {
            return true;
        }
    }

    #[cfg(target_os = "windows")]
    {
        if let Ok(out) = std::process::Command::new("reg")
            .args([
                "query",
                r"HKCU\Control Panel\Desktop\WindowMetrics",
                "/v",
                "MinAnimate",
            ])
            .output()
            && out.status.success()
            && String::from_utf8_lossy(&out.stdout)
                .lines()
                .any(|l| l.contains("MinAnimate") && l.trim_end().ends_with('0'))
        {
            return true;
        }
    }

    let _ = read_reduce_motion_from_config_file;
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_motion_tracks_real_surface_changes() {
        let mut page = PageMotion::default();
        page.enter(PrimaryMode::Settings, Section::settings(SettingsTab::General));
        let initial = page;
        assert!(!initial.local);
        page.enter(PrimaryMode::Settings, Section::settings(SettingsTab::Appearance));
        assert_eq!(page, initial);
        for tab in SettingsTab::ALL.into_iter().skip(1) {
            let previous = page;
            page.enter(PrimaryMode::Settings, Section::settings(tab));
            assert_ne!(page, previous);
            assert_eq!(page.style(false), (NAVIGATION_MS, NAVIGATION_START, 0.0));
            assert_eq!(page.style(true), (0, 1.0, 0.0));
            let stable = page;
            page.enter(PrimaryMode::Settings, Section::settings(tab));
            assert_eq!(page, stable);
        }
        page.enter(PrimaryMode::Workspace, Section::Root);
        let workspace = page;
        page.enter(PrimaryMode::Workspace, Section::Root);
        assert_eq!(workspace, page);
        page.enter(PrimaryMode::Settings, Section::settings(SettingsTab::Models));
        assert!(!page.local);
    }

    #[test]
    fn subpage_motion_only_tracks_navigation() {
        use PrimaryMode::{Integrations, Resources, Schedules};
        use SchedulePage::{Editor, History, List};
        let mut page = PageMotion::default();
        for (mode, section) in [
            (Schedules, Section::schedules(List, false)),
            (Schedules, Section::schedules(History, false)),
            (Schedules, Section::schedules(Editor, false)),
            (Schedules, Section::schedules(Editor, true)),
            (Schedules, Section::schedules(List, true)),
        ].into_iter()
            .chain(ResourcesTab::ALL.map(|tab| (Resources, Section::Resources(tab))))
            .chain(IntegrationsTab::ALL.map(|tab| (Integrations, Section::Integrations(tab))))
        {
            let previous = page;
            page.enter(mode, section);
            assert_ne!(page, previous);
            assert_eq!(page.local, previous.mode == Some(mode));
            assert_eq!(page.style(true), (0, 1.0, 0.0));
            let stable = page;
            page.enter(mode, section);
            assert_eq!(page, stable);
        }
        assert_eq!(Section::schedules(History, true), Section::schedules(History, false));
    }

    #[test]
    fn navigation_remains_visible_after_100ms() {
        let alpha = navigation_alpha(100.0 / NAVIGATION_MS as f32);
        assert!((0.85..=0.92).contains(&alpha));
        assert_eq!(navigation_alpha(0.0), NAVIGATION_START);
        assert_eq!(navigation_alpha(1.0), 1.0);
    }

    #[test]
    fn animation_durations_are_responsive() {
        const {
            assert!(DURATION_FAST_MS < DURATION_NORMAL_MS);
            assert!(DURATION_NORMAL_MS <= NAVIGATION_MS);
            assert!(NAVIGATION_MS < 350);
            assert!(DURATION_PULSE_MS >= 800);
        }
    }

    #[test]
    fn session_dot_kind_maps_statuses_and_detects_reduced_motion_configs() {
        assert_eq!(
            SessionDotKind::from_status(SessionStatus::Thinking),
            Some(SessionDotKind::Running)
        );
        assert_eq!(
            SessionDotKind::from_status(SessionStatus::Streaming),
            Some(SessionDotKind::Running)
        );
        assert_eq!(
            SessionDotKind::from_status(SessionStatus::RunningTools),
            Some(SessionDotKind::Running)
        );
        assert_eq!(
            SessionDotKind::from_status(SessionStatus::PendingApproval),
            Some(SessionDotKind::Waiting)
        );
        assert_eq!(
            SessionDotKind::from_status(SessionStatus::WaitingUserInput),
            Some(SessionDotKind::Waiting)
        );
        assert_eq!(
            SessionDotKind::from_status(SessionStatus::PlanReview),
            Some(SessionDotKind::Waiting)
        );
        assert_eq!(
            SessionDotKind::from_status(SessionStatus::Error),
            Some(SessionDotKind::Error)
        );
        assert_eq!(SessionDotKind::from_status(SessionStatus::Idle), None);
        assert_eq!(SessionDotKind::from_status(SessionStatus::Completed), None);

        assert_eq!(parse_reduce_motion_env(Some("1"), None), Some(true));
        assert_eq!(parse_reduce_motion_env(Some("false"), None), Some(false));
        assert_eq!(parse_reduce_motion_env(None, Some("0")), Some(true));
        assert_eq!(parse_reduce_motion_env(None, Some("1")), Some(false));

        assert_eq!(
            parse_gtk_settings_reduce_motion("[Settings]\ngtk-enable-animations=false\n"),
            Some(true)
        );
        assert_eq!(
            parse_gtk_settings_reduce_motion("[Settings]\ngtk-enable-animations = 1\n"),
            Some(false)
        );
        assert_eq!(
            parse_kdeglobals_reduce_motion("[KDE]\nAnimationDurationFactor=0\n"),
            Some(true)
        );
        assert_eq!(
            parse_kdeglobals_reduce_motion("[KDE]\nAnimationDurationFactor=1\n"),
            Some(false)
        );
    }
}
