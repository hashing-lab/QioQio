//! Reusable headless GPUI UI test driver and common interaction scripts for `qioqio-desktop`.
//!
//! Runs the REAL `DesktopShell` view tree inside a deterministic headless `1360x900` GPUI test
//! window (`#[gpui_kit::test]` + `gpui_kit::test::TestWindowExt`) with zero display server
//! required (works identically on Linux CI, macOS CI, and local agent sandboxes).
//!
//! Agents adding new UI features or bug fixes should reuse `UiDriver` helpers here to assert
//! element presence, clicks, keyboard shortcuts, popover open/close lifecycles, state updates,
//! and geometric layout bounds.

#![allow(dead_code)]

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui_kit::base::Root;
use gpui_kit::test::{ElementSnapshot, TestWindowExt as _};
use gpui_kit::{
    AppContext as _, Bounds, ElementId, Entity, Focusable as _, Pixels, Point, ScrollDelta, Size, TestAppContext,
    WindowBounds, WindowHandle, WindowOptions, point, px, size,
};
use tempfile::TempDir;

use qioqio_desktop::domain::{PresetId, SessionStatus, TimelineItem};
use qioqio_desktop::infra::logging::TracingRingBuffer;
use qioqio_desktop::state::{AppState, DesktopStore, PrimaryMode};
use qioqio_desktop::theme::apply_desktop_theme;
use qioqio_desktop::ui::shell::{DesktopShell, bind_global_keys};

/// Default viewport matching standard desktop verification (`1360x900`).
pub const DEFAULT_VIEWPORT: (f32, f32) = (1360.0, 900.0);

/// High-level Playwright-style driver for headless `DesktopShell` UI automation.
pub struct UiDriver {
    pub handle: WindowHandle<Root>,
    pub shell: Entity<DesktopShell>,
    pub app_state: Entity<AppState>,
    _tmp: TempDir,
}

impl UiDriver {
    /// Launches a fresh isolated `DesktopShell` window (`1360x900`) with an in-memory SQLite DB
    /// and temp TOML config. No network calls or background daemon spawns occur.
    pub fn launch(cx: &mut TestAppContext) -> Self {
        Self::launch_with_size(cx, size(px(DEFAULT_VIEWPORT.0), px(DEFAULT_VIEWPORT.1)))
    }

    /// Launches a fresh isolated `DesktopShell` window with a custom viewport size.
    pub fn launch_with_size(cx: &mut TestAppContext, viewport: Size<Pixels>) -> Self {
        Self::launch_on_db(cx, viewport, None)
    }

    #[allow(dead_code)]
    pub fn launch_with_disk_db(cx: &mut TestAppContext, db_path: &Path) -> Self {
        Self::launch_on_db(cx, size(px(DEFAULT_VIEWPORT.0), px(DEFAULT_VIEWPORT.1)), Some(db_path))
    }

    fn launch_on_db(cx: &mut TestAppContext, viewport: Size<Pixels>, db_path: Option<&Path>) -> Self {
        // DesktopStore drives async I/O (qioqio-harness / HTTP / PTY) on a real Tokio runtime.
        cx.background_executor.allow_parking();
        let tmp = TempDir::new().expect("temp dir for headless UI test");
        let cfg_path = tmp.path().join("desktop.toml");
        let in_memory = db_path.is_none();
        let db_path = db_path.map(Path::to_owned).unwrap_or_else(|| tmp.path().join("desktop.sqlite"));
        let rt = Arc::new(
            tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()
                .expect("tokio runtime for UI test"),
        );
        let logs = TracingRingBuffer::new();
        let mut store = DesktopStore::bootstrap(rt, cfg_path, db_path, in_memory, logs);
        store.config.auto_start_daemon = false;
        store.disable_auto_acp_probe = true;
        store.mock_feedback_capture = true;
        let initial_theme = store.config.theme_mode;

        cx.update(|cx| {
            gpui_kit::init(cx);
            apply_desktop_theme(initial_theme, cx);
            bind_global_keys(cx);
        });

        let app_state = cx.new(|_| AppState::new(store));
        let app_for_win = app_state.clone();
        let open_task = cx.update(|cx| {
            let bounds = Bounds {
                origin: Point::default(),
                size: viewport,
            };
            gpui_kit::open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    ..Default::default()
                },
                cx,
                move |window, cx| cx.new(|cx| DesktopShell::new(app_for_win, window, cx)),
            )
        });
        cx.run_until_parked();
        let (win, shell) = futures::executor::block_on(open_task)
            .expect("open headless DesktopShell window");
        let handle = win.downcast::<Root>().expect("Root window");

        let driver = Self {
            handle,
            shell,
            app_state,
            _tmp: tmp,
        };
        driver.render(cx);
        driver
    }

    /// Launches a `DesktopShell` preloaded with a deterministic simulator `PresetId`.
    pub fn launch_with_preset(cx: &mut TestAppContext, preset: PresetId) -> Self {
        let driver = Self::launch(cx);
        driver.store_update(cx, |s| {
            s.apply_preset(preset);
        });
        driver.render(cx);
        driver
    }

    /// Launches a `DesktopShell` positioned on a brand-new empty thread (0 messages).
    pub fn launch_empty_thread(cx: &mut TestAppContext) -> Self {
        let driver = Self::launch(cx);
        driver.store_update(cx, |s| {
            s.primary_mode = PrimaryMode::Workspace;
            s.create_thread(None, Some("UI Test Thread".to_owned()));
        });
        driver.render(cx);
        driver
    }

    /// Launches a `DesktopShell` bound to a real workspace directory on disk (e.g. a temp Git
    /// repo) on a brand-new empty thread, ready for real `qioqio-harness` live LLM UI E2E turns.
    pub fn launch_live_workdir(cx: &mut TestAppContext, workdir: &Path) -> Self {
        let driver = Self::launch(cx);
        driver.store_update(cx, |s| {
            s.primary_mode = PrimaryMode::Workspace;
            s.add_project_from_path(workdir);
            s.create_thread(None, Some("Live UI E2E Thread".to_owned()));
        });
        driver.render(cx);
        driver
    }

    /// Sets text inside the real workspace composer `TextareaState` and renders a frame.
    pub fn set_composer_text(&self, cx: &mut TestAppContext, text: impl Into<String>) {
        let text = text.into();
        let shell = self.shell.clone();
        cx.update_window(self.handle.into(), |_, window, cx| {
            let inp = shell.read(cx).composer_input();
            inp.update(cx, |i, cx| {
                i.set_value(text, window, cx);
            });
            window.render_frame(cx);
        })
        .expect("set composer text");
    }

    /// Focuses the shell without clicking an interactive workspace element.
    pub fn focus_shell(&self, cx: &mut TestAppContext) {
        let shell = self.shell.clone();
        cx.update_window(self.handle.into(), |_, window, cx| {
            shell.read(cx).focus_handle(cx).focus(window, cx);
            window.render_frame(cx);
        })
        .expect("focus desktop shell");
    }

    /// Focuses the workspace composer `TextareaState` and renders a frame.
    pub fn focus_composer(&self, cx: &mut TestAppContext) {
        let shell = self.shell.clone();
        cx.update_window(self.handle.into(), |_, window, cx| {
            let inp = shell.read(cx).composer_input();
            inp.update(cx, |i, cx| {
                i.focus(window, cx);
            });
            window.render_frame(cx);
        })
        .expect("focus composer");
    }

    /// Sets the cursor position inside the workspace composer `TextareaState` and renders a frame.
    pub fn set_composer_cursor(
        &self,
        cx: &mut TestAppContext,
        line: u32,
        character: u32,
    ) {
        let shell = self.shell.clone();
        cx.update_window(self.handle.into(), |_, window, cx| {
            let inp = shell.read(cx).composer_input();
            inp.update(cx, |i, cx| {
                i.set_cursor_position(
                    gpui_kit::base::input::Position::new(line, character),
                    window,
                    cx,
                );
            });
            window.render_frame(cx);
        })
        .expect("set composer cursor");
    }

    /// Pumps GPUI's foreground executor while real Tokio background tasks (like `qioqio-harness`
    /// streaming from a live LLM) run until `predicate` returns true or `timeout` elapses.
    pub fn wait_until(
        &self,
        cx: &mut TestAppContext,
        timeout: Duration,
        mut predicate: impl FnMut(&DesktopStore) -> bool,
    ) -> bool {
        let start = Instant::now();
        loop {
            cx.run_until_parked();
            self.render(cx);
            if self.store_read(cx, &mut predicate) {
                return true;
            }
            if start.elapsed() >= timeout {
                return false;
            }
            std::thread::sleep(Duration::from_millis(60));
        }
    }

    /// Loads the OpenRouter live-test API key from `QIOQIO_TEST_OPENROUTER_API_KEY`,
    /// `OPENROUTER_API_KEY`, or `$HOME/.qioqio/test-openrouter.env` (never hardcoded in git).
    pub fn load_test_openrouter_api_key() -> Option<String> {
        for var in ["QIOQIO_TEST_OPENROUTER_API_KEY", "OPENROUTER_API_KEY"] {
            if let Ok(val) = std::env::var(var) {
                let trimmed = val.trim();
                if !trimmed.is_empty() {
                    return Some(trimmed.to_owned());
                }
            }
        }
        let home = std::env::var("HOME").ok()?;
        let env_file = std::path::PathBuf::from(home).join(".qioqio/test-openrouter.env");
        let raw = std::fs::read_to_string(env_file).ok()?;
        for line in raw.lines() {
            let line = line.trim();
            if let Some(rest) = line
                .strip_prefix("QIOQIO_TEST_OPENROUTER_API_KEY=")
                .or_else(|| line.strip_prefix("OPENROUTER_API_KEY="))
            {
                let cleaned = rest.trim().trim_matches('"').trim_matches('\'');
                if !cleaned.is_empty() {
                    return Some(cleaned.to_owned());
                }
            }
        }
        None
    }

    /// Forces a full layout + paint frame on the headless window.
    pub fn render(&self, cx: &mut TestAppContext) {
        cx.update_window(self.handle.into(), |_, window, cx| {
            window.render_frame(cx);
        })
        .expect("render headless frame");
    }

    /// Clicks an element by its GPUI `ElementId` and flushes the resulting frame.
    pub fn click(&self, cx: &mut TestAppContext, id: impl Into<ElementId>) {
        let id = id.into();
        cx.update_window(self.handle.into(), |_, window, cx| {
            window.click(id, cx);
            window.render_frame(cx);
        })
        .expect("click element in headless window");
    }

    #[allow(dead_code)]
    pub fn open_dock_tab(&self, cx: &mut TestAppContext, item: &str) {
        self.click(cx, "dock-add-tab");
        self.click(cx, ElementId::Name(format!("ctx-item-dock-add-{item}").into()));
    }

    /// Moves pointer onto an element to trigger hover styling and flushes the frame.
    pub fn hover(&self, cx: &mut TestAppContext, id: impl Into<ElementId>) {
        let id = id.into();
        cx.update_window(self.handle.into(), |_, window, cx| {
            window.hover(id, cx);
            window.render_frame(cx);
        })
        .expect("hover element in headless window");
    }

    /// Scrolls a scrollable container by `delta_y` logical pixels (negative scrolls down).
    pub fn scroll(&self, cx: &mut TestAppContext, id: impl Into<ElementId>, delta_y: f32) {
        let id = id.into();
        cx.update_window(self.handle.into(), |_, window, cx| {
            window.scroll(id, ScrollDelta::Pixels(point(px(0.0), px(delta_y))), cx);
            window.render_frame(cx);
        })
        .expect("scroll element in headless window");
    }

    /// Dispatches a vertical scroll wheel event at fixed logical window coordinates `(x, y)`
    /// (negative `delta_y` scrolls content downward).
    pub fn scroll_at(&self, cx: &mut TestAppContext, x: f32, y: f32, delta_y: f32) {
        use gpui_kit::{InputEvent as _, ScrollEvent};
        cx.update_window(self.handle.into(), |_, window, cx| {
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
        .expect("scroll coordinate in headless window");
    }

    /// Scrolls the active Settings content pane until `target` sits within
    /// `[min_top_y, max_bottom_y]` of the viewport.
    pub fn scroll_settings_into_view(
        &self,
        cx: &mut TestAppContext,
        target: impl Into<ElementId>,
        min_top_y: f32,
        max_bottom_y: f32,
    ) {
        let target = target.into();
        for _ in 0..24 {
            let b = self.bounds(cx, target.clone());
            let top = f32::from(b.top());
            let bottom = f32::from(b.bottom());
            if top >= min_top_y && bottom <= max_bottom_y {
                return;
            }
            let delta = if bottom > max_bottom_y {
                -((bottom - max_bottom_y).clamp(80.0, 260.0))
            } else {
                (min_top_y - top).clamp(80.0, 260.0)
            };
            self.scroll_at(cx, 820.0, 420.0, delta);
        }
    }

    /// Dispatches a named keystroke (e.g. `"escape"`, `"enter"`, `"backspace"`) and flushes.
    pub fn press(&self, cx: &mut TestAppContext, key: &str) {
        cx.update_window(self.handle.into(), |_, window, cx| {
            window.press(key, cx);
            window.render_frame(cx);
        })
        .expect("press key in headless window");
    }

    /// Types text into the currently focused input and flushes the frame.
    pub fn input(&self, cx: &mut TestAppContext, text: &str) {
        cx.update_window(self.handle.into(), |_, window, cx| {
            window.input(text, cx);
            window.render_frame(cx);
        })
        .expect("type text in headless window");
    }

    /// Returns `true` if an element with `id` was registered in the last completed frame.
    pub fn exists(&self, cx: &mut TestAppContext, id: impl Into<ElementId>) -> bool {
        let id = id.into();
        cx.update_window(self.handle.into(), |_, window, _| {
            window.try_find(id).is_some()
        })
        .expect("query element existence")
    }

    /// Finds an element snapshot from the last completed frame (panics with registered IDs if absent).
    pub fn find(&self, cx: &mut TestAppContext, id: impl Into<ElementId>) -> ElementSnapshot {
        let id = id.into();
        cx.update_window(self.handle.into(), |_, window, _| window.find(id))
            .expect("find element snapshot")
    }

    /// Returns the layout bounding box of an element in logical pixels.
    pub fn bounds(&self, cx: &mut TestAppContext, id: impl Into<ElementId>) -> Bounds<Pixels> {
        self.find(cx, id).bounds()
    }

    /// Asserts an element exists and is visible with non-zero width and height.
    pub fn assert_visible(&self, cx: &mut TestAppContext, id: impl Into<ElementId>) {
        let id = id.into();
        let snap = self.find(cx, id.clone());
        assert!(snap.visible(), "expected element `{id:?}` to be visible");
        let b = snap.bounds();
        assert!(
            b.size.width > px(0.0) && b.size.height > px(0.0),
            "expected element `{id:?}` to have non-zero size, got {:?}",
            b.size
        );
    }

    /// Asserts an element is NOT present in the current rendered frame.
    pub fn assert_absent(&self, cx: &mut TestAppContext, id: impl Into<ElementId>) {
        let id = id.into();
        assert!(
            !self.exists(cx, id.clone()),
            "expected element `{id:?}` to be absent from current frame"
        );
    }

    /// Asserts two elements share the same vertical center line within `tolerance_px`.
    pub fn assert_horizontally_aligned(
        &self,
        cx: &mut TestAppContext,
        id_a: impl Into<ElementId>,
        id_b: impl Into<ElementId>,
        tolerance_px: f32,
    ) {
        let id_a = id_a.into();
        let id_b = id_b.into();
        let a = self.bounds(cx, id_a.clone());
        let b = self.bounds(cx, id_b.clone());
        let center_a = f32::from(a.origin.y) + f32::from(a.size.height) * 0.5;
        let center_b = f32::from(b.origin.y) + f32::from(b.size.height) * 0.5;
        let delta = (center_a - center_b).abs();
        assert!(
            delta <= tolerance_px,
            "expected `{id_a:?}` (cy={center_a:.1}) and `{id_b:?}` (cy={center_b:.1}) to align horizontally within {tolerance_px:.1}px, got delta={delta:.1}px"
        );
    }

    /// Reads immutable `DesktopStore` state.
    pub fn store_read<R>(
        &self,
        cx: &mut TestAppContext,
        f: impl FnOnce(&DesktopStore) -> R,
    ) -> R {
        cx.update(|cx| f(&self.app_state.read(cx).store))
    }

    /// Mutates `DesktopStore` state, notifies GPUI observers, and re-renders a frame.
    pub fn store_update<R>(
        &self,
        cx: &mut TestAppContext,
        f: impl FnOnce(&mut DesktopStore) -> R,
    ) -> R {
        let out = cx.update(|cx| {
            self.app_state.update(cx, |s, cx| {
                let res = f(&mut s.store);
                cx.notify();
                res
            })
        });
        self.render(cx);
        out
    }

    /// Returns the current text inside the workspace composer `TextareaState`.
    pub fn composer_text(&self, cx: &mut TestAppContext) -> String {
        cx.update(|cx| self.shell.read(cx).composer_value(cx))
    }

    // -------------------------------------------------------------------------
    // Common QioQio Desktop Interaction Scripts
    // -------------------------------------------------------------------------

    /// Seeds one completed user + assistant turn directly into the active thread and re-renders.
    /// Returns `(user_msg_id, assistant_turn_id)`.
    pub fn seed_completed_turn(
        &self,
        cx: &mut TestAppContext,
        user_prompt: &str,
        assistant_reply: &str,
    ) -> (String, String) {
        let (uid, tid) = self.store_update(cx, |s| {
            let (_thread_id, turn_id, _) = s
                .submit_composer_text(user_prompt)
                .expect("seed user turn");
            s.stop_active_stream();
            let active_tid = s.active_thread_id.clone().expect("active thread");
            let mut user_id = String::new();
            if let Some(items) = s.timelines.get_mut(&active_tid) {
                for item in items.iter_mut() {
                    match item {
                        TimelineItem::UserMessage { id, .. } => {
                            user_id = id.clone();
                        }
                        TimelineItem::AssistantTurn {
                            id,
                            markdown,
                            is_streaming,
                            thinking,
                            duration_ms,
                            ..
                        } if *id == turn_id => {
                            *markdown = assistant_reply.to_owned();
                            *is_streaming = false;
                            *duration_ms = 1400;
                            if let Some(tb) = thinking {
                                tb.is_active = false;
                                tb.expanded = false;
                            }
                        }
                        _ => {}
                    }
                }
            }
            s.set_active_status(SessionStatus::Idle);
            (user_id, turn_id)
        });
        (uid, tid)
    }

    /// Opens the 2-column Model Switch popover from the composer trigger.
    pub fn open_model_picker(&self, cx: &mut TestAppContext) {
        self.click(cx, "cmp-model-btn");
        self.assert_visible(cx, "cmp-model-panel");
    }

    /// Closes the 2-column Model Switch popover via Escape.
    pub fn close_model_picker(&self, cx: &mut TestAppContext) {
        self.press(cx, "escape");
        self.assert_absent(cx, "cmp-model-panel");
    }

    /// Opens the Agent selector popover below the composer.
    pub fn open_agent_picker(&self, cx: &mut TestAppContext) {
        self.click(cx, "cmp-backend-btn");
        self.assert_visible(cx, "pop-backend-Native");
    }

    /// Opens the Codex-style permission mode popover beside the `+` button.
    pub fn open_permission_picker(&self, cx: &mut TestAppContext) {
        self.click(cx, "cmp-mode-btn");
        self.assert_visible(cx, "pop-mode-Act");
    }

    /// Switches primary navigation surface (`Workspace`, `Settings`, and Settings-hosted
    /// `Resources` [Models] / `Integrations` [Extensions]).
    pub fn navigate_rail(&self, cx: &mut TestAppContext, mode: PrimaryMode) {
        let in_settings_shell = |s: &DesktopStore| {
            matches!(
                s.primary_mode,
                PrimaryMode::Settings | PrimaryMode::Resources | PrimaryMode::Integrations
            )
        };
        if mode == PrimaryMode::Workspace {
            for _ in 0..8 {
                if self.store_read(cx, |s| s.primary_mode) == PrimaryMode::Workspace {
                    return;
                }
                if self.exists(cx, "rail-mode-Workspace") {
                    self.click(cx, "rail-mode-Workspace");
                } else {
                    break;
                }
            }
            return;
        }
        if mode == PrimaryMode::Assets {
            self.navigate_rail(cx, PrimaryMode::Workspace);
            self.click(cx, "sb-assets");
            return;
        }
        if mode == PrimaryMode::Schedules {
            self.navigate_rail(cx, PrimaryMode::Workspace);
            self.click(cx, "sb-schedules");
            return;
        }
        if mode == PrimaryMode::RemoteAccess {
            self.navigate_rail(cx, PrimaryMode::Workspace);
            self.click(cx, "sb-more");
            self.click(cx, "sb-more-remote-access");
            return;
        }
        if !self.store_read(cx, in_settings_shell) {
            self.click(cx, "rail-mode-Settings");
        }
        let locale = self.store_read(cx, DesktopStore::active_locale);
        let settings_title = qioqio_desktop::i18n::t(locale, qioqio_desktop::i18n::UiText::ModeSettings);
        match mode {
            PrimaryMode::Resources => {
                let lbl = qioqio_desktop::state::SettingsTab::ModelProviders.label_for(locale);
                self.click(cx, ElementId::Name(format!("subnav-{settings_title}-{lbl}").into()));
            }
            PrimaryMode::Integrations => {
                let lbl = qioqio_desktop::state::SettingsTab::Extensions.label_for(locale);
                self.click(cx, ElementId::Name(format!("subnav-{settings_title}-{lbl}").into()));
            }
            PrimaryMode::Settings => {
                let cur_tab = self.store_read(cx, |s| s.settings_tab);
                if matches!(
                    cur_tab,
                    qioqio_desktop::state::SettingsTab::ModelProviders
                        | qioqio_desktop::state::SettingsTab::Skills
                        | qioqio_desktop::state::SettingsTab::Mcp
                        | qioqio_desktop::state::SettingsTab::Extensions
                ) {
                    let lbl = qioqio_desktop::state::SettingsTab::General.label_for(locale);
                    self.click(cx, ElementId::Name(format!("subnav-{settings_title}-{lbl}").into()));
                }
            }
            PrimaryMode::Workspace
            | PrimaryMode::CallTrace
            | PrimaryMode::Schedules
            | PrimaryMode::RemoteAccess
            | PrimaryMode::FactCloud
            | PrimaryMode::Assets => {}
        }
    }
}
