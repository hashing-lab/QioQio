//! Lightweight native GPUI design preview for QioQio M4.0 Design Review.
//!
//! Renders BOTH `QioQio Midnight` (default dark) and `QioQio Cream` (light) directly on
//! `gpui-kit 0.11.0`'s native `Theme` + components (`TitleBar`, `GroupBox`, `Alert`, `Tag`,
//! `Button`, `Switch`, `Icon`) without modifying production `crates/desktop/src/` views.
//!
//! Usage:
//!   cargo run -p qioqio-desktop --example m4_theme_preview
//!   QIOQIO_PREVIEW_THEME=cream QIOQIO_PREVIEW_PAGE=workspace cargo run -p qioqio-desktop --example m4_theme_preview
//!   QIOQIO_PREVIEW_THEME=midnight QIOQIO_PREVIEW_PAGE=resources cargo run -p qioqio-desktop --example m4_theme_preview
//!   QIOQIO_PREVIEW_THEME=cream QIOQIO_PREVIEW_PAGE=settings QIOQIO_PREVIEW_APPROVALS=1 cargo run -p qioqio-desktop --example m4_theme_preview

use std::path::PathBuf;

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::alert::Alert;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::group_box::{GroupBox, GroupBoxVariants as _};
use gpui_kit::component::switch::Switch;
use gpui_kit::component::tag::Tag;
use gpui_kit::component::{ActiveTheme as _, Icon, Sizable as _, Theme, ThemeMode, TitleBar, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    App, AppContext as _, Bounds, Context, ElementId, Hsla, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, StatefulInteractiveElement as _, Styled as _, TaskExt as _, Window,
    WindowBackgroundAppearance, WindowBounds, WindowDecorations, WindowOptions, div, img, px, rgb,
    rgba, size,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum QioThemeKind {
    Midnight,
    Cream,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PrimaryMode {
    Workspace,
    Resources,
    Integrations,
    Settings,
}

impl PrimaryMode {
    const ALL: [Self; 4] = [
        Self::Workspace,
        Self::Resources,
        Self::Integrations,
        Self::Settings,
    ];

    fn icon(self) -> LucideIcon {
        match self {
            Self::Workspace => LucideIcon::SquareTerminal,
            Self::Resources => LucideIcon::Cpu,
            Self::Integrations => LucideIcon::Blocks,
            Self::Settings => LucideIcon::Settings,
        }
    }
}

/// Minimal product-only token extension complementing `gpui-kit 0.11.0`'s native `ThemeColor`.
#[derive(Clone, Copy, Debug)]
struct QioBrandExt {
    code_bg: Hsla,
    subtle_border: Hsla,
    secondary_text: Hsla,
    accent_soft: Hsla,
    brand_peach: Hsla,
    brand_mocha: Hsla,
    thinking: Hsla,
    success_soft: Hsla,
    warning_soft: Hsla,
    elevated: Hsla,
}

impl QioBrandExt {
    fn for_theme(kind: QioThemeKind) -> Self {
        match kind {
            QioThemeKind::Midnight => Self {
                code_bg: rgb(0x111419).into(),
                subtle_border: rgb(0x2B3037).into(),
                secondary_text: rgb(0xBFC1C6).into(),
                accent_soft: rgb(0x263748).into(),
                brand_peach: rgb(0xEAB0A3).into(),
                brand_mocha: rgb(0xB39583).into(),
                thinking: rgb(0xC084FC).into(),
                success_soft: rgba(0x4ADE8020).into(),
                warning_soft: rgba(0xFBBF2422).into(),
                elevated: rgb(0x292E36).into(),
            },
            QioThemeKind::Cream => Self {
                code_bg: rgb(0xF0EBE4).into(),
                subtle_border: rgb(0xE9E2D9).into(),
                secondary_text: rgb(0x545B65).into(),
                accent_soft: rgb(0xE3EDF5).into(),
                brand_peach: rgb(0xF1B1A4).into(),
                brand_mocha: rgb(0x805D50).into(),
                thinking: rgb(0x7E22CE).into(),
                success_soft: rgba(0x15803D1A).into(),
                warning_soft: rgba(0xB453091A).into(),
                elevated: rgb(0xFFFFFF).into(),
            },
        }
    }
}

/// Applies QioQio Midnight or QioQio Cream directly onto `gpui-kit 0.11.0`'s built-in `Theme`.
fn apply_qioqio_theme(kind: QioThemeKind, cx: &mut App) {
    match kind {
        QioThemeKind::Midnight => {
            Theme::change(ThemeMode::Dark, None, cx);
            Theme::update(cx, |theme| {
                theme.radius = px(8.0);
                theme.window_radius = px(12.0);
                theme.colors.background = rgb(0x15181D).into();
                theme.colors.sidebar = rgb(0x191C21).into();
                theme.colors.sidebar_border = rgb(0x2B3037).into();
                theme.colors.sidebar_foreground = rgb(0xF3ECE3).into();
                theme.colors.sidebar_accent = rgb(0x252A31).into();
                theme.colors.sidebar_accent_foreground = rgb(0xF3ECE3).into();
                theme.colors.title_bar = rgb(0x191C21).into();
                theme.colors.title_bar_border = rgb(0x2B3037).into();
                theme.colors.group_box = rgb(0x20242B).into();
                theme.colors.group_box_foreground = rgb(0xF3ECE3).into();
                theme.colors.secondary = rgb(0x20242B).into();
                theme.colors.secondary_hover = rgb(0x252A31).into();
                theme.colors.secondary_foreground = rgb(0xF3ECE3).into();
                theme.colors.popover = rgb(0x292E36).into();
                theme.colors.popover_foreground = rgb(0xF3ECE3).into();
                theme.colors.muted = rgb(0x20242B).into();
                theme.colors.muted_foreground = rgb(0x969BA3).into();
                theme.colors.foreground = rgb(0xF3ECE3).into();
                theme.colors.border = rgb(0x3D424B).into();
                theme.colors.window_border = rgb(0x3D424B).into();
                theme.colors.input = rgb(0x3D424B).into();
                theme.colors.accent = rgb(0x252A31).into();
                theme.colors.accent_foreground = rgb(0xF3ECE3).into();
                theme.colors.primary = rgb(0x78B4E5).into();
                theme.colors.primary_hover = rgb(0x8FC2EC).into();
                theme.colors.primary_active = rgb(0x63A4DA).into();
                theme.colors.primary_foreground = rgb(0x141A20).into();
                theme.colors.button_primary = rgb(0x78B4E5).into();
                theme.colors.button_primary_hover = rgb(0x8FC2EC).into();
                theme.colors.button_primary_active = rgb(0x63A4DA).into();
                theme.colors.button_primary_foreground = rgb(0x141A20).into();
                theme.colors.ring = rgb(0x78B4E5).into();
                theme.colors.success = rgb(0x4ADE80).into();
                theme.colors.warning = rgb(0xFBBF24).into();
                theme.colors.danger = rgb(0xDC2626).into();
                theme.colors.danger_foreground = rgb(0xFFFFFF).into();
                theme.colors.button_danger = rgb(0xDC2626).into();
                theme.colors.button_danger_hover = rgb(0xEF4444).into();
                theme.colors.button_danger_active = rgb(0xB91C1C).into();
                theme.colors.button_danger_foreground = rgb(0xFFFFFF).into();
                theme.colors.info = rgb(0x78B4E5).into();
            });
        }
        QioThemeKind::Cream => {
            Theme::change(ThemeMode::Light, None, cx);
            Theme::update(cx, |theme| {
                theme.radius = px(8.0);
                theme.window_radius = px(12.0);
                theme.colors.background = rgb(0xFAF7F2).into();
                theme.colors.sidebar = rgb(0xF1ECE5).into();
                theme.colors.sidebar_border = rgb(0xE9E2D9).into();
                theme.colors.sidebar_foreground = rgb(0x22252C).into();
                theme.colors.sidebar_accent = rgb(0xEAE5DD).into();
                theme.colors.sidebar_accent_foreground = rgb(0x22252C).into();
                theme.colors.title_bar = rgb(0xF1ECE5).into();
                theme.colors.title_bar_border = rgb(0xE9E2D9).into();
                theme.colors.group_box = rgb(0xFFFCF8).into();
                theme.colors.group_box_foreground = rgb(0x22252C).into();
                theme.colors.secondary = rgb(0xFFFCF8).into();
                theme.colors.secondary_hover = rgb(0xEAE5DD).into();
                theme.colors.secondary_foreground = rgb(0x22252C).into();
                theme.colors.popover = rgb(0xFFFFFF).into();
                theme.colors.popover_foreground = rgb(0x22252C).into();
                theme.colors.muted = rgb(0xF1ECE5).into();
                theme.colors.muted_foreground = rgb(0x62666C).into();
                theme.colors.foreground = rgb(0x22252C).into();
                theme.colors.border = rgb(0xDCD3C9).into();
                theme.colors.window_border = rgb(0xDCD3C9).into();
                theme.colors.input = rgb(0xDCD3C9).into();
                theme.colors.accent = rgb(0xEAE5DD).into();
                theme.colors.accent_foreground = rgb(0x22252C).into();
                theme.colors.primary = rgb(0x326DA0).into();
                theme.colors.primary_hover = rgb(0x295D8B).into();
                theme.colors.primary_active = rgb(0x214D74).into();
                theme.colors.primary_foreground = rgb(0xFFFFFF).into();
                theme.colors.button_primary = rgb(0x326DA0).into();
                theme.colors.button_primary_hover = rgb(0x295D8B).into();
                theme.colors.button_primary_active = rgb(0x214D74).into();
                theme.colors.button_primary_foreground = rgb(0xFFFFFF).into();
                theme.colors.ring = rgb(0x326DA0).into();
                theme.colors.success = rgb(0x15803D).into();
                theme.colors.warning = rgb(0xB45309).into();
                theme.colors.danger = rgb(0xDC2626).into();
                theme.colors.danger_foreground = rgb(0xFFFFFF).into();
                theme.colors.button_danger = rgb(0xDC2626).into();
                theme.colors.button_danger_hover = rgb(0xB91C1C).into();
                theme.colors.button_danger_active = rgb(0x991B1B).into();
                theme.colors.button_danger_foreground = rgb(0xFFFFFF).into();
                theme.colors.info = rgb(0x326DA0).into();
            });
        }
    }
}

struct M4PreviewApp {
    theme_kind: QioThemeKind,
    mode: PrimaryMode,
    approvals_drawer_open: bool,
    show_anomaly_banner: bool,
    logo_path: PathBuf,
}

impl M4PreviewApp {
    fn new(
        theme_kind: QioThemeKind,
        mode: PrimaryMode,
        approvals_drawer_open: bool,
        show_anomaly_banner: bool,
    ) -> Self {
        let logo_path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../gateway/app/src-tauri/icons/icon.png");
        Self {
            theme_kind,
            mode,
            approvals_drawer_open,
            show_anomaly_banner,
            logo_path,
        }
    }

    fn breadcrumb_text(&self) -> &'static str {
        match self.mode {
            PrimaryMode::Workspace => "Workspace  /  qioqio-harness  /  统一 GPUI 主题与长文本换行修复",
            PrimaryMode::Resources => "Resources  /  Providers, Models & Routing",
            PrimaryMode::Integrations => "Integrations  /  External Agents, Browser & Endpoints",
            PrimaryMode::Settings => "Settings  /  Appearance, Security & System Service",
        }
    }

    fn render_health_triplet(&self, ext: QioBrandExt, cx: &Context<Self>) -> impl IntoElement {
        let t = cx.theme();
        // Demonstrates 7-state honesty: Gateway = Healthy (green), Proxy = NotEnabled (hollow dim dot, NOT fault!), Upstream = Degraded (amber)
        let dot = |color: Hsla, hollow: bool| {
            let base = div().w(px(7.0)).h(px(7.0)).rounded_full();
            if hollow {
                base.border_1().border_color(color)
            } else {
                base.bg(color)
            }
        };

        h_flex()
            .id("hdr-health-triplet")
            .px_2p5()
            .h(px(28.0))
            .gap_2p5()
            .items_center()
            .rounded_full()
            .bg(t.group_box)
            .border_1()
            .border_color(ext.subtle_border)
            .child(
                h_flex()
                    .gap_1()
                    .items_center()
                    .child(dot(t.success, false))
                    .child(div().text_size(px(11.0)).text_color(ext.secondary_text).child("GW")),
            )
            .child(
                h_flex()
                    .gap_1()
                    .items_center()
                    .child(dot(t.muted_foreground, true))
                    .child(div().text_size(px(11.0)).text_color(t.muted_foreground).child("Proxy: Off")),
            )
            .child(
                h_flex()
                    .gap_1()
                    .items_center()
                    .child(dot(t.warning, false))
                    .child(div().text_size(px(11.0)).text_color(t.warning).child("Upstream")),
            )
    }

    fn render_workspace(&self, ext: QioBrandExt, cx: &Context<Self>) -> impl IntoElement {
        let t = cx.theme();

        h_flex()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .items_stretch()
            // Context Sidebar (Workspace-scoped: Live qioqiod sessions + Threads + Future AI Chat / Super Goal reserved)
            .child(
                v_flex()
                    .w(px(264.0))
                    .flex_shrink_0()
                    .h_full()
                    .p_3()
                    .gap_3()
                    .bg(t.sidebar)
                    .border_r_1()
                    .border_color(t.sidebar_border)
                    .child(
                        h_flex()
                            .justify_between()
                            .items_center()
                            .child(
                                div()
                                    .text_size(px(11.0))
                                    .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                    .text_color(t.muted_foreground)
                                    .child("LIVE QIOQIOD SESSIONS"),
                            )
                            .child(
                                Tag::custom(ext.success_soft, t.success, t.success)
                                    .rounded_full()
                                    .child("2 live"),
                            ),
                    )
                    .child(
                        v_flex()
                            .gap_1p5()
                            .child(self.session_row(
                                "sess-m4-ui-01",
                                "统一 GPUI 主题与长文本换行修复",
                                "Streaming · qioqio-harness",
                                true,
                                ext,
                                cx,
                            ))
                            .child(self.session_row(
                                "sess-acp-haiku",
                                "ACP 委派自愈闭环复测",
                                "Pending HITL · worktree",
                                false,
                                ext,
                                cx,
                            )),
                    )
                    .child(
                        div()
                            .h(px(1.0))
                            .w_full()
                            .bg(ext.subtle_border),
                    )
                    .child(
                        div()
                            .text_size(px(11.0))
                            .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                            .text_color(t.muted_foreground)
                            .child("RECENT THREADS"),
                    )
                    .child(
                        v_flex()
                            .gap_1()
                            .child(self.session_row(
                                "t-3",
                                "Gateway 凭据读穿透迁移验证",
                                "Completed · 12m ago",
                                false,
                                ext,
                                cx,
                            ))
                            .child(self.session_row(
                                "t-4",
                                "多端点 Failover 本地 SSE 回归",
                                "Completed · 1h ago",
                                false,
                                ext,
                                cx,
                            )),
                    )
                    .child(div().flex_1())
                    .child(
                        v_flex()
                            .p_2()
                            .rounded_md()
                            .bg(t.group_box)
                            .border_1()
                            .border_color(ext.subtle_border)
                            .gap_1()
                            .child(
                                h_flex()
                                    .items_center()
                                    .gap_1p5()
                                    .child(div().w(px(6.0)).h(px(6.0)).rounded_full().bg(ext.brand_mocha))
                                    .child(
                                        div()
                                            .text_size(px(10.5))
                                            .font_weight(gpui_kit::FontWeight::MEDIUM)
                                            .text_color(ext.secondary_text)
                                            .child("AI Workspace · v0.8"),
                                    ),
                            )
                            .child(
                                div()
                                    .text_size(px(10.5))
                                    .text_color(t.muted_foreground)
                                    .child("预留扩展位：AI Chat / Super Goal"),
                            ),
                    ),
            )
            // Primary Chat + WorkLog + Inline Approval + Composer Canvas
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .bg(t.background)
                    .child(
                        v_flex()
                            .id("ws-timeline-scroll")
                            .flex_1()
                            .min_h_0()
                            .overflow_y_scroll()
                            .px_6()
                            .py_4()
                            .gap_4()
                            // User Bubble (Chinese + English long text wrapping cleanly!)
                            .child(
                                h_flex()
                                    .justify_end()
                                    .child(
                                        v_flex()
                                            .max_w(px(660.0))
                                            .p_3()
                                            .rounded_lg()
                                            .bg(t.group_box)
                                            .border_1()
                                            .border_color(t.border)
                                            .gap_1p5()
                                            .child(
                                                h_flex()
                                                    .gap_1p5()
                                                    .child(
                                                        Tag::custom(ext.accent_soft, t.primary, t.primary)
                                                            .rounded_full()
                                                            .child("@crates/desktop/src/theme/"),
                                                    )
                                                    .child(
                                                        Tag::secondary()
                                                            .rounded_full()
                                                            .child("M4.0 Preview"),
                                                    ),
                                            )
                                            .child(
                                                div()
                                                    .text_size(px(13.0))
                                                    .text_color(t.foreground)
                                                    .child("请把 QioQio 桌面端切换为 Warm Native Tech 品牌主题（QioQio Midnight 与 QioQio Cream），复用 gpui-kit 0.11.0 已有 Theme 与组件体系，并修复长中文段落与行内代码在窄容器下右缘裁切的问题。"),
                                            ),
                                    ),
                            )
                            // Thinking + Tool Call WorkLog + Wrapped Assistant Response
                            .child(
                                v_flex()
                                    .w_full()
                                    .min_w_0()
                                    .gap_2p5()
                                    // Thinking line (independent purple semantic)
                                    .child(
                                        h_flex()
                                            .items_center()
                                            .gap_2()
                                            .child(div().w(px(7.0)).h(px(7.0)).rounded_full().bg(ext.thinking))
                                            .child(
                                                div()
                                                    .text_size(px(12.0))
                                                    .font_weight(gpui_kit::FontWeight::MEDIUM)
                                                    .text_color(ext.thinking)
                                                    .child("Thought for 3.2s · 检查 gpui-kit 0.11.0 ThemeColor 与中文折行边界"),
                                            ),
                                    )
                                    // WorkLog GroupBox (native gpui-kit GroupBox!)
                                    .child(
                                        GroupBox::new()
                                            .outline()
                                            .title("WorkLog · 3 steps · 412ms")
                                            .child(
                                                v_flex()
                                                    .gap_1p5()
                                                    .child(self.tool_step_row("Read", "crates/desktop/src/theme/palette.rs", "18ms", t.success, ext, cx))
                                                    .child(self.tool_step_row("Edit", "crates/desktop/src/ui/messages_timeline.rs (+24 -9)", "64ms", t.success, ext, cx))
                                                    .child(self.tool_step_row("Bash", "cargo test -p qioqio-desktop --offline (15/15 passed)", "330ms", t.success, ext, cx)),
                                            ),
                                    )
                                    // Assistant prose (long Chinese + English, zero clipping!)
                                    .child(
                                        v_flex()
                                            .w_full()
                                            .min_w_0()
                                            .gap_2()
                                            .child(
                                                div()
                                                    .w_full()
                                                    .min_w_0()
                                                    .text_size(px(13.5))
                                                    .text_color(t.foreground)
                                                    .child("已完成主题映射与文本折行验证：QioQio Midnight 与 QioQio Cream 直接写入 gpui-kit 0.11.0 原生 ThemeColor，仅保留 10 项产品扩展 Token（含代码底色、独立 Thinking/Streaming 状态色以及克制使用的品牌摩卡棕与蜜桃粉点缀）。长中文与英文字段在 min_w_0 容器内自然换行，不会再在右边缘发生字符裁切。"),
                                            )
                                            // Code block surface
                                            .child(
                                                v_flex()
                                                    .w_full()
                                                    .p_3()
                                                    .rounded_md()
                                                    .bg(ext.code_bg)
                                                    .border_1()
                                                    .border_color(ext.subtle_border)
                                                    .gap_1()
                                                    .child(
                                                        h_flex()
                                                            .justify_between()
                                                            .child(div().text_size(px(10.5)).text_color(t.muted_foreground).child("rust · theme/qioqio_theme.rs"))
                                                            .child(div().text_size(px(10.5)).text_color(t.primary).child("Copy")),
                                                    )
                                                    .child(
                                                        div()
                                                            .text_size(px(12.0))
                                                            .text_color(ext.secondary_text)
                                                            .child("Theme::update(cx, |theme| { theme.colors.primary = qio_blue; theme.colors.background = canvas; });"),
                                                    ),
                                            ),
                                    )
                                    // Inline Harness Tool HITL Approval Card (in-session!)
                                    .child(self.render_harness_approval_card(ext, cx)),
                            ),
                    )
                    // Bottom Composer
                    .child(
                        v_flex()
                            .px_6()
                            .pb_4()
                            .pt_2()
                            .child(
                                v_flex()
                                    .p_3()
                                    .gap_2p5()
                                    .rounded_lg()
                                    .bg(t.group_box)
                                    .border_1()
                                    .border_color(t.border)
                                    .child(
                                        div()
                                            .text_size(px(13.0))
                                            .text_color(t.muted_foreground)
                                            .child("Ask anything… 支持中文长输入 · @ file · $ skill · / command"),
                                    )
                                    .child(
                                        h_flex()
                                            .justify_between()
                                            .items_center()
                                            .child(
                                                h_flex()
                                                    .gap_2()
                                                    .items_center()
                                                    .child(Tag::secondary().rounded_full().child("Worktree · main"))
                                                    .child(Tag::custom(ext.accent_soft, t.primary, t.primary).rounded_full().child("Streaming · glm-5.3-flash")),
                                            )
                                            .child(
                                                h_flex()
                                                    .gap_1p5()
                                                    .items_center()
                                                    .child(Button::new("pv-cancel").outline().xsmall().label("Stop"))
                                                    .child(Button::new("pv-send").primary().xsmall().label("Send ↵")),
                                            ),
                                    ),
                            ),
                    ),
            )
    }

    fn render_resources(&self, ext: QioBrandExt, cx: &Context<Self>) -> impl IntoElement {
        let t = cx.theme();
        h_flex()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .items_stretch()
            // Resources Sub-nav
            .child(
                v_flex()
                    .w(px(240.0))
                    .flex_shrink_0()
                    .h_full()
                    .p_3()
                    .gap_1p5()
                    .bg(t.sidebar)
                    .border_r_1()
                    .border_color(t.sidebar_border)
                    .child(
                        div()
                            .text_size(px(11.0))
                            .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                            .text_color(t.muted_foreground)
                            .child("RESOURCES"),
                    )
                    .child(self.subnav_item("Providers & Accounts", "5 configured", true, ext, cx))
                    .child(self.subnav_item("Models & Routing", "4 active rules", false, ext, cx))
                    .child(self.subnav_item("Usage & Cost", "24h · 18.4k tok", false, ext, cx)),
            )
            // Main Resources Content
            .child(
                v_flex()
                    .id("res-scroll")
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .overflow_y_scroll()
                    .p_6()
                    .gap_4()
                    .bg(t.background)
                    .child(
                        h_flex()
                            .justify_between()
                            .items_center()
                            .child(
                                v_flex()
                                    .gap_0p5()
                                    .child(
                                        div()
                                            .text_size(px(16.0))
                                            .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                            .text_color(t.foreground)
                                            .child("Providers, Accounts & Model Supply"),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(12.0))
                                            .text_color(t.muted_foreground)
                                            .child("单一凭据权威：Gateway providers.json + OS Keychain（严禁回显明文密钥）"),
                                    ),
                            )
                            .child(
                                h_flex()
                                    .gap_2()
                                    .child(Button::new("res-test-all").outline().small().label("Test Health"))
                                    .child(Button::new("res-add").primary().small().label("+ Add Provider")),
                            ),
                    )
                    // Providers GroupBox
                    .child(
                        GroupBox::new()
                            .outline()
                            .title("Configured Providers (5)")
                            .child(
                                v_flex()
                                    .gap_2()
                                    .child(self.provider_row(
                                        "anthropic",
                                        "https://open.bigmodel.cn/api/anthropic",
                                        "anthropic · glm-5.3-flash",
                                        "Keychain",
                                        "Healthy · 142ms",
                                        t.success,
                                        ext,
                                        cx,
                                    ))
                                    .child(self.provider_row(
                                        "openai",
                                        "https://api.openai.com/v1",
                                        "openai-chat · gpt-6-luna",
                                        "Keychain",
                                        "Degraded · 429",
                                        t.warning,
                                        ext,
                                        cx,
                                    ))
                                    .child(self.provider_row(
                                        "llama-server",
                                        "http://192.168.1.92:8081/v1/",
                                        "openai-compat · Qwen3-8B (LAN)",
                                        "Local",
                                        "Healthy · 18ms",
                                        t.success,
                                        ext,
                                        cx,
                                    )),
                            ),
                    )
                    // Routing + Honest Usage side-by-side
                    .child(
                        h_flex()
                            .gap_4()
                            .items_start()
                            .child(
                                div().flex_1().min_w_0().child(
                                    GroupBox::new()
                                        .outline()
                                        .title("Model Routing Rules (Saved → Verified)")
                                        .child(
                                            v_flex()
                                                .gap_2()
                                                .child(self.rule_row("Claude Code → glm-5.3-flash", "Verified 17:56 · 14 hits", true, ext, cx))
                                                .child(self.rule_row("Opus fallback → anthropic/haiku", "Saved · awaiting next request", true, ext, cx))
                                                .child(self.rule_row("Default (Keep Original)", "Fixed tail rule · 21 hits", true, ext, cx)),
                                        ),
                                ),
                            )
                            .child(
                                div().flex_1().min_w_0().child(
                                    GroupBox::new()
                                        .outline()
                                        .title("24h Usage & Honest Cost Coverage")
                                        .child(
                                            v_flex()
                                                .gap_2()
                                                .child(
                                                    h_flex()
                                                        .justify_between()
                                                        .child(div().text_size(px(12.5)).text_color(t.foreground).child("glm-5.3-flash · 14 reqs"))
                                                        .child(Tag::secondary().rounded_full().child("unpriced")),
                                                )
                                                .child(
                                                    div()
                                                        .text_size(px(11.5))
                                                        .text_color(t.muted_foreground)
                                                        .child("14,820 input / 3,640 output tokens · 未知费率如实标为 unpriced，绝不伪造 $0.00"),
                                                ),
                                        ),
                                ),
                            ),
                    ),
            )
    }

    fn render_settings(&self, ext: QioBrandExt, cx: &Context<Self>) -> impl IntoElement {
        let t = cx.theme();
        h_flex()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .items_stretch()
            .child(
                v_flex()
                    .w(px(240.0))
                    .flex_shrink_0()
                    .h_full()
                    .p_3()
                    .gap_1p5()
                    .bg(t.sidebar)
                    .border_r_1()
                    .border_color(t.sidebar_border)
                    .child(
                        div()
                            .text_size(px(11.0))
                            .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                            .text_color(t.muted_foreground)
                            .child("SETTINGS"),
                    )
                    .child(self.subnav_item("General & Appearance", "Midnight / Cream", true, ext, cx))
                    .child(self.subnav_item("Security & Approvals", "2 pending · history", false, ext, cx))
                    .child(self.subnav_item("System Service", "qioqiod unified", false, ext, cx))
                    .child(self.subnav_item("Network & Diagnostics", "Proxy: Not Enabled", false, ext, cx)),
            )
            .child(
                v_flex()
                    .id("set-scroll")
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .overflow_y_scroll()
                    .p_6()
                    .gap_4()
                    .bg(t.background)
                    .child(
                        GroupBox::new()
                            .outline()
                            .title("Appearance · QioQio Signature Themes")
                            .child(
                                h_flex()
                                    .gap_3()
                                    .child(self.theme_card(
                                        "QioQio Midnight",
                                        "深墨炭灰 · 暖象牙文字 · 猫眼蓝主交互",
                                        rgb(0x15181D).into(),
                                        rgb(0x78B4E5).into(),
                                        self.theme_kind == QioThemeKind::Midnight,
                                        ext,
                                        cx,
                                    ))
                                    .child(self.theme_card(
                                        "QioQio Cream",
                                        "奶油白纸感 · 柔和墨黑 · 克制品牌暖调",
                                        rgb(0xFAF7F2).into(),
                                        rgb(0x326DA0).into(),
                                        self.theme_kind == QioThemeKind::Cream,
                                        ext,
                                        cx,
                                    )),
                            ),
                    )
                    .child(
                        GroupBox::new()
                            .outline()
                            .title("System Service & Optional Network Takeover (7-State Health)")
                            .child(
                                v_flex()
                                    .gap_2p5()
                                    .child(
                                        h_flex()
                                            .justify_between()
                                            .items_center()
                                            .child(
                                                v_flex()
                                                    .gap_0p5()
                                                    .child(div().text_size(px(13.0)).text_color(t.foreground).child("qioqiod Unified Service"))
                                                    .child(div().text_size(px(11.5)).text_color(t.muted_foreground).child("Healthy · Control :18082 · Harness IPC ready · Close window hides to tray")),
                                            )
                                            .child(Tag::custom(ext.success_soft, t.success, t.success).rounded_full().child("Healthy")),
                                    )
                                    .child(
                                        h_flex()
                                            .justify_between()
                                            .items_center()
                                            .child(
                                                v_flex()
                                                    .gap_0p5()
                                                    .child(div().text_size(px(13.0)).text_color(t.foreground).child("Optional System Proxy Takeover"))
                                                    .child(div().text_size(px(11.5)).text_color(t.muted_foreground).child("Not Enabled（可选能力未开启，不属于系统故障；支持快照对比与一键恢复）")),
                                            )
                                            .child(Switch::new("set-sys-proxy").checked(false).label("Not Enabled")),
                                    ),
                            ),
                    ),
            )
    }

    fn render_approvals_drawer(&self, ext: QioBrandExt, cx: &Context<Self>) -> impl IntoElement {
        let t = cx.theme();
        v_flex()
            .w(px(370.0))
            .flex_shrink_0()
            .h_full()
            .p_4()
            .gap_3()
            .bg(ext.elevated)
            .border_l_1()
            .border_color(t.border)
            .child(
                h_flex()
                    .justify_between()
                    .items_center()
                    .child(
                        div()
                            .text_size(px(14.0))
                            .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                            .text_color(t.foreground)
                            .child("Pending Approvals (2)"),
                    )
                    .child(
                        Tag::secondary().rounded_full().child("Unified Queue"),
                    ),
            )
            .child(
                div()
                    .text_size(px(11.5))
                    .text_color(t.muted_foreground)
                    .child("统一展示入口，严格保留 Harness 与 Gateway 各自的授权范围、有效期与失败关闭语义。"),
            )
            // Card 1: Harness Tool HITL
            .child(self.render_harness_approval_card(ext, cx))
            // Card 2: Gateway Capability Ask (distinct origin badge, TTL & decisions!)
            .child(
                v_flex()
                    .p_3()
                    .gap_2()
                    .rounded_lg()
                    .bg(t.group_box)
                    .border_1()
                    .border_color(t.warning)
                    .child(
                        h_flex()
                            .justify_between()
                            .items_center()
                            .child(
                                Tag::custom(ext.warning_soft, ext.brand_mocha, ext.brand_mocha)
                                    .rounded_full()
                                    .child("Gateway · Capability"),
                            )
                            .child(div().text_size(px(10.5)).text_color(t.warning).child("Expires in 42s · Fail-Closed")),
                    )
                    .child(
                        div()
                            .text_size(px(13.0))
                            .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                            .text_color(t.foreground)
                            .child("browser_ext · read_workspace_file"),
                    )
                    .child(
                        div()
                            .text_size(px(11.5))
                            .text_color(ext.secondary_text)
                            .child("Source: ext:claude.ai:tab-4 · rev #7 · Scope: 只读访问工作区 README.md"),
                    )
                    .child(
                        h_flex()
                            .gap_1p5()
                            .child(Button::new("gw-allow-1").primary().xsmall().label("Allow Once"))
                            .child(Button::new("gw-allow-s").outline().xsmall().label("Allow Session"))
                            .child(Button::new("gw-deny").danger().xsmall().label("Deny")),
                    ),
            )
            .child(div().flex_1())
            .child(
                h_flex()
                    .justify_between()
                    .items_center()
                    .pt_2()
                    .border_t_1()
                    .border_color(ext.subtle_border)
                    .child(div().text_size(px(11.5)).text_color(t.muted_foreground).child("完整审批审计记录"))
                    .child(div().text_size(px(11.5)).text_color(t.primary).child("View History →")),
            )
    }

    fn render_harness_approval_card(&self, ext: QioBrandExt, cx: &Context<Self>) -> impl IntoElement {
        let t = cx.theme();
        v_flex()
            .p_3()
            .gap_2()
            .rounded_lg()
            .bg(t.group_box)
            .border_1()
            .border_color(t.warning)
            .child(
                h_flex()
                    .justify_between()
                    .items_center()
                    .child(
                        Tag::custom(ext.accent_soft, t.primary, t.primary)
                            .rounded_full()
                            .child("Harness · Tool HITL"),
                    )
                    .child(div().text_size(px(10.5)).text_color(t.warning).child("Blocks current turn")),
            )
            .child(
                div()
                    .text_size(px(13.0))
                    .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                    .text_color(t.foreground)
                    .child("bash_pty · git push origin feat/v08-m4"),
            )
            .child(
                div()
                    .text_size(px(11.5))
                    .text_color(ext.secondary_text)
                    .child("Session: sess-acp-haiku · Reason: 外部远端写入操作需用户明确授权"),
            )
            .child(
                h_flex()
                    .gap_1p5()
                    .child(Button::new("h-allow-once").primary().xsmall().label("Allow Once"))
                    .child(Button::new("h-deny").danger().xsmall().label("Deny")),
            )
    }

    fn session_row(
        &self,
        id: &str,
        title: &str,
        meta: &str,
        active: bool,
        ext: QioBrandExt,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let t = cx.theme();
        v_flex()
            .id(ElementId::Name(format!("row-{id}").into()))
            .p_2()
            .gap_0p5()
            .rounded_md()
            .bg(if active { t.accent } else { gpui_kit::transparent_black() })
            .border_1()
            .border_color(if active { t.border } else { gpui_kit::transparent_black() })
            .child(
                div()
                    .text_size(px(12.0))
                    .font_weight(if active {
                        gpui_kit::FontWeight::MEDIUM
                    } else {
                        gpui_kit::FontWeight::NORMAL
                    })
                    .text_color(t.foreground)
                    .truncate()
                    .child(title.to_owned()),
            )
            .child(
                div()
                    .text_size(px(10.5))
                    .text_color(if active { t.primary } else { ext.secondary_text })
                    .truncate()
                    .child(meta.to_owned()),
            )
    }

    fn tool_step_row(
        &self,
        kind: &str,
        detail: &str,
        ms: &str,
        status_color: Hsla,
        ext: QioBrandExt,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let t = cx.theme();
        h_flex()
            .justify_between()
            .items_center()
            .gap_2()
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .min_w_0()
                    .child(div().w(px(6.0)).h(px(6.0)).rounded_full().bg(status_color))
                    .child(
                        div()
                            .text_size(px(11.5))
                            .font_weight(gpui_kit::FontWeight::MEDIUM)
                            .text_color(t.foreground)
                            .child(kind.to_owned()),
                    )
                    .child(
                        div()
                            .text_size(px(11.5))
                            .text_color(ext.secondary_text)
                            .truncate()
                            .child(detail.to_owned()),
                    ),
            )
            .child(div().text_size(px(11.0)).text_color(t.muted_foreground).child(ms.to_owned()))
    }

    fn subnav_item(
        &self,
        label: &str,
        meta: &str,
        active: bool,
        ext: QioBrandExt,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let t = cx.theme();
        v_flex()
            .px_2p5()
            .py_2()
            .rounded_md()
            .bg(if active { t.accent } else { gpui_kit::transparent_black() })
            .child(
                div()
                    .text_size(px(12.5))
                    .font_weight(if active {
                        gpui_kit::FontWeight::MEDIUM
                    } else {
                        gpui_kit::FontWeight::NORMAL
                    })
                    .text_color(t.foreground)
                    .child(label.to_owned()),
            )
            .child(
                div()
                    .text_size(px(10.5))
                    .text_color(if active { t.primary } else { ext.secondary_text })
                    .child(meta.to_owned()),
            )
    }

    #[allow(clippy::too_many_arguments)]
    fn provider_row(
        &self,
        id: &str,
        url: &str,
        meta: &str,
        auth_badge: &str,
        health: &str,
        health_color: Hsla,
        ext: QioBrandExt,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let t = cx.theme();
        h_flex()
            .p_2p5()
            .rounded_md()
            .justify_between()
            .items_center()
            .bg(t.background)
            .border_1()
            .border_color(ext.subtle_border)
            .child(
                v_flex()
                    .gap_0p5()
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .child(
                                div()
                                    .text_size(px(13.0))
                                    .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                    .text_color(t.foreground)
                                    .child(id.to_owned()),
                            )
                            .child(Tag::secondary().rounded_full().child(auth_badge.to_owned())),
                    )
                    .child(
                        div()
                            .text_size(px(11.5))
                            .text_color(t.muted_foreground)
                            .child(format!("{url} · {meta}")),
                    ),
            )
            .child(
                h_flex()
                    .gap_1p5()
                    .items_center()
                    .child(div().w(px(7.0)).h(px(7.0)).rounded_full().bg(health_color))
                    .child(div().text_size(px(11.5)).text_color(health_color).child(health.to_owned())),
            )
    }

    fn rule_row(
        &self,
        title: &str,
        subtitle: &str,
        enabled: bool,
        ext: QioBrandExt,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let t = cx.theme();
        h_flex()
            .justify_between()
            .items_center()
            .p_2()
            .rounded_md()
            .bg(t.background)
            .border_1()
            .border_color(ext.subtle_border)
            .child(
                v_flex()
                    .gap_0p5()
                    .child(div().text_size(px(12.5)).text_color(t.foreground).child(title.to_owned()))
                    .child(div().text_size(px(11.0)).text_color(t.muted_foreground).child(subtitle.to_owned())),
            )
            .child(Switch::new(ElementId::Name(format!("sw-{title}").into())).checked(enabled))
    }

    #[allow(clippy::too_many_arguments)]
    fn theme_card(
        &self,
        name: &str,
        desc: &str,
        bg_swatch: Hsla,
        accent_swatch: Hsla,
        selected: bool,
        ext: QioBrandExt,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let t = cx.theme();
        v_flex()
            .flex_1()
            .p_3()
            .gap_2()
            .rounded_lg()
            .bg(t.background)
            .border_1()
            .border_color(if selected { t.primary } else { t.border })
            .child(
                h_flex()
                    .justify_between()
                    .items_center()
                    .child(
                        div()
                            .text_size(px(13.0))
                            .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                            .text_color(t.foreground)
                            .child(name.to_owned()),
                    )
                    .child(
                        h_flex()
                            .gap_1()
                            .child(div().w(px(14.0)).h(px(14.0)).rounded_full().bg(bg_swatch).border_1().border_color(t.border))
                            .child(div().w(px(14.0)).h(px(14.0)).rounded_full().bg(accent_swatch))
                            .child(div().w(px(14.0)).h(px(14.0)).rounded_full().bg(ext.brand_peach)),
                    ),
            )
            .child(div().text_size(px(11.5)).text_color(t.muted_foreground).child(desc.to_owned()))
    }
}

impl Render for M4PreviewApp {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = cx.theme();
        let ext = QioBrandExt::for_theme(self.theme_kind);
        let logo_path = self.logo_path.clone();

        v_flex()
            .size_full()
            .bg(t.background)
            .text_color(t.foreground)
            // Unified 46px TitleBar (ZERO duplicate mode switcher tabs!)
            .child(
                TitleBar::new()
                    .h(px(46.0))
                    .bg(t.title_bar)
                    .border_b_1()
                    .border_color(t.title_bar_border)
                    .child(
                        h_flex()
                            .w_full()
                            .h_full()
                            .px_3()
                            .items_center()
                            .justify_between()
                            .child(
                                h_flex()
                                    .items_center()
                                    .gap_2p5()
                                    .child(div().text_size(px(12.5)).font_weight(gpui_kit::FontWeight::MEDIUM).text_color(t.foreground).child(self.breadcrumb_text())),
                            )
                            .child(
                                h_flex()
                                    .items_center()
                                    .gap_2()
                                    // Global Pending Approvals Pill (appears only when pending > 0)
                                    .child(
                                        div()
                                            .id("hdr-approvals-pill")
                                            .cursor_pointer()
                                            .px_2p5()
                                            .h(px(28.0))
                                            .flex()
                                            .items_center()
                                            .gap_1p5()
                                            .rounded_full()
                                            .bg(ext.warning_soft)
                                            .border_1()
                                            .border_color(t.warning)
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.approvals_drawer_open = !this.approvals_drawer_open;
                                                cx.notify();
                                            }))
                                            .child(div().w(px(7.0)).h(px(7.0)).rounded_full().bg(t.warning))
                                            .child(
                                                div()
                                                    .text_size(px(11.5))
                                                    .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                                    .text_color(t.warning)
                                                    .child("2 Approvals"),
                                            ),
                                    )
                                    .child(self.render_health_triplet(ext, cx))
                                    .child(
                                        Button::new("hdr-toggle-theme")
                                            .ghost()
                                            .xsmall()
                                            .label(match self.theme_kind {
                                                QioThemeKind::Midnight => "Midnight",
                                                QioThemeKind::Cream => "Cream",
                                            })
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.theme_kind = match this.theme_kind {
                                                    QioThemeKind::Midnight => QioThemeKind::Cream,
                                                    QioThemeKind::Cream => QioThemeKind::Midnight,
                                                };
                                                apply_qioqio_theme(this.theme_kind, cx);
                                                cx.notify();
                                            })),
                                    ),
                            ),
                    ),
            )
            // Optional Global Anomaly Banner (only rendered when degraded/fault worth interrupting)
            .when(self.show_anomaly_banner, |this| {
                this.child(
                    div().px_3().py_1p5().bg(t.background).child(
                        Alert::warning(
                            "m4-degraded-banner",
                            "上游 openai 返回 429（已自动降级至备用端点 anthropic/glm-5.3-flash）。系统代理未开启，本机网络不受影响。",
                        )
                        .banner()
                        .title("Upstream Degraded"),
                    ),
                )
            })
            // Body: 52px Brand Icon Rail (SINGLE primary switcher) + Active Mode + Optional Approvals Sheet
            .child(
                h_flex()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .items_stretch()
                    .child(
                        v_flex()
                            .w(px(54.0))
                            .flex_shrink_0()
                            .h_full()
                            .py_3()
                            .items_center()
                            .gap_2p5()
                            .bg(t.sidebar)
                            .border_r_1()
                            .border_color(t.sidebar_border)
                            // Official unredrawn QioQio Cat-Q Logo
                            .child(
                                div()
                                    .w(px(34.0))
                                    .h(px(34.0))
                                    .rounded_lg()
                                    .overflow_hidden()
                                    .child(img(logo_path).size(px(34.0))),
                            )
                            .child(div().w(px(24.0)).h(px(1.0)).bg(ext.subtle_border))
                            // 4 Primary Modes
                            .children(PrimaryMode::ALL.into_iter().map(|m| {
                                let selected = self.mode == m;
                                div()
                                    .id(ElementId::Name(format!("rail-{m:?}").into()))
                                    .cursor_pointer()
                                    .w(px(38.0))
                                    .h(px(38.0))
                                    .rounded_lg()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .bg(if selected { ext.accent_soft } else { gpui_kit::transparent_black() })
                                    .border_1()
                                    .border_color(if selected { t.primary } else { gpui_kit::transparent_black() })
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.mode = m;
                                        cx.notify();
                                    }))
                                    .child(
                                        Icon::new(m.icon())
                                            .size(px(17.0))
                                            .text_color(if selected { t.primary } else { t.muted_foreground }),
                                    )
                            }))
                            .child(div().flex_1())
                            // Subtle brand peach/mocha micro-dot footer
                            .child(
                                div()
                                    .text_size(px(9.5))
                                    .text_color(ext.brand_mocha)
                                    .child("Qio"),
                            ),
                    )
                    .child(match self.mode {
                        PrimaryMode::Workspace => self.render_workspace(ext, cx).into_any_element(),
                        PrimaryMode::Resources => self.render_resources(ext, cx).into_any_element(),
                        PrimaryMode::Integrations => self.render_resources(ext, cx).into_any_element(),
                        PrimaryMode::Settings => self.render_settings(ext, cx).into_any_element(),
                    })
                    .when(self.approvals_drawer_open, |this| {
                        this.child(self.render_approvals_drawer(ext, cx))
                    }),
            )
    }
}

fn main() {
    let theme_kind = match std::env::var("QIOQIO_PREVIEW_THEME")
        .unwrap_or_default()
        .to_ascii_lowercase()
        .as_str()
    {
        "cream" | "light" => QioThemeKind::Cream,
        _ => QioThemeKind::Midnight,
    };
    let mode = match std::env::var("QIOQIO_PREVIEW_PAGE")
        .unwrap_or_default()
        .to_ascii_lowercase()
        .as_str()
    {
        "resources" => PrimaryMode::Resources,
        "integrations" => PrimaryMode::Integrations,
        "settings" => PrimaryMode::Settings,
        _ => PrimaryMode::Workspace,
    };
    let approvals_open = std::env::var("QIOQIO_PREVIEW_APPROVALS")
        .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
        .unwrap_or(false);
    let show_banner = std::env::var("QIOQIO_PREVIEW_BANNER")
        .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
        .unwrap_or(true);

    gpui_kit::application()
        .with_assets(gpui_kit::assets::AllAssets)
        .run(move |cx| {
            gpui_kit::init(cx);
            apply_qioqio_theme(theme_kind, cx);

            let bounds = Bounds::centered(None, size(px(1440.0), px(900.0)), cx);
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                window_min_size: Some(size(px(960.0), px(640.0))),
                window_decorations: Some(WindowDecorations::Client),
                window_background: WindowBackgroundAppearance::Opaque,
                ..TitleBar::window_options()
            };

            gpui_kit::open_window(options, cx, move |_window, cx| {
                cx.new(|_| M4PreviewApp::new(theme_kind, mode, approvals_open, show_banner))
            })
            .detach_and_log_err(cx);
        });
}
