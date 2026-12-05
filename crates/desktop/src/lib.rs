//! `qioqio-desktop` — GPUI desktop client faithfully replicating the T3 Code UI
//! with a complete mock state engine and interactive Developer Panel.

pub mod domain;
pub mod infra;
pub mod state;
pub mod theme;
pub mod ui;

use std::sync::Arc;

use gpui_kit::component::TitleBar;
use gpui_kit::{
    AppContext as _, Bounds, WindowBackgroundAppearance, WindowBounds, WindowDecorations,
    WindowOptions, px, size,
};

use crate::infra::config::DesktopConfig;
use crate::infra::logging::init_desktop_tracing;
use crate::state::{AppState, DesktopStore};
use crate::theme::apply_t3_theme;
use crate::ui::{DesktopShell, bind_global_keys};

pub fn crate_name() -> &'static str {
    "qioqio-desktop"
}

pub fn run_desktop_app() {
    let logs = init_desktop_tracing();
    let runtime = Arc::new(
        tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .expect("failed creating Tokio runtime for qioqio-desktop"),
    );

    let config_path = DesktopConfig::default_config_path();
    let db_path = DesktopConfig::default_db_path();
    let store = DesktopStore::bootstrap(runtime, config_path, db_path, false, logs);
    let initial_theme = store.config.theme_mode;

    gpui_kit::application()
        .with_assets(gpui_kit::assets::AllAssets)
        .run(move |cx| {
            gpui_kit::init(cx);
            apply_t3_theme(initial_theme, cx);
            bind_global_keys(cx);

            let app_state = cx.new(|_| AppState::new(store));
            if app_state.read(cx).store.http_client.gateway_config().is_some() {
                app_state.update(cx, |s, cx| {
                    s.refresh_gateway_providers(cx);
                    s.refresh_gateway_control(cx);
                    s.refresh_gateway_integrations(cx);
                });
            }
            let (win_w, win_h) = std::env::var("QIOQIO_DESKTOP_WINDOW_SIZE")
                .ok()
                .and_then(|raw| {
                    let (w, h) = raw.trim().split_once('x')?;
                    Some((w.parse::<f32>().ok()?, h.parse::<f32>().ok()?))
                })
                .unwrap_or((1440.0, 900.0));
            let bounds = Bounds::centered(None, size(px(win_w), px(win_h)), cx);
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                window_min_size: Some(size(px(1024.0), px(680.0))),
                window_decorations: Some(WindowDecorations::Client),
                window_background: WindowBackgroundAppearance::Transparent,
                ..TitleBar::window_options()
            };

            gpui_kit::open_window(options, cx, |window, cx| {
                cx.new(|cx| DesktopShell::new(app_state, window, cx))
            })
            .expect("failed opening qioqio-desktop window");

            cx.activate(true);
        });
}
