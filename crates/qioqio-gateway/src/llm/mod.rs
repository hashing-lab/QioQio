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

use std::sync::Mutex;

use qioqio_contract::{FallbackInfo, PolicyDecision};
use qioqio_policy::{AppIdentity, ChooseInput, ModelSelectionStrategy, SelectionSource};

use crate::authority::Authority;
use crate::policy::PolicyPlane;

pub use keys::{KeyResolver, store_provider_key};
pub use protocol::{
    AdapterKind, LlmError, UsageAccumulator, adapter_kind_for, adapter_kind_or_error,
};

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
    /// 模型来源词（rule|manual|session|application|endpoint|default）。
    pub model_source: String,
    /// provider base_url 的 authority（含端口）。
    pub authority: Authority,
    /// base_url 是 https？
    pub use_tls: bool,
    /// base_url 携带的路径前缀（无尾斜杠；可为空）。
    pub base_path: String,
    /// `Authorization` 头完整值；`None` = provider 未存密钥（原 Authorization
    /// 仍然剥离——宁可 401 也不泄凭据）。
    pub authorization: Option<String>,
    /// 已在解析期发生的 fallback（请求级只此一次，提交后不再重试）。
    pub fallback: Option<FallbackInfo>,
}

/// LLM 网关（数据面；daemon 装配进 [`crate::MitmDeps`]）。
pub struct LlmGateway {
    keys: KeyResolver,
    selection: Mutex<ModelSelectionStrategy>,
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
        }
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
            let mut selection = self.selection.lock().expect("model selection lock");
            let chosen = selection.choose(&ChooseInput {
                endpoint_id: decision.endpoint_id.as_deref().unwrap_or(""),
                application_key: &identity.stable_key(),
                session_id,
                manual: None,
            });
            model = chosen.model;
            model_source = selection_source_word(chosen.source);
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
        let authorization = match self.keys.bearer_for(provider) {
            Ok(bearer) => bearer,
            Err(err) => {
                return RouteOutcome::DegradeKeep {
                    detail: format!("provider key unavailable: {err}; degraded to keep"),
                };
            }
        };
        RouteOutcome::Route(Box::new(RoutePlan {
            provider: provider.to_string(),
            model,
            model_source,
            authority,
            use_tls,
            base_path,
            authorization,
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
fn parse_base_url(base_url: &str) -> Result<(Authority, bool, String), String> {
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
        assert_eq!(plan.authorization.as_deref(), Some("Bearer sk-mock"));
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
    fn plan_gemini_adapter_is_explicitly_unsupported() {
        let plane = plane_with_provider("http://127.0.0.1:9", "mock");
        let decision = route_decision("mock", "m", "gemini");
        let outcome = gateway().plan(&plane, &decision, &identity(), "");
        let RouteOutcome::Unsupported { detail } = outcome else {
            panic!("gemini must be explicitly unsupported, got {outcome:?}");
        };
        assert!(detail.contains("gemini"), "{detail}");
        assert!(
            detail.contains("no gateway adapter"),
            "must not pretend to be OpenAI-compatible: {detail}"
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
