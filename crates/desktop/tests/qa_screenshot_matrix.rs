//! QA visual matrix — offscreen GPU screenshot capture of the real `DesktopShell` across
//! theme × language × window-size × font-size for every major scene.
//!
//! Run via `qa/run-screenshots.sh` or:
//! ```bash
//! QIOQIO_QA_SHOT_DIR=qa-output/screenshots \
//!   cargo test -p qioqio-desktop --test qa_screenshot_matrix -- --ignored --nocapture
//! ```

#![cfg(any(target_os = "macos", target_os = "linux"))]
#![allow(dead_code)]

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{
    AnyWindowHandle, AppContext as _, Bounds, Entity, HeadlessAppContext, Point,
    WindowBounds, WindowOptions, px, size,
};
use tempfile::TempDir;

use qioqio_desktop::domain::{PresetId, RightDockTab, ThemePreference};
use qioqio_desktop::i18n::LanguagePreference;
use qioqio_desktop::infra::http_client::GatewayProviderSummary;
use qioqio_desktop::infra::logging::TracingRingBuffer;
use qioqio_desktop::state::{
    AppState, DesktopStore, IntegrationsTab, PrimaryMode, ResourcesTab, SettingsTab,
};
use qioqio_desktop::theme::apply_desktop_theme;
use qioqio_desktop::ui::brand_icons::QioQioAssets;
use qioqio_desktop::ui::shell::{DesktopShell, bind_global_keys};

struct ShotHarness {
    cx: HeadlessAppContext,
    handle: AnyWindowHandle,
    app_state: Entity<AppState>,
    _tmp: TempDir,
}

impl ShotHarness {
    fn launch(
        viewport: (f32, f32),
        theme: ThemePreference,
        lang: LanguagePreference,
        font: f32,
        preset: PresetId,
        setup: impl FnOnce(&mut DesktopStore),
    ) -> Self {
        let tmp = TempDir::new().expect("temp dir for qa screenshot");
        let rt = Arc::new(
            tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()
                .expect("tokio runtime"),
        );
        let logs = TracingRingBuffer::new();
        let mut store = DesktopStore::bootstrap(
            rt,
            tmp.path().join("desktop.toml"),
            tmp.path().join("desktop.sqlite"),
            true,
            logs,
        );
        store.config.auto_start_daemon = false;
        store.disable_auto_acp_probe = true;
        store.config.theme_mode = theme;
        store.config.font_size_ui = font;
        store.set_language(lang);
        store.apply_preset(preset);
        setup(&mut store);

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
        let handle = cx
            .update(|cx| {
                let bounds = Bounds {
                    origin: Point::default(),
                    size: size(px(viewport.0), px(viewport.1)),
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
        harness.settle();
        harness
    }

    fn settle(&mut self) {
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

    fn update_store(&mut self, f: impl FnOnce(&mut DesktopStore)) {
        let app_state = self.app_state.clone();
        self.cx.update(|cx| {
            app_state.update(cx, |s, cx| {
                f(&mut s.store);
                cx.notify();
            })
        });
        self.settle();
    }

    fn click(&mut self, id: impl Into<gpui_kit::ElementId>) {
        let id = id.into();
        self.cx
            .update_window(self.handle, |_, window, cx| {
                window.click(id, cx);
                window.render_frame(cx);
            })
            .expect("click offscreen element");
        self.settle();
    }

    fn capture_png(&mut self, out_path: &Path) -> (u32, u32) {
        self.settle();
        let img = self
            .cx
            .capture_screenshot(self.handle)
            .expect("capture offscreen screenshot");
        let (w, h) = img.dimensions();
        assert!(w > 0 && h > 0, "screenshot must have non-zero dimensions");
        let raw = img.as_raw();
        let first = &raw[0..4];
        assert!(
            raw.as_chunks::<4>().0.iter().any(|px_| px_ != first),
            "captured image `{}` is completely uniform!",
            out_path.display()
        );
        if let Some(parent) = out_path.parent() {
            std::fs::create_dir_all(parent).expect("create screenshot dir");
        }
        img.save(out_path).expect("save qa PNG");
        (w, h)
    }
}

fn seed_provider(s: &mut DesktopStore) {
    s.live_providers.push(GatewayProviderSummary {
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
            "claude-sonnet-4-5".to_owned(),
            "claude-opus-4-5".to_owned(),
        ]),
        auth_type: Some("api_key".to_owned()),
    });
}

/// Scene table: (name, preset, store setup, optional post-launch click ids).
type Scene = (
    &'static str,
    PresetId,
    fn(&mut DesktopStore),
    &'static [&'static str],
);

const SCENES: &[Scene] = &[
    ("workspace_chat", PresetId::MultiFileDiffAndCheckpoints, |_| {}, &[]),
    ("workspace_empty", PresetId::EmptyFirstRun, |_| {}, &[]),
    ("workspace_streaming", PresetId::ActiveStreamingTurn, |_| {}, &[]),
    ("workspace_tool_storm", PresetId::ToolExecutionStorm, |_| {}, &[]),
    ("workspace_approval_high", PresetId::PendingHighRiskApproval, |_| {}, &[]),
    ("workspace_ask_user", PresetId::ClarifyingQuestion, |_| {}, &[]),
    ("workspace_plan_review", PresetId::PlanModeReview, |_| {}, &[]),
    ("workspace_error", PresetId::ErrorRateLimitRecovery, |_| {}, &[]),
    (
        "workspace_files_dock",
        PresetId::IdleWorkspace,
        |s| {
            s.toggle_right_dock(RightDockTab::Files);
        },
        &[],
    ),
    (
        "workspace_diff_dock",
        PresetId::MultiFileDiffAndCheckpoints,
        |s| {
            s.toggle_right_dock(RightDockTab::Diff);
        },
        &[],
    ),
    (
        "settings_general",
        PresetId::IdleWorkspace,
        |s| {
            s.primary_mode = PrimaryMode::Settings;
            s.settings_tab = SettingsTab::General;
        },
        &[],
    ),
    (
        "settings_environment",
        PresetId::IdleWorkspace,
        |s| {
            s.primary_mode = PrimaryMode::Settings;
            s.settings_tab = SettingsTab::Environment;
        },
        &[],
    ),
    (
        "settings_gateway",
        PresetId::IdleWorkspace,
        |s| {
            s.primary_mode = PrimaryMode::Settings;
            s.settings_tab = SettingsTab::Gateway;
        },
        &[],
    ),
    (
        "settings_models",
        PresetId::IdleWorkspace,
        |s| {
            s.primary_mode = PrimaryMode::Settings;
            s.settings_tab = SettingsTab::Models;
        },
        &[],
    ),
    (
        "settings_worktrees",
        PresetId::IdleWorkspace,
        |s| {
            s.primary_mode = PrimaryMode::Settings;
            s.settings_tab = SettingsTab::GitWorktrees;
        },
        &[],
    ),
    (
        "settings_diagnostics",
        PresetId::IdleWorkspace,
        |s| {
            s.primary_mode = PrimaryMode::Settings;
            s.settings_tab = SettingsTab::StorageToml;
        },
        &[],
    ),
    (
        "resources_providers",
        PresetId::IdleWorkspace,
        |s| {
            s.primary_mode = PrimaryMode::Resources;
            s.resources_tab = ResourcesTab::Providers;
        },
        &[],
    ),
    (
        "resources_routing",
        PresetId::IdleWorkspace,
        |s| {
            s.primary_mode = PrimaryMode::Resources;
            s.resources_tab = ResourcesTab::Routing;
        },
        &[],
    ),
    (
        "resources_usage",
        PresetId::IdleWorkspace,
        |s| {
            s.primary_mode = PrimaryMode::Resources;
            s.resources_tab = ResourcesTab::Usage;
        },
        &[],
    ),
    (
        "integrations_agents",
        PresetId::IdleWorkspace,
        |s| {
            s.primary_mode = PrimaryMode::Integrations;
            s.integrations_tab = IntegrationsTab::Agents;
        },
        &[],
    ),
    (
        "integrations_caps",
        PresetId::IdleWorkspace,
        |s| {
            s.primary_mode = PrimaryMode::Integrations;
            s.integrations_tab = IntegrationsTab::Capabilities;
        },
        &[],
    ),
    (
        "integrations_browser",
        PresetId::IdleWorkspace,
        |s| {
            s.primary_mode = PrimaryMode::Integrations;
            s.integrations_tab = IntegrationsTab::Browser;
        },
        &[],
    ),
    (
        "integrations_endpoints",
        PresetId::IdleWorkspace,
        |s| {
            s.primary_mode = PrimaryMode::Integrations;
            s.integrations_tab = IntegrationsTab::Endpoints;
        },
        &[],
    ),
    ("model_picker_open", PresetId::IdleWorkspace, seed_provider, &["cmp-model-btn"]),
    ("agent_picker_open", PresetId::IdleWorkspace, |_| {}, &["cmp-backend-btn"]),
    ("permission_picker_open", PresetId::IdleWorkspace, |_| {}, &["cmp-mode-btn"]),
    ("context_popover_open", PresetId::IdleWorkspace, |_| {}, &["cmp-ctx-ring-btn"]),
    ("command_palette_open", PresetId::IdleWorkspace, |s| {
        s.command_palette_open = true;
    }, &[]),
    (
        "approvals_drawer_open",
        PresetId::PendingStandardApproval,
        |s| {
            s.approvals_drawer_open = true;
        },
        &[],
    ),
    (
        "provider_modal_open",
        PresetId::IdleWorkspace,
        |s| {
            s.add_provider_open = true;
        },
        &[],
    ),
    (
        "terminal_drawer_open",
        PresetId::IdleWorkspace,
        |s| {
            s.terminal_open = true;
        },
        &[],
    ),
];

const THEMES: [(ThemePreference, &str); 4] = [
    (ThemePreference::Light, "light"),
    (ThemePreference::Dark, "night"),
    (ThemePreference::QioQioCream, "cream"),
    (ThemePreference::QioQioMidnight, "midnight"),
];

fn theme_slug(theme: ThemePreference) -> &'static str {
    match theme {
        ThemePreference::Light => "light",
        ThemePreference::Dark => "night",
        ThemePreference::QioQioCream => "cream",
        ThemePreference::QioQioMidnight => "midnight",
        ThemePreference::System => "system",
    }
}

fn lang_slug(lang: LanguagePreference) -> &'static str {
    match lang {
        LanguagePreference::System => "system",
        LanguagePreference::EnUs => "en",
        LanguagePreference::ZhCn => "zh",
    }
}

fn manifest_path() -> PathBuf {
    shot_dir().join("screenshot-manifest.jsonl")
}

fn shot_dir() -> PathBuf {
    std::env::var("QIOQIO_QA_SHOT_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| {
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../qa-output/screenshots")
        })
}

fn should_run(filter: &Option<HashSet<String>>, name: &str) -> bool {
    match filter {
        None => true,
        Some(set) => set.contains(name),
    }
}

fn append_manifest(entry: serde_json::Value) {
    use std::io::Write as _;
    let path = manifest_path();
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
    {
        let _ = writeln!(f, "{entry}");
    }
}

fn capture(scene: &Scene, theme: ThemePreference, lang: LanguagePreference, font: f32, vp: (f32, f32)) {
    let (name, preset, setup, clicks) = *scene;
    let slug = format!(
        "{name}_{}_{}_{}x{}_{}px",
        theme_slug(theme),
        lang_slug(lang),
        vp.0 as u32,
        vp.1 as u32,
        font as u32
    );
    let out = shot_dir().join(theme_slug(theme)).join(format!("{slug}.png"));
    if out.exists() {
        return;
    }
    let started = std::time::Instant::now();
    let mut h = ShotHarness::launch(vp, theme, lang, font, preset, setup);
    for click_id in clicks {
        h.click(*click_id);
    }
    let (w, hh) = h.capture_png(&out);
    append_manifest(serde_json::json!({
        "scene": name,
        "theme": theme_slug(theme),
        "language": lang_slug(lang),
        "window": format!("{}x{}", vp.0 as u32, vp.1 as u32),
        "font_ui_px": font,
        "preset": format!("{preset:?}"),
        "path": format!("screenshots/{}/{}.png", theme_slug(theme), slug),
        "pixels": format!("{w}x{hh}"),
        "source": "gpui offscreen GPU (WGPU headless) — real DesktopShell render",
        "capture_ms": started.elapsed().as_millis() as u64,
        "commit": std::env::var("QIOQIO_QA_COMMIT").unwrap_or_default(),
    }));
    println!("CAPTURED {slug} ({w}x{hh})");
}

#[test]
#[ignore = "QA visual matrix capture (run via qa/run-screenshots.sh)"]
fn qa_capture_visual_matrix() {
    let filter = std::env::var("QIOQIO_QA_SHOTS").ok().map(|raw| {
        raw.split(',')
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
            .collect::<HashSet<String>>()
    });
    let std_vp = (1440.0_f32, 900.0_f32);
    let zh = LanguagePreference::ZhCn;
    let en = LanguagePreference::EnUs;

    // Matrix A: every scene × 4 themes × zh at 1440x900 font 16.
    for scene in SCENES {
        if !should_run(&filter, scene.0) {
            continue;
        }
        for (theme, _) in THEMES {
            capture(scene, theme, zh, 16.0, std_vp);
        }
    }

    // Matrix B: every scene × English at cream 1440x900.
    for scene in SCENES {
        if !should_run(&filter, scene.0) {
            continue;
        }
        capture(scene, ThemePreference::QioQioCream, en, 16.0, std_vp);
    }

    // Matrix C: window sizes on three key scenes (cream, zh, font 16).
    for vp in [
        (1024.0_f32, 680.0_f32),
        (1280.0, 720.0),
        (1366.0, 768.0),
        (1920.0, 1080.0),
        (2560.0, 1440.0),
    ] {
        for scene in SCENES {
            let name = scene.0;
            if name != "workspace_chat" && name != "settings_general" && name != "model_picker_open"
            {
                continue;
            }
            if !should_run(&filter, name) {
                continue;
            }
            capture(scene, ThemePreference::QioQioCream, zh, 16.0, vp);
        }
    }

    // Matrix D: UI font sizes (cream, zh).
    for font in [14.0_f32, 18.0, 20.0] {
        for scene in SCENES {
            let name = scene.0;
            if name != "workspace_chat" && name != "settings_general" {
                continue;
            }
            if !should_run(&filter, name) {
                continue;
            }
            capture(scene, ThemePreference::QioQioCream, zh, font, std_vp);
        }
    }

    // Matrix E: EN window sizes on the two QIOQIO-QA-0003 evidence scenes (cream).
    for vp in [
        (1024.0_f32, 680.0_f32),
        (1280.0, 720.0),
        (1366.0, 768.0),
        (1920.0, 1080.0),
    ] {
        for scene in SCENES {
            let name = scene.0;
            if name != "settings_general" && name != "workspace_chat" {
                continue;
            }
            if !should_run(&filter, name) {
                continue;
            }
            capture(scene, ThemePreference::QioQioCream, en, 16.0, vp);
        }
    }

    println!("QA visual matrix complete; manifest at {}", manifest_path().display());
}
