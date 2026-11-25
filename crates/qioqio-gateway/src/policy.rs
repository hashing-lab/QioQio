//! 唯一 PolicyEvaluator 的数据面接线。
//!
//! pre-TLS（CONNECT）与 request 两阶段都走 [`qioqio_policy::PolicyEvaluator`]
//! 单一实现；数据面在每次请求开始 `freeze(now)` 后经
//! [`EvaluateInput::with_frozen`] 传入（契约 §2「请求开始冻结策略快照」）。
//! 本模块不产生任何第二套决策。
//!
//! [`MitmAppPayload`] 是 Frontend→MITM 的 `X-Agent-Router-App` 身份
//! payload（b64url JSON，键名保持 archive snake_case 以兼容归档形状）。

use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Arc, RwLock};

use base64::Engine as _;
use qioqio_contract::{
    AttributionConfidence, AttributionSource, GlobalTrafficMode, IngressMode, PolicyDecision,
    PolicyPhase, Strategy, TraceStep,
};
use qioqio_policy::{
    AppIdentity, BypassConfig, CustomProtocolRegistry, EndpointRegistry, EvaluateInput,
    OrderedRuleStore, PolicyEvaluator, ProviderRegistry,
};

use crate::events::now_unix;

fn encode_traffic_mode(mode: GlobalTrafficMode) -> u8 {
    match mode {
        GlobalTrafficMode::NormalRouting => 0,
        GlobalTrafficMode::LlmPassthrough => 1,
        GlobalTrafficMode::FullBypass => 2,
    }
}

fn decode_traffic_mode(raw: u8) -> GlobalTrafficMode {
    match raw {
        1 => GlobalTrafficMode::LlmPassthrough,
        2 => GlobalTrafficMode::FullBypass,
        _ => GlobalTrafficMode::NormalRouting,
    }
}

/// 已注册 Web Agent 的域名映射（由 Daemon `AgentRegistry` 同步，仅用于站点级归因与策略匹配，绝不自动放开 MITM）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegisteredWebTarget {
    pub canonical_host: String,
    pub name: String,
    pub domains: Vec<String>,
    pub mitm_authorized: bool,
    pub site_adapter_id: Option<String>,
}

fn normalize_web_host(raw: &str) -> String {
    raw.trim().trim_end_matches('.').to_ascii_lowercase()
}

fn host_matches_domain(candidate: &str, domain: &str) -> bool {
    let c = normalize_web_host(candidate);
    let d = normalize_web_host(domain);
    if c.is_empty() || d.is_empty() {
        return false;
    }
    c == d || c.ends_with(&format!(".{d}"))
}

fn is_browser_ua_family(family: &str) -> bool {
    matches!(
        family,
        "chrome"
            | "safari"
            | "arc"
            | "edge"
            | "brave"
            | "firefox"
            | "opera"
            | "vivaldi"
            | "browser"
    )
}

#[must_use]
pub fn is_browser_identity(app: &AppIdentity, ua_family: Option<&str>) -> bool {
    if ua_family.is_some_and(is_browser_ua_family) {
        return true;
    }
    let hay = format!(
        "{} {} {} {}",
        app.name, app.executable, app.bundle_id, app.signing_identifier
    )
    .to_ascii_lowercase();
    [
        "google chrome",
        "com.google.chrome",
        "safari",
        "com.apple.safari",
        "com.apple.webkit",
        "company.thebrowser.browser",
        "/arc.app",
        "microsoft edge",
        "com.microsoft.edgemac",
        "brave browser",
        "com.brave.browser",
        "firefox",
        "org.mozilla.firefox",
        "chromium",
        "vivaldi",
        "opera",
        "orion",
        "comet",
        "/dia.app",
    ]
    .iter()
    .any(|needle| hay.contains(needle))
}

/// 策略输入快照（每次请求开始按 `Arc` 原子取出并冻结，控制面写入永不撕裂在途请求）。
#[derive(Clone)]
pub struct PolicySnapshot {
    pub bypass: Arc<BypassConfig>,
    pub rules: Arc<OrderedRuleStore>,
    pub endpoints: Arc<EndpointRegistry>,
    pub custom_protocols: Arc<CustomProtocolRegistry>,
    pub providers: Option<Arc<ProviderRegistry>>,
    pub web_targets: Arc<Vec<RegisteredWebTarget>>,
}

/// 策略输入平面（stores 由 daemon 装配；支持运行期热切换，gateway 只消费不可变快照）。
#[derive(Clone)]
pub struct PolicyPlane {
    inner: Arc<RwLock<Arc<PolicySnapshot>>>,
    https_inspection: Arc<AtomicBool>,
    traffic_mode: Arc<AtomicU8>,
}

impl PolicyPlane {
    /// 组装（daemon 在请求开始冻结快照的语义由 [`Self::pre_tls_decision`] /
    /// [`Self::request_decision`] 内部完成）。
    pub fn new(bypass: BypassConfig, rules: OrderedRuleStore, endpoints: EndpointRegistry) -> Self {
        let snapshot = Arc::new(PolicySnapshot {
            bypass: Arc::new(bypass),
            rules: Arc::new(rules),
            endpoints: Arc::new(endpoints),
            custom_protocols: Arc::new(CustomProtocolRegistry::default()),
            providers: None,
            web_targets: Arc::new(Vec::new()),
        });
        Self {
            inner: Arc::new(RwLock::new(snapshot)),
            https_inspection: Arc::new(AtomicBool::new(true)),
            traffic_mode: Arc::new(AtomicU8::new(encode_traffic_mode(
                GlobalTrafficMode::NormalRouting,
            ))),
        }
    }

    /// 初始化全局流量模式（与 `settings.traffic_mode` 对齐）。
    #[must_use]
    pub fn with_traffic_mode(self, mode: GlobalTrafficMode) -> Self {
        self.set_traffic_mode(mode);
        self
    }

    /// 热更新全局流量模式（独立于持久化路由规则，立即生效于后续新请求）。
    pub fn set_traffic_mode(&self, mode: GlobalTrafficMode) {
        self.traffic_mode
            .store(encode_traffic_mode(mode), Ordering::Release);
    }

    /// 查询当前全局流量模式。
    #[must_use]
    pub fn traffic_mode(&self) -> GlobalTrafficMode {
        decode_traffic_mode(self.traffic_mode.load(Ordering::Acquire))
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

    #[must_use]
    pub fn custom_protocols(&self) -> Arc<CustomProtocolRegistry> {
        Arc::clone(&self.snapshot().custom_protocols)
    }

    /// 原子替换自定义 Web/LLM 协议注册表（控制面更新 → 立即生效于后续新请求）。
    pub fn update_custom_protocols(&self, registry: CustomProtocolRegistry) {
        let mut guard = self
            .inner
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut next = (**guard).clone();
        next.custom_protocols = Arc::new(registry);
        *guard = Arc::new(next);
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

    /// 原子更新已注册 Web Agent 域名表（控制面增删改 Web Agent 时同步）。
    pub fn update_web_targets(&self, targets: Vec<RegisteredWebTarget>) {
        let mut guard = self
            .inner
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut next = (**guard).clone();
        next.web_targets = Arc::new(targets);
        *guard = Arc::new(next);
    }

    /// 若当前请求属于浏览器或无明确 CLI/Launcher 身份且匹配已注册 Web Agent，则返回站点身份与是否允许 MITM。
    #[must_use]
    pub fn resolve_web_identity(
        &self,
        app: &AppIdentity,
        host: &str,
        origin_host: Option<&str>,
        referer_host: Option<&str>,
        ua_family: Option<&str>,
    ) -> Option<(AppIdentity, bool)> {
        if app.is_launch_controlled()
            || !app.script_path.is_empty()
            || app.source == AttributionSource::CliWrapper
        {
            return None;
        }
        if !app.web_domain.is_empty() {
            let snap = self.snapshot();
            let mitm_ok = snap
                .web_targets
                .iter()
                .find(|t| host_matches_domain(&app.web_domain, &t.canonical_host))
                .is_some_and(|t| t.mitm_authorized);
            return Some((app.clone(), mitm_ok));
        }
        let browser_or_unknown =
            app.source == AttributionSource::Unknown || is_browser_identity(app, ua_family);
        if !browser_or_unknown {
            return None;
        }
        let snap = self.snapshot();
        if snap.web_targets.is_empty() {
            return None;
        }
        let candidates = [
            origin_host,
            referer_host,
            (!host.is_empty()).then_some(host),
        ];
        for candidate in candidates.into_iter().flatten() {
            if let Some(target) = snap.web_targets.iter().find(|target| {
                host_matches_domain(candidate, &target.canonical_host)
                    || target
                        .domains
                        .iter()
                        .any(|d| host_matches_domain(candidate, d))
            }) {
                let resolved = AppIdentity {
                    name: target.name.clone(),
                    executable: app.executable.clone(),
                    bundle_id: app.bundle_id.clone(),
                    signing_identifier: app.signing_identifier.clone(),
                    pid: app.pid,
                    process_start_time: app.process_start_time,
                    launch_session_id: String::new(),
                    source: AttributionSource::SiteAdapter,
                    confidence: AttributionConfidence::BestEffort,
                    script_path: String::new(),
                    web_domain: target.canonical_host.clone(),
                };
                return Some((resolved, target.mitm_authorized));
            }
        }
        None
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

    /// pre-TLS（CONNECT）决策：Endpoint-first（unknown → passthrough）；当全局模式为 `FullBypass` 或 `https_inspection` 关闭时走安全透传隧道。
    pub fn pre_tls_decision(
        &self,
        app: &AppIdentity,
        host: &str,
        port: u16,
        ingress_mode: IngressMode,
    ) -> PolicyDecision {
        let web_resolved = self.resolve_web_identity(app, host, None, None, None);
        let effective_app = web_resolved
            .as_ref()
            .map(|(resolved, _)| resolved)
            .unwrap_or(app);
        let snap = self.snapshot();
        let mode = self.traffic_mode();
        let endpoint_rule = snap.endpoints.host_match(host, port);
        if mode != GlobalTrafficMode::FullBypass && !self.https_inspection() {
            let legacy_policy = snap
                .bypass
                .application_policy(effective_app)
                .as_str()
                .to_string();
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
        if mode != GlobalTrafficMode::FullBypass
            && let Some((resolved, mitm_authorized)) = &web_resolved
            && !mitm_authorized
            && endpoint_rule.is_some()
        {
            let legacy_policy = snap
                .bypass
                .application_policy(resolved)
                .as_str()
                .to_string();
            return PolicyDecision {
                decision: "passthrough".to_string(),
                strategy: Strategy::Passthrough,
                reason: "web_agent_mitm_not_authorized".to_string(),
                phase: PolicyPhase::PreTls,
                endpoint_id: endpoint_rule.map(|ep| ep.id.clone()),
                adapter: endpoint_rule.map(|ep| ep.adapter.clone()),
                app_policy_legacy: legacy_policy,
                detail: format!(
                    "Web Agent '{}' registered without MITM authorization; raw TLS passthrough",
                    resolved.stable_key()
                ),
                trace: vec![TraceStep {
                    rule_id: "web-agent-mitm-guard".to_string(),
                    name: "Web Agent MITM guard".to_string(),
                    matched: true,
                    note: "registering a Web Agent does not auto-enable MITM or content rewriting"
                        .to_string(),
                }],
                ..PolicyDecision::empty(PolicyPhase::PreTls)
            };
        }
        let evaluator = PolicyEvaluator::new(&snap.bypass, &snap.rules, snap.providers.as_deref())
            .with_traffic_mode(mode);
        let frozen = evaluator.freeze(now_unix());
        let input = EvaluateInput::connect(effective_app, host, port, endpoint_rule, ingress_mode)
            .with_frozen(&frozen);
        let mut decision = evaluator.evaluate(&input);
        if mode == GlobalTrafficMode::NormalRouting
            && self.https_inspection()
            && decision.reason == "unknown_endpoint"
            && let Some((resolved, true)) = &web_resolved
        {
            let legacy_policy = snap
                .bypass
                .application_policy(resolved)
                .as_str()
                .to_string();
            let web_adapter = snap
                .web_targets
                .iter()
                .find(|t| {
                    host_matches_domain(&resolved.web_domain, &t.canonical_host)
                        || t.domains
                            .iter()
                            .any(|d| host_matches_domain(&resolved.web_domain, d))
                })
                .and_then(|t| t.site_adapter_id.clone());
            decision.trace.push(TraceStep {
                rule_id: "web-agent-mitm-authorized".to_string(),
                name: "Web Agent MITM authorized".to_string(),
                matched: true,
                note: "mitm_authorized=true enables TLS MITM for registered Web Agent".to_string(),
            });
            return PolicyDecision {
                decision: "keep".to_string(),
                strategy: Strategy::Keep,
                reason: "web_agent_mitm_authorized".to_string(),
                phase: PolicyPhase::PreTls,
                adapter: web_adapter.or(decision.adapter),
                app_policy_legacy: legacy_policy,
                detail: format!(
                    "Authorized Web Agent '{}' enabled for TLS MITM inspection",
                    resolved.stable_key()
                ),
                ..decision
            };
        }
        decision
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
        let web_resolved = self.resolve_web_identity(app, host, None, None, None);
        let effective_app = web_resolved
            .as_ref()
            .map(|(resolved, _)| resolved)
            .unwrap_or(app);
        let snap = self.snapshot();
        let mode = self.traffic_mode();
        let endpoint_match = snap
            .endpoints
            .match_request(host, port, method, path, websocket);
        if mode != GlobalTrafficMode::FullBypass
            && let Some((resolved, false)) = &web_resolved
            && endpoint_match.is_some()
        {
            let legacy_policy = snap
                .bypass
                .application_policy(resolved)
                .as_str()
                .to_string();
            return PolicyDecision {
                decision: "passthrough".to_string(),
                strategy: Strategy::Passthrough,
                reason: "web_agent_mitm_not_authorized".to_string(),
                phase: PolicyPhase::Request,
                endpoint_id: endpoint_match.as_ref().map(|m| m.endpoint_id.clone()),
                adapter: endpoint_match.as_ref().map(|m| m.adapter.clone()),
                app_policy_legacy: legacy_policy,
                detail: format!(
                    "Web Agent '{}' lacks MITM authorization; passthrough request",
                    resolved.stable_key()
                ),
                trace: vec![TraceStep {
                    rule_id: "web-agent-mitm-guard".to_string(),
                    name: "Web Agent MITM guard".to_string(),
                    matched: true,
                    note: "mitm_authorized=false prevents gateway inspection/enhancement"
                        .to_string(),
                }],
                ..PolicyDecision::empty(PolicyPhase::Request)
            };
        }
        let evaluator = PolicyEvaluator::new(&snap.bypass, &snap.rules, snap.providers.as_deref())
            .with_traffic_mode(mode);
        let frozen = evaluator.freeze(now_unix());
        let input = EvaluateInput::request(
            effective_app,
            host,
            port,
            endpoint_match.as_ref(),
            method,
            path,
            original_model,
            ingress_mode,
        )
        .with_frozen(&frozen);
        let mut decision = evaluator.evaluate(&input);
        if mode == GlobalTrafficMode::NormalRouting
            && decision.reason == "unknown_endpoint"
            && let Some((resolved, true)) = &web_resolved
            && crate::site_adapter::supports_protocol_enhancement_with_custom(
                host,
                port,
                method,
                path,
                websocket,
                Some(snap.custom_protocols.as_ref()),
            )
        {
            let legacy_policy = snap
                .bypass
                .application_policy(resolved)
                .as_str()
                .to_string();
            let web_adapter = snap
                .web_targets
                .iter()
                .find(|t| {
                    host_matches_domain(&resolved.web_domain, &t.canonical_host)
                        || t.domains
                            .iter()
                            .any(|d| host_matches_domain(&resolved.web_domain, d))
                })
                .and_then(|t| t.site_adapter_id.clone());
            decision.trace.push(TraceStep {
                rule_id: "web-agent-mitm-authorized".to_string(),
                name: "Web Agent capability route".to_string(),
                matched: true,
                note: "authorized web target with protocol-enhanced SiteAdapter".to_string(),
            });
            return PolicyDecision {
                decision: "keep".to_string(),
                strategy: Strategy::Keep,
                reason: "web_agent_mitm_authorized".to_string(),
                phase: PolicyPhase::Request,
                adapter: web_adapter.or(decision.adapter),
                app_policy_legacy: legacy_policy,
                detail: format!(
                    "Authorized Web Agent '{}' routed for compatible gateway capability loop",
                    resolved.stable_key()
                ),
                ..decision
            };
        }
        decision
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
    #[serde(default)]
    pub web_domain: String,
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
            web_domain: app.web_domain.clone(),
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
            web_domain: self.web_domain.clone(),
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

    #[test]
    fn traffic_mode_hot_toggle_respects_all_three_modes() {
        let mut rules = OrderedRuleStore::new();
        rules
            .set_default_action(qioqio_contract::RuleAction::Route {
                model: "custom-route".into(),
                provider: "mock".into(),
                fallback_provider: None,
            })
            .unwrap();
        let plane = PolicyPlane::new(BypassConfig::empty(), rules, EndpointRegistry::builtin());

        // Normal -> route
        let d_normal = plane.request_decision(
            &AppIdentity::default(),
            "api.openai.com",
            443,
            "POST",
            "/v1/responses",
            false,
            IngressMode::SystemProxy,
        );
        assert_eq!(d_normal.decision, "route");

        // LlmPassthrough -> keep (no rewrite)
        plane.set_traffic_mode(GlobalTrafficMode::LlmPassthrough);
        let d_pt = plane.request_decision(
            &AppIdentity::default(),
            "api.openai.com",
            443,
            "POST",
            "/v1/responses",
            false,
            IngressMode::SystemProxy,
        );
        assert_eq!(d_pt.decision, "keep");
        assert_eq!(d_pt.reason, "global_llm_passthrough");

        // FullBypass -> bypass pre-TLS (to_gateway = false)
        plane.set_traffic_mode(GlobalTrafficMode::FullBypass);
        let d_fb = plane.pre_tls_decision(
            &AppIdentity::default(),
            "api.openai.com",
            443,
            IngressMode::SystemProxy,
        );
        assert_eq!(d_fb.decision, "bypass");
        assert!(!d_fb.to_gateway());

        // Normal -> restored
        plane.set_traffic_mode(GlobalTrafficMode::NormalRouting);
        let d_back = plane.request_decision(
            &AppIdentity::default(),
            "api.openai.com",
            443,
            "POST",
            "/v1/responses",
            false,
            IngressMode::SystemProxy,
        );
        assert_eq!(d_back.decision, "route");
    }

    #[test]
    fn web_targets_separate_sites_in_same_browser_merge_across_browsers_and_guard_mitm() {
        let plane = PolicyPlane::new(
            BypassConfig::empty(),
            OrderedRuleStore::new(),
            EndpointRegistry::builtin(),
        );
        plane.update_web_targets(vec![
            RegisteredWebTarget {
                canonical_host: "chatgpt.com".into(),
                name: "ChatGPT Web".into(),
                domains: vec!["chatgpt.com".into(), "api.openai.com".into()],
                mitm_authorized: false,
                site_adapter_id: Some("chatgpt_web".into()),
            },
            RegisteredWebTarget {
                canonical_host: "claude.ai".into(),
                name: "Claude Web".into(),
                domains: vec!["claude.ai".into(), "api.anthropic.com".into()],
                mitm_authorized: true,
                site_adapter_id: Some("claude_web".into()),
            },
        ]);

        let chrome = AppIdentity {
            name: "Google Chrome".into(),
            bundle_id: "com.google.Chrome".into(),
            executable: "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome".into(),
            source: AttributionSource::SocketAttribution,
            confidence: AttributionConfidence::BestEffort,
            ..AppIdentity::default()
        };
        let safari = AppIdentity {
            name: "Safari".into(),
            bundle_id: "com.apple.Safari".into(),
            executable: "/Applications/Safari.app/Contents/MacOS/Safari".into(),
            source: AttributionSource::SocketAttribution,
            confidence: AttributionConfidence::BestEffort,
            ..AppIdentity::default()
        };

        // 同一 Chrome 中不同 Web Agent 分别归因
        let (c_gpt, gpt_mitm) = plane
            .resolve_web_identity(&chrome, "chatgpt.com", None, None, Some("chrome"))
            .unwrap();
        let (c_claude, claude_mitm) = plane
            .resolve_web_identity(&chrome, "claude.ai", None, None, Some("chrome"))
            .unwrap();
        assert_eq!(c_gpt.stable_key(), "web:chatgpt.com");
        assert_eq!(c_claude.stable_key(), "web:claude.ai");
        assert!(!gpt_mitm);
        assert!(claude_mitm);

        // 不同浏览器访问同一站点合并为同一个稳定站点身份
        let (s_gpt, _) = plane
            .resolve_web_identity(&safari, "chatgpt.com", None, None, Some("safari"))
            .unwrap();
        assert_eq!(s_gpt.stable_key(), c_gpt.stable_key());

        // 注册但未授权 MITM 的 Web Agent 不允许对 api.openai.com 自动执行 MITM
        let pre = plane.pre_tls_decision(&chrome, "api.openai.com", 443, IngressMode::SystemProxy);
        assert_eq!(pre.decision, "passthrough");
        assert_eq!(pre.reason, "web_agent_mitm_not_authorized");

        // CLI 工具（如 Claude Code）绝不会被浏览器规则劫持
        let cli = AppIdentity {
            name: "claude".into(),
            executable: "/opt/homebrew/bin/claude".into(),
            source: AttributionSource::CliWrapper,
            confidence: AttributionConfidence::Authoritative,
            ..AppIdentity::default()
        };
        assert!(
            plane
                .resolve_web_identity(&cli, "api.anthropic.com", None, None, None)
                .is_none()
        );

        // Authorized registered Web Agent without built-in endpoint (DeepSeek Web) gets MITM & capability keep route,
        // while non-chat static settings remain passthrough and GlobalBypass/FullBypass strictly override!
        let mut ds_targets = plane.snapshot().web_targets.as_ref().clone();
        ds_targets.push(RegisteredWebTarget {
            canonical_host: "chat.deepseek.com".into(),
            name: "DeepSeek Web".into(),
            domains: vec!["chat.deepseek.com".into()],
            mitm_authorized: true,
            site_adapter_id: Some("deepseek_web".into()),
        });
        plane.update_web_targets(ds_targets);

        let ds_pre =
            plane.pre_tls_decision(&chrome, "chat.deepseek.com", 443, IngressMode::SystemProxy);
        assert_eq!(ds_pre.decision, "keep");
        assert!(ds_pre.to_gateway());
        assert_eq!(ds_pre.reason, "web_agent_mitm_authorized");

        let ds_chat = plane.request_decision_with_model(
            &chrome,
            "chat.deepseek.com",
            443,
            "POST",
            "/api/v0/chat/completion",
            false,
            "",
            IngressMode::SystemProxy,
        );
        assert_eq!(ds_chat.decision, "keep");
        assert!(ds_chat.to_gateway());
        assert_eq!(ds_chat.reason, "web_agent_mitm_authorized");

        let ds_static = plane.request_decision_with_model(
            &chrome,
            "chat.deepseek.com",
            443,
            "GET",
            "/api/v0/client/settings",
            false,
            "",
            IngressMode::SystemProxy,
        );
        assert_eq!(ds_static.decision, "passthrough");
        assert!(!ds_static.to_gateway());

        // Registered WITHOUT MITM authorization stays strictly passthrough even on known endpoints
        let req_unauth = plane.request_decision_with_model(
            &chrome,
            "api.openai.com",
            443,
            "POST",
            "/v1/chat/completions",
            false,
            "gpt-4o",
            IngressMode::SystemProxy,
        );
        assert_eq!(req_unauth.decision, "passthrough");
        assert_eq!(req_unauth.reason, "web_agent_mitm_not_authorized");
    }
}
