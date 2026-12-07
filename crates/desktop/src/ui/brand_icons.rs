//! Embedded authentic LobeHub SVG brand icons + `AssetSource` composite wrapper.
//!
//! All SVGs are compiled into the binary via `include_bytes!` so `QioQio.app` on macOS
//! and Linux binaries render crisp vector logos offline with zero external path dependencies.

use std::borrow::Cow;

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::Icon;
use gpui_kit::{
    AnyElement, AssetSource, Hsla, IntoElement as _, Pixels, Result, SharedString, Styled as _,
    rgb, svg,
};

use crate::infra::service::AgentBackend;
use crate::theme::T3Palette;

/// Composite `AssetSource` serving embedded LobeHub brand SVGs under `brands/*.svg`
/// while delegating all standard Lucide/gpui-kit assets to `gpui_kit::assets::AllAssets`.
pub struct QioQioAssets;

const BRAND_ASSETS: &[(&str, &[u8])] = &[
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
            AgentBackend::AcpZcode => Self::Zhipu,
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
            Self::Zhipu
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
            Self::Pi => None,
        }
    }

    #[must_use]
    pub fn tint(self, palette: &T3Palette) -> Hsla {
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
            | Self::Ollama => palette.text_primary,
            Self::Pi => palette.accent,
        }
    }
}

/// Renders an authentic LobeHub SVG brand icon (or the monochrome QioQio Cat-Q SVG) at `size_px`.
pub fn render_brand_icon(brand: BrandIcon, size_px: Pixels, palette: &T3Palette) -> AnyElement {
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
    palette: &T3Palette,
) -> AnyElement {
    render_brand_icon(BrandIcon::for_agent_backend(backend), size_px, palette)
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
            BrandIcon::for_agent_backend(AgentBackend::Native),
            BrandIcon::QioQio
        );
        assert_eq!(BrandIcon::QioQio.svg_path(), Some("brands/qioqio-cat-q.svg"));
        let cream = T3Palette::qioqio_cream();
        let midnight = T3Palette::qioqio_midnight();
        assert_eq!(BrandIcon::QioQio.tint(&cream), cream.text_primary);
        assert_eq!(BrandIcon::QioQio.tint(&midnight), midnight.text_primary);
    }
}
