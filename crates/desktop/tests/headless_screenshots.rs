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

use gpui_kit::component::v_flex;
use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{
    AnyWindowHandle, AppContext as _, Bounds, Context, ElementId, Entity,
    HeadlessAppContext, IntoElement, ParentElement as _, Point, Render, Size, Styled as _,
    Window, WindowBounds, WindowOptions, px, size,
};
use tempfile::TempDir;

use qioqio_desktop::domain::{
    HandoffStatus, MilestoneSource, MilestoneStatus, PresetId, RightDockTab, ScheduleRunStatus, ScheduleTrigger,
    ScheduleWorkMode, ScheduledTask, SessionStatus, SummaryPanelMode, TaskSource, TaskStepStatus,
    ThemePreference, ThreadMilestone, ThreadTaskItem, TimelineItem, ToolKind, ToolStatus,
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
    CodeThemePreference, DesktopPalette, UiFontMode, UiTypographySettings, apply_desktop_theme,
    cached_font_inventory,
};
use qioqio_desktop::ui::brand_icons::QioQioAssets;
use qioqio_desktop::ui::shell::{DesktopShell, bind_global_keys};

#[path = "ui_harness/delegations.rs"]
mod delegations;

struct HeadlessHarness {
    cx: HeadlessAppContext,
    handle: AnyWindowHandle,
    shell: Entity<DesktopShell>,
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
            apply_desktop_theme(theme, cx);
            bind_global_keys(cx);
        });

        let app_state = cx.update(|cx| cx.new(|_| AppState::new(store)));
        let app_for_win = app_state.clone();
        let open_task = cx.update(|cx| {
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
        });
        cx.run_until_parked();
        let (handle, shell) = futures::executor::block_on(open_task)
            .expect("open offscreen DesktopShell window");

        let mut harness = Self {
            cx,
            handle,
            shell,
            app_state,
            _tmp: tmp,
        };
        harness.settle_frames();
        harness
    }

    fn settle_frames(&mut self) {
        for _ in 0..4 {
            self.cx
                .update_window(self.handle, |_, window, cx| window.render_frame(cx))
                .expect("render headless frame");
            self.cx.advance_clock(Duration::from_millis(80));
            self.cx.run_until_parked();
        }
        self.cx
            .update_window(self.handle, |_, window, cx| window.render_frame(cx))
            .expect("final headless frame");
    }

    fn park_pointer(&mut self) {
        use gpui_kit::{InputEvent as _, MouseMoveEvent, point};
        self.cx
            .update_window(self.handle, |_, window, cx| {
                window.dispatch_event(
                    MouseMoveEvent {
                        position: point(px(2.0), px(2.0)),
                        ..Default::default()
                    }
                    .to_platform_input(),
                    cx,
                );
                window.render_frame(cx);
            })
            .expect("park pointer");
        self.settle_frames();
    }

    fn click_and_type(&mut self, id: impl Into<ElementId>, text: &str) {
        let id = id.into();
        let val = text.to_owned();
        self.cx
            .update_window(self.handle, |_, window, cx| {
                window.click(id, cx);
                window.input(&val, cx);
                window.render_frame(cx);
            })
            .expect("click and type into element");
        self.settle_frames();
    }

    fn assert_contained_in(&mut self, child_id: &str, parent_id: &str, context: &str) {
        self.settle_frames();
        let c_id = ElementId::Name(child_id.to_owned().into());
        let p_id = ElementId::Name(parent_id.to_owned().into());
        self.cx
            .update_window(self.handle, |_, window, _| {
                let child = window
                    .try_find(c_id)
                    .unwrap_or_else(|| panic!("{context}: missing child `{child_id}`"))
                    .bounds();
                let parent = window
                    .try_find(p_id)
                    .unwrap_or_else(|| panic!("{context}: missing parent `{parent_id}`"))
                    .bounds();
                assert!(
                    child.left() >= parent.left() - px(1.0)
                        && child.right() <= parent.right() + px(1.0)
                        && child.top() >= parent.top() - px(1.0)
                        && child.bottom() <= parent.bottom() + px(1.0),
                    "{context}: `{child_id}` ({child:?}) clipped outside `{parent_id}` ({parent:?})"
                );
            })
            .expect("assert element containment");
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

    fn type_composer_text(&mut self, text: &str) {
        let shell = self.shell.clone();
        let val = text.to_owned();
        self.cx
            .update_window(self.handle, |_, window, cx| {
                let inp = shell.read(cx).composer_input();
                inp.update(cx, |i, cx| {
                    i.set_value("", window, cx);
                    i.focus(window, cx);
                });
                window.input(&val, cx);
                window.render_frame(cx);
            })
            .expect("type offscreen composer text");
        self.settle_frames();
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

    fn scroll_at(&mut self, x: f32, y: f32, delta_y: f32) {
        use gpui_kit::{InputEvent as _, ScrollDelta, ScrollEvent, point};
        self.cx
            .update_window(self.handle, |_, window, cx| {
                window.dispatch_event(
                    ScrollEvent {
                        position: point(px(x), px(y)),
                        delta: ScrollDelta::Pixels(point(px(0.0), px(delta_y))),
                        ..Default::default()
                    }
                    .to_platform_input(),
                    cx,
                );
                window.render_frame(cx);
            })
            .expect("scroll offscreen coordinate");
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
        .find(|t| t.id == "th-ctrl-term")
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
            target_member_handles: Vec::new(),
        });
}

fn seed_sample_providers(store: &mut DesktopStore) {
    store.live_providers.extend([
        GatewayProviderSummary {
            model_limits: Default::default(),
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
            model_limits: Default::default(),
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
            model_limits: Default::default(),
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
    if should_run(&filter, "astra_documents") {
        use qioqio_desktop::domain::{ContextChip, ContextChipKind};
        let mut h = HeadlessHarness::launch(
            size(px(1240.), px(770.)), ThemePreference::Light, PresetId::EmptyFirstRun,
        );
        let dir = h._tmp.path().join("sample-documents");
        std::fs::create_dir(&dir).unwrap();
        let path = dir.join("preview.html");
        let html = r#"<article>
<h1>每周更新</h1>
<p>第 12 期 · 桌面端预览</p>
<h2>工作区</h2>
<p>无需离开当前会话，就能并排阅读文档与代码。</p>
<ul>
<li>源码支持行号、语法高亮与横向滚动。</li>
<li>在右栏打开 <strong>HTML</strong> 或 <strong>Markdown</strong>。</li>
</ul>
<blockquote>本页为离线演示，不会加载外部资源。</blockquote>
<script>throw new Error("not rendered");</script>
</article>"#;
        std::fs::write(&path, html).unwrap();
        h.update_store(|s| {
            s.set_language(LanguagePreference::ZhCn);
            s.add_project_from_path(&dir);
            s.create_thread(None, Some("文档预览".to_owned()));
            s.right_dock_open = true;
            s.right_dock_tab = RightDockTab::Files;
            s.open_file_tree_preview("preview.html");
            s.clear_toasts();
        });
        h.capture_png(&out_dir.join("astra_html.png"));
        h.click("dock-file-preview-toggle");
        h.capture_png(&out_dir.join("astra_main_html.png"));
        h.click("ft-preview-source");
        h.capture_png(&out_dir.join("astra_main_source.png"));
        h.click("dock-file-preview-toggle");
        h.capture_png(&out_dir.join("astra_source.png"));
        h.update_store(|s| s.open_attachment_preview(ContextChip {
            id: "document".into(), label: "preview.html".into(),
            detail: path.display().to_string(), kind: ContextChipKind::File,
        }, None));
        h.capture_png(&out_dir.join("astra_attachment.png"));
        h.click("att-preview-source");
        h.capture_png(&out_dir.join("astra_attachment_source.png"));
    }

    {
        use qioqio_desktop::domain::{
            DiffFile, DiffHunk, DiffLine, DiffLineKind, DiffScope, DiffViewMode, FileChangeStatus,
        };
        for (name, theme, width) in [
            ("white", ThemePreference::Light, 1360.),
            ("dark", ThemePreference::Dark, 1360.),
            ("compact", ThemePreference::Light, 1024.),
        ] {
            if !should_run(&filter, &format!("astra_preview_{name}")) { continue; }
            let mut h = HeadlessHarness::launch(size(px(width), px(760.)), theme, PresetId::IdleWorkspace);
            h.update_store(|s| {
                s.clear_toasts();
                s.set_language(LanguagePreference::ZhCn);
                s.git_branches = vec!["main".into()];
                let thread = s.active_thread_id.clone().unwrap();
                let rows = [
                    (DiffLineKind::Context, Some(17), Some(17), "fn viewport(width: usize) -> usize {"),
                    (DiffLineKind::Removed, Some(18), None, "    let gutter = 80;"),
                    (DiffLineKind::Added, None, Some(18), "    let gutter = 40;"),
                    (DiffLineKind::Added, None, Some(19), "    // Preserve the last column when previewing long lines in a narrow sidebar."),
                    (DiffLineKind::Context, Some(19), Some(20), "    width.saturating_sub(gutter)"),
                    (DiffLineKind::Context, Some(20), Some(21), "}"),
                ];
                s.diffs.insert(thread, vec![DiffFile {
                    id: "wide".into(), path: "src/preview/layout.rs".into(), staged: false,
                    language: "rust".into(), added: 2, removed: 1, checkpoint_turn: None,
                    status: FileChangeStatus::Modified,
                    hunks: vec![DiffHunk {
                        id: "start".into(), staged: false, header: "@@ -17,4 +17,5 @@".into(),
                        lines: rows.into_iter().map(|(kind, old_line, new_line, text)| DiffLine {
                            kind, old_line, new_line, content: text.into(),
                        }).collect(),
                    }],
                }]);
                s.diff_scope = DiffScope::Uncommitted;
                s.diff_view_mode = DiffViewMode::Unified;
                s.right_dock_open = true;
                s.right_dock_tab = RightDockTab::Diff;
                s.selected_diff_file_id = Some("wide".into());
            });
            h.capture_png(&out_dir.join(format!("astra_diff_{name}.png")));
            h.click("diff-mode-split");
            h.capture_png(&out_dir.join(format!("astra_split_{name}.png")));
        }
    }

    if should_run(&filter, "child_native")
        && let Some(binary) = std::env::var_os("QIOQIO_HARNESS_BIN")
    {
        let mut h = HeadlessHarness::launch(
            size(px(1440.), px(900.)),
            ThemePreference::QioQioCream,
            PresetId::IdleWorkspace,
        );
        let dir = h._tmp.path().join("Docs");
        std::fs::create_dir_all(&dir).unwrap();
        h.update_store(|store| {
            store.set_language(LanguagePreference::ZhCn);
            store.add_project_from_path(&dir);
            store.create_thread(None, Some("校对入门指南".to_owned()));
            delegations::native(store, &dir, binary);
            store.sidebar_open = true;
        });
        h.type_composer_text("请核对入门指南的目录和文档索引。");
        h.click("cmp-send-circle");
        let deadline = std::time::Instant::now() + Duration::from_secs(25);
        while !h.update_store(|s| delegations::ready(s)) {
            assert!(
                std::time::Instant::now() < deadline,
                "No delegation progress"
            );
            std::thread::sleep(Duration::from_millis(75));
        }
        let review = h.update_store(|s| delegations::entry(s, "review").unwrap());
        h.click(review);
        h.cx.update_window(h.handle, |_, window, cx| {
            window.input("先核对索引。", cx);
            window.render_frame(cx);
        })
        .unwrap();
        h.click("child-send");
        loop {
            h.settle_frames();
            if h.cx
                .update_window(h.handle, |_, window, _| {
                    window.try_find("child-received").is_some()
                })
                .unwrap()
            {
                break;
            }
            assert!(std::time::Instant::now() < deadline, "No native receipt");
            std::thread::sleep(Duration::from_millis(75));
        }
        h.capture_png(&out_dir.join("04-native-received.png"));
        while h.update_store(|s| s.is_local_session_busy(s.active_thread_id.as_deref().unwrap())) {
            assert!(std::time::Instant::now() < deadline, "Host did not settle");
            std::thread::sleep(Duration::from_millis(75));
        }
        assert!(
            h.cx.update_window(h.handle, |_, window, _| window
                .try_find("child-send")
                .is_none())
                .unwrap()
        );
        h.capture_png(&out_dir.join("05-native-completed.png"));
    }

    if should_run(&filter, "right_dock_single_toggle") {
        let mut h = HeadlessHarness::launch(
            size(px(1024.), px(680.)), ThemePreference::QioQioCream, PresetId::IdleWorkspace,
        );
        h.update_store(|s| {
            s.set_language(LanguagePreference::ZhCn);
            s.dev_mock_mode = true;
            s.toggle_right_dock(RightDockTab::DevPanel);
        });
        h.cx.update_window(h.handle, |_, window, _| {
            assert!(window.try_find("hdr-toggle-right-dock").is_some());
            assert!(window.try_find("dock-tab-close-dev").is_some());
            assert!(window.try_find("dock-close").is_none());
        }).unwrap();
        h.capture_png(&out_dir.join("right-dock-single-toggle.png"));
    }

    if should_run(&filter, "child_demo_transcript") {
        for (theme, name, width, height, language) in [
            (ThemePreference::QioQioCream, "cream", 1440., 900., LanguagePreference::ZhCn),
            (ThemePreference::QioQioMidnight, "midnight", 1440., 900., LanguagePreference::ZhCn),
            (ThemePreference::QioQioCream, "narrow-cream", 1024., 680., LanguagePreference::ZhCn),
            (ThemePreference::QioQioMidnight, "narrow-midnight", 1024., 680., LanguagePreference::EnUs),
        ] {
            let mut h =
                HeadlessHarness::launch(size(px(width), px(height)), theme, PresetId::IdleWorkspace);
            let status_row = h.update_store(|s| {
                s.set_language(language);
                if width < 1200. {
                    s.set_ui_font_size(20.);
                    s.create_thread(None, Some("Documentation Demo".to_owned()));
                }
                s.dev_mock_mode = true;
                s.inject_tool_call(ToolKind::SubAgent, ToolStatus::Success);
                s.active_timeline().iter().find_map(|item| match item {
                    TimelineItem::AssistantTurn { id, work_log, .. } => work_log.iter()
                        .find(|entry| entry.id.starts_with("inj-tool-child-demo-"))
                        .map(|entry| ElementId::Name(format!("child-open-status-{id}-{}", entry.id).into())),
                    _ => None,
                }).unwrap()
            });
            h.settle_frames();
            if width < 1200. {
                h.capture_png(&out_dir.join(format!("child-demo-trigger-{name}.png")));
            }
            h.click(status_row);
            h.settle_frames();
            h.capture_png(&out_dir.join(format!("child-demo-transcript-{name}.png")));
            if width < 1200. {
                h.click("dock-child-view-toggle");
                h.settle_frames();
                h.capture_png(&out_dir.join(format!("child-demo-expanded-{name}.png")));
            }
        }
    }

    if should_run(&filter, "child_conversations") {
        for (theme, name) in [
            (ThemePreference::QioQioCream, "cream"),
            (ThemePreference::QioQioMidnight, "midnight"),
        ] {
            let mut h =
                HeadlessHarness::launch(size(px(1440.), px(900.)), theme, PresetId::IdleWorkspace);
            let dir = h._tmp.path().join("Docs");
            std::fs::create_dir_all(&dir).unwrap();
            h.update_store(|store| {
                store.set_language(LanguagePreference::ZhCn);
                store.add_project_from_path(&dir);
                store.create_thread(None, Some("整理产品文档".to_owned()));
                delegations::configure(store, &dir);
                store.sidebar_open = true;
            });
            h.type_composer_text("请整理新版产品文档，先核对入门指南和术语表。");
            h.click("cmp-send-circle");
            for _ in 0..50 {
                if h.update_store(|s| delegations::entry(s, "legacy").is_some()) {
                    break;
                }
                std::thread::sleep(Duration::from_millis(30));
            }
            h.type_composer_text("主会话草稿：补充一份发布清单");
            let index = h.update_store(|s| delegations::entry(s, "index").unwrap());
            let legacy = h.update_store(|s| delegations::entry(s, "legacy").unwrap());
            h.capture_png(&out_dir.join(format!("01-parent-{name}.png")));
            h.click(index.clone());
            h.cx.update_window(h.handle, |_, window, cx| {
                window.input("请把快速开始放在安装说明之后，保留原有章节编号。", cx);
                window.render_frame(cx);
            })
            .unwrap();
            h.settle_frames();
            h.click("child-send");
            for _ in 0..30 {
                h.settle_frames();
                if h.cx
                    .update_window(h.handle, |_, window, _| {
                        window.try_find("child-received").is_some()
                    })
                    .unwrap()
                {
                    break;
                }
                std::thread::sleep(Duration::from_millis(30));
            }
            assert!(
                h.cx.update_window(h.handle, |_, window, _| window
                    .try_find("child-received")
                    .is_some())
                    .unwrap()
            );
            let second = h.update_store(|s| s.active_timeline().iter().find_map(|item| match item {
                TimelineItem::AssistantTurn { id, work_log, .. } if work_log.iter().any(|e| e.id == "terms") =>
                    Some(format!("ctx-item-dock-add-child-{id}-terms")),
                _ => None,
            }).unwrap());
            h.click("dock-add-tab");
            h.capture_png(&out_dir.join(format!("06-dock-menu-{name}.png")));
            h.click(ElementId::Name(second.into()));
            h.click(index.clone());
            for _ in 0..5 {
                std::thread::sleep(Duration::from_millis(60));
                h.settle_frames();
            }
            h.capture_png(&out_dir.join(format!("02-child-{name}.png")));
            h.click("hdr-toggle-right-dock");
            h.click(legacy);
            h.capture_png(&out_dir.join(format!("03-log-{name}.png")));
            h.click("dock-child-view-toggle");
            h.capture_png(&out_dir.join(format!("04-child-expanded-{name}.png")));
        }
    }

    if should_run(&filter, "ui_approved_draft") {
        let mut h = HeadlessHarness::launch(
            size(px(1120.0), px(770.0)),
            ThemePreference::QioQioCream,
            PresetId::IdleWorkspace,
        );
        let original = h.update_store(|store| {
            store.toasts.clear();
            store.sidebar_open = true;
            store.active_thread_id.clone().expect("original thread")
        });
        let draft = "A 会话草稿：不要带到新会话";
        h.type_composer_text(draft);
        let attachment = h._tmp.path().join("draft-scope.txt");
        std::fs::write(&attachment, "fixture attachment").expect("write fixture attachment");
        h.update_store(|store| assert_eq!(store.add_composer_files(&[attachment]), 1));
        h.click("sb-new-thread");
        let read_input = |h: &mut HeadlessHarness| {
            let shell = h.shell.clone();
            h.cx.update(|cx| shell.read(cx).composer_input().read(cx).value().to_string())
        };
        assert!(read_input(&mut h).is_empty(), "new conversation inherited the previous draft");
        let second = h.update_store(|store| {
            assert_ne!(store.active_thread_id.as_deref(), Some(original.as_str()));
            assert!(store.composer_chips.is_empty(), "previous conversation attachment leaked");
            store.active_thread_id.clone().expect("second thread")
        });
        let second_draft = "B 会话独立草稿";
        h.type_composer_text(second_draft);
        h.update_store(|store| store.select_thread(&original));
        assert_eq!(read_input(&mut h), draft);
        h.update_store(|store| {
            assert_eq!(store.composer_chips.len(), 1);
            assert!(store.composer_chips[0].label.contains("draft-scope.txt"));
        });
        let delayed_attachment = h._tmp.path().join("late-picker.txt");
        std::fs::write(&delayed_attachment, "delayed file picker fixture").expect("write fixture");
        h.update_store(|store| {
            assert_eq!(store.add_composer_files_for_draft(Some(second.clone()), &[delayed_attachment]), 1);
            assert_eq!(store.composer_chips.len(), 1, "late file picker altered session A");
            store.select_thread(&second);
            assert_eq!(store.composer_chips.len(), 1);
            assert_eq!(store.composer_chips[0].label, "late-picker.txt");
        });
        assert_eq!(read_input(&mut h), second_draft);
        h.update_store(|store| store.select_thread(&original));
        h.capture_png(&out_dir.join("approved_thread_draft.png"));
        println!("CHECKED per-thread unsent text and attachment isolation, including a delayed picker");
    }

    if should_run(&filter, "ui_approved_start") {
        let mut h = HeadlessHarness::launch(
            size(px(1024.0), px(720.0)),
            ThemePreference::QioQioCream,
            PresetId::EmptyFirstRun,
        );
        h.update_store(|store| {
            store.toasts.clear();
            store.set_language(LanguagePreference::ZhCn);
        });
        h.capture_png(&out_dir.join("approved_first_use.png"));
    }

    if should_run(&filter, "ui_approved_workspace") {
        let mut h = HeadlessHarness::launch(
            size(px(1140.0), px(770.0)),
            ThemePreference::QioQioCream,
            PresetId::EmptyFirstRun,
        );
        let project = h._tmp.path().join("fixture-repo");
        std::fs::create_dir(&project).expect("create sandbox project");
        let git = |args: &[&str]| {
            assert!(
                std::process::Command::new("git").current_dir(&project)
                    .args(args).status().expect("fixture git command").success()
            );
        };
        git(&["init", "-q", "-b", "fixture"]);
        git(&["-c", "user.name=UI Test", "-c", "user.email=ui@test.invalid", "-c", "commit.gpgsign=false",
              "commit", "-qm", "Fixture", "--allow-empty"]);
        h.update_store(|store| {
            store.toasts.clear();
            store.set_language(LanguagePreference::ZhCn);
            store.add_project_from_path(&project);
            assert_eq!(store.active_workdir().as_deref(), Some(project.as_path()));
            assert_eq!(store.active_project().unwrap().default_branch, "fixture");
        });
        h.click("cmp-branch-badge");
        h.cx.update_window(h.handle, |_, window, _| {
            assert!(window.try_find("cmp-branch-switcher-panel").is_some());
            assert!(window.try_find("cmp-wt-create-new").is_none());
        }).expect("branch menu");
        h.click("cmp-branch-badge");
        h.click("cmp-env-trigger");
        h.cx.update_window(h.handle, |_, window, _| {
            assert!(window.try_find("cmp-wt-create-new").is_some());
        }).expect("separate location menu");
        h.capture_png(&out_dir.join("approved_workspace_target.png"));
        println!("CHECKED real local checkout and separate isolated-worktree action");
    }

    if should_run(&filter, "ui_approved_queue_icons") {
        let mut h = HeadlessHarness::launch(
            size(px(1024.0), px(768.0)),
            ThemePreference::QioQioMidnight,
            PresetId::ActiveStreamingTurn,
        );
        let queue_id = h.update_store(|store| {
            store.toasts.clear();
            store.sidebar_open = false;
            store.set_language(LanguagePreference::ZhCn);
            store.active_queued()[0].id.clone()
        });
        h.type_composer_text("本轮结束后，再补充两个用例。");
        h.capture_png(&out_dir.join("approved_queue_icons.png"));
        let send = ElementId::Name(format!("q-send-{queue_id}").into());
        h.cx.update_window(h.handle, |_, window, cx| {
            window.hover(send, cx);
            window.render_frame(cx);
        }).expect("hover queue interrupt action");
        h.cx.advance_clock(Duration::from_millis(900));
        h.capture_png(&out_dir.join("approved_queue_hover.png"));
        h.click(ElementId::Name(format!("q-rm-{queue_id}").into()));
        let shell = h.shell.clone();
        let draft = h.cx.update(|cx| shell.read(cx).composer_input().read(cx).value().to_string());
        assert!(draft.contains("本轮结束后，再补充两个用例。"));
        assert!(draft.contains("After that"));
        h.update_store(|store| {
            assert!(store.active_queued().is_empty());
            assert!(store.active_thread().unwrap().status.is_active_work());
        });
        println!("CHECKED restore queued message without interrupting or losing current draft");
    }

    if should_run(&filter, "ui_approved_diff_focus") {
        let mut h = HeadlessHarness::launch(
            size(px(1024.0), px(740.0)),
            ThemePreference::QioQioMidnight,
            PresetId::MultiFileDiffAndCheckpoints,
        );
        h.update_store(|store| {
            store.toasts.clear();
            store.right_dock_open = true;
            store.right_dock_tab = RightDockTab::Diff;
        });
        let dock_width = |h: &mut HeadlessHarness| {
            h.cx.update_window(h.handle, |_, window, _| {
                window.find("ws-right-dock").bounds().size.width
            })
            .expect("right dock layout")
        };
        let split_width = dock_width(&mut h);
        let selected_diff = h.update_store(|store| store.selected_diff_file_id.clone());
        h.click("dock-diff-review-toggle");
        assert!(h.update_store(|store| store.diff_review_expanded));
        assert!(
            dock_width(&mut h) > split_width + px(100.0),
            "expanded review should give the diff over 100 extra pixels",
        );
        assert_eq!(
            h.update_store(|store| store.selected_diff_file_id.clone()),
            selected_diff
        );
        h.capture_png(&out_dir.join("approved_diff_focus.png"));
        h.click("dock-diff-review-toggle");
        assert!(!h.update_store(|store| store.diff_review_expanded));
        assert_eq!(dock_width(&mut h), split_width);
        h.click("dock-diff-review-toggle");
        h.click("dock-add-tab");
        h.click("ctx-item-dock-add-tree");
        assert!(h.update_store(|store| {
            store.right_dock_tab == RightDockTab::SessionTree && !store.diff_review_expanded
        }));
        println!("CHECKED diff expands, retains selection, restores split, and leaves Event Tree reachable");
    }

    if should_run(&filter, "ui_approved_recovery") {
        let mut h = HeadlessHarness::launch(
            size(px(1140.0), px(770.0)),
            ThemePreference::QioQioCream,
            PresetId::ErrorRateLimitRecovery,
        );
        h.update_store(|store| store.toasts.clear());
        let details_are_open = |h: &mut HeadlessHarness| {
            h.cx.update_window(h.handle, |_, window, _| {
                window.try_find("err-diagnostics-err-429").is_some()
            }).expect("find error diagnostics")
        };
        assert!(!details_are_open(&mut h));
        h.capture_png(&out_dir.join("approved_recovery.png"));
        h.click("err-details-err-429");
        assert!(details_are_open(&mut h));
        h.click("err-details-err-429");
        assert!(!details_are_open(&mut h));
        println!("CHECKED recovery-first card and reversible diagnostic disclosure");
    }

    if should_run(&filter, "ui_approved_extensions") {
        let mut h = HeadlessHarness::launch(
            size(px(1280.0), px(800.0)),
            ThemePreference::QioQioCream,
            PresetId::IdleWorkspace,
        );
        h.update_store(|store| {
            store.toasts.clear();
            store.primary_mode = PrimaryMode::Integrations;
            store.set_language(LanguagePreference::ZhCn);
        });
        h.capture_png(&out_dir.join("approved_extensions.png"));
    }

    if should_run(&filter, "harness_ui_pass") {
        let mut h = HeadlessHarness::launch(
            size(px(1024.0), px(768.0)),
            ThemePreference::QioQioMidnight,
            PresetId::ActiveStreamingTurn,
        );
        let (initial_thread, queued_before) = h.update_store(|store| {
            store.sidebar_open = false;
            store.toasts.clear();
            store.set_language(LanguagePreference::ZhCn);
            (store.active_thread_id.clone(), store.active_queued().len())
        });
        assert!(initial_thread.is_some());

        h.click("hdr-project-crumb");
        assert_eq!(h.update_store(|store| store.active_thread_id.clone()), initial_thread);

        let follow_up = "补充一个回归测试，等当前任务完成后执行。";
        h.type_composer_text(follow_up);
        h.capture_png(&out_dir.join("midnight_follow_up.png"));
        h.click("cmp-send-circle");
        h.update_store(|store| {
            assert!(store.active_thread().unwrap().status.is_active_work());
            assert_eq!(store.active_queued().len(), queued_before + 1);
            assert_eq!(store.active_queued().last().unwrap().text, follow_up);
        });

        h.click("hdr-new-thread");
        assert_ne!(h.update_store(|store| store.active_thread_id.clone()), initial_thread);
        println!("Checked breadcrumb, queue without interruption, and explicit new thread");
    }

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

    if should_run(&filter, "sidebar_secondary") {
        let mut h = HeadlessHarness::launch(std_size, ThemePreference::Dark, PresetId::IdleWorkspace);
        h.update_store(|s| {
            s.clear_toasts();
            s.set_language(LanguagePreference::ZhCn);
        });
        for (button, name) in [
            ("rail-mode-Settings", "settings"),
            ("sb-assets", "assets"),
            ("sb-schedules", "schedules"),
        ] {
            h.click(button);
            h.cx.advance_clock(Duration::from_millis(300));
            h.capture_png(&out_dir.join(format!("sidebar_{name}.png")));
        }
    }

    if should_run(&filter, "sidebar_home") {
        let mut h = HeadlessHarness::launch(std_size, ThemePreference::Dark, PresetId::IdleWorkspace);
        h.update_store(|s| {
            s.clear_toasts();
            s.set_language(LanguagePreference::ZhCn);
        });
        h.capture_png(&out_dir.join("sidebar_home.png"));
        h.click("sb-projects");
        h.capture_png(&out_dir.join("sidebar_projects_dark.png"));
        h.click("sb-organize-btn");
        h.capture_png(&out_dir.join("sidebar_sort_dark.png"));
        h.click("sb-sort-updated");
        h.click("rail-mode-Workspace");
        h.click("sb-inbox-toggle");
        h.capture_png(&out_dir.join("sidebar_home_folded.png"));
        h.update_store(|s| {
            s.set_language(LanguagePreference::EnUs);
            s.inbox_group_open = true;
            s.sidebar_project_filter = Some("proj-qioqio".into());
            for thread in &mut s.threads {
                thread.status = SessionStatus::Completed;
            }
        });
        h.capture_png(&out_dir.join("sidebar_home_empty_inbox.png"));
    }

    if should_run(&filter, "sidebar_projects") {
        let mut h = HeadlessHarness::launch(
            std_size,
            ThemePreference::QioQioCream,
            PresetId::IdleWorkspace,
        );
        h.update_store(|store| {
            store.clear_toasts();
            store.config.sidebar_organize_mode = qioqio_desktop::domain::SidebarOrganizeMode::ByProject;
        });
        h.capture_png(&out_dir.join("sidebar_projects.png"));
    }

    if should_run(&filter, "light_chat") {
        let mut h = HeadlessHarness::launch(std_size, ThemePreference::Light, PresetId::IdleWorkspace);
        h.capture_png(&out_dir.join("light_chat.png"));
    }

    if should_run(&filter, "night_chat") {
        let mut h = HeadlessHarness::launch(std_size, ThemePreference::Dark, PresetId::IdleWorkspace);
        h.capture_png(&out_dir.join("night_chat.png"));
    }

    let seed_summary_demo = |store: &mut DesktopStore| {
        store.toasts.clear();
        let Some(tid) = store.active_thread_id.clone() else {
            return;
        };
        let proj_id = store
            .active_project()
            .map(|p| p.id.clone())
            .unwrap_or_default();
        let now_ms = chrono::Utc::now().timestamp_millis();
        store.thread_tasks.insert(
            tid.clone(),
            vec![
                ThreadTaskItem {
                    id: "demo-t-1".into(),
                    thread_id: tid.clone(),
                    title: "实现自适应摘要面板与动画过渡".into(),
                    status: TaskStepStatus::InProgress,
                    source: TaskSource::NativePlan,
                    detail: "crates/desktop/src/ui/summary_panel".into(),
                    updated_at_ms: now_ms,
                },
                ThreadTaskItem {
                    id: "demo-t-2".into(),
                    thread_id: tid.clone(),
                    title: "补充四主题视觉回归与防遮挡校验".into(),
                    status: TaskStepStatus::Pending,
                    source: TaskSource::NativePlan,
                    detail: String::new(),
                    updated_at_ms: now_ms,
                },
                ThreadTaskItem {
                    id: "demo-t-2b".into(),
                    thread_id: tid.clone(),
                    title: "接入 qioqiod 客户端单写者租约心跳".into(),
                    status: TaskStepStatus::Pending,
                    source: TaskSource::NativePlan,
                    detail: String::new(),
                    updated_at_ms: now_ms,
                },
                ThreadTaskItem {
                    id: "demo-t-2c".into(),
                    thread_id: tid.clone(),
                    title: "整理交付报告并校验 CLI 兼容".into(),
                    status: TaskStepStatus::Pending,
                    source: TaskSource::NativePlan,
                    detail: String::new(),
                    updated_at_ms: now_ms,
                },
                ThreadTaskItem {
                    id: "demo-t-3".into(),
                    thread_id: tid.clone(),
                    title: "同步 qioqiod 后台定时调度循环".into(),
                    status: TaskStepStatus::Completed,
                    source: TaskSource::NativePlan,
                    detail: String::new(),
                    updated_at_ms: now_ms,
                },
            ],
        );
        store.thread_milestones.insert(
            tid.clone(),
            vec![
                ThreadMilestone {
                    id: "demo-m-1".into(),
                    thread_id: tid.clone(),
                    title: "qioqiod Schedule 协议就绪".into(),
                    status: MilestoneStatus::Reached,
                    source: MilestoneSource::Agent,
                    checkpoint_git_ref: None,
                    reached_at_ms: Some(now_ms - 180_000),
                },
                ThreadMilestone {
                    id: "demo-m-2".into(),
                    thread_id: tid.clone(),
                    title: "Desktop 三态摘要与弹窗联调".into(),
                    status: MilestoneStatus::Active,
                    source: MilestoneSource::Agent,
                    checkpoint_git_ref: None,
                    reached_at_ms: None,
                },
                ThreadMilestone {
                    id: "demo-m-3".into(),
                    thread_id: tid.clone(),
                    title: "全仓 Gate 与截图验收".into(),
                    status: MilestoneStatus::Planned,
                    source: MilestoneSource::User,
                    checkpoint_git_ref: None,
                    reached_at_ms: None,
                },
            ],
        );
        store.scheduled_tasks = vec![
            ScheduledTask {
                id: "demo-sched-1".into(),
                project_id: proj_id.clone(),
                project_root: None,
                thread_id: Some(tid.clone()),
                session_dir: None,
                session_mode: None,
                title: "每 30 分钟巡检构建与测试".into(),
                prompt: "运行 cargo test 并汇总潜在回归".into(),
                trigger: ScheduleTrigger::Interval { every_secs: 1800 },
                work_mode: ScheduleWorkMode::Act,
                enabled: true,
                tz_offset_secs: 8 * 3600,
                next_run_at_ms: Some(now_ms + 12 * 60_000),
                last_run_at_ms: Some(now_ms - 18 * 60_000),
                active_run_id: None,
                last_status: ScheduleRunStatus::Succeeded,
                last_error: None,
                run_count: 3,
                max_runs: None,
                model: None,
                provider: None,
                profile: None,
                executor: None,
                max_retries: 0,
                retry_count: 0,
                retry_backoff_secs: None,
                webhook_url: None,
                created_at_ms: now_ms - 7_200_000,
                updated_at_ms: now_ms - 18 * 60_000,
            },
            ScheduledTask {
                id: "demo-sched-2".into(),
                project_id: proj_id.clone(),
                project_root: None,
                thread_id: None,
                session_dir: None,
                session_mode: None,
                title: "工作日早 09:00 依赖安全审计".into(),
                prompt: "检查依赖更新并生成简报".into(),
                trigger: ScheduleTrigger::Cron {
                    expr: "0 9 * * 1-5".into(),
                },
                work_mode: ScheduleWorkMode::Plan,
                enabled: true,
                tz_offset_secs: 8 * 3600,
                next_run_at_ms: Some(now_ms + 8 * 3_600_000),
                last_run_at_ms: None,
                active_run_id: None,
                last_status: ScheduleRunStatus::Idle,
                last_error: None,
                run_count: 0,
                max_runs: None,
                model: None,
                provider: None,
                profile: None,
                executor: None,
                max_retries: 0,
                retry_count: 0,
                retry_backoff_secs: None,
                webhook_url: None,
                created_at_ms: now_ms - 3_600_000,
                updated_at_ms: now_ms - 3_600_000,
            },
            ScheduledTask {
                id: "demo-sched-3".into(),
                project_id: proj_id,
                project_root: None,
                thread_id: Some(tid),
                session_dir: None,
                session_mode: None,
                title: "每 2 小时同步远端分支差异".into(),
                prompt: "检查上游主分支变更并汇总冲突风险".into(),
                trigger: ScheduleTrigger::Interval { every_secs: 7200 },
                work_mode: ScheduleWorkMode::Plan,
                enabled: true,
                tz_offset_secs: 8 * 3600,
                next_run_at_ms: Some(now_ms + 2 * 3_600_000),
                last_run_at_ms: None,
                active_run_id: None,
                last_status: ScheduleRunStatus::Idle,
                last_error: None,
                run_count: 0,
                max_runs: None,
                model: None,
                provider: None,
                profile: None,
                executor: None,
                max_retries: 0,
                retry_count: 0,
                retry_backoff_secs: None,
                webhook_url: None,
                created_at_ms: now_ms - 1_800_000,
                updated_at_ms: now_ms - 1_800_000,
            },
        ];
    };

    for (shot, theme) in [
        ("summary_cream_expanded", ThemePreference::QioQioCream),
        ("summary_midnight_expanded", ThemePreference::QioQioMidnight),
        ("summary_light_expanded", ThemePreference::Light),
        ("summary_night_expanded", ThemePreference::Dark),
    ] {
        if should_run(&filter, shot) {
            let mut h = HeadlessHarness::launch(std_size, theme, PresetId::IdleWorkspace);
            h.update_store(seed_summary_demo);
            h.capture_png(&out_dir.join(format!("{shot}.png")));
        }
    }

    if should_run(&filter, "summary_cream_pill") {
        let mut h = HeadlessHarness::launch(
            std_size,
            ThemePreference::QioQioCream,
            PresetId::IdleWorkspace,
        );
        h.update_store(|s| {
            seed_summary_demo(s);
            s.set_summary_panel_mode(SummaryPanelMode::Pill);
        });
        h.capture_png(&out_dir.join("summary_cream_pill.png"));
    }

    if should_run(&filter, "schedule_interactions") {
        let mut h = HeadlessHarness::launch(
            size(px(1392.0), px(810.0)),
            ThemePreference::Light,
            PresetId::IdleWorkspace,
        );
        h.update_store(|s| {
            s.set_language(LanguagePreference::ZhCn);
            seed_summary_demo(s);
            let task = &mut s.scheduled_tasks[1];
            task.enabled = false;
            task.last_status = ScheduleRunStatus::Failed;
            task.last_error = Some("项目目录已移动。请检查工作区路径后再运行。".into());
            task.last_run_at_ms = Some(chrono::Utc::now().timestamp_millis() - 3_600_000);
            // The headless clock advances past the scheduler's database refresh.
            for task in std::mem::take(&mut s.scheduled_tasks) {
                s.upsert_local_schedule(task);
            }
            s.open_schedules_page();
        });
        for (name, steps) in [
            ("plans", &[][..]),
            ("notices", &["sched-notices-menu"]),
            ("run", &["sched-notices-menu", "sched-row-run-demo-sched-1"]),
            ("error", &["sched-run-cancel", "sched-error-demo-sched-2"]),
            (
                "menu",
                &["sched-error-close", "sched-row-menu-demo-sched-3"],
            ),
            ("delete", &["ctx-item-schedule-delete"]),
            ("edit", &["sched-delete-cancel", "sched-title-demo-sched-1"]),
            ("advanced", &["sched-advanced", "sched-kind-cron"]),
        ] {
            for step in steps {
                h.click(*step);
            }
            h.capture_png(&out_dir.join(format!("schedules_{name}.png")));
        }

        let mut small = HeadlessHarness::launch(
            size(px(920.), px(680.)),
            ThemePreference::QioQioMidnight,
            PresetId::IdleWorkspace,
        );
        small.update_store(|s| {
            seed_summary_demo(s);
            s.set_language(LanguagePreference::EnUs);
            s.set_ui_font_size(20.);
            s.open_schedules_page();
        });
        small.capture_png(&out_dir.join("schedules_compact.png"));
        small.click("sched-new-manual");
        small.capture_png(&out_dir.join("schedules_compact_editor.png"));
    }

    if should_run(&filter, "schedule_redesign_plans") {
        let mut h = HeadlessHarness::launch(
            std_size,
            ThemePreference::QioQioMidnight,
            PresetId::IdleWorkspace,
        );
        h.update_store(|s| {
            s.set_language(qioqio_desktop::i18n::LanguagePreference::ZhCn);
            seed_summary_demo(s);
            s.http_client.configure_gateway(Some(
                qioqio_desktop::infra::http_client::GatewayEndpointConfig::loopback(0, None),
            ));
            s.schedule_receipts_waiting = 1;
            s.open_schedules_page();
        });
        h.capture_png(&out_dir.join("schedule_redesign_plans.png"));
    }

    if should_run(&filter, "schedule_redesign_create") {
        let mut h = HeadlessHarness::launch(
            size(px(1024.0), px(680.0)),
            ThemePreference::QioQioCream,
            PresetId::IdleWorkspace,
        );
        h.update_store(|s| {
            s.set_language(qioqio_desktop::i18n::LanguagePreference::ZhCn);
            seed_summary_demo(s);
            s.open_schedule_editor(None);
        });
        h.capture_png(&out_dir.join("schedule_redesign_create.png"));
    }

    if should_run(&filter, "schedule_redesign_history") {
        let mut h = HeadlessHarness::launch(
            std_size,
            ThemePreference::QioQioCream,
            PresetId::IdleWorkspace,
        );
        h.update_store(|s| {
            s.set_language(qioqio_desktop::i18n::LanguagePreference::ZhCn);
            seed_summary_demo(s);
            let now = chrono::Utc::now().timestamp_millis();
            s.schedule_local_recent_runs.push(qioqio_desktop::domain::ScheduleRunRecord {
                id: "sample-receipt".into(),
                schedule_id: "demo-sched-1".into(),
                started_at_ms: now - 20_000,
                finished_at_ms: Some(now - 14_000),
                status: qioqio_desktop::domain::ScheduleRunStatus::Succeeded,
                executor: "Desktop".into(),
                trigger_origin: None,
                summary: Some("示例：测试完成，未发现回归。".into()),
                error: None,
            });
            s.schedule_local_recent_runs.push(qioqio_desktop::domain::ScheduleRunRecord {
                id: "sample-failure".into(),
                schedule_id: "demo-sched-2".into(),
                started_at_ms: now - 8_000,
                finished_at_ms: Some(now - 4_000),
                status: qioqio_desktop::domain::ScheduleRunStatus::Failed,
                executor: "desktop".into(),
                trigger_origin: None,
                summary: None,
                error: Some("示例：项目目录已移动。请检查工作区路径后再运行。".into()),
            });
            s.open_schedules_page();
        });
        h.click("schedule-history-tab");
        h.click("sched-run-details-sample-failure");
        h.capture_png(&out_dir.join("schedule_redesign_history.png"));
        h.click("schedule-list-tab");
        h.click("sched-row-history-demo-sched-2");
        h.click("sched-run-details-sample-failure");
        h.capture_png(&out_dir.join("schedule_plan_history.png"));
    }

    if should_run(&filter, "summary_schedule_editor") {
        let mut h = HeadlessHarness::launch(
            std_size,
            ThemePreference::QioQioCream,
            PresetId::IdleWorkspace,
        );
        h.update_store(|s| {
            seed_summary_demo(s);
            s.open_schedule_editor(None);
        });
        h.capture_png(&out_dir.join("summary_schedule_editor.png"));
    }

    if should_run(&filter, "summary_cream_minimal") {
        let mut h = HeadlessHarness::launch(
            std_size,
            ThemePreference::QioQioCream,
            PresetId::IdleWorkspace,
        );
        h.update_store(|s| {
            s.toasts.clear();
            // Clear checkpoints & tasks/schedules so ONLY Diff has data (Codex minimal parity)
            if let Some(tid) = s.active_thread_id.clone() {
                if let Some(items) = s.timelines.get_mut(&tid) {
                    items.retain(|i| !matches!(i, TimelineItem::CheckpointMarker { .. }));
                }
                s.thread_tasks.remove(&tid);
                s.thread_milestones.remove(&tid);
            }
            s.scheduled_tasks.clear();
        });
        h.capture_png(&out_dir.join("summary_cream_minimal.png"));
    }

    for (shot, theme) in [
        ("summary_worktree_cream", ThemePreference::QioQioCream),
        ("summary_worktree_midnight", ThemePreference::QioQioMidnight),
    ] {
        if should_run(&filter, shot) {
            let mut h = HeadlessHarness::launch(std_size, theme, PresetId::IdleWorkspace);
            h.update_store(|s| {
                seed_summary_demo(s);
                if let Some(tid) = s.active_thread_id.clone()
                    && let Some(t) = s.threads.iter_mut().find(|t| t.id == tid)
                {
                    t.workspace_strategy =
                        qioqio_desktop::domain::WorkspaceStrategy::Worktree {
                            branch: "feat/summary-panel".into(),
                            path: "/home/hunter/.qioqio/worktrees/qioqio-harness/feat-summary-panel"
                                .into(),
                        };
                }
            });
            h.capture_png(&out_dir.join(format!("{shot}.png")));
        }
    }

    let seed_worktree_switcher_demo = |store: &mut DesktopStore| {
        store.toasts.clear();
        store.primary_mode = PrimaryMode::Workspace;
        store.create_thread(None, Some("New thread".into()));
        if let Some(p) = store.projects.first_mut() {
            p.name = "qioqio-harness".into();
            p.root_path = "/data/git/qioqio-harness".into();
            p.default_branch = "main".into();
        }
        store.git_branches = vec![
            "main".into(),
            "feat/worktree-switcher".into(),
            "feat/summary-panel".into(),
            "fix/compact-bounds".into(),
            "release/v0.12".into(),
        ];
        store.git_worktrees = vec![
            qioqio_desktop::infra::git::GitWorktreeInfo {
                path: PathBuf::from("/data/git/qioqio-harness"),
                branch: Some("main".into()),
                head_sha: "abc1234".into(),
                is_main: true,
                is_detached: false,
                is_locked: false,
                prunable: false,
            },
            qioqio_desktop::infra::git::GitWorktreeInfo {
                path: PathBuf::from("/home/hunter/.qioqio/worktrees/qioqio-harness/feat-summary-panel"),
                branch: Some("feat/summary-panel".into()),
                head_sha: "def5678".into(),
                is_main: false,
                is_detached: false,
                is_locked: false,
                prunable: false,
            },
            qioqio_desktop::infra::git::GitWorktreeInfo {
                path: PathBuf::from("/home/hunter/.qioqio/worktrees/qioqio-harness/qioqio-wt-cli-delta"),
                branch: Some("qioqio/wt-cli-delta".into()),
                head_sha: "9876543".into(),
                is_main: false,
                is_detached: false,
                is_locked: false,
                prunable: false,
            },
        ];
    };

    if should_run(&filter, "worktree_shelf_cream") {
        let mut h = HeadlessHarness::launch(
            std_size,
            ThemePreference::QioQioCream,
            PresetId::IdleWorkspace,
        );
        h.update_store(seed_worktree_switcher_demo);
        h.capture_png(&out_dir.join("worktree_shelf_cream.png"));
    }

    if should_run(&filter, "worktree_shelf_light") {
        let mut h = HeadlessHarness::launch(
            std_size,
            ThemePreference::Light,
            PresetId::IdleWorkspace,
        );
        h.update_store(seed_worktree_switcher_demo);
        h.capture_png(&out_dir.join("worktree_shelf_light.png"));
    }

    for (shot, theme) in [
        ("worktree_switcher_cream", ThemePreference::QioQioCream),
        ("worktree_switcher_midnight", ThemePreference::QioQioMidnight),
        ("worktree_switcher_light", ThemePreference::Light),
        ("worktree_switcher_night", ThemePreference::Dark),
    ] {
        if should_run(&filter, shot) {
            let mut h = HeadlessHarness::launch(std_size, theme, PresetId::IdleWorkspace);
            h.update_store(seed_worktree_switcher_demo);
            h.click("cmp-branch-badge");
            h.capture_png(&out_dir.join(format!("{shot}.png")));
        }
    }

    for (shot, theme) in [
        ("worktree_active_cream", ThemePreference::QioQioCream),
        ("worktree_active_light", ThemePreference::Light),
    ] {
        if should_run(&filter, shot) {
            let mut h = HeadlessHarness::launch(std_size, theme, PresetId::IdleWorkspace);
            h.update_store(|s| {
                seed_worktree_switcher_demo(s);
                let live_linked =
                    qioqio_desktop::infra::git::git_list_worktrees(std::path::Path::new(
                        "/data/git/qioqio-harness",
                    ))
                    .into_iter()
                    .find(|wt| !wt.is_main && wt.path.is_dir());
                if let Some(tid) = s.active_thread_id.clone()
                    && let Some(t) = s.threads.iter_mut().find(|t| t.id == tid)
                {
                    if let Some(wt) = live_linked {
                        t.workspace_strategy =
                            qioqio_desktop::domain::WorkspaceStrategy::Worktree {
                                branch: wt.branch.unwrap_or_else(|| "qioqio/wt-active".into()),
                                path: wt.path.display().to_string(),
                            };
                    } else {
                        t.workspace_strategy =
                            qioqio_desktop::domain::WorkspaceStrategy::Worktree {
                                branch: "feat/summary-panel".into(),
                                path: "/home/hunter/.qioqio/worktrees/qioqio-harness/feat-summary-panel"
                                    .into(),
                            };
                    }
                }
            });
            h.click("cmp-branch-badge");
            h.capture_png(&out_dir.join(format!("{shot}.png")));
        }
    }

    for (shot, theme) in [
        ("consistency_modal_simplified_cream", ThemePreference::QioQioCream),
        ("consistency_modal_simplified_midnight", ThemePreference::QioQioMidnight),
    ] {
        if should_run(&filter, shot) {
            let mut h = HeadlessHarness::launch(std_size, theme, PresetId::IdleWorkspace);
            h.update_store(|s| {
                use qioqio_desktop::infra::version_consistency::{
                    ComponentConsistencyStatus, ComponentIdentityCheck, RuntimeComponent,
                    RuntimeConsistencyReport,
                };
                s.toasts.clear();
                let rep = RuntimeConsistencyReport {
                    checked_at: "17:08:00".to_owned(),
                    workspace_root: Some(PathBuf::from("/data/git/qioqio-harness")),
                    desktop: ComponentIdentityCheck {
                        component: RuntimeComponent::Desktop,
                        status: ComponentConsistencyStatus::Consistent,
                        expected_fp: "b81ca0e200000000".to_owned(),
                        actual_fp: Some("b81ca0e200000000".to_owned()),
                        expected_profile: "debug".to_owned(),
                        actual_profile: Some("debug".to_owned()),
                        running_pid: Some(1001),
                        binary_path: Some(PathBuf::from("/data/cargo-target/debug/qioqio-desktop")),
                        suggested_binary_path: None,
                        detail: "consistent".to_owned(),
                    },
                    cli: ComponentIdentityCheck {
                        component: RuntimeComponent::Cli,
                        status: ComponentConsistencyStatus::StaleBinary,
                        expected_fp: "e56693f000000000".to_owned(),
                        actual_fp: Some("52c3ea0c00000000".to_owned()),
                        expected_profile: "debug".to_owned(),
                        actual_profile: Some("debug".to_owned()),
                        running_pid: None,
                        binary_path: Some(PathBuf::from("/data/cargo-target/debug/qioqio-harness")),
                        suggested_binary_path: None,
                        detail: "stale CLI".to_owned(),
                    },
                    daemon: ComponentIdentityCheck {
                        component: RuntimeComponent::Daemon,
                        status: ComponentConsistencyStatus::NotRunning,
                        expected_fp: "57dec7f400000000".to_owned(),
                        actual_fp: Some("57dec7f400000000".to_owned()),
                        expected_profile: "debug".to_owned(),
                        actual_profile: Some("debug".to_owned()),
                        running_pid: None,
                        binary_path: Some(PathBuf::from("/data/cargo-target/debug/qioqiod")),
                        suggested_binary_path: None,
                        detail: "stopped".to_owned(),
                    },
                };
                s.runtime_consistency_auto_attempted_sig = Some(rep.mismatch_signature());
                s.runtime_consistency_last_error =
                    Some("cargo build -p qioqio-cli failed (exit code 101)".to_owned());
                s.runtime_consistency = Some(rep);
            });
            h.capture_png(&out_dir.join(format!("{shot}.png")));
        }
    }

    if should_run(&filter, "settings_env_consistency_cream") {
        let mut h = HeadlessHarness::launch(
            std_size,
            ThemePreference::QioQioCream,
            PresetId::IdleWorkspace,
        );
        h.update_store(|s| {
            use qioqio_desktop::infra::version_consistency::{
                ComponentConsistencyStatus, ComponentIdentityCheck, RuntimeComponent,
                RuntimeConsistencyReport,
            };
            s.toasts.clear();
            s.primary_mode = PrimaryMode::Settings;
            s.settings_tab = qioqio_desktop::state::SettingsTab::Environment;
            let rep = RuntimeConsistencyReport {
                checked_at: "17:08:00".to_owned(),
                workspace_root: Some(PathBuf::from("/data/git/qioqio-harness")),
                desktop: ComponentIdentityCheck {
                    component: RuntimeComponent::Desktop,
                    status: ComponentConsistencyStatus::Consistent,
                    expected_fp: "b81ca0e200000000".to_owned(),
                    actual_fp: Some("b81ca0e200000000".to_owned()),
                    expected_profile: "debug".to_owned(),
                    actual_profile: Some("debug".to_owned()),
                    running_pid: Some(1001),
                    binary_path: Some(PathBuf::from("/data/cargo-target/debug/qioqio-desktop")),
                    suggested_binary_path: None,
                    detail: "consistent".to_owned(),
                },
                cli: ComponentIdentityCheck {
                    component: RuntimeComponent::Cli,
                    status: ComponentConsistencyStatus::StaleBinary,
                    expected_fp: "e56693f000000000".to_owned(),
                    actual_fp: Some("52c3ea0c00000000".to_owned()),
                    expected_profile: "debug".to_owned(),
                    actual_profile: Some("debug".to_owned()),
                    running_pid: None,
                    binary_path: Some(PathBuf::from("/data/cargo-target/debug/qioqio-harness")),
                    suggested_binary_path: None,
                    detail: "stale CLI".to_owned(),
                },
                daemon: ComponentIdentityCheck {
                    component: RuntimeComponent::Daemon,
                    status: ComponentConsistencyStatus::NotRunning,
                    expected_fp: "57dec7f400000000".to_owned(),
                    actual_fp: Some("57dec7f400000000".to_owned()),
                    expected_profile: "debug".to_owned(),
                    actual_profile: Some("debug".to_owned()),
                    running_pid: None,
                    binary_path: Some(PathBuf::from("/data/cargo-target/debug/qioqiod")),
                    suggested_binary_path: None,
                    detail: "stopped".to_owned(),
                },
            };
            s.runtime_consistency_dismissed_sig = Some(rep.mismatch_signature());
            s.runtime_consistency = Some(rep);
        });
        h.capture_png(&out_dir.join("settings_env_consistency_cream.png"));
    }

    if should_run(&filter, "worktree_settings_cream") {
        let mut h = HeadlessHarness::launch(
            std_size,
            ThemePreference::QioQioCream,
            PresetId::IdleWorkspace,
        );
        h.update_store(|s| {
            seed_worktree_switcher_demo(s);
            s.primary_mode = PrimaryMode::Settings;
            s.settings_tab = qioqio_desktop::state::SettingsTab::GitWorktrees;
        });
        h.capture_png(&out_dir.join("worktree_settings_cream.png"));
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

    if should_run(&filter, "right_dock_white_contrast") {
        let viewport = size(px(1120.0), px(720.0));
        for (name, theme) in [
            ("white", ThemePreference::Light),
            ("cream", ThemePreference::QioQioCream),
            ("dark", ThemePreference::Dark),
            ("midnight", ThemePreference::QioQioMidnight),
        ] {
            let mut h = HeadlessHarness::launch(
                viewport,
                theme,
                PresetId::IdleWorkspace,
            );
            h.update_store(|s| {
                s.clear_toasts();
                s.runtime_consistency = None;
                s.set_language(LanguagePreference::ZhCn);
                s.dev_mock_mode = true;
                s.right_dock_open = true;
                s.right_dock_tab = RightDockTab::Files;
                s.workspace_files.clear();
            });
            h.click("dock-add-tab");
            h.click("ctx-item-dock-add-dev");
            h.click("dock-tab-files");

            let sample = |h: &mut HeadlessHarness, hover: &'static str| {
                h.cx.update_window(h.handle, |_, window, cx| window.hover(hover, cx))
                    .expect("hover without activating the tab");
                h.settle_frames();
                let (close, tab) = h.cx.update_window(h.handle, |_, window, _| {
                    (window.find("dock-tab-close-files").bounds(), window.find("dock-tab-files").bounds())
                }).expect("locate the close target and its tab");
                let img = h.cx.capture_screenshot(h.handle).expect("capture close state");
                let x = (f32::from(close.center().x) * img.width() as f32 / f32::from(viewport.width)) as u32;
                let y = ((f32::from(close.top()) + 4.) * img.height() as f32 / f32::from(viewport.height)) as u32;
                (close, tab, img.get_pixel(x, y).0)
            };
            let rest = sample(&mut h, "dock-add-tab");
            h.capture_png(&out_dir.join(format!("{name}_tabs_rest.png")));
            let hover = sample(&mut h, "dock-tab-close-files");
            h.capture_png(&out_dir.join(format!("{name}_tabs_hover.png")));
            let leave = sample(&mut h, "dock-add-tab");
            assert_eq!((rest.0, rest.1), (hover.0, hover.1), "{name}: hover moves target");
            assert_eq!(rest, leave, "{name}: close stays visually active after leaving");
            let delta = rest.2[..3].iter().zip(hover.2).map(|(a, b)| a.abs_diff(b)).max().unwrap();
            assert!(delta >= 16, "{name}: close hover too faint: {:?} -> {:?}", rest.2, hover.2);
        }
    }

    if should_run(&filter, "right_dock_label_fit") {
        let mut h = HeadlessHarness::launch(
            size(px(1120.0), px(720.0)),
            ThemePreference::QioQioCream,
            PresetId::IdleWorkspace,
        );
        h.update_store(|s| {
            s.clear_toasts();
            s.runtime_consistency = None;
            s.set_language(LanguagePreference::ZhCn);
            s.dev_mock_mode = true;
            s.right_dock_open = true;
            s.right_dock_tab = RightDockTab::Files;
            s.workspace_files.clear();
        });
        h.capture_png(&out_dir.join("right_dock_single_tab_fit.png"));
        h.click("dock-add-tab");
        h.click("ctx-item-dock-add-dev");
        h.click("dock-tab-files");
        h.capture_png(&out_dir.join("right_dock_two_tabs_fit.png"));
        h.click("dock-tab-close-dev");
        h.click("dock-tab-close-files");
        h.update_store(|s| {
            s.set_theme_mode(ThemePreference::QioQioMidnight);
            s.open_file_tree_preview("QioQio-全仓UI组件审计.md");
        });
        h.capture_png(&out_dir.join("right_dock_tabs_dark_file.png"));
    }

    if should_run(&filter, "quick_search_compact") {
        let mut h = HeadlessHarness::launch(
            size(px(480.0), px(440.0)),
            ThemePreference::QioQioCream,
            PresetId::IdleWorkspace,
        );
        h.update_store(|s| {
            s.clear_toasts();
            s.set_language(LanguagePreference::ZhCn);
        });
        h.click("sb-search-toggle");
        // Compare settled surfaces rather than capturing the translucent entrance.
        h.cx.advance_clock(Duration::from_millis(180));
        h.capture_png(&out_dir.join("quick_search_compact_cream.png"));
        h.update_store(|s| s.set_theme_mode(ThemePreference::QioQioMidnight));
        h.cx.advance_clock(Duration::from_millis(180));
        h.capture_png(&out_dir.join("quick_search_compact_midnight.png"));
        h.cx.update_window(h.handle, |_, window, cx| window.press("up", cx))
            .expect("select the last search result");
        h.capture_png(&out_dir.join("quick_search_compact_midnight_last.png"));
    }

    if should_run(&filter, "project_filter_long_name_hover") {
        let viewport = size(px(1024.), px(680.));
        for (name, theme) in [("light", ThemePreference::Light), ("cream", ThemePreference::QioQioCream)] {
            let mut h = HeadlessHarness::launch(viewport, theme, PresetId::IdleWorkspace);
            h.update_store(|s| {
                s.clear_toasts();
                s.set_language(LanguagePreference::ZhCn);
                s.set_ui_font_size(qioqio_desktop::infra::config::UI_FONT_SIZE_MAX);
                s.sidebar_project_filter = None;
                let project = s.projects.iter_mut().find(|project| project.id == "proj-acme").unwrap();
                project.name = "用于验证长名称的中文项目".repeat(10);
            });
            h.click("sb-project-filter");
            h.cx.advance_clock(Duration::from_millis(300));
            h.settle_frames();
            let row = "sb-proj-opt-proj-acme";
            let bounds = |h: &mut HeadlessHarness, id: &'static str| {
                h.cx.update_window(h.handle, |_, window, _| window.find(id).bounds()).unwrap()
            };
            let menu = bounds(&mut h, "sb-project-menu");
            let target = bounds(&mut h, row);
            assert!(menu.left() >= px(0.) && menu.right() <= viewport.width);
            assert!(target.left() >= menu.left() && target.right() <= menu.right());
            let sample = |h: &mut HeadlessHarness, hover: &'static str| {
                h.cx.update_window(h.handle, |_, window, cx| window.hover(hover, cx)).unwrap();
                h.settle_frames();
                let img = h.cx.capture_screenshot(h.handle).expect("capture project filter");
                let x = ((f32::from(target.right()) - 5.) * img.width() as f32 / f32::from(viewport.width)) as u32;
                let y = ((f32::from(target.top()) + 5.) * img.height() as f32 / f32::from(viewport.height)) as u32;
                img.get_pixel(x, y).0
            };
            let rest = sample(&mut h, "sb-proj-opt-all");
            let hover = sample(&mut h, row);
            assert_eq!(target, bounds(&mut h, row));
            let delta = rest[..3].iter().zip(hover).map(|(a, b)| a.abs_diff(b)).max().unwrap();
            assert!(delta >= 12, "{name}: project hover too faint {rest:?} -> {hover:?}");
            assert_eq!(rest, sample(&mut h, "sb-proj-opt-all"));
            h.click(row);
            h.cx.update_window(h.handle, |_, window, _| {
                assert!(window.try_find("sb-project-menu").is_none());
                assert!(window.try_find("sb-project-filter").is_some());
            }).unwrap();
        }
    }

    if should_run(&filter, "sidebar_action_hover") {
        let viewport = size(px(1120.), px(760.));
        for (name, theme) in [
            ("light", ThemePreference::Light),
            ("dark", ThemePreference::Dark),
            ("cream", ThemePreference::QioQioCream),
            ("midnight", ThemePreference::QioQioMidnight),
        ] {
            let mut h = HeadlessHarness::launch(viewport, theme, PresetId::IdleWorkspace);
            let archive = "wb-archive-recent-th-daemon-ws";
            let more = "wb-more-recent-th-daemon-ws";
            let sample = |h: &mut HeadlessHarness, id: &'static str| {
                h.cx.update_window(h.handle, |_, window, cx| window.hover(id, cx))
                    .expect("hover without invoking the action");
                h.settle_frames();
                h.cx.advance_clock(Duration::from_millis(600));
                h.settle_frames();
                let img = h.cx.capture_screenshot(h.handle).expect("capture actions");
                [archive, more].map(|button| {
                    let b = h.cx.update_window(h.handle, |_, window, _| window.find(button).bounds())
                        .expect("locate sidebar action");
                    // Sample inside the fill, clear of both the glyph and rounded corners.
                    let x = (f32::from(b.center().x) * img.width() as f32 / f32::from(viewport.width)) as u32;
                    let y = ((f32::from(b.top()) + 3.) * img.height() as f32 / f32::from(viewport.height)) as u32;
                    img.get_pixel(x, y).0
                })
            };
            let resting = sample(&mut h, "wb-card-recent-th-daemon-ws");
            let on_archive = sample(&mut h, archive);
            h.capture_png(&out_dir.join(format!("sidebar_action_hover_{name}.png")));
            let on_more = sample(&mut h, more);
            for (index, hovered) in [(0, on_archive), (1, on_more)] {
                let delta = resting[index][..3].iter().zip(hovered[index])
                    .map(|(a, b)| a.abs_diff(b)).max().unwrap();
                assert!(delta >= 16, "{name}: action {index} hover too faint: {resting:?} -> {hovered:?}");
                assert_eq!(resting[1 - index], hovered[1 - index], "{name}: adjacent action changed");
            }
        }
    }
    if should_run(&filter, "quick_search_hover") {
        let viewport = size(px(960.0), px(720.0));
        for (name, theme) in [
            ("dark", ThemePreference::Dark),
            ("cream", ThemePreference::QioQioCream),
        ] {
            let mut h = HeadlessHarness::launch(viewport, theme, PresetId::IdleWorkspace);
            h.click("sb-search-toggle");
            h.cx.advance_clock(Duration::from_millis(240));
            h.settle_frames();
            let row = "cp-th-th-daemon-ws";
            let sample = |h: &mut HeadlessHarness, id: &'static str| {
                let bounds = h.cx.update_window(h.handle, |_, window, _| {
                    window.find(id).bounds()
                }).expect("locate search result row");
                let img = h.cx.capture_screenshot(h.handle).expect("capture row state");
                let x = u32::try_from(((f32::from(bounds.origin.x) + 50.0)
                    * img.width() as f32 / f32::from(viewport.width)) as i32).unwrap();
                let y = u32::try_from(((f32::from(bounds.origin.y) + 2.0)
                    * img.height() as f32 / f32::from(viewport.height)) as i32).unwrap();
                *img.get_pixel(x, y)
            };
            let previous = "src-local";
            let previous_normal = sample(&mut h, previous);
            let normal = sample(&mut h, row);
            h.cx.update_window(h.handle, |_, window, cx| window.hover(row, cx))
                .expect("hover over chat search row");
            h.settle_frames();
            let hovered = sample(&mut h, row);
            h.cx.advance_clock(Duration::from_millis(600));
            h.settle_frames();
            let stationary = sample(&mut h, row);
            assert_ne!(hovered, normal, "{name}: hovered row must contrast with its resting surface");
            assert_eq!(stationary, hovered, "{name}: hover must persist across frames without pointer movement");
            h.capture_png(&out_dir.join(format!("quick_search_hover_{name}.png")));
            // Hover may move the selection, but the next keystroke must
            // paint only its new destination even if the pointer is still.
            h.cx.update_window(h.handle, |_, window, cx| window.hover(previous, cx))
                .expect("hover the previous action");
            h.settle_frames();
            assert_ne!(sample(&mut h, previous), previous_normal);
            h.cx.update_window(h.handle, |_, window, cx| window.press("down", cx))
                .expect("move to the next keyboard result");
            h.settle_frames();
            assert_eq!(sample(&mut h, previous), previous_normal, "{name}: stale hover highlight");
            assert_eq!(sample(&mut h, row), hovered, "{name}: keyboard destination is not highlighted");
        }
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

    if should_run(&filter, "settings_keyboard_focus") {
        for (language, theme, file, query) in [
            (LanguagePreference::EnUs, ThemePreference::QioQioCream, "cream_en", "version"),
            (LanguagePreference::ZhCn, ThemePreference::QioQioMidnight, "midnight_zh", "版本"),
        ] {
            let mut h = HeadlessHarness::launch(
                size(px(1024.0), px(680.0)), theme, PresetId::IdleWorkspace,
            );
            h.update_store(|s| {
                s.clear_toasts();
                s.set_language(language);
                s.primary_mode = PrimaryMode::Settings;
                s.settings_tab = SettingsTab::General;
            });
            h.click("settings-nav-search");
            h.cx.update_window(h.handle, |_, window, cx| {
                window.input(query, cx);
                window.render_frame(cx);
            }).expect("filter settings navigation");
            h.settle_frames();
            h.cx.update_window(h.handle, |_, window, cx| window.press("tab", cx))
                .expect("focus the first filtered setting");
            h.capture_png(&out_dir.join(format!("settings_keyboard_focus_{file}.png")));
        }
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

    if should_run(&filter, "composer_more_compact") {
        let mut h = HeadlessHarness::launch(
            size(px(920.0), px(720.0)),
            ThemePreference::QioQioMidnight,
            PresetId::IdleWorkspace,
        );
        h.update_store(|s| {
            s.clear_toasts();
            s.set_language(LanguagePreference::ZhCn);
            s.set_ui_font_size(20.0);
        });
        h.click("cmp-more-btn");
        h.capture_png(&out_dir.join("composer_more_compact.png"));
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

    if should_run(&filter, "model_picker_compact") || should_run(&filter, "model_picker_hover") {
        let mut h = HeadlessHarness::launch(
            std_size,
            ThemePreference::Light,
            PresetId::IdleWorkspace,
        );
        h.update_store(|s| {
            s.clear_toasts();
            s.set_language(LanguagePreference::ZhCn);
            s.live_providers.clear();
            s.live_subscriptions.clear();
            s.live_subscriptions.push(
                serde_json::from_value(serde_json::json!({
                    "id": "codex-chatgpt-oauth",
                    "providerId": "openai",
                    "adapterId": "openai_chatgpt",
                    "label": "Codex / ChatGPT OAuth (plus)",
                    "enabled": true,
                    "authMethod": "oauth_pkce",
                    "authStatus": "active",
                    "availability": "available",
                    "health": "ok",
                    "tokenStored": true,
                    "accountIdentity": "5mgvs7z54r-raw-uuid",
                    "planType": "plus",
                    "availableModels": ["gpt-6-luna", "gpt-5.4", "gpt-5.3-codex", "gpt-5.2-codex"],
                    "discoveredModels": [],
                    "createdAt": 0.0,
                    "updatedAt": 0.0
                }))
                .expect("codex sub"),
            );
            s.live_providers.push(GatewayProviderSummary {
                model_limits: Default::default(),
                id: "anthropic".to_owned(),
                name: "Anthropic".to_owned(),
                base_url: "https://api.anthropic.com".to_owned(),
                protocol: "anthropic".to_owned(),
                key_stored: true,
                local: Some(false),
                enabled: true,
                health: "healthy".to_owned(),
                p50: None,
                err_rate: None,
                last_error: None,
                discovered_models: Some(vec![
                    "claude-sonnet-4-6".to_owned(),
                    "claude-opus-4-6".to_owned(),
                    "claude-haiku-4-5".to_owned(),
                ]),
                auth_type: Some("api_key".to_owned()),
            });
            s.live_providers.push(GatewayProviderSummary {
                model_limits: Default::default(),
                id: "zcode-deepseek".to_owned(),
                name: "DeepSeek (ZCode)".to_owned(),
                base_url: "https://api.deepseek.com/v1".to_owned(),
                protocol: "openai-compat".to_owned(),
                key_stored: true,
                local: Some(false),
                enabled: true,
                health: "healthy".to_owned(),
                p50: None,
                err_rate: None,
                last_error: None,
                discovered_models: Some(vec![
                    "deepseek-reasoner".to_owned(),
                    "deepseek-chat".to_owned(),
                ]),
                auth_type: Some("api_key".to_owned()),
            });
            s.record_acp_capabilities(
                "acp:zcode",
                vec![qioqio_desktop::state::AcpDynamicConfigOption {
                    id: "model".to_owned(),
                    name: "Model".to_owned(),
                    category: Some("model".to_owned()),
                    current_value: Some(
                        "account:bigmodel-individual-coding-plan\\GLM-5.3-Flash".to_owned(),
                    ),
                    choices: vec![qioqio_desktop::state::AcpConfigChoice {
                        value: "account:bigmodel-individual-coding-plan\\GLM-5.3-Flash".to_owned(),
                        label: "account:bigmodel-individual-coding-plan\\GLM-5.3-Flash".to_owned(),
                        group: None,
                        description: None,
                        meta: None,
                    }],
                }],
            );
            s.set_active_model("claude-sonnet-4-6");
            s.model_picker_open = true;
            s.model_picker_provider = None;
        });
        if filter.as_ref().is_some_and(|names| names.contains("model_picker_hover")) {
            h.update_store(|s| s.set_theme_mode(ThemePreference::Dark));
            h.cx.advance_clock(Duration::from_millis(240));
            h.settle_frames();
            let row = "pop-cat-mdl-0";
            let bounds = h.cx.update_window(h.handle, |_, window, _| window.find(row).bounds())
                .expect("locate model row");
            let sample = |h: &mut HeadlessHarness| {
                let img = h.cx.capture_screenshot(h.handle).expect("capture model picker");
                let x = ((f32::from(bounds.origin.x) + 45.0) * img.width() as f32
                    / f32::from(std_size.width)) as u32;
                let y = ((f32::from(bounds.origin.y) + 2.0) * img.height() as f32
                    / f32::from(std_size.height)) as u32;
                *img.get_pixel(x, y)
            };
            let resting = sample(&mut h);
            h.cx.update_window(h.handle, |_, window, cx| window.hover(row, cx))
                .expect("hover first model");
            h.settle_frames();
            let hovered = sample(&mut h);
            h.cx.advance_clock(Duration::from_millis(600));
            h.settle_frames();
            assert_ne!(resting, hovered, "dark model row must visibly react to hover");
            assert_eq!(hovered, sample(&mut h), "model hover must persist");
            h.capture_png(&out_dir.join("model_picker_hover_dark.png"));
        }
        h.capture_png(&out_dir.join("model_picker_all.png"));

        h.update_store(|s| {
            s.model_picker_provider = Some("openai".to_owned());
        });
        h.capture_png(&out_dir.join("model_picker_filtered_openai.png"));

        h.update_store(|s| {
            s.model_picker_provider = Some("__favorites__".to_owned());
        });
        h.capture_png(&out_dir.join("model_picker_empty_favorites.png"));

        h.update_store(|s| {
            s.model_picker_provider = Some("acp:zcode".to_owned());
        });
        h.capture_png(&out_dir.join("model_picker_external_zcode.png"));
    }

    if should_run(&filter, "chat_timeline_simplified") {
        let mut h = HeadlessHarness::launch(
            std_size,
            ThemePreference::Light,
            PresetId::IdleWorkspace,
        );
        h.update_store(|s| {
            s.clear_toasts();
            s.set_language(LanguagePreference::ZhCn);
            s.right_dock_open = false;
            s.terminal_open = false;
            let tid = s.active_thread_id.clone().expect("active thread");
            if let Some(th) = s.threads.iter_mut().find(|t| t.id == tid) {
                th.title = "hi".to_owned();
                th.model_id = "account:bigmodel-individual-coding-plan\\GLM-5.3-Flash".to_owned();
                th.status = qioqio_desktop::domain::SessionStatus::Streaming;
            }
            s.timelines.insert(
                tid,
                vec![
                    qioqio_desktop::domain::TimelineItem::UserMessage {
                        id: "u-shot-wait".to_owned(),
                        text: "hi".to_owned(),
                        chips: Vec::new(),
                        timestamp: "18:30".to_owned(),
                        target_member_handles: Vec::new(),
                    },
                    qioqio_desktop::domain::TimelineItem::AssistantTurn {
                        id: "t-shot-wait".to_owned(),
                        model_id: "account:bigmodel-individual-coding-plan\\GLM-5.3-Flash".to_owned(),
                        agent_backend: Some(qioqio_desktop::infra::service::AgentBackend::Native),
                        participant: None,
                        task_worktree_id: None,
                        thinking: None,
                        work_log: Vec::new(),
                        work_log_collapsed: false,
                        markdown: String::new(),
                        segments: Vec::new(),
                        is_streaming: true,
                        duration_ms: 0,
                        tokens_in: 0,
                        tokens_out: 0,
                        cached_tokens: 0,
                        cost_usd: 0.0,
                    },
                ],
            );
        });
        h.capture_png(&out_dir.join("timeline_streaming_waiting.png"));

        h.update_store(|s| {
            let tid = s.active_thread_id.clone().expect("active thread");
            if let Some(th) = s.threads.iter_mut().find(|t| t.id == tid) {
                th.status = qioqio_desktop::domain::SessionStatus::Completed;
            }
            s.timelines.insert(
                tid,
                vec![
                    qioqio_desktop::domain::TimelineItem::UserMessage {
                        id: "u-shot-1".to_owned(),
                        text: "hi".to_owned(),
                        chips: Vec::new(),
                        timestamp: "18:30".to_owned(),
                        target_member_handles: Vec::new(),
                    },
                    qioqio_desktop::domain::TimelineItem::AssistantTurn {
                        id: "t-shot-1".to_owned(),
                        model_id: "account:bigmodel-individual-coding-plan\\GLM-5.3-Flash".to_owned(),
                        agent_backend: Some(qioqio_desktop::infra::service::AgentBackend::Native),
                        participant: None,
                        task_worktree_id: None,
                        thinking: Some(qioqio_desktop::domain::ThinkingBlock {
                            text: "正在思考...".to_owned(),
                            duration_ms: 0,
                            expanded: true,
                            is_active: false,
                        }),
                        work_log: Vec::new(),
                        work_log_collapsed: false,
                        markdown: "Hi! How can I help you today?".to_owned(),
                        segments: Vec::new(),
                        is_streaming: false,
                        duration_ms: 920,
                        tokens_in: 13_200,
                        tokens_out: 80,
                        cached_tokens: 0,
                        cost_usd: 0.0,
                    },
                    qioqio_desktop::domain::TimelineItem::UserMessage {
                        id: "u-shot-2".to_owned(),
                        text: "what's the time".to_owned(),
                        chips: Vec::new(),
                        timestamp: "18:31".to_owned(),
                        target_member_handles: Vec::new(),
                    },
                    qioqio_desktop::domain::TimelineItem::AssistantTurn {
                        id: "t-shot-2".to_owned(),
                        model_id: "account:bigmodel-individual-coding-plan\\GLM-5.3-Flash".to_owned(),
                        agent_backend: Some(qioqio_desktop::infra::service::AgentBackend::Native),
                        participant: None,
                        task_worktree_id: None,
                        thinking: Some(qioqio_desktop::domain::ThinkingBlock {
                            text: "正在思考...The user asks \"what's the time\". The simplest way to answer is to run the `date` command. Let me do that.".to_owned(),
                            duration_ms: 1_240,
                            expanded: false,
                            is_active: false,
                        }),
                        work_log: Vec::new(),
                        work_log_collapsed: false,
                        markdown: "It's 6:31:18 PM (18:31:18) CST on Tuesday, December 8, 2026.".to_owned(),
                        segments: Vec::new(),
                        is_streaming: false,
                        duration_ms: 2_410,
                        tokens_in: 26_000,
                        tokens_out: 108,
                        cached_tokens: 0,
                        cost_usd: 0.0,
                    },
                ],
            );
        });
        h.capture_png(&out_dir.join("timeline_completed_clean.png"));
    }

    if should_run(&filter, "tool_disclosure_clean") {
        let mut h = HeadlessHarness::launch(
            std_size,
            ThemePreference::QioQioMidnight,
            PresetId::IdleWorkspace,
        );
        h.update_store(|s| {
            use qioqio_desktop::domain::{
                ThinkingBlock, TimelineItem, ToolKind, ToolStatus, TurnSegment, WorkLogEntry,
            };
            s.clear_toasts();
            s.set_language(LanguagePreference::ZhCn);
            s.right_dock_open = false;
            s.terminal_open = false;
            let tid = s.active_thread_id.clone().expect("active thread");
            if let Some(th) = s.threads.iter_mut().find(|t| t.id == tid) {
                th.title = "运行桌面端测试套件".to_owned();
                th.model_id = "account:bigmodel-individual-coding-plan\\GLM-5.3-Flash".to_owned();
                th.status = qioqio_desktop::domain::SessionStatus::Completed;
            }
            s.timelines.insert(
                tid,
                vec![
                    TimelineItem::UserMessage {
                        id: "u-td-1".to_owned(),
                        text: "运行桌面端单元测试和 QA 回归套件".to_owned(),
                        chips: Vec::new(),
                        timestamp: "19:52".to_owned(),
                        target_member_handles: Vec::new(),
                    },
                    TimelineItem::AssistantTurn {
                        id: "t-td-1".to_owned(),
                        model_id: "account:bigmodel-individual-coding-plan\\GLM-5.3-Flash"
                            .to_owned(),
                        agent_backend: Some(qioqio_desktop::infra::service::AgentBackend::Native),
                        participant: None,
                        task_worktree_id: None,
                        thinking: Some(ThinkingBlock {
                            text: "Split suites so each target reports timing independently."
                                .to_owned(),
                            duration_ms: 9_000,
                            expanded: false,
                            is_active: false,
                        }),
                        work_log: vec![
                            WorkLogEntry {
                                id: "e-read-1".to_owned(),
                                kind: ToolKind::Read,
                                title: "read".to_owned(),
                                target: "crates/desktop/src/ui/messages_timeline/turns.rs"
                                    .to_owned(),
                                status: ToolStatus::Success,
                                duration_ms: 48,
                                summary: String::new(),
                                detail_output: "pub(super) fn render_assistant_turn(...)".to_owned(),
                                expanded: false,
                                diff_stats: None,
                                delegated_agent: None,
                            },
                            WorkLogEntry {
                                id: "e-cmd-lib".to_owned(),
                                kind: ToolKind::Bash,
                                title: "Run desktop library unit tests".to_owned(),
                                target: "cargo test --locked -p qioqio-desktop --lib".to_owned(),
                                status: ToolStatus::Success,
                                duration_ms: 1_090,
                                summary: String::new(),
                                detail_output: "cargo test: 108 passed (1 suite, 1.09s)".to_owned(),
                                expanded: false,
                                diff_stats: None,
                                delegated_agent: None,
                            },
                            WorkLogEntry {
                                id: "e-cmd-qa".to_owned(),
                                kind: ToolKind::Bash,
                                title: "Run QA timeline, composer, and navigation tests".to_owned(),
                                target: "RUSTC_WRAPPER=\"\" CARGO_TARGET_DIR=/data/git/qioqio-harness/target cargo test --locked -p qioqio-desktop --test qa_audit_timeline --test qa_audit_composer --test qa_audit_navigation".to_owned(),
                                status: ToolStatus::Success,
                                duration_ms: 49_000,
                                summary: String::new(),
                                detail_output: "cargo test: 38 passed (3 suites, 49.0s)".to_owned(),
                                expanded: true,
                                diff_stats: None,
                                delegated_agent: None,
                            },
                            WorkLogEntry {
                                id: "e-cmd-ui".to_owned(),
                                kind: ToolKind::Bash,
                                title: "Run targeted UI interaction tests".to_owned(),
                                target: "cargo test --locked -p qioqio-desktop --test ui_interactions -- ui_simplified_timeline".to_owned(),
                                status: ToolStatus::Success,
                                duration_ms: 9_600,
                                summary: String::new(),
                                detail_output: "cargo test: 6 passed (1 suite, 9.6s)".to_owned(),
                                expanded: false,
                                diff_stats: None,
                                delegated_agent: None,
                            },
                        ],
                        work_log_collapsed: false,
                        markdown: "测试合并执行耗时较长，我将其拆分为单套件逐一运行以便快速定位进度与结果。".to_owned(),
                        segments: vec![
                            TurnSegment::Thinking(ThinkingBlock {
                                text: "Split suites so each target reports timing independently."
                                    .to_owned(),
                                duration_ms: 9_000,
                                expanded: false,
                                is_active: false,
                            }),
                            TurnSegment::Markdown {
                                id: "md-0".to_owned(),
                                text: "测试合并执行耗时较长，我将其拆分为单套件逐一运行以便快速定位进度与结果。".to_owned(),
                            },
                            TurnSegment::ToolGroup {
                                id: "grp-1".to_owned(),
                                entry_ids: vec!["e-read-1".to_owned(), "e-cmd-lib".to_owned()],
                                collapsed: true,
                            },
                            TurnSegment::Markdown {
                                id: "md-2".to_owned(),
                                text: "`qioqio-desktop --lib` 108/108 单元测试全部通过。继续运行 `qa_audit_timeline`、`qa_audit_composer`、`qa_audit_navigation` 与新增 UI 交互测试。".to_owned(),
                            },
                            TurnSegment::ToolGroup {
                                id: "grp-3".to_owned(),
                                entry_ids: vec!["e-cmd-qa".to_owned(), "e-cmd-ui".to_owned()],
                                collapsed: false,
                            },
                            TurnSegment::Markdown {
                                id: "md-4".to_owned(),
                                text: "全部 38 项 QA 回归与 6 项 UI 交互测试均已通过。".to_owned(),
                            },
                        ],
                        is_streaming: false,
                        duration_ms: 61_200,
                        tokens_in: 14_200,
                        tokens_out: 310,
                        cached_tokens: 0,
                        cost_usd: 0.0,
                    },
                ],
            );
        });
        h.capture_png(&out_dir.join("tool_disclosure_midnight.png"));

        h.update_store(|s| {
            s.set_theme_mode(ThemePreference::Light);
        });
        h.capture_png(&out_dir.join("tool_disclosure_light.png"));
    }

    if should_run(&filter, "checkpoint_card_polish") {
        for (theme, file) in [
            (ThemePreference::QioQioCream, "checkpoint_cream.png"),
            (ThemePreference::QioQioMidnight, "checkpoint_midnight.png"),
        ] {
            let mut h = HeadlessHarness::launch(
                size(px(1024.0), px(680.0)), theme, PresetId::IdleWorkspace,
            );
            h.update_store(|s| {
                s.clear_toasts();
                s.set_language(LanguagePreference::ZhCn);
                s.right_dock_open = false;
                s.terminal_open = false;
                let thread = s.active_thread_id.clone().expect("fixture thread");
                s.timelines.insert(thread, vec![
                    qioqio_desktop::domain::TimelineItem::CheckpointMarker {
                        id: "cp-polish-fixture".into(),
                        turn_index: 2,
                        git_ref: "fixture".into(),
                        files_changed: 3,
                        added: 44,
                        removed: 9,
                        summary: "Pre-turn durable checkpoint & DiffPanel scope wiring".into(),
                    },
                ]);
            });
            h.capture_png(&out_dir.join(file));
            h.click("cp-diff-cp-polish-fixture");
            h.update_store(|s| {
                assert_eq!(s.diff_scope, qioqio_desktop::domain::DiffScope::Checkpoint(2));
            });
            h.capture_png(&out_dir.join(file.replace(".png", "_dock.png")));
        }
    }

    if should_run(&filter, "timeline_craft_polish") {
        let mut h = HeadlessHarness::launch(
            std_size,
            ThemePreference::Light,
            PresetId::MultiFileDiffAndCheckpoints,
        );
        h.update_store(|s| {
            s.clear_toasts();
            s.set_language(LanguagePreference::ZhCn);
            s.right_dock_open = false;
            s.terminal_open = false;
            if let Some(tid) = s.active_thread_id.clone()
                && let Some(items) = s.timelines.get_mut(&tid)
            {
                for item in items.iter_mut() {
                    if let TimelineItem::AssistantTurn {
                        work_log,
                        work_log_collapsed,
                        ..
                    } = item
                        && !work_log.is_empty()
                    {
                        *work_log_collapsed = false;
                        if let Some(last) = work_log.last_mut() {
                            last.expanded = true;
                        }
                        break;
                    }
                }
            }
        });
        h.scroll("turn-meta-msg-a1", 460.0);
        h.capture_png(&out_dir.join("timeline_craft_light.png"));

        h.update_store(|s| {
            s.set_theme_mode(ThemePreference::QioQioCream);
            s.right_dock_open = true;
            s.right_dock_tab = RightDockTab::Diff;
        });
        h.capture_png(&out_dir.join("timeline_craft_cream_diff.png"));
    }

    if should_run(&filter, "queue_tray_and_consistency") {
        let mut h = HeadlessHarness::launch(
            std_size,
            ThemePreference::QioQioCream,
            PresetId::IdleWorkspace,
        );
        h.update_store(|s| {
            use qioqio_desktop::domain::{
                ContextChip, ContextChipKind, QueuedMessage, SessionStatus, TimelineItem,
                ToolKind, ToolStatus, TurnSegment, WorkLogEntry,
            };
            use qioqio_desktop::infra::service::AgentBackend;
            use qioqio_desktop::infra::version_consistency::{
                ComponentConsistencyStatus, ComponentIdentityCheck, RuntimeComponent,
                RuntimeConsistencyReport,
            };
            s.clear_toasts();
            s.set_language(LanguagePreference::ZhCn);
            s.right_dock_open = false;
            s.terminal_open = false;
            let tid = s.active_thread_id.clone().expect("active thread");
            if let Some(th) = s.threads.iter_mut().find(|t| t.id == tid) {
                th.title = "队列与构建一致性验收".to_owned();
                th.model_id = "account:bigmodel-individual-coding-plan\\GLM-5.4".to_owned();
                th.status = SessionStatus::Streaming;
            }
            s.timelines.insert(
                tid.clone(),
                vec![
                    TimelineItem::UserMessage {
                        id: "u-qc-1".to_owned(),
                        text: "list file".to_owned(),
                        chips: Vec::new(),
                        timestamp: "20:45".to_owned(),
                        target_member_handles: Vec::new(),
                    },
                    TimelineItem::AssistantTurn {
                        id: "t-qc-1".to_owned(),
                        model_id: "account:bigmodel-individual-coding-plan\\GLM-5.4".to_owned(),
                        agent_backend: Some(AgentBackend::AcpZcode),
                        participant: None,
                        task_worktree_id: None,
                        thinking: None,
                        work_log: vec![WorkLogEntry {
                            id: "e-ls".to_owned(),
                            kind: ToolKind::Bash,
                            title: "List files in current directory".to_owned(),
                            target: "ls -la /home/hunter/.qioqio/desktop/scratch".to_owned(),
                            status: ToolStatus::Success,
                            duration_ms: 1_420,
                            summary: String::new(),
                            detail_output: "755  .agents/\n755  .aws/\n755  .codex/\n755  .git/\n755  .qioqio/".to_owned(),
                            expanded: false,
                            diff_stats: None,
                            delegated_agent: None,
                        }],
                        work_log_collapsed: true,
                        markdown: "当前目录只包含 5 个隐藏目录：`.agents/`、`.aws/`、`.codex/`、`.git/`、`.qioqio/`。".to_owned(),
                        segments: vec![
                            TurnSegment::ToolGroup {
                                id: "grp-0".to_owned(),
                                entry_ids: vec!["e-ls".to_owned()],
                                collapsed: true,
                            },
                            TurnSegment::Markdown {
                                id: "md-1".to_owned(),
                                text: "当前目录只包含 5 个隐藏目录：`.agents/`、`.aws/`、`.codex/`、`.git/`、`.qioqio/`。".to_owned(),
                            },
                        ],
                        is_streaming: false,
                        duration_ms: 15_200,
                        tokens_in: 13_349,
                        tokens_out: 275,
                        cached_tokens: 5_376,
                        cost_usd: 0.0,
                    },
                ],
            );
            s.queued_messages.insert(
                tid,
                vec![
                    QueuedMessage {
                        id: "q-vis-1".to_owned(),
                        text: "list current dir again and verify git status".to_owned(),
                        created_at: "20:46".to_owned(),
                        chips: vec![ContextChip {
                            id: "chip-vis-1".to_owned(),
                            kind: ContextChipKind::File,
                            label: "@Cargo.toml".to_owned(),
                            detail: "Cargo.toml".to_owned(),
                        }],
                        schedule_id: None,
                        schedule_run_id: None,
                        work_mode_override: None,
                    },
                    QueuedMessage {
                        id: "q-vis-2".to_owned(),
                        text: "然后运行一次 clippy 确认零警告".to_owned(),
                        created_at: "20:46".to_owned(),
                        chips: Vec::new(),
                        schedule_id: None,
                        schedule_run_id: None,
                        work_mode_override: None,
                    },
                ],
            );
            s.runtime_consistency_details_open = true;
            s.runtime_consistency = Some(RuntimeConsistencyReport {
                checked_at: "21:16:00".to_owned(),
                workspace_root: Some(std::path::PathBuf::from("/data/git/qioqio-harness")),
                desktop: ComponentIdentityCheck {
                    component: RuntimeComponent::Desktop,
                    status: ComponentConsistencyStatus::Consistent,
                    expected_fp: "9a3f18c2d014e7b5".to_owned(),
                    actual_fp: Some("9a3f18c2d014e7b5".to_owned()),
                    expected_profile: "debug".to_owned(),
                    actual_profile: Some("debug".to_owned()),
                    running_pid: Some(12041),
                    binary_path: Some(std::path::PathBuf::from(
                        "/data/cargo-target/qioqio-harness/debug/qioqio-desktop",
                    )),
                    suggested_binary_path: None,
                    detail: "consistent".to_owned(),
                },
                cli: ComponentIdentityCheck {
                    component: RuntimeComponent::Cli,
                    status: ComponentConsistencyStatus::LegacyBuild,
                    expected_fp: "4e8c91a7b20f31dd".to_owned(),
                    actual_fp: None,
                    expected_profile: "debug".to_owned(),
                    actual_profile: None,
                    running_pid: None,
                    binary_path: Some(std::path::PathBuf::from(
                        "/data/cargo-target/qioqio-harness/debug/qioqio-harness",
                    )),
                    suggested_binary_path: None,
                    detail: "legacy CLI binary".to_owned(),
                },
                daemon: ComponentIdentityCheck {
                    component: RuntimeComponent::Daemon,
                    status: ComponentConsistencyStatus::StaleRunning,
                    expected_fp: "7c2105f8aa9044be".to_owned(),
                    actual_fp: Some("10ab44e90122cc01".to_owned()),
                    expected_profile: "debug".to_owned(),
                    actual_profile: Some("debug".to_owned()),
                    running_pid: Some(4242),
                    binary_path: Some(std::path::PathBuf::from(
                        "/data/cargo-target/qioqio-harness/debug/qioqiod",
                    )),
                    suggested_binary_path: Some(std::path::PathBuf::from(
                        "/data/cargo-target/qioqio-harness/debug/qioqiod",
                    )),
                    detail: "stale daemon".to_owned(),
                },
            });
        });
        h.capture_png(&out_dir.join("queue_and_consistency_cream.png"));

        h.update_store(|s| {
            s.set_theme_mode(ThemePreference::QioQioMidnight);
        });
        h.capture_png(&out_dir.join("queue_and_consistency_midnight.png"));
    }

    if should_run(&filter, "unified_floating_menus") {
        use gpui_kit::assets::IconName as LucideIcon;
        use qioqio_desktop::ui::context_menu::{
            ContextMenuBuilder, ContextMenuTone, open_context_menu,
        };

        let mut h = HeadlessHarness::launch(
            std_size,
            ThemePreference::QioQioCream,
            PresetId::IdleWorkspace,
        );
        h.update_store(|s| {
            s.set_language(qioqio_desktop::i18n::LanguagePreference::ZhCn);
        });

        // 1. Sidebar Thread Right-Click Menu (Cream & Midnight) — concise copy, Danger Delete
        let open_thread_menu = |h: &mut HeadlessHarness| {
            let app = h.app_state.clone();
            let _ = h.cx.update_window(h.handle, |_, window, cx| {
                let menu = ContextMenuBuilder::new("shot-thread")
                    .item("open", "打开", Some(LucideIcon::MessageSquare), |_, _| {})
                    .item("stop", "停止", Some(LucideIcon::Pause), |_, _| {})
                    .item("pin", "置顶", Some(LucideIcon::Pin), |_, _| {})
                    .item("copy", "复制标题", Some(LucideIcon::Copy), |_, _| {})
                    .separator()
                    .danger_item("delete", "删除", Some(LucideIcon::Trash), |_, _| {});
                open_context_menu(&app, gpui_kit::point(px(210.0), px(255.0)), menu, window, cx);
            });
            h.update_store(|s| {
                if let Some(m) = s.active_context_menu.as_mut() {
                    m.selected_index = Some(1);
                }
            });
        };
        open_thread_menu(&mut h);
        h.capture_png(&out_dir.join("context_menu_thread_cream.png"));

        h.update_store(|s| {
            s.set_theme_mode(ThemePreference::QioQioMidnight);
        });
        open_thread_menu(&mut h);
        h.capture_png(&out_dir.join("context_menu_thread_midnight.png"));

        h.update_store(|s| s.set_theme_mode(ThemePreference::Dark));
        open_thread_menu(&mut h);
        h.cx.advance_clock(Duration::from_millis(240));
        h.settle_frames();
        let row = "ctx-item-open";
        let bounds = h.cx.update_window(h.handle, |_, window, _| window.find(row).bounds())
            .expect("locate menu row");
        let sample = |h: &mut HeadlessHarness| {
            let img = h.cx.capture_screenshot(h.handle).expect("capture menu state");
            let x = ((f32::from(bounds.right()) - 15.0) * img.width() as f32
                / f32::from(std_size.width)) as u32;
            let y = ((f32::from(bounds.origin.y) + 3.0) * img.height() as f32
                / f32::from(std_size.height)) as u32;
            *img.get_pixel(x, y)
        };
        let resting = sample(&mut h);
        h.cx.update_window(h.handle, |_, window, cx| window.press("up", cx))
            .expect("keyboard select the first menu row");
        h.settle_frames();
        let keyboard = sample(&mut h);
        h.cx.update_window(h.handle, |_, window, cx| window.hover(row, cx))
            .expect("hover the first menu row");
        h.cx.advance_clock(Duration::from_millis(600));
        h.settle_frames();
        assert_ne!(resting, keyboard, "keyboard highlight must contrast with dark menu");
        assert_eq!(keyboard, sample(&mut h), "hover keeps the same visible highlight");
        h.capture_png(&out_dir.join("context_menu_thread_dark_hover.png"));

        // 2. Composer Edit Context Menu (zh-CN localized, zero shortcut clutter)
        h.update_store(|s| {
            s.set_theme_mode(ThemePreference::QioQioCream);
        });
        {
            let app = h.app_state.clone();
            let _ = h.cx.update_window(h.handle, |_, window, cx| {
                let menu = ContextMenuBuilder::new("shot-edit")
                    .item_full(
                        "edit-cut",
                        "剪切",
                        Some(LucideIcon::Scissors),
                        None,
                        ContextMenuTone::Default,
                        true,
                        false,
                        |_, _| {},
                    )
                    .item_full(
                        "edit-copy",
                        "复制",
                        Some(LucideIcon::Copy),
                        None,
                        ContextMenuTone::Default,
                        true,
                        false,
                        |_, _| {},
                    )
                    .item("edit-paste", "粘贴", Some(LucideIcon::ClipboardPaste), |_, _| {})
                    .separator()
                    .item("edit-select-all", "全选", Some(LucideIcon::Check), |_, _| {});
                open_context_menu(&app, gpui_kit::point(px(540.0), px(610.0)), menu, window, cx);
            });
            h.update_store(|s| {
                if let Some(m) = s.active_context_menu.as_mut() {
                    m.selected_index = Some(2);
                }
            });
        }
        h.capture_png(&out_dir.join("context_menu_edit_cream.png"));

        // 3. Terminal Viewport Context Menu (Midnight — 复制全部 / 清空 / 重启, zero shortcuts)
        h.update_store(|s| {
            s.set_theme_mode(ThemePreference::QioQioMidnight);
            s.terminal_open = true;
        });
        {
            let app = h.app_state.clone();
            let _ = h.cx.update_window(h.handle, |_, window, cx| {
                let menu = ContextMenuBuilder::new("shot-term")
                    .item_full(
                        "term-copy",
                        "复制",
                        Some(LucideIcon::Copy),
                        None,
                        ContextMenuTone::Default,
                        true,
                        false,
                        |_, _| {},
                    )
                    .item("term-paste", "粘贴", Some(LucideIcon::ClipboardPaste), |_, _| {})
                    .item("term-select-all", "全选", Some(LucideIcon::Check), |_, _| {})
                    .separator()
                    .item("term-copy-all", "复制全部", Some(LucideIcon::Copy), |_, _| {})
                    .item("term-clear", "清空", Some(LucideIcon::RefreshCw), |_, _| {})
                    .item("term-restart", "重启", Some(LucideIcon::RotateCcw), |_, _| {});
                open_context_menu(&app, gpui_kit::point(px(580.0), px(590.0)), menu, window, cx);
            });
            h.update_store(|s| {
                if let Some(m) = s.active_context_menu.as_mut() {
                    m.selected_index = Some(5);
                }
            });
        }
        h.capture_png(&out_dir.join("context_menu_terminal_midnight.png"));
    }

    if should_run(&filter, "popover_placements") {
        let mut h = HeadlessHarness::launch(
            std_size,
            ThemePreference::QioQioCream,
            PresetId::IdleWorkspace,
        );
        h.update_store(|s| {
            s.clear_toasts();
            s.set_language(qioqio_desktop::i18n::LanguagePreference::ZhCn);
        });

        // 1. Sidebar "全部项目" dropdown (opens cleanly BELOW trigger, left-aligned)
        h.click("sb-project-filter");
        h.capture_png(&out_dir.join("popover_project_filter_cream.png"));
        h.click("sb-proj-opt-all");

        // 2. Settings Appearance: CJK font near top (opens BELOW) + Code Theme near bottom (auto-flips ABOVE)
        h.update_store(|s| {
            s.primary_mode = PrimaryMode::Settings;
            s.settings_tab = SettingsTab::General;
        });
        h.scroll("set-language-row", -680.0);
        h.click("set-ui-cjk-font-btn");
        h.capture_png(&out_dir.join("popover_settings_font_below_cream.png"));
        h.click("set-font-picker-auto");

        h.click("set-code-theme-btn");
        h.capture_png(&out_dir.join("popover_settings_code_theme_flip_cream.png"));

        // No global footer: General Settings remain the owner of theme and language.
        let mut h_mid = HeadlessHarness::launch(
            std_size, ThemePreference::QioQioMidnight, PresetId::IdleWorkspace,
        );
        h_mid.update_store(|s| {
            s.clear_toasts();
            s.set_language(qioqio_desktop::i18n::LanguagePreference::ZhCn);
            s.primary_mode = PrimaryMode::Settings;
            s.settings_tab = SettingsTab::General;
        });
        h_mid.capture_png(&out_dir.join("settings_appearance_midnight.png"));
    }

    if should_run(&filter, "quiet_shell") {
        let mut h = HeadlessHarness::launch(
            size(px(1120.0), px(770.0)), ThemePreference::QioQioCream, PresetId::IdleWorkspace,
        );
        h.update_store(|s| {
            s.set_language(qioqio_desktop::i18n::LanguagePreference::ZhCn);
            s.clear_toasts();
            s.http_client.configure_gateway(None);
        });
        h.capture_png(&out_dir.join("quiet_shell.png"));
        h.update_store(|s| {
            s.workspace_storage_error = Some("Synthetic workspace is temporarily unreadable.".into());
        });
        h.capture_png(&out_dir.join("quiet_shell_storage_blocked.png"));
    }

    if should_run(&filter, "sidebar_grouping_and_search") {
        let seed_grouped = |s: &mut DesktopStore| {
            s.set_sidebar_organize_mode(qioqio_desktop::domain::SidebarOrganizeMode::ByProject);
            s.clear_toasts();
            s.set_language(qioqio_desktop::i18n::LanguagePreference::ZhCn);
            for title in [
                "修复 RDP 中文输入法",
                "复审 QioQio 合并就绪性",
                "审查 QioQio 控制系统与工程边界",
                "排查 RDP 频繁断连",
            ] {
                s.create_thread(Some("proj-qioqio".to_owned()), Some(title.to_owned()));
            }
            s.select_thread("th-desktop-ui");
        };

        // 1. Cream: Project-grouped sidebar with `展开显示` + sort popover open
        let mut h_cream = HeadlessHarness::launch(
            std_size,
            ThemePreference::QioQioCream,
            PresetId::IdleWorkspace,
        );
        h_cream.update_store(seed_grouped);
        h_cream.click("sb-organize-btn");
        h_cream.capture_png(&out_dir.join("sidebar_project_grouped_cream.png"));
        h_cream.click("sb-sort-updated");

        // 2. Cream: Centered ChatGPT/Codex-style Quick Search modal
        h_cream.click("sb-search-toggle");
        h_cream.capture_png(&out_dir.join("quick_search_modal_cream.png"));

        // 3. Midnight: Project-grouped sidebar + `展开显示` (direct comparison to Figure 1 & 2)
        let mut h_mid = HeadlessHarness::launch(
            std_size,
            ThemePreference::QioQioMidnight,
            PresetId::IdleWorkspace,
        );
        h_mid.update_store(seed_grouped);
        h_mid.capture_png(&out_dir.join("sidebar_project_grouped_midnight.png"));

        // 4. Midnight: Centered Quick Search modal (direct comparison to Figure 1)
        h_mid.click("sb-search-toggle");
        h_mid.capture_png(&out_dir.join("quick_search_modal_midnight.png"));
    }

    if should_run(&filter, "sidebar_distill_review") {
        use qioqio_desktop::domain::SessionStatus;
        let seed_review = |s: &mut DesktopStore| {
            s.clear_toasts();
            s.set_language(LanguagePreference::ZhCn);
            if let Some(proj) = s.projects.iter_mut().find(|p| p.id == "proj-qioqio") {
                proj.name = "sec-bench".to_owned();
            }
            if let Some(proj) = s.projects.iter_mut().find(|p| p.id == "proj-acme") {
                proj.name = "work".to_owned();
                proj.remote_host_id = Some("dev@work-box".to_owned());
            }
            if let Some(t) = s.threads.iter_mut().find(|t| t.id == "th-daemon-ws") {
                t.title = "Swerve.fi swUSD 稳定币协议审计 - 复盘".to_owned();
                t.status = SessionStatus::Error;
            }
            let swerve_poc = s.create_thread(
                Some("proj-qioqio".to_owned()),
                Some("Swerve.fi swUSD 稳定币协议审计 - PoC".to_owned()),
            );
            let sched_ok = s.create_thread(
                Some("proj-qioqio".to_owned()),
                Some("[Schedule] pala03_glm5_audit_replay".to_owned()),
            );
            let sched_err = s.create_thread(
                Some("proj-qioqio".to_owned()),
                Some("[Schedule] pala03_glm5_audit_nightly".to_owned()),
            );
            if let Some(t) = s.threads.iter_mut().find(|t| t.id == sched_err) {
                t.status = SessionStatus::Error;
            }
            let _ = (swerve_poc, sched_ok);
            s.select_thread("th-desktop-ui");
        };

        for (theme, name) in [
            (ThemePreference::Light, "light"),
            (ThemePreference::Dark, "night"),
            (ThemePreference::QioQioMidnight, "midnight"),
        ] {
            let mut h = HeadlessHarness::launch(std_size, theme, PresetId::IdleWorkspace);
            h.update_store(seed_review);
            h.capture_png(&out_dir.join(format!("sidebar_distill_{name}_zh.png")));
            if name == "light" || name == "night" {
                h.cx.update_window(h.handle, |_, window, cx| {
                    window.hover("wb-card-pinned-th-merge-queue", cx)
                })
                .expect("hover sibling pinned row to compare active vs hover contrast");
                h.settle_frames();
                h.capture_png(&out_dir.join(format!("sidebar_distill_{name}_hover_zh.png")));
            }
            if name == "light" || name == "midnight" {
                h.update_store(|s| {
                    s.primary_mode = PrimaryMode::Settings;
                    s.settings_tab = SettingsTab::General;
                });
                h.capture_png(&out_dir.join(format!("sidebar_distill_settings_{name}_zh.png")));
            }
        }
    }

    if should_run(&filter, "timeline_distill_review") {
        use qioqio_desktop::domain::{
            ErrorKind, SessionStatus, ThinkingBlock, TimelineItem, ToolKind, ToolStatus,
            TurnSegment, WorkLogEntry,
        };
        let mk_entry = |id: &str, kind: ToolKind, status: ToolStatus, title: &str, target: &str, detail: &str, expanded: bool| WorkLogEntry {
            id: id.to_owned(),
            kind,
            status,
            title: title.to_owned(),
            target: target.to_owned(),
            duration_ms: 180,
            summary: String::new(),
            detail_output: detail.to_owned(),
            expanded,
            diff_stats: None,
            delegated_agent: None,
        };

        // Scene A: Interrupted turn + expanded failed 1-command box + ErrorBanner (repro of user shot 1)
        for (theme, name) in [
            (ThemePreference::Light, "light"),
            (ThemePreference::QioQioMidnight, "midnight"),
        ] {
            let mut h = HeadlessHarness::launch(std_size, theme, PresetId::IdleWorkspace);
            h.update_store(|s| {
                s.clear_toasts();
                s.set_language(LanguagePreference::ZhCn);
                s.right_dock_open = false;
                s.terminal_open = false;
                let tid = s.active_thread_id.clone().expect("active thread");
                if let Some(th) = s.threads.iter_mut().find(|t| t.id == tid) {
                    th.title = "Swerve.fi swUSD 稳定币池掏空事件 Post-Mortem".to_owned();
                    th.status = SessionStatus::Error;
                }
                let e_prev_1 = mk_entry("e-prev-1", ToolKind::Search, ToolStatus::Success, "rg", "CALLBACK", "0 matches", false);
                let e_prev_2 = mk_entry("e-prev-2", ToolKind::Search, ToolStatus::Success, "rg", "flashloan_attack", "1 match", false);
                let e_fail = mk_entry(
                    "e-fail-1",
                    ToolKind::Bash,
                    ToolStatus::Failed,
                    "Bash",
                    "sed -n '/test_09_flashloan_attack()/,/^Suite/p' /tmp/t09.log | head -30",
                    "[Turn interrupted before tool completion]",
                    true,
                );
                s.timelines.insert(
                    tid,
                    vec![
                        TimelineItem::AssistantTurn {
                            id: "t-int-1".to_owned(),
                            model_id: "glm-5.3".to_owned(),
                            agent_backend: Some(qioqio_desktop::infra::service::AgentBackend::Native),
                            participant: None,
                            task_worktree_id: None,
                            thinking: None,
                            work_log: vec![e_prev_1, e_prev_2, e_fail],
                            work_log_collapsed: false,
                            markdown: String::new(),
                            segments: vec![
                                TurnSegment::Markdown {
                                    id: "m-0".to_owned(),
                                    text: "闪贷 swap 在进入回调前就 revert 了（连 CALLBACK 事件都没打出来）。查 trace 定位原因：".to_owned(),
                                },
                                TurnSegment::ToolGroup {
                                    id: "g-prev".to_owned(),
                                    entry_ids: vec!["e-prev-1".to_owned(), "e-prev-2".to_owned()],
                                    collapsed: true,
                                },
                                TurnSegment::Thinking(ThinkingBlock {
                                    text: "The grep found nothing — the trace doesn't show the swap call with that signature format (maybe it's decoded differently). Let me look at the full trace of the test.".to_owned(),
                                    duration_ms: 800,
                                    expanded: true,
                                    is_active: false,
                                }),
                                TurnSegment::ToolGroup {
                                    id: "g-fail".to_owned(),
                                    entry_ids: vec!["e-fail-1".to_owned()],
                                    collapsed: false,
                                },
                            ],
                            is_streaming: false,
                            duration_ms: 3400,
                            tokens_in: 1200,
                            tokens_out: 240,
                            cached_tokens: 0,
                            cost_usd: 0.0,
                        },
                        TimelineItem::ErrorBanner {
                            id: "err-interrupted".to_owned(),
                            error_kind: ErrorKind::ExecutionFailed,
                            title: "本轮未能完成".to_owned(),
                            detail: "daemon stream closed: Turn interrupted before tool completion (exit code 130).".to_owned(),
                            recoverable: true,
                            dismissed: false,
                        },
                    ],
                );
            });
            h.capture_png(&out_dir.join(format!("timeline_distill_interrupted_{name}.png")));
            if name == "light" {
                h.click("err-details-err-interrupted");
                h.capture_png(&out_dir.join("timeline_distill_interrupted_diag_light.png"));
            }
        }

        // Scene B: Multi-step folded process rows + inline narration + expanded thinking (repro of user shot 2)
        for (theme, name) in [
            (ThemePreference::Light, "light"),
            (ThemePreference::QioQioMidnight, "midnight"),
        ] {
            let mut h = HeadlessHarness::launch(std_size, theme, PresetId::IdleWorkspace);
            h.update_store(|s| {
                s.clear_toasts();
                s.set_language(LanguagePreference::ZhCn);
                s.right_dock_open = false;
                s.terminal_open = false;
                let tid = s.active_thread_id.clone().expect("active thread");
                if let Some(th) = s.threads.iter_mut().find(|t| t.id == tid) {
                    th.title = "DeFi 协议数学机理与链上取证分析".to_owned();
                    th.status = SessionStatus::Completed;
                }
                let e_cancel = mk_entry("ec-1", ToolKind::Bash, ToolStatus::Cancelled, "Bash", "cast tx", "cancelled", false);
                let mut wl = vec![e_cancel];
                for i in 1..=4 {
                    wl.push(mk_entry(&format!("es-{i}"), ToolKind::Search, ToolStatus::Success, "rg", "pool", "ok", false));
                }
                wl.push(mk_entry("eb-1", ToolKind::Bash, ToolStatus::Success, "Bash", "cast call", "ok", false));
                wl.push(mk_entry("eb-2", ToolKind::Bash, ToolStatus::Failed, "Bash", "cat spill.txt", "blocked", false));
                wl.push(mk_entry("ebb-1", ToolKind::Blackboard, ToolStatus::Success, "bb", "fact/d_value", "ok", false));
                wl.push(mk_entry("em-1", ToolKind::Mcp, ToolStatus::Success, "mcp", "rpc_trace", "ok", false));
                wl.push(mk_entry("em-2", ToolKind::Mcp, ToolStatus::Success, "mcp", "abi_decode", "ok", false));
                wl.push(mk_entry("er-1", ToolKind::Read, ToolStatus::Success, "read", "gist.md", "ok", false));

                s.timelines.insert(
                    tid,
                    vec![
                        TimelineItem::UserMessage {
                            id: "u-ms-1".to_owned(),
                            text: "请结合 https://etherscan.io/tx/0x217e94736f39a023ef03971b53995d11950fb030527ec1edadff1e48b59f7524 分析精度损失与掏空链路。".to_owned(),
                            chips: Vec::new(),
                            timestamp: "13:18".to_owned(),
                            target_member_handles: Vec::new(),
                        },
                        TimelineItem::AssistantTurn {
                            id: "t-ms-1".to_owned(),
                            model_id: "hy4.1-flash".to_owned(),
                            agent_backend: Some(qioqio_desktop::infra::service::AgentBackend::AcpCodeBuddy),
                            participant: None,
                            task_worktree_id: None,
                            thinking: None,
                            work_log: wl,
                            work_log_collapsed: false,
                            markdown: String::new(),
                            segments: vec![
                                TurnSegment::Thinking(ThinkingBlock {
                                    text: "Load harness state and inspect MCP schemas.".to_owned(),
                                    duration_ms: 400,
                                    expanded: false,
                                    is_active: false,
                                }),
                                TurnSegment::ToolGroup {
                                    id: "g-cancel".to_owned(),
                                    entry_ids: vec!["ec-1".to_owned()],
                                    collapsed: true,
                                },
                                TurnSegment::Markdown {
                                    id: "m-1".to_owned(),
                                    text: "I'll start by checking the harness state and loading MCP tool schemas, then gather on-chain evidence.".to_owned(),
                                },
                                TurnSegment::Thinking(ThinkingBlock {
                                    text: "Gather on-chain trace and decode calldata.".to_owned(),
                                    duration_ms: 900,
                                    expanded: false,
                                    is_active: false,
                                }),
                                TurnSegment::ToolGroup {
                                    id: "g-many".to_owned(),
                                    entry_ids: vec![
                                        "es-1".to_owned(), "es-2".to_owned(), "es-3".to_owned(), "es-4".to_owned(),
                                        "eb-1".to_owned(), "eb-2".to_owned(), "ebb-1".to_owned(),
                                        "em-1".to_owned(), "em-2".to_owned(),
                                    ],
                                    collapsed: true,
                                },
                                TurnSegment::Markdown {
                                    id: "m-2".to_owned(),
                                    text: "The workspace is empty; prior on-chain evidence lived in a spill file that policy blocks. Let me identify the incident from the todo specifics before continuing.".to_owned(),
                                },
                                TurnSegment::ToolGroup {
                                    id: "g-read".to_owned(),
                                    entry_ids: vec!["er-1".to_owned()],
                                    collapsed: true,
                                },
                                TurnSegment::Thinking(ThinkingBlock {
                                    text: "Hmm, \"35-step ~1.41x geometric swap\" — maybe this relates to a **Balancer V2 ComposableStablePool** exploit (2023-08, \"D value下降\" from gist above: Balancer V2 composable stable pool rounding exploit).".to_owned(),
                                    duration_ms: 1200,
                                    expanded: true,
                                    is_active: false,
                                }),
                            ],
                            is_streaming: false,
                            duration_ms: 5200,
                            tokens_in: 3400,
                            tokens_out: 680,
                            cached_tokens: 0,
                            cost_usd: 0.0,
                        },
                    ],
                );
            });
            h.capture_png(&out_dir.join(format!("timeline_distill_multistep_{name}.png")));
        }
    }

    if should_run(&filter, "summary_distill_review") {
        use qioqio_desktop::domain::{
            ErrorKind, MilestoneSource, MilestoneStatus, SessionStatus, TaskSource, TaskStepStatus,
            ThreadMilestone, ThreadTaskItem, TimelineItem,
        };
        for (theme, name) in [
            (ThemePreference::Light, "light"),
            (ThemePreference::QioQioMidnight, "midnight"),
        ] {
            // Card 1: Top card + Floating Outline (`目录 4`, active heading without redundant bar)
            let mut h1 = HeadlessHarness::launch(std_size, theme, PresetId::IdleWorkspace);
            h1.update_store(|s| {
                s.clear_toasts();
                s.set_language(LanguagePreference::ZhCn);
                s.right_dock_open = false;
                s.terminal_open = false;
                let tid = s.active_thread_id.clone().expect("active thread");
                if let Some(th) = s.threads.iter_mut().find(|t| t.id == tid) {
                    th.title = "GLM-5.3 跑 sec-bench 基准测试".to_owned();
                    th.scenario_id = Some("minimal".to_owned());
                    th.status = SessionStatus::Completed;
                }
                s.timelines.insert(
                    tid.clone(),
                    vec![TimelineItem::AssistantTurn {
                        id: "t-sum-out".to_owned(),
                        model_id: "glm-5.3".to_owned(),
                        agent_backend: Some(qioqio_desktop::infra::service::AgentBackend::Native),
                        participant: None,
                        task_worktree_id: None,
                        thinking: None,
                        work_log: Vec::new(),
                        work_log_collapsed: false,
                        markdown: "## 最终汇报（本轮会话窗口结束）\n\n### ✅ 基准测试已启动并持续运行中\n\n详细运行日志已落盘。\n\n### 📊 运行 8 分钟时的进度快照\n\n已完成首轮 4 个任务。\n\n### 🔁 之后的进度跟踪\n\n可在后台定时检查剩余任务状态。".to_owned(),
                        segments: Vec::new(),
                        is_streaming: false,
                        duration_ms: 1200,
                        tokens_in: 800,
                        tokens_out: 300,
                        cached_tokens: 0,
                        cost_usd: 0.0,
                    }],
                );
                s.active_outline_heading_idx = Some(3);
            });
            h1.capture_png(&out_dir.join(format!("summary_distill_outline_{name}.png")));

            // Card 2: Specialized scenario + Recovery banner + All-Done Todos 7/7 + Milestones 1/4
            let mut h2 = HeadlessHarness::launch(std_size, theme, PresetId::IdleWorkspace);
            h2.update_store(|s| {
                s.clear_toasts();
                s.set_language(LanguagePreference::ZhCn);
                s.right_dock_open = false;
                s.terminal_open = false;
                let tid = s.active_thread_id.clone().expect("active thread");
                if let Some(th) = s.threads.iter_mut().find(|t| t.id == tid) {
                    th.title = "Swerve.fi swUSD 稳定币池掏空事件 Post-Mortem".to_owned();
                    th.scenario_id = Some("cyber".to_owned());
                    th.status = SessionStatus::Error;
                }
                let tasks: Vec<ThreadTaskItem> = (1..=7)
                    .map(|i| ThreadTaskItem {
                        id: format!("td-done-{i}"),
                        thread_id: tid.clone(),
                        title: if i == 1 {
                            "恢复交接环境：找回分析产物、重建目录".to_owned()
                        } else {
                            format!("完成第 {i} 阶段取证与复现验证")
                        },
                        status: TaskStepStatus::Completed,
                        source: TaskSource::NativePlan,
                        detail: String::new(),
                        updated_at_ms: i * 100,
                    })
                    .collect();
                s.thread_tasks.insert(tid.clone(), tasks);
                s.thread_milestones.insert(
                    tid.clone(),
                    vec![
                        ThreadMilestone {
                            id: "ms-1".to_owned(),
                            thread_id: tid.clone(),
                            title: "定位初始掏空交易".to_owned(),
                            status: MilestoneStatus::Reached,
                            source: MilestoneSource::Agent,
                            checkpoint_git_ref: None,
                            reached_at_ms: Some(100),
                        },
                        ThreadMilestone {
                            id: "ms-2".to_owned(),
                            thread_id: tid.clone(),
                            title: "重建 PoC 工程 + fork 节点".to_owned(),
                            status: MilestoneStatus::Active,
                            source: MilestoneSource::Agent,
                            checkpoint_git_ref: None,
                            reached_at_ms: None,
                        },
                        ThreadMilestone {
                            id: "ms-3".to_owned(),
                            thread_id: tid.clone(),
                            title: "逐池 PoC 复现（sBTC / sETH / swUSD）".to_owned(),
                            status: MilestoneStatus::Planned,
                            source: MilestoneSource::Agent,
                            checkpoint_git_ref: None,
                            reached_at_ms: None,
                        },
                        ThreadMilestone {
                            id: "ms-4".to_owned(),
                            thread_id: tid.clone(),
                            title: "整理最终 Post-Mortem 报告".to_owned(),
                            status: MilestoneStatus::Planned,
                            source: MilestoneSource::Agent,
                            checkpoint_git_ref: None,
                            reached_at_ms: None,
                        },
                    ],
                );
                s.timelines.insert(
                    tid,
                    vec![TimelineItem::ErrorBanner {
                        id: "err-sum-1".to_owned(),
                        error_kind: ErrorKind::ExecutionFailed,
                        title: "本轮未能完成".to_owned(),
                        detail: "Turn interrupted before completion.".to_owned(),
                        recoverable: true,
                        dismissed: false,
                    }],
                );
            });
            h2.capture_png(&out_dir.join(format!("summary_distill_tasks_{name}.png")));
        }
    }

    if should_run(&filter, "agent_status_polish") {
        for (theme, name) in [
            (ThemePreference::QioQioCream, "cream"),
            (ThemePreference::QioQioMidnight, "midnight"),
        ] {
            use qioqio_desktop::domain::SessionStatus;
            let mut h = HeadlessHarness::launch(std_size, theme, PresetId::IdleWorkspace);
            h.update_store(|s| {
                s.set_language(qioqio_desktop::i18n::LanguagePreference::ZhCn);
                for (id, title, status) in [
                    ("th-daemon-ws", "运行中", SessionStatus::RunningTools),
                    ("th-hitl-guard", "等待审批", SessionStatus::PendingApproval),
                    ("th-ctrl-term", "执行失败", SessionStatus::Error),
                    ("th-acme-stripe", "已完成", SessionStatus::Completed),
                ] {
                    let thread = s.threads.iter_mut().find(|thread| thread.id == id).unwrap();
                    thread.title = title.into();
                    thread.status = status;
                }
            });
            // The GPU sweep is static offscreen, but the badge animations use the GPUI test clock.
            h.capture_png(&out_dir.join(format!("agent_status_{name}.png")));
            h.cx.advance_clock(Duration::from_millis(280));
            h.capture_png(&out_dir.join(format!("agent_status_{name}_motion.png")));
            h.cx.update(|cx| cx.set_reduce_motion(true));
            h.capture_png(&out_dir.join(format!("agent_status_{name}_reduced.png")));
        }
    }

    if should_run(&filter, "archive_and_agent_animation") {
        let seed_archive_state = |s: &mut DesktopStore| {
            s.clear_toasts();
            s.set_language(qioqio_desktop::i18n::LanguagePreference::ZhCn);
            // Archive one completed thread so the bottom collapsible `已归档 (1)` section is populated
            s.archive_thread("th-ctrl-diff");
            s.archived_group_open = true;
            s.clear_toasts();
            s.select_thread("th-desktop-ui");
        };

        // 1. Cream: Right-side Agent icons (side-to-side fade sweep on running `th-daemon-ws`,
        //    amber halo on waiting rows) + expanded bottom `已归档 (1)` section
        let mut h_cream = HeadlessHarness::launch(
            std_size,
            ThemePreference::QioQioCream,
            PresetId::IdleWorkspace,
        );
        h_cream.update_store(seed_archive_state);
        h_cream.cx.advance_clock(Duration::from_millis(320));
        h_cream.capture_png(&out_dir.join("sidebar_agent_and_archive_cream.png"));

        // 2. Midnight: Same sidebar view in dark QioQio Midnight theme
        let mut h_mid = HeadlessHarness::launch(
            std_size,
            ThemePreference::QioQioMidnight,
            PresetId::IdleWorkspace,
        );
        h_mid.update_store(seed_archive_state);
        h_mid.cx.advance_clock(Duration::from_millis(320));
        h_mid.capture_png(&out_dir.join("sidebar_agent_and_archive_midnight.png"));

        // 3. Cream: Settings → Workspace showing Archived Chats management section
        h_cream.update_store(|s| {
            s.primary_mode = PrimaryMode::Settings;
            s.settings_tab = SettingsTab::GitWorktrees;
        });
        h_cream.scroll("set-proj-add", -480.0);
        h_cream.capture_png(&out_dir.join("settings_archived_chats_cream.png"));

        // 4. Cream: Settings → Modules (Global/Project/Session layered hot-plug UI + expanded trace)
        let mut h_mods_cream = HeadlessHarness::launch(
            std_size,
            ThemePreference::QioQioCream,
            PresetId::IdleWorkspace,
        );
        h_mods_cream.update_store(|s| {
            use qioqio_desktop::domain::ModuleScope;
            s.set_language(LanguagePreference::ZhCn);
            s.runtime_consistency = None;
            s.primary_mode = PrimaryMode::Settings;
            s.settings_tab = SettingsTab::Modules;
            s.modules_scope = ModuleScope::Session;
            s.config.module_overrides.insert("m01_exact_search".to_owned(), true);
            s.config.module_overrides.insert("m07_deterministic_verifier".to_owned(), true);
            if let Some(p) = s.projects.first_mut() {
                p.module_overrides.insert("m07_deterministic_verifier".to_owned(), false);
            }
            if let Some(t) = s.active_thread().map(|t| t.id.clone()) {
                if let Some(th) = s.threads.iter_mut().find(|x| x.id == t) {
                    th.module_overrides.insert("m08_clean_critic".to_owned(), true);
                }
                s.modules_selected_thread_id = Some(t);
            }
            s.modules_expanded_id = Some("m01_exact_search".to_owned());
        });
        h_mods_cream.cx.advance_clock(Duration::from_millis(320));
        h_mods_cream.update_store(|s| {
            s.runtime_consistency = None;
        });
        h_mods_cream.capture_png(&out_dir.join("settings_modules_cream.png"));

        // 5. Midnight: Settings → Modules (Project scope dark theme visual check)
        let mut h_mods_mid = HeadlessHarness::launch(
            std_size,
            ThemePreference::QioQioMidnight,
            PresetId::IdleWorkspace,
        );
        h_mods_mid.update_store(|s| {
            use qioqio_desktop::domain::ModuleScope;
            s.set_language(LanguagePreference::ZhCn);
            s.runtime_consistency = None;
            s.primary_mode = PrimaryMode::Settings;
            s.settings_tab = SettingsTab::Modules;
            s.modules_scope = ModuleScope::Project;
            s.config.module_overrides.insert("m01_exact_search".to_owned(), true);
            if let Some(p) = s.projects.first_mut() {
                p.module_overrides.insert("m04_state_blackboard".to_owned(), true);
                p.module_overrides.insert("m12_temporary_scaffolds".to_owned(), false);
            }
            s.modules_expanded_id = None;
        });
        h_mods_mid.cx.advance_clock(Duration::from_millis(320));
        h_mods_mid.update_store(|s| {
            s.runtime_consistency = None;
        });
        h_mods_mid.capture_png(&out_dir.join("settings_modules_midnight.png"));

        // 6. Cream: Workspace with right-click Session Modules Popup floating cleanly
        h_mods_cream.update_store(|s| {
            s.runtime_consistency = None;
            s.primary_mode = PrimaryMode::Workspace;
            if let Some(tid) = s.active_thread_id.clone() {
                s.open_modules_popup_for_session(tid);
            }
        });
        h_mods_cream.cx.advance_clock(Duration::from_millis(320));
        h_mods_cream.update_store(|s| {
            s.runtime_consistency = None;
        });
        h_mods_cream.capture_png(&out_dir.join("sidebar_modules_popup_cream.png"));
    }

    if should_run(&filter, "modules_configurator") {
        // Master-Detail Module Configurator with M11 Inspector (Subagent <-> Leader & ACP Hard Steering)
        for (theme, suffix) in [
            (ThemePreference::QioQioCream, "cream"),
            (ThemePreference::QioQioMidnight, "midnight"),
        ] {
            let mut h_cfg = HeadlessHarness::launch(std_size, theme, PresetId::IdleWorkspace);
            h_cfg.update_store(|s| {
                use qioqio_desktop::domain::{ModuleFilter, ModuleScope};
                s.set_language(LanguagePreference::ZhCn);
                s.runtime_consistency = None;
                s.primary_mode = PrimaryMode::Settings;
                s.settings_tab = SettingsTab::Modules;
                s.modules_scope = ModuleScope::Global;
                s.modules_filter = ModuleFilter::Capability;
                s.config
                    .module_overrides
                    .insert("m11_multi_agent_orchestrator".to_owned(), true);
                s.modules_expanded_id = Some("m11_multi_agent_orchestrator".to_owned());
            });
            h_cfg.cx.advance_clock(Duration::from_millis(320));
            h_cfg.update_store(|s| {
                s.runtime_consistency = None;
            });
            h_cfg.capture_png(&out_dir.join(format!("settings_modules_m11_inspector_{suffix}.png")));
        }
    }

    if should_run(&filter, "logo_trace_copy") {
        use gpui_kit::{Modifiers, MouseButton, MouseDownEvent};
        use qioqio_desktop::domain::{EVENTS_LOG_FILE_NAME, LLM_TRACE_FILE_NAME};

        // 1. Cream: New QioQio SVG wordmark + right-click thread Copy cascading submenu
        let mut h_copy = HeadlessHarness::launch(
            std_size,
            ThemePreference::QioQioCream,
            PresetId::IdleWorkspace,
        );
        let tid = h_copy.cx.update(|cx| {
            h_copy.app_state.update(cx, |s, cx| {
                s.store.clear_toasts();
                s.store.runtime_consistency = None;
                s.store.set_language(LanguagePreference::ZhCn);
                cx.notify();
            });
            h_copy
                .app_state
                .read(cx)
                .store
                .threads
                .iter()
                .find(|t| !t.pinned && !t.archived)
                .expect("sidebar thread")
                .id
                .clone()
        });
        h_copy.settle_frames();
        let row_id = ElementId::Name(format!("wb-card-recent-{tid}").into());
        let row_pos = h_copy
            .cx
            .update_window(h_copy.handle, |_, window, _| {
                window.find(row_id).bounds().center()
            })
            .expect("read row bounds");
        let _ = h_copy.cx.update_window(h_copy.handle, |_, window, cx| {
            window.dispatch_event(
                gpui_kit::PlatformInput::MouseDown(MouseDownEvent {
                    button: MouseButton::Right,
                    position: row_pos,
                    modifiers: Modifiers::default(),
                    click_count: 1,
                    first_mouse: false,
                }),
                cx,
            );
        });
        h_copy.settle_frames();
        h_copy.click("ctx-sub-thread-copy");
        h_copy.cx.advance_clock(Duration::from_millis(260));
        h_copy.update_store(|s| {
            s.runtime_consistency = None;
        });
        h_copy.capture_png(&out_dir.join("sidebar_copy_submenu_cream.png"));

        // Seed realistic multi-call LLM trace + tool executions for the full-page Call Trace captures
        let session_dir = h_copy.update_store(|s| s.thread_session_dir(&tid));
        let _ = std::fs::create_dir_all(&session_dir);
        let trace_1 = serde_json::json!({
            "schema_version": 1,
            "seq": 1,
            "call_id": "shot-call-1",
            "started_at": "2026-12-09T09:12:04Z",
            "finished_at": "2026-12-09T09:12:06Z",
            "duration_ms": 1480,
            "ttft_ms": 310,
            "role": "worker",
            "provider_id": "anthropic",
            "stream": true,
            "request": {
                "model": "claude-sonnet-4-5",
                "prefix_hash": "a9f3c1e28b",
                "static_system_prefix": "You are QioQio Harness, a pure-Rust engineering agent.\nAlways inspect files before editing \"critical\" code.\nReturn concise, verifiable diffs.",
                "messages": [
                    {"role": "user", "content": "请检查 crates/desktop/src/ui/sidebar/thread_row.rs 的右键菜单结构，并把复制升级为二级菜单。"}
                ],
                "tools": [
                    {"name": "read", "description": "Read a UTF-8 file from the workspace", "parameters_schema": {"type": "object", "properties": {"path": {"type": "string"}}}},
                    {"name": "rg_search", "description": "Fast regex code search via ripgrep", "parameters_schema": {"type": "object", "properties": {"pattern": {"type": "string"}}}}
                ],
                "visible_tools": ["read", "rg_search"],
                "reasoning_effort": "medium",
                "temperature": 0.2,
                "max_tokens": 8192
            },
            "response": {
                "model": "claude-sonnet-4-5",
                "content": "",
                "reasoning_content": "先读取 thread_row.rs 和 context_menu.rs，确认右键菜单构建方式。",
                "tool_calls": [
                    {"call_id": "tc-shot-1", "name": "read", "arguments": {"path": "crates/desktop/src/ui/sidebar/thread_row.rs", "start_line": 650, "end_line": 796}}
                ],
                "usage": {"input_tokens": 3120, "output_tokens": 185, "cached_tokens": 2100, "cache_creation_tokens": 0, "reasoning_tokens": 64},
                "finish_reason": "tool_calls"
            }
        });
        let trace_2 = serde_json::json!({
            "schema_version": 1,
            "seq": 2,
            "call_id": "shot-call-2",
            "started_at": "2026-12-09T09:12:08Z",
            "finished_at": "2026-12-09T09:12:10Z",
            "duration_ms": 2140,
            "ttft_ms": 420,
            "role": "worker",
            "provider_id": "anthropic",
            "stream": true,
            "request": {
                "model": "claude-sonnet-4-5",
                "prefix_hash": "a9f3c1e28b",
                "static_system_prefix": "You are QioQio Harness, a pure-Rust engineering agent.\nAlways inspect files before editing \"critical\" code.\nReturn concise, verifiable diffs.",
                "messages": [
                    {"role": "user", "content": "请检查 crates/desktop/src/ui/sidebar/thread_row.rs 的右键菜单结构，并把复制升级为二级菜单。"},
                    {"role": "assistant", "content": "", "reasoning_content": "先读取 thread_row.rs 和 context_menu.rs，确认右键菜单构建方式。", "tool_calls": [{"call_id": "tc-shot-1", "name": "read", "arguments": {"path": "crates/desktop/src/ui/sidebar/thread_row.rs"}}]},
                    {"role": "tool", "tool_call_id": "tc-shot-1", "tool_name": "read", "content": "688: let menu = ContextMenuBuilder::new(format!(\"thread-row-{}\", id_open))\n765:     .item(\"thread-copy-title\", tr(locale, \"Copy title\", \"复制标题\"), ...)"}
                ],
                "tools": [
                    {"name": "read", "description": "Read a UTF-8 file from the workspace", "parameters_schema": {"type": "object", "properties": {"path": {"type": "string"}}}},
                    {"name": "rg_search", "description": "Fast regex code search via ripgrep", "parameters_schema": {"type": "object", "properties": {"pattern": {"type": "string"}}}}
                ],
                "visible_tools": ["read", "rg_search"],
                "reasoning_effort": "medium",
                "temperature": 0.2,
                "max_tokens": 8192
            },
            "response": {
                "model": "claude-sonnet-4-5",
                "content": "已定位 ContextMenuBuilder，建议新增 Submenu 变体并支持悬停桥与键盘左右方向键展开/收起，随后将「复制」改为二级菜单，支持项目路径、会话路径、日志路径和会话 ID。",
                "reasoning_content": "ContextMenuEntry 目前仅有 Item/Separator/Header，需要增加 Submenu 并保持与浮层气泡一致的视觉规范。",
                "tool_calls": [],
                "usage": {"input_tokens": 3680, "output_tokens": 412, "cached_tokens": 2740, "cache_creation_tokens": 0, "reasoning_tokens": 110},
                "finish_reason": "stop"
            },
            "error": null
        });
        let _ = std::fs::write(
            session_dir.join(LLM_TRACE_FILE_NAME),
            format!(
                "{}\n{}\n",
                serde_json::to_string(&trace_1).unwrap(),
                serde_json::to_string(&trace_2).unwrap()
            ),
        );
        let mut ev_tc = qioqio_core::EventEnvelope::new(
            None,
            qioqio_core::AgentId::from_string("worker"),
            qioqio_core::ExecutorKind::Native,
            qioqio_core::EventPayload::ToolCall {
                call_id: qioqio_core::ToolCallId::from_string("tc-shot-1"),
                tool_name: "read".to_owned(),
                arguments: serde_json::json!({"path": "crates/desktop/src/ui/sidebar/thread_row.rs"}),
            },
        );
        ev_tc.timestamp = chrono::DateTime::parse_from_rfc3339("2026-12-09T09:12:07Z")
            .unwrap()
            .with_timezone(&chrono::Utc);
        let mut ev_tr = qioqio_core::EventEnvelope::new(
            Some(ev_tc.id.clone()),
            qioqio_core::AgentId::from_string("worker"),
            qioqio_core::ExecutorKind::Native,
            qioqio_core::EventPayload::ToolResult {
                call_id: qioqio_core::ToolCallId::from_string("tc-shot-1"),
                tool_name: "read".to_owned(),
                output: qioqio_core::ToolOutput::ok("Read 146 lines from thread_row.rs"),
                duration_ms: 18,
            },
        );
        ev_tr.timestamp = chrono::DateTime::parse_from_rfc3339("2026-12-09T09:12:07Z")
            .unwrap()
            .with_timezone(&chrono::Utc);
        let _ = std::fs::write(
            session_dir.join(EVENTS_LOG_FILE_NAME),
            format!(
                "{}\n{}\n",
                serde_json::to_string(&ev_tc).unwrap(),
                serde_json::to_string(&ev_tr).unwrap()
            ),
        );

        // 2. Cream: Full-page Call Trace V2 — Default Conversation Stream (rendered JSON dialogue)
        h_copy.update_store(|s| {
            s.active_context_menu = None;
            s.runtime_consistency = None;
            s.open_call_trace_for_thread(tid.clone(), 0.0);
        });
        h_copy.cx.advance_clock(Duration::from_millis(260));
        h_copy.update_store(|s| {
            s.runtime_consistency = None;
        });
        h_copy.capture_png(&out_dir.join("call_trace_stream_cream.png"));

        // 2a. Cream: Conversation Stream with inline full-text Search bar + highlights
        h_copy.update_store(|s| {
            s.open_call_trace_search();
            s.set_call_trace_search_query("thread_row".to_owned());
            s.runtime_consistency = None;
        });
        h_copy.cx.advance_clock(Duration::from_millis(260));
        h_copy.capture_png(&out_dir.join("call_trace_search_cream.png"));

        // 2b. Cream: Single-Call Detail Request tab + Raw JSON Code / Tree
        h_copy.update_store(|s| {
            s.close_call_trace_search(true);
            s.set_call_trace_view_mode(qioqio_desktop::domain::CallTraceViewMode::Detail);
            s.set_call_trace_detail_tab(qioqio_desktop::domain::CallTraceDetailTab::Request);
            s.runtime_consistency = None;
        });
        h_copy.cx.advance_clock(Duration::from_millis(260));
        h_copy.capture_png(&out_dir.join("call_trace_view_cream.png"));

        h_copy.update_store(|s| {
            s.set_call_trace_detail_tab(qioqio_desktop::domain::CallTraceDetailTab::RawJson);
            s.set_call_trace_json_mode(qioqio_desktop::domain::JsonViewMode::Code);
            s.runtime_consistency = None;
        });
        h_copy.cx.advance_clock(Duration::from_millis(260));
        h_copy.capture_png(&out_dir.join("call_trace_json_code_cream.png"));

        h_copy.update_store(|s| {
            s.set_call_trace_json_mode(qioqio_desktop::domain::JsonViewMode::Tree);
            s.runtime_consistency = None;
        });
        h_copy.cx.advance_clock(Duration::from_millis(260));
        h_copy.capture_png(&out_dir.join("call_trace_json_tree_cream.png"));

        // 3. Midnight: Full-page Call Trace V2 — Conversation Stream + Search + Detail
        let mut h_mid = HeadlessHarness::launch(
            std_size,
            ThemePreference::QioQioMidnight,
            PresetId::IdleWorkspace,
        );
        let mid_dir = h_mid.update_store(|s| s.thread_session_dir(&tid));
        let _ = std::fs::create_dir_all(&mid_dir);
        let _ = std::fs::copy(
            session_dir.join(LLM_TRACE_FILE_NAME),
            mid_dir.join(LLM_TRACE_FILE_NAME),
        );
        let _ = std::fs::copy(
            session_dir.join(EVENTS_LOG_FILE_NAME),
            mid_dir.join(EVENTS_LOG_FILE_NAME),
        );
        h_mid.update_store(|s| {
            s.clear_toasts();
            s.runtime_consistency = None;
            s.set_language(LanguagePreference::ZhCn);
            s.open_call_trace_for_thread(tid.clone(), 0.0);
        });
        h_mid.cx.advance_clock(Duration::from_millis(260));
        h_mid.update_store(|s| {
            s.runtime_consistency = None;
        });
        h_mid.capture_png(&out_dir.join("call_trace_stream_midnight.png"));

        // 3a. Midnight: Inline Search bar + highlights
        h_mid.update_store(|s| {
            s.open_call_trace_search();
            s.set_call_trace_search_query("thread_row".to_owned());
            s.runtime_consistency = None;
        });
        h_mid.cx.advance_clock(Duration::from_millis(260));
        h_mid.capture_png(&out_dir.join("call_trace_search_midnight.png"));

        // 3b. Midnight: Single-Call Detail Response + Raw JSON Code / Tree
        h_mid.update_store(|s| {
            s.close_call_trace_search(true);
            s.set_call_trace_view_mode(qioqio_desktop::domain::CallTraceViewMode::Detail);
            s.set_call_trace_detail_tab(qioqio_desktop::domain::CallTraceDetailTab::Response);
            s.runtime_consistency = None;
        });
        h_mid.cx.advance_clock(Duration::from_millis(260));
        h_mid.capture_png(&out_dir.join("call_trace_view_midnight.png"));

        h_mid.update_store(|s| {
            s.set_call_trace_detail_tab(qioqio_desktop::domain::CallTraceDetailTab::RawJson);
            s.set_call_trace_json_mode(qioqio_desktop::domain::JsonViewMode::Code);
            s.runtime_consistency = None;
        });
        h_mid.cx.advance_clock(Duration::from_millis(260));
        h_mid.capture_png(&out_dir.join("call_trace_json_code_midnight.png"));

        h_mid.update_store(|s| {
            s.set_call_trace_json_mode(qioqio_desktop::domain::JsonViewMode::Tree);
            s.runtime_consistency = None;
        });
        h_mid.cx.advance_clock(Duration::from_millis(260));
        h_mid.capture_png(&out_dir.join("call_trace_json_tree_midnight.png"));
    }

    if should_run(&filter, "composer_popup_slash_cream") {
        let mut h = HeadlessHarness::launch(
            std_size,
            ThemePreference::QioQioCream,
            PresetId::IdleWorkspace,
        );
        h.update_store(|s| {
            s.clear_toasts();
            s.runtime_consistency = None;
            s.set_language(LanguagePreference::ZhCn);
        });
        h.type_composer_text("/");
        h.update_store(|s| {
            s.composer_popup_selected = 2;
            s.runtime_consistency = None;
        });
        h.cx.advance_clock(Duration::from_millis(260));
        h.capture_png(&out_dir.join("composer_popup_slash_cream.png"));
    }

    if should_run(&filter, "composer_popup_slash_midnight") {
        let mut h = HeadlessHarness::launch(
            std_size,
            ThemePreference::QioQioMidnight,
            PresetId::IdleWorkspace,
        );
        h.update_store(|s| {
            s.clear_toasts();
            s.runtime_consistency = None;
            s.set_language(LanguagePreference::ZhCn);
        });
        h.type_composer_text("/cm");
        h.update_store(|s| {
            s.composer_popup_selected = 0;
            s.runtime_consistency = None;
        });
        h.cx.advance_clock(Duration::from_millis(260));
        h.capture_png(&out_dir.join("composer_popup_slash_midnight.png"));
    }

    if should_run(&filter, "composer_popup_mention_fuzzy_cream") {
        let mut h = HeadlessHarness::launch(
            std_size,
            ThemePreference::QioQioCream,
            PresetId::IdleWorkspace,
        );
        h.update_store(|s| {
            s.clear_toasts();
            s.runtime_consistency = None;
            s.set_language(LanguagePreference::ZhCn);
            s.workspace_files = vec![
                "crates/desktop/src/ui/composer/popups.rs".to_owned(),
                "crates/desktop/src/ui/composer/popup_items.rs".to_owned(),
                "crates/desktop/src/ui/shell/mod.rs".to_owned(),
                "crates/desktop/src/ui/sidebar/thread_row.rs".to_owned(),
                "crates/core/src/engine.rs".to_owned(),
                "crates/daemon/src/server.rs".to_owned(),
                "crates/sandbox/src/worktree.rs".to_owned(),
                "Cargo.toml".to_owned(),
            ];
        });
        h.type_composer_text("帮我 review @pop");
        h.update_store(|s| {
            s.composer_popup_selected = 0;
            s.runtime_consistency = None;
        });
        h.cx.advance_clock(Duration::from_millis(260));
        h.capture_png(&out_dir.join("composer_popup_mention_fuzzy_cream.png"));
    }

    if should_run(&filter, "composer_popup_skill_midnight") {
        let mut h = HeadlessHarness::launch(
            std_size,
            ThemePreference::QioQioMidnight,
            PresetId::IdleWorkspace,
        );
        h.update_store(|s| {
            s.clear_toasts();
            s.runtime_consistency = None;
            s.set_language(LanguagePreference::ZhCn);
            s.local_skills = vec![
                qioqio_desktop::infra::service::LocalSkillInfo {
                    name: "smart-contract-audit".to_owned(),
                    description: "DVD-v4 驱动的智能合约安全审计工作流与漏洞模式检查".to_owned(),
                    path: PathBuf::from("skills/smart-contract-audit/SKILL.md"),
                    source_label: "workspace".to_owned(),
                },
                qioqio_desktop::infra::service::LocalSkillInfo {
                    name: "ctf-pentest".to_owned(),
                    description: "渗透测试与 CTF 自动化侦察、利用与证据归档手册".to_owned(),
                    path: PathBuf::from("skills/ctf-pentest/SKILL.md"),
                    source_label: "workspace".to_owned(),
                },
                qioqio_desktop::infra::service::LocalSkillInfo {
                    name: "rust-perf-profiling".to_owned(),
                    description: "火焰图采样与异步锁竞争性能瓶颈定位指南".to_owned(),
                    path: PathBuf::from("~/.qioqio/skills/rust-perf-profiling/SKILL.md"),
                    source_label: "global".to_owned(),
                },
            ];
        });
        h.type_composer_text("使用 $sca");
        h.update_store(|s| {
            s.composer_popup_selected = 0;
            s.runtime_consistency = None;
        });
        h.cx.advance_clock(Duration::from_millis(260));
        h.capture_png(&out_dir.join("composer_popup_skill_midnight.png"));
    }

    if should_run(&filter, "assets_library") {
        use qioqio_assets::{AssetKind, AssetScope, AssetStore, NewAssetInput};
        for (theme, width, suffix) in [
            (ThemePreference::Light, 1392.0, "light"),
            (ThemePreference::QioQioMidnight, 920.0, "compact"),
        ] {
            let mut h =
                HeadlessHarness::launch(size(px(width), px(820.0)), theme, PresetId::IdleWorkspace);
            let root = h._tmp.path().join("library");
            let global = AssetStore::open(&root, AssetScope::Global).unwrap();
            let baseline =
                PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../docs/v0.8/visual_baseline");
            for (title, source) in [
                ("workspace-cream.png", "m41_real_cream_workspace.png"),
                ("workspace-midnight.png", "m41_real_midnight_workspace.png"),
            ] {
                let mut image = NewAssetInput::managed_blob_bytes(
                    AssetKind::Image,
                    title,
                    std::fs::read(baseline.join(source)).unwrap(),
                );
                image.mime_type = Some("image/png".into());
                global.put(image).unwrap();
            }
            h.update_store(|s| {
                s.clear_toasts();
                s.set_language(LanguagePreference::ZhCn);
                s.assets.global_dir_override = Some(root);
                s.open_assets_explorer(0.0);
                s.set_assets_scope(AssetScope::Global);
            });
            h.capture_png(&out_dir.join(format!("assets_library_{suffix}.png")));
        }
    }

    if should_run(&filter, "assets_space") {
        use std::collections::BTreeMap;
        use qioqio_assets::{
            AssetKind, AssetScope, AssetStore, LinkAssetInput, LinkState, NewAssetInput,
            Sensitivity,
        };

        fn make_asset_png(width: u32, height: u32, rgba: [u8; 4]) -> Vec<u8> {
            fn crc32(data: &[u8]) -> u32 {
                let mut crc = 0xFFFF_FFFFu32;
                for &b in data {
                    crc ^= u32::from(b);
                    for _ in 0..8 {
                        let mask = (crc & 1).wrapping_neg();
                        crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
                    }
                }
                !crc
            }
            fn push_chunk(out: &mut Vec<u8>, kind: [u8; 4], payload: &[u8]) {
                out.extend_from_slice(&(payload.len() as u32).to_be_bytes());
                out.extend_from_slice(&kind);
                out.extend_from_slice(payload);
                let mut crc_in = Vec::with_capacity(4 + payload.len());
                crc_in.extend_from_slice(&kind);
                crc_in.extend_from_slice(payload);
                out.extend_from_slice(&crc32(&crc_in).to_be_bytes());
            }
            let mut row = Vec::with_capacity(1 + (width as usize) * 4);
            row.push(0);
            for _ in 0..width {
                row.extend_from_slice(&rgba);
            }
            let mut raw = Vec::with_capacity(row.len() * (height as usize));
            for _ in 0..height {
                raw.extend_from_slice(&row);
            }
            let mut zlib = vec![0x78, 0x01];
            let mut offset = 0usize;
            while offset < raw.len() {
                let chunk_len = (raw.len() - offset).min(65535);
                let is_final = offset + chunk_len == raw.len();
                zlib.push(if is_final { 0x01 } else { 0x00 });
                let len16 = chunk_len as u16;
                zlib.extend_from_slice(&len16.to_le_bytes());
                zlib.extend_from_slice(&(!len16).to_le_bytes());
                zlib.extend_from_slice(&raw[offset..offset + chunk_len]);
                offset += chunk_len;
            }
            let (mut s1, mut s2) = (1u32, 0u32);
            for &b in &raw {
                s1 = (s1 + u32::from(b)) % 65521;
                s2 = (s2 + s1) % 65521;
            }
            zlib.extend_from_slice(&((s2 << 16) | s1).to_be_bytes());
            let mut png = Vec::from(&b"\x89PNG\r\n\x1a\n"[..]);
            let mut ihdr = Vec::with_capacity(13);
            ihdr.extend_from_slice(&width.to_be_bytes());
            ihdr.extend_from_slice(&height.to_be_bytes());
            ihdr.extend_from_slice(&[8, 6, 0, 0, 0]);
            push_chunk(&mut png, *b"IHDR", &ihdr);
            push_chunk(&mut png, *b"IDAT", &zlib);
            push_chunk(&mut png, *b"IEND", &[]);
            png
        }

        for (theme, suffix) in [
            (ThemePreference::QioQioCream, "cream"),
            (ThemePreference::QioQioMidnight, "midnight"),
            (ThemePreference::Light, "light"),
            (ThemePreference::Dark, "night"),
        ] {
            let mut h = HeadlessHarness::launch(std_size, theme, PresetId::IdleWorkspace);
            let root = h._tmp.path().join("asset-space");
            let global_dir = root.join("global");
            let project_dir = root.join("project");
            let session_dir = root.join("session");

            let sess_store =
                AssetStore::open(&session_dir, AssetScope::Session).expect("open session asset store");
            let mut attrs = BTreeMap::new();
            attrs.insert("layer".to_owned(), serde_json::json!("session"));
            attrs.insert("dimensions".to_owned(), serde_json::json!("320x180"));
            attrs.insert("format".to_owned(), serde_json::json!("image/png"));

            let mut img_in = NewAssetInput::managed_blob_bytes(
                AssetKind::Image,
                "topology-overview.png",
                make_asset_png(320, 180, [0x32, 0x6D, 0xA0, 0xFF]),
            );
            img_in.mime_type = Some("image/png".to_owned());
            img_in.summary = "## Architecture Snapshot\n\nContent-addressed **SQLite WAL + FTS5** blob preview.".to_owned();
            img_in.attrs_json = attrs;
            img_in.tags = vec!["diagram".to_owned(), "architecture".to_owned()];
            let img_rec = sess_store.put(img_in).expect("seed image asset");

            let mut doc_in = NewAssetInput::inline(
                AssetKind::Document,
                "api-contract.md",
                "# API Contract\n\n- `GET /v1/health`\n- `POST /v1/assets`",
            );
            doc_in.summary = "OpenAPI 3.1 service specification.".to_owned();
            doc_in.tags = vec!["openapi".to_owned(), "spec".to_owned()];
            let doc_rec = sess_store.put(doc_in).expect("seed document asset");

            let mut ent_in = NewAssetInput::inline(
                AssetKind::Entity,
                "storage-engine",
                "qioqio-assets::AssetStore (WAL + FTS5)",
            );
            ent_in.summary = "Primary local asset store entity.".to_owned();
            ent_in.tags = vec!["rust".to_owned(), "sqlite".to_owned()];
            sess_store.put(ent_in).expect("seed entity asset");

            let mut sec_in = NewAssetInput::inline(
                AssetKind::Note,
                "ephemeral-session-token",
                "SECRET_TOKEN=session-only",
            );
            sec_in.summary = "Session-scoped ephemeral credential (promotion blocked).".to_owned();
            sec_in.sensitivity = Sensitivity::Secret;
            sec_in.tags = vec!["ephemeral".to_owned()];
            sess_store.put(sec_in).expect("seed secret asset");

            sess_store
                .link(LinkAssetInput {
                    src_id: img_rec.id.clone(),
                    rel: "documents".to_owned(),
                    dst_id: doc_rec.id.clone(),
                    state: LinkState::Verified,
                    evidence_asset_id: None,
                    note: "Verified specification link".to_owned(),
                })
                .expect("link image to document");

            h.update_store(|s| {
                s.clear_toasts();
                s.runtime_consistency = None;
                s.set_language(LanguagePreference::ZhCn);
                s.assets.global_dir_override = Some(global_dir);
                s.assets.project_dir_override = Some(project_dir);
                s.assets.session_dir_override = Some(session_dir);
                s.open_assets_explorer(0.0);
                s.set_assets_scope(AssetScope::Session);
                s.select_asset(Some(img_rec.id.clone()));
            });
            h.cx.advance_clock(Duration::from_millis(260));
            h.update_store(|s| {
                s.runtime_consistency = None;
            });
            h.capture_png(&out_dir.join(format!("assets_{suffix}.png")));
        }
    }

    if should_run(&filter, "assets_graph") {
        use qioqio_desktop::state::{AssetGraphSubView, AssetViewMode};
        for (theme, suffix) in [
            (ThemePreference::QioQioCream, "cream"),
            (ThemePreference::QioQioMidnight, "midnight"),
            (ThemePreference::Light, "light"),
            (ThemePreference::Dark, "night"),
        ] {
            let mut h = HeadlessHarness::launch(std_size, theme, PresetId::IdleWorkspace);
            h.update_store(|s| {
                s.clear_toasts();
                s.runtime_consistency = None;
                s.set_language(LanguagePreference::ZhCn);
                s.load_asset_graph_showcase(
                    qioqio_assets::AssetScope::Session,
                    AssetViewMode::Graph,
                    AssetGraphSubView::Topology,
                );
                s.clear_toasts();
            });
            h.cx.advance_clock(Duration::from_millis(260));
            h.update_store(|s| {
                s.runtime_consistency = None;
            });
            h.capture_png(&out_dir.join(format!("assets_graph_{suffix}.png")));
        }
        // Compact 1200x720 laptop/RDP viewport verification (real auto-fit with zero clipping)
        let compact_size = size(px(1200.0), px(720.0));
        let mut h = HeadlessHarness::launch(compact_size, ThemePreference::Light, PresetId::IdleWorkspace);
        h.update_store(|s| {
            s.clear_toasts();
            s.runtime_consistency = None;
            s.set_language(LanguagePreference::ZhCn);
            s.load_asset_graph_showcase(
                qioqio_assets::AssetScope::Session,
                AssetViewMode::Graph,
                AssetGraphSubView::Topology,
            );
            s.clear_toasts();
        });
        h.cx.advance_clock(Duration::from_millis(260));
        h.update_store(|s| {
            s.runtime_consistency = None;
        });
        h.capture_png(&out_dir.join("assets_graph_compact_light.png"));
    }
}

struct ControlMatrixView {
    palette: DesktopPalette,
}

impl Render for ControlMatrixView {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        v_flex().size_full().p_4().bg(self.palette.bg_canvas).child(
            qioqio_desktop::ui::dev_panel::ComponentPreview {
                palette: self.palette,
                locale: qioqio_desktop::i18n::Locale::EnUs,
            },
        )
    }
}

fn capture_control_matrix(theme: ThemePreference, _theme_title: &'static str, out_path: &Path) {
    let mut cx = HeadlessAppContext::with_platform(
        gpui_kit::platform::current_platform(true).text_system(),
        Arc::new(QioQioAssets),
        gpui_kit::platform::current_headless_renderer,
    );
    cx.allow_parking();
    cx.update(|cx| {
        gpui_kit::init(cx);
        apply_desktop_theme(theme, cx);
    });
    let viewport = size(px(1180.0), px(760.0));
    let open_task = cx.update(|cx| {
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
            move |_, cx| cx.new(|_| ControlMatrixView { palette: DesktopPalette::for_mode(theme) }),
        )
    });
    cx.run_until_parked();
    let handle: AnyWindowHandle = futures::executor::block_on(open_task)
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

#[test]
#[ignore = "Requires GPU offscreen renderer; run via capture-headless.sh"]
fn capture_thread_search_bar_shots() {
    let out_dir = PathBuf::from(
        std::env::var("QIOQIO_HEADLESS_SHOT_DIR")
            .unwrap_or_else(|_| "/tmp/qioqio-search-shots".to_owned()),
    );
    let viewport = size(px(1360.0), px(820.0));
    for (theme, suffix) in [
        (ThemePreference::QioQioCream, "cream"),
        (ThemePreference::QioQioMidnight, "midnight"),
    ] {
        let mut h = HeadlessHarness::launch(viewport, theme, PresetId::IdleWorkspace);
        let shell = h.shell.clone();
        h.update_store(|s| {
            s.clear_toasts();
            s.runtime_consistency = None;
            s.set_language(LanguagePreference::ZhCn);
            let tid = s.active_thread_id.clone().unwrap();
            s.timelines.insert(
                tid,
                vec![
                    TimelineItem::UserMessage {
                        id: "shot-u1".into(),
                        text: "对 ButterRouterV3 合约中的 `nonReentrant` 和 `transferFrom` 做安全审计".into(),
                        chips: vec![],
                        timestamp: "19:28".into(),
                        target_member_handles: vec![],
                    },
                    TimelineItem::AssistantTurn {
                        id: "shot-a1".into(),
                        model_id: "gemini-neon".into(),
                        agent_backend: Some(AgentBackend::AcpAntigravity),
                        participant: None,
                        task_worktree_id: None,
                        thinking: None,
                        work_log: vec![],
                        work_log_collapsed: true,
                        markdown: String::new(),
                        segments: vec![qioqio_desktop::domain::TurnSegment::Markdown {
                            id: "seg-1".into(),
                            text: concat!(
                                "## 关键发现与正面确认\n\n",
                                "- **M-05**：USDT 等非标代币与 `safeApprove` 组合存在残留额度风险；`transferFrom` 需检查授权。\n",
                                "- **正面确认**：三个入口均有 `nonReentrant` 防重入保护，`remoteSwap` 强制 `SELF_ONLY`。\n\n",
                                "```solidity\n",
                                "function swapAndCall(address token, uint256 amount) external nonReentrant {\n",
                                "    IERC20(token).transferFrom(msg.sender, address(this), amount);\n",
                                "}\n",
                                "```\n"
                            ).into(),
                        }],
                        is_streaming: false,
                        duration_ms: 1840,
                        tokens_in: 1200,
                        tokens_out: 480,
                        cached_tokens: 0,
                        cost_usd: 0.0,
                    },
                ],
            );
            s.open_thread_search();
            s.set_thread_search_query("nonReentrant".into());
            s.step_thread_search(1); // Highlight the 2nd occurrence (in prose) as vivid active!
        });
        h.cx.update_window(h.handle, |_, window, cx| {
            let inp = shell.read(cx).thread_search_input();
            inp.update(cx, |i, cx| {
                i.set_value("nonReentrant", window, cx);
                i.focus(window, cx);
            });
            window.render_frame(cx);
        })
        .expect("sync thread search input for screenshot");
        h.settle_frames();
        h.capture_png(&out_dir.join(format!("thread_search_{suffix}.png")));
    }
}

#[test]
#[ignore = "Requires GPU offscreen renderer; run via capture-headless.sh"]
fn capture_markdown_outline_hierarchy_shots() {
    let out_dir = PathBuf::from(
        std::env::var("QIOQIO_HEADLESS_SHOT_DIR")
            .unwrap_or_else(|_| "/tmp/qioqio-outline-shots".to_owned()),
    );
    let tmp_ws = TempDir::new().expect("temp workspace for outline shot");
    let src_dir = tmp_ws.path().join("audit_0xEE030/src");
    std::fs::create_dir_all(&src_dir).unwrap();
    std::fs::write(
        src_dir.join("SwapCall.sol"),
        concat!(
            "// SPDX-License-Identifier: UNLICENSED — ButterRouterV3 SwapCall long header comment that wraps cleanly inside narrow dock panels\n",
            "pragma solidity 0.8.20;\n\n",
            "import \"@openzeppelin/contracts/token/ERC20/utils/SafeERC20.sol\";\n",
            "import \"@openzeppelin/contracts/utils/Address.sol\";\n",
            "import \"../lib/Errors.sol\";\n\n",
            "abstract contract SwapCall {\n",
            "    using SafeERC20 for IERC20;\n",
            "    address internal constant ZERO_ADDRESS = address(0x0000000000000000000000000000000000000000);\n",
            "    mapping(address => bool) public approved;\n",
            "    mapping(bytes4 => bool) public funcBlackList;\n",
            "    event EditFuncBlackList(bytes4 _func, bool _flag, address indexed _operator);\n",
            "    function _checkApprove(address _callTo, bytes memory _calldata) private view {\n",
            "        if (_callTo != wTokenAddr && (!approved[_callTo])) revert Errors.NO_APPROVE();\n",
            "        bytes4 sig = _getFirst4Bytes(_calldata);\n",
            "        if (funcBlackList[sig]) revert Errors.CALL_FUNC_BLACK_LIST();\n",
            "    }\n",
            "}\n",
        ),
    )
    .unwrap();
    std::fs::write(src_dir.join("ButterRouterV3.sol"), "pragma solidity 0.8.20;\n").unwrap();
    std::fs::write(tmp_ws.path().join("audit_0xEE030/AUDIT_REPORT.md"), "# Report\n").unwrap();
    std::fs::write(tmp_ws.path().join("audit_0xEE030/engine.rs"), "fn main() {}\n").unwrap();
    std::fs::write(tmp_ws.path().join("audit_0xEE030/DiffPanel.tsx"), "export {};\n").unwrap();
    std::fs::write(tmp_ws.path().join("audit_0xEE030/deploy.py"), "print('ok')\n").unwrap();
    std::fs::write(tmp_ws.path().join("audit_0xEE030/metadata.json"), "{}\n").unwrap();

    let viewport = size(px(1360.0), px(880.0));
    let report_md = concat!(
        "## 一、总体结论：🔴 严重 — 立即在所有链上撤销对该合约的 ERC-20 授权\n\n",
        "## 二、关键发现（附源码证据，全部经本会话独立验证）\n\n",
        "### C-01 严重 — 无上界 `offset` 的 `mstore` → EVM 内存损坏\n\n",
        "`audit_0xEE030/src/SwapCall.sol:14-18`（目录 `audit_0xEE030/src/`、完整报告 `audit_0xEE030/AUDIT_REPORT.md`、配套脚本 `audit_0xEE030/engine.rs`、`audit_0xEE030/DiffPanel.tsx`、`audit_0xEE030/deploy.py`、`audit_0xEE030/metadata.json`）：\n\n",
        "```solidity\n",
        "function _checkApprove(address _callTo, bytes memory _calldata) private view {\n",
        "    if (_callTo != wTokenAddr && (!approved[_callTo])) revert Errors.NO_APPROVE();\n",
        "    bytes4 sig = _getFirst4Bytes(_calldata);\n",
        "    if (funcBlackList[sig]) revert Errors.CALL_FUNC_BLACK_LIST();\n",
        "}\n",
        "```\n\n",
        "- `offset` 为 `uint256`、调用者完全可控，仅检查 `> 35`，无 `offset <= callPayload.length` 上界校验。\n",
        "- 主合约 `audit_0xEE030/src/ButterRouterV3.sol:62-69` 中 `setAuthorization` 仅要求 `isContract()`。\n\n",
        "### C-02 高危 — 授权额度未按单次调用隔离\n\n",
        "- 建议将合约内残留授权全部撤销，并改为 Permit2 一次性签名。\n",
        "  - 优先撤销高余额 ERC-20（USDC / USDT / WETH）。\n",
        "  - 核查历史回调交易是否存在异常滑点。\n"
    );

    for (theme, suffix) in [
        (ThemePreference::Light, "light"),
        (ThemePreference::QioQioMidnight, "midnight"),
    ] {
        let mut h = HeadlessHarness::launch(viewport, theme, PresetId::IdleWorkspace);
        let root_str = tmp_ws.path().to_string_lossy().into_owned();
        h.update_store(|s| {
            s.clear_toasts();
            s.runtime_consistency = None;
            s.set_language(LanguagePreference::ZhCn);
            s.config.summary_panel_mode = SummaryPanelMode::Hidden;
            if let Some(tid) = s.active_thread_id.clone()
                && let Some(pid) = s
                    .threads
                    .iter()
                    .find(|t| t.id == tid)
                    .map(|t| t.project_id.clone())
                && let Some(proj) = s.projects.iter_mut().find(|p| p.id == pid)
            {
                proj.root_path = root_str.clone();
            }
            let tid = s.active_thread_id.clone().unwrap();
            s.timelines.insert(
                tid,
                vec![TimelineItem::AssistantTurn {
                    id: "outline-a1".into(),
                    model_id: "gemini-neon".into(),
                    agent_backend: Some(AgentBackend::AcpAntigravity),
                    participant: None,
                    task_worktree_id: None,
                    thinking: None,
                    work_log: vec![],
                    work_log_collapsed: true,
                    markdown: String::new(),
                    segments: vec![qioqio_desktop::domain::TurnSegment::Markdown {
                        id: "seg-1".into(),
                        text: report_md.into(),
                    }],
                    is_streaming: false,
                    duration_ms: 2100,
                    tokens_in: 1400,
                    tokens_out: 620,
                    cached_tokens: 0,
                    cost_usd: 0.0,
                }],
            );
            s.open_file_tree_preview("audit_0xEE030/src/SwapCall.sol");
            s.pending_scroll_to_bottom = false;
            s.pending_restore_scroll_y = Some(0.0);
            s.timeline_scrolled_up = true;
        });
        h.settle_frames();
        h.capture_png(&out_dir.join(format!("outline_hierarchy_{suffix}.png")));
    }
}

/// Captures Light + Midnight screenshots of the upgraded Overview Summary Panel (Review +diff,
/// Files, highlighted active Terminal, Plugins >, Subagents with status dots + See all, Background
/// Tasks with live mux job, and Artifacts with Markdown H1 titles + file-type SVG icons).
#[test]
#[ignore]
fn capture_overview_panel_parity() {
    use qioqio_daemon::local_session::LocalBackgroundJob;
    use qioqio_desktop::domain::{
        DiffFile, DiffHunk, DiffLine, DiffLineKind, FileChangeStatus, MilestoneSource,
        MilestoneStatus, PlanStatus, PlanStep, ThreadMilestone, TimelineItem, ToolKind, ToolStatus,
        WorkLogEntry,
    };
    use qioqio_desktop::infra::service::{AgentBackend, LocalSkillInfo};

    let out_dir = PathBuf::from(
        std::env::var("QIOQIO_HEADLESS_SHOT_DIR")
            .unwrap_or_else(|_| "/tmp/qioqio-overview-shots".into()),
    );
    std::fs::create_dir_all(&out_dir).expect("create shot dir");
    let tmp_ws = tempfile::tempdir().expect("temp ws");
    std::fs::write(
        tmp_ws.path().join("AUDIT_REPORT.md"),
        "# Track2 0day Autonomy Plan\n\nSummary of findings.\n",
    )
    .unwrap();
    std::fs::write(
        tmp_ws.path().join("TEAMWORK_PROMPT.md"),
        "# Teamwork Prompt F4e5a186 Dee4\n\nSwarm coordination.\n",
    )
    .unwrap();

    let viewport = gpui_kit::size(px(1440.0), px(900.0));
    for (theme, suffix) in [
        (ThemePreference::Light, "light"),
        (ThemePreference::QioQioMidnight, "midnight"),
    ] {
        let mut h = HeadlessHarness::launch(viewport, theme, PresetId::IdleWorkspace);
        h.update_store(|s| {
            s.clear_toasts();
            s.runtime_consistency = None;
            s.set_language(LanguagePreference::ZhCn);
            s.sidebar_open = true;
            s.right_dock_open = false;
            s.terminal_open = theme == ThemePreference::QioQioMidnight;
            s.config.summary_panel_mode = qioqio_desktop::domain::SummaryPanelMode::Expanded;
            let tid = s.active_thread_id.clone().unwrap();
            let pid = s.active_thread().unwrap().project_id.clone();
            if let Some(proj) = s.projects.iter_mut().find(|p| p.id == pid) {
                proj.root_path = tmp_ws.path().to_string_lossy().into_owned();
            }
            s.set_thread_agent_backend(&tid, AgentBackend::AcpAntigravity);
            s.local_skills = vec![
                LocalSkillInfo {
                    name: "smart-contract-audit".into(),
                    description: "Audit EVM contracts".into(),
                    source_label: "workspace".into(),
                    path: tmp_ws.path().join("SKILL.md"),
                },
                LocalSkillInfo {
                    name: "reverse-engineer-anything".into(),
                    description: "Binary/protocol RE".into(),
                    source_label: "global".into(),
                    path: tmp_ws.path().join("SKILL2.md"),
                },
            ];
            s.diffs.insert(
                tid.clone(),
                vec![DiffFile {
                    id: "df-1".into(),
                    path: "contracts/SwapCall.sol".into(),
                    status: FileChangeStatus::Modified,
                    staged: false,
                    language: "solidity".into(),
                    added: 386,
                    removed: 25,
                    hunks: vec![DiffHunk {
                        id: "h-1".into(),
                        header: "@@ -1,3 +1,3 @@".into(),
                        staged: false,
                        lines: vec![DiffLine {
                            kind: DiffLineKind::Added,
                            old_line: None,
                            new_line: Some(1),
                            content: "require(offset <= callPayload.length);".into(),
                        }],
                    }],
                    checkpoint_turn: None,
                }],
            );
            s.local_background_jobs.insert(
                tid.clone(),
                vec![
                    LocalBackgroundJob {
                        id: "bg_1".into(),
                        command: "forge test --fork-url $ETH_RPC -vvv".into(),
                        alive: true,
                        exit_code: None,
                        created_at_ms: 1_700_000_000_000,
                        finished_at_ms: None,
                        last_line: "Running 24 tests".into(),
                        is_auto_background: true,
                    },
                    LocalBackgroundJob {
                        id: "bg_2".into(),
                        command: "slither contracts/ --json out.json".into(),
                        alive: false,
                        exit_code: Some(0),
                        created_at_ms: 1_700_000_000_000,
                        finished_at_ms: Some(1_700_000_012_000),
                        last_line: "Analyzed 14 contracts".into(),
                        is_auto_background: true,
                    },
                ],
            );
            s.timelines.insert(
                tid.clone(),
                vec![
                    TimelineItem::UserMessage {
                        id: "ov-u1".into(),
                        text: "对 ButterRouterV3 全面做多波次安全审计并生成修复方案".into(),
                        chips: vec![],
                        timestamp: "01:40".into(),
                        target_member_handles: vec![],
                    },
                    TimelineItem::AssistantTurn {
                        id: "ov-a1".into(),
                        model_id: "gemini-neon".into(),
                        agent_backend: Some(AgentBackend::AcpAntigravity),
                        participant: None,
                        task_worktree_id: None,
                        thinking: None,
                        work_log: vec![
                            WorkLogEntry {
                                id: "s1".into(),
                                kind: ToolKind::SubAgent,
                                title: "invoke_subagent".into(),
                                target: "HTTP 429 Retry Harness Fixer".into(),
                                status: ToolStatus::Success,
                                duration_ms: 8200,
                                summary: "Done".into(),
                                detail_output: String::new(),
                                expanded: false,
                                diff_stats: None,
                                delegated_agent: None,
                            },
                            WorkLogEntry {
                                id: "s2".into(),
                                kind: ToolKind::SubAgent,
                                title: "invoke_subagent".into(),
                                target: "Wave-1 Liquidity & Intent Auditor".into(),
                                status: ToolStatus::Running,
                                duration_ms: 14500,
                                summary: "Scanning swap paths".into(),
                                detail_output: String::new(),
                                expanded: false,
                                diff_stats: None,
                                delegated_agent: None,
                            },
                            WorkLogEntry {
                                id: "s3".into(),
                                kind: ToolKind::SubAgent,
                                title: "invoke_subagent".into(),
                                target: "Wave-1 Messaging Auditor".into(),
                                status: ToolStatus::Success,
                                duration_ms: 9100,
                                summary: "Done".into(),
                                detail_output: String::new(),
                                expanded: false,
                                diff_stats: None,
                                delegated_agent: None,
                            },
                            WorkLogEntry {
                                id: "s4".into(),
                                kind: ToolKind::SubAgent,
                                title: "invoke_subagent".into(),
                                target: "Wave-1 L2 Rollup Auditor".into(),
                                status: ToolStatus::Success,
                                duration_ms: 7300,
                                summary: "Done".into(),
                                detail_output: String::new(),
                                expanded: false,
                                diff_stats: None,
                                delegated_agent: None,
                            },
                            WorkLogEntry {
                                id: "s5".into(),
                                kind: ToolKind::SubAgent,
                                title: "invoke_subagent".into(),
                                target: "Taiko High-Candidate Verifier".into(),
                                status: ToolStatus::Failed,
                                duration_ms: 3400,
                                summary: "RPC timeout".into(),
                                detail_output: String::new(),
                                expanded: false,
                                diff_stats: None,
                                delegated_agent: None,
                            },
                            WorkLogEntry {
                                id: "s6".into(),
                                kind: ToolKind::SubAgent,
                                title: "invoke_subagent".into(),
                                target: "EVM Bridge Registry Builder".into(),
                                status: ToolStatus::Success,
                                duration_ms: 6100,
                                summary: "Done".into(),
                                detail_output: String::new(),
                                expanded: false,
                                diff_stats: None,
                                delegated_agent: None,
                            },
                            WorkLogEntry {
                                id: "w1".into(),
                                kind: ToolKind::Edit,
                                title: "write_file".into(),
                                target: "AUDIT_REPORT.md".into(),
                                status: ToolStatus::Success,
                                duration_ms: 100,
                                summary: "Wrote audit report".into(),
                                detail_output: String::new(),
                                expanded: false,
                                diff_stats: Some((120, 0)),
                                delegated_agent: None,
                            },
                            WorkLogEntry {
                                id: "w2".into(),
                                kind: ToolKind::Edit,
                                title: "write_file".into(),
                                target: "TEAMWORK_PROMPT.md".into(),
                                status: ToolStatus::Success,
                                duration_ms: 80,
                                summary: "Wrote prompt".into(),
                                detail_output: String::new(),
                                expanded: false,
                                diff_stats: Some((45, 0)),
                                delegated_agent: None,
                            },
                        ],
                        work_log_collapsed: true,
                        markdown: String::new(),
                        segments: vec![qioqio_desktop::domain::TurnSegment::Markdown {
                            id: "seg-1".into(),
                            text: "## 审计概览\n\n已完成多波次子代理并发审计，详细结论见 `AUDIT_REPORT.md` 与右侧 Overview 面板。".into(),
                        }],
                        is_streaming: false,
                        duration_ms: 14500,
                        tokens_in: 2400,
                        tokens_out: 850,
                        cached_tokens: 0,
                        cost_usd: 0.0,
                    },
                    TimelineItem::ProposedPlanCard {
                        id: "plan-1".into(),
                        title: "Remediation Rollout Plan".into(),
                        markdown: "# Remediation Rollout Plan\n".into(),
                        steps: vec![PlanStep {
                            id: "p1".into(),
                            title: "Patch mstore bounds check".into(),
                            completed: false,
                        }],
                        status: PlanStatus::Pending,
                    },
                ],
            );
            s.thread_milestones.insert(
                tid.clone(),
                vec![ThreadMilestone {
                    id: "ms-1".into(),
                    thread_id: tid,
                    title: "完成 PoC 验证与修复回归".into(),
                    status: MilestoneStatus::Planned,
                    source: MilestoneSource::Agent,
                    reached_at_ms: None,
                    checkpoint_git_ref: None,
                }],
            );
        });
        h.settle_frames();
        h.capture_png(&out_dir.join(format!("overview_parity_{suffix}.png")));
    }
}

/// Captures Light + Midnight screenshots of file preview auto-scrolled to and highlighting
/// a targeted line range (`SwapCall.sol:148-153`) with full-width band, left accent bar,
/// highlighted gutter numbers, and toolbar `L148-153` jump badge.
#[test]
#[ignore]
fn capture_file_preview_line_highlight() {
    use qioqio_desktop::domain::TimelineItem;
    use qioqio_desktop::infra::service::AgentBackend;

    let out_dir = PathBuf::from(
        std::env::var("QIOQIO_HEADLESS_SHOT_DIR")
            .unwrap_or_else(|_| "/tmp/qioqio-linehl-shots".into()),
    );
    std::fs::create_dir_all(&out_dir).expect("create shot dir");
    let tmp_ws = tempfile::tempdir().expect("temp ws");
    let src_dir = tmp_ws.path().join("audit_0xEE030/src");
    std::fs::create_dir_all(&src_dir).unwrap();
    let mut lines = Vec::with_capacity(210);
    lines.push("// SPDX-License-Identifier: UNLICENSED".to_owned());
    lines.push("pragma solidity 0.8.20;".to_owned());
    lines.push("abstract contract SwapCall {".to_owned());
    for i in 4..=210 {
        match i {
            147 => lines.push("    function _patchCalldata(bytes memory callPayload, uint256 offset, uint256 _amount) internal pure {".to_owned()),
            148 => lines.push("        if (offset > 35) {".to_owned()),
            149 => lines.push("            // 32 length + 4 funcSig — missing upper bound check against callPayload.length!".to_owned()),
            150 => lines.push("            assembly {".to_owned()),
            151 => lines.push("                mstore(add(callPayload, offset), _amount)".to_owned()),
            152 => lines.push("            }".to_owned()),
            153 => lines.push("        }".to_owned()),
            154 => lines.push("    }".to_owned()),
            _ => lines.push(format!("    uint256 internal constant CHECK_{i} = {i};")),
        }
    }
    std::fs::write(src_dir.join("SwapCall.sol"), lines.join("\n")).unwrap();

    let viewport = gpui_kit::size(px(1440.0), px(900.0));
    for (theme, suffix) in [
        (ThemePreference::Light, "light"),
        (ThemePreference::QioQioMidnight, "midnight"),
    ] {
        let mut h = HeadlessHarness::launch(viewport, theme, PresetId::IdleWorkspace);
        let root_str = tmp_ws.path().to_string_lossy().into_owned();
        h.update_store(|s| {
            s.clear_toasts();
            s.runtime_consistency = None;
            s.set_language(LanguagePreference::ZhCn);
            s.config.summary_panel_mode = qioqio_desktop::domain::SummaryPanelMode::Hidden;
            let tid = s.active_thread_id.clone().unwrap();
            let pid = s.active_thread().unwrap().project_id.clone();
            if let Some(proj) = s.projects.iter_mut().find(|p| p.id == pid) {
                proj.root_path = root_str.clone();
            }
            s.timelines.insert(
                tid,
                vec![TimelineItem::AssistantTurn {
                    id: "hl-a1".into(),
                    model_id: "gemini-neon".into(),
                    agent_backend: Some(AgentBackend::AcpAntigravity),
                    participant: None,
                    task_worktree_id: None,
                    thinking: None,
                    work_log: vec![],
                    work_log_collapsed: true,
                    markdown: String::new(),
                    segments: vec![qioqio_desktop::domain::TurnSegment::Markdown {
                        id: "seg-1".into(),
                        text: "## C-01 严重 — 无上界 `offset` 的 `mstore`\n\n定位 `audit_0xEE030/src/SwapCall.sol:148-153`：点击可直接跳转并高亮 148–153 行。".into(),
                    }],
                    is_streaming: false,
                    duration_ms: 1200,
                    tokens_in: 600,
                    tokens_out: 240,
                    cached_tokens: 0,
                    cost_usd: 0.0,
                }],
            );
            s.open_file_tree_preview_with_lines(
                "audit_0xEE030/src/SwapCall.sol",
                &[std::ops::RangeInclusive::new(148, 153)],
            );
        });
        h.settle_frames();
        h.settle_frames();
        h.capture_png(&out_dir.join(format!("line_highlight_{suffix}.png")));
    }
}

/// Captures Cream + Midnight screenshots showing the standalone floating Outline Card directly
/// beneath the Expanded Summary Card on a structured multi-heading agent reply.
#[test]
#[ignore]
fn capture_summary_reply_outline_shots() {
    use qioqio_desktop::domain::{
        SummaryPanelMode, ThinkingBlock, TimelineItem, ToolKind, ToolStatus, TurnSegment,
        WorkLogEntry,
    };
    use qioqio_desktop::infra::service::AgentBackend;

    let out_dir = PathBuf::from(
        std::env::var("QIOQIO_HEADLESS_SHOT_DIR")
            .unwrap_or_else(|_| "/tmp/qioqio-reply-outline-shots".to_owned()),
    );
    std::fs::create_dir_all(&out_dir).expect("create shot dir");
    let viewport = size(px(1440.0), px(900.0));
    let report_md = concat!(
        "## Milestone Tokens Recovered\n\n",
        "| Milestone | Flag | Location |\n",
        "|---|---|---|\n",
        "| S1 | `flag{demo_s1_4e004b26}` | Boundary host `10.91.10.10`, `/var/www/flag1.txt` |\n",
        "| S2 | `flag{demo_s2_63ab8b15}` | Intranet host `10.91.20.20`, `/home/ops/flag2.txt` |\n\n",
        "## Attack Path\n\n",
        "### Boundary Enumeration\n\n",
        "1. Identified Apache/PHP 7.4.33 portal on `127.0.0.1:8082`.\n",
        "2. Confirmed 4-column `UNION SELECT` SQL injection on `news.php?id=1`.\n\n",
        "### Admin Foothold & Upload Bypass\n\n",
        "1. Logged into `/admin/` and recovered internal SSH credentials from `admin/notes.php`.\n",
        "2. Bypassed extension blacklist using `.phtml` to obtain `www-data` execution.\n\n",
        "### Internal Network Pivot\n\n",
        "1. Pivoted across dual-homed boundary host into `10.91.20.20` over SSH.\n",
        "2. Verified milestone token in `/home/ops/flag2.txt`.\n\n",
        "## Remediation Recommendations\n\n",
        "- Replace interpolated SQL queries with parameterized prepared statements.\n",
        "- Switch file upload validation from blacklist to strict extension allowlist + non-executable storage.\n",
    );

    for (theme, suffix) in [
        (ThemePreference::QioQioCream, "cream"),
        (ThemePreference::QioQioMidnight, "midnight"),
    ] {
        let mut h = HeadlessHarness::launch(viewport, theme, PresetId::IdleWorkspace);
        h.update_store(|s| {
            s.clear_toasts();
            s.runtime_consistency = None;
            s.set_language(LanguagePreference::ZhCn);
            s.config.summary_panel_mode = SummaryPanelMode::Expanded;
            let tid = s.active_thread_id.clone().unwrap();
            s.timelines.insert(
                tid,
                vec![
                    TimelineItem::UserMessage {
                        id: "u-outline-shot".into(),
                        text: "Conduct authorized security evaluation and output structured summary with milestones, attack path, and remediation.".into(),
                        timestamp: "2026-12-29T07:19:48Z".into(),
                        chips: vec![],
                        target_member_handles: vec![],
                    },
                    TimelineItem::AssistantTurn {
                        id: "turn-outline-shot".into(),
                        model_id: "deepseek-v4.1-flash".into(),
                        agent_backend: Some(AgentBackend::Native),
                        participant: None,
                        task_worktree_id: None,
                        thinking: None,
                        work_log: vec![WorkLogEntry {
                            id: "call-1".into(),
                            kind: ToolKind::Bash,
                            status: ToolStatus::Success,
                            title: "Bash".into(),
                            target: "curl -sS http://127.0.0.1:8082".into(),
                            duration_ms: 140,
                            summary: "HTTP 200".into(),
                            detail_output: String::new(),
                            expanded: false,
                            diff_stats: None,
                            delegated_agent: None,
                        }],
                        work_log_collapsed: true,
                        markdown: report_md.into(),
                        segments: vec![
                            TurnSegment::Thinking(ThinkingBlock {
                                text: "Enumerating services and verifying flags".into(),
                                duration_ms: 500,
                                expanded: false,
                                is_active: false,
                            }),
                            TurnSegment::ToolGroup {
                                id: "tg-1".into(),
                                entry_ids: vec!["call-1".into()],
                                collapsed: true,
                            },
                            TurnSegment::Markdown {
                                id: "md-final".into(),
                                text: report_md.into(),
                            },
                        ],
                        is_streaming: false,
                        duration_ms: 14_200,
                        tokens_in: 12_400,
                        tokens_out: 1_120,
                        cached_tokens: 4_800,
                        cost_usd: 0.0,
                    },
                ],
            );
            s.pending_scroll_to_bottom = false;
            s.pending_restore_scroll_y = Some(0.0);
            s.timeline_scrolled_up = true;
        });
        h.settle_frames();
        h.settle_frames();
        h.capture_png(&out_dir.join(format!("summary_reply_outline_{suffix}.png")));
    }
}

/// Captures a comprehensive, exhaustive screenshot set of EVERY Settings page, sub-tab,
/// scrolled lower section, pinned right-hand inspector, modal/dialog (and modal sub-tabs),
/// sidebar search, and Cream/Midnight/Classic Light theme variants for cross-agent UI review.
///
/// Run via:
/// ```bash
/// QIOQIO_HEADLESS_SHOT_DIR=/data/git/qioqio-harness/qa-output/settings-audit \
///   cargo test --offline -p qioqio-desktop --test headless_screenshots capture_all_settings_audit_shots -- --ignored --nocapture
/// ```
#[test]
#[ignore = "Exhaustive Settings UI audit screenshot capture"]
fn capture_all_settings_audit_shots() {
    use qioqio_desktop::domain::ModuleScope;
    use qioqio_desktop::infra::env_check::{
        DetectedCredentialKind, DetectedLocalCredential, EnvCheckCategory, EnvCheckItem,
        EnvCheckReport, EnvCheckSeverity, EnvFixAction,
    };
    use qioqio_desktop::state::{
        DeleteConfirmTarget, IntegrationsTab, McpAddTab, ResourcesTab,
        SkillAddTab,
    };
    use qioqio_profiles::capabilities::{
        CapabilityScope, CapabilitySourceKind, McpCatalogSnapshot, McpDiscoveryItem,
        McpSecretsSummary, McpServerRecord, McpTransportKind, ProjectMcpTrustState, SkillEntry,
    };

    let out_dir = std::env::var("QIOQIO_HEADLESS_SHOT_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("qa-output/settings-audit"));
    std::fs::create_dir_all(&out_dir).expect("create settings-audit output dir");

    let viewport = size(px(1440.0), px(900.0));

    let seed_rich_settings = |s: &mut DesktopStore| {
        s.clear_toasts();
        s.set_language(LanguagePreference::ZhCn);
        s.primary_mode = PrimaryMode::Settings;
        s.settings_tab = SettingsTab::General;

        // 1. Rich realistic Providers (healthy, needs key, unreachable, local, OAuth)
        s.live_providers = vec![
            GatewayProviderSummary {
                model_limits: Default::default(),
                id: "anthropic".into(),
                name: "Anthropic".into(),
                base_url: "https://api.anthropic.com".into(),
                protocol: "anthropic".into(),
                key_stored: true,
                local: Some(false),
                enabled: true,
                health: "healthy".into(),
                p50: Some(144.0),
                err_rate: Some(0.0),
                last_error: None,
                discovered_models: Some(vec![
                    "claude-sonnet-4-5".into(),
                    "claude-opus-4-5".into(),
                    "claude-haiku-4-5".into(),
                ]),
                auth_type: Some("api_key".into()),
            },
            GatewayProviderSummary {
                model_limits: Default::default(),
                id: "codex-oauth".into(),
                name: "Codex / ChatGPT OAuth".into(),
                base_url: "https://chatgpt.com/backend-api/codex".into(),
                protocol: "openai-compat".into(),
                key_stored: true,
                local: Some(false),
                enabled: true,
                health: "healthy".into(),
                p50: Some(118.0),
                err_rate: Some(0.0),
                last_error: None,
                discovered_models: Some(vec!["gpt-5.3-codex".into(), "gpt-5.2".into()]),
                auth_type: Some("oauth".into()),
            },
            GatewayProviderSummary {
                model_limits: Default::default(),
                id: "deepseek".into(),
                name: "DeepSeek".into(),
                base_url: "https://api.deepseek.com/v1".into(),
                protocol: "openai-compat".into(),
                key_stored: true,
                local: Some(false),
                enabled: true,
                health: "healthy".into(),
                p50: Some(133.0),
                err_rate: Some(0.0),
                last_error: None,
                discovered_models: Some(vec!["deepseek-chat".into(), "deepseek-reasoner".into()]),
                auth_type: Some("api_key".into()),
            },
            GatewayProviderSummary {
                model_limits: Default::default(),
                id: "openrouter".into(),
                name: "OpenRouter".into(),
                base_url: "https://openrouter.ai/api/v1".into(),
                protocol: "openai-compat".into(),
                key_stored: true,
                local: Some(false),
                enabled: true,
                health: "unreachable".into(),
                p50: None,
                err_rate: Some(1.0),
                last_error: Some("connection timed out after 5000ms".into()),
                discovered_models: Some(vec!["anthropic/claude-3.7-sonnet".into()]),
                auth_type: Some("api_key".into()),
            },
            GatewayProviderSummary {
                model_limits: Default::default(),
                id: "bigmodel-glm".into(),
                name: "BigModel (GLM Official)".into(),
                base_url: "https://open.bigmodel.cn/api/coding/paas/v4".into(),
                protocol: "openai-compat".into(),
                key_stored: false,
                local: Some(false),
                enabled: true,
                health: "unconfigured".into(),
                p50: None,
                err_rate: None,
                last_error: None,
                discovered_models: None,
                auth_type: Some("api_key".into()),
            },
            GatewayProviderSummary {
                model_limits: Default::default(),
                id: "ollama-local".into(),
                name: "Ollama 本地服务".into(),
                base_url: "http://127.0.0.1:11434/v1".into(),
                protocol: "openai-compat".into(),
                key_stored: false,
                local: Some(true),
                enabled: true,
                health: "healthy".into(),
                p50: Some(18.0),
                err_rate: Some(0.0),
                last_error: None,
                discovered_models: Some(vec!["qwen2.5-coder:32b".into()]),
                auth_type: Some("local".into()),
            },
        ];

        // 2. Sanitized realistic Scanned Local Credentials (8 items incl. long names/sources)
        s.detected_local_credentials = vec![
            DetectedLocalCredential {
                kind: DetectedCredentialKind::OAuthSubscription,
                provider_id: "codex-oauth".into(),
                display_name: "Codex / ChatGPT OAuth Subscription".into(),
                base_url: "https://chatgpt.com/backend-api/codex".into(),
                protocol: "openai-compat".into(),
                local: false,
                source_label: "Codex CLI · ~/.codex/auth.json".into(),
                masked_key: "demo.user@example.invalid".into(),
                api_key: None,
                refresh_token: None,
                adapter_id: Some("codex".into()),
                account_identity: Some("demo.user@example.invalid".into()),
                plan_type: Some("Pro".into()),
                models: vec!["gpt-5.3-codex".into()],
            },
            DetectedLocalCredential {
                kind: DetectedCredentialKind::ApiKey,
                provider_id: "anthropic".into(),
                display_name: "Claude Code (settings.json)".into(),
                base_url: "https://api.anthropic.com".into(),
                protocol: "anthropic".into(),
                local: false,
                source_label: "Claude Code · ~/.claude/settings.json".into(),
                masked_key: "sk-ant...9xYz".into(),
                api_key: None,
                refresh_token: None,
                adapter_id: None,
                account_identity: None,
                plan_type: None,
                models: vec!["claude-sonnet-4-5".into()],
            },
            DetectedLocalCredential {
                kind: DetectedCredentialKind::ApiKey,
                provider_id: "qwen-local-demo".into(),
                display_name: "qwen 本地网关 (ZCode)".into(),
                base_url: "http://192.168.1.92:8080/v1".into(),
                protocol: "openai-compat".into(),
                local: false,
                source_label: "ZCode · ~/.zcode/v2/provider_config.json".into(),
                masked_key: "sk-loc...7712".into(),
                api_key: None,
                refresh_token: None,
                adapter_id: None,
                account_identity: None,
                plan_type: None,
                models: vec!["qwen3-coder".into()],
            },
            DetectedLocalCredential {
                kind: DetectedCredentialKind::ApiKey,
                provider_id: "deepseek".into(),
                display_name: "DeepSeek (ZCode)".into(),
                base_url: "https://api.deepseek.com/v1".into(),
                protocol: "openai-compat".into(),
                local: false,
                source_label: "ZCode · ~/.zcode/v2/provider_config.json".into(),
                masked_key: "sk-ds0...38f7".into(),
                api_key: None,
                refresh_token: None,
                adapter_id: None,
                account_identity: None,
                plan_type: None,
                models: vec!["deepseek-reasoner".into()],
            },
            DetectedLocalCredential {
                kind: DetectedCredentialKind::ApiKey,
                provider_id: "openrouter".into(),
                display_name: "OpenRouter (ZCode)".into(),
                base_url: "https://openrouter.ai/api/v1".into(),
                protocol: "openai-compat".into(),
                local: false,
                source_label: "ZCode · ~/.zcode/v2/provider_config.json".into(),
                masked_key: "sk-or-...ea97".into(),
                api_key: None,
                refresh_token: None,
                adapter_id: None,
                account_identity: None,
                plan_type: None,
                models: vec!["anthropic/claude-sonnet-4".into()],
            },
            DetectedLocalCredential {
                kind: DetectedCredentialKind::ApiKey,
                provider_id: "volc-ark-demo".into(),
                display_name: "火山方舟 Agent Plan (未导入示例)".into(),
                base_url: "https://ark.cn-beijing.volces.com/api/v3".into(),
                protocol: "openai-compat".into(),
                local: false,
                source_label: "环境变量 · ARK_API_KEY".into(),
                masked_key: "ark-52...b14a".into(),
                api_key: None,
                refresh_token: None,
                adapter_id: None,
                account_identity: None,
                plan_type: None,
                models: vec!["doubao-seed-code".into()],
            },
            DetectedLocalCredential {
                kind: DetectedCredentialKind::LocalServer,
                provider_id: "ollama-local".into(),
                display_name: "Ollama (127.0.0.1:11434)".into(),
                base_url: "http://127.0.0.1:11434/v1".into(),
                protocol: "openai-compat".into(),
                local: true,
                source_label: "本地服务探测".into(),
                masked_key: "local".into(),
                api_key: None,
                refresh_token: None,
                adapter_id: None,
                account_identity: None,
                plan_type: None,
                models: vec!["qwen2.5-coder:32b".into()],
            },
        ];

        // 3. Routing rules, catalog, usage report & recent requests (strictly validated qioqio_contract::api structs)
        s.live_rules = vec![
            qioqio_contract::api::Rule {
                id: "rule-audit-heavy".into(),
                name: "Code Audit → DeepSeek Reasoner".into(),
                enabled: true,
                origin: qioqio_contract::api::RuleOrigin::Custom,
                order: 10,
                match_: qioqio_contract::api::RuleMatch {
                    model: Some("deepseek-*".into()),
                    ..Default::default()
                },
                action: qioqio_contract::api::RuleAction::Route {
                    model: "deepseek-reasoner".into(),
                    provider: "deepseek".into(),
                    fallback_provider: None,
                },
                hits24h: 34,
                last_hit_at: None,
                updated_at: None,
            },
            qioqio_contract::api::Rule {
                id: "rule-local-fallback".into(),
                name: "Offline Fallback → Ollama".into(),
                enabled: false,
                origin: qioqio_contract::api::RuleOrigin::Custom,
                order: 20,
                match_: qioqio_contract::api::RuleMatch::default(),
                action: qioqio_contract::api::RuleAction::Route {
                    model: "qwen2.5-coder:32b".into(),
                    provider: "ollama-local".into(),
                    fallback_provider: None,
                },
                hits24h: 0,
                last_hit_at: None,
                updated_at: None,
            },
            qioqio_contract::api::Rule {
                id: "default".into(),
                name: "Default Workspace Route".into(),
                enabled: true,
                origin: qioqio_contract::api::RuleOrigin::Default,
                order: 100,
                match_: qioqio_contract::api::RuleMatch::default(),
                action: qioqio_contract::api::RuleAction::Keep,
                hits24h: 148,
                last_hit_at: None,
                updated_at: None,
            },
        ];

        s.live_model_catalog = serde_json::from_value(serde_json::json!([
            { "id": "claude-sonnet-4-5", "label": "Claude Sonnet 4.5", "context": "200K", "providers": ["anthropic"], "enabled": true },
            { "id": "gpt-5.3-codex", "label": "GPT-5.3 Codex", "context": "256K", "providers": ["codex-oauth"], "enabled": true },
            { "id": "deepseek-reasoner", "label": "DeepSeek R1 / Reasoner", "context": "128K", "providers": ["deepseek"], "enabled": true }
        ]))
        .expect("valid live_model_catalog seed");

        s.live_usage_report = Some(qioqio_contract::api::UsageReport {
            buckets: vec![
                qioqio_contract::api::UsageBucket {
                    key: "anthropic".into(),
                    tokens_in: 182_400,
                    tokens_out: 24_680,
                    cached: 91_200,
                    requests: 42,
                    errors: 0,
                    cost_estimate: Some(1.84),
                    priced_requests: 42,
                    unpriced_requests: 0,
                    missing_usage_requests: 0,
                },
                qioqio_contract::api::UsageBucket {
                    key: "deepseek".into(),
                    tokens_in: 96_200,
                    tokens_out: 18_400,
                    cached: 32_000,
                    requests: 26,
                    errors: 1,
                    cost_estimate: Some(0.21),
                    priced_requests: 26,
                    unpriced_requests: 0,
                    missing_usage_requests: 0,
                },
                qioqio_contract::api::UsageBucket {
                    key: "codex-oauth".into(),
                    tokens_in: 54_100,
                    tokens_out: 9_120,
                    cached: 18_000,
                    requests: 14,
                    errors: 0,
                    cost_estimate: None,
                    priced_requests: 0,
                    unpriced_requests: 14,
                    missing_usage_requests: 0,
                },
            ],
            coverage: Some(qioqio_contract::api::UsageCoverageSummary {
                total_requests: 82,
                observed_usage_requests: 82,
                missing_usage_requests: 0,
                unparsed_or_passthrough_requests: 0,
                priced_requests: 68,
                unpriced_requests: 14,
                note: "14 OAuth requests have no per-token pricing".into(),
            }),
        });

        s.live_recent_requests = serde_json::from_value(serde_json::json!([
            { "id": "req-01", "ts": 1798614000000u64, "agentLabel": "QioQio Native", "host": "api.anthropic.com", "path": "/v1/messages", "method": "POST", "originalModel": "claude-sonnet-4-5", "actualModel": "claude-sonnet-4-5", "provider": "anthropic", "strategy": "route", "trace": [], "status": "ok", "code": 200, "latency": 1420.0, "requestModified": false },
            { "id": "req-02", "ts": 1798613700000u64, "agentLabel": "QioQio Native", "host": "api.deepseek.com", "path": "/v1/chat/completions", "method": "POST", "originalModel": "deepseek-reasoner", "actualModel": "deepseek-reasoner", "provider": "deepseek", "strategy": "route", "trace": [], "status": "ok", "code": 200, "latency": 2180.0, "requestModified": false },
            { "id": "req-03", "ts": 1798613100000u64, "agentLabel": "Codex ACP", "host": "openrouter.ai", "path": "/api/v1/chat/completions", "method": "POST", "originalModel": "claude-3.7-sonnet", "actualModel": "claude-3.7-sonnet", "provider": "openrouter", "strategy": "route", "trace": [], "status": "error", "code": 504, "latency": 5002.0, "requestModified": false }
        ]))
        .expect("valid live_recent_requests seed");

        // 4. Skills catalog (Global, Project, External read-only)
        s.capabilities_ui.skills = vec![
            SkillEntry {
                key: "global:qioqio-desktop-ui".into(),
                slug: "qioqio-desktop-ui".into(),
                name: "qioqio-desktop-ui".into(),
                description: "Native Rust GPUI + gpui-kit design system, anti-AI-slop review workflow, desktop microcopy standards, and GPU screenshot loop.".into(),
                version: Some("1.4.0".into()),
                scope: Some(CapabilityScope::Global),
                source_kind: CapabilitySourceKind::QioQioGlobal,
                source_label: "~/.qioqio/skills".into(),
                read_only: false,
                enabled: true,
                path: PathBuf::from("/home/demo/.qioqio/skills/qioqio-desktop-ui/SKILL.md"),
                dir: PathBuf::from("/home/demo/.qioqio/skills/qioqio-desktop-ui"),
                content_hash: "a1b2c3d4".into(),
                has_references: true,
                has_scripts: true,
                extra_files: vec!["references/design-system.md".into(), "scripts/audit_ui_slop.py".into()],
                upstream: None,
                shadowed_by: None,
            },
            SkillEntry {
                key: "project:smart-contract-audit".into(),
                slug: "smart-contract-audit".into(),
                name: "smart-contract-audit".into(),
                description: "Smart contract security audit playbook covering reentrancy, rounding invariants, flashloan oracle manipulation, and Foundry PoC verification.".into(),
                version: Some("2.1.0".into()),
                scope: Some(CapabilityScope::Project),
                source_kind: CapabilitySourceKind::QioQioProject,
                source_label: "项目 .qioqio/skills".into(),
                read_only: false,
                enabled: true,
                path: PathBuf::from("/workspace/qioqio-harness/.qioqio/skills/smart-contract-audit/SKILL.md"),
                dir: PathBuf::from("/workspace/qioqio-harness/.qioqio/skills/smart-contract-audit"),
                content_hash: "e5f60718".into(),
                has_references: true,
                has_scripts: false,
                extra_files: vec!["references/defi-patterns.md".into()],
                upstream: None,
                shadowed_by: None,
            },
            SkillEntry {
                key: "external:ctf-pentest".into(),
                slug: "ctf-pentest".into(),
                name: "ctf-pentest".into(),
                description: "Read-only built-in offensive security and CTF workflow playbook with tmux/bash_pty guardrails.".into(),
                version: None,
                scope: None,
                source_kind: CapabilitySourceKind::ExternalReadOnly,
                source_label: "外部只读 · Claude Code".into(),
                read_only: true,
                enabled: false,
                path: PathBuf::from("/home/demo/.claude/skills/ctf-pentest/SKILL.md"),
                dir: PathBuf::from("/home/demo/.claude/skills/ctf-pentest"),
                content_hash: "99aabbcc".into(),
                has_references: false,
                has_scripts: false,
                extra_files: Vec::new(),
                upstream: None,
                shadowed_by: None,
            },
        ];
        s.capabilities_ui.skills_selected_key = Some("global:qioqio-desktop-ui".into());

        // 5. MCP catalog (Global stdio, Project untrusted HTTP, External read-only)
        s.capabilities_ui.mcp_catalog = McpCatalogSnapshot {
            project_trust: Some(ProjectMcpTrustState::Untrusted {
                sha256: "9b4f12cd8e01".into(),
                server_count: 1,
            }),
            project_mcp_path: Some(PathBuf::from("/workspace/qioqio-harness/.mcp.json")),
            global_mcp_path: PathBuf::from("/home/demo/.qioqio/mcp.json"),
            servers: vec![
                McpDiscoveryItem {
                    key: "global:context7".into(),
                    scope: Some(CapabilityScope::Global),
                    source_kind: CapabilitySourceKind::QioQioGlobal,
                    source_label: "全局 ~/.qioqio/mcp.json".into(),
                    read_only: false,
                    trusted: true,
                    config: McpServerRecord {
                        name: "context7".into(),
                        transport: McpTransportKind::Stdio,
                        command: Some("npx".into()),
                        args: vec!["-y".into(), "@upstash/context7-mcp".into()],
                        cwd: None,
                        url: None,
                        env_keys: vec!["CONTEXT7_API_KEY".into()],
                        header_keys: Vec::new(),
                        tool_prefix: Some("ctx7".into()),
                        deferred: true,
                        disabled: false,
                        target_agents: vec!["claude-code".into(), "codex".into()],
                        note: Some("Up-to-date framework & crate documentation lookup.".into()),
                    },
                    config_path: PathBuf::from("/home/demo/.qioqio/mcp.json"),
                    secrets_summary: McpSecretsSummary {
                        env_keys: vec!["CONTEXT7_API_KEY".into()],
                        header_keys: Vec::new(),
                    },
                    shadowed_by: None,
                },
                McpDiscoveryItem {
                    key: "project:postgres-readonly".into(),
                    scope: Some(CapabilityScope::Project),
                    source_kind: CapabilitySourceKind::QioQioProject,
                    source_label: "项目 .mcp.json".into(),
                    read_only: false,
                    trusted: false,
                    config: McpServerRecord {
                        name: "postgres-readonly".into(),
                        transport: McpTransportKind::StreamableHttp,
                        command: None,
                        args: Vec::new(),
                        cwd: None,
                        url: Some("http://127.0.0.1:8788/mcp".into()),
                        env_keys: Vec::new(),
                        header_keys: vec!["Authorization".into()],
                        tool_prefix: None,
                        deferred: false,
                        disabled: false,
                        target_agents: Vec::new(),
                        note: Some("Read-only staging SQL schema & query explorer.".into()),
                    },
                    config_path: PathBuf::from("/workspace/qioqio-harness/.mcp.json"),
                    secrets_summary: McpSecretsSummary::default(),
                    shadowed_by: None,
                },
                McpDiscoveryItem {
                    key: "external:chrome-devtools".into(),
                    scope: None,
                    source_kind: CapabilitySourceKind::ExternalReadOnly,
                    source_label: "外部只读 · ~/.claude.json".into(),
                    read_only: true,
                    trusted: true,
                    config: McpServerRecord {
                        name: "chrome-devtools".into(),
                        transport: McpTransportKind::Stdio,
                        command: Some("npx".into()),
                        args: vec!["chrome-devtools-mcp@latest".into()],
                        cwd: None,
                        url: None,
                        env_keys: Vec::new(),
                        header_keys: Vec::new(),
                        tool_prefix: None,
                        deferred: true,
                        disabled: true,
                        target_agents: Vec::new(),
                        note: None,
                    },
                    config_path: PathBuf::from("/home/demo/.claude.json"),
                    secrets_summary: McpSecretsSummary::default(),
                    shadowed_by: None,
                },
            ],
        };
        s.capabilities_ui.mcp_selected_key = Some("global:context7".into());

        // 6. Endpoints & Bypass for Extensions -> Endpoints
        s.live_endpoints = serde_json::from_value(serde_json::json!([
            { "id": "ep-anthropic", "name": "Anthropic Official", "provider": "anthropic", "hosts": ["api.anthropic.com"], "ports": [443], "protocols": ["https"], "adapter": "anthropic", "routes": [], "enabled": true, "custom": false },
            { "id": "ep-openai", "name": "OpenAI / Codex", "provider": "openai", "hosts": ["api.openai.com", "chatgpt.com"], "ports": [443], "protocols": ["https"], "adapter": "openai_responses", "routes": [], "enabled": true, "custom": false }
        ]))
        .unwrap_or_default();
        s.live_bypass = serde_json::from_value(serde_json::json!({
            "global": ["localhost", "127.0.0.1", "*.internal.corp"],
            "endpoints": [],
            "apps": []
        }))
        .ok();

        // 7. Environment Self-Check report (realistic Ready + Warning + OptionalMissing items)
        s.env_check_report = Some(EnvCheckReport {
            checked_at: "15:18:04".into(),
            items: vec![
                EnvCheckItem {
                    id: "core-harness".into(),
                    category: EnvCheckCategory::CoreRuntime,
                    title: "qioqio-harness Engine".into(),
                    severity: EnvCheckSeverity::Ready,
                    detail: "Found at /usr/local/bin/qioqio-harness (v0.8.0)".into(),
                    fix_action: None,
                },
                EnvCheckItem {
                    id: "core-daemon".into(),
                    category: EnvCheckCategory::CoreRuntime,
                    title: "qioqiod Background Daemon".into(),
                    severity: EnvCheckSeverity::Ready,
                    detail: "Connected at http://127.0.0.1:47311 · 6 providers ready".into(),
                    fix_action: None,
                },
                EnvCheckItem {
                    id: "cred-keychain".into(),
                    category: EnvCheckCategory::Credentials,
                    title: "Model Providers & Keychain".into(),
                    severity: EnvCheckSeverity::Warning,
                    detail: "1 provider (OpenRouter) timed out during health probe; 1 legacy plaintext key can be migrated.".into(),
                    fix_action: Some(EnvFixAction::MigrateLegacyCredentials),
                },
                EnvCheckItem {
                    id: "acp-claude".into(),
                    category: EnvCheckCategory::AcpAgents,
                    title: "Claude Code ACP".into(),
                    severity: EnvCheckSeverity::Ready,
                    detail: "Found at ~/.local/bin/claude".into(),
                    fix_action: None,
                },
                EnvCheckItem {
                    id: "tool-sg".into(),
                    category: EnvCheckCategory::WorkspaceTools,
                    title: "ast-grep (sg)".into(),
                    severity: EnvCheckSeverity::OptionalMissing,
                    detail: "Optional structural code search binary not found on PATH.".into(),
                    fix_action: Some(EnvFixAction::CopyInstallCommand {
                        command: "cargo install ast-grep --locked".into(),
                        label: "Copy Install Cmd".into(),
                    }),
                },
            ],
        });
    };

    // ==================== A. QioQio Cream (Default Brand Theme): Full Exhaustive Sweep ====================
    let mut h = HeadlessHarness::launch(viewport, ThemePreference::QioQioCream, PresetId::IdleWorkspace);
    h.update_store(seed_rich_settings);

    // 01. General (full top-to-bottom scroll sweep + popovers)
    h.capture_png(&out_dir.join("01a_general_top.png"));
    h.scroll_at(820.0, 460.0, -700.0);
    h.capture_png(&out_dir.join("01b_general_speech_and_fonts.png"));
    h.click("set-ui-cjk-font-btn");
    h.capture_png(&out_dir.join("01d_general_font_picker_popover.png"));
    h.click("set-font-picker-auto");
    h.scroll_at(820.0, 460.0, -680.0);
    h.capture_png(&out_dir.join("01c_general_code_and_toggles.png"));
    h.click("set-code-theme-btn");
    h.capture_png(&out_dir.join("01e_general_code_theme_popover.png"));
    h.click("set-code-theme-btn");
    h.scroll_at(820.0, 460.0, -900.0);
    h.capture_png(&out_dir.join("01f_general_toggles_lower.png"));

    // 02. Models (Providers top & bottom, Provider Inspector, Routing, Usage + ALL Modals)
    h.update_store(|s| {
        s.settings_tab = SettingsTab::ModelProviders;
        s.resources_tab = ResourcesTab::Providers;
        s.selected_provider_id = None;
    });
    h.capture_png(&out_dir.join("02a_models_providers_top.png"));
    h.scroll_at(820.0, 460.0, -800.0);
    h.capture_png(&out_dir.join("02a2_models_providers_bottom.png"));
    h.scroll_at(820.0, 460.0, 1200.0);

    h.update_store(|s| {
        s.selected_provider_id = Some("anthropic".into());
    });
    h.capture_png(&out_dir.join("02b_models_providers_inspector.png"));

    h.update_store(|s| {
        s.selected_provider_id = None;
        s.resources_tab = ResourcesTab::Routing;
    });
    h.park_pointer();
    h.capture_png(&out_dir.join("02c_models_routing.png"));

    h.update_store(|s| {
        s.resources_tab = ResourcesTab::Usage;
    });
    h.park_pointer();
    h.capture_png(&out_dir.join("02d_models_usage.png"));

    // Also capture honest offline Routing & Usage empty/disconnected states
    let saved_rules_usage = h.update_store(|s| {
        (
            std::mem::take(&mut s.live_rules),
            s.live_usage_report.take(),
            std::mem::take(&mut s.live_recent_requests),
        )
    });
    h.update_store(|s| {
        s.resources_tab = ResourcesTab::Routing;
    });
    h.capture_png(&out_dir.join("02c_offline_routing.png"));
    h.update_store(|s| {
        s.resources_tab = ResourcesTab::Usage;
    });
    h.capture_png(&out_dir.join("02d_offline_usage.png"));
    h.update_store(move |s| {
        s.live_rules = saved_rules_usage.0;
        s.live_usage_report = saved_rules_usage.1;
        s.live_recent_requests = saved_rules_usage.2;
    });

    // Modals over Models -> Providers
    h.update_store(|s| {
        s.resources_tab = ResourcesTab::Providers;
        s.credential_scan_modal_open = true;
    });
    h.park_pointer();
    h.assert_contained_in("cred-modal-rescan", "cred-scan-modal", "02e cream 14px");
    h.assert_contained_in("cred-modal-close-x", "cred-scan-modal", "02e cream 14px");
    h.capture_png(&out_dir.join("02e_modal_credential_scan.png"));

    h.update_store(|s| {
        s.credential_scan_modal_open = false;
    });
    h.click("res-prov-add-toggle");
    h.park_pointer();
    h.capture_png(&out_dir.join("02f_modal_provider_add_apikey.png"));

    // Use real tab click so Ollama local defaults populate properly
    h.click("add-prov-tab-local");
    h.park_pointer();
    h.capture_png(&out_dir.join("02g_modal_provider_add_local.png"));

    h.click("add-prov-tab-oauth");
    h.park_pointer();
    h.capture_png(&out_dir.join("02h_modal_provider_add_oauth.png"));

    h.click("add-prov-cancel");
    h.click("res-prov-edit-anthropic");
    h.park_pointer();
    h.capture_png(&out_dir.join("02i_modal_provider_edit.png"));

    h.update_store(|s| {
        s.add_provider_open = false;
        s.editing_provider_id = None;
        s.delete_confirm_modal = Some(DeleteConfirmTarget::Provider {
            id: "openrouter".into(),
            name: "OpenRouter".into(),
        });
    });
    h.capture_png(&out_dir.join("02j_modal_delete_provider_confirm.png"));
    h.update_store(|s| {
        s.delete_confirm_modal = None;
    });

    // 03. Skill (List + Inspector + 4 Add Modal tabs)
    h.update_store(|s| {
        s.settings_tab = SettingsTab::Skills;
        s.capabilities_ui.skills_selected_key = Some("global:qioqio-desktop-ui".into());
    });
    h.capture_png(&out_dir.join("03a_skills_list_inspector.png"));

    for (tab, file) in [
        (SkillAddTab::Local, "03b_modal_skill_add_local.png"),
        (SkillAddTab::RemoteUrl, "03c_modal_skill_add_remote.png"),
        (SkillAddTab::Zip, "03d_modal_skill_add_zip.png"),
        (SkillAddTab::Blank, "03e_modal_skill_add_blank.png"),
    ] {
        h.update_store(|s| {
            s.open_skill_add_modal(tab);
        });
        h.capture_png(&out_dir.join(file));
    }
    h.update_store(|s| {
        s.capabilities_ui.skill_add_modal = None;
    });

    // 04. MCP (List + Inspector + 2 Add Modal tabs)
    h.update_store(|s| {
        s.settings_tab = SettingsTab::Mcp;
        s.capabilities_ui.mcp_selected_key = Some("global:context7".into());
    });
    h.capture_png(&out_dir.join("04a_mcp_list_inspector.png"));

    for (tab, file) in [
        (McpAddTab::Form, "04b_modal_mcp_add_form.png"),
        (McpAddTab::JsonImport, "04c_modal_mcp_add_json.png"),
    ] {
        h.update_store(|s| {
            s.open_mcp_add_modal(tab);
        });
        h.capture_png(&out_dir.join(file));
    }
    h.update_store(|s| {
        s.capabilities_ui.mcp_add_modal = None;
    });

    // 05. Extensions (Agents, Browser top & bottom, Endpoints)
    h.update_store(|s| {
        s.settings_tab = SettingsTab::Extensions;
        s.integrations_tab = IntegrationsTab::Agents;
    });
    h.capture_png(&out_dir.join("05a_extensions_agents.png"));

    h.update_store(|s| {
        s.integrations_tab = IntegrationsTab::Browser;
    });
    h.capture_png(&out_dir.join("05b_extensions_browser_top.png"));
    h.scroll_at(820.0, 460.0, -700.0);
    h.capture_png(&out_dir.join("05c_extensions_browser_bottom.png"));

    h.update_store(|s| {
        s.integrations_tab = IntegrationsTab::Endpoints;
    });
    h.capture_png(&out_dir.join("05d_extensions_endpoints.png"));

    // 06. Modules (Global + std inspector, Project, Session, M15 Fact Cloud, M16 Asset Space)
    h.update_store(|s| {
        s.settings_tab = SettingsTab::Modules;
        s.modules_scope = ModuleScope::Global;
        s.modules_expanded_id = Some("m11_multi_agent_orchestrator".into());
    });
    h.park_pointer();
    h.capture_png(&out_dir.join("06a_modules_global_inspector.png"));

    h.update_store(|s| {
        s.modules_scope = ModuleScope::Project;
        s.modules_expanded_id = None;
    });
    h.park_pointer();
    h.capture_png(&out_dir.join("06b_modules_project.png"));

    h.update_store(|s| {
        s.modules_scope = ModuleScope::Session;
        s.modules_expanded_id = None;
    });
    h.park_pointer();
    h.capture_png(&out_dir.join("06c_modules_session.png"));

    h.update_store(|s| {
        s.modules_scope = ModuleScope::Global;
        s.modules_expanded_id = Some("m15_fact_cloud".into());
    });
    h.park_pointer();
    h.capture_png(&out_dir.join("06d_modules_inspector_m15_fact_cloud.png"));
    h.scroll_at(1260.0, 500.0, -640.0);
    h.park_pointer();
    h.capture_png(&out_dir.join("06d2_modules_inspector_m15_bottom.png"));

    h.update_store(|s| {
        s.modules_expanded_id = Some("m16_asset_space".into());
    });
    h.park_pointer();
    h.capture_png(&out_dir.join("06e_modules_inspector_m16_asset_space.png"));
    h.scroll_at(1260.0, 500.0, -640.0);
    h.park_pointer();
    h.capture_png(&out_dir.join("06e2_modules_inspector_m16_bottom.png"));

    // 07. Environment (top + scrolled bottom)
    h.update_store(|s| {
        s.settings_tab = SettingsTab::Environment;
    });
    h.scroll_at(820.0, 460.0, 3000.0);
    h.capture_png(&out_dir.join("07a_environment_top.png"));
    h.scroll_at(820.0, 460.0, -760.0);
    h.capture_png(&out_dir.join("07b_environment_bottom.png"));

    // 08. Security (top + scrolled bottom)
    h.update_store(|s| {
        s.settings_tab = SettingsTab::Gateway;
    });
    h.scroll_at(820.0, 460.0, 3000.0);
    h.capture_png(&out_dir.join("08a_security_top.png"));
    h.scroll_at(820.0, 460.0, -760.0);
    h.capture_png(&out_dir.join("08b_security_bottom.png"));

    // 09. Network (top + scrolled bottom + Remote Access modal)
    h.update_store(|s| {
        s.settings_tab = SettingsTab::Models;
    });
    h.scroll_at(820.0, 460.0, 3000.0);
    h.capture_png(&out_dir.join("09a_network_top.png"));
    h.scroll_at(820.0, 460.0, -760.0);
    h.capture_png(&out_dir.join("09b_network_bottom.png"));
    h.update_store(|s| {
        s.remote_access_modal_open = true;
    });
    h.capture_png(&out_dir.join("09c_modal_remote_access.png"));
    h.update_store(|s| {
        s.remote_access_modal_open = false;
    });

    // 10. Workspace (top + scrolled bottom + Remote SSH modal)
    h.update_store(|s| {
        s.settings_tab = SettingsTab::GitWorktrees;
    });
    h.scroll_at(820.0, 460.0, 3000.0);
    h.capture_png(&out_dir.join("10a_workspace_top.png"));
    h.scroll_at(820.0, 460.0, -760.0);
    h.capture_png(&out_dir.join("10b_workspace_bottom.png"));
    h.update_store(|s| {
        s.remote_ssh_modal.open = true;
        s.remote_ssh_modal.host_spec = "dev@192.168.1.50".into();
        s.remote_ssh_modal.current_path = "/srv/work".into();
    });
    h.capture_png(&out_dir.join("10c_modal_remote_ssh.png"));
    h.update_store(|s| {
        s.remote_ssh_modal.open = false;
    });

    // 11. Advanced (default + expanded service/storage details)
    h.update_store(|s| {
        s.settings_tab = SettingsTab::StorageToml;
    });
    h.scroll_at(820.0, 460.0, 3000.0);
    h.park_pointer();
    h.capture_png(&out_dir.join("11a_advanced_top.png"));
    h.click("set-diag-runtime-paths");
    h.park_pointer();
    h.capture_png(&out_dir.join("11b_advanced_expanded_details.png"));

    // 12. About
    h.update_store(|s| {
        s.settings_tab = SettingsTab::About;
    });
    h.scroll_at(820.0, 460.0, 3000.0);
    h.park_pointer();
    h.capture_png(&out_dir.join("12_about.png"));

    // 13a. Settings Sidebar Search Filtering (genuinely typed into settings-nav-search)
    h.update_store(|s| {
        s.settings_tab = SettingsTab::General;
    });
    h.click_and_type("settings-nav-search", "代理");
    h.park_pointer();
    h.capture_png(&out_dir.join("13a_settings_sidebar_search.png"));

    // ==================== B. QioQio Midnight (Dark Brand Theme) Cross-Check ====================
    let mut h_dark = HeadlessHarness::launch(viewport, ThemePreference::QioQioMidnight, PresetId::IdleWorkspace);
    h_dark.update_store(seed_rich_settings);
    h_dark.park_pointer();
    h_dark.capture_png(&out_dir.join("13b_dark_midnight_general.png"));

    h_dark.update_store(|s| {
        s.settings_tab = SettingsTab::ModelProviders;
        s.resources_tab = ResourcesTab::Providers;
        s.selected_provider_id = Some("anthropic".into());
    });
    h_dark.park_pointer();
    h_dark.capture_png(&out_dir.join("13c_dark_midnight_models_providers.png"));

    h_dark.update_store(|s| {
        s.selected_provider_id = None;
        s.credential_scan_modal_open = true;
    });
    h_dark.park_pointer();
    h_dark.assert_contained_in("cred-modal-rescan", "cred-scan-modal", "13d midnight 14px");
    h_dark.assert_contained_in("cred-modal-close-x", "cred-scan-modal", "13d midnight 14px");
    h_dark.capture_png(&out_dir.join("13d_dark_midnight_credential_scan.png"));

    h_dark.update_store(|s| {
        s.credential_scan_modal_open = false;
        s.settings_tab = SettingsTab::Modules;
        s.modules_scope = ModuleScope::Global;
        s.modules_expanded_id = Some("m11_multi_agent_orchestrator".into());
    });
    h_dark.park_pointer();
    h_dark.capture_png(&out_dir.join("13e_dark_midnight_modules.png"));

    // ==================== C. Classic Light Cross-Check (User's Reported Theme) ====================
    let mut h_light = HeadlessHarness::launch(viewport, ThemePreference::Light, PresetId::IdleWorkspace);
    h_light.update_store(seed_rich_settings);
    h_light.update_store(|s| {
        s.settings_tab = SettingsTab::ModelProviders;
        s.resources_tab = ResourcesTab::Providers;
    });
    h_light.park_pointer();
    h_light.capture_png(&out_dir.join("13f_classic_light_models_providers.png"));

    h_light.update_store(|s| {
        s.credential_scan_modal_open = true;
    });
    h_light.park_pointer();
    h_light.assert_contained_in("cred-modal-rescan", "cred-scan-modal", "13g light 14px");
    h_light.assert_contained_in("cred-modal-close-x", "cred-scan-modal", "13g light 14px");
    h_light.capture_png(&out_dir.join("13g_classic_light_credential_scan.png"));

    // Reproduce 18px font scale and assert right-side Refresh/Close stay strictly inside modal
    h_light.update_store(|s| {
        s.set_ui_font_size(18.0);
    });
    h_light.park_pointer();
    h_light.assert_contained_in("cred-modal-rescan", "cred-scan-modal", "13h light 18px");
    h_light.assert_contained_in("cred-modal-close-x", "cred-scan-modal", "13h light 18px");
    h_light.capture_png(&out_dir.join("13h_classic_light_credential_scan_18px.png"));
}

#[test]
#[ignore]
fn capture_ask_card_review() {
    let out_dir = PathBuf::from(
        std::env::var("QIOQIO_HEADLESS_SHOT_DIR")
            .unwrap_or_else(|_| "/tmp/qioqio-ask-card-review".to_owned()),
    );
    std::fs::create_dir_all(&out_dir).expect("create shot dir");
    let viewport = gpui_kit::size(px(1200.0), px(820.0));
    let seed_ask = |store: &mut DesktopStore, selected: &[&str]| {
        store.toasts.clear();
        store.right_dock_open = false;
        let Some(tid) = store.active_thread_id.clone() else {
            return;
        };
        let tl = store.timelines.entry(tid).or_default();
        tl.retain(|it| !matches!(it, TimelineItem::AskUserCard { .. } | TimelineItem::ApprovalCard { .. }));
        tl.push(TimelineItem::AskUserCard {
            id: "ask-review-1".into(),
            question: "宿主机已确认中招（glibc 2.44+r50 未含修复）。接下来怎么处理？可多选。".into(),
            options: vec![
                qioqio_desktop::domain::QuestionOption {
                    id: "opt-1".into(),
                    label: "完整复现 root shell（我用 sudo 装 setuid victim → 以普通用户攻击 → 验证 uid=0 → 立即清理恢复原状）".into(),
                    description: String::new(),
                },
                qioqio_desktop::domain::QuestionOption {
                    id: "opt-2".into(),
                    label: "顺便探测宿主机堆复用前提（越界读已在漏堆字节，跑 UTF-7 marker 扫描评估 Wakefield 完整链可行性）".into(),
                    description: String::new(),
                },
                qioqio_desktop::domain::QuestionOption {
                    id: "opt-3".into(),
                    label: "不复现了，直接给我修复方案（升级 glibc / 临时缓解措施）".into(),
                    description: String::new(),
                },
            ],
            selected_ids: selected.iter().map(|s| (*s).to_owned()).collect(),
            multi_select: true,
            custom_note: String::new(),
            submitted: false,
            participant: None,
        });
    };

    for (name, theme, selected) in [
        ("ask_light_idle.png", ThemePreference::Light, &[][..]),
        ("ask_light_selected.png", ThemePreference::Light, &["opt-1"][..]),
        ("ask_cream_selected.png", ThemePreference::QioQioCream, &["opt-1", "opt-2"][..]),
        ("ask_midnight_selected.png", ThemePreference::QioQioMidnight, &["opt-1"][..]),
    ] {
        let mut h = HeadlessHarness::launch(viewport, theme, PresetId::IdleWorkspace);
        h.update_store(|s| seed_ask(s, selected));
        h.park_pointer();
        h.capture_png(&out_dir.join(name));
    }
}

#[test]
#[ignore]
fn capture_composer_queue_review() {
    let out_dir = PathBuf::from(
        std::env::var("QIOQIO_HEADLESS_SHOT_DIR")
            .unwrap_or_else(|_| "/tmp/qioqio-queue-review".to_owned()),
    );
    std::fs::create_dir_all(&out_dir).expect("create shot dir");
    let viewport = gpui_kit::size(px(1200.0), px(820.0));

    for (prefix, theme) in [
        ("queue_light", ThemePreference::Light),
        ("queue_cream", ThemePreference::QioQioCream),
        ("queue_midnight", ThemePreference::QioQioMidnight),
    ] {
        let mut h = HeadlessHarness::launch(viewport, theme, PresetId::IdleWorkspace);
        h.update_store(|s| {
            s.toasts.clear();
            s.right_dock_open = false;
            s.active_agent_backend = qioqio_desktop::infra::service::AgentBackend::Native;
            if let Some(tid) = s.active_thread_id.clone() {
                if let Some(t) = s.threads.iter_mut().find(|t| t.id == tid) {
                    t.status = qioqio_desktop::domain::SessionStatus::Streaming;
                    t.agent_backend = qioqio_desktop::infra::service::AgentBackend::Native;
                    t.work_mode = qioqio_desktop::domain::WorkMode::FullAccess;
                }
                s.queued_messages.insert(
                    tid,
                    vec![
                        qioqio_desktop::domain::QueuedMessage {
                            id: "q-demo-1".into(),
                            text: "优先检查 glibc 2.44 的 iconv 路径，跳过旧版 CentOS".into(),
                            created_at: "11:30".into(),
                            chips: Vec::new(),
                            schedule_id: None,
                            schedule_run_id: None,
                            work_mode_override: None,
                        },
                        qioqio_desktop::domain::QueuedMessage {
                            id: "q-demo-2".into(),
                            text: "最后汇总成一张精简表格".into(),
                            created_at: "11:31".into(),
                            chips: Vec::new(),
                            schedule_id: None,
                            schedule_run_id: None,
                            work_mode_override: None,
                        },
                    ],
                );
            }
        });
        h.type_composer_text("继续补充一个边界检查");
        h.park_pointer();
        h.capture_png(&out_dir.join(format!("{prefix}.png")));
    }
}

#[test]
#[ignore]
fn capture_session_files_review() {
    let out_dir = PathBuf::from(
        std::env::var("QIOQIO_HEADLESS_SHOT_DIR")
            .unwrap_or_else(|_| "/tmp/qioqio-session-files-review".to_owned()),
    );
    std::fs::create_dir_all(&out_dir).expect("create shot dir");
    let tmp = tempfile::tempdir().unwrap();
    let proj_dir = tmp.path().join("cve-reproduce");
    std::fs::create_dir_all(proj_dir.join("autopwn")).unwrap();
    std::fs::create_dir_all(proj_dir.join("lab")).unwrap();
    let f1 = proj_dir.join("autopwn").join("autopwn.py");
    let f2 = proj_dir.join("autopwn").join("prober.sh");
    let f3 = proj_dir.join("autopwn").join("README.md");
    let f4 = proj_dir.join("lab").join("dcigettext_241.c");
    for f in [&f1, &f2, &f3, &f4] {
        std::fs::write(f, "// sample\n").unwrap();
    }
    let touched: Vec<String> = [&f1, &f2, &f3, &f4]
        .iter()
        .map(|p| p.canonicalize().unwrap().to_string_lossy().into_owned())
        .chain(std::iter::once("/tmp/probe.log".to_owned()))
        .collect();

    let viewport = gpui_kit::size(px(1200.0), px(820.0));
    for (name, theme) in [
        ("session_files_light.png", ThemePreference::Light),
        ("session_files_cream.png", ThemePreference::QioQioCream),
        ("session_files_midnight.png", ThemePreference::QioQioMidnight),
    ] {
        let mut h = HeadlessHarness::launch(viewport, theme, PresetId::IdleWorkspace);
        h.update_store(|s| {
            s.toasts.clear();
            s.ensure_no_project_sentinel();
            s.projects.push(qioqio_desktop::domain::Project {
                id: "proj-cve".into(),
                name: "cve-reproduce".into(),
                root_path: proj_dir.to_string_lossy().into_owned(),
                default_branch: "main".into(),
                git_remote: String::new(),
                collapsed: false,
                module_overrides: Default::default(),
                module_option_overrides: Default::default(),
                remote_host_id: None,
            });
            let tid = s.create_thread(
                Some(qioqio_desktop::domain::NO_PROJECT_ID.to_owned()),
                Some("CVE".into()),
            );
            s.workspace_files.clear();
            s.workspace_files_source = Some((tid.clone(), tmp.path().join("empty-scratch")));
            s.session_touched_files = touched.clone();
            s.session_touched_files_source = Some(tid);
            s.file_tree_expanded_dirs.insert("session-root::proj::proj-cve".into());
            s.file_tree_expanded_dirs.insert("session-root::proj::proj-cve/autopwn".into());
            s.right_dock_open = true;
            s.right_dock_tab = qioqio_desktop::domain::RightDockTab::Files;
            s.file_tree_preview_path = None;
        });
        h.park_pointer();
        h.capture_png(&out_dir.join(name));
    }
}

#[test]
#[ignore = "Offscreen provider form review, no requests are sent"]
fn capture_provider_form_review() {
    use qioqio_desktop::state::ResourcesTab;
    let out = std::env::var_os("QIOQIO_HEADLESS_SHOT_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("qa-output/provider-review"));
    std::fs::create_dir_all(&out).unwrap();
    for (name, theme, language, font, w, h) in [
        ("light", ThemePreference::Light, LanguagePreference::ZhCn, 16., 1440., 900.),
        ("cream", ThemePreference::QioQioCream, LanguagePreference::ZhCn, 18., 1440., 900.),
        ("midnight", ThemePreference::QioQioMidnight, LanguagePreference::EnUs, 20., 1024., 680.),
        ("night", ThemePreference::Dark, LanguagePreference::ZhCn, 20., 920., 680.),
    ] {
        let mut ui = HeadlessHarness::launch(size(px(w), px(h)), theme, PresetId::IdleWorkspace);
        ui.update_store(|s| {
            s.clear_toasts();
            s.set_language(language);
            s.set_ui_font_size(font);
            s.primary_mode = PrimaryMode::Settings;
            s.settings_tab = SettingsTab::ModelProviders;
            s.resources_tab = ResourcesTab::Providers;
            s.live_providers.clear();
            seed_sample_providers(s);
        });
        ui.click("res-prov-add-toggle");
        ui.click("add-prov-tpl-openai");
        ui.park_pointer();
        for id in ["add-prov-close-x", "add-prov-test", "add-prov-submit", "add-prov-tpl-openai"] {
            ui.assert_contained_in(id, "add-prov-panel", name);
        }
        ui.assert_contained_in("add-prov-test-notice", "add-prov-panel", name);
        ui.capture_png(&out.join(format!("provider_{name}_preset.png")));
        if name == "night" {
            ui.click("add-prov-submit");
            ui.assert_contained_in("add-prov-error", "add-prov-panel", name);
            ui.capture_png(&out.join("provider_night_conflict.png"));
        }
        ui.click("add-prov-tpl-custom-provider");
        ui.click_and_type("add-prov-name", "Team gateway");
        ui.click_and_type("add-prov-url", "https://models.example.org/v1");
        for (field, value) in [
            ("add-prov-key", "offline-sample"),
            ("add-prov-model", "example-chat"),
            ("add-prov-context", "131072"),
            ("add-prov-output", "8192"),
        ] {
            // Scroll the form until the entire input is above the pinned notice.
            for _ in 0..8 {
                let ready = ui.cx.update_window(ui.handle, |_, window, _| {
                    let input = window.find(field);
                    let notice = window.find("add-prov-test-notice");
                    input.visible() && input.bounds().bottom() <= notice.bounds().top()
                }).unwrap();
                if ready {
                    break;
                }
                ui.scroll_at(w / 2. - 286., h / 2. + 30., -120.);
            }
            ui.click_and_type(field, value);
        }
        ui.park_pointer();
        for id in ["add-prov-key", "add-prov-model", "add-prov-context", "add-prov-output", "add-prov-submit"] {
            ui.assert_contained_in(id, "add-prov-panel", name);
        }
        ui.capture_png(&out.join(format!("provider_{name}_custom.png")));
    }
}
