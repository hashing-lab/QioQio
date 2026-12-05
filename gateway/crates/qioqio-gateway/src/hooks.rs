//! Stage 06：轻量 Gateway Lifecycle HookBus。
//!
//! 职责与约束：
//! - 仅覆盖架构真实存在的生命周期节点（绝不制造 Tool Calling / Agent Runtime 空壳）；
//! - 异步 Hook 不阻塞正常响应完成（投递至 Tokio 后台任务受 timeout 保护）；
//! - Hook 异常、超时与 panic 完全隔离并落盘近期观测记录，绝不影响主请求转发；
//! - `LocalWebhook` 仅允许 loopback 地址（`127.0.0.1` / `localhost` / `::1`），防止数据外泄。

use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use qioqio_contract::{GatewayHookEvent, GatewayHookSpec, HookDeliveryRecord, HookKind, HookMode};
use serde_json::{Value, json};
use tokio::io::AsyncWriteExt;
use tokio::net::TcpStream;

use crate::events::EventSink;

const MAX_RECENT_DELIVERIES: usize = 200;

/// Hook 累计计数（按 Hook ID 统计）。
#[derive(Debug, Clone, Default, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HookStats {
    pub delivered: u64,
    pub failed: u64,
    pub timed_out: u64,
}

#[derive(Debug, Default)]
struct HookBusState {
    specs: Vec<GatewayHookSpec>,
    deliveries: VecDeque<HookDeliveryRecord>,
    stats: BTreeMap<String, HookStats>,
}

/// 线程安全、支持原子更新与异常隔离的 Gateway Lifecycle Hook 总线。
pub struct HookBus {
    state: Arc<RwLock<HookBusState>>,
    sink: Option<Arc<dyn EventSink>>,
}

impl std::fmt::Debug for HookBus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HookBus")
            .field("sink", &self.sink.is_some())
            .finish()
    }
}

impl Default for HookBus {
    fn default() -> Self {
        Self::new(None)
    }
}

impl HookBus {
    #[must_use]
    pub fn new(sink: Option<Arc<dyn EventSink>>) -> Self {
        Self {
            state: Arc::new(RwLock::new(HookBusState::default())),
            sink,
        }
    }

    pub fn replace_all(&self, specs: Vec<GatewayHookSpec>) {
        let mut guard = self
            .state
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.specs = specs;
    }

    #[must_use]
    pub fn list(&self) -> Vec<GatewayHookSpec> {
        self.state
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .specs
            .clone()
    }

    #[must_use]
    pub fn recent_deliveries(&self) -> Vec<HookDeliveryRecord> {
        self.state
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .deliveries
            .iter()
            .cloned()
            .collect()
    }

    #[must_use]
    pub fn stats(&self) -> BTreeMap<String, HookStats> {
        self.state
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .stats
            .clone()
    }

    /// 触发指定生命周期事件：同步 Hook 在限额内等待完成；异步 Hook 后台派发，绝不阻塞响应。
    pub async fn emit(
        &self,
        event: GatewayHookEvent,
        connection_id: &str,
        metadata: Value,
    ) -> Vec<HookDeliveryRecord> {
        let matched: Vec<GatewayHookSpec> = {
            let guard = self
                .state
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard
                .specs
                .iter()
                .filter(|s| s.enabled && s.events.contains(&event))
                .cloned()
                .collect()
        };
        if matched.is_empty() {
            return Vec::new();
        }

        let mut sync_records = Vec::new();
        for spec in matched {
            if spec.mode == HookMode::Async {
                let state = Arc::clone(&self.state);
                let sink = self.sink.clone();
                let cid = connection_id.to_string();
                let meta = metadata.clone();
                if let Ok(handle) = tokio::runtime::Handle::try_current() {
                    handle.spawn(async move {
                        let rec =
                            run_hook_isolated(&spec, event, &cid, &meta, sink.as_deref()).await;
                        record_delivery(&state, rec);
                    });
                } else {
                    let rec = HookDeliveryRecord {
                        hook_id: spec.id.clone(),
                        event,
                        connection_id: connection_id.to_string(),
                        ts_ms: now_unix_ms(),
                        duration_us: 0,
                        status: "failed".into(),
                        note: Some("no_active_tokio_runtime".into()),
                    };
                    record_delivery(&self.state, rec);
                }
            } else {
                let rec =
                    run_hook_isolated(&spec, event, connection_id, &metadata, self.sink.as_deref())
                        .await;
                record_delivery(&self.state, rec.clone());
                sync_records.push(rec);
            }
        }
        sync_records
    }

    /// 热路径（流式 chunk / drop）非阻塞触发：绝不在 `poll_frame` / `Drop` 中 await 或缓冲数据流。
    pub fn emit_nonblocking(&self, event: GatewayHookEvent, connection_id: &str, metadata: Value) {
        let matched: Vec<GatewayHookSpec> = {
            let guard = self
                .state
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard
                .specs
                .iter()
                .filter(|s| s.enabled && s.events.contains(&event))
                .cloned()
                .collect()
        };
        if matched.is_empty() {
            return;
        }
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return;
        };
        for spec in matched {
            let state = Arc::clone(&self.state);
            let sink = self.sink.clone();
            let cid = connection_id.to_string();
            let meta = metadata.clone();
            handle.spawn(async move {
                let rec = run_hook_isolated(&spec, event, &cid, &meta, sink.as_deref()).await;
                record_delivery(&state, rec);
            });
        }
    }
}

/// 校验 Hook 规则：非空 ID/名称、合理超时，以及 `LocalWebhook` 仅允许 loopback 地址。
///
/// # Errors
/// ID/名称为空、超时超限或 `LocalWebhook` 目标为非 loopback 地址。
pub fn validate_hook_spec(spec: &GatewayHookSpec) -> Result<(), String> {
    if spec.id.trim().is_empty() {
        return Err("hook id cannot be empty".into());
    }
    if spec.name.trim().is_empty() {
        return Err("hook name cannot be empty".into());
    }
    if spec.timeout_ms == 0 || spec.timeout_ms > 5000 {
        return Err("hook timeoutMs must be within 1..=5000".into());
    }
    if spec.kind == HookKind::LocalWebhook {
        let Some(ref url) = spec.target_url else {
            return Err("local_webhook requires loopback targetUrl".into());
        };
        if !is_loopback_webhook_url(url) {
            return Err(format!(
                "local_webhook targetUrl must be loopback only: {url}"
            ));
        }
    }
    Ok(())
}

/// 仅允许 `http://127.0.0.1...` / `http://localhost...` / `http://[::1]...`（可选显式端口）。
#[must_use]
pub fn is_loopback_webhook_url(raw: &str) -> bool {
    let Ok(uri) = raw.trim().parse::<http::Uri>() else {
        return false;
    };
    if uri.scheme_str() != Some("http") {
        return false;
    }
    let Some(host) = uri.host() else {
        return false;
    };
    let clean = host.trim_matches(|c| c == '[' || c == ']');
    clean == "127.0.0.1" || clean.eq_ignore_ascii_case("localhost") || clean == "::1"
}

fn record_delivery(state: &RwLock<HookBusState>, rec: HookDeliveryRecord) {
    let mut guard = state
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let stats = guard.stats.entry(rec.hook_id.clone()).or_default();
    match rec.status.as_str() {
        "delivered" => stats.delivered += 1,
        "timed_out" => stats.timed_out += 1,
        _ => stats.failed += 1,
    }
    if guard.deliveries.len() >= MAX_RECENT_DELIVERIES {
        guard.deliveries.pop_front();
    }
    guard.deliveries.push_back(rec);
}

async fn run_hook_isolated(
    spec: &GatewayHookSpec,
    event: GatewayHookEvent,
    connection_id: &str,
    metadata: &Value,
    sink: Option<&dyn EventSink>,
) -> HookDeliveryRecord {
    let start = Instant::now();
    let timeout_dur = Duration::from_millis(spec.timeout_ms.clamp(1, 5000));

    let res = tokio::time::timeout(timeout_dur, async {
        if let Some(delay) = metadata.get("_testDelayMs").and_then(Value::as_u64) {
            tokio::time::sleep(Duration::from_millis(delay)).await;
        }
        if let Some(err) = metadata.get("_testForceError").and_then(Value::as_str) {
            return Err(err.to_string());
        }
        match spec.kind {
            HookKind::RuntimeEventBridge | HookKind::MetricsCounter => {
                if let Some(sink) = sink {
                    sink.emit(
                        "hook.triggered",
                        json!({
                            "hookId": spec.id,
                            "event": event,
                            "connectionId": connection_id,
                            "metadata": metadata,
                        }),
                    );
                }
                Ok(None)
            }
            HookKind::AuditLog => Ok(Some("audit_recorded".into())),
            HookKind::LocalWebhook => {
                let Some(ref target) = spec.target_url else {
                    return Err("missing_target_url".into());
                };
                if !is_loopback_webhook_url(target) {
                    return Ok(Some("blocked_non_loopback".into()));
                }
                post_loopback_webhook(target, event, connection_id, metadata).await?;
                Ok(Some("webhook_2xx_or_sent".into()))
            }
        }
    })
    .await;

    let duration_us = start.elapsed().as_micros() as u64;
    let ts_ms = now_unix_ms();

    match res {
        Err(_) => HookDeliveryRecord {
            hook_id: spec.id.clone(),
            event,
            connection_id: connection_id.to_string(),
            ts_ms,
            duration_us,
            status: "timed_out".into(),
            note: Some(format!("hook timed out after {}ms", spec.timeout_ms)),
        },
        Ok(Err(err)) => HookDeliveryRecord {
            hook_id: spec.id.clone(),
            event,
            connection_id: connection_id.to_string(),
            ts_ms,
            duration_us,
            status: "failed".into(),
            note: Some(err),
        },
        Ok(Ok(Some(note))) if note == "blocked_non_loopback" => HookDeliveryRecord {
            hook_id: spec.id.clone(),
            event,
            connection_id: connection_id.to_string(),
            ts_ms,
            duration_us,
            status: "blocked_non_loopback".into(),
            note: Some("non-loopback webhook target rejected".into()),
        },
        Ok(Ok(note)) => HookDeliveryRecord {
            hook_id: spec.id.clone(),
            event,
            connection_id: connection_id.to_string(),
            ts_ms,
            duration_us,
            status: "delivered".into(),
            note,
        },
    }
}

async fn post_loopback_webhook(
    raw_url: &str,
    event: GatewayHookEvent,
    connection_id: &str,
    metadata: &Value,
) -> Result<(), String> {
    let uri: http::Uri = raw_url
        .parse()
        .map_err(|e| format!("invalid webhook url: {e}"))?;
    let host = uri.host().unwrap_or("127.0.0.1");
    let port = uri.port_u16().unwrap_or(80);
    let path = uri.path_and_query().map_or("/", |pq| pq.as_str());
    let payload = json!({
        "event": event,
        "connectionId": connection_id,
        "tsMs": now_unix_ms(),
        "metadata": metadata,
    })
    .to_string();
    let req = format!(
        "POST {path} HTTP/1.1\r\nHost: {host}:{port}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",
        payload.len()
    );
    let mut stream = TcpStream::connect((host, port))
        .await
        .map_err(|e| format!("webhook connect failed: {e}"))?;
    stream
        .write_all(req.as_bytes())
        .await
        .map_err(|e| format!("webhook write failed: {e}"))?;
    let _ = stream.shutdown().await;
    Ok(())
}

fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::events::CaptureSink;

    fn hook(
        id: &str,
        kind: HookKind,
        mode: HookMode,
        events: Vec<GatewayHookEvent>,
    ) -> GatewayHookSpec {
        GatewayHookSpec {
            id: id.into(),
            name: id.into(),
            kind,
            enabled: true,
            events,
            mode,
            timeout_ms: 20,
            target_url: None,
            updated_at: None,
        }
    }

    #[tokio::test]
    async fn sync_timeout_and_async_nonblocking_isolation() {
        let sink = Arc::new(CaptureSink::default());
        let bus = HookBus::new(Some(sink.clone()));

        let mut slow_async = hook(
            "hk-async",
            HookKind::AuditLog,
            HookMode::Async,
            vec![GatewayHookEvent::ResponseCompleted],
        );
        slow_async.timeout_ms = 200;
        let sync_fail = hook(
            "hk-sync",
            HookKind::RuntimeEventBridge,
            HookMode::Sync,
            vec![GatewayHookEvent::ResponseCompleted],
        );
        bus.replace_all(vec![slow_async, sync_fail]);

        // 异步 Hook 带 delay 但不得阻塞 emit 返回
        let t0 = Instant::now();
        let sync_recs = bus
            .emit(
                GatewayHookEvent::ResponseCompleted,
                "conn-1",
                json!({"_testDelayMs": 60}),
            )
            .await;
        assert_eq!(sync_recs.len(), 1);
        assert_eq!(sync_recs[0].status, "timed_out");
        assert!(t0.elapsed() < Duration::from_millis(55));
        assert!(bus.stats()["hk-sync"].timed_out == 1);

        tokio::time::sleep(Duration::from_millis(90)).await;
        assert_eq!(bus.stats()["hk-async"].delivered, 1);
    }

    #[test]
    fn webhook_loopback_validation_rejects_remote_exfiltration() {
        let mut bad = hook(
            "hk-bad",
            HookKind::LocalWebhook,
            HookMode::Async,
            vec![GatewayHookEvent::RequestReceived],
        );
        bad.target_url = Some("https://evil.example.com/steal".into());
        assert!(validate_hook_spec(&bad).is_err());

        bad.target_url = Some("http://127.0.0.1:9001/hook".into());
        assert!(validate_hook_spec(&bad).is_ok());
    }
}
