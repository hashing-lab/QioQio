//! Embedded authentic LobeHub SVG brand icons + `AssetSource` composite wrapper.
//!
//! All SVGs are compiled into the binary via `include_bytes!` so `QioQio.app` on macOS
//! and Linux binaries render crisp vector logos offline with zero external path dependencies.

use std::borrow::Cow;
use std::time::Duration;

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::Icon;
use gpui_kit::{
    AnyElement, AssetSource, Easing, Hsla, IntoElement as _, ParentElement as _, Pixels, Result,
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
        "brands/qioqio-cat-q.svg",
        include_bytes!("../../assets/icons/qioqio-agent-icon.svg"),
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
        } else if s.contains("pi") {
            Self::Pi
        } else {
            Self::QioQio
        }
    }

    #[must_use]
    pub fn svg_path(self) -> Option<&'static str> {
        match self {
            Self::QioQio => Some("brands/qioqio-cat-q.svg"),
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
            Self::Pi => None,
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
            Self::Antigravity => palette.accent,
            Self::QioQio
            | Self::OpenAi
            | Self::Kimi
            | Self::Moonshot
            | Self::OpenRouter
            | Self::Ollama
            | Self::Zcode => palette.text_primary,
            Self::Pi => palette.accent,
        }
    }
}

/// Renders the horizontal `QioQio` vector wordmark SVG tinted with `palette.text_primary`
/// (crisp ink on Cream/Light, crisp ivory/white on Midnight/Night).
pub fn render_brand_wordmark(height_px: Pixels, palette: &DesktopPalette) -> AnyElement {
    svg()
        .path("brands/qioqio-wordmark.svg")
        .w(height_px * 4.0)
        .h(height_px)
        .flex_shrink_0()
        .text_color(palette.text_primary)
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
/// For `AgentBackend::Native`, uses the monochrome Cat-Q silhouette SVG
/// (`brands/qioqio-cat-q.svg`) tinted with `palette.text_primary` (crisp black on light
/// themes, crisp white on dark themes) matching OpenAI/Codex monochrome agent styling.
pub fn render_agent_runtime_icon(
    backend: AgentBackend,
    size_px: Pixels,
    palette: &DesktopPalette,
) -> AnyElement {
    render_brand_icon(BrandIcon::for_agent_backend(backend), size_px, palette)
}

/// Wide 5:1 horizontal feathered fade veil SVG (`120×24`) for actively running sessions.
/// Outer 20% wings stay at `stop-opacity="0"` so translating across `[-2w, +2w]` guarantees
/// 100% overlap with the clipped icon box at frame 0 (never culled, strictly ordered above the
/// base icon, and 100% crisp under `App::reduce_motion()`) while sweeping a smooth left-to-right
/// fade-out and left-to-right fade-in across the Agent icon.
const AGENT_SWEEP_FADE_SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 120 24"><defs><linearGradient id="f" x1="0%" y1="0%" x2="100%" y2="0%"><stop offset="0%" stop-color="black" stop-opacity="0"/><stop offset="20%" stop-color="black" stop-opacity="0"/><stop offset="42%" stop-color="black" stop-opacity="0.86"/><stop offset="50%" stop-color="black" stop-opacity="0.90"/><stop offset="58%" stop-color="black" stop-opacity="0.86"/><stop offset="80%" stop-color="black" stop-opacity="0"/><stop offset="100%" stop-color="black" stop-opacity="0"/></linearGradient></defs><rect x="0" y="0" width="120" height="24" fill="url(#f)"/></svg>"#;

/// Calm 24x24 ring SVG for sessions waiting on user approval or input.
const AGENT_WAITING_HALO_SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none"><circle cx="12" cy="12" r="10.2" stroke="currentColor" stroke-width="1.6"/></svg>"#;

/// Fallback `>_` terminal vector SVG for `AgentBackend::AcpPi` so it participates in
/// `Svg::with_timed_transformation` identically to every other brand SVG.
const PI_TERMINAL_SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round"><polyline points="4 17 10 11 4 5"/><line x1="12" x2="20" y1="19" y2="19"/></svg>"#;

fn brand_svg_element(brand: BrandIcon, size_px: Pixels, palette: &DesktopPalette) -> gpui_kit::Svg {
    let base = if let Some(path) = brand.svg_path() {
        svg().path(path)
    } else {
        svg().data(PI_TERMINAL_SVG)
    };
    base.size(size_px)
        .flex_shrink_0()
        .text_color(brand.tint(palette))
}

/// Renders an Agent Runtime icon with zero-re-render, GPU-composited activity motion:
/// - **Running** (`Thinking | Streaming | RunningTools`): smooth directional left-to-right
///   fade-out → fade-in sweep across the upright brand icon (`1700ms`, 30 FPS cap), tinted with
///   `surface_bg` so the fade dissolves cleanly into the row background in every theme.
/// - **Waiting** (`PendingApproval | WaitingUserInput | PlanReview`): calm amber breathing ring
///   around the static brand icon (distinct from active execution).
/// - **Idle / Completed / Error**: clean static brand icon at zero animation cost.
pub fn render_agent_runtime_icon_with_activity(
    backend: AgentBackend,
    status: SessionStatus,
    size_px: Pixels,
    surface_bg: Hsla,
    palette: &DesktopPalette,
) -> AnyElement {
    let brand = BrandIcon::for_agent_backend(backend);
    match status {
        SessionStatus::Thinking | SessionStatus::Streaming | SessionStatus::RunningTools => {
            let box_w = f32::from(size_px) + 2.0;
            let travel = box_w * 2.0;
            let sweep_anim = TimedTransformation::new(Duration::from_millis(1700))
                .from(Transformation::translate(point(px(-travel), px(0.0))))
                .to(Transformation::translate(point(px(travel), px(0.0))))
                .with_translation_easing(Easing::Linear)
                .with_max_fps(30.0);

            div()
                .size(px(box_w))
                .relative()
                .overflow_hidden()
                .flex_shrink_0()
                .flex()
                .items_center()
                .justify_center()
                .child(brand_svg_element(brand, size_px, palette))
                .child(
                    div()
                        .absolute()
                        .inset_0()
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(
                            svg()
                                .data(AGENT_SWEEP_FADE_SVG)
                                .w(px(box_w * 5.0))
                                .h(px(box_w))
                                .flex_shrink_0()
                                .text_color(surface_bg)
                                .with_timed_transformation(sweep_anim),
                        ),
                )
                .into_any_element()
        }
        SessionStatus::PendingApproval
        | SessionStatus::WaitingUserInput
        | SessionStatus::PlanReview => {
            let halo_anim = TimedTransformation::new(Duration::from_millis(2200))
                .from(Transformation::alpha(0.24))
                .to(Transformation::alpha(0.68))
                .with_easing(Easing::EaseInOut)
                .alternate()
                .with_max_fps(30.0);
            let inner_sz = px((f32::from(size_px) - 2.0).max(11.5));
            let ring_sz = px((f32::from(size_px) + 5.5).max(20.0));

            div()
                .size(ring_sz)
                .relative()
                .flex_shrink_0()
                .flex()
                .items_center()
                .justify_center()
                .child(
                    div()
                        .absolute()
                        .inset_0()
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(
                            svg()
                                .data(AGENT_WAITING_HALO_SVG)
                                .size(ring_sz)
                                .text_color(palette.warning)
                                .with_timed_transformation(halo_anim),
                        ),
                )
                .child(brand_svg_element(brand, inner_sz, palette))
                .into_any_element()
        }
        SessionStatus::Idle | SessionStatus::Completed | SessionStatus::Error => {
            render_brand_icon(brand, size_px, palette)
        }
    }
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
            BrandIcon::for_agent_backend(AgentBackend::Native),
            BrandIcon::QioQio
        );
        assert_eq!(BrandIcon::QioQio.svg_path(), Some("brands/qioqio-cat-q.svg"));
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
