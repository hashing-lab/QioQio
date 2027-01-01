//! Embedded authentic LobeHub SVG brand icons + `AssetSource` composite wrapper.
//!
//! All SVGs are compiled into the binary via `include_bytes!` so `QioQio.app` on macOS
//! and Linux binaries render crisp vector logos offline with zero external path dependencies.

use std::borrow::Cow;
use std::time::Duration;

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::{Icon, h_flex};
use gpui_kit::{
    Animation, AnimationExt as _, AnyElement, AssetSource, Easing, ElementId, Hsla, InteractiveElement as _, IntoElement as _,
    ParentElement as _, Pixels, Result,
    SharedString, Styled as _, TimedTransformation, Transformation, div, point, px, rgb, svg,
};

use crate::domain::SessionStatus;
use crate::infra::service::AgentBackend;
use crate::theme::DesktopPalette;

/// Composite `AssetSource` serving embedded LobeHub brand SVGs under `brands/*.svg`
/// while delegating all standard Lucide/gpui-kit assets to `gpui_kit::assets::AllAssets`.
pub struct QioQioAssets;

const BRAND_ASSETS: &[(&str, &[u8])] = &[
    (
        "brands/qioqio-wordmark.svg",
        include_bytes!("../../assets/icons/qioqio-wordmark.svg"),
    ),
    (
        "brands/qioqio-double-ring.svg",
        include_bytes!("../../assets/icons/double-ring.svg"),
    ),
    (
        "brands/claude.svg",
        include_bytes!("../../assets/icons/lobehub/claude.svg"),
    ),
    (
        "brands/anthropic.svg",
        include_bytes!("../../assets/icons/lobehub/anthropic.svg"),
    ),
    (
        "brands/openai.svg",
        include_bytes!("../../assets/icons/lobehub/openai.svg"),
    ),
    (
        "brands/gemini.svg",
        include_bytes!("../../assets/icons/lobehub/gemini.svg"),
    ),
    (
        "brands/deepseek.svg",
        include_bytes!("../../assets/icons/lobehub/deepseek.svg"),
    ),
    (
        "brands/zhipu.svg",
        include_bytes!("../../assets/icons/lobehub/zhipu.svg"),
    ),
    (
        "brands/minimax.svg",
        include_bytes!("../../assets/icons/lobehub/minimax.svg"),
    ),
    (
        "brands/kimi.svg",
        include_bytes!("../../assets/icons/lobehub/kimi.svg"),
    ),
    (
        "brands/moonshot.svg",
        include_bytes!("../../assets/icons/lobehub/moonshot.svg"),
    ),
    (
        "brands/openrouter.svg",
        include_bytes!("../../assets/icons/lobehub/openrouter.svg"),
    ),
    (
        "brands/ollama.svg",
        include_bytes!("../../assets/icons/lobehub/ollama.svg"),
    ),
    (
        "brands/lmstudio.svg",
        include_bytes!("../../assets/icons/lobehub/lmstudio.svg"),
    ),
    (
        "brands/antigravity.svg",
        include_bytes!("../../assets/icons/lobehub/antigravity.svg"),
    ),
    (
        "brands/zcode.svg",
        include_bytes!("../../assets/icons/lobehub/zcode.svg"),
    ),
    (
        "brands/codebuddy.svg",
        include_bytes!("../../assets/icons/lobehub/codebuddy.svg"),
    ),
    (
        "brands/pi.svg",
        include_bytes!("../../assets/icons/lobehub/pi.svg"),
    ),
];

impl AssetSource for QioQioAssets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        if let Some((_, bytes)) = BRAND_ASSETS.iter().find(|(p, _)| *p == path) {
            return Ok(Some(Cow::Borrowed(*bytes)));
        }
        gpui_kit::assets::AllAssets.load(path)
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        if path == "brands" || path == "brands/" {
            return Ok(BRAND_ASSETS
                .iter()
                .map(|(p, _)| SharedString::from(*p))
                .collect());
        }
        gpui_kit::assets::AllAssets.list(path)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum BrandIcon {
    QioQio,
    Claude,
    Anthropic,
    OpenAi,
    Gemini,
    DeepSeek,
    Zhipu,
    MiniMax,
    Kimi,
    Moonshot,
    OpenRouter,
    Ollama,
    LmStudio,
    Antigravity,
    Zcode,
    CodeBuddy,
    Pi,
}

impl BrandIcon {
    #[must_use]
    pub fn for_agent_backend(backend: AgentBackend) -> Self {
        match backend {
            AgentBackend::Native => Self::QioQio,
            AgentBackend::AcpClaudeCode => Self::Claude,
            AgentBackend::AcpCodex => Self::OpenAi,
            AgentBackend::AcpAntigravity => Self::Antigravity,
            AgentBackend::AcpZcode => Self::Zcode,
            AgentBackend::AcpCodeBuddy => Self::CodeBuddy,
            AgentBackend::AcpPi => Self::Pi,
        }
    }

    #[must_use]
    pub fn for_provider_or_model(raw: &str) -> Self {
        let s = raw.trim().to_ascii_lowercase();
        if s.contains("claude") || s.contains("sonnet") || s.contains("opus") || s.contains("haiku") {
            Self::Claude
        } else if s.contains("anthropic") {
            Self::Anthropic
        } else if s.contains("openai") || s.contains("gpt") || s.contains("codex") || s.starts_with("o1") || s.starts_with("o3") || s.starts_with("o4") {
            Self::OpenAi
        } else if s.contains("antigravity") || s.contains("agy") {
            Self::Antigravity
        } else if s.contains("gemini") || s.contains("google") {
            Self::Gemini
        } else if s.contains("deepseek") {
            Self::DeepSeek
        } else if s.contains("zhipu") || s.contains("bigmodel") || s.contains("glm") {
            Self::Zhipu
        } else if s.contains("minimax") {
            Self::MiniMax
        } else if s.contains("kimi") {
            Self::Kimi
        } else if s.contains("moonshot") {
            Self::Moonshot
        } else if s.contains("openrouter") {
            Self::OpenRouter
        } else if s.contains("ollama") {
            Self::Ollama
        } else if s.contains("lmstudio") || s.contains("lm-studio") || s.contains("lm studio") {
            Self::LmStudio
        } else if s.contains("zcode") {
            Self::Zcode
        } else if s.contains("codebuddy") || s.contains("code-buddy") {
            Self::CodeBuddy
        } else if s.contains("pi") {
            Self::Pi
        } else {
            Self::QioQio
        }
    }

    #[must_use]
    pub fn svg_path(self) -> Option<&'static str> {
        match self {
            Self::QioQio => Some("brands/qioqio-double-ring.svg"),
            Self::Claude => Some("brands/claude.svg"),
            Self::Anthropic => Some("brands/anthropic.svg"),
            Self::OpenAi => Some("brands/openai.svg"),
            Self::Gemini => Some("brands/gemini.svg"),
            Self::DeepSeek => Some("brands/deepseek.svg"),
            Self::Zhipu => Some("brands/zhipu.svg"),
            Self::MiniMax => Some("brands/minimax.svg"),
            Self::Kimi => Some("brands/kimi.svg"),
            Self::Moonshot => Some("brands/moonshot.svg"),
            Self::OpenRouter => Some("brands/openrouter.svg"),
            Self::Ollama => Some("brands/ollama.svg"),
            Self::LmStudio => Some("brands/lmstudio.svg"),
            Self::Antigravity => Some("brands/antigravity.svg"),
            Self::Zcode => Some("brands/zcode.svg"),
            Self::CodeBuddy => Some("brands/codebuddy.svg"),
            Self::Pi => Some("brands/pi.svg"),
        }
    }

    #[must_use]
    pub fn tint(self, palette: &DesktopPalette) -> Hsla {
        match self {
            Self::Claude | Self::Anthropic => rgb(0xD97757).into(),
            Self::Gemini => if palette.is_dark { rgb(0x60A5FA) } else { rgb(0x3B82F6) }.into(),
            Self::DeepSeek => if palette.is_dark { rgb(0x7C96FF) } else { rgb(0x4D6BFE) }.into(),
            Self::Zhipu => if palette.is_dark { rgb(0x7894FF) } else { rgb(0x3859FF) }.into(),
            Self::MiniMax => if palette.is_dark { rgb(0xFB7185) } else { rgb(0xE11D48) }.into(),
            Self::LmStudio => if palette.is_dark { rgb(0xA78BFA) } else { rgb(0x6D28D9) }.into(),
            Self::CodeBuddy => if palette.is_dark { rgb(0x817DFF) } else { rgb(0x6157F5) }.into(),
            Self::Antigravity => palette.accent,
            Self::QioQio
            | Self::OpenAi
            | Self::Kimi
            | Self::Moonshot
            | Self::OpenRouter
            | Self::Ollama
            | Self::Zcode
            | Self::Pi => palette.text_primary,
        }
    }
}

/// Renders the horizontal `QioQio` vector wordmark SVG tinted with `palette.text_primary`
/// (crisp ink on Cream/Light, crisp ivory/white on Midnight/Night).
pub fn render_brand_wordmark(height_px: Pixels, palette: &DesktopPalette) -> AnyElement {
    h_flex()
        .items_center()
        .gap_1()
        .flex_shrink_0()
        .child(render_brand_icon(BrandIcon::QioQio, height_px, palette))
        .child(
            svg()
                .path("brands/qioqio-wordmark.svg")
                .w(height_px * 4.0)
                .h(height_px)
                .flex_shrink_0()
                .text_color(palette.text_primary),
        )
        .into_any_element()
}

/// Renders an authentic LobeHub SVG brand icon (or inline monochrome agent SVG) at `size_px`.
pub fn render_brand_icon(brand: BrandIcon, size_px: Pixels, palette: &DesktopPalette) -> AnyElement {
    if let Some(path) = brand.svg_path() {
        return svg()
            .path(path)
            .size(size_px)
            .flex_shrink_0()
            .text_color(brand.tint(palette))
            .into_any_element();
    }
    Icon::new(LucideIcon::Terminal)
        .size(size_px)
        .text_color(brand.tint(palette))
        .into_any_element()
}

/// Renders a compact (14–16px) Agent Runtime icon strictly by `AgentBackend`.
/// For `AgentBackend::Native`, uses the monochrome double-ring SVG
/// (`brands/qioqio-double-ring.svg`) tinted with `palette.text_primary` (crisp black on light
/// themes, crisp white on dark themes) matching OpenAI/Codex monochrome agent styling.
pub fn render_agent_runtime_icon(
    backend: AgentBackend,
    size_px: Pixels,
    palette: &DesktopPalette,
) -> AnyElement {
    render_brand_icon(BrandIcon::for_agent_backend(backend), size_px, palette)
}

/// Original left-to-right feathered fade, tinted with the conversation row background.
const AGENT_SWEEP_FADE_SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 120 24"><defs><linearGradient id="f" x1="0%" y1="0%" x2="100%" y2="0%"><stop offset="0%" stop-color="black" stop-opacity="0"/><stop offset="20%" stop-color="black" stop-opacity="0"/><stop offset="42%" stop-color="black" stop-opacity="0.86"/><stop offset="50%" stop-color="black" stop-opacity="0.90"/><stop offset="58%" stop-color="black" stop-opacity="0.86"/><stop offset="80%" stop-color="black" stop-opacity="0"/><stop offset="100%" stop-color="black" stop-opacity="0"/></linearGradient></defs><rect x="0" y="0" width="120" height="24" fill="url(#f)"/></svg>"#;

/// A bare question glyph, without the outer circle of the standard help icon.
pub(crate) const AGENT_WAITING_QUESTION_SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 12 12" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><path d="M3.4 3.8C3.6 2.4 4.6 1.7 6 1.7c1.5 0 2.6.9 2.6 2.2C8.6 6 6 6 6 7.7"/><circle cx="6" cy="10" r=".95" fill="currentColor" stroke="none"/></svg>"#;

/// Corner badges stay legible; only the waiting ripple or the error glyph moves.
pub fn render_agent_runtime_icon_with_activity(
    backend: AgentBackend,
    status: SessionStatus,
    size_px: Pixels,
    status_id: SharedString,
    reduce_motion: bool,
    surface_bg: Hsla,
    palette: &DesktopPalette,
) -> AnyElement {
    let animate_sweep = status.is_active_work() && !reduce_motion;
    let logo = render_agent_runtime_icon(backend, size_px, palette);
    if matches!(status, SessionStatus::Idle | SessionStatus::Completed) {
        return logo;
    }

    let badge = |kind: &str| {
        div()
            .id(ElementId::Name(format!("{status_id}-{kind}").into()))
            .absolute()
            .right(px(0.0))
            .bottom(px(0.0))
    };
    let effect = if animate_sweep {
        let box_w = size_px + px(2.0);
        let travel = box_w * 2.0;
        let sweep = TimedTransformation::new(Duration::from_millis(1700))
            .from(Transformation::translate(point(-travel, px(0.0))))
            .to(Transformation::translate(point(travel, px(0.0))))
            .with_translation_easing(Easing::Linear)
            .with_max_fps(30.0);
        div()
            .id(ElementId::Name(format!("{status_id}-sweep").into()))
            .absolute()
            .left(px(1.75))
            .top(px(1.75))
            .size(box_w)
            .overflow_hidden()
            .flex()
            .items_center()
            .justify_center()
            .child(
                svg()
                    .data(AGENT_SWEEP_FADE_SVG)
                    .w(box_w * 5.0)
                    .h(box_w)
                    .flex_shrink_0()
                    .text_color(surface_bg)
                    .with_timed_transformation(sweep),
            )
            .test_support()
            .into_any_element()
    } else if status.is_active_work() {
        badge("still").w(px(6.0)).h(px(2.5)).rounded_full().bg(palette.status_running).test_support().into_any_element()
    } else if status == SessionStatus::Error {
        let mark = div()
            .id(ElementId::Name(format!("{status_id}-error-mark").into()))
            .relative()
            .flex()
            .flex_col()
            .items_center()
            .gap(px(0.9))
            .child(div().w(px(1.8)).h(px(4.1)).rounded_full().bg(surface_bg))
            .child(div().size(px(1.8)).rounded_full().bg(surface_bg))
            .test_support();
        let mark = if reduce_motion {
            mark.into_any_element()
        } else {
            mark.with_animation(
                ElementId::Name(format!("{status_id}-error-nudge").into()),
                Animation::new(Duration::from_millis(2100)).with_max_fps(24.0),
                |this, phase| {
                    let nudge = (phase / 0.32).min(1.0);
                    this.top(px(-1.8 * (std::f32::consts::PI * nudge).sin().max(0.0)))
                },
            ).into_any_element()
        };
        badge("error")
            .right(px(-1.0))
            .bottom(px(-1.0))
            .size(px(12.0))
            .flex()
            .items_center()
            .justify_center()
            .rounded_full()
            .bg(palette.danger)
            .child(mark)
            .test_support()
            .into_any_element()
    } else {
        let waiting = palette.session_waiting_accent();
        let badge_size = px(12.0);
        let ripple = || {
            div()
                .id(ElementId::Name(format!("{status_id}-waiting-ripple").into()))
                .absolute()
                .rounded_full()
                .border_1()
                .test_support()
                .with_animation(
                    ElementId::Name(format!("{status_id}-waiting-motion").into()),
                    Animation::new(Duration::from_millis(5100)).with_max_fps(20.0),
                    move |this, phase| {
                        if phase >= 1.0 {
                            return this
                                .size(badge_size)
                                .right(px(0.0))
                                .bottom(px(0.0))
                                .border_color(waiting.opacity(0.0));
                        }
                        let cycle = (phase * 3.0).fract();
                        let spread = px(2.5 * cycle);
                        this.size(badge_size + spread * 2.0)
                            .right(-spread)
                            .bottom(-spread)
                            .border_color(waiting.opacity(0.38 * (1.0 - cycle)))
                    },
                )
        };
        badge("waiting")
            .right(px(-1.0))
            .bottom(px(-1.0))
            .size(badge_size)
            .flex()
            .items_center()
            .justify_center()
            .rounded_full()
            .bg(waiting)
            .children((!reduce_motion).then(ripple))
            .child(
                div()
                    .id(ElementId::Name(format!("{status_id}-waiting-question").into()))
                    .size(px(9.0))
                    .child(svg().data(AGENT_WAITING_QUESTION_SVG).size(px(9.0)).text_color(surface_bg))
                    .test_support(),
            )
            .test_support()
            .into_any_element()
    };

    div()
        .id(ElementId::Name(status_id))
        .size(size_px + px(5.5))
        .relative()
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_center()
        .child(logo)
        .child(effect)
        .test_support()
        .into_any_element()
}

/// Minimal semantic status indicator for sidebar thread rows (Plan B: zero static brand icons).
/// Returns `None` for `Idle` / `Completed` threads so resting rows stay clean text + age only.
pub fn render_sidebar_session_status_dot(
    status: SessionStatus,
    status_id: SharedString,
    reduce_motion: bool,
    surface_bg: Hsla,
    palette: &DesktopPalette,
) -> Option<AnyElement> {
    if matches!(status, SessionStatus::Idle | SessionStatus::Completed) {
        return None;
    }

    let inner: AnyElement = if status.is_active_work() {
        let dot_color = palette.status_running;
        let dot_sz = px(7.5);
        if reduce_motion {
            div()
                .id(ElementId::Name(format!("{status_id}-still").into()))
                .size(dot_sz)
                .rounded_full()
                .bg(dot_color)
                .test_support()
                .into_any_element()
        } else {
            let pulse = div()
                .id(ElementId::Name(format!("{status_id}-pulse").into()))
                .absolute()
                .rounded_full()
                .bg(dot_color)
                .test_support()
                .with_animation(
                    ElementId::Name(format!("{status_id}-pulse-anim").into()),
                    Animation::new(Duration::from_millis(1600))
                        .repeat()
                        .with_max_fps(24.0),
                    move |this, phase| {
                        let spread = px(3.2 * phase);
                        this.size(dot_sz + spread * 2.0)
                            .bg(dot_color.opacity(0.42 * (1.0 - phase)))
                    },
                );
            div()
                .relative()
                .size(px(14.0))
                .flex()
                .items_center()
                .justify_center()
                .child(pulse)
                .child(div().size(dot_sz).rounded_full().bg(dot_color))
                .into_any_element()
        }
    } else if status == SessionStatus::Error {
        let error_tint = palette
            .danger
            .opacity(if palette.is_dark { 0.22 } else { 0.14 });
        let mark = div()
            .id(ElementId::Name(format!("{status_id}-error-mark").into()))
            .relative()
            .flex()
            .flex_col()
            .items_center()
            .gap(px(0.9))
            .child(div().w(px(1.8)).h(px(4.1)).rounded_full().bg(palette.danger))
            .child(div().size(px(1.8)).rounded_full().bg(palette.danger))
            .test_support();
        let mark = if reduce_motion {
            mark.into_any_element()
        } else {
            mark.with_animation(
                ElementId::Name(format!("{status_id}-error-nudge").into()),
                Animation::new(Duration::from_millis(2100)).with_max_fps(24.0),
                |this, phase| {
                    let nudge = (phase / 0.32).min(1.0);
                    this.top(px(-1.8 * (std::f32::consts::PI * nudge).sin().max(0.0)))
                },
            )
            .into_any_element()
        };
        div()
            .id(ElementId::Name(format!("{status_id}-error").into()))
            .size(px(12.0))
            .flex()
            .items_center()
            .justify_center()
            .rounded_full()
            .bg(error_tint)
            .child(mark)
            .test_support()
            .into_any_element()
    } else {
        let waiting = palette.session_waiting_accent();
        let badge_size = px(12.0);
        let ripple = || {
            div()
                .id(ElementId::Name(format!("{status_id}-waiting-ripple").into()))
                .absolute()
                .rounded_full()
                .border_1()
                .test_support()
                .with_animation(
                    ElementId::Name(format!("{status_id}-waiting-motion").into()),
                    Animation::new(Duration::from_millis(5100)).with_max_fps(20.0),
                    move |this, phase| {
                        if phase >= 1.0 {
                            return this.size(badge_size).border_color(waiting.opacity(0.0));
                        }
                        let cycle = (phase * 3.0).fract();
                        let spread = px(2.5 * cycle);
                        this.size(badge_size + spread * 2.0)
                            .border_color(waiting.opacity(0.38 * (1.0 - cycle)))
                    },
                )
        };
        div()
            .id(ElementId::Name(format!("{status_id}-waiting").into()))
            .relative()
            .size(badge_size)
            .flex()
            .items_center()
            .justify_center()
            .rounded_full()
            .bg(waiting)
            .children((!reduce_motion).then(ripple))
            .child(
                div()
                    .id(ElementId::Name(
                        format!("{status_id}-waiting-question").into(),
                    ))
                    .size(px(9.5))
                    .child(
                        svg()
                            .data(AGENT_WAITING_QUESTION_SVG)
                            .size(px(9.5))
                            .text_color(surface_bg),
                    )
                    .test_support(),
            )
            .test_support()
            .into_any_element()
    };

    Some(
        div()
            .id(ElementId::Name(status_id))
            .w(px(14.0))
            .h(px(20.0))
            .flex_shrink_0()
            .flex()
            .items_center()
            .justify_center()
            .child(inner)
            .test_support()
            .into_any_element(),
    )
}

/// Closed folder silhouette trimmed cleanly around the bottom-right network globe badge.
const REMOTE_FOLDER_CLOSED_SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M9.6 20H4a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2h3.93a2 2 0 0 1 1.66.9l.82 1.2a2 2 0 0 0 1.66.9H20a2 2 0 0 1 2 2v2.4"/></svg>"#;

/// Open folder silhouette with tilted front flap trimmed cleanly around the bottom-right globe.
const REMOTE_FOLDER_OPEN_SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M9.4 20H4a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2h3.9a2 2 0 0 1 1.69.9l.81 1.2a2 2 0 0 0 1.67.9H18a2 2 0 0 1 2 2v1.6"/><path d="M4.2 19.5l1.9-7.6A2 2 0 0 1 8 10.2h11.3a2 2 0 0 1 1.8 1.0"/></svg>"#;

/// Compact network globe badge nestled in the bottom-right cutout of remote project folders.
const REMOTE_FOLDER_GLOBE_SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round"><circle cx="17.8" cy="17.8" r="4.6" stroke-width="1.65"/><path d="M13.3 17.8h9" stroke-width="1.35"/><ellipse cx="17.8" cy="17.8" rx="2.0" ry="4.6" stroke-width="1.35"/></svg>"#;

/// Two-tone remote project folder icon (muted folder outline + crisp teal network globe badge).
pub fn render_remote_folder_icon(
    open: bool,
    size_px: Pixels,
    palette: &DesktopPalette,
) -> AnyElement {
    let globe_color: Hsla = if palette.is_dark {
        rgb(0x2DD4BF).into()
    } else {
        rgb(0x0E9F9A).into()
    };
    let folder_svg = if open {
        REMOTE_FOLDER_OPEN_SVG
    } else {
        REMOTE_FOLDER_CLOSED_SVG
    };
    div()
        .relative()
        .size(size_px)
        .flex_shrink_0()
        .child(
            svg()
                .data(folder_svg)
                .size(size_px)
                .text_color(palette.text_muted),
        )
        .child(
            svg()
                .data(REMOTE_FOLDER_GLOBE_SVG)
                .absolute()
                .inset_0()
                .size(size_px)
                .text_color(globe_color),
        )
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_lobehub_brand_svgs_load_from_embedded_assets() {
        for (path, _) in BRAND_ASSETS {
            let loaded = QioQioAssets.load(path).expect("load asset").expect("present");
            assert!(
                loaded.starts_with(b"<svg"),
                "expected SVG payload for {path}"
            );
        }
        assert_eq!(
            BrandIcon::for_provider_or_model("claude-sonnet-4-5"),
            BrandIcon::Claude
        );
        assert_eq!(
            BrandIcon::for_provider_or_model("glm-5.3-flash"),
            BrandIcon::Zhipu
        );
        assert_eq!(
            BrandIcon::for_agent_backend(AgentBackend::AcpAntigravity),
            BrandIcon::Antigravity
        );
        assert_eq!(
            BrandIcon::for_agent_backend(AgentBackend::AcpZcode),
            BrandIcon::Zcode
        );
        assert_ne!(BrandIcon::Zcode, BrandIcon::Zhipu);
        assert_eq!(BrandIcon::Zcode.svg_path(), Some("brands/zcode.svg"));
        assert_eq!(
            BrandIcon::for_agent_backend(AgentBackend::AcpCodeBuddy),
            BrandIcon::CodeBuddy
        );
        assert_eq!(
            BrandIcon::CodeBuddy.svg_path(),
            Some("brands/codebuddy.svg")
        );
        assert_eq!(
            BrandIcon::for_agent_backend(AgentBackend::AcpPi),
            BrandIcon::Pi
        );
        assert_eq!(BrandIcon::Pi.svg_path(), Some("brands/pi.svg"));
        assert_eq!(
            BrandIcon::for_agent_backend(AgentBackend::Native),
            BrandIcon::QioQio
        );
        assert_eq!(BrandIcon::QioQio.svg_path(), Some("brands/qioqio-double-ring.svg"));
        let cream = DesktopPalette::qioqio_cream();
        let midnight = DesktopPalette::qioqio_midnight();
        assert_eq!(BrandIcon::QioQio.tint(&cream), cream.text_primary);
        assert_eq!(BrandIcon::QioQio.tint(&midnight), midnight.text_primary);
        let wordmark = QioQioAssets
            .load("brands/qioqio-wordmark.svg")
            .expect("load wordmark")
            .expect("wordmark present");
        let wordmark_str = std::str::from_utf8(&wordmark).expect("utf8 wordmark");
        assert!(wordmark_str.contains("viewBox=\"0 0 300 75\""));
        assert!(wordmark_str.contains("currentColor"));
        assert!(AGENT_SWEEP_FADE_SVG.starts_with(b"<svg"));
        assert!(
            std::str::from_utf8(AGENT_SWEEP_FADE_SVG)
                .expect("utf8 sweep svg")
                .contains("linearGradient")
        );
    }
}
