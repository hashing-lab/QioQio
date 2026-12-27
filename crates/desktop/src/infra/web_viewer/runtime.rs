//! Command/event runtime bridging `DesktopStore` and background `WebBackend` implementations.

use tokio::sync::mpsc;

use crate::domain::{
    WebBackend, WebBackendEvent, WebBackendKind, WebInputEvent, WebProfileConfig, WebTabId,
    resolve_effective_backend,
};

use super::{CdpWebBackend, StaticReaderBackend};

#[derive(Clone, Debug, PartialEq)]
pub enum WebViewerCommand {
    Navigate {
        tab_id: WebTabId,
        url: String,
        incognito: bool,
        width: u32,
        height: u32,
        scale_factor: f32,
    },
    LoadStaticReader {
        tab_id: WebTabId,
        url: String,
    },
    GoBack {
        tab_id: WebTabId,
    },
    GoForward {
        tab_id: WebTabId,
    },
    Reload {
        tab_id: WebTabId,
    },
    Stop {
        tab_id: WebTabId,
    },
    SetZoom {
        tab_id: WebTabId,
        zoom: f64,
    },
    Resize {
        tab_id: WebTabId,
        width: u32,
        height: u32,
        scale_factor: f32,
    },
    SendInput {
        tab_id: WebTabId,
        event: WebInputEvent,
    },
    CloseTab {
        tab_id: WebTabId,
    },
    ClearBrowsingData,
    Configure {
        profile: WebProfileConfig,
    },
    Shutdown,
}

enum RuntimeBackendFactory {
    Auto(WebProfileConfig),
    Custom(Box<dyn WebBackend>),
}

/// No-op `WebBackend` used when macOS `WkWebView` owns rendering on the main UI thread.
///
/// Ensures `WebViewerRuntime` never spawns headless Chromium while `WkWebView` is active,
/// while still permitting explicit `LoadStaticReader` fallback via `static_fallback`.
struct NoopWkWebViewBackend;

impl WebBackend for NoopWkWebViewBackend {
    fn kind(&self) -> WebBackendKind {
        WebBackendKind::WkWebView
    }

    fn navigate(&mut self, _tab_id: &str, _url: &str, _incognito: bool) -> anyhow::Result<()> {
        Ok(())
    }

    fn go_back(&mut self, _tab_id: &str) -> anyhow::Result<()> {
        Ok(())
    }

    fn go_forward(&mut self, _tab_id: &str) -> anyhow::Result<()> {
        Ok(())
    }

    fn reload(&mut self, _tab_id: &str) -> anyhow::Result<()> {
        Ok(())
    }

    fn stop(&mut self, _tab_id: &str) -> anyhow::Result<()> {
        Ok(())
    }

    fn set_zoom(&mut self, _tab_id: &str, _zoom: f64) -> anyhow::Result<()> {
        Ok(())
    }

    fn resize(
        &mut self,
        _tab_id: &str,
        _width: u32,
        _height: u32,
        _scale_factor: f32,
    ) -> anyhow::Result<()> {
        Ok(())
    }

    fn send_input(&mut self, _tab_id: &str, _event: WebInputEvent) -> anyhow::Result<()> {
        Ok(())
    }

    fn capture_snapshot_png(&mut self, _tab_id: &str) -> anyhow::Result<Option<Vec<u8>>> {
        Ok(None)
    }

    fn close_tab(&mut self, _tab_id: &str) {}

    fn clear_browsing_data(&mut self) -> anyhow::Result<()> {
        Ok(())
    }
}

/// Lazy command/event runtime for `Send` web viewer backends (`CdpWebBackend` / `StaticReaderBackend`).
///
/// Spawns no background worker or browser process until the first `send()` command is dispatched,
/// preserving lazy tab restore on app startup.
pub struct WebViewerRuntime {
    tokio_handle: tokio::runtime::Handle,
    profile: WebProfileConfig,
    cmd_tx: Option<mpsc::UnboundedSender<WebViewerCommand>>,
    event_rx: mpsc::UnboundedReceiver<WebBackendEvent>,
    event_tx: mpsc::UnboundedSender<WebBackendEvent>,
    custom_backend: Option<Box<dyn WebBackend>>,
    dispatched_commands: Vec<WebViewerCommand>,
}

impl WebViewerRuntime {
    #[must_use]
    pub fn new(tokio_handle: tokio::runtime::Handle, profile: WebProfileConfig) -> Self {
        let (event_tx, event_rx) = mpsc::unbounded_channel();
        Self {
            tokio_handle,
            profile,
            cmd_tx: None,
            event_rx,
            event_tx,
            custom_backend: None,
            dispatched_commands: Vec::new(),
        }
    }

    #[must_use]
    pub fn with_backend(
        tokio_handle: tokio::runtime::Handle,
        profile: WebProfileConfig,
        backend: Box<dyn WebBackend>,
    ) -> Self {
        let (event_tx, event_rx) = mpsc::unbounded_channel();
        Self {
            tokio_handle,
            profile,
            cmd_tx: None,
            event_rx,
            event_tx,
            custom_backend: Some(backend),
            dispatched_commands: Vec::new(),
        }
    }

    /// Returns a clone of the backend event sender (useful for test mocks or main-thread hosts).
    #[must_use]
    pub fn event_sender(&self) -> mpsc::UnboundedSender<WebBackendEvent> {
        self.event_tx.clone()
    }

    #[must_use]
    pub fn profile(&self) -> &WebProfileConfig {
        &self.profile
    }

    #[must_use]
    pub fn effective_backend_kind(&self) -> WebBackendKind {
        effective_backend_for_os(&self.profile, std::env::consts::OS)
    }

    #[must_use]
    pub fn has_started_worker(&self) -> bool {
        self.cmd_tx.is_some()
    }

    #[must_use]
    pub fn dispatched_commands(&self) -> &[WebViewerCommand] {
        &self.dispatched_commands
    }

    pub fn clear_dispatched_commands(&mut self) {
        self.dispatched_commands.clear();
    }

    pub fn send(&mut self, cmd: WebViewerCommand) {
        if let WebViewerCommand::Configure { ref profile } = cmd {
            self.profile = profile.clone();
        }
        if self.dispatched_commands.len() >= 512 {
            self.dispatched_commands.drain(..256);
        }
        self.dispatched_commands.push(cmd.clone());
        let tx = self.ensure_worker();
        let _ = tx.send(cmd);
    }

    pub fn try_recv_event(&mut self) -> Option<WebBackendEvent> {
        self.event_rx.try_recv().ok()
    }

    pub fn drain_events(&mut self) -> Vec<WebBackendEvent> {
        let mut out = Vec::new();
        while let Ok(ev) = self.event_rx.try_recv() {
            out.push(ev);
        }
        out
    }

    fn ensure_worker(&mut self) -> &mpsc::UnboundedSender<WebViewerCommand> {
        if self.cmd_tx.is_none() {
            let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
            let factory = match self.custom_backend.take() {
                Some(backend) => RuntimeBackendFactory::Custom(backend),
                None => RuntimeBackendFactory::Auto(self.profile.clone()),
            };
            let event_tx = self.event_tx.clone();
            self.tokio_handle.spawn(run_worker(cmd_rx, event_tx, factory));
            self.cmd_tx = Some(cmd_tx);
        }
        self.cmd_tx.as_ref().expect("worker cmd_tx initialized")
    }
}

impl Drop for WebViewerRuntime {
    fn drop(&mut self) {
        if let Some(tx) = self.cmd_tx.take() {
            let _ = tx.send(WebViewerCommand::Shutdown);
        }
    }
}

fn effective_backend_for_os(profile: &WebProfileConfig, os: &str) -> WebBackendKind {
    let custom_str = profile
        .custom_browser_path
        .as_deref()
        .and_then(|p| p.to_str());
    let has_chromium = qioqio_tools::find_chromium_binary(custom_str).is_some();
    resolve_effective_backend(profile.preferred_backend, os, has_chromium)
}

fn should_rebuild_backend(
    prev: &WebProfileConfig,
    prev_effective: WebBackendKind,
    next: &WebProfileConfig,
    next_effective: WebBackendKind,
) -> bool {
    next_effective != prev_effective
        || next.preferred_backend != prev.preferred_backend
        || next.profile_dir != prev.profile_dir
        || next.custom_browser_path != prev.custom_browser_path
}

fn build_backend_for_os(
    profile: WebProfileConfig,
    os: &str,
    event_tx: mpsc::UnboundedSender<WebBackendEvent>,
) -> (Box<dyn WebBackend>, WebBackendKind) {
    let effective = effective_backend_for_os(&profile, os);
    let backend: Box<dyn WebBackend> = match effective {
        WebBackendKind::WkWebView => Box::new(NoopWkWebViewBackend),
        WebBackendKind::StaticReader => {
            if profile.preferred_backend == WebBackendKind::StaticReader {
                Box::new(StaticReaderBackend::new(event_tx))
            } else {
                // User requested `Auto` or `Cdp` on a host with no Chromium: route through
                // `CdpWebBackend` so `navigate` emits `MissingBrowser { guidance }` and offers
                // explicit "Load Static Reader" fallback.
                Box::new(CdpWebBackend::new(profile, event_tx))
            }
        }
        WebBackendKind::Cdp | WebBackendKind::Auto => {
            Box::new(CdpWebBackend::new(profile, event_tx))
        }
    };
    (backend, effective)
}

fn build_backend_for_profile(
    profile: WebProfileConfig,
    event_tx: mpsc::UnboundedSender<WebBackendEvent>,
) -> (Box<dyn WebBackend>, WebBackendKind) {
    build_backend_for_os(profile, std::env::consts::OS, event_tx)
}

async fn run_worker(
    mut cmd_rx: mpsc::UnboundedReceiver<WebViewerCommand>,
    event_tx: mpsc::UnboundedSender<WebBackendEvent>,
    factory: RuntimeBackendFactory,
) {
    let (mut backend, mut current_profile, mut current_effective, is_custom) = match factory {
        RuntimeBackendFactory::Custom(b) => {
            let kind = b.kind();
            let dummy = WebProfileConfig {
                profile_dir: std::path::PathBuf::new(),
                incognito: false,
                custom_browser_path: None,
                preferred_backend: kind,
            };
            (b, dummy, kind, true)
        }
        RuntimeBackendFactory::Auto(profile) => {
            let (b, eff) = build_backend_for_profile(profile.clone(), event_tx.clone());
            (b, profile, eff, false)
        }
    };
    let mut static_fallback: Option<StaticReaderBackend> = None;

    while let Some(cmd) = cmd_rx.recv().await {
        match cmd {
            WebViewerCommand::Navigate {
                tab_id,
                url,
                incognito,
                width,
                height,
                scale_factor,
            } => {
                let _ = backend.resize(&tab_id, width, height, scale_factor);
                if let Err(err) = backend.navigate(&tab_id, &url, incognito) {
                    let _ = event_tx.send(WebBackendEvent::LoadFailed {
                        tab_id,
                        url,
                        error: err.to_string(),
                    });
                }
            }
            WebViewerCommand::LoadStaticReader { tab_id, url } => {
                if backend.kind() == WebBackendKind::StaticReader {
                    if let Err(err) = backend.navigate(&tab_id, &url, false) {
                        let _ = event_tx.send(WebBackendEvent::LoadFailed {
                            tab_id,
                            url,
                            error: err.to_string(),
                        });
                    }
                } else {
                    let reader = static_fallback
                        .get_or_insert_with(|| StaticReaderBackend::new(event_tx.clone()));
                    if let Err(err) = reader.navigate(&tab_id, &url, false) {
                        let _ = event_tx.send(WebBackendEvent::LoadFailed {
                            tab_id,
                            url,
                            error: err.to_string(),
                        });
                    }
                }
            }
            WebViewerCommand::GoBack { tab_id } => {
                let _ = backend.go_back(&tab_id);
            }
            WebViewerCommand::GoForward { tab_id } => {
                let _ = backend.go_forward(&tab_id);
            }
            WebViewerCommand::Reload { tab_id } => {
                let _ = backend.reload(&tab_id);
            }
            WebViewerCommand::Stop { tab_id } => {
                let _ = backend.stop(&tab_id);
                if let Some(reader) = static_fallback.as_mut() {
                    let _ = reader.stop(&tab_id);
                }
            }
            WebViewerCommand::SetZoom { tab_id, zoom } => {
                let _ = backend.set_zoom(&tab_id, zoom);
            }
            WebViewerCommand::Resize {
                tab_id,
                width,
                height,
                scale_factor,
            } => {
                let _ = backend.resize(&tab_id, width, height, scale_factor);
            }
            WebViewerCommand::SendInput { tab_id, event } => {
                let _ = backend.send_input(&tab_id, event);
            }
            WebViewerCommand::CloseTab { tab_id } => {
                backend.close_tab(&tab_id);
                if let Some(reader) = static_fallback.as_mut() {
                    reader.close_tab(&tab_id);
                }
            }
            WebViewerCommand::ClearBrowsingData => {
                let _ = backend.clear_browsing_data();
                if let Some(reader) = static_fallback.as_mut() {
                    let _ = reader.clear_browsing_data();
                }
            }
            WebViewerCommand::Configure { profile } => {
                if !is_custom {
                    let next_effective = effective_backend_for_os(&profile, std::env::consts::OS);
                    if should_rebuild_backend(
                        &current_profile,
                        current_effective,
                        &profile,
                        next_effective,
                    ) {
                        let (next_backend, eff) =
                            build_backend_for_profile(profile.clone(), event_tx.clone());
                        backend = next_backend;
                        current_effective = eff;
                    }
                    current_profile = profile;
                }
            }
            WebViewerCommand::Shutdown => break,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    use tokio::net::TcpListener;

    #[tokio::test]
    async fn runtime_is_lazy_and_switches_to_static_reader_cleanly() {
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
                    let body = "<html><head><title>Runtime Fallback</title></head><body><p>Static OK</p></body></html>";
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
        let profile = WebProfileConfig {
            profile_dir: tmp.path().join("web-profile"),
            incognito: false,
            custom_browser_path: None,
            preferred_backend: WebBackendKind::Auto,
        };
        let mut rt = WebViewerRuntime::new(tokio::runtime::Handle::current(), profile.clone());
        assert!(!rt.has_started_worker());

        // Switching to StaticReader via LoadStaticReader starts worker & returns StaticDocumentReady
        rt.send(WebViewerCommand::LoadStaticReader {
            tab_id: "tab-1".to_owned(),
            url: format!("http://{addr}/docs"),
        });
        assert!(rt.has_started_worker());

        let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
        let mut doc = None;
        while tokio::time::Instant::now() < deadline {
            for ev in rt.drain_events() {
                if let WebBackendEvent::StaticDocumentReady { tab_id, doc: d } = ev {
                    assert_eq!(tab_id, "tab-1");
                    doc = Some(d);
                }
            }
            if doc.is_some() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let doc = doc.expect("static document ready");
        assert_eq!(doc.title, "Runtime Fallback");
        assert!(doc.content.contains("Static OK"));

        // Configure to StaticReader explicitly updates profile and uses StaticReaderBackend directly
        let mut static_profile = profile;
        static_profile.preferred_backend = WebBackendKind::StaticReader;
        rt.send(WebViewerCommand::Configure {
            profile: static_profile,
        });
        assert_eq!(rt.effective_backend_kind(), WebBackendKind::StaticReader);

        rt.send(WebViewerCommand::Navigate {
            tab_id: "tab-2".to_owned(),
            url: format!("http://{addr}/second"),
            incognito: false,
            width: 800,
            height: 600,
            scale_factor: 1.0,
        });
        let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
        let mut doc2 = None;
        while tokio::time::Instant::now() < deadline {
            while let Some(ev) = rt.try_recv_event() {
                if let WebBackendEvent::StaticDocumentReady { tab_id, doc: d } = ev
                    && tab_id == "tab-2"
                {
                    doc2 = Some(d);
                }
            }
            if doc2.is_some() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(doc2.is_some());

        server.abort();
    }

    #[test]
    fn wkwebview_profile_uses_noop_backend_and_never_instantiates_cdp() {
        let tmp = tempfile::tempdir().unwrap();
        let (tx, mut rx) = mpsc::unbounded_channel();

        for pref in [WebBackendKind::Auto, WebBackendKind::WkWebView] {
            let profile = WebProfileConfig {
                profile_dir: tmp.path().join("web-profile"),
                incognito: false,
                custom_browser_path: None,
                preferred_backend: pref,
            };
            let (mut backend, effective) = build_backend_for_os(profile, "macos", tx.clone());
            assert_eq!(effective, WebBackendKind::WkWebView);
            assert_eq!(backend.kind(), WebBackendKind::WkWebView);
            // Navigating on the runtime side must be a clean no-op without spawning Chromium or failing.
            backend
                .navigate("tab-wk", "https://example.com", false)
                .unwrap();
            assert!(rx.try_recv().is_err());
        }
    }

    #[tokio::test]
    async fn configure_changing_only_default_incognito_preserves_active_backend() {
        let tmp = tempfile::tempdir().unwrap();
        let base = WebProfileConfig {
            profile_dir: tmp.path().join("web-profile"),
            incognito: false,
            custom_browser_path: None,
            preferred_backend: WebBackendKind::StaticReader,
        };
        let eff = effective_backend_for_os(&base, std::env::consts::OS);

        let mut only_incognito_changed = base.clone();
        only_incognito_changed.incognito = true;
        assert!(!should_rebuild_backend(
            &base,
            eff,
            &only_incognito_changed,
            eff
        ));

        let mut profile_dir_changed = base.clone();
        profile_dir_changed.profile_dir = tmp.path().join("other-profile");
        assert!(should_rebuild_backend(
            &base,
            eff,
            &profile_dir_changed,
            eff
        ));

        let mut custom_path_changed = base.clone();
        custom_path_changed.custom_browser_path = Some(tmp.path().join("custom-chrome"));
        assert!(should_rebuild_backend(
            &base,
            eff,
            &custom_path_changed,
            eff
        ));

        // End-to-end check inside run_worker: Configure with only `incognito` toggled must NOT
        // drop `StaticReaderBackend` or break an active tab's `reload()`.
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
                    let body = "<html><head><title>Kept</title></head><body>ok</body></html>";
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = sock.write_all(resp.as_bytes()).await;
                });
            }
        });

        let mut rt = WebViewerRuntime::new(tokio::runtime::Handle::current(), base.clone());
        rt.send(WebViewerCommand::Navigate {
            tab_id: "tab-keep".to_owned(),
            url: format!("http://{addr}/"),
            incognito: false,
            width: 800,
            height: 600,
            scale_factor: 1.0,
        });
        let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
        let mut first_ok = false;
        while tokio::time::Instant::now() < deadline {
            for ev in rt.drain_events() {
                if matches!(ev, WebBackendEvent::StaticDocumentReady { .. }) {
                    first_ok = true;
                }
            }
            if first_ok {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(first_ok);

        // Toggle only `incognito` and send Reload: if backend had been rebuilt, `tab_urls`
        // would have been wiped and Reload would emit nothing.
        rt.send(WebViewerCommand::Configure {
            profile: only_incognito_changed,
        });
        rt.send(WebViewerCommand::Reload {
            tab_id: "tab-keep".to_owned(),
        });

        let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
        let mut reload_ok = false;
        while tokio::time::Instant::now() < deadline {
            for ev in rt.drain_events() {
                if matches!(ev, WebBackendEvent::StaticDocumentReady { .. }) {
                    reload_ok = true;
                }
            }
            if reload_ok {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(
            reload_ok,
            "Reload after incognito-only Configure should reuse existing backend & tab_urls"
        );

        server.abort();
    }
}
