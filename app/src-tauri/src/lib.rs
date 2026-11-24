//! qioqio 桌面壳（Tauri 2，macOS arm64 优先）。
//!
//! 生命周期分离（阶段 8 A 节）：
//! - 本壳**只**承载 UI 窗口；Daemon 由 launchd（`packaging/launchd/`）独立托管，
//!   壳内任何代码都不 spawn/kill/等待 daemon，也绝不经壳通道停止 daemon。
//! - 关闭窗口默认**隐藏**（`hide`）；`quit` 行为按 daemon settings.json 的
//!   `closeBehavior` 决定。settings 的权威写入方是 daemon Control API
//!   （PATCH /api/settings，router/stage7.py SettingsStore），本壳只读该文件，
//!   文件缺失/损坏/字段非法时一律回退 `hide`（关窗永不误杀任何服务）。
//! - Dock 点击（Reopen）恢复窗口；原生菜单栏常驻图标属 UI 设计后续项，
//!   本轮不擅自引入 native tray。
//!
//! 原生桥接只暴露必要 API（阶段 8 A 节）：`app_info`、`close_behavior`、
//! `hide_main_window`、`quit_app`。`quit_app` 仅退出 UI 进程。
//!
//! Control API 认证桥（00-port-map.md §4 方案 2 / KNOWN-LIMITATIONS #26）：
//! 宿主进程读取 0600 的 capability token（`state/control-api-token`）与
//! config.json 里的 control 端口，经 `initialization_script` 注入
//! `window.__QIOQIO_BRIDGE__ = { controlPort, token }`。token 只进 WebView
//! 内存（bridge.ts 的契约：绝不写 localStorage/日志）；页面脚本运行前注入，
//! 无竞态。token 文件缺失/不可读时注入空 token——daemon 按 §4 只放行
//! GET /api/health，UI 显示真实离线态（无假绿灯）。

use serde::Serialize;
use std::path::PathBuf;
use tauri::{Manager, RunEvent, WindowEvent};

/// 与 daemon `settings.json` 的 `closeBehavior` 对齐（hide|quit）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum CloseBehavior {
    #[default]
    Hide,
    Quit,
}

pub const MAIN_WINDOW_LABEL: &str = "main";
pub const MACOS_TRAFFIC_LIGHT_X: f64 = 18.0;
pub const MACOS_TRAFFIC_LIGHT_Y: f64 = 20.0;
pub const DEFAULT_WINDOW_WIDTH: f64 = 1040.0;
pub const DEFAULT_WINDOW_HEIGHT: f64 = 680.0;

/// daemon 侧 settings.json 路径；`QIOQIO_APP_SUPPORT` 为隔离/测试覆盖
/// （与 router/config.py::app_support_dir 同语义）。壳只读不写。
pub fn settings_file() -> PathBuf {
    let base = match std::env::var("QIOQIO_APP_SUPPORT") {
        Ok(dir) if !dir.trim().is_empty() => PathBuf::from(dir),
        _ => {
            let home = std::env::var("HOME").unwrap_or_else(|_| ".".to_string());
            PathBuf::from(home)
                .join("Library")
                .join("Application Support")
                .join("QioQio")
        }
    };
    base.join("settings.json")
}

/// daemon 侧 config.json 路径（与 settings_file 同一目录）。
pub fn config_file() -> PathBuf {
    let mut path = settings_file();
    path.set_file_name("config.json");
    path
}

/// 从 config.json 文本解析 `ports.control`；缺失/非法时返回 None。
pub fn parse_control_port(config_text: &str) -> Option<u16> {
    let value: serde_json::Value = serde_json::from_str(config_text).ok()?;
    let port = value.get("ports")?.get("control")?.as_i64()?;
    if (1024..=65535).contains(&port) {
        Some(port as u16)
    } else {
        None
    }
}

/// 读取 control 端口；读取失败回退契约默认 18082。
pub fn resolve_control_port() -> u16 {
    match std::fs::read_to_string(config_file()) {
        Ok(text) => parse_control_port(&text).unwrap_or(18082),
        Err(_) => 18082,
    }
}

/// capability token 的候选目录：
/// 1) `QIOQIO_HOME/runtime/router/state`（显式隔离或自定义 home）；
/// 2) `AGENT_ROUTER_RUNTIME/router/state`（install-daemon.sh 渲染的布局）；
/// 3) `QIOQIO_APP_SUPPORT/runtime/router/state`（App Support 下的运行时）；
/// 4) `$HOME/Library/Application Support/QioQio/runtime/router/state`（生产默认）。
pub fn runtime_state_dirs() -> Vec<PathBuf> {
    let qioqio_home = std::env::var("QIOQIO_HOME").ok();
    let agent_router_runtime = std::env::var("AGENT_ROUTER_RUNTIME").ok();
    let app_support = std::env::var("QIOQIO_APP_SUPPORT").ok();
    let home = std::env::var("HOME").ok();
    runtime_state_dirs_from(
        qioqio_home.as_deref(),
        agent_router_runtime.as_deref(),
        app_support.as_deref(),
        home.as_deref(),
    )
}

fn runtime_state_dirs_from(
    qioqio_home: Option<&str>,
    agent_router_runtime: Option<&str>,
    app_support: Option<&str>,
    home: Option<&str>,
) -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = Vec::new();
    if let Some(base) = qioqio_home.map(str::trim).filter(|s| !s.is_empty()) {
        dirs.push(
            PathBuf::from(base)
                .join("runtime")
                .join("router")
                .join("state"),
        );
    }
    if let Some(base) = agent_router_runtime
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        dirs.push(PathBuf::from(base).join("router").join("state"));
    }
    if let Some(base) = app_support.map(str::trim).filter(|s| !s.is_empty()) {
        dirs.push(
            PathBuf::from(base)
                .join("runtime")
                .join("router")
                .join("state"),
        );
    }
    if let Some(base) = home.map(str::trim).filter(|s| !s.is_empty()) {
        dirs.push(
            PathBuf::from(base)
                .join("Library")
                .join("Application Support")
                .join("QioQio")
                .join("runtime")
                .join("router")
                .join("state"),
        );
    }
    dirs
}

/// 读取 0600 的 capability token（去空白；空/缺失 → None）。
pub fn read_control_token() -> Option<String> {
    for dir in runtime_state_dirs() {
        let path = dir.join("control-api-token");
        if let Ok(text) = std::fs::read_to_string(&path) {
            let token = text.trim().to_string();
            if !token.is_empty() {
                return Some(token);
            }
        }
    }
    None
}

/// 注入 WebView 的初始化脚本；token 经 JSON 字符串安全转义。
pub fn bridge_init_script() -> String {
    let port = resolve_control_port();
    let token = read_control_token().unwrap_or_default();
    bridge_script_for(port, &token)
}

pub fn bridge_script_for_platform(
    port: u16,
    token: &str,
    platform: &str,
    overlay_titlebar: bool,
) -> String {
    let token_json = serde_json::to_string(token).unwrap_or_else(|_| "\"\"".to_string());
    let platform_json =
        serde_json::to_string(platform).unwrap_or_else(|_| "\"unknown\"".to_string());
    format!(
        "window.__QIOQIO_BRIDGE__ = Object.assign(window.__QIOQIO_BRIDGE__ || {{}}, \
         {{ controlPort: {port}, token: {token_json}, platform: {platform_json}, overlayTitlebar: {overlay_titlebar} }});"
    )
}

pub fn bridge_script_for(port: u16, token: &str) -> String {
    bridge_script_for_platform(port, token, std::env::consts::OS, cfg!(target_os = "macos"))
}

/// 解析 `closeBehavior` 原始值；未知/为空一律回退 hide。
pub fn parse_close_behavior(raw: Option<&str>) -> CloseBehavior {
    match raw.map(str::trim) {
        Some("quit") => CloseBehavior::Quit,
        _ => CloseBehavior::Hide,
    }
}

/// 从 settings.json 读取关窗行为；文件缺失/不可读/JSON 损坏 → hide。
pub fn load_close_behavior() -> CloseBehavior {
    load_close_behavior_from(&settings_file())
}

pub fn load_close_behavior_from(path: &std::path::Path) -> CloseBehavior {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(_) => return CloseBehavior::Hide,
    };
    let value: serde_json::Value = match serde_json::from_str(&text) {
        Ok(value) => value,
        Err(_) => return CloseBehavior::Hide,
    };
    parse_close_behavior(value.get("closeBehavior").and_then(|v| v.as_str()))
}

/// 展示用的应用信息：演示 tauri 命令调用 qioqio-core。
#[derive(Serialize)]
pub struct AppInfo {
    pub name: String,
    pub version: String,
    pub log_level: String,
    pub capture_loopback: bool,
}

#[tauri::command]
fn app_info() -> AppInfo {
    let config = qioqio_core::AppConfig::default();
    AppInfo {
        name: qioqio_core::APP_NAME.to_string(),
        version: qioqio_core::VERSION.to_string(),
        log_level: config.log_level.to_string(),
        capture_loopback: config.capture_loopback,
    }
}

/// 当前生效的关窗行为（只读；修改走 daemon PATCH /api/settings）。
#[tauri::command]
fn close_behavior() -> &'static str {
    match load_close_behavior() {
        CloseBehavior::Hide => "hide",
        CloseBehavior::Quit => "quit",
    }
}

/// 「退出到菜单栏」：仅隐藏窗口，daemon 不受影响。
#[tauri::command]
fn hide_main_window(app: tauri::AppHandle) -> Result<(), String> {
    let window = app
        .get_webview_window(MAIN_WINDOW_LABEL)
        .ok_or_else(|| format!("window {MAIN_WINDOW_LABEL} not found"))?;
    window.hide().map_err(|e| e.to_string())
}

/// 退出 UI 进程。daemon 由 launchd 继续托管，绝不经此停止 daemon；
/// 停止 daemon 是 UI 内的显式动作（POST /api/shutdown），不与关窗绑定。
#[tauri::command]
fn quit_app(app: tauri::AppHandle) {
    app.exit(0);
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .invoke_handler(tauri::generate_handler![
            app_info,
            close_behavior,
            hide_main_window,
            quit_app
        ])
        .setup(|app| {
            if cfg!(debug_assertions) {
                app.handle().plugin(
                    tauri_plugin_log::Builder::default()
                        .level(log::LevelFilter::Info)
                        .build(),
                )?;
            }
            // 主窗口在 Rust 侧创建（tauri.conf.json 的 windows 为空数组），
            // 以便携带 initialization_script 注入认证桥（KNOWN-LIMITATIONS #26）。
            let script = bridge_init_script();
            let builder = tauri::WebviewWindowBuilder::new(
                app.handle(),
                MAIN_WINDOW_LABEL,
                tauri::WebviewUrl::App("index.html".into()),
            )
            .title("QioQio")
            .decorations(true)
            .inner_size(DEFAULT_WINDOW_WIDTH, DEFAULT_WINDOW_HEIGHT)
            .min_inner_size(700.0, 480.0)
            .resizable(true)
            .initialization_script(script);
            #[cfg(target_os = "macos")]
            let builder = builder
                .title_bar_style(tauri::TitleBarStyle::Overlay)
                .hidden_title(true)
                .traffic_light_position(tauri::LogicalPosition::new(
                    MACOS_TRAFFIC_LIGHT_X,
                    MACOS_TRAFFIC_LIGHT_Y,
                ));
            builder.build()?;
            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("error while running tauri application")
        .run(|app_handle, event| match event {
            // 关窗：hide → 隐藏并拦截默认退出；quit → 允许关闭（仅退出 UI，
            // daemon 由 launchd 独立托管，生命周期不受窗口影响）。
            RunEvent::WindowEvent {
                label,
                event: WindowEvent::CloseRequested { api, .. },
                ..
            } if label == MAIN_WINDOW_LABEL => {
                if load_close_behavior() == CloseBehavior::Hide {
                    api.prevent_close();
                    if let Some(window) = app_handle.get_webview_window(MAIN_WINDOW_LABEL) {
                        let _ = window.hide();
                    }
                }
            }
            // macOS Dock 图标点击：窗口已全部隐藏/关闭时恢复主窗口。
            RunEvent::Reopen {
                has_visible_windows,
                ..
            } => {
                if !has_visible_windows
                    && let Some(window) = app_handle.get_webview_window(MAIN_WINDOW_LABEL)
                {
                    let _ = window.show();
                    let _ = window.set_focus();
                }
            }
            _ => {}
        });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn tmp_file(name: &str, content: Option<&str>) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("qioqio-shell-test-{}-{}", std::process::id(), name));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join(name);
        match content {
            Some(text) => fs::write(&path, text).unwrap(),
            None => {
                let _ = fs::remove_file(&path);
            }
        }
        path
    }

    #[test]
    fn parse_defaults_to_hide() {
        assert_eq!(parse_close_behavior(None), CloseBehavior::Hide);
        assert_eq!(parse_close_behavior(Some("hide")), CloseBehavior::Hide);
        assert_eq!(parse_close_behavior(Some("")), CloseBehavior::Hide);
        // 非法值绝不升级为 quit（关窗永不误杀）。
        assert_eq!(parse_close_behavior(Some("bogus")), CloseBehavior::Hide);
    }

    #[test]
    fn parse_accepts_quit() {
        assert_eq!(parse_close_behavior(Some("quit")), CloseBehavior::Quit);
        assert_eq!(parse_close_behavior(Some(" quit ")), CloseBehavior::Quit);
    }

    #[test]
    fn missing_or_corrupt_settings_file_falls_back_to_hide() {
        assert_eq!(
            load_close_behavior_from(&tmp_file("missing.json", None)),
            CloseBehavior::Hide
        );
        assert_eq!(
            load_close_behavior_from(&tmp_file("corrupt.json", Some("{not json"))),
            CloseBehavior::Hide
        );
    }

    #[test]
    fn settings_close_behavior_is_honored() {
        let hide = tmp_file(
            "hide.json",
            Some(r#"{"closeBehavior":"hide","appearance":"dark"}"#),
        );
        let quit = tmp_file("quit.json", Some(r#"{"closeBehavior":"quit"}"#));
        assert_eq!(load_close_behavior_from(&hide), CloseBehavior::Hide);
        assert_eq!(load_close_behavior_from(&quit), CloseBehavior::Quit);
    }

    #[test]
    fn control_port_parsed_from_config_json() {
        assert_eq!(
            parse_control_port(r#"{"schemaVersion":1,"ports":{"control":18082}}"#),
            Some(18082)
        );
        assert_eq!(
            parse_control_port(r#"{"ports":{"control":18999}}"#),
            Some(18999)
        );
        // 缺失/非法/越界 → None（调用方回退 18082）。
        assert_eq!(parse_control_port(r#"{"ports":{}}"#), None);
        assert_eq!(parse_control_port("not json"), None);
        assert_eq!(parse_control_port(r#"{"ports":{"control":80}}"#), None);
        assert_eq!(parse_control_port(r#"{"ports":{"control":70000}}"#), None);
    }

    #[test]
    fn bridge_script_is_valid_js_with_escaped_token() {
        let script = bridge_script_for(18082, "tok \"quote\" \\ end");
        assert!(
            script.contains("controlPort: 18082"),
            "script embeds the control port: {script}"
        );
        // JSON 转义后的 token 可以安全进入 JS 字符串字面量。
        assert!(script.contains(r#"tok \"quote\" \\ end"#));
        assert!(script.starts_with("window.__QIOQIO_BRIDGE__ ="));
    }

    #[test]
    fn bridge_script_without_token_leaves_auth_to_daemon_gate() {
        // token 为空时注入空串：bridge.ts 的 `if (b.token)` 判定不通过，
        // 请求不带 Authorization；daemon 按 port-map §4 只放行 /api/health。
        let script = bridge_script_for(18082, "");
        assert!(script.contains("token: \"\""));
    }

    #[test]
    fn runtime_state_dirs_prioritizes_qioqio_home_without_legacy_fallback() {
        let dirs = runtime_state_dirs_from(
            Some("/tmp/custom-qioqio"),
            Some("/tmp/agent-runtime"),
            Some("/tmp/app-support"),
            Some("/Users/demo"),
        );
        assert_eq!(dirs.len(), 4);
        assert_eq!(
            dirs[0],
            PathBuf::from("/tmp/custom-qioqio/runtime/router/state")
        );
        assert_eq!(dirs[1], PathBuf::from("/tmp/agent-runtime/router/state"));
        assert_eq!(
            dirs[2],
            PathBuf::from("/tmp/app-support/runtime/router/state")
        );
        assert_eq!(
            dirs[3],
            PathBuf::from("/Users/demo/Library/Application Support/QioQio/runtime/router/state")
        );
        assert!(
            dirs.iter()
                .all(|p| !p.to_string_lossy().contains("macos-agent-router-mvp"))
        );
    }

    #[test]
    fn macos_traffic_light_position_and_platform_bridge_script_match_spec() {
        assert!((MACOS_TRAFFIC_LIGHT_X - 18.0).abs() < f64::EPSILON);
        assert!((MACOS_TRAFFIC_LIGHT_Y - 20.0).abs() < f64::EPSILON);

        let mac_script = bridge_script_for_platform(18082, "tok", "macos", true);
        assert!(mac_script.contains(r#"platform: "macos""#));
        assert!(mac_script.contains("overlayTitlebar: true"));

        let win_script = bridge_script_for_platform(18082, "tok", "windows", false);
        assert!(win_script.contains(r#"platform: "windows""#));
        assert!(win_script.contains("overlayTitlebar: false"));
    }
}
