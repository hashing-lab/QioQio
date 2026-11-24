//! 唯一 PolicyEvaluator 的数据面接线。
//!
//! pre-TLS（CONNECT）与 request 两阶段都走 [`qioqio_policy::PolicyEvaluator`]
//! 单一实现；数据面在每次请求开始 `freeze(now)` 后经
//! [`EvaluateInput::with_frozen`] 传入（契约 §2「请求开始冻结策略快照」）。
//! 本模块不产生任何第二套决策。
//!
//! [`MitmAppPayload`] 是 Frontend→MITM 的 `X-Agent-Router-App` 身份
//! payload（b64url JSON，键名保持 archive snake_case 以兼容归档形状）。

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};

use base64::Engine as _;
use qioqio_contract::{
    AttributionConfidence, AttributionSource, IngressMode, PolicyDecision, PolicyPhase, Strategy,
    TraceStep,
};
use qioqio_policy::{
    AppIdentity, BypassConfig, EndpointRegistry, EvaluateInput, OrderedRuleStore, PolicyEvaluator,
    ProviderRegistry,
};

use crate::events::now_unix;

/// 策略输入快照（每次请求开始按 `Arc` 原子取出并冻结，控制面写入永不撕裂在途请求）。
#[derive(Clone)]
pub struct PolicySnapshot {
    pub bypass: Arc<BypassConfig>,
    pub rules: Arc<OrderedRuleStore>,
    pub endpoints: Arc<EndpointRegistry>,
    pub providers: Option<Arc<ProviderRegistry>>,
}

/// 策略输入平面（stores 由 daemon 装配；支持运行期热切换，gateway 只消费不可变快照）。
#[derive(Clone)]
pub struct PolicyPlane {
    inner: Arc<RwLock<Arc<PolicySnapshot>>>,
    https_inspection: Arc<AtomicBool>,
}

impl PolicyPlane {
    /// 组装（daemon 在请求开始冻结快照的语义由 [`Self::pre_tls_decision`] /
    /// [`Self::request_decision`] 内部完成）。
    pub fn new(bypass: BypassConfig, rules: OrderedRuleStore, endpoints: EndpointRegistry) -> Self {
        let snapshot = Arc::new(PolicySnapshot {
            bypass: Arc::new(bypass),
            rules: Arc::new(rules),
            endpoints: Arc::new(endpoints),
            providers: None,
        });
        Self {
            inner: Arc::new(RwLock::new(snapshot)),
            https_inspection: Arc::new(AtomicBool::new(true)),
        }
    }

    /// 初始化 HTTPS 检查开关（与 `settings.https_inspection` 对齐）。
    #[must_use]
    pub fn with_https_inspection(self, enabled: bool) -> Self {
        self.set_https_inspection(enabled);
        self
    }

    /// 热更新 HTTPS 检查开关（关闭后 CONNECT 阶段直接 Passthrough，不执行 TLS MITM）。
    pub fn set_https_inspection(&self, enabled: bool) {
        self.https_inspection.store(enabled, Ordering::Release);
    }

    /// 查询当前是否开启 HTTPS MITM 检查。
    #[must_use]
    pub fn https_inspection(&self) -> bool {
        self.https_inspection.load(Ordering::Acquire)
    }

    /// 附加 provider 解析（契约 §4.2：控制面与数据面一致）。
    #[must_use]
    pub fn with_providers(self, providers: ProviderRegistry) -> Self {
        self.update_providers(providers);
        self
    }

    /// 获取当前策略输入快照（per-request 冻结前按单一 Arc 原子读取）。
    #[must_use]
    pub fn snapshot(&self) -> Arc<PolicySnapshot> {
        self.inner
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    #[must_use]
    pub fn endpoints(&self) -> Arc<EndpointRegistry> {
        Arc::clone(&self.snapshot().endpoints)
    }

    /// provider 注册表视图（LLM Gateway route 解析用；未装配 → None）。
    #[must_use]
    pub fn providers(&self) -> Option<Arc<ProviderRegistry>> {
        self.snapshot().providers.clone()
    }

    #[must_use]
    pub fn bypass(&self) -> Arc<BypassConfig> {
        Arc::clone(&self.snapshot().bypass)
    }

    #[must_use]
    pub fn rules(&self) -> Arc<OrderedRuleStore> {
        Arc::clone(&self.snapshot().rules)
    }

    /// 原子替换有序路由规则集（控制面更新 → 立即生效于后续新请求）。
    pub fn update_rules(&self, rules: OrderedRuleStore) {
        let mut guard = self
            .inner
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut next = (**guard).clone();
        next.rules = Arc::new(rules);
        *guard = Arc::new(next);
    }

    /// 原子替换 bypass 配置（控制面更新 → 立即生效于后续新请求）。
    pub fn update_bypass(&self, bypass: BypassConfig) {
        let mut guard = self
            .inner
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut next = (**guard).clone();
        next.bypass = Arc::new(bypass);
        *guard = Arc::new(next);
    }

    /// 原子替换 endpoint 注册表（控制面更新 → 立即生效于后续新请求）。
    pub fn update_endpoints(&self, endpoints: EndpointRegistry) {
        let mut guard = self
            .inner
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut next = (**guard).clone();
        next.endpoints = Arc::new(endpoints);
        *guard = Arc::new(next);
    }

    /// 原子替换 provider 注册表（控制面更新 → 立即生效于后续新请求）。
    pub fn update_providers(&self, providers: ProviderRegistry) {
        let mut guard = self
            .inner
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut next = (**guard).clone();
        next.providers = Some(Arc::new(providers));
        *guard = Arc::new(next);
    }

    /// 原子更新规则与 bypass（如未知进程转正为 Agent 并设 bypass 时保证两份视图同步）。
    pub fn update_rules_and_bypass(&self, rules: OrderedRuleStore, bypass: BypassConfig) {
        let mut guard = self
            .inner
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut next = (**guard).clone();
        next.rules = Arc::new(rules);
        next.bypass = Arc::new(bypass);
        *guard = Arc::new(next);
    }

    /// pre-TLS（CONNECT）决策：Endpoint-first（unknown → passthrough）；当 `https_inspection` 关闭时统一 Passthrough。
    pub fn pre_tls_decision(
        &self,
        app: &AppIdentity,
        host: &str,
        port: u16,
        ingress_mode: IngressMode,
    ) -> PolicyDecision {
        let snap = self.snapshot();
        let endpoint_rule = snap.endpoints.host_match(host, port);
        if !self.https_inspection() {
            let legacy_policy = snap.bypass.application_policy(app).as_str().to_string();
            return PolicyDecision {
                decision: "passthrough".to_string(),
                strategy: Strategy::Passthrough,
                reason: "https_inspection_disabled".to_string(),
                phase: PolicyPhase::PreTls,
                endpoint_id: endpoint_rule.map(|ep| ep.id.clone()),
                adapter: endpoint_rule.map(|ep| ep.adapter.clone()),
                app_policy_legacy: legacy_policy,
                detail: "HTTPS inspection disabled in settings; raw TLS tunnel".to_string(),
                trace: vec![TraceStep {
                    rule_id: "settings-https-inspection".to_string(),
                    name: "HTTPS inspection toggle".to_string(),
                    matched: true,
                    note: "https_inspection=false; bypassing TLS MITM".to_string(),
                }],
                ..PolicyDecision::empty(PolicyPhase::PreTls)
            };
        }
        let evaluator = PolicyEvaluator::new(&snap.bypass, &snap.rules, snap.providers.as_deref());
        let frozen = evaluator.freeze(now_unix());
        let input = EvaluateInput::connect(app, host, port, endpoint_rule, ingress_mode)
            .with_frozen(&frozen);
        evaluator.evaluate(&input)
    }

    /// request 阶段决策（HTTP 路径或 MITM TLS 终止后）。
    #[allow(clippy::too_many_arguments)] // 与 EvaluateInput::request 同形
    pub fn request_decision(
        &self,
        app: &AppIdentity,
        host: &str,
        port: u16,
        method: &str,
        path: &str,
        websocket: bool,
        ingress_mode: IngressMode,
    ) -> PolicyDecision {
        self.request_decision_with_model(app, host, port, method, path, websocket, "", ingress_mode)
    }

    /// request 阶段决策（带原始模型：route 规则的 model 匹配与记录依赖它）。
    #[allow(clippy::too_many_arguments)] // 与 EvaluateInput::request 同形
    pub fn request_decision_with_model(
        &self,
        app: &AppIdentity,
        host: &str,
        port: u16,
        method: &str,
        path: &str,
        websocket: bool,
        original_model: &str,
        ingress_mode: IngressMode,
    ) -> PolicyDecision {
        let snap = self.snapshot();
        let endpoint_match = snap
            .endpoints
            .match_request(host, port, method, path, websocket);
        let evaluator = PolicyEvaluator::new(&snap.bypass, &snap.rules, snap.providers.as_deref());
        let frozen = evaluator.freeze(now_unix());
        let input = EvaluateInput::request(
            app,
            host,
            port,
            endpoint_match.as_ref(),
            method,
            path,
            original_model,
            ingress_mode,
        )
        .with_frozen(&frozen);
        evaluator.evaluate(&input)
    }
}

impl std::fmt::Debug for PolicyPlane {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let snap = self.snapshot();
        f.debug_struct("PolicyPlane")
            .field("bypass_hosts", &snap.bypass.global_hosts().len())
            .field("endpoints", &snap.endpoints.endpoints().len())
            .finish_non_exhaustive()
    }
}

/// Frontend→MITM 身份 payload（archive `_b64_json` 的 snake_case 键名）。
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct MitmAppPayload {
    pub name: String,
    pub executable: String,
    pub bundle_id: String,
    pub signing_identifier: String,
    pub pid: Option<u32>,
    pub process_start_time: Option<f64>,
    pub launch_session_id: String,
    pub source: String,
    pub confidence: String,
    pub endpoint_id: String,
}

impl MitmAppPayload {
    /// 由身份 + 决策的 endpoint 组装。
    pub fn from_identity(app: &AppIdentity, endpoint_id: &str) -> Self {
        Self {
            name: app.name.clone(),
            executable: app.executable.clone(),
            bundle_id: app.bundle_id.clone(),
            signing_identifier: app.signing_identifier.clone(),
            pid: app.pid,
            process_start_time: app.process_start_time,
            launch_session_id: app.launch_session_id.clone(),
            source: serde_json::to_value(app.source)
                .ok()
                .and_then(|v| v.as_str().map(str::to_string))
                .unwrap_or_else(|| "unknown".to_string()),
            confidence: serde_json::to_value(app.confidence)
                .ok()
                .and_then(|v| v.as_str().map(str::to_string))
                .unwrap_or_else(|| "unknown".to_string()),
            endpoint_id: endpoint_id.to_string(),
        }
    }

    /// b64url（无 padding）编码，archive `_b64_json` 形状。
    pub fn encode(&self) -> String {
        let raw = serde_json::to_vec(self).unwrap_or_else(|_| Vec::new());
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(raw)
    }

    /// 解码（坏 payload → None → MITM 如实按 unknown 身份处理）。
    pub fn decode(value: &str) -> Option<Self> {
        let raw = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .decode(value.trim())
            .ok()?;
        serde_json::from_slice(&raw).ok()
    }

    /// 还原为 [`AppIdentity`]（未知 source/confidence 词 → unknown，不猜测）。
    pub fn to_identity(&self) -> AppIdentity {
        let source: AttributionSource =
            serde_json::from_value(serde_json::Value::String(self.source.clone()))
                .unwrap_or(AttributionSource::Unknown);
        let confidence: AttributionConfidence =
            serde_json::from_value(serde_json::Value::String(self.confidence.clone()))
                .unwrap_or(AttributionConfidence::Unknown);
        AppIdentity {
            name: if self.name.is_empty() {
                "unknown".to_string()
            } else {
                self.name.clone()
            },
            executable: self.executable.clone(),
            bundle_id: self.bundle_id.clone(),
            signing_identifier: self.signing_identifier.clone(),
            pid: self.pid,
            process_start_time: self.process_start_time,
            launch_session_id: self.launch_session_id.clone(),
            source,
            confidence,
            script_path: String::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use qioqio_contract::AttributionConfidence;
    use qioqio_policy::{BypassConfig, EndpointRegistry, OrderedRuleStore};

    fn plane() -> PolicyPlane {
        PolicyPlane::new(
            BypassConfig::empty(),
            OrderedRuleStore::new(),
            EndpointRegistry::builtin(),
        )
    }

    #[test]
    fn unknown_endpoint_is_passthrough() {
        let decision = plane().pre_tls_decision(
            &AppIdentity::default(),
            "definitely-not-a-known-host.example",
            443,
            IngressMode::SystemProxy,
        );
        assert_eq!(decision.decision, "passthrough");
        assert_eq!(decision.reason, "unknown_endpoint");
        assert!(!decision.to_gateway());
    }

    #[test]
    fn builtin_known_endpoint_keeps() {
        // 内置 endpoint（api.anthropic.com 等）默认规则 = keep。
        let decision = plane().pre_tls_decision(
            &AppIdentity::default(),
            "api.anthropic.com",
            443,
            IngressMode::SystemProxy,
        );
        assert!(
            decision.to_gateway(),
            "known endpoint must go to gateway: {:?}",
            decision.decision
        );
    }

    #[test]
    fn global_bypass_wins_pre_tls() {
        let bypass = BypassConfig::from_json(
            &serde_json::json!({"global_bypass_hosts": ["api.anthropic.com"]}),
            None,
        )
        .unwrap();
        let plane = PolicyPlane::new(bypass, OrderedRuleStore::new(), EndpointRegistry::builtin());
        let decision = plane.pre_tls_decision(
            &AppIdentity::default(),
            "api.anthropic.com",
            443,
            IngressMode::SystemProxy,
        );
        assert_eq!(decision.decision, "bypass");
        assert_eq!(decision.reason, "global_bypass");
    }

    #[test]
    fn request_phase_needs_route_match() {
        // 已知 host 但 path 不匹配任何 route → passthrough（安全）。
        let decision = plane().request_decision(
            &AppIdentity::default(),
            "api.anthropic.com",
            443,
            "GET",
            "/definitely-not-an-api-route",
            false,
            IngressMode::SystemProxy,
        );
        assert_eq!(decision.decision, "passthrough");
        assert_eq!(decision.reason, "unknown_endpoint");
    }

    #[test]
    fn payload_round_trip_keeps_snake_case_shape() {
        let app = AppIdentity {
            name: "codex".to_string(),
            executable: "/usr/local/bin/codex".to_string(),
            pid: Some(4242),
            launch_session_id: "session-1".to_string(),
            source: AttributionSource::ConsoleLaunch,
            confidence: AttributionConfidence::Authoritative,
            ..AppIdentity::default()
        };
        let payload = MitmAppPayload::from_identity(&app, "ep-1");
        let encoded = payload.encode();
        // archive 键名保持 snake_case。
        let decoded_raw = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .decode(&encoded)
            .unwrap();
        let text = String::from_utf8(decoded_raw).unwrap();
        assert!(text.contains("launch_session_id"));
        assert!(text.contains("signing_identifier"));
        let back = MitmAppPayload::decode(&encoded).unwrap();
        assert_eq!(back, payload);
        let identity = back.to_identity();
        assert_eq!(identity.source, AttributionSource::ConsoleLaunch);
        assert_eq!(identity.confidence, AttributionConfidence::Authoritative);
        assert_eq!(identity.pid, Some(4242));
    }

    #[test]
    fn garbage_payload_decodes_to_none() {
        assert!(MitmAppPayload::decode("!!!not-base64!!!").is_none());
        assert!(MitmAppPayload::decode("").is_none());
    }

    #[test]
    fn https_inspection_disabled_forces_pre_tls_passthrough() {
        let plane = PolicyPlane::new(
            BypassConfig::empty(),
            OrderedRuleStore::new(),
            EndpointRegistry::builtin(),
        )
        .with_https_inspection(false);
        let d = plane.pre_tls_decision(
            &AppIdentity::default(),
            "api.openai.com",
            443,
            IngressMode::SystemProxy,
        );
        assert_eq!(d.decision, "passthrough");
        assert_eq!(d.reason, "https_inspection_disabled");

        plane.set_https_inspection(true);
        let d2 = plane.pre_tls_decision(
            &AppIdentity::default(),
            "api.openai.com",
            443,
            IngressMode::SystemProxy,
        );
        assert_ne!(d2.decision, "passthrough");
    }
}
