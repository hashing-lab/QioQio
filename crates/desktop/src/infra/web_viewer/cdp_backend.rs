//! Headless Chromium CDP offscreen streaming backend for Linux (X11/Wayland/headless CI)
//! and optional cross-platform CDP troubleshooting.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::Context as _;
use base64::Engine as _;
use futures_util::{SinkExt as _, StreamExt as _};
use serde_json::Value;
use tokio::io::{AsyncBufReadExt as _, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio_tungstenite::tungstenite::Message;

use crate::domain::{
    DecodedWebFrame, WebBackend, WebBackendEvent, WebBackendKind, WebInputEvent, WebProfileConfig,
    validate_web_url,
};

use super::cdp_process::{
    CHROMIUM_PID_FILE, OwnedTempDir, kill_unix_process_group, reap_orphaned_chromium_for_profile,
};
pub use super::cdp_process::{parse_devtools_ws_url, read_devtools_active_port};
use super::cdp_protocol::{
    CdpCommand, CdpIncoming, CdpParsedEvent, browser_close, decode_image_bytes_to_bgra_and_png,
    emulation_set_device_metrics_override, emulation_set_page_scale_factor, log_enable,
    network_clear_browser_cache, network_clear_browser_cookies, page_capture_screenshot_png,
    page_enable, page_get_navigation_history, page_navigate, page_navigate_to_history_entry,
    page_reload, page_screencast_frame_ack, page_start_screencast, page_stop_loading,
    page_stop_screencast, parse_cdp_event, parse_cdp_incoming, parse_navigation_history,
    runtime_enable, storage_clear_data_for_origin, target_attach_to_target, target_close_target,
    target_create_browser_context, target_create_target, target_dispose_browser_context,
    target_set_discover_targets, web_input_to_cdp_command,
};

const DEFAULT_WIDTH: u32 = 960;
const DEFAULT_HEIGHT: u32 = 720;
const DEFAULT_SCALE: f32 = 1.0;
const SCREENCAST_JPEG_QUALITY: u8 = 82;
const PNG_SNAPSHOT_INTERVAL: Duration = Duration::from_millis(1500);
const SCREENSHOT_RPC_COOLDOWN: Duration = Duration::from_millis(500);
const CHROMIUM_STARTUP_TIMEOUT: Duration = Duration::from_secs(12);

pub struct CdpWebBackend {
    profile: WebProfileConfig,
    event_tx: mpsc::UnboundedSender<WebBackendEvent>,
    ws_endpoint_override: Option<String>,
    actor_tx: Option<mpsc::UnboundedSender<CdpActorCmd>>,
    latest_snapshots: Arc<Mutex<HashMap<String, Vec<u8>>>>,
    shutdown_flag: Arc<AtomicBool>,
    browser_pid: Arc<AtomicU32>,
    fallback_runtime: Option<Arc<tokio::runtime::Runtime>>,
}

impl CdpWebBackend {
    #[must_use]
    pub fn new(
        profile: WebProfileConfig,
        event_tx: mpsc::UnboundedSender<WebBackendEvent>,
    ) -> Self {
        Self {
            profile,
            event_tx,
            ws_endpoint_override: None,
            actor_tx: None,
            latest_snapshots: Arc::new(Mutex::new(HashMap::new())),
            shutdown_flag: Arc::new(AtomicBool::new(false)),
            browser_pid: Arc::new(AtomicU32::new(0)),
            fallback_runtime: None,
        }
    }

    /// Creates a `CdpWebBackend` attached directly to an existing `ws://127.0.0.1:<port>/...`
    /// CDP WebSocket endpoint (used by mock CDP E2E tests without spawning Chromium).
    #[must_use]
    pub fn connect_ws(
        ws_endpoint: impl Into<String>,
        profile: WebProfileConfig,
        event_tx: mpsc::UnboundedSender<WebBackendEvent>,
    ) -> Self {
        Self {
            profile,
            event_tx,
            ws_endpoint_override: Some(ws_endpoint.into()),
            actor_tx: None,
            latest_snapshots: Arc::new(Mutex::new(HashMap::new())),
            shutdown_flag: Arc::new(AtomicBool::new(false)),
            browser_pid: Arc::new(AtomicU32::new(0)),
            fallback_runtime: None,
        }
    }

    #[must_use]
    pub fn profile(&self) -> &WebProfileConfig {
        &self.profile
    }

    fn ensure_actor(&mut self) -> anyhow::Result<&mpsc::UnboundedSender<CdpActorCmd>> {
        if self.actor_tx.is_none() {
            let handle = if let Ok(h) = tokio::runtime::Handle::try_current() {
                h
            } else {
                let rt = self.fallback_runtime.get_or_insert_with(|| {
                    Arc::new(
                        tokio::runtime::Builder::new_multi_thread()
                            .worker_threads(2)
                            .enable_all()
                            .thread_name("qioqio-cdp-backend")
                            .build()
                            .expect("cdp fallback tokio runtime"),
                    )
                });
                rt.handle().clone()
            };

            let (actor_tx, actor_rx) = mpsc::unbounded_channel();
            let actor = CdpActor::new(
                self.profile.clone(),
                self.ws_endpoint_override.clone(),
                self.event_tx.clone(),
                Arc::clone(&self.latest_snapshots),
                Arc::clone(&self.shutdown_flag),
                Arc::clone(&self.browser_pid),
            );
            handle.spawn(actor.run(actor_rx));
            self.actor_tx = Some(actor_tx);
        }
        Ok(self.actor_tx.as_ref().expect("actor_tx initialized"))
    }

    fn send_cmd(&mut self, cmd: CdpActorCmd) -> anyhow::Result<()> {
        let tx = self.ensure_actor()?;
        tx.send(cmd)
            .map_err(|_| anyhow::anyhow!("CDP actor channel closed"))
    }
}

impl Drop for CdpWebBackend {
    fn drop(&mut self) {
        self.shutdown_flag.store(true, Ordering::SeqCst);
        if let Some(tx) = self.actor_tx.take() {
            let _ = tx.send(CdpActorCmd::Shutdown);
        }
        // Synchronously reap the Chromium process group in case the Tokio runtime shuts down
        // before polling `CdpActorCmd::Shutdown`, preventing orphaned headless Chrome (`PPID=1`).
        let pid = self.browser_pid.swap(0, Ordering::SeqCst);
        if pid > 1 {
            kill_unix_process_group(pid);
        }
    }
}

impl WebBackend for CdpWebBackend {
    fn kind(&self) -> WebBackendKind {
        WebBackendKind::Cdp
    }

    fn navigate(&mut self, tab_id: &str, url: &str, incognito: bool) -> anyhow::Result<()> {
        if let Err(err) = validate_web_url(url) {
            let _ = self.event_tx.send(WebBackendEvent::LoadFailed {
                tab_id: tab_id.to_owned(),
                url: url.to_owned(),
                error: err.to_string(),
            });
            return Err(err.into());
        }

        if self.ws_endpoint_override.is_none() {
            let custom = self
                .profile
                .custom_browser_path
                .as_deref()
                .and_then(|p| p.to_str());
            if qioqio_tools::find_chromium_binary(custom).is_none() {
                let _ = self.event_tx.send(WebBackendEvent::MissingBrowser {
                    tab_id: tab_id.to_owned(),
                    guidance: qioqio_tools::chromium_install_guidance("en-US"),
                });
                return Ok(());
            }
        }

        self.send_cmd(CdpActorCmd::Navigate {
            tab_id: tab_id.to_owned(),
            url: url.to_owned(),
            incognito,
        })
    }

    fn go_back(&mut self, tab_id: &str) -> anyhow::Result<()> {
        if self.actor_tx.is_some() {
            self.send_cmd(CdpActorCmd::GoBack {
                tab_id: tab_id.to_owned(),
            })?;
        }
        Ok(())
    }

    fn go_forward(&mut self, tab_id: &str) -> anyhow::Result<()> {
        if self.actor_tx.is_some() {
            self.send_cmd(CdpActorCmd::GoForward {
                tab_id: tab_id.to_owned(),
            })?;
        }
        Ok(())
    }

    fn reload(&mut self, tab_id: &str) -> anyhow::Result<()> {
        if self.actor_tx.is_some() {
            self.send_cmd(CdpActorCmd::Reload {
                tab_id: tab_id.to_owned(),
            })?;
        }
        Ok(())
    }

    fn stop(&mut self, tab_id: &str) -> anyhow::Result<()> {
        if self.actor_tx.is_some() {
            self.send_cmd(CdpActorCmd::Stop {
                tab_id: tab_id.to_owned(),
            })?;
        }
        Ok(())
    }

    fn set_zoom(&mut self, tab_id: &str, zoom: f64) -> anyhow::Result<()> {
        if self.actor_tx.is_some() || zoom != 1.0 {
            self.send_cmd(CdpActorCmd::SetZoom {
                tab_id: tab_id.to_owned(),
                zoom,
            })?;
        }
        Ok(())
    }

    fn resize(
        &mut self,
        tab_id: &str,
        width: u32,
        height: u32,
        scale_factor: f32,
    ) -> anyhow::Result<()> {
        // Avoid spawning Chromium before the first Navigate if we only receive initial layout sizing.
        if self.actor_tx.is_none() && self.ws_endpoint_override.is_none() {
            let custom = self
                .profile
                .custom_browser_path
                .as_deref()
                .and_then(|p| p.to_str());
            if qioqio_tools::find_chromium_binary(custom).is_none() {
                return Ok(());
            }
        }
        self.send_cmd(CdpActorCmd::Resize {
            tab_id: tab_id.to_owned(),
            width: width.max(120),
            height: height.max(120),
            scale_factor: if scale_factor.is_finite() && scale_factor > 0.25 {
                scale_factor
            } else {
                DEFAULT_SCALE
            },
        })
    }

    fn send_input(&mut self, tab_id: &str, event: WebInputEvent) -> anyhow::Result<()> {
        if self.actor_tx.is_some() {
            self.send_cmd(CdpActorCmd::SendInput {
                tab_id: tab_id.to_owned(),
                event,
            })?;
        }
        Ok(())
    }

    fn capture_snapshot_png(&mut self, tab_id: &str) -> anyhow::Result<Option<Vec<u8>>> {
        if self.actor_tx.is_some() {
            let _ = self.send_cmd(CdpActorCmd::CaptureScreenshot {
                tab_id: tab_id.to_owned(),
            });
        }
        let guard = self
            .latest_snapshots
            .lock()
            .map_err(|_| anyhow::anyhow!("snapshot mutex poisoned"))?;
        Ok(guard.get(tab_id).cloned())
    }

    fn close_tab(&mut self, tab_id: &str) {
        if let Ok(mut guard) = self.latest_snapshots.lock() {
            guard.remove(tab_id);
        }
        if let Some(tx) = &self.actor_tx {
            let _ = tx.send(CdpActorCmd::CloseTab {
                tab_id: tab_id.to_owned(),
            });
        }
    }

    fn clear_browsing_data(&mut self) -> anyhow::Result<()> {
        if let Ok(mut guard) = self.latest_snapshots.lock() {
            guard.clear();
        }
        if let Some(tx) = &self.actor_tx {
            let _ = tx.send(CdpActorCmd::ClearBrowsingData);
        } else if self.profile.profile_dir.exists() {
            let _ = std::fs::remove_dir_all(&self.profile.profile_dir);
        }
        Ok(())
    }
}

enum CdpActorCmd {
    Navigate {
        tab_id: String,
        url: String,
        incognito: bool,
    },
    GoBack {
        tab_id: String,
    },
    GoForward {
        tab_id: String,
    },
    Reload {
        tab_id: String,
    },
    Stop {
        tab_id: String,
    },
    SetZoom {
        tab_id: String,
        zoom: f64,
    },
    Resize {
        tab_id: String,
        width: u32,
        height: u32,
        scale_factor: f32,
    },
    SendInput {
        tab_id: String,
        event: WebInputEvent,
    },
    CaptureScreenshot {
        tab_id: String,
    },
    CloseTab {
        tab_id: String,
    },
    ClearBrowsingData,
    Shutdown,
}

enum PendingRpcKind {
    CreateBrowserContext { tab_id: String },
    CreateTarget { tab_id: String },
    AttachToTarget { tab_id: String },
    Navigate { tab_id: String, url: String },
    NavHistoryUpdate { tab_id: String },
    NavHistoryGoBack { tab_id: String },
    NavHistoryGoForward { tab_id: String },
    CaptureScreenshot { tab_id: String },
}

struct DecodedFrameMsg {
    tab_id: String,
    frame: DecodedWebFrame,
    png_bytes: Option<Vec<u8>>,
}

struct CdpTabSession {
    tab_id: String,
    target_id: Option<String>,
    session_id: Option<String>,
    browser_context_id: Option<String>,
    top_frame_id: Option<String>,
    incognito: bool,
    width: u32,
    height: u32,
    scale_factor: f32,
    zoom: f64,
    pending_url: Option<String>,
    current_url: String,
    current_title: String,
    can_go_back: bool,
    can_go_forward: bool,
    has_navigated: bool,
    internal_blank_nav: bool,
    last_png_snapshot_at: Option<Instant>,
    last_screenshot_rpc_at: Option<Instant>,
}

impl CdpTabSession {
    fn new(tab_id: String, incognito: bool) -> Self {
        Self {
            tab_id,
            target_id: None,
            session_id: None,
            browser_context_id: None,
            top_frame_id: None,
            incognito,
            width: DEFAULT_WIDTH,
            height: DEFAULT_HEIGHT,
            scale_factor: DEFAULT_SCALE,
            zoom: 1.0,
            pending_url: None,
            current_url: String::new(),
            current_title: String::new(),
            can_go_back: false,
            can_go_forward: false,
            has_navigated: false,
            internal_blank_nav: false,
            last_png_snapshot_at: None,
            last_screenshot_rpc_at: None,
        }
    }
}

struct ManagedBrowser {
    child: Option<Child>,
    browser_pid: Arc<AtomicU32>,
    _temp_profile_dir: Option<OwnedTempDir>,
    user_data_dir: Option<PathBuf>,
    user_data_dir_is_temp: bool,
    ws_out_tx: mpsc::UnboundedSender<String>,
    writer_task: JoinHandle<()>,
    reader_task: JoinHandle<()>,
    stderr_task: Option<JoinHandle<()>>,
    next_rpc_id: u64,
    pending_rpcs: HashMap<u64, PendingRpcKind>,
}

impl ManagedBrowser {
    fn send_rpc(
        &mut self,
        method: &str,
        params: Value,
        session_id: Option<&str>,
        kind: Option<PendingRpcKind>,
    ) -> anyhow::Result<u64> {
        let id = self.next_rpc_id;
        self.next_rpc_id = self.next_rpc_id.saturating_add(1);
        let cmd = CdpCommand::new(id, method, params, session_id.map(str::to_owned));
        let json = cmd.to_json_string()?;
        if let Some(k) = kind {
            self.pending_rpcs.insert(id, k);
        }
        self.ws_out_tx
            .send(json)
            .map_err(|_| anyhow::anyhow!("CDP WebSocket writer closed"))?;
        Ok(id)
    }

    async fn shutdown_gracefully(mut self) {
        let (m, p) = browser_close();
        let _ = self.send_rpc(m, p, None, None);
        if let Some(child) = self.child.as_mut() {
            let _ = tokio::time::timeout(Duration::from_millis(200), child.wait()).await;
        }
        self.abort_and_kill();
    }

    fn abort_and_kill(&mut self) {
        self.writer_task.abort();
        self.reader_task.abort();
        if let Some(t) = self.stderr_task.take() {
            t.abort();
        }
        let pid = self
            .child
            .as_ref()
            .and_then(Child::id)
            .unwrap_or_else(|| self.browser_pid.load(Ordering::SeqCst));
        self.browser_pid.store(0, Ordering::SeqCst);
        if pid > 1 {
            kill_unix_process_group(pid);
        }
        if let Some(child) = self.child.as_mut() {
            let _ = child.start_kill();
        }
        if let Some(dir) = self.user_data_dir.as_ref() {
            let _ = std::fs::remove_file(dir.join("DevToolsActivePort"));
            let _ = std::fs::remove_file(dir.join(CHROMIUM_PID_FILE));
        }
    }
}

impl Drop for ManagedBrowser {
    fn drop(&mut self) {
        self.abort_and_kill();
    }
}

struct CdpActor {
    profile: WebProfileConfig,
    ws_endpoint_override: Option<String>,
    event_tx: mpsc::UnboundedSender<WebBackendEvent>,
    latest_snapshots: Arc<Mutex<HashMap<String, Vec<u8>>>>,
    shutdown_flag: Arc<AtomicBool>,
    browser_pid: Arc<AtomicU32>,
    browser: Option<ManagedBrowser>,
    tabs: HashMap<String, CdpTabSession>,
    session_to_tab: HashMap<String, String>,
    target_to_tab: HashMap<String, String>,
    recent_window_opens: Vec<(String, String, Instant)>,
    console_seq: u64,
    ws_in_tx: mpsc::UnboundedSender<String>,
    ws_in_rx: Option<mpsc::UnboundedReceiver<String>>,
    decoded_tx: mpsc::UnboundedSender<DecodedFrameMsg>,
    decoded_rx: Option<mpsc::UnboundedReceiver<DecodedFrameMsg>>,
}

impl CdpActor {
    fn new(
        profile: WebProfileConfig,
        ws_endpoint_override: Option<String>,
        event_tx: mpsc::UnboundedSender<WebBackendEvent>,
        latest_snapshots: Arc<Mutex<HashMap<String, Vec<u8>>>>,
        shutdown_flag: Arc<AtomicBool>,
        browser_pid: Arc<AtomicU32>,
    ) -> Self {
        let (ws_in_tx, ws_in_rx) = mpsc::unbounded_channel();
        let (decoded_tx, decoded_rx) = mpsc::unbounded_channel();
        Self {
            profile,
            ws_endpoint_override,
            event_tx,
            latest_snapshots,
            shutdown_flag,
            browser_pid,
            browser: None,
            tabs: HashMap::new(),
            session_to_tab: HashMap::new(),
            target_to_tab: HashMap::new(),
            recent_window_opens: Vec::new(),
            console_seq: 1,
            ws_in_tx,
            ws_in_rx: Some(ws_in_rx),
            decoded_tx,
            decoded_rx: Some(decoded_rx),
        }
    }

    async fn run(mut self, mut cmd_rx: mpsc::UnboundedReceiver<CdpActorCmd>) {
        let mut ws_in_rx = self.ws_in_rx.take().expect("ws_in_rx");
        let mut decoded_rx = self.decoded_rx.take().expect("decoded_rx");

        loop {
            if self.shutdown_flag.load(Ordering::SeqCst) {
                break;
            }
            tokio::select! {
                maybe_cmd = cmd_rx.recv() => {
                    let Some(cmd) = maybe_cmd else { break; };
                    if matches!(cmd, CdpActorCmd::Shutdown) {
                        break;
                    }
                    self.handle_command(cmd).await;
                }
                maybe_raw = ws_in_rx.recv() => {
                    if let Some(raw) = maybe_raw {
                        self.handle_ws_message(&raw).await;
                    }
                }
                maybe_frame = decoded_rx.recv() => {
                    if let Some(msg) = maybe_frame {
                        self.handle_decoded_frame(msg);
                    }
                }
            }
        }

        if let Some(browser) = self.browser.take() {
            browser.shutdown_gracefully().await;
        }
    }

    async fn ensure_browser(&mut self, incognito: bool) -> anyhow::Result<()> {
        if let Some(b) = self.browser.as_mut() {
            let child_exited = b
                .child
                .as_mut()
                .and_then(|c| c.try_wait().ok())
                .flatten()
                .is_some();
            if !child_exited && !(b.user_data_dir_is_temp && !incognito) {
                return Ok(());
            }
            let old = self.browser.take().expect("browser");
            old.shutdown_gracefully().await;
            self.session_to_tab.clear();
            self.target_to_tab.clear();
            for tab in self.tabs.values_mut() {
                tab.target_id = None;
                tab.session_id = None;
                tab.browser_context_id = None;
                tab.top_frame_id = None;
            }
        }

        let managed = if let Some(ws_url) = self.ws_endpoint_override.clone() {
            connect_ws_endpoint(
                ws_url,
                None,
                Arc::clone(&self.browser_pid),
                None,
                None,
                false,
                self.ws_in_tx.clone(),
            )
            .await?
        } else {
            let custom = self
                .profile
                .custom_browser_path
                .as_deref()
                .and_then(|p| p.to_str());
            let binary = qioqio_tools::find_chromium_binary(custom)
                .ok_or_else(|| anyhow::anyhow!("Chromium binary not found"))?;
            spawn_chromium_and_connect(
                &binary,
                &self.profile.profile_dir,
                incognito,
                Arc::clone(&self.browser_pid),
                self.ws_in_tx.clone(),
            )
            .await?
        };

        self.browser = Some(managed);
        if let Some(b) = self.browser.as_mut() {
            let (m, p) = target_set_discover_targets(true);
            let _ = b.send_rpc(m, p, None, None);
        }
        Ok(())
    }

    async fn handle_command(&mut self, cmd: CdpActorCmd) {
        match cmd {
            CdpActorCmd::Navigate {
                tab_id,
                url,
                incognito,
            } => {
                if let Err(err) = self.handle_navigate(&tab_id, &url, incognito).await {
                    let _ = self.event_tx.send(WebBackendEvent::LoadFailed {
                        tab_id,
                        url,
                        error: err.to_string(),
                    });
                }
            }
            CdpActorCmd::GoBack { tab_id } => {
                if let Some(sess) = self.tabs.get(&tab_id).and_then(|t| t.session_id.clone())
                    && let Some(b) = self.browser.as_mut()
                {
                    let (m, p) = page_get_navigation_history();
                    let _ = b.send_rpc(
                        m,
                        p,
                        Some(&sess),
                        Some(PendingRpcKind::NavHistoryGoBack { tab_id }),
                    );
                }
            }
            CdpActorCmd::GoForward { tab_id } => {
                if let Some(sess) = self.tabs.get(&tab_id).and_then(|t| t.session_id.clone())
                    && let Some(b) = self.browser.as_mut()
                {
                    let (m, p) = page_get_navigation_history();
                    let _ = b.send_rpc(
                        m,
                        p,
                        Some(&sess),
                        Some(PendingRpcKind::NavHistoryGoForward { tab_id }),
                    );
                }
            }
            CdpActorCmd::Reload { tab_id } => {
                if let Some(sess) = self.tabs.get(&tab_id).and_then(|t| t.session_id.clone())
                    && let Some(b) = self.browser.as_mut()
                {
                    let (m, p) = page_reload(false);
                    let _ = b.send_rpc(m, p, Some(&sess), None);
                    let _ = self.event_tx.send(WebBackendEvent::LoadingChanged {
                        tab_id,
                        is_loading: true,
                    });
                }
            }
            CdpActorCmd::Stop { tab_id } => {
                if let Some(sess) = self.tabs.get(&tab_id).and_then(|t| t.session_id.clone())
                    && let Some(b) = self.browser.as_mut()
                {
                    let (m, p) = page_stop_loading();
                    let _ = b.send_rpc(m, p, Some(&sess), None);
                    let _ = self.event_tx.send(WebBackendEvent::LoadingChanged {
                        tab_id,
                        is_loading: false,
                    });
                }
            }
            CdpActorCmd::SetZoom { tab_id, zoom } => {
                let clamped = zoom.clamp(0.25, 4.0);
                let tab = self
                    .tabs
                    .entry(tab_id.clone())
                    .or_insert_with(|| CdpTabSession::new(tab_id, self.profile.incognito));
                tab.zoom = clamped;
                if let Some(sess) = tab.session_id.clone()
                    && let Some(b) = self.browser.as_mut()
                {
                    let (m, p) = emulation_set_page_scale_factor(clamped);
                    let _ = b.send_rpc(m, p, Some(&sess), None);
                }
            }
            CdpActorCmd::Resize {
                tab_id,
                width,
                height,
                scale_factor,
            } => {
                let tab = self
                    .tabs
                    .entry(tab_id.clone())
                    .or_insert_with(|| CdpTabSession::new(tab_id, self.profile.incognito));
                if tab.width == width
                    && tab.height == height
                    && (tab.scale_factor - scale_factor).abs() < f32::EPSILON
                {
                    return;
                }
                tab.width = width;
                tab.height = height;
                tab.scale_factor = scale_factor;
                if let Some(sess) = tab.session_id.clone()
                    && let Some(b) = self.browser.as_mut()
                {
                    let (m, p) = emulation_set_device_metrics_override(width, height, scale_factor);
                    let _ = b.send_rpc(m, p, Some(&sess), None);
                    let (ms, ps) = page_stop_screencast();
                    let _ = b.send_rpc(ms, ps, Some(&sess), None);
                    let (mr, pr) = page_start_screencast(
                        "jpeg",
                        SCREENCAST_JPEG_QUALITY,
                        width,
                        height,
                        1,
                    );
                    let _ = b.send_rpc(mr, pr, Some(&sess), None);
                }
            }
            CdpActorCmd::SendInput { tab_id, event } => {
                if let Some(sess) = self.tabs.get(&tab_id).and_then(|t| t.session_id.clone())
                    && let Some(b) = self.browser.as_mut()
                {
                    let (m, p) = web_input_to_cdp_command(&event);
                    let _ = b.send_rpc(m, p, Some(&sess), None);
                }
            }
            CdpActorCmd::CaptureScreenshot { tab_id } => {
                if let Some(sess) = self.tabs.get(&tab_id).and_then(|t| t.session_id.clone())
                    && let Some(b) = self.browser.as_mut()
                {
                    let (m, p) = page_capture_screenshot_png();
                    let _ = b.send_rpc(
                        m,
                        p,
                        Some(&sess),
                        Some(PendingRpcKind::CaptureScreenshot { tab_id }),
                    );
                }
            }
            CdpActorCmd::CloseTab { tab_id } => {
                self.close_tab_internal(&tab_id);
            }
            CdpActorCmd::ClearBrowsingData => {
                self.clear_browsing_data_internal().await;
            }
            CdpActorCmd::Shutdown => {}
        }
    }

    async fn handle_navigate(
        &mut self,
        tab_id: &str,
        url: &str,
        incognito: bool,
    ) -> anyhow::Result<()> {
        validate_web_url(url)?;
        self.ensure_browser(incognito).await?;

        let needs_recreate = self
            .tabs
            .get(tab_id)
            .is_some_and(|t| t.incognito != incognito || t.session_id.is_none());

        if let Some(existing) = self.tabs.get(tab_id)
            && !needs_recreate
            && let Some(sess) = existing.session_id.clone()
        {
            let width = existing.width;
            let height = existing.height;
            let scale = existing.scale_factor;
            if let Some(b) = self.browser.as_mut() {
                let (mm, pm) = emulation_set_device_metrics_override(width, height, scale);
                let _ = b.send_rpc(mm, pm, Some(&sess), None);
                let (mn, pn) = page_navigate(url);
                b.send_rpc(
                    mn,
                    pn,
                    Some(&sess),
                    Some(PendingRpcKind::Navigate {
                        tab_id: tab_id.to_owned(),
                        url: url.to_owned(),
                    }),
                )?;
                let _ = self.event_tx.send(WebBackendEvent::LoadingChanged {
                    tab_id: tab_id.to_owned(),
                    is_loading: true,
                });
            }
            return Ok(());
        }

        // Preserve any pre-recorded viewport size/zoom when recreating target
        let (prev_w, prev_h, prev_scale, prev_zoom) = self
            .tabs
            .get(tab_id)
            .map(|t| (t.width, t.height, t.scale_factor, t.zoom))
            .unwrap_or((DEFAULT_WIDTH, DEFAULT_HEIGHT, DEFAULT_SCALE, 1.0));
        self.close_tab_internal(tab_id);

        let mut tab = CdpTabSession::new(tab_id.to_owned(), incognito);
        tab.width = prev_w;
        tab.height = prev_h;
        tab.scale_factor = prev_scale;
        tab.zoom = prev_zoom;
        tab.pending_url = Some(url.to_owned());
        self.tabs.insert(tab_id.to_owned(), tab);

        let Some(b) = self.browser.as_mut() else {
            anyhow::bail!("CDP browser not connected");
        };
        if incognito {
            let (m, p) = target_create_browser_context(true);
            b.send_rpc(
                m,
                p,
                None,
                Some(PendingRpcKind::CreateBrowserContext {
                    tab_id: tab_id.to_owned(),
                }),
            )?;
        } else {
            let (m, p) = target_create_target("about:blank", None);
            b.send_rpc(
                m,
                p,
                None,
                Some(PendingRpcKind::CreateTarget {
                    tab_id: tab_id.to_owned(),
                }),
            )?;
        }
        Ok(())
    }

    fn close_tab_internal(&mut self, tab_id: &str) {
        let Some(removed) = self.tabs.remove(tab_id) else {
            return;
        };
        if let Some(sess) = &removed.session_id {
            self.session_to_tab.remove(sess);
        }
        if let Some(target) = &removed.target_id {
            self.target_to_tab.remove(target);
        }
        if let Some(b) = self.browser.as_mut() {
            if let Some(target_id) = removed.target_id {
                let (m, p) = target_close_target(&target_id);
                let _ = b.send_rpc(m, p, None, None);
            }
            if let Some(ctx_id) = removed.browser_context_id {
                let (m, p) = target_dispose_browser_context(&ctx_id);
                let _ = b.send_rpc(m, p, None, None);
            }
        }
    }

    async fn clear_browsing_data_internal(&mut self) {
        if let Some(b) = self.browser.as_mut() {
            let sessions: Vec<String> = self
                .tabs
                .values()
                .filter(|t| !t.incognito)
                .filter_map(|t| t.session_id.clone())
                .collect();
            for sess in sessions {
                let (mc, pc) = network_clear_browser_cookies();
                let _ = b.send_rpc(mc, pc, Some(&sess), None);
                let (mk, pk) = network_clear_browser_cache();
                let _ = b.send_rpc(mk, pk, Some(&sess), None);
                let (ms, ps) = storage_clear_data_for_origin("*");
                let _ = b.send_rpc(ms, ps, Some(&sess), None);
            }
        }
        let non_incog: Vec<String> = self
            .tabs
            .values()
            .filter(|t| !t.incognito)
            .map(|t| t.tab_id.clone())
            .collect();
        for id in non_incog {
            self.close_tab_internal(&id);
        }

        let using_persistent_profile_dir = self
            .browser
            .as_ref()
            .is_some_and(|b| !b.user_data_dir_is_temp && b.user_data_dir.is_some());

        let mut incognito_to_reopen: Vec<(String, String)> = Vec::new();
        if (self.tabs.is_empty() || using_persistent_profile_dir)
            && let Some(b) = self.browser.take()
        {
            if !self.tabs.is_empty() {
                for (tab_id, tab) in &mut self.tabs {
                    tab.target_id = None;
                    tab.session_id = None;
                    tab.browser_context_id = None;
                    tab.top_frame_id = None;
                    let url = tab
                        .pending_url
                        .clone()
                        .filter(|u| !u.is_empty())
                        .or_else(|| (!tab.current_url.is_empty()).then(|| tab.current_url.clone()));
                    if let Some(u) = url
                        && validate_web_url(&u).is_ok()
                    {
                        incognito_to_reopen.push((tab_id.clone(), u));
                    }
                }
            }
            b.shutdown_gracefully().await;
            self.session_to_tab.clear();
            self.target_to_tab.clear();
        }

        if self.profile.profile_dir.exists() {
            let _ = std::fs::remove_dir_all(&self.profile.profile_dir);
        }

        for (tab_id, url) in incognito_to_reopen {
            let _ = self.handle_navigate(&tab_id, &url, true).await;
        }
    }

    async fn handle_ws_message(&mut self, raw: &str) {
        let Ok(incoming) = parse_cdp_incoming(raw) else {
            return;
        };
        match incoming {
            CdpIncoming::Response { id, result, error } => {
                self.handle_rpc_response(id, result, error);
            }
            CdpIncoming::Event {
                method,
                params,
                session_id,
            } => {
                self.handle_cdp_event(&method, &params, session_id.as_deref());
            }
        }
    }

    fn handle_rpc_response(
        &mut self,
        id: u64,
        result: Option<Value>,
        error: Option<super::cdp_protocol::CdpRpcError>,
    ) {
        let Some(kind) = self
            .browser
            .as_mut()
            .and_then(|b| b.pending_rpcs.remove(&id))
        else {
            return;
        };

        match kind {
            PendingRpcKind::CreateBrowserContext { tab_id } => {
                let ctx_id = result
                    .as_ref()
                    .and_then(|r| r.get("browserContextId"))
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                let Some(ctx_id) = ctx_id else {
                    let msg = error.map_or_else(
                        || "Target.createBrowserContext missing browserContextId".to_owned(),
                        |e| e.message,
                    );
                    self.emit_tab_load_failed(&tab_id, msg);
                    return;
                };
                if let Some(tab) = self.tabs.get_mut(&tab_id) {
                    tab.browser_context_id = Some(ctx_id.clone());
                }
                if let Some(b) = self.browser.as_mut() {
                    let (m, p) = target_create_target("about:blank", Some(&ctx_id));
                    let _ = b.send_rpc(
                        m,
                        p,
                        None,
                        Some(PendingRpcKind::CreateTarget { tab_id }),
                    );
                }
            }
            PendingRpcKind::CreateTarget { tab_id } => {
                let target_id = result
                    .as_ref()
                    .and_then(|r| r.get("targetId"))
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                let Some(target_id) = target_id else {
                    let msg = error.map_or_else(
                        || "Target.createTarget missing targetId".to_owned(),
                        |e| e.message,
                    );
                    self.emit_tab_load_failed(&tab_id, msg);
                    return;
                };
                if let Some(tab) = self.tabs.get_mut(&tab_id) {
                    tab.target_id = Some(target_id.clone());
                }
                self.target_to_tab.insert(target_id.clone(), tab_id.clone());
                if let Some(b) = self.browser.as_mut() {
                    let (m, p) = target_attach_to_target(&target_id, true);
                    let _ = b.send_rpc(
                        m,
                        p,
                        None,
                        Some(PendingRpcKind::AttachToTarget { tab_id }),
                    );
                }
            }
            PendingRpcKind::AttachToTarget { tab_id } => {
                let session_id = result
                    .as_ref()
                    .and_then(|r| r.get("sessionId"))
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                let Some(session_id) = session_id else {
                    let msg = error.map_or_else(
                        || "Target.attachToTarget missing sessionId".to_owned(),
                        |e| e.message,
                    );
                    self.emit_tab_load_failed(&tab_id, msg);
                    return;
                };
                self.session_to_tab
                    .insert(session_id.clone(), tab_id.clone());
                let (w, h, scale, zoom, pending_url) = {
                    let Some(tab) = self.tabs.get_mut(&tab_id) else {
                        return;
                    };
                    tab.session_id = Some(session_id.clone());
                    (
                        tab.width,
                        tab.height,
                        tab.scale_factor,
                        tab.zoom,
                        tab.pending_url.take(),
                    )
                };
                if let Some(b) = self.browser.as_mut() {
                    let (mp, pp) = page_enable();
                    let _ = b.send_rpc(mp, pp, Some(&session_id), None);
                    let (mr, pr) = runtime_enable();
                    let _ = b.send_rpc(mr, pr, Some(&session_id), None);
                    let (ml, pl) = log_enable();
                    let _ = b.send_rpc(ml, pl, Some(&session_id), None);
                    let (me, pe) = emulation_set_device_metrics_override(w, h, scale);
                    let _ = b.send_rpc(me, pe, Some(&session_id), None);
                    if (zoom - 1.0).abs() > f64::EPSILON {
                        let (mz, pz) = emulation_set_page_scale_factor(zoom);
                        let _ = b.send_rpc(mz, pz, Some(&session_id), None);
                    }
                    let (ms, ps) =
                        page_start_screencast("jpeg", SCREENCAST_JPEG_QUALITY, w, h, 1);
                    let _ = b.send_rpc(ms, ps, Some(&session_id), None);
                    if let Some(url) = pending_url {
                        let (mn, pn) = page_navigate(&url);
                        let _ = b.send_rpc(
                            mn,
                            pn,
                            Some(&session_id),
                            Some(PendingRpcKind::Navigate {
                                tab_id: tab_id.clone(),
                                url,
                            }),
                        );
                        let _ = self.event_tx.send(WebBackendEvent::LoadingChanged {
                            tab_id,
                            is_loading: true,
                        });
                    }
                }
            }
            PendingRpcKind::Navigate { tab_id, url } => {
                let err_msg = error.map(|e| e.message).or_else(|| {
                    result
                        .as_ref()
                        .and_then(|r| r.get("errorText"))
                        .and_then(Value::as_str)
                        .filter(|s| !s.trim().is_empty())
                        .map(str::to_owned)
                });
                if let Some(msg) = err_msg {
                    let _ = self.event_tx.send(WebBackendEvent::LoadFailed {
                        tab_id,
                        url,
                        error: msg,
                    });
                }
            }
            PendingRpcKind::NavHistoryUpdate { tab_id } => {
                let Some(val) = result else { return };
                let Some(hist) = parse_navigation_history(&val) else {
                    return;
                };
                let can_back = hist.can_go_back();
                let can_fwd = hist.can_go_forward();
                let entry_url = hist
                    .current_entry()
                    .map(|e| e.url.clone())
                    .unwrap_or_default();
                let entry_title = hist
                    .current_entry()
                    .map(|e| e.title.clone())
                    .unwrap_or_default();
                if entry_url == "about:blank" || validate_web_url(&entry_url).is_err() {
                    return;
                }
                if let Some(tab) = self.tabs.get_mut(&tab_id) {
                    let changed = tab.current_url != entry_url
                        || (!entry_title.is_empty() && tab.current_title != entry_title)
                        || tab.can_go_back != can_back
                        || tab.can_go_forward != can_fwd;
                    tab.current_url = entry_url.clone();
                    if !entry_title.is_empty() {
                        tab.current_title = entry_title.clone();
                    }
                    tab.can_go_back = can_back;
                    tab.can_go_forward = can_fwd;
                    if changed {
                        let _ = self.event_tx.send(WebBackendEvent::Navigated {
                            tab_id,
                            url: entry_url,
                            title: tab.current_title.clone(),
                            can_go_back: can_back,
                            can_go_forward: can_fwd,
                        });
                    }
                }
            }
            PendingRpcKind::NavHistoryGoBack { tab_id } => {
                if let Some(val) = result
                    && let Some(hist) = parse_navigation_history(&val)
                    && let Some(entry_id) = hist.back_entry_id()
                    && let Some(sess) = self.tabs.get(&tab_id).and_then(|t| t.session_id.clone())
                    && let Some(b) = self.browser.as_mut()
                {
                    let (m, p) = page_navigate_to_history_entry(entry_id);
                    let _ = b.send_rpc(m, p, Some(&sess), None);
                }
            }
            PendingRpcKind::NavHistoryGoForward { tab_id } => {
                if let Some(val) = result
                    && let Some(hist) = parse_navigation_history(&val)
                    && let Some(entry_id) = hist.forward_entry_id()
                    && let Some(sess) = self.tabs.get(&tab_id).and_then(|t| t.session_id.clone())
                    && let Some(b) = self.browser.as_mut()
                {
                    let (m, p) = page_navigate_to_history_entry(entry_id);
                    let _ = b.send_rpc(m, p, Some(&sess), None);
                }
            }
            PendingRpcKind::CaptureScreenshot { tab_id } => {
                let Some(b64) = result
                    .as_ref()
                    .and_then(|r| r.get("data"))
                    .and_then(Value::as_str)
                else {
                    return;
                };
                if let Ok(png_bytes) = base64::engine::general_purpose::STANDARD.decode(b64)
                    && !png_bytes.is_empty()
                    && let Ok(mut guard) = self.latest_snapshots.lock()
                {
                    guard.insert(tab_id, png_bytes);
                }
            }
        }
    }

    fn emit_tab_load_failed(&self, tab_id: &str, error: String) {
        let url = self
            .tabs
            .get(tab_id)
            .and_then(|t| t.pending_url.as_ref().or(Some(&t.current_url)))
            .cloned()
            .unwrap_or_default();
        let _ = self.event_tx.send(WebBackendEvent::LoadFailed {
            tab_id: tab_id.to_owned(),
            url,
            error,
        });
    }

    fn handle_cdp_event(&mut self, method: &str, params: &Value, session_id: Option<&str>) {
        let seq = self.console_seq;
        self.console_seq = self.console_seq.saturating_add(1);
        let Some(parsed) = parse_cdp_event(method, params, seq) else {
            return;
        };

        // Browser-level Target events (no session_id required)
        match &parsed {
            CdpParsedEvent::TargetCreated {
                target_id,
                target_type,
                url,
                opener_id,
            } => {
                if target_type == "page"
                    && let Some(opener_target_id) = opener_id.as_deref()
                    && let Some(opener_tab_id) = self.target_to_tab.get(opener_target_id).cloned()
                {
                    // Close unmanaged Chromium popup target; QioQio opens a managed DockItem::Web tab.
                    if let Some(b) = self.browser.as_mut() {
                        let (m, p) = target_close_target(target_id);
                        let _ = b.send_rpc(m, p, None, None);
                    }
                    if validate_web_url(url).is_ok() {
                        self.emit_open_new_tab_dedup(opener_tab_id, url.clone());
                    }
                }
                return;
            }
            CdpParsedEvent::TargetDestroyed { target_id } => {
                self.target_to_tab.remove(target_id);
                return;
            }
            _ => {}
        }

        let Some(sess_id) = session_id else {
            return;
        };
        let Some(tab_id) = self.session_to_tab.get(sess_id).cloned() else {
            return;
        };

        match parsed {
            CdpParsedEvent::ScreencastFrame {
                data_base64,
                ack_session_id,
                ..
            } => {
                if let Some(b) = self.browser.as_mut() {
                    let (m, p) = page_screencast_frame_ack(ack_session_id);
                    let _ = b.send_rpc(m, p, Some(sess_id), None);
                }
                let include_png = self.tabs.get_mut(&tab_id).is_some_and(|tab| {
                    let due = tab
                        .last_png_snapshot_at
                        .is_none_or(|t| t.elapsed() >= PNG_SNAPSHOT_INTERVAL);
                    if due {
                        tab.last_png_snapshot_at = Some(Instant::now());
                    }
                    due
                });
                let decoded_tx = self.decoded_tx.clone();
                let tab_id_owned = tab_id.clone();
                tokio::task::spawn_blocking(move || {
                    let Ok(raw) = base64::engine::general_purpose::STANDARD.decode(&data_base64)
                    else {
                        return;
                    };
                    if let Ok((frame, png_bytes)) =
                        decode_image_bytes_to_bgra_and_png(&raw, include_png)
                    {
                        let _ = decoded_tx.send(DecodedFrameMsg {
                            tab_id: tab_id_owned,
                            frame,
                            png_bytes,
                        });
                    }
                });
            }
            CdpParsedEvent::FrameNavigated {
                frame_id,
                parent_id,
                url,
            } => {
                if parent_id.is_some() {
                    return;
                }
                let Some(tab) = self.tabs.get_mut(&tab_id) else {
                    return;
                };
                if url == "about:blank" && tab.internal_blank_nav {
                    tab.internal_blank_nav = false;
                    return;
                }
                if url == "about:blank" && !tab.has_navigated {
                    tab.top_frame_id = Some(frame_id);
                    return;
                }
                if url.starts_with("chrome-error://") || url.starts_with("about:neterror") {
                    let target_url = if tab.current_url.is_empty() {
                        url.clone()
                    } else {
                        tab.current_url.clone()
                    };
                    let _ = self.event_tx.send(WebBackendEvent::LoadFailed {
                        tab_id,
                        url: target_url,
                        error: format!("Navigation failed ({url})"),
                    });
                    return;
                }
                if validate_web_url(&url).is_err() {
                    tab.internal_blank_nav = true;
                    let can_back = tab.can_go_back;
                    let can_fwd = tab.can_go_forward;
                    if let Some(b) = self.browser.as_mut() {
                        let (ms, ps) = page_stop_loading();
                        let _ = b.send_rpc(ms, ps, Some(sess_id), None);
                        let (mn, pn) = page_navigate("about:blank");
                        let _ = b.send_rpc(mn, pn, Some(sess_id), None);
                    }
                    let _ = self.event_tx.send(WebBackendEvent::Navigated {
                        tab_id,
                        url,
                        title: String::new(),
                        can_go_back: can_back,
                        can_go_forward: can_fwd,
                    });
                    return;
                }
                tab.has_navigated = true;
                tab.top_frame_id = Some(frame_id);
                tab.current_url = url.clone();
                let title = tab.current_title.clone();
                let can_back = tab.can_go_back;
                let can_fwd = tab.can_go_forward;
                let _ = self.event_tx.send(WebBackendEvent::Navigated {
                    tab_id: tab_id.clone(),
                    url,
                    title,
                    can_go_back: can_back,
                    can_go_forward: can_fwd,
                });
                if let Some(b) = self.browser.as_mut() {
                    let (m, p) = page_get_navigation_history();
                    let _ = b.send_rpc(
                        m,
                        p,
                        Some(sess_id),
                        Some(PendingRpcKind::NavHistoryUpdate { tab_id }),
                    );
                }
            }
            CdpParsedEvent::NavigatedWithinDocument { frame_id, url } => {
                let Some(tab) = self.tabs.get_mut(&tab_id) else {
                    return;
                };
                if tab.top_frame_id.as_deref() == Some(frame_id.as_str())
                    && validate_web_url(&url).is_ok()
                {
                    tab.current_url = url.clone();
                    let _ = self.event_tx.send(WebBackendEvent::Navigated {
                        tab_id: tab_id.clone(),
                        url,
                        title: tab.current_title.clone(),
                        can_go_back: tab.can_go_back,
                        can_go_forward: tab.can_go_forward,
                    });
                    if let Some(b) = self.browser.as_mut() {
                        let (m, p) = page_get_navigation_history();
                        let _ = b.send_rpc(
                            m,
                            p,
                            Some(sess_id),
                            Some(PendingRpcKind::NavHistoryUpdate { tab_id }),
                        );
                    }
                }
            }
            CdpParsedEvent::FrameStartedLoading { frame_id } => {
                if self
                    .tabs
                    .get(&tab_id)
                    .is_some_and(|t| t.top_frame_id.as_deref() == Some(frame_id.as_str()))
                {
                    let _ = self.event_tx.send(WebBackendEvent::LoadingChanged {
                        tab_id,
                        is_loading: true,
                    });
                }
            }
            CdpParsedEvent::FrameStoppedLoading { frame_id } => {
                if self
                    .tabs
                    .get(&tab_id)
                    .is_some_and(|t| t.top_frame_id.as_deref() == Some(frame_id.as_str()))
                {
                    let _ = self.event_tx.send(WebBackendEvent::LoadingChanged {
                        tab_id,
                        is_loading: false,
                    });
                }
            }
            CdpParsedEvent::LoadEventFired { .. } => {
                let _ = self.event_tx.send(WebBackendEvent::LoadingChanged {
                    tab_id: tab_id.clone(),
                    is_loading: false,
                });
                let request_shot = self.tabs.get_mut(&tab_id).is_some_and(|tab| {
                    let due = tab
                        .last_screenshot_rpc_at
                        .is_none_or(|t| t.elapsed() >= SCREENSHOT_RPC_COOLDOWN);
                    if due {
                        tab.last_screenshot_rpc_at = Some(Instant::now());
                    }
                    due
                });
                if let Some(b) = self.browser.as_mut() {
                    let (mh, ph) = page_get_navigation_history();
                    let _ = b.send_rpc(
                        mh,
                        ph,
                        Some(sess_id),
                        Some(PendingRpcKind::NavHistoryUpdate {
                            tab_id: tab_id.clone(),
                        }),
                    );
                    if request_shot {
                        let (ms, ps) = page_capture_screenshot_png();
                        let _ = b.send_rpc(
                            ms,
                            ps,
                            Some(sess_id),
                            Some(PendingRpcKind::CaptureScreenshot { tab_id }),
                        );
                    }
                }
            }
            CdpParsedEvent::WindowOpen { url, .. } => {
                if validate_web_url(&url).is_ok() {
                    self.emit_open_new_tab_dedup(tab_id, url);
                }
            }
            CdpParsedEvent::FrameRequestedNavigation { frame_id, url, .. } => {
                let Some(tab) = self.tabs.get(&tab_id) else {
                    return;
                };
                let is_top = tab.top_frame_id.is_none()
                    || tab.top_frame_id.as_deref() == Some(frame_id.as_str());
                if is_top && url != "about:blank" && validate_web_url(&url).is_err() {
                    let can_back = tab.can_go_back;
                    let can_fwd = tab.can_go_forward;
                    if let Some(b) = self.browser.as_mut() {
                        let (m, p) = page_stop_loading();
                        let _ = b.send_rpc(m, p, Some(sess_id), None);
                    }
                    let _ = self.event_tx.send(WebBackendEvent::Navigated {
                        tab_id,
                        url,
                        title: String::new(),
                        can_go_back: can_back,
                        can_go_forward: can_fwd,
                    });
                }
            }
            CdpParsedEvent::ConsoleApiCalled(entry)
            | CdpParsedEvent::ExceptionThrown(entry)
            | CdpParsedEvent::LogEntryAdded(entry) => {
                let _ = self
                    .event_tx
                    .send(WebBackendEvent::ConsoleEvent { tab_id, entry });
            }
            CdpParsedEvent::TargetCreated { .. } | CdpParsedEvent::TargetDestroyed { .. } => {}
        }
    }

    fn emit_open_new_tab_dedup(&mut self, opener_tab_id: String, url: String) {
        let now = Instant::now();
        self.recent_window_opens
            .retain(|(_, _, ts)| now.duration_since(*ts) < Duration::from_secs(2));
        if self
            .recent_window_opens
            .iter()
            .any(|(op, u, _)| op == &opener_tab_id && u == &url)
        {
            return;
        }
        self.recent_window_opens
            .push((opener_tab_id.clone(), url.clone(), now));
        let _ = self.event_tx.send(WebBackendEvent::OpenNewTab {
            opener_tab_id,
            url,
        });
    }

    fn handle_decoded_frame(&self, msg: DecodedFrameMsg) {
        if !self.tabs.contains_key(&msg.tab_id) {
            return;
        }
        if let Some(png) = &msg.png_bytes
            && let Ok(mut guard) = self.latest_snapshots.lock()
        {
            guard.insert(msg.tab_id.clone(), png.clone());
        }
        let _ = self.event_tx.send(WebBackendEvent::FrameReady {
            tab_id: msg.tab_id,
            frame: msg.frame,
            png_bytes: msg.png_bytes,
        });
    }
}

async fn spawn_chromium_and_connect(
    binary: &Path,
    profile_dir: &Path,
    incognito_only: bool,
    browser_pid: Arc<AtomicU32>,
    ws_in_tx: mpsc::UnboundedSender<String>,
) -> anyhow::Result<ManagedBrowser> {
    let prefer_no_sandbox = std::env::var("QIOQIO_CDP_NO_SANDBOX")
        .map(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true"))
        .unwrap_or(false);

    match spawn_chromium_once(
        binary,
        profile_dir,
        incognito_only,
        prefer_no_sandbox,
        Arc::clone(&browser_pid),
        ws_in_tx.clone(),
    )
    .await
    {
        Ok(browser) => Ok(browser),
        Err(_first_err) if !prefer_no_sandbox => {
            spawn_chromium_once(
                binary,
                profile_dir,
                incognito_only,
                true,
                browser_pid,
                ws_in_tx,
            )
            .await
        }
        Err(err) => Err(err),
    }
}

async fn spawn_chromium_once(
    binary: &Path,
    profile_dir: &Path,
    incognito_only: bool,
    no_sandbox: bool,
    browser_pid: Arc<AtomicU32>,
    ws_in_tx: mpsc::UnboundedSender<String>,
) -> anyhow::Result<ManagedBrowser> {
    let (temp_dir, user_data_dir) = if incognito_only {
        let tmp = OwnedTempDir::new("qioqio-web-incog-")?;
        let path = tmp.path().to_path_buf();
        (Some(tmp), path)
    } else {
        std::fs::create_dir_all(profile_dir).context("create persistent web profile dir")?;
        reap_orphaned_chromium_for_profile(profile_dir);
        (None, profile_dir.to_path_buf())
    };

    // Remove any stale DevToolsActivePort left behind by an earlier session so we never
    // read a dead WebSocket port before Chromium writes a fresh one.
    let _ = std::fs::remove_file(user_data_dir.join("DevToolsActivePort"));

    let xdg_config = user_data_dir.join(".xdg-config");
    let xdg_data = user_data_dir.join(".xdg-data");
    std::fs::create_dir_all(&xdg_config).context("create XDG_CONFIG_HOME for Chromium")?;
    std::fs::create_dir_all(&xdg_data).context("create XDG_DATA_HOME for Chromium")?;

    let mut cmd = Command::new(binary);
    cmd.arg("--headless=new")
        .arg("--remote-debugging-port=0")
        .arg(format!("--user-data-dir={}", user_data_dir.display()))
        .arg("--password-store=basic")
        .arg("--no-first-run")
        .arg("--no-default-browser-check")
        .arg("--disable-sync")
        .arg("--disable-background-networking")
        .arg("--hide-scrollbars")
        .arg("--disable-gpu")
        .arg("--disable-dev-shm-usage");
    if no_sandbox {
        cmd.arg("--no-sandbox");
    }
    cmd.env_remove("DBUS_SESSION_BUS_ADDRESS")
        .env("XDG_CONFIG_HOME", &xdg_config)
        .env("XDG_DATA_HOME", &xdg_data)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    #[cfg(unix)]
    cmd.process_group(0);

    let mut child = cmd.spawn().with_context(|| {
        format!(
            "failed to launch Chromium binary `{}`",
            binary.display()
        )
    })?;
    let spawned_pid = child.id().unwrap_or(0);
    if spawned_pid > 1 {
        browser_pid.store(spawned_pid, Ordering::SeqCst);
        let _ = std::fs::write(user_data_dir.join(CHROMIUM_PID_FILE), spawned_pid.to_string());
    }
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| anyhow::anyhow!("Chromium stderr handle missing"))?;
    let mut lines = BufReader::new(stderr).lines();

    let mut ws_url: Option<String> = None;
    let mut stderr_tail = Vec::new();
    let deadline = tokio::time::Instant::now() + CHROMIUM_STARTUP_TIMEOUT;

    loop {
        let now = tokio::time::Instant::now();
        if now >= deadline {
            break;
        }
        let remain = deadline - now;
        match tokio::time::timeout(remain, lines.next_line()).await {
            Ok(Ok(Some(line))) => {
                if let Some(found) = parse_devtools_ws_url(&line) {
                    ws_url = Some(found);
                    break;
                }
                if stderr_tail.len() >= 12 {
                    stderr_tail.remove(0);
                }
                stderr_tail.push(line);
            }
            Ok(Ok(None)) => break,
            Ok(Err(_)) | Err(_) => break,
        }
        if ws_url.is_none()
            && let Some(from_file) = read_devtools_active_port(&user_data_dir)
        {
            ws_url = Some(from_file);
            break;
        }
    }

    if ws_url.is_none() {
        ws_url = read_devtools_active_port(&user_data_dir);
    }

    let Some(ws_url) = ws_url else {
        if spawned_pid > 1 {
            browser_pid.store(0, Ordering::SeqCst);
            kill_unix_process_group(spawned_pid);
            let _ = std::fs::remove_file(user_data_dir.join(CHROMIUM_PID_FILE));
        }
        let _ = child.start_kill();
        let detail = stderr_tail.join(" | ");
        anyhow::bail!("Chromium did not expose DevTools WebSocket ({detail})");
    };

    let stderr_task = tokio::spawn(async move {
        while let Ok(Some(_)) = lines.next_line().await {}
    });

    connect_ws_endpoint(
        ws_url,
        Some(child),
        browser_pid,
        temp_dir,
        Some(user_data_dir),
        incognito_only,
        ws_in_tx,
    )
    .await
    .map(|mut b| {
        b.stderr_task = Some(stderr_task);
        b
    })
}

async fn connect_ws_endpoint(
    ws_url: String,
    mut child: Option<Child>,
    browser_pid: Arc<AtomicU32>,
    temp_profile_dir: Option<OwnedTempDir>,
    user_data_dir: Option<PathBuf>,
    user_data_dir_is_temp: bool,
    ws_in_tx: mpsc::UnboundedSender<String>,
) -> anyhow::Result<ManagedBrowser> {
    let (stream, _) = match tokio_tungstenite::connect_async(&ws_url).await {
        Ok(pair) => pair,
        Err(err) => {
            let pid = child
                .as_ref()
                .and_then(Child::id)
                .unwrap_or_else(|| browser_pid.load(Ordering::SeqCst));
            browser_pid.store(0, Ordering::SeqCst);
            if pid > 1 {
                kill_unix_process_group(pid);
            }
            if let Some(c) = child.as_mut() {
                let _ = c.start_kill();
            }
            return Err(err).context("connect to CDP WebSocket");
        }
    };
    let (mut ws_write, mut ws_read) = stream.split();
    let (ws_out_tx, mut ws_out_rx) = mpsc::unbounded_channel::<String>();

    let writer_task = tokio::spawn(async move {
        while let Some(json) = ws_out_rx.recv().await {
            if ws_write.send(Message::Text(json.into())).await.is_err() {
                break;
            }
        }
    });

    let reader_task = tokio::spawn(async move {
        while let Some(msg) = ws_read.next().await {
            match msg {
                Ok(Message::Text(txt)) => {
                    if ws_in_tx.send(txt.to_string()).is_err() {
                        break;
                    }
                }
                Ok(Message::Close(_)) | Err(_) => break,
                _ => {}
            }
        }
    });

    Ok(ManagedBrowser {
        child,
        browser_pid,
        _temp_profile_dir: temp_profile_dir,
        user_data_dir,
        user_data_dir_is_temp,
        ws_out_tx,
        writer_task,
        reader_task,
        stderr_task: None,
        next_rpc_id: 1,
        pending_rpcs: HashMap::new(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_devtools_ws_url_from_stderr_and_active_port_file() {
        let line = "DevTools listening on ws://127.0.0.1:41234/devtools/browser/abc-123";
        assert_eq!(
            parse_devtools_ws_url(line).as_deref(),
            Some("ws://127.0.0.1:41234/devtools/browser/abc-123")
        );
        assert!(parse_devtools_ws_url("unrelated log line").is_none());

        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(
            tmp.path().join("DevToolsActivePort"),
            "39111\n/devtools/browser/xyz-999\n",
        )
        .unwrap();
        assert_eq!(
            read_devtools_active_port(tmp.path()).as_deref(),
            Some("ws://127.0.0.1:39111/devtools/browser/xyz-999")
        );
    }

    #[test]
    fn missing_browser_emits_missing_browser_event_without_spawning() {
        let tmp = tempfile::tempdir().unwrap();
        let (tx, mut rx) = mpsc::unbounded_channel();
        let mut backend = CdpWebBackend::new(
            WebProfileConfig {
                profile_dir: tmp.path().join("profile"),
                incognito: false,
                custom_browser_path: Some(tmp.path().join("missing-chrome")),
                preferred_backend: WebBackendKind::Cdp,
            },
            tx,
        );

        // Blocked scheme still fails immediately regardless of browser availability.
        assert!(backend.navigate("t-1", "file:///etc/passwd", false).is_err());
        assert!(matches!(
            rx.try_recv().unwrap(),
            WebBackendEvent::LoadFailed { .. }
        ));

        // Valid URL with nonexistent explicit binary when no PATH/Playwright fallback exists,
        // or verify MissingBrowser event format directly.
        if qioqio_tools::find_chromium_binary(None).is_none() {
            assert!(backend.navigate("t-2", "https://example.com", false).is_ok());
            assert!(matches!(
                rx.try_recv().unwrap(),
                WebBackendEvent::MissingBrowser { .. }
            ));
        }
    }

    #[tokio::test]
    async fn connect_ws_streams_screencast_frames_forwards_input_and_guards_navigation() {
        use futures_util::{SinkExt as _, StreamExt as _};
        use tokio::net::TcpListener;
        use tokio_tungstenite::tungstenite::Message;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let (ack_tx, mut ack_rx) = mpsc::unbounded_channel::<String>();
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let ws = tokio_tungstenite::accept_async(stream).await.unwrap();
            let (mut tx, mut rx) = ws.split();

            // Build a tiny 2x2 JPEG frame once
            let mut img = image::RgbImage::new(2, 2);
            img.put_pixel(0, 0, image::Rgb([255, 0, 0]));
            let mut jpg = Vec::new();
            image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpg, 90)
                .encode_image(&img)
                .unwrap();
            let jpg_b64 = base64::engine::general_purpose::STANDARD.encode(&jpg);

            while let Some(Ok(Message::Text(raw))) = rx.next().await {
                let val: Value = serde_json::from_str(&raw).unwrap();
                let id = val["id"].as_u64().unwrap();
                let method = val["method"].as_str().unwrap_or("");
                let _ = ack_tx.send(method.to_owned());

                let result = match method {
                    "Target.createTarget" => serde_json::json!({ "targetId": "tgt-1" }),
                    "Target.attachToTarget" => serde_json::json!({ "sessionId": "sess-1" }),
                    "Page.navigate" => {
                        let nav_url = val["params"]["url"].as_str().unwrap_or("");
                        if nav_url != "about:blank" {
                            let ev1 = serde_json::json!({
                                "method": "Page.frameNavigated",
                                "sessionId": "sess-1",
                                "params": { "frame": { "id": "f-top", "url": nav_url } }
                            });
                            let _ = tx.send(Message::Text(ev1.to_string().into())).await;

                            let ev2 = serde_json::json!({
                                "method": "Page.screencastFrame",
                                "sessionId": "sess-1",
                                "params": {
                                    "data": jpg_b64,
                                    "sessionId": 77,
                                    "metadata": { "deviceWidth": 800, "deviceHeight": 600 }
                                }
                            });
                            let _ = tx.send(Message::Text(ev2.to_string().into())).await;

                            let ev3 = serde_json::json!({
                                "method": "Runtime.consoleAPICalled",
                                "sessionId": "sess-1",
                                "params": {
                                    "type": "error",
                                    "args": [{ "type": "string", "value": "mock error" }]
                                }
                            });
                            let _ = tx.send(Message::Text(ev3.to_string().into())).await;

                            let ev4 = serde_json::json!({
                                "method": "Page.windowOpen",
                                "sessionId": "sess-1",
                                "params": { "url": "https://example.com/pop", "windowName": "_blank" }
                            });
                            let _ = tx.send(Message::Text(ev4.to_string().into())).await;

                            let ev5 = serde_json::json!({
                                "method": "Page.windowOpen",
                                "sessionId": "sess-1",
                                "params": { "url": "javascript:alert(1)", "windowName": "_blank" }
                            });
                            let _ = tx.send(Message::Text(ev5.to_string().into())).await;
                        }
                        serde_json::json!({ "frameId": "f-top" })
                    }
                    "Page.getNavigationHistory" => serde_json::json!({
                        "currentIndex": 0,
                        "entries": [{ "id": 1, "url": "https://example.com/", "title": "Mock Page" }]
                    }),
                    _ => serde_json::json!({}),
                };

                let resp = serde_json::json!({ "id": id, "result": result });
                if tx.send(Message::Text(resp.to_string().into())).await.is_err() {
                    break;
                }
            }
        });

        let tmp = tempfile::tempdir().unwrap();
        let (event_tx, mut event_rx) = mpsc::unbounded_channel();
        let mut backend = CdpWebBackend::connect_ws(
            format!("ws://{addr}/devtools/browser/mock"),
            WebProfileConfig {
                profile_dir: tmp.path().join("profile"),
                incognito: false,
                custom_browser_path: None,
                preferred_backend: WebBackendKind::Cdp,
            },
            event_tx,
        );

        backend
            .resize("tab-1", 800, 600, 1.0)
            .expect("resize");
        backend
            .navigate("tab-1", "https://example.com/", false)
            .expect("navigate");

        let mut got_frame = false;
        let mut got_console = false;
        let mut got_open = Vec::new();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
        while tokio::time::Instant::now() < deadline {
            if let Ok(Some(ev)) =
                tokio::time::timeout(Duration::from_millis(50), event_rx.recv()).await
            {
                match ev {
                    WebBackendEvent::FrameReady {
                        tab_id,
                        frame,
                        png_bytes,
                    } => {
                        assert_eq!(tab_id, "tab-1");
                        assert_eq!(frame.width, 2);
                        assert_eq!(frame.height, 2);
                        assert!(png_bytes.is_some());
                        got_frame = true;
                    }
                    WebBackendEvent::ConsoleEvent { entry, .. } => {
                        assert_eq!(entry.message, "mock error");
                        got_console = true;
                    }
                    WebBackendEvent::OpenNewTab { url, .. } => {
                        got_open.push(url);
                    }
                    _ => {}
                }
                if got_frame && got_console && !got_open.is_empty() {
                    break;
                }
            }
        }
        assert!(got_frame, "expected FrameReady");
        assert!(got_console, "expected ConsoleEvent");
        assert_eq!(got_open, vec!["https://example.com/pop".to_owned()]);

        backend
            .send_input(
                "tab-1",
                WebInputEvent::MouseMove {
                    x: 10.0,
                    y: 20.0,
                    modifiers: Default::default(),
                },
            )
            .unwrap();

        let mut methods = Vec::new();
        let ack_deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        while tokio::time::Instant::now() < ack_deadline {
            if let Ok(Some(m)) =
                tokio::time::timeout(Duration::from_millis(50), ack_rx.recv()).await
            {
                methods.push(m);
                if methods.iter().any(|m| m == "Page.screencastFrameAck")
                    && methods.iter().any(|m| m == "Input.dispatchMouseEvent")
                {
                    break;
                }
            }
        }
        assert!(methods.iter().any(|m| m == "Page.startScreencast"));
        assert!(methods.iter().any(|m| m == "Page.screencastFrameAck"));
        assert!(methods.iter().any(|m| m == "Input.dispatchMouseEvent"));

        drop(backend);
        server.abort();
    }

    #[tokio::test]
    async fn real_chromium_cdp_streams_frames_and_console_errors_when_available() {
        let candidate = qioqio_tools::find_chromium_binary(None).filter(|p| {
            std::process::Command::new(p)
                .arg("--version")
                .output()
                .is_ok_and(|o| o.status.success())
        });
        let browser_bin = candidate.or_else(|| {
            let home = std::env::var_os("HOME")?;
            let pw_root = PathBuf::from(home).join(".cache/ms-playwright");
            std::fs::read_dir(pw_root)
                .ok()?
                .flatten()
                .filter_map(|e| {
                    let p = e.path().join("chrome-linux64/chrome");
                    p.is_file().then_some(p)
                })
                .next()
        });
        let Some(browser_bin) = browser_bin else {
            return;
        };

        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
        use tokio::net::TcpListener;
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                tokio::spawn(async move {
                    let mut buf = [0u8; 1024];
                    let _ = sock.read(&mut buf).await;
                    let body = r#"<!DOCTYPE html><html><head><title>Real CDP</title></head><body style="background:#123456;color:white"><h1>Hello CDP</h1><script>console.error("cdp-live-err");</script></body></html>"#;
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = sock.write_all(resp.as_bytes()).await;
                });
            }
        });

        let tmp = tempfile::tempdir().unwrap();
        let (tx, mut rx) = mpsc::unbounded_channel();
        let mut backend = CdpWebBackend::new(
            WebProfileConfig {
                profile_dir: tmp.path().join("profile"),
                incognito: false,
                custom_browser_path: Some(browser_bin),
                preferred_backend: WebBackendKind::Cdp,
            },
            tx,
        );

        backend
            .resize("real-1", 640, 480, 1.0)
            .expect("resize");
        backend
            .navigate("real-1", &format!("http://{addr}/"), true)
            .expect("navigate");

        let mut got_frame = false;
        let mut got_png = false;
        let mut got_console_err = false;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(12);
        while tokio::time::Instant::now() < deadline {
            if let Ok(Some(ev)) = tokio::time::timeout(Duration::from_millis(100), rx.recv()).await {
                match ev {
                    WebBackendEvent::FrameReady {
                        tab_id,
                        frame,
                        png_bytes,
                    } => {
                        assert_eq!(tab_id, "real-1");
                        assert!(frame.width > 0 && frame.height > 0);
                        if let Some(png) = png_bytes {
                            assert!(super::super::cdp_protocol::is_png_bytes(&png));
                            got_png = true;
                        }
                        got_frame = true;
                    }
                    WebBackendEvent::ConsoleEvent { entry, .. } => {
                        if entry.message.contains("cdp-live-err") {
                            got_console_err = true;
                        }
                    }
                    WebBackendEvent::LoadFailed { error, .. } => {
                        panic!("real Chromium load failed: {error}");
                    }
                    _ => {}
                }
                if got_frame && got_png && got_console_err {
                    break;
                }
            }
        }
        assert!(got_frame, "expected real Chromium screencast frame");
        assert!(got_png, "expected at least one PNG snapshot from real Chromium");
        assert!(got_console_err, "expected real Chromium console.error");
        assert!(
            backend.capture_snapshot_png("real-1").unwrap().is_some(),
            "expected cached PNG snapshot"
        );

        drop(backend);
        server.abort();
    }

    #[tokio::test]
    async fn clear_browsing_data_shuts_down_persistent_browser_even_with_open_incognito_tab() {
        let candidate = qioqio_tools::find_chromium_binary(None).filter(|p| {
            std::process::Command::new(p)
                .arg("--version")
                .output()
                .is_ok_and(|o| o.status.success())
        });
        let browser_bin = candidate.or_else(|| {
            let home = std::env::var_os("HOME")?;
            let pw_root = PathBuf::from(home).join(".cache/ms-playwright");
            std::fs::read_dir(pw_root)
                .ok()?
                .flatten()
                .filter_map(|e| {
                    let p = e.path().join("chrome-linux64/chrome");
                    p.is_file().then_some(p)
                })
                .next()
        });
        let Some(browser_bin) = browser_bin else {
            return;
        };

        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
        use tokio::net::TcpListener;
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                tokio::spawn(async move {
                    let mut buf = [0u8; 1024];
                    let _ = sock.read(&mut buf).await;
                    let body = "<html><head><title>Clear Test</title></head><body>ok</body></html>";
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = sock.write_all(resp.as_bytes()).await;
                });
            }
        });

        let tmp = tempfile::tempdir().unwrap();
        let profile_dir = tmp.path().join("persistent-profile");
        let (tx, mut rx) = mpsc::unbounded_channel();
        let mut backend = CdpWebBackend::new(
            WebProfileConfig {
                profile_dir: profile_dir.clone(),
                incognito: false,
                custom_browser_path: Some(browser_bin),
                preferred_backend: WebBackendKind::Cdp,
            },
            tx,
        );

        // Open a persistent tab first (launches Chromium on `profile_dir`), then an incognito tab.
        backend
            .navigate("persist-tab", &format!("http://{addr}/p"), false)
            .unwrap();
        backend
            .navigate("incog-tab", &format!("http://{addr}/i"), true)
            .unwrap();

        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        let mut seen_nav = false;
        while tokio::time::Instant::now() < deadline {
            if let Ok(Some(WebBackendEvent::Navigated { tab_id, .. })) =
                tokio::time::timeout(Duration::from_millis(80), rx.recv()).await
                && tab_id == "incog-tab"
            {
                seen_nav = true;
                break;
            }
        }
        assert!(seen_nav, "incognito tab should navigate on persistent browser");
        assert!(profile_dir.exists());

        // Clear browsing data: persistent browser must shut down before removing `profile_dir`,
        // and the incognito tab must re-navigate cleanly without recreating `profile_dir`.
        backend.clear_browsing_data().unwrap();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        let mut reopened_incog = false;
        while tokio::time::Instant::now() < deadline {
            if let Ok(Some(WebBackendEvent::Navigated { tab_id, .. })) =
                tokio::time::timeout(Duration::from_millis(80), rx.recv()).await
                && tab_id == "incog-tab"
            {
                reopened_incog = true;
                break;
            }
        }
        assert!(
            reopened_incog,
            "incognito tab should continue working on a temp profile after clearing persistent data"
        );
        assert!(
            !profile_dir.exists(),
            "persistent profile_dir must stay deleted and not be recreated by restarted incognito browser"
        );

        drop(backend);
        server.abort();
    }
}
