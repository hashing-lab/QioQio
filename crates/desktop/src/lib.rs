//! `qioqio-desktop` — Pure Rust GPUI unified desktop workbench for QioQio.

pub mod domain;
pub mod i18n;
pub mod infra;
pub mod state;
pub mod theme;
pub mod ui;

use std::sync::Arc;

use gpui_kit::component::TitleBar;
use gpui_kit::component::input::{Copy, Cut, Paste, Redo, SelectAll, Undo};
use gpui_kit::{
    App, AppContext as _, Bounds, Entity, Global, Menu, MenuItem, OsAction, SystemMenuType,
    WindowBackgroundAppearance, WindowBounds, WindowDecorations, WindowOptions, px, size,
};

use crate::domain::ToastLevel;
use crate::infra::config::DesktopConfig;
use crate::infra::instance::{
    AcquireOutcome, AppInstanceLock, parse_extension_login_uri,
};
use crate::infra::logging::init_desktop_tracing;
use crate::infra::service;
use crate::state::{AppState, DesktopStore, IntegrationsTab};
use crate::theme::apply_desktop_theme;
use crate::ui::{
    CloseWindow, DesktopShell, HideApp, HideOthers, MinimizeWindow, NewThread, OpenSettings,
    QuitApp, ShowAllApps, ToggleCommandPalette, ToggleDiffPanel, ToggleSidebar,
    ToggleTerminalDrawer, ZoomWindow, bind_global_keys,
};

pub fn crate_name() -> &'static str {
    "qioqio-desktop"
}

struct MainAppStateGlobal(Entity<AppState>);
impl Global for MainAppStateGlobal {}

fn extract_launch_command<I, S>(args: I) -> String
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    args.into_iter()
        .skip(1)
        .find_map(|arg| {
            let trimmed = arg.as_ref().trim();
            trimmed
                .starts_with("qioqio://")
                .then(|| trimmed.to_string())
        })
        .unwrap_or_else(|| "show".to_string())
}

pub fn build_app_menus() -> Vec<Menu> {
    build_app_menus_for_locale(crate::i18n::Locale::EnUs)
}

pub fn build_app_menus_for_locale(locale: crate::i18n::Locale) -> Vec<Menu> {
    use crate::i18n::tr;
    vec![
        Menu::new("QioQio").items(vec![
            MenuItem::action(tr(locale, "Settings...", "设置…"), OpenSettings),
            MenuItem::separator(),
            MenuItem::os_submenu(tr(locale, "Services", "服务"), SystemMenuType::Services),
            MenuItem::separator(),
            MenuItem::action(tr(locale, "Hide QioQio", "隐藏 QioQio"), HideApp),
            MenuItem::action(tr(locale, "Hide Others", "隐藏其他"), HideOthers),
            MenuItem::action(tr(locale, "Show All", "全部显示"), ShowAllApps),
            MenuItem::separator(),
            MenuItem::action(tr(locale, "Quit QioQio", "退出 QioQio"), QuitApp),
        ]),
        Menu::new(tr(locale, "File", "文件")).items(vec![
            MenuItem::action(tr(locale, "New Thread", "新对话"), NewThread),
            MenuItem::separator(),
            MenuItem::action(tr(locale, "Close Window", "关闭窗口"), CloseWindow),
        ]),
        Menu::new(tr(locale, "Edit", "编辑")).items(vec![
            MenuItem::os_action(tr(locale, "Undo", "撤销"), Undo, OsAction::Undo),
            MenuItem::os_action(tr(locale, "Redo", "重做"), Redo, OsAction::Redo),
            MenuItem::separator(),
            MenuItem::os_action(tr(locale, "Cut", "剪切"), Cut, OsAction::Cut),
            MenuItem::os_action(tr(locale, "Copy", "复制"), Copy, OsAction::Copy),
            MenuItem::os_action(tr(locale, "Paste", "粘贴"), Paste, OsAction::Paste),
            MenuItem::os_action(
                tr(locale, "Select All", "全选"),
                SelectAll,
                OsAction::SelectAll,
            ),
        ]),
        Menu::new(tr(locale, "View", "视图")).items(vec![
            MenuItem::action(
                tr(locale, "Command Palette...", "命令面板…"),
                ToggleCommandPalette,
            ),
            MenuItem::separator(),
            MenuItem::action(tr(locale, "Toggle Sidebar", "切换侧边栏"), ToggleSidebar),
            MenuItem::action(tr(locale, "Toggle Diff Panel", "切换 Diff 面板"), ToggleDiffPanel),
            MenuItem::action(
                tr(locale, "Toggle Terminal", "切换终端"),
                ToggleTerminalDrawer,
            ),
        ]),
        Menu::new(tr(locale, "Window", "窗口")).items(vec![
            MenuItem::action(tr(locale, "Minimize", "最小化"), MinimizeWindow),
            MenuItem::action(tr(locale, "Zoom", "缩放"), ZoomWindow),
        ]),
    ]
}

fn build_main_window_options(cx: &App) -> WindowOptions {
    let (win_w, win_h) = std::env::var("QIOQIO_DESKTOP_WINDOW_SIZE")
        .ok()
        .and_then(|raw| {
            let (w, h) = raw.trim().split_once('x')?;
            Some((w.parse::<f32>().ok()?, h.parse::<f32>().ok()?))
        })
        .unwrap_or((1440.0, 900.0));
    let bounds = Bounds::centered(None, size(px(win_w), px(win_h)), cx);

    let mut titlebar = TitleBar::title_bar_options();
    titlebar.title = Some("QioQio".into());
    #[cfg(target_os = "macos")]
    {
        // Center macOS's 14px traffic lights vertically inside our 48px unified TitleBar
        // (14 + 17 + 17 = 48px; green right edge ≈ 68px, safely within TitleBar's 80px left inset).
        titlebar.traffic_light_position = Some(gpui_kit::point(px(14.0), px(17.0)));
    }

    WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        window_min_size: Some(size(px(1024.0), px(680.0))),
        window_decorations: Some(WindowDecorations::Client),
        window_background: WindowBackgroundAppearance::Transparent,
        titlebar: Some(titlebar),
        ..TitleBar::window_options()
    }
}

fn open_or_activate_main_window(cx: &mut App) {
    if let Some(existing) = cx.windows().into_iter().next() {
        let _ = existing.update(cx, |_, window, _| {
            window.activate_window();
        });
        cx.activate(true);
        return;
    }

    let Some(app_state) = cx
        .try_global::<MainAppStateGlobal>()
        .map(|g| g.0.clone())
    else {
        return;
    };

    let options = build_main_window_options(cx);
    let st_close = app_state.clone();
    let open_task = gpui_kit::open_window(options, cx, |window, cx| {
        window.on_window_should_close(cx, move |_window, cx| {
            let behavior = st_close.read(cx).store.config.close_behavior;
            match behavior {
                crate::infra::config::WindowCloseBehavior::HideToBackground => {
                    #[cfg(target_os = "macos")]
                    {
                        cx.hide();
                        false
                    }
                    #[cfg(not(target_os = "macos"))]
                    {
                        st_close.update(cx, |s, _| {
                            s.store.flush_all_active_timelines_to_db();
                        });
                        true
                    }
                }
                crate::infra::config::WindowCloseBehavior::Quit => {
                    st_close.update(cx, |s, _| {
                        s.store.flush_all_active_timelines_to_db();
                    });
                    cx.quit();
                    true
                }
            }
        });
        cx.new(|cx| DesktopShell::new(app_state, window, cx))
    });
    cx.spawn(async move |cx| match open_task.await {
        Ok(_) => {
            cx.update(|cx| cx.activate(true));
        }
        Err(err) => {
            tracing::error!(%err, "failed reopening qioqio-desktop window");
        }
    })
    .detach();
}

fn handle_activation_command(raw: &str, cx: &mut App) {
    open_or_activate_main_window(cx);
    let trimmed = raw.trim();
    if !trimmed.starts_with("qioqio://") {
        return;
    }
    let Some(app_state) = cx
        .try_global::<MainAppStateGlobal>()
        .map(|g| g.0.clone())
    else {
        return;
    };

    if let Some(link) = parse_extension_login_uri(trimmed) {
        app_state.update(cx, |s, cx| {
            s.store.pending_extension_pair_id = Some(link.pair_id.clone());
            s.store.integrations_tab = IntegrationsTab::Browser;
            s.store
                .navigate_to_settings_tab(crate::state::SettingsTab::Extensions, 0.0, false);
            if s.store.http_client.gateway_config().is_some() {
                s.refresh_gateway_integrations(cx);
            }
            let locale = s.store.active_locale();
            s.store.push_toast(
                ToastLevel::Info,
                crate::i18n::tr(
                    locale,
                    "Extension pairing link received",
                    "已收到浏览器扩展配对链接",
                ),
                Some(match locale {
                    crate::i18n::Locale::EnUs => format!("Pair ID: {}", link.pair_id),
                    crate::i18n::Locale::ZhCn => format!("配对 ID：{}", link.pair_id),
                }),
            );
            cx.notify();
        });
    } else {
        app_state.update(cx, |s, cx| {
            let locale = s.store.active_locale();
            s.store.push_toast(
                ToastLevel::Warning,
                crate::i18n::tr(
                    locale,
                    "Unrecognized QioQio link ignored",
                    "已忽略无法识别的 QioQio 链接",
                ),
                Some(
                    crate::i18n::tr(
                        locale,
                        "Expected format: qioqio://extension/login?pairId=<id>",
                        "支持格式：qioqio://extension/login?pairId=<id>",
                    )
                    .to_owned(),
                ),
            );
            cx.notify();
        });
    }
}

pub fn run_desktop_app() {
    let logs = init_desktop_tracing();
    // Capture instant file-metadata stamp (~0.01ms) before any later rebuild can unlink/replace
    // the executable on disk.
    let _ = crate::infra::version_consistency::capture_running_desktop_binary_identity();
    // Pre-warm Tier-2 TextMate syntax definitions off the UI thread.
    std::thread::spawn(crate::infra::syntax::warmup_syntax_engine);
    let launch_command = extract_launch_command(std::env::args());

    // Enforce foreground single-instance lock (skip only when explicitly allowed for parallel tests).
    let allow_multi = std::env::var("QIOQIO_DESKTOP_ALLOW_MULTI")
        .map(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "on"))
        .unwrap_or(false);
    let is_relaunching = std::env::var("QIOQIO_DESKTOP_RELAUNCHING")
        .map(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "on"))
        .unwrap_or(false);
    let mut instance_lock = if allow_multi {
        None
    } else {
        let home = service::qioqio_home_dir();
        let mut attempts = if is_relaunching { 30 } else { 1 };
        loop {
            match AppInstanceLock::acquire_with_command(&home, &launch_command) {
                Ok(AcquireOutcome::Primary(lock)) => break Some(lock),
                Ok(AcquireOutcome::AlreadyRunning { pid, activated }) => {
                    attempts -= 1;
                    if attempts > 0 {
                        std::thread::sleep(std::time::Duration::from_millis(100));
                        continue;
                    }
                    tracing::info!(
                        pid,
                        activated,
                        "qioqio-desktop already running; forwarded activation and exiting duplicate launch"
                    );
                    return;
                }
                Err(err) => {
                    tracing::warn!(%err, "failed acquiring single-instance lock; continuing");
                    break None;
                }
            }
        }
    };

    let (activation_tx, mut activation_rx) = tokio::sync::mpsc::unbounded_channel::<String>();
    if launch_command.starts_with("qioqio://") {
        let _ = activation_tx.send(launch_command);
    }

    #[cfg(unix)]
    if let Some(listener) = instance_lock
        .as_mut()
        .and_then(AppInstanceLock::take_activation_listener)
    {
        let sock_tx = activation_tx.clone();
        std::thread::Builder::new()
            .name("qioqio-instance-wakeup".to_string())
            .spawn(move || {
                for stream in listener.incoming().flatten() {
                    if let Some(cmd) = crate::infra::instance::read_activation_command(stream)
                        && sock_tx.send(cmd).is_err()
                    {
                        break;
                    }
                }
            })
            .ok();
    }

    let runtime = Arc::new(
        tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .expect("failed creating Tokio runtime for qioqio-desktop"),
    );

    #[cfg(unix)]
    let (shutdown_tx, mut shutdown_rx) = tokio::sync::mpsc::unbounded_channel::<&'static str>();
    #[cfg(unix)]
    {
        let sig_tx = shutdown_tx.clone();
        runtime.spawn(async move {
            use tokio::signal::unix::{SignalKind, signal};
            let mut sigterm = signal(SignalKind::terminate()).ok();
            let mut sigint = signal(SignalKind::interrupt()).ok();
            tokio::select! {
                _ = async {
                    if let Some(s) = sigterm.as_mut() {
                        s.recv().await;
                    } else {
                        std::future::pending::<()>().await;
                    }
                } => {
                    let _ = sig_tx.send("SIGTERM");
                }
                _ = async {
                    if let Some(s) = sigint.as_mut() {
                        s.recv().await;
                    } else {
                        std::future::pending::<()>().await;
                    }
                } => {
                    let _ = sig_tx.send("SIGINT");
                }
            }
        });
    }

    let config_path = DesktopConfig::default_config_path();
    let db_path = DesktopConfig::default_db_path();
    let mut store = DesktopStore::bootstrap(runtime, config_path, db_path, false, logs);
    if store.http_client.gateway_config().is_none()
        && let Some(discovered) = service::discover_local_gateway_endpoint()
    {
        store.http_client.configure_gateway(Some(discovered));
        store.reload_schedules_for_current_endpoint();
    }
    let initial_theme = store.config.theme_mode;
    let initial_locale = store.active_locale();

    let automation_listener = crate::infra::automation::maybe_start_automation_listener();
    let (automation_guard, mut automation_rx) = match automation_listener {
        Some((guard, rx)) => (Some(guard), Some(rx)),
        None => (None, None),
    };

    let app = gpui_kit::application().with_assets(crate::ui::brand_icons::QioQioAssets);
    app.on_reopen(|cx| {
        open_or_activate_main_window(cx);
    });
    let url_tx = activation_tx.clone();
    app.on_open_urls(move |urls| {
        for url in urls {
            let _ = url_tx.send(url);
        }
    });

    app.run(move |cx| {
        gpui_kit::init(cx);
        initial_locale.sync_gpui_kit();
        if crate::ui::motion::detect_system_reduce_motion() {
            cx.set_reduce_motion(true);
        }
        apply_desktop_theme(initial_theme, cx);
        bind_global_keys(cx);
        cx.on_action(|_: &QuitApp, cx| {
            if let Some(state) = cx
                .try_global::<MainAppStateGlobal>()
                .map(|g| g.0.clone())
            {
                state.update(cx, |s, _| {
                    s.store.close_all_live_room_sessions();
                    s.store.flush_all_active_timelines_to_db();
                });
            }
            cx.quit();
        });
        cx.on_action(|_: &HideApp, cx| cx.hide());
        cx.on_action(|_: &HideOthers, cx| cx.hide_other_apps());
        cx.on_action(|_: &ShowAllApps, cx| cx.unhide_other_apps());
        cx.set_menus(build_app_menus_for_locale(initial_locale));

        let app_state = cx.new(|_| AppState::new(store));
        cx.set_global(MainAppStateGlobal(app_state.clone()));

        let auto_daemon_allowed = app_state.read(cx).store.config.auto_start_daemon
            && !std::env::var("QIOQIO_DESKTOP_NO_AUTO_DAEMON")
                .map(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "on"))
                .unwrap_or(false);
        if app_state.read(cx).store.http_client.gateway_config().is_some() {
            app_state.update(cx, |s, cx| {
                s.check_runtime_consistency(cx);
                s.refresh_gateway_providers(cx);
                s.refresh_gateway_control(cx);
                s.refresh_gateway_integrations(cx);
                s.scan_local_credentials(cx);
                s.probe_installed_cross_agent_acp_models(cx);
                s.store.refresh_discovered_sessions();
            });
        } else if auto_daemon_allowed {
            app_state.update(cx, |s, cx| {
                s.check_runtime_consistency(cx);
                s.start_or_connect_qioqiod_silent(cx);
                s.scan_local_credentials(cx);
                s.probe_installed_cross_agent_acp_models(cx);
            });
        } else {
            app_state.update(cx, |s, cx| {
                s.check_runtime_consistency(cx);
            });
        }

        open_or_activate_main_window(cx);

        let auto_resume_enabled = app_state.read(cx).store.config.auto_resume_interrupted_tasks
            || std::env::var("QIOQIO_DESKTOP_AUTO_RESUME")
                .is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "on"));
        if auto_resume_enabled && !app_state.read(cx).store.config.use_in_memory_db {
            let resume_state = app_state.clone();
            cx.spawn(async move |cx| {
                // Allow silent qioqiod / gateway discovery to settle before dispatching resumed turns.
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(800))
                    .await;
                cx.update(|cx| {
                    resume_state.update(cx, |s, cx| {
                        s.auto_resume_interrupted_threads_on_startup(cx);
                    });
                });
            })
            .detach();
        }

        cx.spawn(async move |cx| {
            while let Some(cmd) = activation_rx.recv().await {
                cx.update(|cx| handle_activation_command(&cmd, cx));
            }
        })
        .detach();

        #[cfg(unix)]
        {
            let sig_state = app_state.clone();
            cx.spawn(async move |cx| {
                if let Some(sig_name) = shutdown_rx.recv().await {
                    tracing::info!(
                        signal = sig_name,
                        "received termination signal; flushing active streaming timelines before exit"
                    );
                    cx.update(|cx| {
                        sig_state.update(cx, |s, _| {
                            s.store.close_all_live_room_sessions();
                            s.store.flush_all_active_timelines_to_db();
                        });
                        cx.quit();
                    });
                }
            })
            .detach();
        }

        if let Some(mut auto_rx) = automation_rx.take() {
            let auto_state = app_state.clone();
            cx.spawn(async move |cx| {
                while let Some(req) = auto_rx.recv().await {
                    cx.update(|cx| {
                        crate::infra::automation::handle_automation_request(req, &auto_state, cx);
                    });
                }
            })
            .detach();
        }
    });
    drop(automation_guard);
    drop(instance_lock);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extract_launch_command_defaults_to_show_and_forwards_deeplink() {
        assert_eq!(extract_launch_command(["qioqio-desktop"]), "show");
        assert_eq!(
            extract_launch_command([
                "qioqio-desktop",
                "--flag",
                "qioqio://extension/login?pairId=pair-1234",
            ]),
            "qioqio://extension/login?pairId=pair-1234"
        );
    }

    #[test]
    fn app_menus_include_standard_platform_entries() {
        let menus = build_app_menus();
        let names: Vec<&str> = menus.iter().map(|m| m.name.as_ref()).collect();
        assert_eq!(names, vec!["QioQio", "File", "Edit", "View", "Window"]);
        assert!(menus.iter().all(|m| !m.items.is_empty()));
    }
}
