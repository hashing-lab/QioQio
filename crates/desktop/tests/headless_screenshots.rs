//! Pure-Rust offscreen GPU headless screenshot generator for `qioqio-desktop`.
//!
//! Uses `gpui_kit::HeadlessAppContext` + `gpui_kit::platform::current_headless_renderer`
//! (`WgpuHeadlessRenderer` on Linux Vulkan / `MetalHeadlessRenderer` on macOS) to render
//! the real `DesktopShell` and capture PNGs completely offscreen with zero visible windows.
//!
//! Run via:
//! ```bash
//! ./crates/desktop/scripts/capture-headless.sh /tmp/qioqio-shots
//! ```

#![cfg(any(target_os = "macos", target_os = "linux"))]

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::switch::Switch;
use gpui_kit::component::{Disableable as _, Icon, Selectable as _, Sizable as _, h_flex, v_flex};
use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{
    AnyWindowHandle, AppContext as _, Bounds, Context, ElementId, Entity, Focusable as _,
    HeadlessAppContext, IntoElement, ParentElement as _, Point, Render, Size, Styled as _,
    Window, WindowBounds, WindowOptions, div, px, size,
};
use tempfile::TempDir;

use qioqio_desktop::domain::{
    HandoffStatus, PresetId, SessionStatus, ThemePreference, TimelineItem, ToolKind, ToolStatus,
    WorkLogEntry,
};
use qioqio_desktop::i18n::LanguagePreference;
use qioqio_desktop::infra::http_client::GatewayProviderSummary;
use qioqio_desktop::infra::logging::TracingRingBuffer;
use qioqio_desktop::infra::service::AgentBackend;
use qioqio_desktop::state::{
    AppState, DesktopStore, PendingAgentSwitch, PrimaryMode, SettingsTab,
};
use qioqio_desktop::theme::{
    CodeThemeId, CodeThemePreference, T3Palette, UiFontMode, UiTypographySettings, apply_t3_theme,
    cached_font_inventory,
};
use qioqio_desktop::ui::brand_icons::QioQioAssets;
use qioqio_desktop::ui::controls::{
    ControlSize, ControlTone, SegmentedOption, action_button, code_theme_mini_swatch,
    icon_button, numeric_stepper, numeric_stepper_with_reset, segmented_control, select_trigger,
    toolbar_select_trigger,
};
use qioqio_desktop::ui::shell::{DesktopShell, bind_global_keys};

struct HeadlessHarness {
    cx: HeadlessAppContext,
    handle: AnyWindowHandle,
    app_state: Entity<AppState>,
    _tmp: TempDir,
}

impl HeadlessHarness {
    fn launch(viewport: Size<gpui_kit::Pixels>, theme: ThemePreference, preset: PresetId) -> Self {
        let tmp = TempDir::new().expect("temp dir for headless screenshot");
        let cfg_path = tmp.path().join("desktop.toml");
        let db_path = tmp.path().join("desktop.sqlite");
        let rt = Arc::new(
            tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()
                .expect("tokio runtime"),
        );
        let logs = TracingRingBuffer::new();
        let mut store = DesktopStore::bootstrap(rt, cfg_path, db_path, true, logs);
        store.config.auto_start_daemon = false;
        store.config.theme_mode = theme;
        store.disable_auto_acp_probe = true;
        store.apply_preset(preset);

        let mut cx = HeadlessAppContext::with_platform(
            gpui_kit::platform::current_platform(true).text_system(),
            Arc::new(QioQioAssets),
            gpui_kit::platform::current_headless_renderer,
        );
        cx.allow_parking();
        cx.update(|cx| {
            gpui_kit::init(cx);
            apply_t3_theme(theme, cx);
            bind_global_keys(cx);
        });

        let app_state = cx.update(|cx| cx.new(|_| AppState::new(store)));
        let app_for_win = app_state.clone();
        let handle = cx
            .update(|cx| {
                let bounds = Bounds {
                    origin: Point::default(),
                    size: viewport,
                };
                gpui_kit::open_window(
                    WindowOptions {
                        window_bounds: Some(WindowBounds::Windowed(bounds)),
                        focus: false,
                        show: false,
                        ..Default::default()
                    },
                    cx,
                    move |window, cx| cx.new(|cx| DesktopShell::new(app_for_win, window, cx)),
                )
            })
            .expect("open offscreen DesktopShell window")
            .0;

        let mut harness = Self {
            cx,
            handle,
            app_state,
            _tmp: tmp,
        };
        harness.settle_frames();
        harness
    }

    fn settle_frames(&mut self) {
        for _ in 0..3 {
            self.cx
                .update_window(self.handle, |_, window, cx| window.render_frame(cx))
                .expect("render headless frame");
            self.cx.advance_clock(Duration::from_millis(16));
            self.cx.run_until_parked();
        }
        self.cx
            .update_window(self.handle, |_, window, cx| window.render_frame(cx))
            .expect("final headless frame");
    }

    fn update_store<R>(&mut self, f: impl FnOnce(&mut DesktopStore) -> R) -> R {
        let app_state = self.app_state.clone();
        let out = self.cx.update(|cx| {
            app_state.update(cx, |s, cx| {
                let r = f(&mut s.store);
                cx.notify();
                r
            })
        });
        self.settle_frames();
        out
    }

    fn click(&mut self, id: impl Into<ElementId>) {
        let id = id.into();
        self.cx
            .update_window(self.handle, |_, window, cx| {
                window.click(id, cx);
                window.render_frame(cx);
            })
            .expect("click offscreen element");
        self.settle_frames();
    }

    fn scroll(&mut self, id: impl Into<ElementId>, delta_y: f32) {
        let id = id.into();
        self.cx
            .update_window(self.handle, |_, window, cx| {
                window.scroll(
                    id,
                    gpui_kit::ScrollDelta::Pixels(gpui_kit::point(px(0.0), px(delta_y))),
                    cx,
                );
                window.render_frame(cx);
            })
            .expect("scroll offscreen element");
        self.settle_frames();
    }

    fn capture_png(&mut self, out_path: &Path) {
        self.settle_frames();
        let img = self
            .cx
            .capture_screenshot(self.handle)
            .expect("capture offscreen WGPU/Metal screenshot");
        let (w, h) = img.dimensions();
        assert!(w > 0 && h > 0, "screenshot must have non-zero dimensions");

        // Ensure offscreen render actually drew pixels rather than a uniform cleared texture.
        let raw = img.as_raw();
        let first = &raw[0..4];
        assert!(
            raw.as_chunks::<4>().0.iter().any(|px| px != first),
            "captured offscreen image `{}` is completely uniform!",
            out_path.display()
        );

        if let Some(parent) = out_path.parent() {
            std::fs::create_dir_all(parent).expect("create screenshot output dir");
        }
        img.save(out_path).expect("save headless PNG screenshot");
        println!("CAPTURED {} ({w}x{h})", out_path.display());
    }
}

fn seed_handoff_thread(store: &mut DesktopStore) {
    let src_tid = store
        .threads
        .iter()
        .find(|t| t.id == "th-t3-term")
        .map(|t| t.id.clone())
        .unwrap_or_else(|| "th-desktop-ui".to_owned());
    let payload = store.build_session_handoff_prompt(
        &src_tid,
        AgentBackend::AcpClaudeCode,
        AgentBackend::AcpCodex,
    );
    let req = PendingAgentSwitch {
        from_backend: AgentBackend::AcpClaudeCode,
        to_backend: AgentBackend::AcpCodex,
        source_thread_id: src_tid,
        source_title: "Rate limiter middleware audit".to_owned(),
        message_count: 2,
        turn_count: 1,
        preview_summary: payload.clone(),
    };
    store.active_agent_backend = AgentBackend::AcpCodex;
    let new_tid = store.create_thread(
        Some("proj-qioqio".to_owned()),
        Some("Rate limiter middleware audit · Codex".to_owned()),
    );
    store.set_thread_agent_backend(&new_tid, AgentBackend::AcpCodex);
    let _ = store.submit_session_handoff(&req, &payload);
    if let Some(items) = store.timelines.get_mut(&new_tid) {
        for item in items.iter_mut() {
            if let TimelineItem::SessionHandoff { status, .. } = item {
                *status = HandoffStatus::Delivered;
            }
            if let TimelineItem::AssistantTurn {
                thinking,
                work_log,
                markdown,
                is_streaming,
                duration_ms,
                tokens_in,
                tokens_out,
                ..
            } = item
            {
                if let Some(tb) = thinking {
                    tb.is_active = false;
                    tb.expanded = false;
                    tb.duration_ms = 1_120;
                    tb.text =
                        "Reviewed compressed context from Claude Code and inspected middleware checks."
                            .into();
                }
                work_log.push(WorkLogEntry {
                    id: "wl-handoff-sub-1".into(),
                    kind: ToolKind::SubAgent,
                    title: "Delegate boundary check to Claude Code".into(),
                    target: "spawn_subagent(agent=\"claude_code\", role=\"Audit Reviewer\")".into(),
                    status: ToolStatus::Success,
                    duration_ms: 840,
                    summary: "Verified sliding window lock ordering".into(),
                    detail_output: "Checked src/rate_limit.rs".into(),
                    expanded: false,
                    diff_stats: None,
                    delegated_agent: Some(AgentBackend::AcpClaudeCode),
                });
                *markdown = "已接续上一会话的压缩上下文，核对了限流中间件与核心分支测试。\n\n```rust\npub fn check_window(tokens: usize, limit: usize) -> bool {\n    tokens <= limit\n}\n```"
                    .into();
                *is_streaming = false;
                *duration_ms = 1_960;
                *tokens_in = 4_200;
                *tokens_out = 185;
            }
        }
    }
    if let Some(t) = store.threads.iter_mut().find(|t| t.id == new_tid) {
        t.status = SessionStatus::Completed;
        t.updated_at = "刚刚".into();
    }
    store
        .timelines
        .entry(new_tid)
        .or_default()
        .push(TimelineItem::UserMessage {
            id: "u-handoff-followup".into(),
            text: "继续补充集成测试覆盖。".into(),
            timestamp: "10:31".into(),
            chips: vec![],
        });
}

fn seed_sample_providers(store: &mut DesktopStore) {
    store.live_providers.extend([
        GatewayProviderSummary {
            id: "anthropic".to_owned(),
            name: "Anthropic".to_owned(),
            base_url: "https://api.anthropic.com".to_owned(),
            protocol: "anthropic".to_owned(),
            key_stored: true,
            local: Some(false),
            enabled: true,
            health: "healthy".to_owned(),
            p50: Some(420.0),
            err_rate: Some(0.0),
            last_error: None,
            discovered_models: Some(vec![
                "claude-sonnet-4-5".to_owned(),
                "claude-opus-4-5".to_owned(),
            ]),
            auth_type: Some("api_key".to_owned()),
        },
        GatewayProviderSummary {
            id: "openai".to_owned(),
            name: "OpenAI".to_owned(),
            base_url: "https://api.openai.com/v1".to_owned(),
            protocol: "openai-compat".to_owned(),
            key_stored: true,
            local: Some(false),
            enabled: true,
            health: "healthy".to_owned(),
            p50: Some(380.0),
            err_rate: Some(0.0),
            last_error: None,
            discovered_models: Some(vec!["gpt-5.3-codex".to_owned()]),
            auth_type: Some("oauth".to_owned()),
        },
        GatewayProviderSummary {
            id: "deepseek".to_owned(),
            name: "DeepSeek".to_owned(),
            base_url: "https://api.deepseek.com/v1".to_owned(),
            protocol: "openai-compat".to_owned(),
            key_stored: true,
            local: Some(false),
            enabled: true,
            health: "healthy".to_owned(),
            p50: Some(510.0),
            err_rate: Some(0.0),
            last_error: None,
            discovered_models: Some(vec!["deepseek-reasoner".to_owned()]),
            auth_type: Some("api_key".to_owned()),
        },
    ]);
    store.toggle_favorite_model("claude-opus-4-5");
}

fn should_run(filter: &Option<HashSet<String>>, name: &str) -> bool {
    match filter {
        None => true,
        Some(set) => set.contains(name),
    }
}

#[test]
#[ignore = "Offscreen GPU visual screenshot capture (run via scripts/capture-headless.sh)"]
fn capture_headless_showcase_screenshots() {
    let out_dir = std::env::var("QIOQIO_HEADLESS_SHOT_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("target/headless-screenshots"));
    let filter = std::env::var("QIOQIO_HEADLESS_SHOTS").ok().map(|raw| {
        raw.split(',')
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
            .collect::<HashSet<String>>()
    });

    let std_size = size(px(1440.0), px(900.0));

    if should_run(&filter, "cream_chat") {
        let mut h = HeadlessHarness::launch(
            std_size,
            ThemePreference::QioQioCream,
            PresetId::IdleWorkspace,
        );
        h.capture_png(&out_dir.join("cream_chat.png"));
    }

    if should_run(&filter, "midnight_handoff") {
        let mut h = HeadlessHarness::launch(
            std_size,
            ThemePreference::QioQioMidnight,
            PresetId::IdleWorkspace,
        );
        h.update_store(seed_handoff_thread);
        h.capture_png(&out_dir.join("midnight_handoff.png"));
    }

    if should_run(&filter, "light_chat") {
        let mut h = HeadlessHarness::launch(std_size, ThemePreference::Light, PresetId::IdleWorkspace);
        h.capture_png(&out_dir.join("light_chat.png"));
    }

    if should_run(&filter, "night_chat") {
        let mut h = HeadlessHarness::launch(std_size, ThemePreference::Dark, PresetId::IdleWorkspace);
        h.capture_png(&out_dir.join("night_chat.png"));
    }

    if should_run(&filter, "model_switch_popover") {
        let mut h = HeadlessHarness::launch(
            std_size,
            ThemePreference::QioQioCream,
            PresetId::IdleWorkspace,
        );
        h.update_store(seed_sample_providers);
        h.click("cmp-model-btn");
        h.capture_png(&out_dir.join("model_switch_popover.png"));
    }

    if should_run(&filter, "agent_switch_popover") {
        let mut h = HeadlessHarness::launch(
            std_size,
            ThemePreference::QioQioCream,
            PresetId::IdleWorkspace,
        );
        h.click("cmp-backend-btn");
        h.capture_png(&out_dir.join("agent_switch_popover.png"));
    }

    if should_run(&filter, "settings_code_theme") {
        let mut h = HeadlessHarness::launch(
            std_size,
            ThemePreference::QioQioCream,
            PresetId::IdleWorkspace,
        );
        h.update_store(|s| {
            s.clear_toasts();
            s.primary_mode = PrimaryMode::Settings;
            s.settings_tab = SettingsTab::General;
            s.set_code_theme(CodeThemePreference::TokyoNight);
        });
        h.scroll("set-language-row", -680.0);
        h.click("set-code-theme-btn");
        h.capture_png(&out_dir.join("settings_code_theme.png"));
    }

    if should_run(&filter, "narrow_920") {
        let mut h = HeadlessHarness::launch(
            size(px(920.0), px(760.0)),
            ThemePreference::QioQioCream,
            PresetId::IdleWorkspace,
        );
        h.update_store(DesktopStore::clear_toasts);
        h.capture_png(&out_dir.join("narrow_920.png"));
    }

    if should_run(&filter, "settings_en_20px") {
        let mut h = HeadlessHarness::launch(
            std_size,
            ThemePreference::QioQioCream,
            PresetId::IdleWorkspace,
        );
        h.update_store(|s| {
            s.clear_toasts();
            s.primary_mode = PrimaryMode::Settings;
            s.settings_tab = SettingsTab::General;
            s.set_language(LanguagePreference::EnUs);
            s.set_ui_font_size(20.0);
            s.set_code_font_size(16.0);
        });
        h.capture_png(&out_dir.join("settings_en_20px.png"));
    }

    if should_run(&filter, "composer_ctx_popover") {
        let mut h = HeadlessHarness::launch(
            std_size,
            ThemePreference::QioQioCream,
            PresetId::IdleWorkspace,
        );
        h.update_store(|s| {
            s.clear_toasts();
            s.set_context_usage_percent(72);
        });
        h.click("cmp-ctx-ring-btn");
        h.capture_png(&out_dir.join("composer_ctx_popover.png"));
    }

    if should_run(&filter, "composer_ctx_popover_acp") {
        let mut h = HeadlessHarness::launch(
            std_size,
            ThemePreference::QioQioMidnight,
            PresetId::IdleWorkspace,
        );
        h.update_store(|s| {
            s.clear_toasts();
            s.active_agent_backend = AgentBackend::AcpClaudeCode;
            s.set_context_usage_percent(48);
        });
        h.click("cmp-ctx-ring-btn");
        h.capture_png(&out_dir.join("composer_ctx_popover_acp.png"));
    }

    if should_run(&filter, "providers_controls") {
        let mut h = HeadlessHarness::launch(
            std_size,
            ThemePreference::QioQioCream,
            PresetId::IdleWorkspace,
        );
        h.update_store(|s| {
            s.clear_toasts();
            if s.live_providers.is_empty() {
                seed_sample_providers(s);
            }
            s.primary_mode = PrimaryMode::Resources;
        });
        h.capture_png(&out_dir.join("providers_controls.png"));
    }

    if should_run(&filter, "control_matrix_cream") {
        capture_control_matrix(
            ThemePreference::QioQioCream,
            "QioQio Cream",
            &out_dir.join("control_matrix_cream.png"),
        );
    }

    if should_run(&filter, "control_matrix_midnight") {
        capture_control_matrix(
            ThemePreference::QioQioMidnight,
            "QioQio Midnight",
            &out_dir.join("control_matrix_midnight.png"),
        );
    }

    if should_run(&filter, "compact_1024_20px_en") {
        let mut h = HeadlessHarness::launch(
            size(px(1024.0), px(680.0)),
            ThemePreference::QioQioCream,
            PresetId::IdleWorkspace,
        );
        h.update_store(|s| {
            s.clear_toasts();
            s.set_language(LanguagePreference::EnUs);
            s.set_ui_font_size(20.0);
        });
        h.capture_png(&out_dir.join("compact_1024_20px_en.png"));
    }

    if should_run(&filter, "compact_1024_20px_zh") {
        let mut h = HeadlessHarness::launch(
            size(px(1024.0), px(680.0)),
            ThemePreference::QioQioMidnight,
            PresetId::IdleWorkspace,
        );
        h.update_store(|s| {
            s.clear_toasts();
            s.set_language(LanguagePreference::ZhCn);
            s.set_ui_font_size(20.0);
        });
        h.capture_png(&out_dir.join("compact_1024_20px_zh.png"));
    }

    if should_run(&filter, "settings_toast_bottom_right") {
        let mut h = HeadlessHarness::launch(
            std_size,
            ThemePreference::QioQioCream,
            PresetId::IdleWorkspace,
        );
        h.update_store(|s| {
            s.clear_toasts();
            s.primary_mode = PrimaryMode::Settings;
            s.settings_tab = SettingsTab::General;
            s.set_code_font_size(16.0);
            s.push_toast(
                qioqio_desktop::domain::ToastLevel::Info,
                "Authoritative session notice",
                Some("Bottom-right stack leaves top navigation clear.".to_owned()),
            );
        });
        h.capture_png(&out_dir.join("settings_toast_bottom_right.png"));
    }

    if should_run(&filter, "settings_typography") {
        let mut h = HeadlessHarness::launch(
            size(px(1440.0), px(1080.0)),
            ThemePreference::QioQioCream,
            PresetId::IdleWorkspace,
        );
        h.update_store(|s| {
            s.clear_toasts();
            s.primary_mode = PrimaryMode::Settings;
            s.settings_tab = SettingsTab::General;
            s.set_language(LanguagePreference::ZhCn);
        });
        h.scroll("set-language-row", -220.0);
        h.capture_png(&out_dir.join("settings_typography.png"));
    }

    if should_run(&filter, "settings_font_picker") {
        let mut h = HeadlessHarness::launch(
            size(px(1440.0), px(1080.0)),
            ThemePreference::QioQioCream,
            PresetId::IdleWorkspace,
        );
        h.update_store(|s| {
            s.clear_toasts();
            s.primary_mode = PrimaryMode::Settings;
            s.settings_tab = SettingsTab::General;
            s.set_language(LanguagePreference::ZhCn);
            s.set_ui_font_mode(UiFontMode::Custom);
        });
        h.scroll("set-language-row", -180.0);
        h.click("set-ui-latin-font-btn");
        h.capture_png(&out_dir.join("settings_font_picker.png"));
    }

    if should_run(&filter, "typography_compare_default") {
        let mut h = HeadlessHarness::launch(
            std_size,
            ThemePreference::QioQioCream,
            PresetId::IdleWorkspace,
        );
        h.update_store(|s| {
            s.clear_toasts();
            s.set_language(LanguagePreference::ZhCn);
            s.set_ui_font_mode(UiFontMode::Auto);
        });
        h.capture_png(&out_dir.join("typography_compare_default.png"));
    }

    if should_run(&filter, "typography_compare_custom") {
        let mut h = HeadlessHarness::launch(
            std_size,
            ThemePreference::QioQioCream,
            PresetId::IdleWorkspace,
        );
        let inv = h.cx.update(|cx| cached_font_inventory(cx));
        let custom_lat = ["DejaVu Sans", "Liberation Sans", "Ubuntu Sans", "Adwaita Sans"]
            .iter()
            .find_map(|cand| {
                inv.installed_families
                    .iter()
                    .find(|f| f.eq_ignore_ascii_case(cand))
                    .cloned()
            });
        let custom_cjk = ["Noto Serif CJK SC", "Noto Sans CJK SC", "WenQuanYi Micro Hei"]
            .iter()
            .find_map(|cand| {
                inv.installed_families
                    .iter()
                    .find(|f| f.eq_ignore_ascii_case(cand))
                    .cloned()
            });
        h.update_store(|s| {
            s.clear_toasts();
            s.set_language(LanguagePreference::ZhCn);
            s.config.ui_typography = UiTypographySettings {
                mode: UiFontMode::Custom,
                latin_font_family: custom_lat,
                cjk_font_family: custom_cjk,
            };
        });
        h.capture_png(&out_dir.join("typography_compare_custom.png"));
    }
}

struct ControlMatrixView {
    palette: T3Palette,
    theme_title: &'static str,
    input_normal: Entity<InputState>,
    input_focused: Entity<InputState>,
}

impl ControlMatrixView {
    fn new(
        theme: ThemePreference,
        theme_title: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let palette = T3Palette::for_mode(theme);
        let input_normal = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Filter models or providers...")
                .default_value("claude-sonnet-4-5")
        });
        let input_focused = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("API Key / Endpoint URL")
                .default_value("https://api.anthropic.com")
        });
        let focus_h = input_focused.read(cx).focus_handle(cx);
        focus_h.focus(window, cx);
        Self {
            palette,
            theme_title,
            input_normal,
            input_focused,
        }
    }
}

impl Render for ControlMatrixView {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        let p = &self.palette;
        let card = |title: &str, pal: &T3Palette| {
            v_flex()
                .w_full()
                .p_4()
                .gap_3()
                .rounded(pal.controls.radius_lg)
                .bg(pal.bg_surface)
                .border_1()
                .border_color(pal.border)
                .child(
                    div()
                        .text_size(pal.fonts.xs)
                        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                        .text_color(pal.text_secondary)
                        .child(title.to_owned()),
                )
        };

        v_flex()
            .size_full()
            .p_6()
            .gap_4()
            .bg(p.bg_canvas)
            .child(
                v_flex()
                    .gap_1()
                    .child(
                        div()
                            .text_size(p.fonts.lg)
                            .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                            .text_color(p.text_primary)
                            .child(format!("QioQio Control System Matrix — {}", self.theme_title)),
                    )
                    .child(
                        div()
                            .text_size(p.fonts.xs)
                            .text_color(p.text_muted)
                            .child("Shared controls.rs tokens · Compact 28px · Default 32px · Large 38px · Semantic Hover / Selected / Disabled / Focus states"),
                    ),
            )
            // Row 1: Buttons by Tone & Size
            .child(
                card("1. BUTTONS BY TONE & SIZE (Compact · Default · Large)", p)
                    .child(
                        h_flex()
                            .items_center()
                            .gap_3()
                            .child(
                                div()
                                    .w(px(72.0))
                                    .text_size(p.fonts.micro)
                                    .text_color(p.text_muted)
                                    .child("Compact"),
                            )
                            .child(action_button("mx-p-c", "Primary", ControlTone::Primary, ControlSize::Compact, p))
                            .child(action_button("mx-s-c", "Secondary", ControlTone::Secondary, ControlSize::Compact, p))
                            .child(action_button("mx-g-c", "Ghost", ControlTone::Ghost, ControlSize::Compact, p))
                            .child(action_button("mx-d-c", "Danger", ControlTone::Danger, ControlSize::Compact, p)),
                    )
                    .child(
                        h_flex()
                            .items_center()
                            .gap_3()
                            .child(
                                div()
                                    .w(px(72.0))
                                    .text_size(p.fonts.micro)
                                    .text_color(p.text_muted)
                                    .child("Default"),
                            )
                            .child(action_button("mx-p-d", "Primary", ControlTone::Primary, ControlSize::Default, p))
                            .child(action_button("mx-s-d", "Secondary", ControlTone::Secondary, ControlSize::Default, p))
                            .child(action_button("mx-g-d", "Ghost", ControlTone::Ghost, ControlSize::Default, p))
                            .child(action_button("mx-d-d", "Danger", ControlTone::Danger, ControlSize::Default, p)),
                    )
                    .child(
                        h_flex()
                            .items_center()
                            .gap_3()
                            .child(
                                div()
                                    .w(px(72.0))
                                    .text_size(p.fonts.micro)
                                    .text_color(p.text_muted)
                                    .child("Large"),
                            )
                            .child(action_button("mx-p-l", "Primary", ControlTone::Primary, ControlSize::Large, p))
                            .child(action_button("mx-s-l", "Secondary", ControlTone::Secondary, ControlSize::Large, p))
                            .child(action_button("mx-g-l", "Ghost", ControlTone::Ghost, ControlSize::Large, p))
                            .child(action_button("mx-d-l", "Danger", ControlTone::Danger, ControlSize::Large, p)),
                    ),
            )
            // Row 2: Interactive States & Icon Buttons
            .child(
                card("2. INTERACTIVE STATES (Normal · Selected · Disabled · Focus · Loading) & ICON BUTTONS", p)
                    .child(
                        h_flex()
                            .items_center()
                            .gap_3()
                            .flex_wrap()
                            .child(action_button("mx-st-norm", "Normal", ControlTone::Secondary, ControlSize::Default, p))
                            .child(
                                action_button("mx-st-sel", "Selected", ControlTone::Secondary, ControlSize::Default, p)
                                    .selected(true),
                            )
                            .child(
                                action_button("mx-st-dis", "Disabled", ControlTone::Secondary, ControlSize::Default, p)
                                    .disabled(true),
                            )
                            .child(
                                action_button("mx-st-pdis", "Primary Disabled", ControlTone::Primary, ControlSize::Default, p)
                                    .disabled(true),
                            )
                            .child(
                                action_button("mx-st-load", "Loading", ControlTone::Secondary, ControlSize::Default, p)
                                    .loading(true),
                            )
                            .child(
                                div()
                                    .p(px(2.0))
                                    .rounded(p.controls.radius_md)
                                    .border_2()
                                    .border_color(p.accent)
                                    .child(action_button("mx-st-foc", "Focused", ControlTone::Secondary, ControlSize::Default, p)),
                            )
                            .child(div().w(px(12.0)))
                            .child(icon_button("mx-ic-1", LucideIcon::Search, ControlSize::Compact, p))
                            .child(icon_button("mx-ic-2", LucideIcon::Plus, ControlSize::Compact, p))
                            .child(icon_button("mx-ic-3", LucideIcon::RefreshCw, ControlSize::Compact, p))
                            .child(icon_button("mx-ic-4", LucideIcon::FolderPlus, ControlSize::Default, p))
                            .child(icon_button("mx-ic-5", LucideIcon::Settings, ControlSize::Default, p))
                            .child(icon_button("mx-ic-6", LucideIcon::Trash, ControlSize::Default, p)),
                    ),
            )
            // Row 3: Selection, Numeric Stepper, Switch & Input
            .child(
                card("3. SELECT, TOOLBAR SELECT, SEGMENTED CONTROL, STEPPER, SWITCH & INPUT", p)
                    .child(
                        h_flex()
                            .items_center()
                            .gap_3()
                            .flex_wrap()
                            .child(select_trigger(
                                "mx-sel-code",
                                Some(code_theme_mini_swatch(CodeThemeId::TokyoNight.palette(), p.border)),
                                "Tokyo Night",
                                px(190.0),
                                p,
                            ))
                            .child(select_trigger(
                                "mx-sel-lang",
                                None,
                                "简体中文 (zh-CN)",
                                px(170.0),
                                p,
                            ))
                            .child(toolbar_select_trigger(
                                "mx-tb-1",
                                Some(Icon::new(LucideIcon::Terminal).size(p.controls.icon_sm).text_color(p.text_secondary).into_any_element()),
                                "Claude Code",
                                None,
                                None,
                                p.text_primary,
                                Some(px(160.0)),
                                p,
                            ))
                            .child(toolbar_select_trigger(
                                "mx-tb-2",
                                None,
                                "Auto (Adaptive)",
                                None,
                                Some(p.accent_soft),
                                p.accent,
                                Some(px(160.0)),
                                p,
                            )),
                    )
                    .child(
                        h_flex()
                            .items_center()
                            .gap_3()
                            .flex_wrap()
                            .child(segmented_control(
                                "mx-seg-c",
                                vec![
                                    SegmentedOption { id: "mx-seg-c-1".into(), label: "Name".into(), icon: None },
                                    SegmentedOption { id: "mx-seg-c-2".into(), label: "Content".into(), icon: None },
                                ],
                                0,
                                ControlSize::Compact,
                                p,
                                |_, _, _| {},
                            ))
                            .child(segmented_control(
                                "mx-seg-d",
                                vec![
                                    SegmentedOption { id: "mx-seg-d-1".into(), label: "Cream".into(), icon: Some(LucideIcon::Sun) },
                                    SegmentedOption { id: "mx-seg-d-2".into(), label: "Midnight".into(), icon: Some(LucideIcon::Moon) },
                                    SegmentedOption { id: "mx-seg-d-3".into(), label: "System".into(), icon: None },
                                ],
                                1,
                                ControlSize::Default,
                                p,
                                |_, _, _| {},
                            ))
                            .child(numeric_stepper("mx-step-ok", "16 px", true, true, p, |_, _| {}, |_, _| {}))
                            .child(numeric_stepper_with_reset("mx-step-rst", "18 px", true, true, true, "Reset", None, p, |_, _| {}, |_, _| {}, |_, _| {}))
                            .child(numeric_stepper("mx-step-min", "14 px", false, true, p, |_, _| {}, |_, _| {})),
                    )
                    .child(
                        h_flex()
                            .items_center()
                            .gap_4()
                            .flex_wrap()
                            .child(Switch::new("mx-sw-on").checked(true).label("Checked"))
                            .child(Switch::new("mx-sw-off").checked(false).label("Unchecked"))
                            .child(Switch::new("mx-sw-dis").checked(true).disabled(true).label("Disabled"))
                            .child(div().w(px(240.0)).child(Input::new(&self.input_normal).small()))
                            .child(div().w(px(260.0)).child(Input::new(&self.input_focused))),
                    ),
            )
    }
}

fn capture_control_matrix(theme: ThemePreference, theme_title: &'static str, out_path: &Path) {
    let mut cx = HeadlessAppContext::with_platform(
        gpui_kit::platform::current_platform(true).text_system(),
        Arc::new(QioQioAssets),
        gpui_kit::platform::current_headless_renderer,
    );
    cx.allow_parking();
    cx.update(|cx| {
        gpui_kit::init(cx);
        apply_t3_theme(theme, cx);
    });
    let viewport = size(px(1180.0), px(760.0));
    let handle: AnyWindowHandle = cx
        .update(|cx| {
            let bounds = Bounds {
                origin: Point::default(),
                size: viewport,
            };
            gpui_kit::open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    focus: true,
                    show: false,
                    ..Default::default()
                },
                cx,
                move |window, cx| cx.new(|cx| ControlMatrixView::new(theme, theme_title, window, cx)),
            )
        })
        .expect("open offscreen ControlMatrixView window")
        .0;

    for _ in 0..3 {
        cx.update_window(handle, |_, window, cx| window.render_frame(cx))
            .expect("render matrix frame");
        cx.advance_clock(Duration::from_millis(16));
        cx.run_until_parked();
    }
    cx.update_window(handle, |_, window, cx| window.render_frame(cx))
        .expect("final matrix frame");

    let img = cx
        .capture_screenshot(handle)
        .expect("capture offscreen control matrix");
    let (w, h) = img.dimensions();
    assert!(w > 0 && h > 0, "matrix screenshot non-zero");
    if let Some(parent) = out_path.parent() {
        std::fs::create_dir_all(parent).expect("create screenshot output dir");
    }
    img.save(out_path).expect("save control matrix PNG");
    println!("CAPTURED {} ({w}x{h})", out_path.display());
}
