//! LLM Gateway：keep/route 策略到上游提交的桥（route-time only，ARCH §7）。
//!
//! - [`protocol`]：三协议 codec（Anthropic Messages / OpenAI Chat /
//!   OpenAI Responses；OpenAI-compatible 共用 chat codec）。
//! - [`keys`]：provider key 引用（经 platform Keychain 抽象；测试注入 fake）。
//! - [`LlmGateway::plan`]：在请求提交上游**之前**解析 route 目标
//!   （provider/模型/密钥/fallback）；一旦提交，绝不重试或改指其他
//!   provider（fallback 只存在于解析期）。
//!
//! 解析失败全部 fail-safe 降级 keep（观察不改写）：未知 provider、
//! base_url 非法、keychain 失败——绝不静默换 provider 或编造密钥。

pub mod keys;
pub mod protocol;

use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};

use qioqio_contract::{FallbackInfo, PolicyDecision, ProviderProtocol};
use qioqio_policy::{AppIdentity, ChooseInput, ModelSelectionStrategy, SelectionSource};

use crate::authority::Authority;
use crate::policy::PolicyPlane;

pub use keys::{KeyResolver, store_provider_key};
pub use protocol::{
    AdapterKind, LlmError, UsageAccumulator, adapter_kind_for, adapter_kind_or_error,
};

/// 动态运行期路由解析回调（由 daemon 装配 `RoutingStore` / `ModelCatalogStore` / `SubscriptionStore`）。
pub trait LiveRouteResolver: Send + Sync {
    /// 解析 `group:<id>`、Intent Routing、Model Catalog 映射与官方订阅凭据；返回 `None` 时回退到静态 provider 规划。
    fn resolve_route<'a>(
        &'a self,
        plane: &'a PolicyPlane,
        decision: &'a PolicyDecision,
        identity: &'a AppIdentity,
        session_id: &'a str,
        requested_model: Option<&'a str>,
    ) -> Pin<Box<dyn Future<Output = Option<RouteOutcome>> + Send + 'a>>;

    /// 上游提交结果反馈（更新熔断器状态与运行期健康/延迟快照）。
    fn on_upstream_result(
        &self,
        _provider: &str,
        _group_id: Option<&str>,
        _account_id: Option<&str>,
        _status: Option<u16>,
        _latency_ms: f64,
        _transport_err: bool,
    ) {
    }
}

/// route 解析结果（提交上游前的最终计划）。
#[derive(Debug, Clone)]
pub enum RouteOutcome {
    /// keep / passthrough：原样转发（观察不改写）。
    Keep,
    /// 改写 model + 重定向到 provider base_url（Authorization 由 provider
    /// key 注入；原 Authorization 一律剥离——绝不能把 origin 凭据带给
    /// 其他 host）。
    Route(Box<RoutePlan>),
    /// 适配器只识别不支持（gemini 等）→ 显式 501。
    Unsupported { detail: String },
    /// route 不可安全执行 → 降级 keep（附原因）。
    DegradeKeep { detail: String },
}

/// 一个可提交的 route 计划。
#[derive(Debug, Clone)]
pub struct RoutePlan {
    pub provider: String,
    pub model: String,
    /// 模型来源词（rule|manual|session|application|endpoint|default|group）。
    pub model_source: String,
    /// provider base_url 的 authority（含端口）。
    pub authority: Authority,
    /// base_url 是 https？
    pub use_tls: bool,
    /// base_url 携带的路径前缀（无尾斜杠；可为空）。
    pub base_path: String,
    /// `Authorization` 头完整值；`None` = 不注入 Bearer（如 Anthropic `x-api-key` 或未存密钥）。
    pub authorization: Option<String>,
    /// 自定义 API Key 请求头（如 Anthropic 协议 `("x-api-key", key)`）。
    pub api_key_header: Option<(String, String)>,
    /// Anthropic 协议版本头默认值（如 `"2023-06-01"`，若原请求缺失则补齐）。
    pub anthropic_version: Option<String>,
    /// 若来自 Routing Group，记录所属 `group_id` 供熔断器按组归因。
    pub routing_group_id: Option<String>,
    /// 若使用官方订阅账号，记录 `account_id` 供健康度跟踪。
    pub account_id: Option<String>,
    /// 已在解析期发生的 fallback（请求级只此一次，提交后不再重试）。
    pub fallback: Option<FallbackInfo>,
}

/// LLM 网关（数据面；daemon 装配进 [`crate::MitmDeps`]）。
pub struct LlmGateway {
    keys: KeyResolver,
    selection: Mutex<ModelSelectionStrategy>,
    live_resolver: Option<Arc<dyn LiveRouteResolver>>,
}

impl std::fmt::Debug for LlmGateway {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // 绝不打印任何密钥材料。
        f.debug_struct("LlmGateway").finish_non_exhaustive()
    }
}

impl LlmGateway {
    pub fn new(keys: KeyResolver) -> Self {
        Self {
            keys,
            selection: Mutex::new(ModelSelectionStrategy::builtin()),
            live_resolver: None,
        }
    }

    /// 注入运行期动态路由解析器（`RoutingStore` + `ModelCatalogStore` + `SubscriptionStore`）。
    #[must_use]
    pub fn with_live_resolver(mut self, resolver: Arc<dyn LiveRouteResolver>) -> Self {
        self.live_resolver = Some(resolver);
        self
    }

    /// 替换模型选择配置（models.json 快照恢复路径）。
    #[must_use]
    pub fn with_selection(mut self, selection: ModelSelectionStrategy) -> Self {
        self.selection = Mutex::new(selection);
        self
    }

    /// 运行期原子更新模型选择配置（PUT /api/models 热生效）。
    pub fn update_selection(&self, selection: ModelSelectionStrategy) {
        *self.selection.lock().expect("model selection lock") = selection;
    }

    /// 只读访问 KeyResolver（供运行期动态路由解析器复用）。
    #[must_use]
    pub fn keys(&self) -> &KeyResolver {
        &self.keys
    }

    /// 从 `ModelSelectionStrategy` 按优先级挑选模型与来源词。
    #[must_use]
    pub fn choose_model(
        &self,
        endpoint_id: &str,
        application_key: &str,
        session_id: &str,
    ) -> (String, String) {
        let mut selection = self.selection.lock().expect("model selection lock");
        let chosen = selection.choose(&ChooseInput {
            endpoint_id,
            application_key,
            session_id,
            manual: None,
        });
        (chosen.model, selection_source_word(chosen.source))
    }

    /// 异步提交前解析：优先交由运行期 `LiveRouteResolver`（Routing Group / Intent / Model Catalog / Subscription），未命中时回退静态规划。
    pub async fn plan_async(
        &self,
        plane: &PolicyPlane,
        decision: &PolicyDecision,
        identity: &AppIdentity,
        session_id: &str,
        requested_model: Option<&str>,
    ) -> RouteOutcome {
        if decision.decision != "route" {
            return RouteOutcome::Keep;
        }
        if let Some(resolver) = self.live_resolver.as_ref()
            && let Some(outcome) = resolver
                .resolve_route(plane, decision, identity, session_id, requested_model)
                .await
        {
            return outcome;
        }
        self.plan(plane, decision, identity, session_id)
    }

    /// 向上游请求结束后上报结果给动态路由熔断器与健康跟踪器。
    pub fn on_upstream_result(
        &self,
        plan: &RoutePlan,
        status: Option<u16>,
        latency_ms: f64,
        transport_err: bool,
    ) {
        if let Some(resolver) = self.live_resolver.as_ref() {
            resolver.on_upstream_result(
                &plan.provider,
                plan.routing_group_id.as_deref(),
                plan.account_id.as_deref(),
                status,
                latency_ms,
                transport_err,
            );
        }
    }

    /// 提交前解析（route-time only）。
    ///
    /// `session_id`：archive 语义 = launch_session_id 或连接 id（会话亲和）。
    #[must_use]
    pub fn plan(
        &self,
        plane: &PolicyPlane,
        decision: &PolicyDecision,
        identity: &AppIdentity,
        session_id: &str,
    ) -> RouteOutcome {
        if decision.decision != "route" {
            return RouteOutcome::Keep;
        }
        // 适配器必须有网关实现：gemini 等 → 显式 Unsupported（绝不伪装）。
        let adapter = decision.adapter.as_deref().unwrap_or("");
        let kind = match adapter_kind_or_error(adapter) {
            Ok(kind) => kind,
            Err(err) => {
                return RouteOutcome::Unsupported {
                    detail: err.to_string(),
                };
            }
        };
        let _ = kind; // 请求体改写由调用方按 adapter_kind_for 执行。

        // 模型：rule 模型优先；空 → model_selection（manual > session >
        // application > endpoint > default，archive llm_interceptor 语义）。
        let mut model_source = "rule".to_string();
        let mut model = decision.actual_model.clone().unwrap_or_default();
        if model.is_empty() {
            let (chosen_model, chosen_source) = self.choose_model(
                decision.endpoint_id.as_deref().unwrap_or(""),
                &identity.stable_key(),
                session_id,
            );
            model = chosen_model;
            model_source = chosen_source;
        }

        let Some(provider) = decision.provider.as_deref().filter(|p| !p.is_empty()) else {
            return RouteOutcome::DegradeKeep {
                detail: "route without provider degraded to keep".to_string(),
            };
        };
        let providers = plane.providers();
        let Some(meta) = providers
            .as_deref()
            .and_then(|registry| registry.get(provider))
        else {
            return RouteOutcome::DegradeKeep {
                detail: format!("route provider '{provider}' not in registry; degraded to keep"),
            };
        };
        let (authority, use_tls, base_path) = match parse_base_url(&meta.base_url) {
            Ok(parts) => parts,
            Err(detail) => {
                return RouteOutcome::DegradeKeep {
                    detail: format!("provider base_url invalid: {detail}"),
                };
            }
        };
        // Keychain 失败 → fail-safe keep（不改写、不换 provider）。
        let (authorization, api_key_header, anthropic_version) = match meta.protocol {
            ProviderProtocol::Anthropic => match self.keys.raw_key_for(provider) {
                Ok(raw) => (
                    None,
                    raw.map(|k| ("x-api-key".to_string(), k)),
                    Some("2023-06-01".to_string()),
                ),
                Err(err) => {
                    return RouteOutcome::DegradeKeep {
                        detail: format!("provider key unavailable: {err}; degraded to keep"),
                    };
                }
            },
            ProviderProtocol::Gemini => match self.keys.raw_key_for(provider) {
                Ok(raw) => (None, raw.map(|k| ("x-goog-api-key".to_string(), k)), None),
                Err(err) => {
                    return RouteOutcome::DegradeKeep {
                        detail: format!("provider key unavailable: {err}; degraded to keep"),
                    };
                }
            },
            _ => match self.keys.bearer_for(provider) {
                Ok(bearer) => (bearer, None, None),
                Err(err) => {
                    return RouteOutcome::DegradeKeep {
                        detail: format!("provider key unavailable: {err}; degraded to keep"),
                    };
                }
            },
        };
        RouteOutcome::Route(Box::new(RoutePlan {
            provider: provider.to_string(),
            model,
            model_source,
            authority,
            use_tls,
            base_path,
            authorization,
            api_key_header,
            anthropic_version,
            routing_group_id: None,
            account_id: None,
            fallback: decision.fallback.clone(),
        }))
    }
}

/// `SelectionSource` → 元数据词。
#[must_use]
pub fn selection_source_word(source: SelectionSource) -> String {
    match source {
        SelectionSource::Manual => "manual".to_string(),
        SelectionSource::Session => "session".to_string(),
        SelectionSource::Application => "application".to_string(),
        SelectionSource::Endpoint => "endpoint".to_string(),
        SelectionSource::Default => "default".to_string(),
    }
}

/// 解析 provider base_url：`http(s)://host[:port][/base-path]`。
///
/// # Errors
/// 非 http(s) scheme 或 authority 非法（返回说明文本）。
pub fn parse_base_url(base_url: &str) -> Result<(Authority, bool, String), String> {
    let (scheme, rest) = base_url
        .split_once("://")
        .ok_or_else(|| format!("missing scheme in {base_url:?}"))?;
    let use_tls = match scheme {
        "https" => true,
        "http" => false,
        other => return Err(format!("unsupported scheme {other:?}")),
    };
    let (host_part, base_path) = match rest.find('/') {
        Some(pos) => (&rest[..pos], rest[pos..].trim_end_matches('/').to_string()),
        None => (rest, String::new()),
    };
    let default_port = if use_tls { 443 } else { 80 };
    let authority = Authority::parse(host_part, default_port)
        .map_err(|err| format!("bad authority {host_part:?}: {err}"))?;
    Ok((authority, use_tls, base_path))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::llm::keys::KeyResolver;
    use qioqio_contract::{ProviderHealth, ProviderProtocol, RuleAction};
    use qioqio_platform::keychain::FakeKeychain;
    use qioqio_policy::{
        BypassConfig, EndpointRegistry, OrderedRuleStore, ProviderMeta, ProviderRegistry,
    };

    fn plane_with_provider(base_url: &str, provider_id: &str) -> PolicyPlane {
        let mut registry = ProviderRegistry::empty();
        registry
            .upsert(ProviderMeta {
                id: provider_id.to_string(),
                name: provider_id.to_string(),
                base_url: base_url.to_string(),
                protocol: ProviderProtocol::Anthropic,
                hosts: vec![],
                enabled: true,
                local: false,
                health: ProviderHealth::Ok,
                ..ProviderMeta::default()
            })
            .unwrap();
        PolicyPlane::new(
            BypassConfig::empty(),
            OrderedRuleStore::new(),
            EndpointRegistry::builtin(),
        )
        .with_providers(registry)
    }

    fn route_decision(provider: &str, model: &str, endpoint_adapter: &str) -> PolicyDecision {
        let mut decision = PolicyDecision::empty(qioqio_contract::PolicyPhase::Request);
        decision.decision = "route".to_string();
        decision.adapter = Some(endpoint_adapter.to_string());
        decision.endpoint_id = Some("ep-1".to_string());
        decision.actual_model = if model.is_empty() {
            None
        } else {
            Some(model.to_string())
        };
        decision.provider = Some(provider.to_string());
        decision.strategy = qioqio_contract::Strategy::Route {
            model: model.to_string(),
            provider: provider.to_string(),
            fallback_provider: None,
        };
        decision
    }

    fn gateway() -> LlmGateway {
        let fake = FakeKeychain::new();
        store_provider_key(&fake, "mock", "sk-mock").unwrap();
        LlmGateway::new(KeyResolver::new(std::sync::Arc::new(fake)))
    }

    fn identity() -> AppIdentity {
        AppIdentity {
            name: "claude".to_string(),
            ..AppIdentity::default()
        }
    }

    #[test]
    fn plan_keeps_non_route_decisions() {
        let plane = plane_with_provider("http://127.0.0.1:9", "mock");
        let mut decision = route_decision("mock", "m", "anthropic_messages");
        decision.decision = "keep".to_string();
        let outcome = gateway().plan(&plane, &decision, &identity(), "s1");
        assert!(matches!(outcome, RouteOutcome::Keep));
    }

    #[test]
    fn plan_route_resolves_provider_url_tls_and_key() {
        let plane = plane_with_provider("https://api.provider.example:8443/v1", "mock");
        let decision = route_decision("mock", "mock-strong", "anthropic_messages");
        let outcome = gateway().plan(&plane, &decision, &identity(), "s1");
        let RouteOutcome::Route(plan) = outcome else {
            panic!("expected route, got {outcome:?}");
        };
        assert_eq!(
            (plan.authority.host(), plan.authority.port()),
            ("api.provider.example", 8443)
        );
        assert!(plan.use_tls);
        assert_eq!(plan.base_path, "/v1");
        assert_eq!(plan.model, "mock-strong");
        assert_eq!(plan.model_source, "rule");
        assert!(plan.authorization.is_none());
        assert_eq!(
            plan.api_key_header,
            Some(("x-api-key".to_string(), "sk-mock".to_string()))
        );
        assert_eq!(plan.anthropic_version.as_deref(), Some("2023-06-01"));
    }

    #[test]
    fn plan_openai_provider_uses_bearer_auth() {
        let mut registry = ProviderRegistry::empty();
        registry
            .upsert(ProviderMeta {
                id: "openai-p".to_string(),
                name: "OpenAI".to_string(),
                base_url: "https://api.openai.com/v1".to_string(),
                protocol: ProviderProtocol::OpenaiChat,
                hosts: vec![],
                enabled: true,
                local: false,
                health: ProviderHealth::Ok,
                ..ProviderMeta::default()
            })
            .unwrap();
        let plane = PolicyPlane::new(
            BypassConfig::empty(),
            OrderedRuleStore::new(),
            EndpointRegistry::builtin(),
        )
        .with_providers(registry);
        let fake = FakeKeychain::new();
        store_provider_key(&fake, "openai-p", "sk-oa-1").unwrap();
        let gw = LlmGateway::new(KeyResolver::new(std::sync::Arc::new(fake)));
        let decision = route_decision("openai-p", "gpt-4o", "openai_chat");
        let RouteOutcome::Route(plan) = gw.plan(&plane, &decision, &identity(), "s1") else {
            panic!("expected route");
        };
        assert_eq!(plan.authorization.as_deref(), Some("Bearer sk-oa-1"));
        assert!(plan.api_key_header.is_none());
        assert!(plan.anthropic_version.is_none());
    }

    #[test]
    fn plan_empty_model_falls_to_selection_with_session_affinity() {
        let plane = plane_with_provider("http://127.0.0.1:9", "mock");
        let decision = route_decision("mock", "", "anthropic_messages");
        let gw = gateway();
        // 第一次：endpoint 层（builtin models.json：ep-1 未配置 → default mock-fast）。
        let outcome = gw.plan(&plane, &decision, &identity(), "sess-7");
        let RouteOutcome::Route(first) = outcome else {
            panic!("expected route");
        };
        assert!(!first.model.is_empty());
        // 会话亲和：同 session 的第二次选择 source=session。
        let mut selection = gw.selection.lock().unwrap();
        let second = selection.choose(&ChooseInput {
            endpoint_id: "openai-responses",
            application_key: "",
            session_id: "sess-7",
            manual: None,
        });
        assert_eq!(second.source, SelectionSource::Session);
    }

    #[test]
    fn plan_unknown_adapter_is_explicitly_unsupported() {
        let plane = plane_with_provider("http://127.0.0.1:9", "mock");
        let decision = route_decision("mock", "m", "unknown_vendor");
        let outcome = gateway().plan(&plane, &decision, &identity(), "");
        let RouteOutcome::Unsupported { detail } = outcome else {
            panic!("unknown adapter must be explicitly unsupported, got {outcome:?}");
        };
        assert!(detail.contains("unknown_vendor"), "{detail}");
        assert!(
            detail.contains("no gateway adapter"),
            "must not pretend to be OpenAI-compatible: {detail}"
        );
    }

    #[test]
    fn plan_gemini_route_resolves_x_goog_api_key() {
        let mut registry = ProviderRegistry::empty();
        registry
            .upsert(ProviderMeta {
                id: "google-gemini".to_string(),
                name: "Gemini".to_string(),
                base_url: "https://generativelanguage.googleapis.com".to_string(),
                protocol: ProviderProtocol::Gemini,
                hosts: vec![],
                enabled: true,
                local: false,
                health: ProviderHealth::Ok,
                ..ProviderMeta::default()
            })
            .unwrap();
        let plane = PolicyPlane::new(
            BypassConfig::empty(),
            OrderedRuleStore::new(),
            EndpointRegistry::builtin(),
        )
        .with_providers(registry);
        let fake = FakeKeychain::new();
        store_provider_key(&fake, "google-gemini", "AIza-test-key").unwrap();
        let gw = LlmGateway::new(KeyResolver::new(std::sync::Arc::new(fake)));

        let decision = route_decision("google-gemini", "gemini-2.5-pro", "gemini");
        let RouteOutcome::Route(plan) = gw.plan(&plane, &decision, &identity(), "") else {
            panic!("expected Gemini RoutePlan");
        };
        assert_eq!(plan.model, "gemini-2.5-pro");
        assert!(plan.authorization.is_none());
        assert_eq!(
            plan.api_key_header,
            Some(("x-goog-api-key".to_string(), "AIza-test-key".to_string()))
        );
    }

    #[test]
    fn plan_unknown_provider_degrades_to_keep() {
        let plane = plane_with_provider("http://127.0.0.1:9", "mock");
        let decision = route_decision("ghost", "m", "anthropic_messages");
        let outcome = gateway().plan(&plane, &decision, &identity(), "");
        let RouteOutcome::DegradeKeep { detail } = outcome else {
            panic!("expected degrade keep, got {outcome:?}");
        };
        assert!(detail.contains("ghost"), "{detail}");
    }

    #[test]
    fn plan_invalid_base_url_degrades_to_keep() {
        let plane = plane_with_provider("ftp://nope.example", "mock");
        let decision = route_decision("mock", "m", "anthropic_messages");
        let outcome = gateway().plan(&plane, &decision, &identity(), "");
        assert!(matches!(outcome, RouteOutcome::DegradeKeep { .. }));
    }

    #[test]
    fn plan_keychain_failure_degrades_to_keep() {
        struct Failing;
        impl qioqio_platform::keychain::KeychainBackend for Failing {
            fn save(
                &self,
                _: &qioqio_platform::keychain::KeyRef,
                _: &qioqio_platform::keychain::SecretString,
            ) -> qioqio_platform::Result<()> {
                Err(qioqio_platform::PlatformError::Keychain("down".into()))
            }
            fn load(
                &self,
                _: &qioqio_platform::keychain::KeyRef,
            ) -> qioqio_platform::Result<Option<qioqio_platform::keychain::SecretString>>
            {
                Err(qioqio_platform::PlatformError::Keychain("down".into()))
            }
            fn delete(
                &self,
                _: &qioqio_platform::keychain::KeyRef,
            ) -> qioqio_platform::Result<bool> {
                Err(qioqio_platform::PlatformError::Keychain("down".into()))
            }
            fn exists(
                &self,
                _: &qioqio_platform::keychain::KeyRef,
            ) -> qioqio_platform::Result<bool> {
                Err(qioqio_platform::PlatformError::Keychain("down".into()))
            }
        }
        let plane = plane_with_provider("http://127.0.0.1:9", "mock");
        let decision = route_decision("mock", "m", "anthropic_messages");
        let gw = LlmGateway::new(KeyResolver::new(std::sync::Arc::new(Failing)));
        let outcome = gw.plan(&plane, &decision, &identity(), "");
        let RouteOutcome::DegradeKeep { detail } = outcome else {
            panic!("keychain failure must degrade to keep, got {outcome:?}");
        };
        assert!(detail.contains("key unavailable"), "{detail}");
    }

    #[test]
    fn plan_route_without_provider_degrades() {
        let plane = plane_with_provider("http://127.0.0.1:9", "mock");
        let mut decision = route_decision("", "m", "anthropic_messages");
        decision.provider = None;
        let outcome = gateway().plan(&plane, &decision, &identity(), "");
        assert!(matches!(outcome, RouteOutcome::DegradeKeep { .. }));
    }

    #[test]
    fn fallback_info_is_carried_into_plan() {
        let plane = plane_with_provider("http://127.0.0.1:9", "mock");
        let mut decision = route_decision("mock", "m", "anthropic_messages");
        decision.fallback = Some(FallbackInfo {
            from: "primary".to_string(),
            to: "mock".to_string(),
            reason: "provider_unavailable:down".to_string(),
        });
        let outcome = gateway().plan(&plane, &decision, &identity(), "");
        let RouteOutcome::Route(plan) = outcome else {
            panic!("expected route");
        };
        assert_eq!(
            plan.fallback.map(|f| f.to),
            Some("mock".to_string()),
            "fallback 只发生在提交前，随计划携带"
        );
        let _ = RuleAction::Keep; // 引用保持契约可见。
    }

    #[test]
    fn base_url_shapes() {
        let (authority, tls, path) = parse_base_url("http://127.0.0.1:8787").unwrap();
        assert_eq!(
            (authority.host(), authority.port(), tls, path.as_str()),
            ("127.0.0.1", 8787, false, "")
        );
        let (authority, tls, path) = parse_base_url("https://api.example.com/v1/").unwrap();
        assert_eq!(
            (authority.host(), authority.port(), tls, path.as_str()),
            ("api.example.com", 443, true, "/v1")
        );
        assert!(parse_base_url("api.example.com").is_err());
        assert!(parse_base_url("unix:///tmp/sock").is_err());
    }
}
