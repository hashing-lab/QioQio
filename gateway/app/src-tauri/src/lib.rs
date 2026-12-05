//! qioqio 桌面壳（Tauri 2，macOS arm64 优先）。
//!
//! 生命周期分离（阶段 8 A 节）：
//! - 本壳**只**承载 UI 窗口；Daemon 由 launchd（`packaging/launchd/`）独立托管，
//!   壳内任何代码都不 spawn/kill/等待 daemon，也绝不经壳通道停止 daemon。
//! - 关闭窗口默认**隐藏**（`hide`）；`quit` 行为按 daemon settings.json 的
//!   `closeBehavior` 决定。settings 的权威写入方是 daemon Control API
//!   （PATCH /api/settings，router/stage7.py SettingsStore），本壳只读该文件，
//!   文件缺失/损坏/字段非法时一律回退 `hide`（关窗永不误杀任何服务）。
//! - Dock 点击（Reopen）恢复窗口；macOS 原生菜单栏常驻图标（`NSStatusItem` / `TrayIcon`）
//!   点击弹出状态与快捷治理弹窗（`menubar` 独立 WebView），右键提供极简系统菜单；
//!   关闭窗口默认隐藏至菜单栏（Daemon 保持独立运行）。
//!
//! 原生桥接暴露：`app_info`、`refresh_bridge`、`close_behavior`、`hide_main_window`、
//! `show_main_window`、`hide_menubar_popover`、`resize_menubar_popover`、
//! `set_tray_visible`、`update_tray_tooltip`、`tray_sync_state`、
//! `tray_notify_traffic`、`tray_notify_event`、`quit_app`。`quit_app` 仅退出 UI 进程。
//!
//! Control API 认证桥（00-port-map.md §4 方案 2 / KNOWN-LIMITATIONS #26）：
//! 宿主进程读取 0600 的 capability token（`state/control-api-token`）与
//! config.json 里的 control 端口，经 `initialization_script` 注入
//! `window.__QIOQIO_BRIDGE__ = { controlPort, token }`。token 只进 WebView
//! 内存（bridge.ts 的契约：绝不写 localStorage/日志）；页面脚本运行前注入，
//! 无竞态。token 文件缺失/不可读时注入空 token——daemon 按 §4 只放行
//! GET /api/health，UI 显示真实离线态（无假绿灯）。

pub mod instance;
pub mod tray_animator;

use crate::tray_animator::{TrayAnimator, TrayMode};
use qioqio_platform::backend::SystemProxyBackend;
use qioqio_platform::{
    RecoveryJournal, RecoveryOptions, ScProxySystemProxyBackend, StaleReason, SystemContext,
    recover_journal,
};
use serde::Serialize;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Once};
use std::time::{SystemTime, UNIX_EPOCH};
use tauri::{Emitter, Manager, RunEvent, WindowEvent};
use tauri_plugin_log::{RotationStrategy, Target, TargetKind, TimezoneStrategy};

/// 与 daemon `settings.json` 的 `closeBehavior` 对齐（hide|quit）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum CloseBehavior {
    #[default]
    Hide,
    Quit,
}

pub const MAIN_WINDOW_LABEL: &str = "main";
pub const MENUBAR_WINDOW_LABEL: &str = "menubar";
pub const TRAY_ID: &str = "qioqio-tray";
pub const DAEMON_LAUNCHD_LABEL: &str = "com.qioqio.daemon";
pub const MACOS_TRAFFIC_LIGHT_X: f64 = 18.0;
pub const MACOS_TRAFFIC_LIGHT_Y: f64 = 20.0;
pub const DEFAULT_WINDOW_WIDTH: f64 = 1040.0;
pub const DEFAULT_WINDOW_HEIGHT: f64 = 680.0;
pub const MENUBAR_POPOVER_WIDTH: f64 = 324.0;
pub const MENUBAR_POPOVER_DEFAULT_HEIGHT: f64 = 276.0;
pub const MENUBAR_BLUR_DEBOUNCE_MS: u64 = 220;

const TRAY_ICON_PNG: &[u8] = include_bytes!("../icons/tray/idle.png");
static LAST_MENUBAR_BLUR_MS: AtomicU64 = AtomicU64::new(0);
static LOCAL_RECOVERY_MUTEX: Mutex<()> = Mutex::new(());

/// 解析 QioQio 数据根目录（与 `crates/qioqio-daemon/src/paths.rs::Paths::resolve` 严格一致）：
/// `QIOQIO_HOME` > `QIOQIO_APP_SUPPORT` > `$HOME/Library/Application Support/QioQio`。
pub fn app_home_dir() -> PathBuf {
    let qioqio_home = std::env::var("QIOQIO_HOME").ok();
    let app_support = std::env::var("QIOQIO_APP_SUPPORT").ok();
    let home = std::env::var("HOME").ok();
    app_home_dir_from(
        qioqio_home.as_deref(),
        app_support.as_deref(),
        home.as_deref(),
    )
}

fn app_home_dir_from(
    qioqio_home: Option<&str>,
    app_support: Option<&str>,
    home: Option<&str>,
) -> PathBuf {
    if let Some(base) = qioqio_home.map(str::trim).filter(|s| !s.is_empty()) {
        return PathBuf::from(base);
    }
    if let Some(base) = app_support.map(str::trim).filter(|s| !s.is_empty()) {
        return PathBuf::from(base);
    }
    let home_dir = home.map(str::trim).filter(|s| !s.is_empty()).unwrap_or(".");
    PathBuf::from(home_dir)
        .join("Library")
        .join("Application Support")
        .join("QioQio")
}

/// daemon 侧 settings.json 路径；壳只读不写。
pub fn settings_file() -> PathBuf {
    app_home_dir().join("settings.json")
}

/// daemon 侧 config.json 路径（与 settings_file 同一目录）。
pub fn config_file() -> PathBuf {
    app_home_dir().join("config.json")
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

/// 从 runtime-ports.json 文本解析 `control`；缺失/非法时返回 None。
pub fn parse_runtime_control_port(runtime_ports_text: &str) -> Option<u16> {
    let value: serde_json::Value = serde_json::from_str(runtime_ports_text).ok()?;
    let port = value.get("control")?.as_i64()?;
    if (1024..=65535).contains(&port) {
        Some(port as u16)
    } else {
        None
    }
}

/// 读取 control 端口：QIOQIO_CONTROL_PORT -> runtime-ports.json -> config.json -> 18082。
pub fn resolve_control_port() -> u16 {
    if let Ok(raw) = std::env::var("QIOQIO_CONTROL_PORT")
        && let Ok(port) = raw.trim().parse::<u16>()
        && port >= 1024
    {
        return port;
    }
    for dir in runtime_state_dirs() {
        let rt_ports = dir.join("runtime-ports.json");
        if let Ok(text) = std::fs::read_to_string(&rt_ports)
            && let Some(port) = parse_runtime_control_port(&text)
        {
            return port;
        }
    }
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

/// 解析 `menubarIcon` 开关；缺失或非布尔时默认开启（true）。
pub fn parse_menubar_icon_enabled(raw: Option<bool>) -> bool {
    raw.unwrap_or(true)
}

/// 从 settings.json 读取是否显示菜单栏图标；默认 true。
pub fn load_menubar_icon_enabled() -> bool {
    load_menubar_icon_enabled_from(&settings_file())
}

pub fn load_menubar_icon_enabled_from(path: &std::path::Path) -> bool {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(_) => return true,
    };
    let value: serde_json::Value = match serde_json::from_str(&text) {
        Ok(value) => value,
        Err(_) => return true,
    };
    parse_menubar_icon_enabled(value.get("menubarIcon").and_then(|v| v.as_bool()))
}

fn now_epoch_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

pub fn should_suppress_reopen_after_blur(now_ms: u64, last_blur_ms: u64) -> bool {
    last_blur_ms > 0 && now_ms.saturating_sub(last_blur_ms) < MENUBAR_BLUR_DEBOUNCE_MS
}

#[allow(clippy::too_many_arguments)]
pub fn compute_popover_position(
    tray_x: f64,
    tray_y: f64,
    tray_w: f64,
    tray_h: f64,
    pop_w: f64,
    mon_x: f64,
    mon_y: f64,
    mon_w: f64,
) -> (f64, f64) {
    let margin = 8.0;
    let min_x = mon_x + margin;
    let max_x = (mon_x + mon_w - pop_w - margin).max(min_x);
    let centered_x = tray_x + (tray_w / 2.0) - (pop_w / 2.0);
    let x = centered_x.clamp(min_x, max_x);
    let y = (tray_y + tray_h + 2.0).max(mon_y);
    (x.round(), y.round())
}

pub const DEFAULT_LOG_FILE_NAME: &str = "qioqio-app";
const MAX_FRONTEND_LOG_CHARS: usize = 4096;
static PANIC_HOOK_INIT: Once = Once::new();

pub fn log_file_path_in_dir(dir: &Path) -> PathBuf {
    dir.join(format!("{DEFAULT_LOG_FILE_NAME}.log"))
}

fn resolved_log_file_path(app: &tauri::AppHandle) -> String {
    if let Ok(dir) = app.path().app_log_dir() {
        return log_file_path_in_dir(&dir).display().to_string();
    }
    if let Ok(home) = std::env::var("HOME") {
        let fallback = PathBuf::from(home)
            .join("Library")
            .join("Logs")
            .join("com.qioqio.desktop");
        return log_file_path_in_dir(&fallback).display().to_string();
    }
    format!("{DEFAULT_LOG_FILE_NAME}.log")
}

fn truncate_utf8_chars(s: &str, max_chars: usize) -> String {
    if let Some((idx, _)) = s.char_indices().nth(max_chars) {
        let mut out = s[..idx].to_string();
        out.push_str("...[truncated]");
        return out;
    }
    s.to_string()
}

fn redact_token_prefix(input: &str, prefix: &str, replacement: &str) -> String {
    let lower_prefix = prefix.to_ascii_lowercase();
    let lower = input.to_ascii_lowercase();
    let mut out = String::with_capacity(input.len());
    let mut cursor = 0usize;
    while cursor < input.len() {
        let Some(rel_idx) = lower[cursor..].find(&lower_prefix) else {
            out.push_str(&input[cursor..]);
            break;
        };
        let match_start = cursor + rel_idx;
        out.push_str(&input[cursor..match_start]);
        let after_prefix = match_start + prefix.len();
        let mut token_end = after_prefix;
        for (off, ch) in input[after_prefix..].char_indices() {
            if ch.is_whitespace()
                || matches!(ch, '"' | '\'' | ',' | ';' | ')' | ']' | '}' | '<' | '>')
            {
                token_end = after_prefix + off;
                break;
            }
            token_end = after_prefix + off + ch.len_utf8();
        }
        out.push_str(replacement);
        cursor = token_end;
    }
    out
}

pub fn redact_log_text_with_token(input: &str, active_token: Option<&str>) -> String {
    let mut s = input.to_string();
    if let Some(tok) = active_token.map(str::trim).filter(|t| !t.is_empty()) {
        s = s.replace(tok, "[REDACTED_TOKEN]");
    }
    s = redact_token_prefix(&s, "Bearer ", "Bearer [REDACTED]");
    s = redact_token_prefix(&s, "sk-", "sk-[REDACTED]");
    truncate_utf8_chars(&s, MAX_FRONTEND_LOG_CHARS)
}

pub fn redact_log_text(input: &str) -> String {
    let token = read_control_token();
    redact_log_text_with_token(input, token.as_deref())
}

fn sanitize_log_category(raw: &str) -> String {
    let cleaned: String = raw
        .trim()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | ':'))
        .take(48)
        .collect();
    if cleaned.is_empty() {
        "app".to_string()
    } else {
        cleaned
    }
}

fn install_panic_hook() {
    PANIC_HOOK_INIT.call_once(|| {
        let prev = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            let loc = info
                .location()
                .map(|l| format!("{}:{}:{}", l.file(), l.line(), l.column()))
                .unwrap_or_else(|| "unknown".to_string());
            let msg = if let Some(s) = info.payload().downcast_ref::<&str>() {
                (*s).to_string()
            } else if let Some(s) = info.payload().downcast_ref::<String>() {
                s.clone()
            } else {
                "non-string panic payload".to_string()
            };
            log::error!("[host:panic] at {loc}: {}", redact_log_text(&msg));
            prev(info);
        }));
    });
}

/// 展示用的应用信息：暴露构建 SHA、API 代次与运行态桥接信息。
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AppInfo {
    pub name: String,
    pub version: String,
    pub git_sha: String,
    pub build_id: String,
    pub build_profile: String,
    pub api_revision: u32,
    pub control_port: u16,
    pub has_token: bool,
    pub app_home_dir: String,
    pub log_level: String,
    pub capture_loopback: bool,
    pub log_file_path: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BridgeStatePayload {
    pub control_port: u16,
    pub token: String,
    pub platform: &'static str,
    pub overlay_titlebar: bool,
}

#[tauri::command]
fn app_info(app: tauri::AppHandle) -> AppInfo {
    let config = qioqio_core::AppConfig::default();
    AppInfo {
        name: qioqio_core::APP_NAME.to_string(),
        version: qioqio_core::VERSION.to_string(),
        git_sha: qioqio_core::GIT_SHA.to_string(),
        build_id: qioqio_core::build_id(),
        build_profile: qioqio_core::BUILD_PROFILE.to_string(),
        api_revision: qioqio_core::DAEMON_API_REVISION,
        control_port: resolve_control_port(),
        has_token: read_control_token().is_some(),
        app_home_dir: app_home_dir().display().to_string(),
        log_level: config.log_level.to_string(),
        capture_loopback: config.capture_loopback,
        log_file_path: resolved_log_file_path(&app),
    }
}

#[tauri::command]
fn log_frontend_event(level: String, category: String, message: String, detail: Option<String>) {
    let cat = sanitize_log_category(&category);
    let msg = redact_log_text(message.trim());
    let det = detail
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(redact_log_text);
    let line = match det {
        Some(d) => format!("[webview:{cat}] {msg} | {d}"),
        None => format!("[webview:{cat}] {msg}"),
    };
    match level.trim().to_ascii_lowercase().as_str() {
        "error" => log::error!("{line}"),
        "warn" | "warning" => log::warn!("{line}"),
        "debug" | "trace" => log::debug!("{line}"),
        _ => log::info!("{line}"),
    }
}

/// 动态刷新桥接参数（解决 App 先于 Daemon 启动、Daemon 重启换端口或轮换 Token 时的永久 401）。
#[tauri::command]
fn refresh_bridge() -> BridgeStatePayload {
    BridgeStatePayload {
        control_port: resolve_control_port(),
        token: read_control_token().unwrap_or_default(),
        platform: std::env::consts::OS,
        overlay_titlebar: cfg!(target_os = "macos"),
    }
}

fn automation_dir_from_env() -> Option<PathBuf> {
    std::env::var("QIOQIO_GUI_AUTOMATION_DIR")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
}

fn is_safe_automation_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

/// 仅在显式设置 `QIOQIO_GUI_AUTOMATION_DIR` 时接收真实 WebView 脚本执行回报（普通用户运行完全禁用）。
#[tauri::command]
fn e2e_report(id: String, ok: bool, data: serde_json::Value) -> Result<(), String> {
    let Some(dir) = automation_dir_from_env() else {
        return Err("automation disabled".to_string());
    };
    if !is_safe_automation_id(&id) {
        return Err("invalid automation command id".to_string());
    }
    let out_path = dir.join(format!("res-{id}.json"));
    let tmp_path = dir.join(format!(".res-{id}.tmp"));
    let body = serde_json::json!({ "id": id, "ok": ok, "data": data });
    let bytes = serde_json::to_vec_pretty(&body).map_err(|e| e.to_string())?;
    std::fs::write(&tmp_path, bytes).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp_path, &out_path).map_err(|e| e.to_string())?;
    Ok(())
}

fn spawn_gui_automation_loop(app_handle: tauri::AppHandle) {
    let Some(dir) = automation_dir_from_env() else {
        return;
    };
    std::thread::spawn(move || {
        let cmd_path = dir.join("cmd.json");
        loop {
            std::thread::sleep(std::time::Duration::from_millis(80));
            let Ok(raw) = std::fs::read_to_string(&cmd_path) else {
                continue;
            };
            let _ = std::fs::remove_file(&cmd_path);
            let Ok(val) = serde_json::from_str::<serde_json::Value>(&raw) else {
                continue;
            };
            let id = val
                .get("id")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let script = val
                .get("script")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            if !is_safe_automation_id(&id) || script.is_empty() {
                continue;
            }
            let Some(window) = app_handle.get_webview_window(MAIN_WINDOW_LABEL) else {
                let _ = e2e_report(
                    id,
                    false,
                    serde_json::json!("main webview window not available"),
                );
                continue;
            };
            let id_json = serde_json::to_string(&id).unwrap_or_else(|_| "\"\"".to_string());
            let wrapped = format!(
                "(async () => {{ try {{ const __res = await (async () => {{ {script} }})(); \
                 await window.__TAURI_INTERNALS__.invoke('e2e_report', {{ id: {id_json}, ok: true, data: __res === undefined ? null : __res }}); \
                 }} catch (err) {{ \
                 await window.__TAURI_INTERNALS__.invoke('e2e_report', {{ id: {id_json}, ok: false, data: String(err && err.stack ? err.stack : err) }}); \
                 }} }})();"
            );
            if let Err(err) = window.eval(&wrapped) {
                let _ = e2e_report(id, false, serde_json::json!(err.to_string()));
            }
        }
    });
}

/// 当前生效的关窗行为（只读；修改走 daemon PATCH /api/settings）。
#[tauri::command]
fn close_behavior() -> &'static str {
    match load_close_behavior() {
        CloseBehavior::Hide => "hide",
        CloseBehavior::Quit => "quit",
    }
}

fn is_safe_page_hash(page: &str) -> bool {
    !page.is_empty()
        && page.len() <= 64
        && page
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '/')
}

fn show_main_window_internal(app: &tauri::AppHandle, page: Option<&str>) -> Result<(), String> {
    if let Some(menubar) = app.get_webview_window(MENUBAR_WINDOW_LABEL) {
        let _ = menubar.hide();
    }
    let window = app
        .get_webview_window(MAIN_WINDOW_LABEL)
        .ok_or_else(|| format!("window {MAIN_WINDOW_LABEL} not found"))?;
    let _ = window.unminimize();
    window.show().map_err(|e| e.to_string())?;
    let _ = window.set_focus();
    if let Some(target_page) = page.map(str::trim).filter(|p| is_safe_page_hash(p)) {
        let hash = serde_json::to_string(&format!("#{target_page}")).map_err(|e| e.to_string())?;
        let _ = window.eval(format!("window.location.hash = {hash};"));
    }
    Ok(())
}

fn toggle_menubar_popover(app: &tauri::AppHandle, rect: tauri::Rect) {
    let Some(window) = app.get_webview_window(MENUBAR_WINDOW_LABEL) else {
        return;
    };
    if window.is_visible().unwrap_or(false) {
        let _ = window.hide();
        return;
    }
    let now_ms = now_epoch_ms();
    let last_blur_ms = LAST_MENUBAR_BLUR_MS.load(Ordering::Relaxed);
    if should_suppress_reopen_after_blur(now_ms, last_blur_ms) {
        return;
    }

    let monitors = app.available_monitors().unwrap_or_default();
    let matched_monitor = monitors
        .into_iter()
        .find(|m| {
            let sf = m.scale_factor();
            let mp = m.position().to_logical::<f64>(sf);
            let ms = m.size().to_logical::<f64>(sf);
            let tp = rect.position.to_logical::<f64>(sf);
            let ts = rect.size.to_logical::<f64>(sf);
            let cx = tp.x + ts.width / 2.0;
            let cy = tp.y + ts.height / 2.0;
            cx >= mp.x && cx <= mp.x + ms.width && cy >= mp.y && cy <= mp.y + ms.height + 64.0
        })
        .or_else(|| app.primary_monitor().ok().flatten());

    let scale = matched_monitor
        .as_ref()
        .map(|m| m.scale_factor())
        .unwrap_or_else(|| window.scale_factor().unwrap_or(2.0));
    let tray_pos = rect.position.to_logical::<f64>(scale);
    let tray_size = rect.size.to_logical::<f64>(scale);
    let (mon_x, mon_y, mon_w) = matched_monitor
        .as_ref()
        .map(|m| {
            let mp = m.position().to_logical::<f64>(scale);
            let ms = m.size().to_logical::<f64>(scale);
            (mp.x, mp.y, ms.width)
        })
        .unwrap_or((0.0, 0.0, 1440.0));

    let (px, py) = compute_popover_position(
        tray_pos.x,
        tray_pos.y,
        tray_size.width,
        tray_size.height,
        MENUBAR_POPOVER_WIDTH,
        mon_x,
        mon_y,
        mon_w,
    );
    let _ = window.set_position(tauri::LogicalPosition::new(px, py));
    let _ = window.show();
    let _ = window.set_focus();
}

/// 「退出到菜单栏」：仅隐藏窗口，daemon 不受影响。
#[tauri::command]
fn hide_main_window(app: tauri::AppHandle) -> Result<(), String> {
    let window = app
        .get_webview_window(MAIN_WINDOW_LABEL)
        .ok_or_else(|| format!("window {MAIN_WINDOW_LABEL} not found"))?;
    window.hide().map_err(|e| e.to_string())
}

/// 显示并聚焦主窗口，可选跳转到指定页面 Hash（如 `settings` / `diagnostics`）。
#[tauri::command]
fn show_main_window(app: tauri::AppHandle, page: Option<String>) -> Result<(), String> {
    show_main_window_internal(&app, page.as_deref())
}

#[tauri::command]
fn hide_menubar_popover(app: tauri::AppHandle) -> Result<(), String> {
    if let Some(window) = app.get_webview_window(MENUBAR_WINDOW_LABEL) {
        window.hide().map_err(|e| e.to_string())?;
    }
    Ok(())
}

#[tauri::command]
fn resize_menubar_popover(app: tauri::AppHandle, height: f64) -> Result<(), String> {
    if !height.is_finite() {
        return Err("invalid popover height".to_string());
    }
    let clamped = height.clamp(180.0, 560.0).ceil();
    let window = app
        .get_webview_window(MENUBAR_WINDOW_LABEL)
        .ok_or_else(|| format!("window {MENUBAR_WINDOW_LABEL} not found"))?;
    window
        .set_size(tauri::LogicalSize::new(MENUBAR_POPOVER_WIDTH, clamped))
        .map_err(|e| e.to_string())
}

#[tauri::command]
fn set_tray_visible(app: tauri::AppHandle, visible: bool) -> Result<(), String> {
    if !visible && let Some(window) = app.get_webview_window(MENUBAR_WINDOW_LABEL) {
        let _ = window.hide();
    }
    if let Some(tray) = app.tray_by_id(TRAY_ID) {
        tray.set_visible(visible).map_err(|e| e.to_string())?;
    }
    if let Some(animator) = app.try_state::<TrayAnimator>() {
        animator.set_visible(visible);
    }
    Ok(())
}

#[tauri::command]
fn update_tray_tooltip(app: tauri::AppHandle, tooltip: String) -> Result<(), String> {
    if let Some(tray) = app.tray_by_id(TRAY_ID) {
        tray.set_tooltip(Some(tooltip)).map_err(|e| e.to_string())?;
    }
    Ok(())
}

#[tauri::command]
fn tray_sync_state(animator: tauri::State<'_, TrayAnimator>, mode: TrayMode, reduce_motion: bool) {
    animator.sync_state(mode, reduce_motion);
}

#[tauri::command]
fn tray_notify_traffic(animator: tauri::State<'_, TrayAnimator>) {
    animator.notify_traffic();
}

#[tauri::command]
fn tray_notify_event(animator: tauri::State<'_, TrayAnimator>, kind: String) {
    animator.notify_event(kind);
}

/// 退出 UI 进程。daemon 由 launchd 继续托管，绝不经此停止 daemon；
/// 停止 daemon 是 UI 内的显式动作（POST /api/shutdown），不与关窗绑定。
#[tauri::command]
fn quit_app(app: tauri::AppHandle) {
    app.exit(0);
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LocalRecoverySnapshot {
    pub exists: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub phase: Option<String>,
    pub active: bool,
    pub owner_alive: bool,
    pub stale_reason: String,
    pub services: Vec<String>,
    pub conflicting_services: Vec<String>,
    pub external_change: bool,
    pub helper_available: bool,
    pub journal_path: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LocalEmergencyRestoreResult {
    pub status: String,
    pub recovered: bool,
    pub external_change: bool,
    pub proxy_restored: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub phase: Option<String>,
    pub reason: String,
    pub detail: String,
    pub restored_services: Vec<String>,
    pub conflicting_services: Vec<String>,
    pub errors: Vec<String>,
}

fn resolve_recovery_journal_path() -> PathBuf {
    for dir in runtime_state_dirs() {
        let candidate = dir.join("recovery.json");
        if candidate.is_file() {
            return candidate;
        }
    }
    app_home_dir()
        .join("runtime")
        .join("router")
        .join("state")
        .join("recovery.json")
}

fn find_existing_scproxy_helper() -> Option<PathBuf> {
    let bin_dir = app_home_dir().join("runtime").join("bin");
    let resolved = ScProxySystemProxyBackend::resolve_helper_path(&bin_dir);
    if resolved.is_file() {
        return Some(resolved);
    }
    if let Ok(home) = std::env::var("HOME") {
        let installed = PathBuf::from(home)
            .join(".local")
            .join("share")
            .join("qioqio")
            .join("bin")
            .join("scproxy");
        if installed.is_file() {
            return Some(installed);
        }
    }
    None
}

fn resolve_scproxy_backend_for_restore() -> Result<Arc<dyn SystemProxyBackend>, String> {
    if let Some(helper) = find_existing_scproxy_helper() {
        return Ok(Arc::new(ScProxySystemProxyBackend::new(helper)));
    }
    let bin_dir = app_home_dir().join("runtime").join("bin");
    let built = ScProxySystemProxyBackend::ensure_embedded_helper(&bin_dir)
        .map_err(|e| format!("无法准备系统代理恢复组件 scproxy: {e}"))?;
    Ok(Arc::new(ScProxySystemProxyBackend::new(built)))
}

fn stale_reason_label(reason: &StaleReason) -> String {
    match reason {
        StaleReason::NoJournal => "no_journal".to_string(),
        StaleReason::TerminalPhase(p) => format!("terminal:{p}"),
        StaleReason::OwnerDead => "owner_dead".to_string(),
        StaleReason::PidReused => "pid_reused".to_string(),
        StaleReason::HeartbeatStale => "heartbeat_stale".to_string(),
        StaleReason::OwnerAlive => "owner_alive".to_string(),
    }
}

pub fn inspect_recovery_with(
    journal_path: &Path,
    backend: Option<&dyn SystemProxyBackend>,
    ctx: &SystemContext,
) -> Result<LocalRecoverySnapshot, String> {
    let journal = RecoveryJournal::new(journal_path.to_path_buf());
    let now = ctx.clock.now();
    let payload = journal
        .load(now)
        .map_err(|e| format!("读取恢复日志失败: {e}"))?;
    let Some(payload) = payload else {
        return Ok(LocalRecoverySnapshot {
            exists: false,
            phase: None,
            active: false,
            owner_alive: false,
            stale_reason: "no_journal".to_string(),
            services: Vec::new(),
            conflicting_services: Vec::new(),
            external_change: false,
            helper_available: backend.is_some(),
            journal_path: journal_path.display().to_string(),
        });
    };

    let stale = journal.staleness(ctx.clock.as_ref(), ctx.process.as_ref());
    let services = if payload.applied_services.is_empty() {
        payload.selected_services.clone()
    } else {
        payload.applied_services.clone()
    };
    let mut conflicting_services = Vec::new();
    let mut external_change = payload.phase == "external_change";
    if !payload.is_terminal()
        && let (Some(backend), Some(fp)) = (backend, payload.applied_fingerprint.as_ref())
        && let Ok(snap) = backend.read_snapshot()
    {
        let svc_map: BTreeMap<String, qioqio_platform::model::JsonMap> = snap
            .services
            .into_iter()
            .map(|s| (s.name, s.config))
            .collect();
        if !fp.matches_current(&snap.active, &svc_map) {
            external_change = true;
            conflicting_services = fp.externally_changed_services(&svc_map);
        }
    }

    Ok(LocalRecoverySnapshot {
        exists: true,
        phase: Some(payload.phase.clone()),
        active: !payload.is_terminal(),
        owner_alive: stale == StaleReason::OwnerAlive,
        stale_reason: stale_reason_label(&stale),
        services,
        conflicting_services,
        external_change,
        helper_available: backend.is_some(),
        journal_path: journal_path.display().to_string(),
    })
}

pub fn emergency_restore_with(
    journal_path: &Path,
    backend: Arc<dyn SystemProxyBackend>,
    ctx: &SystemContext,
    force: bool,
) -> Result<LocalEmergencyRestoreResult, String> {
    let journal = RecoveryJournal::new(journal_path.to_path_buf());
    let now = ctx.clock.now();
    let before = journal
        .load(now)
        .map_err(|e| format!("读取恢复日志失败: {e}"))?;
    let Some(before_payload) = before else {
        return Ok(LocalEmergencyRestoreResult {
            status: "already_clean".to_string(),
            recovered: false,
            external_change: false,
            proxy_restored: true,
            phase: None,
            reason: "no_journal".to_string(),
            detail: "未检测到正在接管的系统代理记录，无需恢复。".to_string(),
            restored_services: Vec::new(),
            conflicting_services: Vec::new(),
            errors: Vec::new(),
        });
    };

    if before_payload.is_terminal() {
        if before_payload.phase == "external_change" {
            return Ok(LocalEmergencyRestoreResult {
                status: "conflict".to_string(),
                recovered: false,
                external_change: true,
                proxy_restored: false,
                phase: Some(before_payload.phase),
                reason: "external_proxy_change_not_overwritten".to_string(),
                detail: "检测到系统代理已被外部程序修改，已保留当前系统配置。".to_string(),
                restored_services: Vec::new(),
                conflicting_services: Vec::new(),
                errors: Vec::new(),
            });
        }
        if before_payload.phase == "failed" {
            return Ok(LocalEmergencyRestoreResult {
                status: "already_clean".to_string(),
                recovered: false,
                external_change: false,
                proxy_restored: true,
                phase: Some(before_payload.phase),
                reason: "already_rolled_back".to_string(),
                detail: "先前接管失败并已完整回滚，系统代理无残留，无需重复恢复。".to_string(),
                restored_services: Vec::new(),
                conflicting_services: Vec::new(),
                errors: Vec::new(),
            });
        }
        return Ok(LocalEmergencyRestoreResult {
            status: "already_clean".to_string(),
            recovered: false,
            external_change: false,
            proxy_restored: true,
            phase: Some(before_payload.phase),
            reason: "already_restored".to_string(),
            detail: "系统代理先前已恢复，无需重复操作。".to_string(),
            restored_services: Vec::new(),
            conflicting_services: Vec::new(),
            errors: Vec::new(),
        });
    }

    let report = recover_journal(
        &journal,
        Arc::clone(&backend),
        ctx,
        RecoveryOptions { force },
    )
    .map_err(|e| format!("执行本地代理恢复失败: {e}"))?;

    let mut conflicting_services = Vec::new();
    if report.external_change
        && let Some(fp) = before_payload.applied_fingerprint.as_ref()
        && let Ok(snap) = backend.read_snapshot()
    {
        let svc_map: BTreeMap<String, qioqio_platform::model::JsonMap> = snap
            .services
            .into_iter()
            .map(|s| (s.name, s.config))
            .collect();
        conflicting_services = fp.externally_changed_services(&svc_map);
    }

    let after_phase = journal
        .load(ctx.clock.now())
        .ok()
        .flatten()
        .map(|p| p.phase);

    if report.external_change {
        let conflict_list = if conflicting_services.is_empty() {
            "当前活跃网络服务".to_string()
        } else {
            conflicting_services.join("、")
        };
        return Ok(LocalEmergencyRestoreResult {
            status: "conflict".to_string(),
            recovered: false,
            external_change: true,
            proxy_restored: false,
            phase: after_phase,
            reason: report.reason,
            detail: format!(
                "检测到系统代理冲突（{conflict_list}），已安全让出且未覆盖你的手动代理设置。"
            ),
            restored_services: report.restored_services,
            conflicting_services,
            errors: report.errors,
        });
    }

    if report.reason == "owner_alive" {
        return Ok(LocalEmergencyRestoreResult {
            status: "owner_alive".to_string(),
            recovered: false,
            external_change: false,
            proxy_restored: false,
            phase: after_phase,
            reason: report.reason,
            detail: "接管进程仍在运行；若确认后台已无响应，请使用强制本地恢复。".to_string(),
            restored_services: Vec::new(),
            conflicting_services: Vec::new(),
            errors: report.errors,
        });
    }

    if report.recovered {
        let svc_text = if report.restored_services.is_empty() {
            "系统代理状态已清理".to_string()
        } else {
            format!(
                "已恢复 {} 的原始代理设置",
                report.restored_services.join("、")
            )
        };
        return Ok(LocalEmergencyRestoreResult {
            status: "restored".to_string(),
            recovered: true,
            external_change: false,
            proxy_restored: report.proxy_restored,
            phase: after_phase,
            reason: report.reason,
            detail: svc_text,
            restored_services: report.restored_services,
            conflicting_services: Vec::new(),
            errors: report.errors,
        });
    }

    Ok(LocalEmergencyRestoreResult {
        status: "failed".to_string(),
        recovered: false,
        external_change: false,
        proxy_restored: report.proxy_restored,
        phase: after_phase,
        reason: report.reason,
        detail: if report.errors.is_empty() {
            "本地系统代理恢复失败，请检查网络设置。".to_string()
        } else {
            report.errors.join("; ")
        },
        restored_services: report.restored_services,
        conflicting_services: Vec::new(),
        errors: report.errors,
    })
}

fn emergency_restore_local_guarded(force: bool) -> Result<LocalEmergencyRestoreResult, String> {
    let _guard = LOCAL_RECOVERY_MUTEX
        .lock()
        .map_err(|_| "本地恢复锁异常".to_string())?;
    let journal_path = resolve_recovery_journal_path();
    let backend = resolve_scproxy_backend_for_restore()?;
    let ctx = SystemContext::real();
    emergency_restore_with(&journal_path, backend, &ctx, force)
}

#[tauri::command]
async fn inspect_local_proxy_recovery() -> Result<LocalRecoverySnapshot, String> {
    tauri::async_runtime::spawn_blocking(|| {
        let journal_path = resolve_recovery_journal_path();
        let backend = find_existing_scproxy_helper()
            .map(|p| Arc::new(ScProxySystemProxyBackend::new(p)) as Arc<dyn SystemProxyBackend>);
        let ctx = SystemContext::real();
        inspect_recovery_with(&journal_path, backend.as_deref(), &ctx)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct PickedAgentPath {
    cancelled: bool,
    path: Option<String>,
    name: Option<String>,
    kind: Option<String>,
    bundle_id: Option<String>,
    error: Option<String>,
}

fn inspect_bundle_plist_meta(app_path: &Path) -> (Option<String>, Option<String>) {
    let plist = app_path.join("Contents").join("Info.plist");
    if !plist.is_file() {
        return (None, None);
    }
    let Ok(out) = std::process::Command::new("/usr/bin/plutil")
        .args(["-convert", "json", "-o", "-"])
        .arg(&plist)
        .output()
    else {
        return (None, None);
    };
    if !out.status.success() {
        return (None, None);
    }
    let Ok(val) = serde_json::from_slice::<serde_json::Value>(&out.stdout) else {
        return (None, None);
    };
    let bundle_id = val
        .get("CFBundleIdentifier")
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let name = val
        .get("CFBundleDisplayName")
        .or_else(|| val.get("CFBundleName"))
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    (bundle_id, name)
}

#[cfg(target_os = "macos")]
fn pick_agent_path_blocking(preferred_kind: Option<String>) -> PickedAgentPath {
    let want_app = preferred_kind.as_deref() == Some("app");
    let default_dir = if want_app && Path::new("/Applications").is_dir() {
        Some("/Applications")
    } else if Path::new("/opt/homebrew/bin").is_dir() {
        Some("/opt/homebrew/bin")
    } else if Path::new("/usr/local/bin").is_dir() {
        Some("/usr/local/bin")
    } else {
        None
    };
    let loc_clause = default_dir
        .map(|d| format!(" default location POSIX file \"{d}\""))
        .unwrap_or_default();
    let script = if want_app {
        format!(
            "try\nPOSIX path of (choose file of type {{\"com.apple.application-bundle\"}} with prompt \"选择桌面应用 (.app)\"{loc_clause})\non error number -128\nreturn \"__QIO_CANCELLED__\"\nend try"
        )
    } else {
        format!(
            "try\nPOSIX path of (choose file with prompt \"选择 CLI 可执行文件或桌面应用\"{loc_clause})\non error number -128\nreturn \"__QIO_CANCELLED__\"\nend try"
        )
    };
    let output = match std::process::Command::new("/usr/bin/osascript")
        .args(["-e", &script])
        .output()
    {
        Ok(out) => out,
        Err(err) => {
            return PickedAgentPath {
                cancelled: false,
                path: None,
                name: None,
                kind: None,
                bundle_id: None,
                error: Some(format!("调用系统文件选择器失败：{err}")),
            };
        }
    };
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        return PickedAgentPath {
            cancelled: false,
            path: None,
            name: None,
            kind: None,
            bundle_id: None,
            error: Some(if stderr.is_empty() {
                "系统文件选择器未返回结果".to_string()
            } else {
                stderr
            }),
        };
    }
    let raw = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if raw.is_empty() || raw == "__QIO_CANCELLED__" {
        return PickedAgentPath {
            cancelled: true,
            path: None,
            name: None,
            kind: None,
            bundle_id: None,
            error: None,
        };
    }
    let clean = raw.trim_end_matches('/').to_string();
    let p = Path::new(&clean);
    let is_app = clean.to_ascii_lowercase().ends_with(".app") && p.is_dir();
    let (bundle_id, plist_name) = if is_app {
        inspect_bundle_plist_meta(p)
    } else {
        (None, None)
    };
    let name = plist_name.or_else(|| {
        p.file_name()
            .and_then(|s| s.to_str())
            .map(|s| s.trim_end_matches(".app").to_string())
    });
    PickedAgentPath {
        cancelled: false,
        path: Some(clean),
        name,
        kind: Some(if is_app { "app" } else { "cli" }.to_string()),
        bundle_id,
        error: None,
    }
}

#[cfg(not(target_os = "macos"))]
fn pick_agent_path_blocking(_preferred_kind: Option<String>) -> PickedAgentPath {
    PickedAgentPath {
        cancelled: false,
        path: None,
        name: None,
        kind: None,
        bundle_id: None,
        error: Some("仅 macOS 支持原生文件选择器".to_string()),
    }
}

#[tauri::command]
async fn pick_agent_path(kind: Option<String>) -> Result<PickedAgentPath, String> {
    tauri::async_runtime::spawn_blocking(move || pick_agent_path_blocking(kind))
        .await
        .map_err(|e| e.to_string())
}

#[cfg(target_os = "macos")]
fn pick_workspace_directory_blocking() -> Result<Option<String>, String> {
    let script = "try\nPOSIX path of (choose folder with prompt \"选择允许 QioQio 访问的工作区目录\")\non error number -128\nreturn \"__QIO_CANCELLED__\"\nend try";
    let output = std::process::Command::new("/usr/bin/osascript")
        .args(["-e", script])
        .output()
        .map_err(|e| format!("无法打开目录选择器：{e}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        return Err(if stderr.is_empty() {
            "目录选择器调用失败".to_string()
        } else {
            stderr
        });
    }
    let text = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if text.is_empty() || text == "__QIO_CANCELLED__" {
        return Ok(None);
    }
    let clean = text.trim_end_matches('/');
    Ok(Some(if clean.is_empty() {
        "/".to_string()
    } else {
        clean.to_string()
    }))
}

#[cfg(not(target_os = "macos"))]
fn pick_workspace_directory_blocking() -> Result<Option<String>, String> {
    Ok(None)
}

#[tauri::command]
async fn pick_workspace_directory() -> Result<Option<String>, String> {
    tauri::async_runtime::spawn_blocking(pick_workspace_directory_blocking)
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn emergency_restore_proxy_local(force: bool) -> Result<LocalEmergencyRestoreResult, String> {
    tauri::async_runtime::spawn_blocking(move || emergency_restore_local_guarded(force))
        .await
        .map_err(|e| e.to_string())?
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DaemonRestartResult {
    pub ok: bool,
    pub method: String,
    pub detail: String,
}

pub fn launchd_domain_target(uid: &str) -> String {
    format!("gui/{}/{}", uid.trim(), DAEMON_LAUNCHD_LABEL)
}

#[cfg(target_os = "macos")]
fn daemon_plist_path() -> Option<PathBuf> {
    std::env::var("HOME")
        .ok()
        .map(|h| h.trim().to_string())
        .filter(|h| !h.is_empty())
        .map(|home| {
            PathBuf::from(home)
                .join("Library")
                .join("LaunchAgents")
                .join(format!("{DAEMON_LAUNCHD_LABEL}.plist"))
        })
}

#[cfg(target_os = "macos")]
fn restart_daemon_blocking() -> DaemonRestartResult {
    let uid_out = match std::process::Command::new("id").arg("-u").output() {
        Ok(out) if out.status.success() => out,
        Ok(out) => {
            let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
            return DaemonRestartResult {
                ok: false,
                method: "uid_lookup_failed".to_string(),
                detail: if err.is_empty() {
                    "无法获取当前用户 UID".to_string()
                } else {
                    format!("无法获取当前用户 UID: {err}")
                },
            };
        }
        Err(e) => {
            return DaemonRestartResult {
                ok: false,
                method: "uid_lookup_failed".to_string(),
                detail: format!("执行 id -u 失败: {e}"),
            };
        }
    };

    let uid = String::from_utf8_lossy(&uid_out.stdout).trim().to_string();
    if uid.is_empty() {
        return DaemonRestartResult {
            ok: false,
            method: "uid_lookup_failed".to_string(),
            detail: "id -u 返回空 UID".to_string(),
        };
    }

    let domain = format!("gui/{uid}");
    let target = launchd_domain_target(&uid);
    let first = std::process::Command::new("launchctl")
        .args(["kickstart", "-k", &target])
        .output();

    match first {
        Ok(out) if out.status.success() => DaemonRestartResult {
            ok: true,
            method: "launchctl_kickstart".to_string(),
            detail: format!("已通过 launchd 重启 Daemon ({target})"),
        },
        Ok(out) => {
            let first_err = String::from_utf8_lossy(&out.stderr).trim().to_string();
            if let Some(plist) = daemon_plist_path().filter(|p| p.is_file()) {
                let bootstrap = std::process::Command::new("launchctl")
                    .arg("bootstrap")
                    .arg(&domain)
                    .arg(&plist)
                    .output();
                let second = std::process::Command::new("launchctl")
                    .args(["kickstart", "-k", &target])
                    .output();
                if let Ok(sec) = second
                    && sec.status.success()
                {
                    return DaemonRestartResult {
                        ok: true,
                        method: "launchctl_bootstrap_kickstart".to_string(),
                        detail: format!("已重新加载并启动 LaunchAgent ({target})"),
                    };
                }
                let boot_err = bootstrap
                    .ok()
                    .map(|o| String::from_utf8_lossy(&o.stderr).trim().to_string())
                    .unwrap_or_default();
                let detail = [first_err, boot_err]
                    .into_iter()
                    .filter(|s| !s.is_empty())
                    .collect::<Vec<_>>()
                    .join("；");
                return DaemonRestartResult {
                    ok: false,
                    method: "launchctl_failed".to_string(),
                    detail: if detail.is_empty() {
                        format!("launchctl 重启 {target} 失败，请检查 LaunchAgent 状态")
                    } else {
                        format!("launchctl 重启失败：{detail}")
                    },
                };
            }

            DaemonRestartResult {
                ok: false,
                method: "launchctl_failed".to_string(),
                detail: if first_err.is_empty() {
                    format!(
                        "未找到正在运行的 LaunchAgent ({target})，请先运行 ./packaging/install-daemon.sh --apply 安装服务"
                    )
                } else {
                    format!(
                        "launchctl 重启失败（{first_err}），请确认已通过 ./packaging/install-daemon.sh --apply 安装 LaunchAgent"
                    )
                },
            }
        }
        Err(e) => DaemonRestartResult {
            ok: false,
            method: "launchctl_failed".to_string(),
            detail: format!("无法执行 launchctl: {e}"),
        },
    }
}

#[cfg(not(target_os = "macos"))]
fn restart_daemon_blocking() -> DaemonRestartResult {
    DaemonRestartResult {
        ok: false,
        method: "unsupported_platform".to_string(),
        detail: "当前仅支持在 macOS 通过 launchd 重启 Daemon".to_string(),
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExtensionLoginDeepLink {
    pub pair_id: String,
    pub raw_url: String,
}

#[derive(Default)]
struct PendingExtensionLogin(Mutex<Option<ExtensionLoginDeepLink>>);

fn is_valid_pair_id(id: &str) -> bool {
    (4..=80).contains(&id.len())
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

/// 解析私有 URI（`qioqio://extension/login?pairId=<id>`），严格校验 scheme/route/pairId。
#[must_use]
pub fn parse_extension_login_uri(raw: &str) -> Option<ExtensionLoginDeepLink> {
    let trimmed = raw.trim();
    let rest = trimmed.strip_prefix("qioqio://")?;
    let (route_part, query) = rest.split_once('?')?;
    let route = route_part.trim_end_matches('/').to_ascii_lowercase();
    if route != "extension/login" && route != "extension-login" {
        return None;
    }
    let pair_id = query.split('&').find_map(|pair| {
        let (k, v) = pair.split_once('=')?;
        let key = k.trim();
        (key.eq_ignore_ascii_case("pairId") || key.eq_ignore_ascii_case("pair_id"))
            .then(|| v.trim())
    })?;
    if !is_valid_pair_id(pair_id) {
        return None;
    }
    Some(ExtensionLoginDeepLink {
        pair_id: pair_id.to_string(),
        raw_url: trimmed.to_string(),
    })
}

fn handle_incoming_deep_link(app_handle: &tauri::AppHandle, raw_url: &str) {
    let Some(parsed) = parse_extension_login_uri(raw_url) else {
        log::info!("[host:deeplink] ignored unrecognized uri");
        return;
    };
    log::info!(
        "[host:deeplink] extension login uri received pairId={}",
        parsed.pair_id
    );
    if let Some(pending) = app_handle.try_state::<PendingExtensionLogin>()
        && let Ok(mut guard) = pending.0.lock()
    {
        *guard = Some(parsed.clone());
    }
    let _ = show_main_window_internal(app_handle, None);
    let _ = app_handle.emit("qioqio://extension-login", &parsed);
}

#[tauri::command]
fn take_pending_extension_login(
    pending: tauri::State<'_, PendingExtensionLogin>,
) -> Option<ExtensionLoginDeepLink> {
    pending
        .0
        .lock()
        .ok()
        .and_then(|mut guard| guard.take())
}

#[tauri::command]
async fn restart_daemon() -> Result<DaemonRestartResult, String> {
    tauri::async_runtime::spawn_blocking(restart_daemon_blocking)
        .await
        .map_err(|e| e.to_string())
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    install_panic_hook();
    let startup_deep_link = std::env::args()
        .skip(1)
        .find_map(|arg| parse_extension_login_uri(&arg));
    let activation_cmd = startup_deep_link
        .as_ref()
        .map_or_else(|| "show".to_string(), |d| format!("open {}", d.raw_url));
    let app_home = app_home_dir();
    let mut primary_lock = match instance::AppInstanceLock::acquire_with_command(&app_home, &activation_cmd) {
        Ok(instance::AcquireOutcome::Primary(lock)) => Some(lock),
        Ok(instance::AcquireOutcome::AlreadyRunning { pid, activated }) => {
            eprintln!(
                "[host:singleton] QioQio is already running (pid={pid}, activated={activated}); exiting duplicate instance"
            );
            return;
        }
        Err(err) => {
            eprintln!(
                "[host:singleton] failed to acquire app lock under {}: {err}; continuing",
                app_home.display()
            );
            None
        }
    };
    #[cfg(unix)]
    let activation_listener = primary_lock
        .as_mut()
        .and_then(instance::AppInstanceLock::take_activation_listener);
    tauri::Builder::default()
        .manage(PendingExtensionLogin(Mutex::new(startup_deep_link)))
        .invoke_handler(tauri::generate_handler![
            app_info,
            refresh_bridge,
            log_frontend_event,
            e2e_report,
            close_behavior,
            hide_main_window,
            show_main_window,
            hide_menubar_popover,
            resize_menubar_popover,
            set_tray_visible,
            update_tray_tooltip,
            tray_sync_state,
            tray_notify_traffic,
            tray_notify_event,
            inspect_local_proxy_recovery,
            emergency_restore_proxy_local,
            restart_daemon,
            pick_agent_path,
            pick_workspace_directory,
            take_pending_extension_login,
            quit_app
        ])
        .setup(move |app| {
            app.handle().plugin(
                tauri_plugin_log::Builder::default()
                    .clear_targets()
                    .targets([
                        Target::new(TargetKind::LogDir {
                            file_name: Some(DEFAULT_LOG_FILE_NAME.into()),
                        }),
                        Target::new(TargetKind::Stdout),
                    ])
                    .level(log::LevelFilter::Info)
                    .max_file_size(2 * 1024 * 1024)
                    .rotation_strategy(RotationStrategy::KeepSome(5))
                    .timezone_strategy(TimezoneStrategy::UseLocal)
                    .build(),
            )?;

            let control_port = resolve_control_port();
            let has_token = read_control_token().is_some();
            let log_path = resolved_log_file_path(app.handle());
            log::info!(
                "[host:startup] version={} buildId={} gitSha={} apiRev={} controlPort={} hasToken={} logPath={}",
                qioqio_core::VERSION,
                qioqio_core::build_id(),
                qioqio_core::GIT_SHA,
                qioqio_core::DAEMON_API_REVISION,
                control_port,
                has_token,
                log_path,
            );

            // 主窗口在 Rust 侧创建（tauri.conf.json 的 windows 为空数组），
            // 以便携带 initialization_script 注入认证桥（KNOWN-LIMITATIONS #26）。
            let script = bridge_init_script();
            let main_builder = tauri::WebviewWindowBuilder::new(
                app.handle(),
                MAIN_WINDOW_LABEL,
                tauri::WebviewUrl::App("index.html".into()),
            )
            .title("QioQio")
            .decorations(true)
            .inner_size(DEFAULT_WINDOW_WIDTH, DEFAULT_WINDOW_HEIGHT)
            .min_inner_size(700.0, 480.0)
            .resizable(true)
            .initialization_script(script.clone());
            #[cfg(target_os = "macos")]
            let main_builder = main_builder
                .title_bar_style(tauri::TitleBarStyle::Overlay)
                .hidden_title(true)
                .traffic_light_position(tauri::LogicalPosition::new(
                    MACOS_TRAFFIC_LIGHT_X,
                    MACOS_TRAFFIC_LIGHT_Y,
                ));
            main_builder.build()?;
            log::info!("[host:window] main webview created");

            // 预创建 macOS 原生菜单栏常驻 Popover 窗口（隐藏，点击托盘图标定位显示）。
            let popover_builder = tauri::WebviewWindowBuilder::new(
                app.handle(),
                MENUBAR_WINDOW_LABEL,
                tauri::WebviewUrl::App("index.html?window=menubar".into()),
            )
            .title("QioQio Menu Bar")
            .decorations(false)
            .resizable(false)
            .skip_taskbar(true)
            .always_on_top(true)
            .visible(false)
            .inner_size(MENUBAR_POPOVER_WIDTH, MENUBAR_POPOVER_DEFAULT_HEIGHT)
            .initialization_script(script);
            #[cfg(target_os = "macos")]
            let popover_builder = popover_builder.transparent(true).shadow(false);
            popover_builder.build()?;
            log::info!("[host:window] menubar popover webview created");

            let tray_menu = tauri::menu::MenuBuilder::new(app)
                .text("open", "打开 QioQio")
                .text("settings", "设置...")
                .text("emergency_restore", "紧急恢复系统代理")
                .separator()
                .text("quit", "退出 QioQio")
                .build()?;

            let tray_icon = tauri::image::Image::from_bytes(TRAY_ICON_PNG)?;
            let tray = tauri::tray::TrayIconBuilder::with_id(TRAY_ID)
                .icon(tray_icon)
                .icon_as_template(true)
                .tooltip("QioQio")
                .menu(&tray_menu)
                .show_menu_on_left_click(false)
                .on_menu_event(|app, event| match event.id().as_ref() {
                    "open" => {
                        let _ = show_main_window_internal(app, Some("home"));
                    }
                    "settings" => {
                        let _ = show_main_window_internal(app, Some("settings"));
                    }
                    "emergency_restore" => {
                        let app_handle = app.clone();
                        std::thread::spawn(move || {
                            if let Ok(result) = emergency_restore_local_guarded(true) {
                                let _ = app_handle.emit("qioqio://local-recovery", &result);
                                if let Some(tray) = app_handle.tray_by_id(TRAY_ID) {
                                    let _ = tray
                                        .set_tooltip(Some(format!("QioQio — {}", result.detail)));
                                }
                            }
                        });
                    }
                    "quit" => {
                        log::info!("[host:lifecycle] quit requested from tray menu");
                        app.exit(0);
                    }
                    _ => {}
                })
                .on_tray_icon_event(|tray, event| {
                    if let tauri::tray::TrayIconEvent::Click {
                        button: tauri::tray::MouseButton::Left,
                        button_state: tauri::tray::MouseButtonState::Up,
                        rect,
                        ..
                    } = event
                    {
                        if let Some(animator) = tray.app_handle().try_state::<TrayAnimator>() {
                            animator.on_tray_click();
                        }
                        toggle_menubar_popover(tray.app_handle(), rect);
                    }
                })
                .build(app)?;

            let tray_visible = load_menubar_icon_enabled();
            if !tray_visible {
                let _ = tray.set_visible(false);
            }
            let animator = TrayAnimator::start(app.handle().clone(), TRAY_ID, tray_visible)
                .map_err(std::io::Error::other)?;
            app.manage(animator);
            log::info!("[host:tray] initialized visible={tray_visible}");

            if let Some(lock) = primary_lock.take() {
                app.manage(lock);
            }
            #[cfg(unix)]
            if let Some(listener) = activation_listener {
                let app_handle = app.handle().clone();
                std::thread::Builder::new()
                    .name("qioqio-app-activate".to_string())
                    .spawn(move || {
                        for incoming in listener.incoming() {
                            let Ok(stream) = incoming else {
                                break;
                            };
                            if let Some(cmd) = instance::read_activation_command(stream) {
                                log::info!("[host:singleton] received activation command");
                                let handle = app_handle.clone();
                                let _ = app_handle.run_on_main_thread(move || {
                                    if let Some(raw_url) = cmd.strip_prefix("open ") {
                                        handle_incoming_deep_link(&handle, raw_url.trim());
                                    } else {
                                        let _ = show_main_window_internal(&handle, None);
                                    }
                                });
                            }
                        }
                    })
                    .ok();
            }

            spawn_gui_automation_loop(app.handle().clone());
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
                let behavior = load_close_behavior();
                log::info!("[host:window] main close requested behavior={behavior:?}");
                if behavior == CloseBehavior::Hide {
                    api.prevent_close();
                    if let Some(window) = app_handle.get_webview_window(MAIN_WINDOW_LABEL) {
                        let _ = window.hide();
                    }
                }
            }
            // Popover 窗口失焦或关闭请求 → 隐藏并记录失焦时刻，避免再次点击托盘按钮立即重开。
            RunEvent::WindowEvent {
                label,
                event: WindowEvent::Focused(false),
                ..
            } if label == MENUBAR_WINDOW_LABEL => {
                if let Some(window) = app_handle.get_webview_window(MENUBAR_WINDOW_LABEL)
                    && window.is_visible().unwrap_or(false)
                {
                    LAST_MENUBAR_BLUR_MS.store(now_epoch_ms(), Ordering::Relaxed);
                    let _ = window.hide();
                }
            }
            RunEvent::WindowEvent {
                label,
                event: WindowEvent::CloseRequested { api, .. },
                ..
            } if label == MENUBAR_WINDOW_LABEL => {
                api.prevent_close();
                if let Some(window) = app_handle.get_webview_window(MENUBAR_WINDOW_LABEL) {
                    let _ = window.hide();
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
            #[cfg(any(target_os = "macos", target_os = "ios"))]
            RunEvent::Opened { urls } => {
                for url in urls {
                    handle_incoming_deep_link(app_handle, url.as_str());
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
    fn app_home_dir_prioritizes_qioqio_home_like_daemon() {
        assert_eq!(
            app_home_dir_from(
                Some("/tmp/custom-home"),
                Some("/tmp/app-support"),
                Some("/Users/demo")
            ),
            PathBuf::from("/tmp/custom-home")
        );
        assert_eq!(
            app_home_dir_from(None, Some("/tmp/app-support"), Some("/Users/demo")),
            PathBuf::from("/tmp/app-support")
        );
        assert_eq!(
            app_home_dir_from(None, None, Some("/Users/demo")),
            PathBuf::from("/Users/demo/Library/Application Support/QioQio")
        );
    }

    #[test]
    fn runtime_control_port_and_automation_id_guards() {
        assert_eq!(
            parse_runtime_control_port(r#"{"control":18982,"frontend":18980}"#),
            Some(18982)
        );
        assert_eq!(parse_runtime_control_port(r#"{"control":80}"#), None);
        assert!(is_safe_automation_id("step-1_ok"));
        assert!(!is_safe_automation_id("../escape"));
        assert!(!is_safe_automation_id(""));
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

    #[test]
    fn tray_template_png_decodes_cleanly() {
        let img = tauri::image::Image::from_bytes(TRAY_ICON_PNG).expect("valid tray template png");
        assert_eq!(img.width(), 36);
        assert_eq!(img.height(), 36);
    }

    #[test]
    fn menubar_icon_setting_defaults_true_and_respects_false() {
        assert!(parse_menubar_icon_enabled(None));
        assert!(parse_menubar_icon_enabled(Some(true)));
        assert!(!parse_menubar_icon_enabled(Some(false)));
        assert!(load_menubar_icon_enabled_from(&tmp_file(
            "mb-missing.json",
            None
        )));
        assert!(!load_menubar_icon_enabled_from(&tmp_file(
            "mb-false.json",
            Some(r#"{"menubarIcon":false}"#)
        )));
    }

    #[test]
    fn compute_popover_position_centers_and_clamps_within_monitor() {
        let (x, y) = compute_popover_position(1200.0, 0.0, 28.0, 24.0, 324.0, 0.0, 0.0, 1440.0);
        assert_eq!(x, 1052.0);
        assert_eq!(y, 26.0);

        let (clamped_right, _) =
            compute_popover_position(1410.0, 0.0, 28.0, 24.0, 324.0, 0.0, 0.0, 1440.0);
        assert_eq!(clamped_right, 1108.0);

        let (clamped_left, _) =
            compute_popover_position(4.0, 0.0, 28.0, 24.0, 324.0, 0.0, 0.0, 1440.0);
        assert_eq!(clamped_left, 8.0);
    }

    #[test]
    fn blur_debounce_suppresses_immediate_tray_reopen() {
        assert!(!should_suppress_reopen_after_blur(1000, 0));
        assert!(should_suppress_reopen_after_blur(1100, 1000));
        assert!(!should_suppress_reopen_after_blur(1300, 1000));
    }

    #[test]
    fn local_emergency_recovery_is_idempotent_and_preserves_conflicts() {
        use qioqio_platform::journal::ExpectedProxy;
        use qioqio_platform::{
            BeginPlan, FakeClock, FakeProcessControl, FakeProcessInfo, FakeSystemProxyBackend,
            SystemProxyTransaction,
        };

        let dir = std::env::temp_dir().join(format!(
            "qioqio-shell-recover-{}-{}",
            std::process::id(),
            now_epoch_ms()
        ));
        fs::create_dir_all(&dir).unwrap();
        let journal_path = dir.join("recovery.json");

        let backend = Arc::new(FakeSystemProxyBackend::with_services(&["Wi-Fi"]));
        backend.set_active("HTTPEnable", serde_json::json!(0));
        let proc_info = Arc::new(FakeProcessInfo::new());
        let ctx = SystemContext {
            clock: Arc::new(FakeClock::new(200.0)),
            process: proc_info.clone(),
            control: Arc::new(FakeProcessControl::new()),
        };

        // 1. 干净状态 -> already_clean
        let clean_snap =
            inspect_recovery_with(&journal_path, Some(backend.as_ref()), &ctx).unwrap();
        assert!(!clean_snap.exists);
        assert!(!clean_snap.active);
        let clean_res =
            emergency_restore_with(&journal_path, backend.clone(), &ctx, false).unwrap();
        assert_eq!(clean_res.status, "already_clean");

        // 2. 启动接管事务（模拟存活 owner）
        let self_pid = std::process::id();
        proc_info.alive(self_pid, 100.0);
        let mut txn =
            SystemProxyTransaction::open(&journal_path, backend.clone(), ctx.clone()).unwrap();
        txn.begin(BeginPlan {
            expected: ExpectedProxy {
                host: "127.0.0.1".into(),
                http_port: 18080,
                socks_port: None,
            },
            selected_services: vec!["Wi-Fi".into()],
            ..BeginPlan::default()
        })
        .unwrap();
        txn.apply().unwrap();
        txn.activate(None).unwrap();
        drop(txn);

        let active_snap =
            inspect_recovery_with(&journal_path, Some(backend.as_ref()), &ctx).unwrap();
        assert!(active_snap.active);
        assert!(active_snap.owner_alive);

        // 非强制模式尊重 owner_alive；强制模式（如 Daemon 卡死）可执行 CAS 恢复
        let owner_res =
            emergency_restore_with(&journal_path, backend.clone(), &ctx, false).unwrap();
        assert_eq!(owner_res.status, "owner_alive");

        let restored = emergency_restore_with(&journal_path, backend.clone(), &ctx, true).unwrap();
        assert_eq!(restored.status, "restored");
        assert!(restored.recovered);
        assert_eq!(restored.restored_services, vec!["Wi-Fi".to_string()]);

        // 幂等性：再次执行返回 already_clean
        let idempotent =
            emergency_restore_with(&journal_path, backend.clone(), &ctx, true).unwrap();
        assert_eq!(idempotent.status, "already_clean");

        // 3. 外部用户更改代理 -> 恢复绝不覆盖且准确报告 conflict
        let mut txn2 =
            SystemProxyTransaction::open(&journal_path, backend.clone(), ctx.clone()).unwrap();
        txn2.begin(BeginPlan {
            expected: ExpectedProxy {
                host: "127.0.0.1".into(),
                http_port: 18080,
                socks_port: None,
            },
            selected_services: vec!["Wi-Fi".into()],
            ..BeginPlan::default()
        })
        .unwrap();
        txn2.apply().unwrap();
        txn2.activate(None).unwrap();
        drop(txn2);

        backend.set_active("HTTPEnable", serde_json::json!(1));
        backend.set_active("HTTPProxy", serde_json::json!("127.0.0.1"));
        backend.set_active("HTTPPort", serde_json::json!(7890));

        let conflict_snap =
            inspect_recovery_with(&journal_path, Some(backend.as_ref()), &ctx).unwrap();
        assert!(conflict_snap.external_change);
        let conflict = emergency_restore_with(&journal_path, backend.clone(), &ctx, true).unwrap();
        assert_eq!(conflict.status, "conflict");
        assert!(conflict.external_change);
        assert_eq!(
            backend.read_active().unwrap()["HTTPPort"],
            serde_json::json!(7890)
        );

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn launchd_domain_target_formats_gui_service() {
        assert_eq!(launchd_domain_target("501"), "gui/501/com.qioqio.daemon");
        assert_eq!(launchd_domain_target(" 502\n"), "gui/502/com.qioqio.daemon");
    }

    #[test]
    fn redact_log_text_strips_secrets_and_truncates_utf8_safely() {
        let raw = "Authorization: Bearer secret-tok-12345 api=sk-abcdef123456 raw=my-cap-token";
        let redacted = redact_log_text_with_token(raw, Some("my-cap-token"));
        assert!(!redacted.contains("secret-tok-12345"));
        assert!(!redacted.contains("sk-abcdef123456"));
        assert!(!redacted.contains("my-cap-token"));
        assert!(redacted.contains("Bearer [REDACTED]"));
        assert!(redacted.contains("sk-[REDACTED]"));
        assert!(redacted.contains("[REDACTED_TOKEN]"));

        let long_cn = "中".repeat(MAX_FRONTEND_LOG_CHARS + 32);
        let truncated = truncate_utf8_chars(&long_cn, MAX_FRONTEND_LOG_CHARS);
        assert!(truncated.ends_with("...[truncated]"));
        assert_eq!(
            log_file_path_in_dir(Path::new("/tmp/logs")),
            PathBuf::from("/tmp/logs/qioqio-app.log")
        );
    }

    #[test]
    fn parse_extension_login_uri_validates_scheme_route_and_pair_id() {
        let valid = parse_extension_login_uri("qioqio://extension/login?pairId=pair-1234abcd")
            .expect("valid deep link");
        assert_eq!(valid.pair_id, "pair-1234abcd");

        let alt = parse_extension_login_uri("qioqio://extension-login/?pair_id=pair_9988&src=ext")
            .expect("valid alt route");
        assert_eq!(alt.pair_id, "pair_9988");

        assert!(parse_extension_login_uri("https://extension/login?pairId=pair-1234").is_none());
        assert!(parse_extension_login_uri("qioqio://other/path?pairId=pair-1234").is_none());
        assert!(parse_extension_login_uri("qioqio://extension/login?pairId=ab").is_none());
        assert!(parse_extension_login_uri("qioqio://extension/login?pairId=bad/id").is_none());
    }
}
