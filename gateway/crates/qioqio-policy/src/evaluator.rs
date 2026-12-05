//! 唯一 canonical PolicyEvaluator（契约 §2；ARCH §6）。
//!
//! 单一实现、单一输出，同时服务 pre-TLS（CONNECT）与 request（HTTP/WS）
//! 两阶段；Control API 的 dry-run 与数据面走同一实现。任何其他模块不得
//! 自行产生最终决策。
//!
//! 评估顺序（对齐已验证的 MVP 优先级）：
//!   1. pre-TLS 硬门禁：global bypass host → bypass
//!   2. 应用级 bypass（bypass_all）→ bypass（仅环境受控入口可落地，
//!      否则如实降级 passthrough）
//!   3. endpoint bypass：pre-TLS 仅 host-only；request 阶段 host+path
//!   4. 未知 endpoint → passthrough
//!   5. 应用级 bypass_llm（已知 endpoint）→ bypass / 降级 passthrough
//!   6. unsupported adapter / 预检不兼容 → passthrough（明确 reason）
//!   7. 有序规则（custom 按 order，agent 规则，model 匹配仅 request）
//!   8. default 规则 → keep（首次接触默认，ARCH §9）

use qioqio_contract::{
    DryRunInput, DryRunPhases, DryRunResponse, FallbackInfo, GlobalTrafficMode, IngressMode,
    PolicyDecision, Strategy, StrategyKind, TraceStep,
};

use crate::bypass::{
    BYPASS_UNAVAILABLE_NOTE, BYPASS_UNAVAILABLE_REASON, BypassConfig, application_bypass_available,
};
use crate::endpoints::{EndpointMatch, EndpointRegistry, EndpointRule};
use crate::error::PolicyError;
use crate::identity::AppIdentity;
use crate::providers::ProviderRegistry;
use crate::rules::{FrozenPolicy, OrderedRuleStore, RoutingRule, RulePatch, RuleUpdate};

use qioqio_contract::PolicyPhase as ContractPhase;

/// 评估输入（全部为冻结值；评估期间不读文件/进程/网络）。
pub struct EvaluateInput<'a> {
    pub app: &'a AppIdentity,
    pub host: &'a str,
    pub port: u16,
    pub phase: ContractPhase,
    /// pre-TLS 阶段的 endpoint 注册表命中。
    pub endpoint_rule: Option<&'a EndpointRule>,
    /// request 阶段的 endpoint 匹配。
    pub endpoint_match: Option<&'a EndpointMatch>,
    pub method: &'a str,
    pub path: &'a str,
    pub websocket: bool,
    pub original_model: &'a str,
    /// 预检不兼容说明（如 `unsupported_websocket_subprotocol`）。
    pub unsupported: &'a str,
    pub ingress_mode: IngressMode,
    /// 请求开始时冻结的规则快照；None 时使用存储当前值（dry-run）。
    pub frozen: Option<&'a FrozenPolicy>,
}

impl<'a> EvaluateInput<'a> {
    /// pre-TLS（CONNECT）输入。
    pub fn connect(
        app: &'a AppIdentity,
        host: &'a str,
        port: u16,
        endpoint_rule: Option<&'a EndpointRule>,
        ingress_mode: IngressMode,
    ) -> Self {
        Self {
            app,
            host,
            port,
            phase: ContractPhase::PreTls,
            endpoint_rule,
            endpoint_match: None,
            method: "",
            path: "",
            websocket: false,
            original_model: "",
            unsupported: "",
            ingress_mode,
            frozen: None,
        }
    }

    /// request 阶段输入。
    #[allow(clippy::too_many_arguments)]
    pub fn request(
        app: &'a AppIdentity,
        host: &'a str,
        port: u16,
        endpoint_match: Option<&'a EndpointMatch>,
        method: &'a str,
        path: &'a str,
        original_model: &'a str,
        ingress_mode: IngressMode,
    ) -> Self {
        Self {
            app,
            host,
            port,
            phase: ContractPhase::Request,
            endpoint_rule: None,
            endpoint_match,
            method,
            path,
            websocket: endpoint_match.is_some_and(|m| m.websocket),
            original_model,
            unsupported: "",
            ingress_mode,
            frozen: None,
        }
    }

    /// 附加冻结快照与预检不兼容说明。
    pub fn with_frozen(mut self, frozen: &'a FrozenPolicy) -> Self {
        self.frozen = Some(frozen);
        self
    }

    pub fn with_unsupported(mut self, unsupported: &'a str) -> Self {
        self.unsupported = unsupported;
        self
    }
}

/// canonical 评估器：单一决策实现。
pub struct PolicyEvaluator<'a> {
    bypass: &'a BypassConfig,
    rules: &'a OrderedRuleStore,
    providers: Option<&'a ProviderRegistry>,
    traffic_mode: GlobalTrafficMode,
}

impl<'a> PolicyEvaluator<'a> {
    /// 组装（daemon/CLI 在请求开始时冻结快照后传入）。
    pub fn new(
        bypass: &'a BypassConfig,
        rules: &'a OrderedRuleStore,
        providers: Option<&'a ProviderRegistry>,
    ) -> Self {
        Self {
            bypass,
            rules,
            providers,
            traffic_mode: GlobalTrafficMode::NormalRouting,
        }
    }

    /// 附带全局流量模式（默认 `NormalRouting`）。
    #[must_use]
    pub fn with_traffic_mode(mut self, traffic_mode: GlobalTrafficMode) -> Self {
        self.traffic_mode = traffic_mode;
        self
    }

    /// 附加 provider 解析（contract §4.2：控制面与数据面一致）。
    pub fn with_providers(mut self, providers: &'a ProviderRegistry) -> Self {
        self.providers = Some(providers);
        self
    }

    /// 冻结当前规则快照（请求开始时调用一次）。
    pub fn freeze(&self, now: f64) -> FrozenPolicy {
        self.rules.freeze(now)
    }

    /// 核心评估。返回 canonical [`PolicyDecision`]（trace 随决策返回）。
    pub fn evaluate(&self, input: &EvaluateInput<'_>) -> PolicyDecision {
        let mut trace: Vec<TraceStep> = Vec::new();
        let app = input.app;
        let legacy_policy = self.bypass.application_policy(app);
        let app_strategy = self.bypass.application_strategy(app, self.rules);
        let endpoint_id = input
            .endpoint_match
            .map(|m| m.endpoint_id.as_str())
            .or(input.endpoint_rule.map(|r| r.id.as_str()))
            .unwrap_or("")
            .to_string();
        let adapter = input
            .endpoint_match
            .map(|m| m.adapter.as_str())
            .unwrap_or("")
            .to_string();
        let normalized_host = crate::bypass::normalize_host(input.host);
        let original_model = input.original_model.to_string();

        // 0. 全局完全绕过模式（最高优先级，不改写用户持久化 rules.json）
        if self.traffic_mode == GlobalTrafficMode::FullBypass {
            let note =
                "global traffic mode is full_bypass; bypassing QioQio MITM and content processing"
                    .to_string();
            return hard_gate(
                "global-traffic-mode",
                "Global traffic mode (full_bypass)",
                "bypass",
                "global_full_bypass",
                note,
                input,
                &endpoint_id,
                &adapter,
                &original_model,
                legacy_policy.as_str(),
                &mut trace,
            );
        }

        // 1. global bypass host（pre-TLS 硬门禁，ARCH §6）
        if self.bypass.global_bypass(&normalized_host) {
            let note = format!("host {normalized_host} matches global bypass; raw tunnel, no MITM");
            return hard_gate(
                "pre-tls:global-bypass",
                "Global bypass host",
                "bypass",
                "global_bypass",
                note,
                input,
                &endpoint_id,
                &adapter,
                &original_model,
                legacy_policy.as_str(),
                &mut trace,
            );
        }

        // 2. 应用级 bypass（bypass_all）：仅环境受控入口可落地（ARCH §5）。
        if app_strategy == StrategyKind::Bypass
            && legacy_policy == crate::bypass::LegacyPolicy::BypassAll
        {
            if application_bypass_available(app) {
                let note = "application bypass: entry layer raw tunnel; launch-session environment controlled by QioQio".to_string();
                return hard_gate(
                    &format!("app:{}", app.stable_key()),
                    "Application bypass",
                    "bypass",
                    "application_bypass_all",
                    note,
                    input,
                    &endpoint_id,
                    &adapter,
                    &original_model,
                    legacy_policy.as_str(),
                    &mut trace,
                );
            }
            trace.push(TraceStep {
                rule_id: format!("app:{}", app.stable_key()),
                name: "Application bypass (unavailable)".to_string(),
                matched: true,
                note: format!(
                    "bypass_all requested but not realizable on this ingress: {BYPASS_UNAVAILABLE_NOTE}"
                ),
            });
            return PolicyDecision {
                decision: "passthrough".to_string(),
                strategy: Strategy::Bypass,
                reason: BYPASS_UNAVAILABLE_REASON.to_string(),
                phase: input.phase,
                selected_rule_id: None,
                rule_name: None,
                endpoint_id: non_none(&endpoint_id),
                adapter: non_none(&adapter),
                original_model: non_none(&original_model),
                actual_model: None,
                provider: None,
                fallback_provider: None,
                fallback: None,
                request_modified: false,
                app_policy_legacy: legacy_policy.as_str().to_string(),
                detail: format!(
                    "source=application_bypass; ingress={}; degraded to passthrough",
                    ingress_str(input.ingress_mode)
                ),
                trace: std::mem::take(&mut trace),
                routing_explanation: None,
            };
        }

        // 3. endpoint bypass（pre-TLS 仅 host-only；request 阶段 host+path）
        match input.phase {
            ContractPhase::PreTls => {
                if let Some(bypass) = self.bypass.endpoint_bypass_host(&normalized_host) {
                    let note = format!(
                        "host {normalized_host} matches endpoint bypass ({}); raw tunnel, no MITM",
                        bypass.host
                    );
                    return hard_gate(
                        "endpoint-bypass",
                        "Endpoint bypass",
                        "bypass",
                        "endpoint_bypass",
                        note,
                        input,
                        &endpoint_id,
                        &adapter,
                        &original_model,
                        legacy_policy.as_str(),
                        &mut trace,
                    );
                }
            }
            ContractPhase::Request => {
                let path = if input.path.is_empty() {
                    "/"
                } else {
                    input.path
                };
                if let Some(bypass) = self.bypass.endpoint_bypass_request(&normalized_host, path) {
                    let note = format!(
                        "host+path matches endpoint bypass ({}); generic HTTP forwarding keeps original semantics",
                        bypass.host
                    );
                    return hard_gate(
                        "endpoint-bypass",
                        "Endpoint bypass",
                        "bypass",
                        "endpoint_bypass",
                        note,
                        input,
                        &endpoint_id,
                        &adapter,
                        &original_model,
                        legacy_policy.as_str(),
                        &mut trace,
                    );
                }
            }
        }

        // 4. 未知 endpoint → passthrough
        let known: bool = match input.phase {
            ContractPhase::Request => input.endpoint_match.is_some(),
            ContractPhase::PreTls => input.endpoint_rule.is_some(),
        };
        if !known {
            trace.push(TraceStep {
                rule_id: "endpoint-registry".to_string(),
                name: "Endpoint registry".to_string(),
                matched: false,
                note: format!("no enabled endpoint route for {normalized_host}"),
            });
            return PolicyDecision {
                decision: "passthrough".to_string(),
                strategy: Strategy::Inherit,
                reason: "unknown_endpoint".to_string(),
                phase: input.phase,
                selected_rule_id: None,
                rule_name: None,
                endpoint_id: None,
                adapter: None,
                original_model: non_none(&original_model),
                actual_model: None,
                provider: None,
                fallback_provider: None,
                fallback: None,
                request_modified: false,
                app_policy_legacy: legacy_policy.as_str().to_string(),
                detail: format!("ingress={}", ingress_str(input.ingress_mode)),
                trace: std::mem::take(&mut trace),
                routing_explanation: None,
            };
        };

        // 5. 应用级 bypass_llm（仅已知 endpoint；legacy 受限形态）
        if app_strategy == StrategyKind::Bypass
            && legacy_policy == crate::bypass::LegacyPolicy::BypassLlm
        {
            if application_bypass_available(app) {
                trace.push(TraceStep {
                    rule_id: format!("app:{}", app.stable_key()),
                    name: "Application bypass (llm)".to_string(),
                    matched: true,
                    note: "bypass_llm override: known LLM endpoint bypassed".to_string(),
                });
                return PolicyDecision {
                    decision: "bypass".to_string(),
                    strategy: Strategy::Bypass,
                    reason: "application_bypass_llm".to_string(),
                    phase: input.phase,
                    selected_rule_id: None,
                    rule_name: None,
                    endpoint_id: non_none(&endpoint_id),
                    adapter: non_none(&adapter),
                    original_model: non_none(&original_model),
                    actual_model: None,
                    provider: None,
                    fallback_provider: None,
                    fallback: None,
                    request_modified: false,
                    app_policy_legacy: legacy_policy.as_str().to_string(),
                    detail: "legacy bypass_llm mapped to canonical bypass (known endpoints only)"
                        .to_string(),
                    trace: std::mem::take(&mut trace),
                    routing_explanation: None,
                };
            }
            trace.push(TraceStep {
                rule_id: format!("app:{}", app.stable_key()),
                name: "Application bypass (llm, unavailable)".to_string(),
                matched: true,
                note: format!(
                    "bypass_llm requested but not realizable on this ingress: {BYPASS_UNAVAILABLE_NOTE}"
                ),
            });
            return PolicyDecision {
                decision: "passthrough".to_string(),
                strategy: Strategy::Bypass,
                reason: "application_bypass_llm_unavailable_on_ingress".to_string(),
                phase: input.phase,
                selected_rule_id: None,
                rule_name: None,
                endpoint_id: non_none(&endpoint_id),
                adapter: non_none(&adapter),
                original_model: non_none(&original_model),
                actual_model: None,
                provider: None,
                fallback_provider: None,
                fallback: None,
                request_modified: false,
                app_policy_legacy: legacy_policy.as_str().to_string(),
                detail: "legacy bypass_llm degraded to passthrough on this ingress".to_string(),
                trace: std::mem::take(&mut trace),
                routing_explanation: None,
            };
        }

        // 6. unsupported adapter / 预检不兼容 → 安全 passthrough
        if !input.unsupported.is_empty() {
            return PolicyDecision {
                decision: "passthrough".to_string(),
                strategy: Strategy::Inherit,
                reason: input.unsupported.to_string(),
                phase: input.phase,
                selected_rule_id: None,
                rule_name: None,
                endpoint_id: non_none(&endpoint_id),
                adapter: non_none(&adapter),
                original_model: non_none(&original_model),
                actual_model: None,
                provider: None,
                fallback_provider: None,
                fallback: None,
                request_modified: false,
                app_policy_legacy: legacy_policy.as_str().to_string(),
                detail: "safe passthrough preserves original request semantics".to_string(),
                trace: std::mem::take(&mut trace),
                routing_explanation: None,
            };
        }
        if input.phase == ContractPhase::Request
            && input
                .endpoint_match
                .is_some_and(|m| !m.supported_by_gateway())
        {
            return PolicyDecision {
                decision: "passthrough".to_string(),
                strategy: Strategy::Inherit,
                reason: "unsupported_adapter".to_string(),
                phase: input.phase,
                selected_rule_id: None,
                rule_name: None,
                endpoint_id: non_none(&endpoint_id),
                adapter: non_none(&adapter),
                original_model: non_none(&original_model),
                actual_model: None,
                provider: None,
                fallback_provider: None,
                fallback: None,
                request_modified: false,
                app_policy_legacy: legacy_policy.as_str().to_string(),
                detail: format!("adapter '{adapter}' has no implemented gateway support"),
                trace: std::mem::take(&mut trace),
                routing_explanation: None,
            };
        }

        // 6.5. 全局 LLM 直通模式：优先于所有 Agent / Custom / Default 路由规则，
        // 停止模型/供应商改写与能力增强，保持兼容代理转发（不修改用户持久化规则）。
        if self.traffic_mode == GlobalTrafficMode::LlmPassthrough {
            trace.push(TraceStep {
                rule_id: "global-traffic-mode".to_string(),
                name: "Global traffic mode (llm_passthrough)".to_string(),
                matched: true,
                note: "global traffic mode is llm_passthrough; overriding agent/custom/default rules with compatible keep forwarding".to_string(),
            });
            return PolicyDecision {
                decision: "keep".to_string(),
                strategy: Strategy::Passthrough,
                reason: "global_llm_passthrough".to_string(),
                phase: input.phase,
                selected_rule_id: Some("global-traffic-mode".to_string()),
                rule_name: Some("全局 LLM 直通模式".to_string()),
                endpoint_id: non_none(&endpoint_id),
                adapter: non_none(&adapter),
                original_model: non_none(&original_model),
                actual_model: non_none(&original_model),
                provider: None,
                fallback_provider: None,
                fallback: None,
                request_modified: false,
                app_policy_legacy: legacy_policy.as_str().to_string(),
                detail: "global_llm_passthrough: compatible proxy forwarding without LLM rewriting or capability enhancement".to_string(),
                trace: std::mem::take(&mut trace),
                routing_explanation: None,
            };
        }

        // 7. 有序规则 + 8. default 规则。trace 记录每条规则的结果（契约 §1.10）。
        let live_snapshot;
        let (rules, default_action) = match input.frozen {
            Some(snapshot) => (&snapshot.rules, &snapshot.default_action),
            None => {
                live_snapshot = self.rules.freeze(0.0);
                (&live_snapshot.rules, &live_snapshot.default_action)
            }
        };
        let mut matched_rule: Option<&RoutingRule> = None;
        for rule in rules {
            if matched_rule.is_some() {
                trace.push(not_evaluated(rule));
                continue;
            }
            if rule.origin == qioqio_contract::RuleOrigin::Default {
                continue; // default 在循环后评估（恒最后）
            }
            if !rule.enabled {
                trace.push(TraceStep {
                    rule_id: rule.id.clone(),
                    name: rule.name.clone(),
                    matched: false,
                    note: "rule disabled".to_string(),
                });
                continue;
            }
            let (matched, note) = rule.matches(app, &endpoint_id, &original_model, input.phase);
            trace.push(TraceStep {
                rule_id: rule.id.clone(),
                name: rule.name.clone(),
                matched,
                note: if matched {
                    format!("matched: {note}")
                } else {
                    note
                },
            });
            if matched {
                matched_rule = Some(rule);
            }
        }

        if let Some(rule) = matched_rule {
            // Python 快照里合成的 default 规则排在最后：被更高优先级规则
            // 命中时以 "not evaluated" 留痕（契约 §1.10 每条规则都留结果）。
            trace.push(not_evaluated_default());
            let kind = rule.action.kind();
            let modified = kind == StrategyKind::Route;
            let (rule_model, rule_provider, rule_fallback) = match &rule.action {
                qioqio_contract::RuleAction::Route {
                    model,
                    provider,
                    fallback_provider,
                } => (
                    Some(model.clone()),
                    Some(provider.clone()),
                    fallback_provider.clone(),
                ),
                _ => (None, None, None),
            };
            let mut decision = PolicyDecision {
                decision: kind_word(kind).to_string(),
                strategy: action_strategy(&rule.action),
                reason: format!("rule:{}", rule.id),
                phase: input.phase,
                selected_rule_id: Some(rule.id.clone()),
                rule_name: Some(rule.name.clone()),
                endpoint_id: non_none(&endpoint_id),
                adapter: non_none(&adapter),
                original_model: non_none(&original_model),
                actual_model: if kind == StrategyKind::Route {
                    rule_model
                } else {
                    non_none(&original_model)
                },
                provider: rule_provider.clone(),
                fallback_provider: rule_fallback.clone(),
                fallback: None,
                request_modified: modified,
                app_policy_legacy: legacy_policy.as_str().to_string(),
                detail: format!("origin={}; order={}", origin_word(rule.origin), rule.order),
                trace: std::mem::take(&mut trace),
                routing_explanation: None,
            };
            if kind == StrategyKind::Route {
                decision = self.resolve_route(&rule.action, decision, &original_model);
            }
            if kind == StrategyKind::Bypass
                && non_empty(&rule.match_.app)
                && !application_bypass_available(app)
            {
                // 指向 app 的 bypass 规则非 launch 入口降级 passthrough（ARCH §5）。
                decision.decision = "passthrough".to_string();
                decision.detail = format!(
                    "origin={}; order={}; app-level bypass degraded to passthrough: {BYPASS_UNAVAILABLE_NOTE}",
                    origin_word(rule.origin),
                    rule.order
                );
            }
            return decision;
        }

        // 8. default 规则（未命中 → keep 首次接触默认）
        let kind = default_action.kind();
        let modified = kind == StrategyKind::Route;
        trace.push(TraceStep {
            rule_id: "default".to_string(),
            name: "Default rule".to_string(),
            matched: true,
            note: format!(
                "no rule matched; default {} (first contact default: keep)",
                kind_word(kind)
            ),
        });
        let (default_model, default_provider, default_fallback) = match default_action {
            qioqio_contract::RuleAction::Route {
                model,
                provider,
                fallback_provider,
            } => (
                Some(model.clone()),
                Some(provider.clone()),
                fallback_provider.clone(),
            ),
            _ => (None, None, None),
        };
        let mut decision = PolicyDecision {
            decision: kind_word(kind).to_string(),
            strategy: action_strategy(default_action),
            reason: "known_endpoint".to_string(),
            phase: input.phase,
            selected_rule_id: Some("default".to_string()),
            rule_name: Some("Default rule".to_string()),
            endpoint_id: non_none(&endpoint_id),
            adapter: non_none(&adapter),
            original_model: non_none(&original_model),
            actual_model: if kind == StrategyKind::Route {
                default_model
            } else {
                non_none(&original_model)
            },
            provider: default_provider,
            fallback_provider: default_fallback,
            fallback: None,
            request_modified: modified,
            app_policy_legacy: legacy_policy.as_str().to_string(),
            detail: format!(
                "default rule (freeze={})",
                if input.frozen.is_some() { "yes" } else { "no" }
            ),
            trace: std::mem::take(&mut trace),
            routing_explanation: None,
        };
        if kind == StrategyKind::Route {
            decision = self.resolve_route(default_action, decision, &original_model);
        }
        decision
    }

    /// 路由期 provider fallback（绝不重试已提交上游的请求，ARCH §7）。
    ///
    /// - 配置 provider 不可用且无可用 fallback → 降级 keep（观察不改写）；
    /// - 有可用 fallback → 使用 fallback 并记录 `fallback`。
    fn resolve_route(
        &self,
        action: &qioqio_contract::RuleAction,
        decision: PolicyDecision,
        original_model: &str,
    ) -> PolicyDecision {
        if let qioqio_contract::RuleAction::Route { provider, .. } = action
            && (provider.starts_with("group:") || provider == "intent:auto")
        {
            return decision;
        }
        let Some(providers) = self.providers else {
            return decision;
        };
        let Some(target) = providers.resolve_route(action) else {
            return PolicyDecision {
                decision: "keep".to_string(),
                actual_model: non_none(original_model),
                provider: None,
                request_modified: false,
                detail: "provider_unavailable_no_fallback_degraded_to_keep".to_string(),
                ..decision
            };
        };
        let fallback_provider = match &action {
            qioqio_contract::RuleAction::Route {
                fallback_provider, ..
            } => {
                if target.fallback.is_some() {
                    fallback_provider.clone()
                } else {
                    None
                }
            }
            _ => None,
        };
        PolicyDecision {
            provider: Some(target.provider),
            fallback_provider,
            fallback: target.fallback,
            detail: target.note,
            ..decision
        }
    }

    /// dry-run：同一评估器跑两阶段（契约 §3.7，无副作用）。
    pub fn dry_run(
        &self,
        registry: &EndpointRegistry,
        input: &DryRunInput,
        original_model: &str,
        websocket: bool,
    ) -> DryRunResponse {
        let app = match &input.app_stable_key {
            Some(key) => crate::identity::app_from_stable_key(key, "unknown"),
            None => AppIdentity::default(),
        };
        let normalized = crate::bypass::normalize_host(&input.host);
        let pre_tls = self.evaluate(&EvaluateInput {
            app: &app,
            host: &normalized,
            port: input.port,
            phase: ContractPhase::PreTls,
            endpoint_rule: registry.host_match(&normalized, input.port),
            endpoint_match: None,
            method: "",
            path: "",
            websocket: false,
            original_model: "",
            unsupported: "",
            ingress_mode: input.ingress_mode,
            frozen: None,
        });
        let path = input.path.clone().unwrap_or_default();
        let method = input.method.clone().unwrap_or_else(|| "POST".to_string());
        let endpoint_match = if path.is_empty() {
            None
        } else {
            registry.match_request(&normalized, input.port, &method, &path, websocket)
        };
        let request_phase = self.evaluate(&EvaluateInput {
            app: &app,
            host: &normalized,
            port: input.port,
            phase: ContractPhase::Request,
            endpoint_rule: None,
            endpoint_match: endpoint_match.as_ref(),
            method: &method,
            path: &path,
            websocket,
            original_model,
            unsupported: "",
            ingress_mode: input.ingress_mode,
            frozen: None,
        });
        let primary = if path.is_empty() {
            pre_tls.clone()
        } else {
            request_phase.clone()
        };
        DryRunResponse {
            primary,
            phases: DryRunPhases {
                pre_tls,
                request: request_phase,
            },
        }
    }
}

/// PATCH 便捷入口（Control API 转发）：更新或删除 agent 规则。
pub fn patch_rule(
    rules: &mut OrderedRuleStore,
    rule_id: &str,
    patch: &RulePatch,
    now: f64,
) -> Result<RuleUpdate, PolicyError> {
    rules.update_rule(rule_id, patch, now)
}

/* ------------------------------- helpers ------------------------------- */

#[allow(clippy::too_many_arguments)] // 内部辅助：门禁输出字段一一对应
fn hard_gate(
    rule_id: &str,
    name: &str,
    decision: &str,
    reason: &str,
    note: String,
    input: &EvaluateInput<'_>,
    endpoint_id: &str,
    adapter: &str,
    original_model: &str,
    legacy_policy: &str,
    trace: &mut Vec<TraceStep>,
) -> PolicyDecision {
    trace.push(TraceStep {
        rule_id: rule_id.to_string(),
        name: name.to_string(),
        matched: true,
        note: note.clone(),
    });
    PolicyDecision {
        decision: decision.to_string(),
        strategy: Strategy::Bypass,
        reason: reason.to_string(),
        phase: input.phase,
        endpoint_id: non_none(endpoint_id),
        adapter: non_none(adapter),
        original_model: non_none(original_model),
        actual_model: None,
        request_modified: false,
        app_policy_legacy: legacy_policy.to_string(),
        detail: format!(
            "source=pre_tls_hard_gate; ingress={}; {note}",
            ingress_str(input.ingress_mode)
        ),
        trace: std::mem::take(trace),
        ..PolicyDecision::empty(input.phase)
    }
}

fn not_evaluated(rule: &RoutingRule) -> TraceStep {
    TraceStep {
        rule_id: rule.id.clone(),
        name: rule.name.clone(),
        matched: false,
        note: "not evaluated (higher-priority rule matched)".to_string(),
    }
}

/// default 规则被更高优先级规则压过时的 trace 条目。
fn not_evaluated_default() -> TraceStep {
    TraceStep {
        rule_id: "default".to_string(),
        name: "Default rule".to_string(),
        matched: false,
        note: "not evaluated (higher-priority rule matched)".to_string(),
    }
}

fn non_none(value: &str) -> Option<String> {
    if value.is_empty() {
        None
    } else {
        Some(value.to_string())
    }
}

fn non_empty(value: &Option<String>) -> bool {
    value.as_deref().is_some_and(|s| !s.is_empty())
}

fn kind_word(kind: StrategyKind) -> &'static str {
    match kind {
        StrategyKind::Route => "route",
        StrategyKind::Keep => "keep",
        StrategyKind::Passthrough => "passthrough",
        StrategyKind::Bypass => "bypass",
        StrategyKind::Inherit => "inherit",
    }
}

fn action_strategy(action: &qioqio_contract::RuleAction) -> Strategy {
    Strategy::from(action)
}

fn origin_word(origin: qioqio_contract::RuleOrigin) -> &'static str {
    match origin {
        qioqio_contract::RuleOrigin::Agent => "agent",
        qioqio_contract::RuleOrigin::Custom => "custom",
        qioqio_contract::RuleOrigin::Default => "default",
    }
}

/// IngressMode 的 snake_case 字符串（detail 文本用）。
fn ingress_str(mode: IngressMode) -> &'static str {
    match mode {
        IngressMode::SystemProxy => "system_proxy",
        IngressMode::CliWrapper => "cli_wrapper",
        IngressMode::ConsoleLaunch => "console_launch",
        IngressMode::NetworkExtension => "network_extension",
    }
}

/// FallbackInfo 重导出（RequestLog 组装方使用）。
pub type DecisionFallback = FallbackInfo;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bypass::BypassConfig;
    use crate::identity::IdentitySource;
    use crate::rules::RoutingRule;
    use qioqio_contract::{AttributionConfidence, RuleMatch, RuleOrigin};

    fn app() -> AppIdentity {
        AppIdentity {
            name: "agent".into(),
            executable: "/opt/agent".into(),
            source: IdentitySource::SocketAttribution,
            confidence: AttributionConfidence::BestEffort,
            ..AppIdentity::default()
        }
    }

    fn launch_app() -> AppIdentity {
        AppIdentity {
            name: "agent".into(),
            executable: "/opt/agent".into(),
            signing_identifier: "com.example.private".into(),
            source: IdentitySource::ConsoleLaunch,
            confidence: AttributionConfidence::Authoritative,
            launch_session_id: "launch-1".into(),
            ..AppIdentity::default()
        }
    }

    fn eval<'a>(bypass: &'a BypassConfig, rules: &'a OrderedRuleStore) -> PolicyEvaluator<'a> {
        PolicyEvaluator::new(bypass, rules, None)
    }

    fn request_input<'a>(
        app: &'a AppIdentity,
        host: &'a str,
        endpoint_match: Option<&'a EndpointMatch>,
        path: &'a str,
    ) -> EvaluateInput<'a> {
        EvaluateInput::request(
            app,
            host,
            443,
            endpoint_match,
            "POST",
            path,
            "",
            IngressMode::SystemProxy,
        )
    }

    #[test]
    fn default_decision_is_keep() {
        let bypass = BypassConfig::empty();
        let rules = OrderedRuleStore::new();
        let registry = EndpointRegistry::builtin();
        let m = registry.match_request("api.openai.com", 443, "POST", "/v1/responses", false);
        let a = app();
        let decision = eval(&bypass, &rules).evaluate(&request_input(
            &a,
            "api.openai.com",
            m.as_ref(),
            "/v1/responses",
        ));
        assert_eq!(decision.decision, "keep");
        assert_eq!(decision.selected_rule_id.as_deref(), Some("default"));
        assert!(!decision.request_modified);
        assert_eq!(decision.actual_model, None);
        // legacy 视图：keep 仍进 gateway，reason 归一 known_endpoint。
        let legacy = decision.legacy_view();
        assert_eq!(legacy.action, "gateway");
        assert_eq!(legacy.reason, "known_endpoint");
    }

    #[test]
    fn route_rule_rewrites_model_and_records_trace() {
        let bypass = BypassConfig::empty();
        let mut rules = OrderedRuleStore::new();
        rules
            .add_rule(
                RoutingRule {
                    id: "route-openai".into(),
                    name: "Route OpenAI to mock-strong".into(),
                    origin: RuleOrigin::Custom,
                    match_: RuleMatch {
                        endpoint: Some("openai-responses".into()),
                        ..RuleMatch::default()
                    },
                    action: qioqio_contract::RuleAction::Route {
                        model: "mock-strong".into(),
                        provider: "mock".into(),
                        fallback_provider: None,
                    },
                    enabled: true,
                    order: 0,
                    hits24h: 0,
                    last_hit_at: None,
                    updated_at: None,
                },
                1.0,
            )
            .unwrap();
        let registry = EndpointRegistry::builtin();
        let m = registry.match_request("api.openai.com", 443, "POST", "/v1/responses", false);
        let a = app();
        let decision = eval(&bypass, &rules).evaluate(&request_input(
            &a,
            "api.openai.com",
            m.as_ref(),
            "/v1/responses",
        ));
        assert_eq!(decision.decision, "route");
        assert_eq!(decision.selected_rule_id.as_deref(), Some("route-openai"));
        assert_eq!(decision.actual_model.as_deref(), Some("mock-strong"));
        assert!(decision.request_modified);
        let ids: Vec<&str> = decision.trace.iter().map(|t| t.rule_id.as_str()).collect();
        assert_eq!(ids, ["route-openai", "default"]);
        assert!(decision.trace[0].matched);
        assert!(!decision.trace[1].matched);
    }

    #[test]
    fn keep_rule_preserves_original_model() {
        let bypass = BypassConfig::empty();
        let mut rules = OrderedRuleStore::new();
        rules
            .add_rule(
                RoutingRule {
                    id: "observe".into(),
                    name: "Observe only".into(),
                    origin: RuleOrigin::Custom,
                    match_: RuleMatch::default(),
                    action: qioqio_contract::RuleAction::Keep,
                    enabled: true,
                    order: 0,
                    hits24h: 0,
                    last_hit_at: None,
                    updated_at: None,
                },
                1.0,
            )
            .unwrap();
        let registry = EndpointRegistry::builtin();
        let m = registry.match_request("api.openai.com", 443, "POST", "/v1/responses", false);
        let a = app();
        let mut input = request_input(&a, "api.openai.com", m.as_ref(), "/v1/responses");
        input.original_model = "claude-3-5-sonnet";
        let decision = eval(&bypass, &rules).evaluate(&input);
        assert_eq!(decision.decision, "keep");
        assert_eq!(
            decision.original_model.as_deref(),
            Some("claude-3-5-sonnet")
        );
        assert_eq!(decision.actual_model.as_deref(), Some("claude-3-5-sonnet"));
        assert!(!decision.request_modified);
    }

    #[test]
    fn passthrough_rule_keeps_control_chain() {
        let bypass = BypassConfig::empty();
        let mut rules = OrderedRuleStore::new();
        let mut pt = RoutingRule {
            id: "pt".into(),
            name: "Passthrough".into(),
            origin: RuleOrigin::Custom,
            match_: RuleMatch::default(),
            action: qioqio_contract::RuleAction::Passthrough,
            enabled: true,
            order: 0,
            hits24h: 0,
            last_hit_at: None,
            updated_at: None,
        };
        pt.match_ = RuleMatch {
            app: Some("exec:/opt/agent".into()),
            ..RuleMatch::default()
        };
        rules.add_rule(pt, 1.0).unwrap();
        let registry = EndpointRegistry::builtin();
        let m = registry.match_request("api.openai.com", 443, "POST", "/v1/responses", false);
        let a = app();
        let decision = eval(&bypass, &rules).evaluate(&request_input(
            &a,
            "api.openai.com",
            m.as_ref(),
            "/v1/responses",
        ));
        assert_eq!(decision.decision, "passthrough");
        assert!(!decision.request_modified);
        assert_eq!(decision.legacy_view().action, "passthrough");
    }

    #[test]
    fn global_bypass_at_entry_layer() {
        let doc = crate::bypass::BypassDocument {
            version: 1,
            global_bypass_hosts: vec!["api.openai.com".into()],
            bypass_endpoints: vec![],
            applications: vec![],
        };
        let bypass = BypassConfig::from_documents(&doc, None).unwrap();
        let rules = OrderedRuleStore::new();
        let registry = EndpointRegistry::builtin();
        let m = registry.match_request("api.openai.com", 443, "POST", "/v1/responses", false);
        let a = app();
        let decision = eval(&bypass, &rules).evaluate(&request_input(
            &a,
            "api.openai.com",
            m.as_ref(),
            "/v1/responses",
        ));
        assert_eq!(decision.decision, "bypass");
        assert_eq!(decision.trace[0].rule_id, "pre-tls:global-bypass");
        assert_eq!(decision.legacy_view().action, "passthrough");
    }

    #[test]
    fn unknown_endpoint_passthrough_and_known_endpoint_gateway() {
        let bypass = BypassConfig::empty();
        let rules = OrderedRuleStore::new();
        let evaluator = eval(&bypass, &rules);
        // 未知 host → passthrough unknown_endpoint。
        let a = app();
        let unknown = evaluator.evaluate(&request_input(&a, "github.com", None, "/x"));
        assert_eq!(unknown.decision, "passthrough");
        assert_eq!(unknown.reason, "unknown_endpoint");
        // 未知 app + 已知 endpoint → gateway（keep）。
        let registry = EndpointRegistry::builtin();
        let m = registry.match_request("api.openai.com", 443, "POST", "/v1/responses", false);
        let mystery = AppIdentity {
            name: "mystery".into(),
            ..AppIdentity::default()
        };
        let known = evaluator.evaluate(&request_input(
            &mystery,
            "api.openai.com",
            m.as_ref(),
            "/v1/responses",
        ));
        assert_eq!(known.decision, "keep");
        assert!(known.legacy_view().action == "gateway");
    }

    #[test]
    fn unsupported_adapter_is_safe_passthrough() {
        let bypass = BypassConfig::empty();
        let rules = OrderedRuleStore::new();
        let m = crate::endpoints::EndpointMatch {
            endpoint_id: "custom-unsupported".into(),
            provider: "vendor".into(),
            adapter: "unsupported_vendor_test".into(),
            protocol: "custom".into(),
            host: "unsupported.example".into(),
            port: 443,
            route_path: "/v1/chat".into(),
            websocket: false,
        };
        let a = app();
        let decision = eval(&bypass, &rules).evaluate(&request_input(
            &a,
            "unsupported.example",
            Some(&m),
            "/v1/chat",
        ));
        assert_eq!(decision.decision, "passthrough");
        assert_eq!(decision.reason, "unsupported_adapter");
    }

    #[test]
    fn gemini_endpoint_evaluates_route_rule() {
        let bypass = BypassConfig::empty();
        let mut rules = OrderedRuleStore::new();
        rules
            .add_rule(
                RoutingRule {
                    id: "r-gemini".into(),
                    name: "route gemini".into(),
                    origin: RuleOrigin::Custom,
                    match_: RuleMatch {
                        endpoint: Some("gemini-generate".into()),
                        ..RuleMatch::default()
                    },
                    action: qioqio_contract::RuleAction::Route {
                        model: "gemini-2.5-pro".into(),
                        provider: "google".into(),
                        fallback_provider: None,
                    },
                    enabled: true,
                    order: 0,
                    hits24h: 0,
                    last_hit_at: None,
                    updated_at: None,
                },
                1.0,
            )
            .unwrap();
        let registry = EndpointRegistry::builtin();
        let m = registry.match_request(
            "generativelanguage.googleapis.com",
            443,
            "POST",
            "/v1beta/models/gemini-2.0-flash:generateContent",
            false,
        );
        let a = app();
        let decision = eval(&bypass, &rules).evaluate(&request_input(
            &a,
            "generativelanguage.googleapis.com",
            m.as_ref(),
            "/v1beta/models/gemini-2.0-flash:generateContent",
        ));
        assert_eq!(decision.decision, "route");
        assert_eq!(decision.actual_model.as_deref(), Some("gemini-2.5-pro"));
    }

    #[test]
    fn pre_detected_incompatibility_passthrough() {
        let bypass = BypassConfig::empty();
        let rules = OrderedRuleStore::new();
        let registry = EndpointRegistry::builtin();
        let m = registry.match_request("api.openai.com", 443, "POST", "/v1/responses", false);
        let a = app();
        let input = EvaluateInput::request(
            &a,
            "api.openai.com",
            443,
            m.as_ref(),
            "POST",
            "/v1/responses",
            "",
            IngressMode::SystemProxy,
        )
        .with_unsupported("unsupported_websocket_subprotocol");
        let decision = eval(&bypass, &rules).evaluate(&input);
        assert_eq!(decision.decision, "passthrough");
        assert_eq!(decision.reason, "unsupported_websocket_subprotocol");
    }

    #[test]
    fn model_matcher_applies_request_phase_only() {
        let bypass = BypassConfig::empty();
        let mut rules = OrderedRuleStore::new();
        rules
            .add_rule(
                RoutingRule {
                    id: "route-gpt5".into(),
                    name: "Route gpt-5".into(),
                    origin: RuleOrigin::Custom,
                    match_: RuleMatch {
                        model: Some("gpt-5*".into()),
                        ..RuleMatch::default()
                    },
                    action: qioqio_contract::RuleAction::Route {
                        model: "mock-strong".into(),
                        provider: String::new(),
                        fallback_provider: None,
                    },
                    enabled: true,
                    order: 0,
                    hits24h: 0,
                    last_hit_at: None,
                    updated_at: None,
                },
                1.0,
            )
            .unwrap();
        let registry = EndpointRegistry::builtin();
        let evaluator = eval(&bypass, &rules);
        let a = app();
        let m = registry.match_request("api.openai.com", 443, "POST", "/v1/responses", false);
        let mut hit = request_input(&a, "api.openai.com", m.as_ref(), "/v1/responses");
        hit.original_model = "gpt-5-pro";
        let hit = evaluator.evaluate(&hit);
        assert_eq!(hit.decision, "route");
        assert_eq!(hit.selected_rule_id.as_deref(), Some("route-gpt5"));

        let mut miss = request_input(&a, "api.openai.com", m.as_ref(), "/v1/responses");
        miss.original_model = "claude-3";
        let miss = evaluator.evaluate(&miss);
        assert_eq!(miss.decision, "keep");
        assert_eq!(miss.selected_rule_id.as_deref(), Some("default"));

        let pre = evaluator.evaluate(&EvaluateInput::connect(
            &a,
            "api.openai.com",
            443,
            registry.host_match("api.openai.com", 443),
            IngressMode::SystemProxy,
        ));
        assert_eq!(pre.decision, "keep");
        let notes: Vec<&str> = pre
            .trace
            .iter()
            .filter(|t| t.rule_id == "route-gpt5")
            .map(|t| t.note.as_str())
            .collect();
        assert!(notes.iter().any(|n| n.contains("after TLS")), "{notes:?}");
    }

    #[test]
    fn rules_frozen_at_request_start() {
        let bypass = BypassConfig::empty();
        let mut rules = OrderedRuleStore::new();
        let registry = EndpointRegistry::builtin();
        let frozen = rules.freeze(1710000000.0);
        assert_eq!(frozen.default_kind(), StrategyKind::Keep);

        let a = app();
        let m = registry.match_request("api.openai.com", 443, "POST", "/v1/responses", false);
        let run = |rules: &OrderedRuleStore, frozen: Option<&FrozenPolicy>| {
            let evaluator = PolicyEvaluator::new(&bypass, rules, None);
            let mut input = EvaluateInput::request(
                &a,
                "api.openai.com",
                443,
                m.as_ref(),
                "POST",
                "/v1/responses",
                "",
                IngressMode::SystemProxy,
            );
            if let Some(snapshot) = frozen {
                input = input.with_frozen(snapshot);
            }
            evaluator.evaluate(&input)
        };

        let before = run(&rules, Some(&frozen));
        assert_eq!(before.decision, "keep");
        // 规则编辑发生在请求开始之后：
        rules
            .add_rule(
                RoutingRule {
                    id: "late".into(),
                    name: "late rule".into(),
                    origin: RuleOrigin::Custom,
                    match_: RuleMatch::default(),
                    action: qioqio_contract::RuleAction::Route {
                        model: "mock-strong".into(),
                        provider: String::new(),
                        fallback_provider: None,
                    },
                    enabled: true,
                    order: 0,
                    hits24h: 0,
                    last_hit_at: None,
                    updated_at: None,
                },
                2.0,
            )
            .unwrap();
        let after_same_snapshot = run(&rules, Some(&frozen));
        assert_eq!(after_same_snapshot.decision, "keep");
        assert!(
            after_same_snapshot
                .trace
                .iter()
                .all(|entry| entry.rule_id != "late")
        );
        // 新请求（无冻结快照）拿到新规则：
        let fresh = run(&rules, None);
        assert_eq!(fresh.decision, "route");
        assert_eq!(fresh.selected_rule_id.as_deref(), Some("late"));
    }

    #[test]
    fn disabled_rules_skipped_with_trace() {
        let bypass = BypassConfig::empty();
        let mut rules = OrderedRuleStore::new();
        rules
            .add_rule(
                RoutingRule {
                    id: "off".into(),
                    name: "disabled rule".into(),
                    origin: RuleOrigin::Custom,
                    match_: RuleMatch::default(),
                    action: qioqio_contract::RuleAction::Route {
                        model: "mock-strong".into(),
                        provider: String::new(),
                        fallback_provider: None,
                    },
                    enabled: false,
                    order: 0,
                    hits24h: 0,
                    last_hit_at: None,
                    updated_at: None,
                },
                1.0,
            )
            .unwrap();
        let registry = EndpointRegistry::builtin();
        let m = registry.match_request("api.openai.com", 443, "POST", "/v1/responses", false);
        let a = app();
        let decision = eval(&bypass, &rules).evaluate(&request_input(
            &a,
            "api.openai.com",
            m.as_ref(),
            "/v1/responses",
        ));
        assert_eq!(decision.decision, "keep");
        let entry = decision
            .trace
            .iter()
            .find(|t| t.rule_id == "off")
            .expect("disabled rule traced");
        assert!(!entry.matched);
        assert!(entry.note.contains("disabled"));
    }

    #[test]
    fn legacy_overrides_launch_vs_socket() {
        // test_legacy_overrides_map_to_canonical：launch 可落地 bypass；
        // system_proxy 归因如实降级 passthrough。legacy override 层写入
        // bypass_llm（等价 Python set_application_policy）。
        let mut bypass = BypassConfig::empty();
        let rules = OrderedRuleStore::new();
        let socket = AppIdentity {
            name: "agent".into(),
            executable: "/opt/agent".into(),
            signing_identifier: "com.example.private".into(),
            source: IdentitySource::SocketAttribution,
            confidence: AttributionConfidence::BestEffort,
            ..AppIdentity::default()
        };
        let launch = launch_app();
        bypass
            .set_override(&socket.stable_key(), crate::bypass::LegacyPolicy::BypassLlm)
            .unwrap();
        bypass
            .set_override(&launch.stable_key(), crate::bypass::LegacyPolicy::BypassLlm)
            .unwrap();
        let registry = EndpointRegistry::builtin();
        let m = registry.match_request("api.openai.com", 443, "POST", "/v1/responses", false);
        let evaluator = eval(&bypass, &rules);

        let bypassed = evaluator.evaluate(&request_input(
            &launch,
            "api.openai.com",
            m.as_ref(),
            "/v1/responses",
        ));
        assert_eq!(bypassed.decision, "bypass");
        assert_eq!(bypassed.reason, "application_bypass_llm");
        assert_eq!(bypassed.legacy_view().action, "passthrough");

        let degraded = evaluator.evaluate(&request_input(
            &socket,
            "api.openai.com",
            m.as_ref(),
            "/v1/responses",
        ));
        assert_eq!(degraded.decision, "passthrough");
        assert_eq!(
            degraded.reason,
            "application_bypass_llm_unavailable_on_ingress"
        );
        assert_eq!(degraded.legacy_view().action, "passthrough");
        assert!(
            degraded
                .trace
                .iter()
                .any(|t| t.note.contains("not realizable"))
        );
        // legacy 消费者仍读到 legacy 词。
        assert_eq!(
            bypass.application_policy(&socket),
            crate::bypass::LegacyPolicy::BypassLlm
        );
    }

    #[test]
    fn bypass_all_degrades_to_passthrough_on_socket_ingress() {
        let doc = crate::bypass::BypassDocument {
            version: 1,
            global_bypass_hosts: vec![],
            bypass_endpoints: vec![],
            applications: vec![crate::bypass::ApplicationRule {
                policy: crate::bypass::LegacyPolicy::BypassAll,
                signing_identifier: "com.example.private".into(),
                bundle_id: String::new(),
                executable: String::new(),
            }],
        };
        let bypass = BypassConfig::from_documents(&doc, None).unwrap();
        let rules = OrderedRuleStore::new();
        let socket = AppIdentity {
            signing_identifier: "com.example.private".into(),
            ..AppIdentity::default()
        };
        // pre-TLS：bypass_all 不可落地 → passthrough（Python pre_tls 返回
        // passthrough action 同语义）。
        let decision = eval(&bypass, &rules).evaluate(&EvaluateInput::connect(
            &socket,
            "api.openai.com",
            443,
            None,
            IngressMode::SystemProxy,
        ));
        assert_eq!(decision.decision, "passthrough");
        assert_eq!(decision.strategy, Strategy::Bypass);
        assert_eq!(decision.reason, BYPASS_UNAVAILABLE_REASON);
    }

    #[test]
    fn dry_run_matches_data_plane() {
        let bypass = BypassConfig::empty();
        let mut rules = OrderedRuleStore::new();
        rules
            .add_rule(
                RoutingRule {
                    id: "dry".into(),
                    name: "dry route".into(),
                    origin: RuleOrigin::Custom,
                    match_: RuleMatch {
                        endpoint: Some("openai-responses".into()),
                        ..RuleMatch::default()
                    },
                    action: qioqio_contract::RuleAction::Route {
                        model: "mock-strong".into(),
                        provider: "mock".into(),
                        fallback_provider: None,
                    },
                    enabled: true,
                    order: 0,
                    hits24h: 0,
                    last_hit_at: None,
                    updated_at: None,
                },
                1.0,
            )
            .unwrap();
        let registry = EndpointRegistry::builtin();
        let evaluator = eval(&bypass, &rules);
        let input = DryRunInput {
            app_stable_key: Some("signing:com.example.agent".into()),
            host: "api.openai.com".into(),
            port: 443,
            path: Some("/v1/responses".into()),
            method: Some("POST".into()),
            ingress_mode: IngressMode::SystemProxy,
        };
        let result = evaluator.dry_run(&registry, &input, "", false);
        assert_eq!(result.primary.decision, "route");
        assert_eq!(result.primary.phase, ContractPhase::Request);
        assert_eq!(
            result.primary.strategy,
            Strategy::Route {
                model: "mock-strong".into(),
                provider: "mock".into(),
                fallback_provider: None,
            }
        );
        assert_eq!(
            result.primary.endpoint_id.as_deref(),
            Some("openai-responses")
        );
        assert!(
            result
                .primary
                .trace
                .iter()
                .any(|s| s.rule_id == "dry" && s.matched)
        );
        // 两阶段一致性：同一 evaluator，数据面族一致。
        assert_eq!(
            result.phases.pre_tls.to_gateway(),
            result.phases.request.to_gateway()
        );
        assert_eq!(
            result.phases.pre_tls.decision,
            result.phases.request.decision
        );
    }

    #[test]
    fn dry_run_pre_tls_only_input() {
        let bypass = BypassConfig::empty();
        let rules = OrderedRuleStore::new();
        let registry = EndpointRegistry::builtin();
        let evaluator = eval(&bypass, &rules);
        let input = DryRunInput {
            app_stable_key: None,
            host: "github.com".into(),
            port: 443,
            path: None,
            method: None,
            ingress_mode: IngressMode::SystemProxy,
        };
        let result = evaluator.dry_run(&registry, &input, "", false);
        assert_eq!(result.primary.decision, "passthrough");
        assert_eq!(result.primary.phase, ContractPhase::PreTls);
    }

    #[test]
    fn websocket_get_never_downgraded() {
        // openai-responses 的 WS GET 是原生 upgrade；HTTPS GET 不命中。
        let registry = EndpointRegistry::builtin();
        assert!(
            registry
                .match_request("api.openai.com", 443, "GET", "/v1/responses", true)
                .is_some()
        );
        assert!(
            registry
                .match_request("api.openai.com", 443, "GET", "/v1/responses", false)
                .is_none()
        );
    }

    #[test]
    fn global_traffic_mode_overrides_agent_custom_and_default_rules_without_mutating() {
        let bypass = BypassConfig::empty();
        let mut rules = OrderedRuleStore::new();
        let app_key = "exec:/usr/local/bin/claude";
        rules
            .set_default_action(qioqio_contract::RuleAction::Route {
                model: "default-model".into(),
                provider: "mock".into(),
                fallback_provider: None,
            })
            .unwrap();
        rules
            .upsert_agent_rule(
                app_key,
                qioqio_contract::RuleAction::Route {
                    model: "agent-model".into(),
                    provider: "mock".into(),
                    fallback_provider: None,
                },
                1.0,
            )
            .unwrap();
        let registry = EndpointRegistry::builtin();
        let input = DryRunInput {
            app_stable_key: Some(app_key.into()),
            host: "api.anthropic.com".into(),
            port: 443,
            path: Some("/v1/messages".into()),
            method: Some("POST".into()),
            ingress_mode: IngressMode::SystemProxy,
        };

        // 1. NormalRouting: 命中独立 Agent route 规则
        let normal = PolicyEvaluator::new(&bypass, &rules, None)
            .with_traffic_mode(GlobalTrafficMode::NormalRouting)
            .dry_run(&registry, &input, "claude-3-7-sonnet", false);
        assert_eq!(normal.primary.decision, "route");
        assert_eq!(normal.primary.actual_model.as_deref(), Some("agent-model"));

        // 2. LlmPassthrough: 覆盖 Agent/Custom/Default 规则，保留原始模型且不改写
        let pt = PolicyEvaluator::new(&bypass, &rules, None)
            .with_traffic_mode(GlobalTrafficMode::LlmPassthrough)
            .dry_run(&registry, &input, "claude-3-7-sonnet", false);
        assert_eq!(pt.primary.decision, "keep");
        assert_eq!(pt.primary.reason, "global_llm_passthrough");
        assert!(!pt.primary.request_modified);
        assert_eq!(pt.primary.provider, None);
        assert_eq!(pt.phases.pre_tls.decision, "keep");

        // 3. FullBypass: pre-TLS 与 request 均安全绕过（to_gateway() == false）
        let fb = PolicyEvaluator::new(&bypass, &rules, None)
            .with_traffic_mode(GlobalTrafficMode::FullBypass)
            .dry_run(&registry, &input, "claude-3-7-sonnet", false);
        assert_eq!(fb.primary.decision, "bypass");
        assert_eq!(fb.primary.reason, "global_full_bypass");
        assert!(!fb.phases.pre_tls.to_gateway());
        assert!(!fb.phases.request.to_gateway());

        // 4. 切回 NormalRouting：原规则完整未受损
        let back = PolicyEvaluator::new(&bypass, &rules, None)
            .with_traffic_mode(GlobalTrafficMode::NormalRouting)
            .dry_run(&registry, &input, "claude-3-7-sonnet", false);
        assert_eq!(back.primary.decision, "route");
        assert_eq!(back.primary.actual_model.as_deref(), Some("agent-model"));
        assert!(matches!(
            rules.default_action(),
            qioqio_contract::RuleAction::Route { model, .. } if model == "default-model"
        ));
    }
}
