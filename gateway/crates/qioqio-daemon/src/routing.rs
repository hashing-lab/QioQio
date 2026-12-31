//! Stage 04 daemon 路由引擎、Routing Groups、Intent Routing 与有序规则 CRUD 持久化。
//!
//! 职责与约束：
//! - 唯一评估真相在 [`qioqio_policy::routing_engine`] 与 [`OrderedRuleStore`]；
//! - 每次配置变更递增单调 `config_version`，并原子 0600 写入 `routing-groups.json` / `intent-routing.json` / `rules.json`；
//! - 运行中请求在入口按 `freeze_snapshot()` 冻结整份路由配置，避免并发写破坏在途请求；
//! - Intent Classifier 与主候选路由解耦且可选：超时、HTTP 失败、无效 JSON 或模型不可用均确定性回退，绝不丢请求。

use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use http::Method;
use qioqio_contract::{
    AffinityMode, AttemptRecord, FailoverPolicy, FailureKind, FallbackInfo, IntentDecisionTrace,
    IntentRouterConfig, Model, PolicyDecision, ProviderCircuitSnapshot, ProviderHealth,
    ProviderProtocol, RoutingCandidate, RoutingExplanation, RoutingGroup, RoutingStrategy, Rule,
    RuleAction, RuleMatch, RuleOrigin, Strategy, SubscriptionAccount,
};
use qioqio_gateway::PolicyPlane;
use qioqio_gateway::llm::{
    KeyResolver, LiveRouteResolver, RouteOutcome, RoutePlan, adapter_kind_or_error, parse_base_url,
};
use qioqio_platform::keychain::KeychainBackend;
use qioqio_policy::failover::{
    CircuitAccess, CircuitBreakerRegistry, check_protocol_failover_compatibility,
    classify_retry_decision, resolve_session_key,
};
use qioqio_policy::routing_engine::{
    CandidateRuntimeFacts, ProviderHealthSnapshot, RoutingEngineConfig, RoutingRequestContext,
    RoutingRuntimeState, build_classifier_input_summary, evaluate_intent_rule_based,
    parse_classifier_json_output, resolve_group, validate_routing_group,
};
use qioqio_policy::rules::{OrderedRuleStore, RoutingRule, RulePatch, RuleUpdate};
use qioqio_policy::{AppIdentity, ProviderRegistry};
use serde::{Deserialize, Serialize};

use crate::events::now_unix_ms;
use crate::models::ModelCatalogStore;
use crate::paths::write_private_atomic;
use crate::providers::{KeychainKeyStore, http_request_bytes, scrub_secrets};
use crate::subscriptions::{ScopedSubscriptionCredentialReader, SubscriptionStore};

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RoutingGroupsFileDoc {
    version: u64,
    #[serde(default)]
    groups: BTreeMap<String, RoutingGroup>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct IntentRoutingFileDoc {
    #[serde(default)]
    config_version: u64,
    #[serde(default)]
    intent: IntentRouterConfig,
}

#[derive(Debug, Default)]
struct RoutingStoreInner {
    config: RoutingEngineConfig,
    state: RoutingRuntimeState,
    circuits: CircuitBreakerRegistry,
}

/// 线程安全 Routing Groups + Intent Routing 管理与解释存储。
#[derive(Debug)]
pub struct RoutingStore {
    groups_path: Option<PathBuf>,
    intent_path: Option<PathBuf>,
    inner: Mutex<RoutingStoreInner>,
}

/// Group PATCH 字段。
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GroupPatchInput {
    pub name: Option<String>,
    pub description: Option<String>,
    pub enabled: Option<bool>,
    pub strategy: Option<RoutingStrategy>,
    pub default_model: Option<String>,
    pub candidates: Option<Vec<RoutingCandidate>>,
    pub fallback_group_id: Option<String>,
    pub affinity_mode: Option<AffinityMode>,
    pub failover_policy: Option<FailoverPolicy>,
}

/// 删除 Group 错误。
#[derive(Debug)]
pub enum GroupDeleteError {
    NotFound,
    InUse(Vec<String>),
    Storage(String),
}

/// `POST /api/routing/explain` 请求载荷。
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExplainRouteInput {
    #[serde(default)]
    pub group_id: Option<String>,
    #[serde(default)]
    pub matched_rule_id: Option<String>,
    #[serde(default)]
    pub agent_id: Option<String>,
    #[serde(default)]
    pub endpoint_id: Option<String>,
    #[serde(default)]
    pub requested_model: Option<String>,
    #[serde(default)]
    pub required_api_family: Option<String>,
    #[serde(default)]
    pub required_context_tokens: Option<u64>,
    #[serde(default)]
    pub reasoning_effort: Option<String>,
    #[serde(default)]
    pub prompt_snippet: Option<String>,
    #[serde(default)]
    pub session_id: Option<String>,
    #[serde(default)]
    pub explicit_session_header: Option<String>,
    #[serde(default)]
    pub explicit_session_body: Option<String>,
    #[serde(default)]
    pub launch_session_id: Option<String>,
    #[serde(default)]
    pub source_adapter: Option<String>,
    #[serde(default)]
    pub has_tool_calls: bool,
    #[serde(default)]
    pub use_intent: Option<bool>,
    #[serde(default)]
    pub simulated_now_secs: Option<f64>,
}

/// `POST /api/routing/simulate-failover` 请求载荷。
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SimulateFailoverInput {
    pub group_id: String,
    #[serde(default)]
    pub session_id: Option<String>,
    #[serde(default)]
    pub source_adapter: Option<String>,
    #[serde(default)]
    pub has_tool_calls: bool,
    #[serde(default = "default_sim_idempotent")]
    pub is_idempotent: bool,
    #[serde(default)]
    pub bytes_delivered: u64,
    #[serde(default)]
    pub simulated_failures: Vec<FailureKind>,
    #[serde(default)]
    pub simulated_now_secs: Option<f64>,
}

fn default_sim_idempotent() -> bool {
    true
}

impl RoutingStore {
    /// 纯内存测试实例。
    #[must_use]
    pub fn in_memory() -> Self {
        Self {
            groups_path: None,
            intent_path: None,
            inner: Mutex::new(RoutingStoreInner {
                config: RoutingEngineConfig {
                    version: 1,
                    ..RoutingEngineConfig::default()
                },
                state: RoutingRuntimeState::default(),
                circuits: CircuitBreakerRegistry::default(),
            }),
        }
    }

    /// 从 `<home>/config/routing-groups.json` 与 `intent-routing.json` 加载。
    #[must_use]
    pub fn load_or_init(groups_path: PathBuf, intent_path: PathBuf) -> Self {
        let g_doc = std::fs::read_to_string(&groups_path)
            .ok()
            .and_then(|raw| serde_json::from_str::<RoutingGroupsFileDoc>(&raw).ok())
            .unwrap_or_default();
        let i_doc = std::fs::read_to_string(&intent_path)
            .ok()
            .and_then(|raw| serde_json::from_str::<IntentRoutingFileDoc>(&raw).ok())
            .unwrap_or_default();
        let version = g_doc.version.max(i_doc.config_version).max(1);
        Self {
            groups_path: Some(groups_path),
            intent_path: Some(intent_path),
            inner: Mutex::new(RoutingStoreInner {
                config: RoutingEngineConfig {
                    version,
                    groups: g_doc.groups,
                    intent: i_doc.intent,
                },
                state: RoutingRuntimeState::default(),
                circuits: CircuitBreakerRegistry::default(),
            }),
        }
    }

    /// 冻结当前配置快照（请求开始时调用，隔离后续 Control API 修改）。
    #[must_use]
    pub fn freeze_snapshot(&self) -> RoutingEngineConfig {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .config
            .clone()
    }

    #[must_use]
    pub fn list_groups(&self) -> (u64, Vec<RoutingGroup>) {
        let guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        (
            guard.config.version,
            guard.config.groups.values().cloned().collect(),
        )
    }

    #[must_use]
    pub fn intent_snapshot(&self) -> (u64, IntentRouterConfig) {
        let guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        (guard.config.version, guard.config.intent.clone())
    }

    /// 新增 Routing Group（校验无环与最大嵌套深度），递增版本号并落盘。
    ///
    /// # Errors
    /// ID 重复、存在循环/超深嵌套或持久化失败。
    pub fn create_group(
        &self,
        mut group: RoutingGroup,
        now_ms: f64,
    ) -> Result<(u64, RoutingGroup), String> {
        group.id = group.id.trim().to_string();
        group.name = group.name.trim().to_string();
        group.updated_at = Some(now_ms);
        let (ver, doc) = {
            let mut guard = self
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if guard.config.groups.contains_key(&group.id) {
                return Err(format!("routing group '{}' already exists", group.id));
            }
            validate_routing_group(&group, &guard.config.groups).map_err(|e| e.to_string())?;
            guard.config.version += 1;
            guard.config.groups.insert(group.id.clone(), group.clone());
            (
                guard.config.version,
                RoutingGroupsFileDoc {
                    version: guard.config.version,
                    groups: guard.config.groups.clone(),
                },
            )
        };
        if let Some(path) = self.groups_path.as_deref() {
            write_json(path, &doc)?;
        }
        Ok((ver, group))
    }

    /// 原位更新 Routing Group 并递增版本号。
    ///
    /// # Errors
    /// 环检测失败或写盘失败。
    pub fn patch_group(
        &self,
        group_id: &str,
        patch: GroupPatchInput,
        now_ms: f64,
    ) -> Result<Option<(u64, RoutingGroup)>, String> {
        let res = {
            let mut guard = self
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some(existing) = guard.config.groups.get(group_id).cloned() else {
                return Ok(None);
            };
            let mut updated = existing;
            if let Some(name) = patch.name
                && !name.trim().is_empty()
            {
                updated.name = name.trim().to_string();
            }
            if let Some(desc) = patch.description {
                updated.description = if desc.trim().is_empty() {
                    None
                } else {
                    Some(desc)
                };
            }
            if let Some(enabled) = patch.enabled {
                updated.enabled = enabled;
            }
            if let Some(strategy) = patch.strategy {
                updated.strategy = strategy;
            }
            if let Some(default_model) = patch.default_model {
                updated.default_model = if default_model.trim().is_empty() {
                    None
                } else {
                    Some(default_model)
                };
            }
            if let Some(candidates) = patch.candidates {
                updated.candidates = candidates;
            }
            if let Some(fb) = patch.fallback_group_id {
                updated.fallback_group_id = if fb.trim().is_empty() { None } else { Some(fb) };
            }
            if let Some(am) = patch.affinity_mode {
                updated.affinity_mode = am;
            }
            if let Some(fp) = patch.failover_policy {
                updated.failover_policy = fp;
            }
            updated.updated_at = Some(now_ms);
            validate_routing_group(&updated, &guard.config.groups).map_err(|e| e.to_string())?;
            guard.config.version += 1;
            guard
                .config
                .groups
                .insert(group_id.to_string(), updated.clone());
            (
                guard.config.version,
                updated,
                RoutingGroupsFileDoc {
                    version: guard.config.version,
                    groups: guard.config.groups.clone(),
                },
            )
        };
        if let Some(path) = self.groups_path.as_deref() {
            write_json(path, &res.2)?;
        }
        Ok(Some((res.0, res.1)))
    }

    /// 删除 Routing Group；若被规则 / 其他 Group / Intent 引用且 `force=false` 返回 `InUse`。
    pub fn delete_group(
        &self,
        group_id: &str,
        force: bool,
        plane: &PolicyPlane,
        rules_path: &Path,
    ) -> Result<u64, GroupDeleteError> {
        let target_provider_ref = format!("group:{group_id}");
        let current_rules = plane.rules();
        let referencing_rules: Vec<String> = current_rules
            .ordered_rules()
            .iter()
            .filter_map(|r| match &r.action {
                RuleAction::Route {
                    provider,
                    fallback_provider,
                    ..
                } if provider == &target_provider_ref
                    || fallback_provider.as_deref() == Some(target_provider_ref.as_str()) =>
                {
                    Some(format!("rule:{}", r.id))
                }
                _ => None,
            })
            .collect();

        let (version, groups_doc, intent_doc) = {
            let mut guard = self
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if !guard.config.groups.contains_key(group_id) {
                return Err(GroupDeleteError::NotFound);
            }
            let mut refs = referencing_rules.clone();
            for (gid, g) in &guard.config.groups {
                if gid == group_id {
                    continue;
                }
                if g.fallback_group_id.as_deref() == Some(group_id)
                    || g.candidates
                        .iter()
                        .any(|c| c.nested_group_id.as_deref() == Some(group_id))
                {
                    refs.push(format!("group:{gid}"));
                }
            }
            if guard.config.intent.default_group_id.as_deref() == Some(group_id) {
                refs.push("intent:default".into());
            }
            for cat in &guard.config.intent.categories {
                if cat.target_group_id == group_id {
                    refs.push(format!("intent:{}", cat.id));
                }
            }

            if !refs.is_empty() && !force {
                return Err(GroupDeleteError::InUse(refs));
            }

            if force {
                for g in guard.config.groups.values_mut() {
                    if g.fallback_group_id.as_deref() == Some(group_id) {
                        g.fallback_group_id = None;
                    }
                    g.candidates
                        .retain(|c| c.nested_group_id.as_deref() != Some(group_id));
                }
                if guard.config.intent.default_group_id.as_deref() == Some(group_id) {
                    guard.config.intent.default_group_id = None;
                }
                guard
                    .config
                    .intent
                    .categories
                    .retain(|cat| cat.target_group_id != group_id);
            }

            guard.config.groups.remove(group_id);
            guard.config.version += 1;
            let ver = guard.config.version;
            (
                ver,
                RoutingGroupsFileDoc {
                    version: ver,
                    groups: guard.config.groups.clone(),
                },
                IntentRoutingFileDoc {
                    config_version: ver,
                    intent: guard.config.intent.clone(),
                },
            )
        };

        if !referencing_rules.is_empty() && force {
            let mut doc = current_rules.to_document();
            for r in &mut doc.rules {
                if let RuleAction::Route {
                    model,
                    provider,
                    fallback_provider,
                } = &r.action
                {
                    if provider == &target_provider_ref {
                        if let Some(fb) = fallback_provider
                            .clone()
                            .filter(|f| !f.is_empty() && f != &target_provider_ref)
                        {
                            r.action = RuleAction::Route {
                                model: model.clone(),
                                provider: fb,
                                fallback_provider: None,
                            };
                        } else {
                            r.action = RuleAction::Keep;
                        }
                    } else if fallback_provider.as_deref() == Some(target_provider_ref.as_str()) {
                        r.action = RuleAction::Route {
                            model: model.clone(),
                            provider: provider.clone(),
                            fallback_provider: None,
                        };
                    }
                }
            }
            let next_store = OrderedRuleStore::from_document(&doc)
                .map_err(|e| GroupDeleteError::Storage(e.to_string()))?;
            write_json(rules_path, &next_store.to_document()).map_err(GroupDeleteError::Storage)?;
            plane.update_rules(next_store);
        }

        if let Some(path) = self.groups_path.as_deref() {
            write_json(path, &groups_doc).map_err(GroupDeleteError::Storage)?;
        }
        if let Some(path) = self.intent_path.as_deref() {
            write_json(path, &intent_doc).map_err(GroupDeleteError::Storage)?;
        }
        Ok(version)
    }

    /// 整体更新 Intent Router 配置，递增版本号并原子写盘。
    ///
    /// # Errors
    /// 写盘失败。
    pub fn put_intent_config(
        &self,
        intent: IntentRouterConfig,
    ) -> Result<(u64, IntentRouterConfig), String> {
        let (ver, doc) = {
            let mut guard = self
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.config.version += 1;
            let ver = guard.config.version;
            guard.config.intent = intent.clone();
            (
                ver,
                IntentRoutingFileDoc {
                    config_version: ver,
                    intent: intent.clone(),
                },
            )
        };
        if let Some(path) = self.intent_path.as_deref() {
            write_json(path, &doc)?;
        }
        Ok((ver, intent))
    }

    /// 使用请求开始时冻结的配置快照执行完整 7 步可解释路由决策（支持可选解耦 Intent 分类）。
    pub async fn explain_route(
        &self,
        input: ExplainRouteInput,
        plane: &PolicyPlane,
        models: &ModelCatalogStore,
        subscriptions: &SubscriptionStore,
        key_store: &KeychainKeyStore,
        now_secs: f64,
    ) -> RoutingExplanation {
        let snapshot = self.freeze_snapshot();
        self.explain_with_snapshot(
            &snapshot,
            input,
            plane,
            models,
            subscriptions,
            key_store,
            now_secs,
        )
        .await
    }

    /// 对显式传入的冻结快照运行完整可解释路由（便于测试与在途请求严格隔离）。
    #[allow(clippy::too_many_arguments)]
    pub async fn explain_with_snapshot(
        &self,
        snapshot: &RoutingEngineConfig,
        input: ExplainRouteInput,
        plane: &PolicyPlane,
        models: &ModelCatalogStore,
        subscriptions: &SubscriptionStore,
        key_store: &KeychainKeyStore,
        now_secs: f64,
    ) -> RoutingExplanation {
        let eval_now = input.simulated_now_secs.unwrap_or(now_secs);
        let resolved_session = resolve_session_key(
            input
                .explicit_session_header
                .as_deref()
                .or(input.session_id.as_deref()),
            input.explicit_session_body.as_deref(),
            input.launch_session_id.as_deref(),
            input.agent_id.as_deref(),
            input.endpoint_id.as_deref(),
            input.requested_model.as_deref(),
        );
        let req = RoutingRequestContext {
            agent_id: input.agent_id.clone(),
            endpoint_id: input.endpoint_id.clone(),
            requested_model: input.requested_model.clone(),
            required_api_family: input.required_api_family.clone(),
            required_context_tokens: input.required_context_tokens,
            reasoning_effort: input.reasoning_effort.clone(),
            prompt_snippet: input.prompt_snippet.clone(),
            session_id: resolved_session.key,
            session_key_source: resolved_session.source,
            session_key_limitation: resolved_session.limitation,
            now_secs: eval_now,
        };

        let mut intent_trace: Option<IntentDecisionTrace> = None;
        let use_intent = input.use_intent.unwrap_or(snapshot.intent.enabled);
        let mut chosen_group = input.group_id.clone();

        if use_intent && snapshot.intent.enabled {
            let (resolved_group, trace) = self
                .classify_intent(snapshot, &req, plane, key_store, input.group_id.as_deref())
                .await;
            if resolved_group.is_some() {
                chosen_group = resolved_group;
            }
            intent_trace = Some(trace);
        }

        let Some(target_group_id) = chosen_group
            .or_else(|| snapshot.intent.default_group_id.clone())
            .filter(|s| !s.trim().is_empty())
        else {
            return RoutingExplanation {
                config_version: snapshot.version,
                matched_rule_id: input.matched_rule_id,
                intent: intent_trace,
                session_key_source: Some(req.session_key_source),
                session_key_limitation: req.session_key_limitation,
                fallback_reason: Some("no_target_group_specified".into()),
                ..RoutingExplanation::default()
            };
        };

        let providers_opt = plane.providers();
        let catalog = models.list_catalog();
        let sub_accounts = subscriptions.list(eval_now);
        let half_open_probe_limit = snapshot
            .groups
            .get(&target_group_id)
            .map_or(1, |g| g.failover_policy.half_open_probe_limit.max(1));
        let circuits_copy = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .circuits
            .clone();

        let facts_fn = |cand: &RoutingCandidate| -> CandidateRuntimeFacts {
            build_candidate_facts(
                cand,
                providers_opt.as_deref(),
                &catalog,
                &sub_accounts,
                &circuits_copy,
                half_open_probe_limit,
                eval_now,
            )
        };

        let mut exp = {
            let mut guard = self
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            resolve_group(snapshot, &target_group_id, &req, facts_fn, &mut guard.state)
        };
        exp.matched_rule_id = input.matched_rule_id;
        exp.intent = intent_trace;
        exp
    }

    /// 返回当前全量 Provider 熔断快照与活跃 Session Affinity 绑定计数。
    pub fn circuit_snapshots(&self, now_secs: f64) -> (Vec<ProviderCircuitSnapshot>, usize) {
        let guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let active_sessions = guard.state.session_affinity.len();
        let circuits = guard.circuits.snapshots(now_secs);
        (circuits, active_sessions)
    }

    /// 占用或确认一个实时熔断槽位（用于 HalfOpen 限流探测）。
    pub fn try_acquire_circuit_slot(
        &self,
        provider_id: &str,
        now_secs: f64,
        half_open_probe_limit: u32,
    ) -> CircuitAccess {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard
            .circuits
            .check_access(provider_id, now_secs, half_open_probe_limit.max(1))
    }

    /// 依据真实上游 HTTP / 传输结果更新熔断器（仅影响后续请求，不重试当前已提交请求）。
    pub fn record_upstream_outcome(
        &self,
        provider_id: &str,
        group_id: Option<&str>,
        status: Option<u16>,
        transport_err: bool,
        now_secs: f64,
    ) {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let cooldown_secs = group_id
            .and_then(|gid| guard.config.groups.get(gid))
            .map_or(30, |g| g.failover_policy.cooldown_secs.max(1));
        if transport_err {
            guard.circuits.record_failure(
                provider_id,
                FailureKind::ConnectFailed,
                now_secs,
                cooldown_secs,
            );
            return;
        }
        match status {
            Some(429) => guard.circuits.record_failure(
                provider_id,
                FailureKind::HttpRateLimited,
                now_secs,
                cooldown_secs,
            ),
            Some(401 | 403) => guard.circuits.record_failure(
                provider_id,
                FailureKind::HttpAuthError,
                now_secs,
                cooldown_secs,
            ),
            Some(s) if s >= 500 => guard.circuits.record_failure(
                provider_id,
                FailureKind::HttpServerError,
                now_secs,
                cooldown_secs,
            ),
            Some(s) if s >= 400 => guard.circuits.record_failure(
                provider_id,
                FailureKind::HttpClientError,
                now_secs,
                cooldown_secs,
            ),
            _ => guard.circuits.record_success(provider_id),
        }
    }

    /// 清理会话粘性状态（指定 `session_id` 时按显式/前缀变体精确清理；为 `None` 时全部清空），返回清理条数。
    pub fn clear_sessions(&self, session_id: Option<&str>) -> usize {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let filter = session_id.map(str::trim).filter(|s| !s.is_empty());
        if let Some(target) = filter {
            let candidates = [
                target.to_string(),
                format!("hdr:{target}"),
                format!("body:{target}"),
                format!("launch:{target}"),
            ];
            let mut removed = 0usize;
            for key in &candidates {
                if guard.state.session_affinity.remove(key).is_some() {
                    removed += 1;
                }
                guard.state.session_intent.remove(key);
            }
            removed
        } else {
            let count = guard.state.session_affinity.len();
            guard.state.session_affinity.clear();
            guard.state.session_intent.clear();
            count
        }
    }

    /// 模拟请求故障切换与熔断器状态流转（执行真实 `resolve_group`、`check_access`、`check_protocol_failover_compatibility` 与 `classify_retry_decision`）。
    pub fn simulate_failover(
        &self,
        input: SimulateFailoverInput,
        plane: &PolicyPlane,
        models: &ModelCatalogStore,
        subscriptions: &SubscriptionStore,
        now_secs: f64,
    ) -> RoutingExplanation {
        let eval_now = input.simulated_now_secs.unwrap_or(now_secs);
        let snapshot = self.freeze_snapshot();
        let resolved_session =
            resolve_session_key(input.session_id.as_deref(), None, None, None, None, None);
        let req = RoutingRequestContext {
            session_id: resolved_session.key,
            session_key_source: resolved_session.source,
            session_key_limitation: resolved_session.limitation,
            now_secs: eval_now,
            ..RoutingRequestContext::default()
        };

        let Some(group) = snapshot.groups.get(&input.group_id) else {
            return RoutingExplanation {
                config_version: snapshot.version,
                group_id: Some(input.group_id),
                session_key_source: Some(req.session_key_source),
                session_key_limitation: req.session_key_limitation,
                fallback_reason: Some("group_not_found".into()),
                ..RoutingExplanation::default()
            };
        };

        let policy = group.failover_policy.clone();
        let affinity_mode = group.affinity_mode;
        let providers_opt = plane.providers();
        let catalog = models.list_catalog();
        let sub_accounts = subscriptions.list(eval_now);
        let circuits_copy = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .circuits
            .clone();

        let facts_fn = |cand: &RoutingCandidate| -> CandidateRuntimeFacts {
            build_candidate_facts(
                cand,
                providers_opt.as_deref(),
                &catalog,
                &sub_accounts,
                &circuits_copy,
                policy.half_open_probe_limit,
                eval_now,
            )
        };

        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut exp = resolve_group(&snapshot, &input.group_id, &req, facts_fn, &mut guard.state);
        if exp.strict_error.is_some() || exp.ranked_candidates.is_empty() {
            return exp;
        }

        // 将当前选中候选置于尝试序列首位，其余合格候选保持原有排序紧随其后。
        let first_idx = exp
            .ranked_candidates
            .iter()
            .position(|c| {
                c.provider_id == exp.selected_provider
                    && (exp.selected_account_id.is_none()
                        || c.account_id == exp.selected_account_id)
            })
            .unwrap_or(0);
        let mut attempt_order = Vec::with_capacity(exp.ranked_candidates.len());
        attempt_order.push(exp.ranked_candidates[first_idx].clone());
        for (idx, item) in exp.ranked_candidates.iter().enumerate() {
            if idx != first_idx {
                attempt_order.push(item.clone());
            }
        }

        let mut attempt_num = 1u8;
        let mut sim_failures = input.simulated_failures.into_iter().peekable();
        let mut exhausted = true;

        for rc in attempt_order {
            let pid = rc.provider_id.clone().unwrap_or_default();

            // 1. 协议语义兼容校验（严格禁止跨 Anthropic ↔ OpenAI Chat ↔ OpenAI Responses 静默转发）。
            if let Some(ref src_adapter) = input.source_adapter
                && !src_adapter.trim().is_empty()
                && let Some(ref reg) = providers_opt
                && let Some(meta) = reg.get(&pid)
                && let Err(proto_err) = check_protocol_failover_compatibility(
                    src_adapter,
                    meta.protocol,
                    input.has_tool_calls,
                )
            {
                let decision = classify_retry_decision(
                    FailureKind::ProtocolIncompatible,
                    &policy,
                    attempt_num,
                    input.bytes_delivered,
                    input.is_idempotent,
                    affinity_mode,
                );
                exp.attempts.push(AttemptRecord {
                    attempt: attempt_num,
                    candidate_id: rc.candidate_id.clone(),
                    provider_id: pid,
                    model_id: rc.model_id.clone(),
                    account_id: rc.account_id.clone(),
                    failure_kind: Some(FailureKind::ProtocolIncompatible),
                    http_status: None,
                    latency_ms: 0.0,
                    outcome: "skipped_protocol_incompatible".into(),
                    reason: Some(proto_err.clone()),
                });
                if !decision.allow_retry_or_failover {
                    exp.selected_provider = None;
                    exp.selected_model = None;
                    exp.selected_account_id = None;
                    if affinity_mode == AffinityMode::Strict {
                        exp.strict_error = Some(decision.reason.clone());
                    }
                    exp.fallback_reason = Some(decision.reason);
                    exhausted = false;
                    break;
                }
                exp.failover_used = true;
                exp.failover_reason = Some(proto_err);
                attempt_num = attempt_num.saturating_add(1);
                continue;
            }

            // 2. 熔断与半开探测限额检查。
            let access = guard
                .circuits
                .check_access(&pid, eval_now, policy.half_open_probe_limit);
            if matches!(
                access,
                CircuitAccess::OpenBlocked | CircuitAccess::HalfOpenSaturated
            ) {
                let reason = if access == CircuitAccess::OpenBlocked {
                    "circuit_open_blocked".to_string()
                } else {
                    "half_open_probe_saturated".to_string()
                };
                exp.attempts.push(AttemptRecord {
                    attempt: attempt_num,
                    candidate_id: rc.candidate_id.clone(),
                    provider_id: pid,
                    model_id: rc.model_id.clone(),
                    account_id: rc.account_id.clone(),
                    failure_kind: None,
                    http_status: None,
                    latency_ms: 0.0,
                    outcome: reason.clone(),
                    reason: Some(reason.clone()),
                });
                if affinity_mode == AffinityMode::Strict {
                    exp.selected_provider = None;
                    exp.selected_model = None;
                    exp.selected_account_id = None;
                    exp.strict_error = Some("strict_affinity_no_silent_switch".into());
                    exp.fallback_reason = Some(reason);
                    exhausted = false;
                    break;
                }
                attempt_num = attempt_num.saturating_add(1);
                continue;
            }

            // 3. 应用注入的故障序列或按成功结束。
            if let Some(kind) = sim_failures.next() {
                let decision = classify_retry_decision(
                    kind,
                    &policy,
                    attempt_num,
                    input.bytes_delivered,
                    input.is_idempotent,
                    affinity_mode,
                );
                if decision.trip_circuit {
                    guard
                        .circuits
                        .record_failure(&pid, kind, eval_now, policy.cooldown_secs);
                } else if access == CircuitAccess::HalfOpenProbe {
                    // 非熔断型客户端错误/取消也释放探测占位。
                    guard
                        .circuits
                        .record_failure(&pid, kind, eval_now, policy.cooldown_secs);
                }
                let http_status = match kind {
                    FailureKind::HttpAuthError => Some(401),
                    FailureKind::HttpRateLimited => Some(429),
                    FailureKind::HttpServerError => Some(502),
                    FailureKind::HttpClientError => Some(400),
                    _ => None,
                };
                exp.attempts.push(AttemptRecord {
                    attempt: attempt_num,
                    candidate_id: rc.candidate_id.clone(),
                    provider_id: pid,
                    model_id: rc.model_id.clone(),
                    account_id: rc.account_id.clone(),
                    failure_kind: Some(kind),
                    http_status,
                    latency_ms: 8.0,
                    outcome: if decision.allow_retry_or_failover {
                        "failed_will_failover".into()
                    } else {
                        "aborted_no_failover".into()
                    },
                    reason: Some(decision.reason.clone()),
                });
                if !decision.allow_retry_or_failover {
                    exp.selected_provider = None;
                    exp.selected_model = None;
                    exp.selected_account_id = None;
                    if affinity_mode == AffinityMode::Strict {
                        exp.strict_error = Some(decision.reason.clone());
                    }
                    exp.fallback_reason = Some(decision.reason);
                    exhausted = false;
                    break;
                }
                exp.failover_used = true;
                exp.failover_reason = Some(decision.reason);
                attempt_num = attempt_num.saturating_add(1);
            } else {
                guard.circuits.record_success(&pid);
                if matches!(
                    affinity_mode,
                    AffinityMode::Auto | AffinityMode::Session | AffinityMode::Strict
                ) && let Some(ref sid) = req.session_id
                {
                    guard.state.session_affinity.insert(
                        sid.clone(),
                        (input.group_id.clone(), rc.candidate_id.clone()),
                    );
                }
                exp.selected_provider = Some(pid.clone());
                exp.selected_model = rc.model_id.clone().or_else(|| group.default_model.clone());
                exp.selected_account_id = rc.account_id.clone();
                let outcome = if access == CircuitAccess::HalfOpenProbe {
                    "half_open_probe_succeeded".to_string()
                } else {
                    "succeeded".to_string()
                };
                exp.attempts.push(AttemptRecord {
                    attempt: attempt_num,
                    candidate_id: rc.candidate_id,
                    provider_id: pid,
                    model_id: exp.selected_model.clone(),
                    account_id: exp.selected_account_id.clone(),
                    failure_kind: None,
                    http_status: Some(200),
                    latency_ms: 12.0,
                    outcome,
                    reason: None,
                });
                exhausted = false;
                break;
            }
        }

        if exhausted {
            exp.selected_provider = None;
            exp.selected_model = None;
            exp.selected_account_id = None;
            if exp.fallback_reason.is_none() {
                exp.fallback_reason = Some("all_candidates_exhausted_or_incompatible".into());
            }
        }
        exp
    }

    async fn classify_intent(
        &self,
        snapshot: &RoutingEngineConfig,
        req: &RoutingRequestContext,
        plane: &PolicyPlane,
        key_store: &KeychainKeyStore,
        explicit_fallback_group: Option<&str>,
    ) -> (Option<String>, IntentDecisionTrace) {
        let intent_cfg = &snapshot.intent;
        let fallback_group = explicit_fallback_group
            .map(ToOwned::to_owned)
            .or_else(|| intent_cfg.default_group_id.clone());

        // 1. 仅当用户显式开启 Session-level Intent Persistence 且相同 sessionId 时才继承
        if intent_cfg.session_intent_persistence
            && let Some(ref sess_id) = req.session_id
            && !sess_id.trim().is_empty()
        {
            let cached_intent_id = self
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .state
                .session_intent
                .get(sess_id)
                .cloned();
            if let Some(intent_id) = cached_intent_id
                && let Some(cat) = intent_cfg
                    .categories
                    .iter()
                    .find(|c| c.enabled && c.id == intent_id)
            {
                return (
                    Some(cat.target_group_id.clone()),
                    IntentDecisionTrace {
                        enabled: true,
                        classifier: Some("session_persistence".into()),
                        matched_intent_id: Some(cat.id.clone()),
                        raw_confidence: None,
                        confidence_note: None,
                        latency_ms: Some(0.0),
                        matched_rule: Some("inherited from previous turn in same session".into()),
                        fallback_reason: None,
                        inherited_from_session: true,
                    },
                );
            }
        }

        // 2. 纯确定性规则条件匹配
        if let Some((cat_id, target_gid, reason)) = evaluate_intent_rule_based(intent_cfg, req) {
            self.record_session_intent(intent_cfg.session_intent_persistence, req, &cat_id);
            return (
                Some(target_gid),
                IntentDecisionTrace {
                    enabled: true,
                    classifier: Some("deterministic_rule".into()),
                    matched_intent_id: Some(cat_id),
                    raw_confidence: None,
                    confidence_note: None,
                    latency_ms: Some(0.0),
                    matched_rule: Some(reason),
                    fallback_reason: None,
                    inherited_from_session: false,
                },
            );
        }

        // 3. 可选解耦轻量分类模型（绝不通过待评估候选 Group 路由，避免循环依赖）
        let Some(ref clf_provider_id) = intent_cfg
            .classifier_provider_id
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .map(ToOwned::to_owned)
        else {
            return (
                fallback_group,
                IntentDecisionTrace {
                    enabled: true,
                    classifier: Some("rule_only".into()),
                    matched_intent_id: None,
                    raw_confidence: None,
                    confidence_note: None,
                    latency_ms: Some(0.0),
                    matched_rule: None,
                    fallback_reason: Some("no_rule_match_and_no_classifier_configured".into()),
                    inherited_from_session: false,
                },
            );
        };

        let valid_cats: Vec<String> = intent_cfg
            .categories
            .iter()
            .filter(|c| c.enabled)
            .map(|c| c.id.clone())
            .collect();
        if valid_cats.is_empty() {
            return (
                fallback_group,
                IntentDecisionTrace {
                    enabled: true,
                    classifier: Some(clf_provider_id.clone()),
                    matched_intent_id: None,
                    raw_confidence: None,
                    confidence_note: None,
                    latency_ms: Some(0.0),
                    matched_rule: None,
                    fallback_reason: Some("no_enabled_intent_categories".into()),
                    inherited_from_session: false,
                },
            );
        }

        let Some(meta) = plane
            .providers()
            .and_then(|reg| reg.get(clf_provider_id).cloned())
        else {
            return (
                fallback_group,
                IntentDecisionTrace {
                    enabled: true,
                    classifier: Some(clf_provider_id.clone()),
                    matched_intent_id: None,
                    raw_confidence: None,
                    confidence_note: None,
                    latency_ms: Some(0.0),
                    matched_rule: None,
                    fallback_reason: Some("classifier_provider_not_found".into()),
                    inherited_from_session: false,
                },
            );
        };
        if !meta.enabled || meta.health == qioqio_contract::ProviderHealth::Down {
            return (
                fallback_group,
                IntentDecisionTrace {
                    enabled: true,
                    classifier: Some(clf_provider_id.clone()),
                    matched_intent_id: None,
                    raw_confidence: None,
                    confidence_note: None,
                    latency_ms: Some(0.0),
                    matched_rule: None,
                    fallback_reason: Some("classifier_provider_unavailable".into()),
                    inherited_from_session: false,
                },
            );
        }

        let secret = key_store
            .scoped_reader(clf_provider_id)
            .read_key(clf_provider_id)
            .ok()
            .flatten()
            .map(|s| s.expose_secret().to_string())
            .unwrap_or_default();
        let clf_model = intent_cfg
            .classifier_model_id
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or("gpt-4o-mini");

        let prompt = build_classifier_input_summary(intent_cfg, req);
        let (url, headers, body_bytes) = build_classifier_http_payload(
            meta.protocol,
            &meta.base_url,
            &secret,
            clf_model,
            &prompt,
        );
        let timeout = Duration::from_millis(intent_cfg.timeout_ms.clamp(100, 15_000));
        let started = Instant::now();
        let resp =
            http_request_bytes(Method::POST, &url, &headers, Some(body_bytes), timeout).await;
        let elapsed_ms = (started.elapsed().as_secs_f64() * 1000.0 * 10.0).round() / 10.0;

        match resp {
            Ok((status, bytes)) if (200..300).contains(&status) => {
                let text = extract_classifier_message_text(&bytes).unwrap_or_default();
                let valid_refs: Vec<&str> = valid_cats.iter().map(String::as_str).collect();
                match parse_classifier_json_output(&text, &valid_refs) {
                    Ok((intent_id, conf)) => {
                        let target_gid = intent_cfg
                            .categories
                            .iter()
                            .find(|c| c.enabled && c.id == intent_id)
                            .map(|c| c.target_group_id.clone())
                            .or(fallback_group);
                        self.record_session_intent(
                            intent_cfg.session_intent_persistence,
                            req,
                            &intent_id,
                        );
                        (
                            target_gid,
                            IntentDecisionTrace {
                                enabled: true,
                                classifier: Some(format!("{clf_provider_id}:{clf_model}")),
                                matched_intent_id: Some(intent_id),
                                raw_confidence: conf,
                                confidence_note: conf.map(|_| {
                                    "self-reported model score; not calibrated statistical accuracy"
                                        .to_string()
                                }),
                                latency_ms: Some(elapsed_ms),
                                matched_rule: Some("llm_classifier".into()),
                                fallback_reason: None,
                                inherited_from_session: false,
                            },
                        )
                    }
                    Err(err) => (
                        fallback_group,
                        IntentDecisionTrace {
                            enabled: true,
                            classifier: Some(format!("{clf_provider_id}:{clf_model}")),
                            matched_intent_id: None,
                            raw_confidence: None,
                            confidence_note: None,
                            latency_ms: Some(elapsed_ms),
                            matched_rule: None,
                            fallback_reason: Some(scrub_secrets(&err, &[&secret])),
                            inherited_from_session: false,
                        },
                    ),
                }
            }
            Ok((status, _)) => (
                fallback_group,
                IntentDecisionTrace {
                    enabled: true,
                    classifier: Some(format!("{clf_provider_id}:{clf_model}")),
                    matched_intent_id: None,
                    raw_confidence: None,
                    confidence_note: None,
                    latency_ms: Some(elapsed_ms),
                    matched_rule: None,
                    fallback_reason: Some(format!("classifier_http_error:{status}")),
                    inherited_from_session: false,
                },
            ),
            Err(err) => (
                fallback_group,
                IntentDecisionTrace {
                    enabled: true,
                    classifier: Some(format!("{clf_provider_id}:{clf_model}")),
                    matched_intent_id: None,
                    raw_confidence: None,
                    confidence_note: None,
                    latency_ms: Some(elapsed_ms),
                    matched_rule: None,
                    fallback_reason: Some(scrub_secrets(&err, &[&secret])),
                    inherited_from_session: false,
                },
            ),
        }
    }

    fn record_session_intent(&self, persist: bool, req: &RoutingRequestContext, intent_id: &str) {
        if persist
            && let Some(ref sess_id) = req.session_id
            && !sess_id.trim().is_empty()
        {
            self.inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .state
                .session_intent
                .insert(sess_id.clone(), intent_id.to_string());
        }
    }
}

fn build_candidate_facts(
    cand: &RoutingCandidate,
    providers_opt: Option<&ProviderRegistry>,
    catalog: &[Model],
    sub_accounts: &[SubscriptionAccount],
    circuits: &CircuitBreakerRegistry,
    half_open_probe_limit: u32,
    now_secs: f64,
) -> CandidateRuntimeFacts {
    let mut facts = CandidateRuntimeFacts::default();
    let Some(reg) = providers_opt else {
        return facts;
    };
    let Some(ref pid) = cand.provider_id else {
        return facts;
    };
    let Some(meta) = reg.get(pid) else {
        return facts;
    };
    facts.provider_exists = true;
    facts.provider_enabled = meta.enabled;
    facts.provider_health = ProviderHealthSnapshot::from(meta.health);
    facts.provider_api_family = Some(api_family_word(meta.protocol).to_string());
    facts.observed_p50_ms = meta.p50;

    match circuits.peek_state(pid, now_secs, half_open_probe_limit) {
        CircuitAccess::Allowed | CircuitAccess::HalfOpenProbe => {}
        CircuitAccess::OpenBlocked => facts.circuit_open = true,
        CircuitAccess::HalfOpenSaturated => facts.circuit_probe_saturated = true,
    }

    let contract_p = reg.to_contract(meta);
    facts.credentials_ready = meta.local || contract_p.key_stored;

    if let Some(ref sub_id) = cand.subscription_account_id {
        if let Some(sub) = sub_accounts.iter().find(|s| &s.id == sub_id) {
            facts.subscription_status = Some(sub.auth_status);
            facts.credentials_ready = sub.token_stored;
            facts.quota.clone_from(&sub.quota);
        } else {
            facts.credentials_ready = false;
        }
    }

    if let Some(ref mid) = cand.model_id
        && let Some(m) = catalog.iter().find(|m| &m.id == mid)
        && let Some(entries) = &m.provider_entries
        && let Some(entry) = entries.iter().find(|e| &e.provider_id == pid)
    {
        facts.context_window = entry.context_window;
        facts.price_in_per_1m = entry.price_in_per_1m;
        facts.price_out_per_1m = entry.price_out_per_1m;
        if entry.api_family.is_some() {
            facts.provider_api_family.clone_from(&entry.api_family);
        }
    } else if let Some((pi, po)) = meta.price
        && (pi > 0.0 || po > 0.0)
    {
        facts.price_in_per_1m = Some(pi);
        facts.price_out_per_1m = Some(po);
    }
    if cand.subscription_account_id.is_none()
        && let Some(window) = cand.model_id.as_ref()
            .and_then(|id| meta.model_limits.get(id))
            .and_then(|limits| limits.context_window)
    {
        facts.context_window = Some(u64::from(window));
    }
    facts
}

fn api_family_word(protocol: ProviderProtocol) -> &'static str {
    match protocol {
        ProviderProtocol::OpenaiCompat
        | ProviderProtocol::OpenaiChat
        | ProviderProtocol::OpenaiResponses => "openai",
        ProviderProtocol::Anthropic => "anthropic",
        ProviderProtocol::Gemini => "gemini",
    }
}

fn build_classifier_http_payload(
    protocol: ProviderProtocol,
    base_url: &str,
    secret: &str,
    model: &str,
    prompt: &str,
) -> (String, Vec<(String, String)>, Vec<u8>) {
    let base = base_url.trim_end_matches('/');
    let mut headers = vec![("content-type".to_string(), "application/json".to_string())];
    match protocol {
        ProviderProtocol::Anthropic => {
            let url = if base.ends_with("/messages") {
                base.to_string()
            } else if base.ends_with("/v1") {
                format!("{base}/messages")
            } else {
                format!("{base}/v1/messages")
            };
            if !secret.is_empty() {
                headers.push(("x-api-key".to_string(), secret.to_string()));
                headers.push(("anthropic-version".to_string(), "2023-06-01".to_string()));
            }
            let body = serde_json::json!({
                "model": model,
                "max_tokens": 120,
                "messages": [{"role": "user", "content": prompt}],
            });
            (url, headers, serde_json::to_vec(&body).unwrap_or_default())
        }
        ProviderProtocol::Gemini => {
            let url = if base.contains(":generateContent") {
                base.to_string()
            } else if base.ends_with("/v1beta") || base.ends_with("/v1") {
                format!("{base}/models/{model}:generateContent")
            } else {
                format!("{base}/v1beta/models/{model}:generateContent")
            };
            if !secret.is_empty() {
                headers.push(("x-goog-api-key".to_string(), secret.to_string()));
            }
            let body = serde_json::json!({
                "contents": [{"role": "user", "parts": [{"text": prompt}]}],
                "generationConfig": {"temperature": 0, "maxOutputTokens": 120},
            });
            (url, headers, serde_json::to_vec(&body).unwrap_or_default())
        }
        _ => {
            let url = if base.ends_with("/chat/completions") {
                base.to_string()
            } else if base.ends_with("/v1") {
                format!("{base}/chat/completions")
            } else {
                format!("{base}/v1/chat/completions")
            };
            if !secret.is_empty() {
                headers.push(("authorization".to_string(), format!("Bearer {secret}")));
            }
            let body = serde_json::json!({
                "model": model,
                "temperature": 0,
                "max_tokens": 120,
                "messages": [{"role": "user", "content": prompt}],
            });
            (url, headers, serde_json::to_vec(&body).unwrap_or_default())
        }
    }
}

fn extract_classifier_message_text(bytes: &[u8]) -> Option<String> {
    let val: serde_json::Value = serde_json::from_slice(bytes).ok()?;
    if let Some(txt) = val
        .get("choices")
        .and_then(|c| c.get(0))
        .and_then(|c| c.get("message"))
        .and_then(|m| m.get("content"))
        .and_then(|s| s.as_str())
    {
        return Some(txt.to_string());
    }
    if let Some(txt) = val
        .get("content")
        .and_then(|c| c.get(0))
        .and_then(|c| c.get("text"))
        .and_then(|s| s.as_str())
    {
        return Some(txt.to_string());
    }
    if let Some(txt) = val
        .get("candidates")
        .and_then(|c| c.get(0))
        .and_then(|c| c.get("content"))
        .and_then(|c| c.get("parts"))
        .and_then(|p| p.get(0))
        .and_then(|p| p.get("text"))
        .and_then(|s| s.as_str())
    {
        return Some(txt.to_string());
    }
    if val.get("intent").is_some() {
        return serde_json::to_string(&val).ok();
    }
    None
}

// ---------------------------------------------------------------------------
// Ordered Rules CRUD + 0600 原子持久化
// ---------------------------------------------------------------------------

/// 列出全部规则（含末尾合成的 `default` 规则视图，与前端 `Routing.tsx` 对齐）。
#[must_use]
pub fn list_canonical_rules(plane: &PolicyPlane) -> Vec<Rule> {
    list_canonical_rules_with_hits(plane, &BTreeMap::new())
}

/// 列出全部规则并融合过去 24 小时真实请求命中统计 (`hits24h`, `lastHitAt`)。
#[must_use]
pub fn list_canonical_rules_with_hits(
    plane: &PolicyPlane,
    hits: &BTreeMap<String, (u64, f64)>,
) -> Vec<Rule> {
    let store = plane.rules();
    let ordered = store.ordered_rules();
    let mut out: Vec<Rule> = ordered
        .iter()
        .map(|r| {
            let mut item = r.to_contract();
            if let Some((count, last_ts)) = hits.get(&item.id) {
                item.hits24h = *count;
                item.last_hit_at = (*last_ts > 0.0).then_some(*last_ts);
            }
            item
        })
        .collect();
    let max_order = out.iter().map(|r| r.order).max().unwrap_or(0);
    let (def_hits, def_last) = hits
        .get("default")
        .map(|(c, ts)| (*c, (*ts > 0.0).then_some(*ts)))
        .unwrap_or((0, None));
    out.push(Rule {
        id: "default".to_string(),
        name: "Default".to_string(),
        enabled: true,
        origin: RuleOrigin::Default,
        order: max_order + 100,
        match_: RuleMatch::default(),
        action: store.default_action().clone(),
        hits24h: def_hits,
        last_hit_at: def_last,
        updated_at: None,
    });
    out
}

/// 真实数据面动态路由解析器（连接 Routing Group / Intent / Model Catalog / Subscription Credentials / 熔断反馈）。
pub struct DaemonLiveRouteResolver {
    routing: Arc<RoutingStore>,
    models: Arc<ModelCatalogStore>,
    subscriptions: Arc<SubscriptionStore>,
    key_store: Arc<KeychainKeyStore>,
    keychain: Arc<dyn KeychainBackend>,
    keys: KeyResolver,
    plane: Arc<PolicyPlane>,
}

struct PlanProviderRequest<'a> {
    provider_id: &'a str,
    logical_model: &'a str,
    model_source: String,
    routing_group_id: Option<String>,
    account_id: Option<String>,
    fallback: Option<FallbackInfo>,
}

impl DaemonLiveRouteResolver {
    /// 组装运行期动态路由解析器。
    #[must_use]
    pub fn new(
        routing: Arc<RoutingStore>,
        models: Arc<ModelCatalogStore>,
        subscriptions: Arc<SubscriptionStore>,
        key_store: Arc<KeychainKeyStore>,
        keychain: Arc<dyn KeychainBackend>,
        keys: KeyResolver,
        plane: Arc<PolicyPlane>,
    ) -> Self {
        Self {
            routing,
            models,
            subscriptions,
            key_store,
            keychain,
            keys,
            plane,
        }
    }

    fn resolve_plan_for_provider(
        &self,
        plane: &PolicyPlane,
        req: PlanProviderRequest<'_>,
    ) -> RouteOutcome {
        let PlanProviderRequest {
            provider_id,
            logical_model,
            model_source,
            routing_group_id,
            account_id,
            fallback,
        } = req;
        let mut effective_model = logical_model.to_string();
        if !logical_model.is_empty()
            && let Some(cat) = self.models.get_model(logical_model)
        {
            if !cat.enabled {
                return RouteOutcome::DegradeKeep {
                    detail: format!("model '{}' is disabled in Model Catalog", cat.id),
                };
            }
            if let Some(entries) = &cat.provider_entries
                && let Some(entry) = entries.iter().find(|e| e.provider_id == provider_id)
            {
                if !entry.enabled {
                    return RouteOutcome::DegradeKeep {
                        detail: format!(
                            "model '{}' is disabled for provider '{}' in Model Catalog",
                            cat.id, provider_id
                        ),
                    };
                }
                if !entry.provider_model_id.trim().is_empty() {
                    effective_model = entry.provider_model_id.trim().to_string();
                }
            }
        }

        let providers = plane.providers();
        let Some(meta) = providers
            .as_deref()
            .and_then(|registry| registry.get(provider_id))
        else {
            return RouteOutcome::DegradeKeep {
                detail: format!("route provider '{provider_id}' not in registry; degraded to keep"),
            };
        };
        if !meta.usable() {
            return RouteOutcome::DegradeKeep {
                detail: format!("route provider '{provider_id}' unavailable or disabled"),
            };
        }
        let (authority, use_tls, base_path) = match parse_base_url(&meta.base_url) {
            Ok(parts) => parts,
            Err(detail) => {
                return RouteOutcome::DegradeKeep {
                    detail: format!("provider base_url invalid: {detail}"),
                };
            }
        };

        let (authorization, api_key_header, anthropic_version) = if let Some(ref sub_id) =
            account_id
        {
            let reader =
                ScopedSubscriptionCredentialReader::new(sub_id, Arc::clone(&self.keychain));
            match reader.read_token_set(sub_id) {
                Ok(Some(tokens)) => (
                    Some(format!("Bearer {}", tokens.access_token)),
                    None,
                    (meta.protocol == ProviderProtocol::Anthropic)
                        .then(|| "2023-06-01".to_string()),
                ),
                Ok(None) => {
                    return RouteOutcome::DegradeKeep {
                        detail: format!("subscription account '{sub_id}' has no stored token"),
                    };
                }
                Err(err) => {
                    return RouteOutcome::DegradeKeep {
                        detail: format!("subscription token unavailable: {err}"),
                    };
                }
            }
        } else {
            match meta.protocol {
                ProviderProtocol::Anthropic => match self.keys.raw_key_for(provider_id) {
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
                ProviderProtocol::Gemini => match self.keys.raw_key_for(provider_id) {
                    Ok(raw) => (None, raw.map(|k| ("x-goog-api-key".to_string(), k)), None),
                    Err(err) => {
                        return RouteOutcome::DegradeKeep {
                            detail: format!("provider key unavailable: {err}; degraded to keep"),
                        };
                    }
                },
                _ => match self.keys.bearer_for(provider_id) {
                    Ok(bearer) => (bearer, None, None),
                    Err(err) => {
                        return RouteOutcome::DegradeKeep {
                            detail: format!("provider key unavailable: {err}; degraded to keep"),
                        };
                    }
                },
            }
        };

        RouteOutcome::Route(Box::new(RoutePlan {
            provider: provider_id.to_string(),
            model: effective_model,
            model_source,
            authority,
            use_tls,
            base_path,
            authorization,
            api_key_header,
            anthropic_version,
            routing_group_id,
            account_id,
            fallback,
        }))
    }
}

impl LiveRouteResolver for DaemonLiveRouteResolver {
    fn resolve_route<'a>(
        &'a self,
        plane: &'a PolicyPlane,
        decision: &'a PolicyDecision,
        identity: &'a AppIdentity,
        session_id: &'a str,
        requested_model: Option<&'a str>,
    ) -> Pin<Box<dyn Future<Output = Option<RouteOutcome>> + Send + 'a>> {
        Box::pin(async move {
            let adapter = decision.adapter.as_deref().unwrap_or("");
            if let Err(err) = adapter_kind_or_error(adapter) {
                return Some(RouteOutcome::Unsupported {
                    detail: err.to_string(),
                });
            }

            let raw_provider = decision.provider.as_deref().unwrap_or("").trim();
            if raw_provider.is_empty() {
                return Some(RouteOutcome::DegradeKeep {
                    detail: "route without provider degraded to keep".to_string(),
                });
            }

            if raw_provider.starts_with("group:") || raw_provider == "intent:auto" {
                let explicit_group = raw_provider
                    .strip_prefix("group:")
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToOwned::to_owned);
                let now_secs = now_unix_ms() as f64 / 1000.0;
                let intent_enabled = self.routing.intent_snapshot().1.enabled;
                let req_model = requested_model
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToOwned::to_owned)
                    .or_else(|| decision.actual_model.clone())
                    .or_else(|| decision.original_model.clone());
                let required_api_family = adapter_kind_or_error(adapter).ok().map(|k| match k {
                    qioqio_gateway::llm::AdapterKind::AnthropicMessages => "anthropic".to_string(),
                    qioqio_gateway::llm::AdapterKind::OpenAiChat
                    | qioqio_gateway::llm::AdapterKind::OpenAiResponses => "openai".to_string(),
                    qioqio_gateway::llm::AdapterKind::Gemini => "gemini".to_string(),
                });

                let exp = self
                    .routing
                    .explain_route(
                        ExplainRouteInput {
                            group_id: explicit_group.clone(),
                            matched_rule_id: decision.selected_rule_id.clone(),
                            agent_id: (!identity.stable_key().is_empty())
                                .then(|| identity.stable_key()),
                            endpoint_id: decision.endpoint_id.clone(),
                            requested_model: req_model,
                            required_api_family,
                            session_id: (!session_id.is_empty()).then(|| session_id.to_string()),
                            launch_session_id: (!identity.launch_session_id.is_empty())
                                .then(|| identity.launch_session_id.clone()),
                            use_intent: Some(explicit_group.is_none() || intent_enabled),
                            ..ExplainRouteInput::default()
                        },
                        plane,
                        &self.models,
                        &self.subscriptions,
                        &self.key_store,
                        now_secs,
                    )
                    .await;

                let Some(selected_provider) = exp.selected_provider else {
                    return Some(RouteOutcome::DegradeKeep {
                        detail: exp
                            .strict_error
                            .or(exp.fallback_reason)
                            .unwrap_or_else(|| "routing_group_no_candidate".to_string()),
                    });
                };

                let probe_limit = exp
                    .group_id
                    .as_deref()
                    .and_then(|gid| {
                        self.routing
                            .freeze_snapshot()
                            .groups
                            .get(gid)
                            .map(|g| g.failover_policy.half_open_probe_limit)
                    })
                    .unwrap_or(1);
                let _ = self.routing.try_acquire_circuit_slot(
                    &selected_provider,
                    now_secs,
                    probe_limit,
                );

                let (logical_model, model_source) = if let Some(m) = exp
                    .selected_model
                    .as_deref()
                    .filter(|s| !s.trim().is_empty())
                {
                    (m.to_string(), "group".to_string())
                } else if let Some(m) = decision
                    .actual_model
                    .as_deref()
                    .filter(|s| !s.trim().is_empty())
                {
                    (m.to_string(), "rule".to_string())
                } else {
                    self.models.choose_selection(
                        decision.endpoint_id.as_deref().unwrap_or(""),
                        &identity.stable_key(),
                        session_id,
                    )
                };

                let outcome = self.resolve_plan_for_provider(
                    plane,
                    PlanProviderRequest {
                        provider_id: &selected_provider,
                        logical_model: &logical_model,
                        model_source,
                        routing_group_id: exp.group_id.or(explicit_group),
                        account_id: exp.selected_account_id,
                        fallback: decision.fallback.clone(),
                    },
                );
                return Some(outcome);
            }

            let (logical_model, model_source) = if let Some(m) = decision
                .actual_model
                .as_deref()
                .filter(|s| !s.trim().is_empty())
            {
                (m.to_string(), "rule".to_string())
            } else {
                self.models.choose_selection(
                    decision.endpoint_id.as_deref().unwrap_or(""),
                    &identity.stable_key(),
                    session_id,
                )
            };

            Some(self.resolve_plan_for_provider(
                plane,
                PlanProviderRequest {
                    provider_id: raw_provider,
                    logical_model: &logical_model,
                    model_source,
                    routing_group_id: None,
                    account_id: None,
                    fallback: decision.fallback.clone(),
                },
            ))
        })
    }

    fn on_upstream_result(
        &self,
        provider: &str,
        group_id: Option<&str>,
        _account_id: Option<&str>,
        status: Option<u16>,
        latency_ms: f64,
        transport_err: bool,
    ) {
        let now_ms = now_unix_ms() as f64;
        let now_secs = now_ms / 1000.0;
        self.routing
            .record_upstream_outcome(provider, group_id, status, transport_err, now_secs);

        if let Some(reg_arc) = self.plane.providers() {
            let mut reg = (*reg_arc).clone();
            let modified = reg
                .patch_in_place(provider, |m| {
                    if transport_err || status.is_some_and(|s| s == 429 || s >= 500) {
                        if m.health != ProviderHealth::Down {
                            m.health = ProviderHealth::Degraded;
                        }
                    } else if status.is_some_and(|s| s < 400) {
                        m.health = ProviderHealth::Ok;
                    }
                    if !transport_err && latency_ms.is_finite() && latency_ms >= 0.0 {
                        let next_p50 = match m.p50 {
                            Some(prev) if prev > 0.0 => prev * 0.7 + latency_ms * 0.3,
                            _ => latency_ms,
                        };
                        m.p50 = Some((next_p50 * 10.0).round() / 10.0);
                    }
                    m.last_check_at = Some(now_ms);
                })
                .is_some();
            if modified {
                self.plane.update_providers(reg);
            }
        }
    }
}

/// 创建规则并热更新至 `PolicyPlane`。
///
/// # Errors
/// 校验失败、保留 ID 或写盘失败。
pub fn create_rule(
    rule: RoutingRule,
    plane: &PolicyPlane,
    rules_path: &Path,
    now_ms: f64,
) -> Result<Rule, String> {
    let mut next = (*plane.rules()).clone();
    let created = next.add_rule(rule, now_ms).map_err(|e| e.to_string())?;
    write_json(rules_path, &next.to_document())?;
    plane.update_rules(next);
    Ok(created.to_contract())
}

/// 更新规则（`id == "default"` 时更新全局 `defaultAction`；agent 规则 `inherit` 等价删除）。
///
/// # Errors
/// 校验失败或写盘失败。
pub fn patch_rule(
    rule_id: &str,
    patch: &RulePatch,
    plane: &PolicyPlane,
    rules_path: &Path,
    now_ms: f64,
) -> Result<Option<Rule>, String> {
    let mut next = (*plane.rules()).clone();
    if rule_id == "default" {
        if let Some(ref strat) = patch.action {
            let act = strategy_to_action_compat(strat)?;
            next.set_default_action(act).map_err(|e| e.to_string())?;
        }
        write_json(rules_path, &next.to_document())?;
        plane.update_rules(next);
        return Ok(list_canonical_rules(plane)
            .into_iter()
            .find(|r| r.id == "default"));
    }
    let updated = match next
        .update_rule(rule_id, patch, now_ms)
        .map_err(|e| e.to_string())?
    {
        RuleUpdate::Updated(r) => Some(r.to_contract()),
        RuleUpdate::Deleted(_) => None,
        RuleUpdate::NotFound => return Ok(None),
    };
    write_json(rules_path, &next.to_document())?;
    plane.update_rules(next);
    Ok(updated)
}

fn strategy_to_action_compat(strategy: &Strategy) -> Result<RuleAction, String> {
    match strategy {
        Strategy::Inherit => Err("default rule cannot have inherit strategy".into()),
        Strategy::Route {
            model,
            provider,
            fallback_provider,
        } => Ok(RuleAction::Route {
            model: model.clone(),
            provider: provider.clone(),
            fallback_provider: fallback_provider.clone(),
        }),
        Strategy::Keep => Ok(RuleAction::Keep),
        Strategy::Passthrough => Ok(RuleAction::Passthrough),
        Strategy::Bypass => Ok(RuleAction::Bypass),
    }
}

/// 删除非 `default` 规则。
///
/// # Errors
/// 保留 default 规则拒绝删除或写盘失败。
pub fn delete_rule(rule_id: &str, plane: &PolicyPlane, rules_path: &Path) -> Result<bool, String> {
    if rule_id == "default" {
        return Err("default rule cannot be deleted".into());
    }
    let mut next = (*plane.rules()).clone();
    if next.delete_rule(rule_id).is_none() {
        return Ok(false);
    }
    write_json(rules_path, &next.to_document())?;
    plane.update_rules(next);
    Ok(true)
}

/// 按传入顺序重排非 `default` 规则（自动忽略列表中的 `"default"`）。
///
/// # Errors
/// 重复或未知规则 ID，或写盘失败。
pub fn reorder_rules(
    ids: &[String],
    plane: &PolicyPlane,
    rules_path: &Path,
) -> Result<Vec<Rule>, String> {
    let mut next = (*plane.rules()).clone();
    let filtered: Vec<String> = ids
        .iter()
        .filter(|id| id.as_str() != "default")
        .cloned()
        .collect();
    let mut seen = BTreeSet::new();
    let deduped: Vec<String> = filtered
        .into_iter()
        .filter(|id| seen.insert(id.clone()))
        .collect();
    next.reorder(&deduped).map_err(|e| e.to_string())?;
    write_json(rules_path, &next.to_document())?;
    plane.update_rules(next);
    Ok(list_canonical_rules(plane))
}

fn write_json<T: Serialize>(path: &Path, value: &T) -> Result<(), String> {
    let bytes = serde_json::to_vec_pretty(value)
        .map_err(|err| format!("serialize {} failed: {err}", path.display()))?;
    write_private_atomic(path, &bytes)
        .map_err(|err| format!("persist {} failed: {err}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use qioqio_contract::{IntentCategory, IntentMatchConditions, ProviderHealth, StrategyKind};
    use qioqio_gateway::PolicyPlane;
    use qioqio_platform::keychain::FakeKeychain;
    use qioqio_policy::{
        BypassConfig, EndpointRegistry, OrderedRuleStore, ProviderMeta, ProviderRegistry,
    };
    use std::sync::Arc;

    #[test]
    fn group_crud_and_cycle_guard() {
        let store = RoutingStore::in_memory();
        let g1 = RoutingGroup {
            id: "g-main".into(),
            name: "Main Pool".into(),
            description: None,
            enabled: true,
            strategy: RoutingStrategy::InOrder,
            default_model: Some("gpt-4o".into()),
            candidates: vec![],
            fallback_group_id: Some("g-main".into()),
            affinity_mode: qioqio_contract::AffinityMode::Auto,
            failover_policy: qioqio_contract::FailoverPolicy::default(),
            updated_at: None,
        };
        assert!(store.create_group(g1, 1.0).is_err(), "self cycle must fail");

        let g_ok = RoutingGroup {
            id: "g-main".into(),
            name: "Main Pool".into(),
            description: None,
            enabled: true,
            strategy: RoutingStrategy::InOrder,
            default_model: Some("gpt-4o".into()),
            candidates: vec![RoutingCandidate {
                id: "c1".into(),
                provider_id: Some("openai".into()),
                model_id: Some("gpt-4o".into()),
                subscription_account_id: None,
                nested_group_id: None,
                weight: 1,
                priority: 1,
                enabled: true,
                is_free: false,
            }],
            fallback_group_id: None,
            affinity_mode: qioqio_contract::AffinityMode::Auto,
            failover_policy: qioqio_contract::FailoverPolicy::default(),
            updated_at: None,
        };
        let (ver, _) = store.create_group(g_ok, 1.0).unwrap();
        assert_eq!(ver, 2);
    }

    #[tokio::test]
    async fn explain_isolates_frozen_snapshot_and_handles_missing_classifier_safely() {
        let dir =
            std::env::temp_dir().join(format!("qioqio-routing-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut reg = ProviderRegistry::empty();
        reg.upsert(ProviderMeta {
            id: "p1".into(),
            name: "P1".into(),
            base_url: "http://127.0.0.1:9".into(),
            enabled: true,
            local: true,
            health: ProviderHealth::Ok,
            ..ProviderMeta::default()
        })
        .unwrap();
        let plane = PolicyPlane::new(
            BypassConfig::builtin(),
            OrderedRuleStore::new(),
            EndpointRegistry::builtin(),
        )
        .with_providers(reg);
        let models = ModelCatalogStore::in_memory(Default::default());
        let keychain = Arc::new(FakeKeychain::new());
        let key_store = KeychainKeyStore::load_or_init(keychain.clone(), None);
        let subs = SubscriptionStore::in_memory(keychain);

        let store = RoutingStore::load_or_init(
            dir.join("routing-groups.json"),
            dir.join("intent-routing.json"),
        );
        store
            .create_group(
                RoutingGroup {
                    id: "g-safe".into(),
                    name: "Safe".into(),
                    description: None,
                    enabled: true,
                    strategy: RoutingStrategy::Fixed,
                    default_model: Some("gpt-4o".into()),
                    candidates: vec![RoutingCandidate {
                        id: "c1".into(),
                        provider_id: Some("p1".into()),
                        model_id: Some("gpt-4o".into()),
                        subscription_account_id: None,
                        nested_group_id: None,
                        weight: 1,
                        priority: 10,
                        enabled: true,
                        is_free: false,
                    }],
                    fallback_group_id: None,
                    affinity_mode: qioqio_contract::AffinityMode::Auto,
                    failover_policy: qioqio_contract::FailoverPolicy::default(),
                    updated_at: None,
                },
                1.0,
            )
            .unwrap();
        store
            .put_intent_config(IntentRouterConfig {
                enabled: true,
                classifier_provider_id: Some("missing-clf".into()),
                classifier_model_id: Some("tiny".into()),
                timeout_ms: 200,
                default_group_id: Some("g-safe".into()),
                session_intent_persistence: false,
                minimize_input: true,
                categories: vec![IntentCategory {
                    id: "code".into(),
                    name: "Code".into(),
                    description: "Coding".into(),
                    target_group_id: "g-safe".into(),
                    priority: 5,
                    enabled: true,
                    match_conditions: IntentMatchConditions::default(),
                }],
            })
            .unwrap();

        let exp = store
            .explain_route(
                ExplainRouteInput {
                    group_id: None,
                    use_intent: Some(true),
                    prompt_snippet: Some("hello".into()),
                    ..ExplainRouteInput::default()
                },
                &plane,
                &models,
                &subs,
                &key_store,
                100.0,
            )
            .await;
        assert_eq!(exp.selected_provider.as_deref(), Some("p1"));
        assert!(
            exp.intent
                .as_ref()
                .and_then(|t| t.fallback_reason.as_deref())
                .is_some_and(|r| r.contains("classifier_provider_not_found"))
        );

        let rules = list_canonical_rules(&plane);
        assert_eq!(rules.last().unwrap().action.kind(), StrategyKind::Keep);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn stage05_clear_sessions_and_simulate_failover_half_open_recovery() {
        let dir =
            std::env::temp_dir().join(format!("qioqio-stage05-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut reg = ProviderRegistry::empty();
        reg.upsert(ProviderMeta {
            id: "p1".into(),
            name: "Primary".into(),
            base_url: "http://127.0.0.1:9".into(),
            protocol: ProviderProtocol::OpenaiCompat,
            enabled: true,
            local: true,
            health: ProviderHealth::Ok,
            p50: Some(25.0),
            ..ProviderMeta::default()
        })
        .unwrap();
        reg.upsert(ProviderMeta {
            id: "p2".into(),
            name: "Backup".into(),
            base_url: "http://127.0.0.1:10".into(),
            protocol: ProviderProtocol::OpenaiCompat,
            enabled: true,
            local: true,
            health: ProviderHealth::Ok,
            p50: Some(80.0),
            ..ProviderMeta::default()
        })
        .unwrap();
        let plane = PolicyPlane::new(
            BypassConfig::builtin(),
            OrderedRuleStore::new(),
            EndpointRegistry::builtin(),
        )
        .with_providers(reg);

        let models = ModelCatalogStore::in_memory(Default::default());
        let keychain = Arc::new(FakeKeychain::new());
        let key_store = KeychainKeyStore::load_or_init(keychain.clone(), None);
        let subs = SubscriptionStore::in_memory(keychain);
        let store = RoutingStore::load_or_init(dir.join("groups.json"), dir.join("intent.json"));
        store
            .create_group(
                RoutingGroup {
                    id: "g-fo".into(),
                    name: "Failover".into(),
                    description: None,
                    enabled: true,
                    strategy: RoutingStrategy::Fixed,
                    default_model: Some("gpt-4o".into()),
                    candidates: vec![
                        RoutingCandidate {
                            id: "c1".into(),
                            provider_id: Some("p1".into()),
                            model_id: Some("gpt-4o".into()),
                            subscription_account_id: None,
                            nested_group_id: None,
                            weight: 1,
                            priority: 10,
                            enabled: true,
                            is_free: false,
                        },
                        RoutingCandidate {
                            id: "c2".into(),
                            provider_id: Some("p2".into()),
                            model_id: Some("gpt-4o".into()),
                            subscription_account_id: None,
                            nested_group_id: None,
                            weight: 1,
                            priority: 1,
                            enabled: true,
                            is_free: false,
                        },
                    ],
                    fallback_group_id: None,
                    affinity_mode: AffinityMode::Session,
                    failover_policy: FailoverPolicy {
                        cooldown_secs: 10,
                        half_open_probe_limit: 1,
                        ..FailoverPolicy::default()
                    },
                    updated_at: None,
                },
                1.0,
            )
            .unwrap();

        // 1. 先固定会话并清理会话粘性
        let first = store
            .explain_route(
                ExplainRouteInput {
                    group_id: Some("g-fo".into()),
                    session_id: Some("s-clear".into()),
                    use_intent: Some(false),
                    simulated_now_secs: Some(100.0),
                    ..ExplainRouteInput::default()
                },
                &plane,
                &models,
                &subs,
                &key_store,
                100.0,
            )
            .await;
        assert_eq!(first.selected_provider.as_deref(), Some("p1"));
        assert_eq!(store.circuit_snapshots(100.0).1, 1);
        assert_eq!(store.clear_sessions(Some("s-clear")), 1);
        assert_eq!(store.circuit_snapshots(100.0).1, 0);

        // 2. p1 触发限流故障切换 -> p1 进入 Open（冷却 10s），p2 接管成功
        let sim1 = store.simulate_failover(
            SimulateFailoverInput {
                group_id: "g-fo".into(),
                session_id: Some("s-sim".into()),
                simulated_failures: vec![FailureKind::HttpRateLimited],
                simulated_now_secs: Some(1000.0),
                ..SimulateFailoverInput::default()
            },
            &plane,
            &models,
            &subs,
            1000.0,
        );
        assert!(sim1.failover_used);
        assert_eq!(sim1.selected_provider.as_deref(), Some("p2"));
        assert_eq!(sim1.attempts.len(), 2);

        let (snaps_open, _) = store.circuit_snapshots(1005.0);
        assert_eq!(snaps_open[0].state, qioqio_contract::CircuitState::Open);

        // 3. 冷却结束（t=1011）：进入 HalfOpen 并完成第 1 次探测（50%）与第 2 次探测（Closed 100%）
        let (snaps_ho, _) = store.circuit_snapshots(1011.0);
        assert_eq!(snaps_ho[0].state, qioqio_contract::CircuitState::HalfOpen);

        let sim2 = store.simulate_failover(
            SimulateFailoverInput {
                group_id: "g-fo".into(),
                simulated_now_secs: Some(1011.0),
                ..SimulateFailoverInput::default()
            },
            &plane,
            &models,
            &subs,
            1011.0,
        );
        assert_eq!(sim2.selected_provider.as_deref(), Some("p1"));
        assert_eq!(sim2.attempts[0].outcome, "half_open_probe_succeeded");
        let (snaps_mid, _) = store.circuit_snapshots(1011.0);
        assert_eq!(snaps_mid[0].state, qioqio_contract::CircuitState::HalfOpen);
        assert_eq!(snaps_mid[0].recovery_ramp_pct, 50);

        let _ = store.simulate_failover(
            SimulateFailoverInput {
                group_id: "g-fo".into(),
                simulated_now_secs: Some(1012.0),
                ..SimulateFailoverInput::default()
            },
            &plane,
            &models,
            &subs,
            1012.0,
        );
        let (snaps_closed, _) = store.circuit_snapshots(1012.0);
        assert_eq!(snaps_closed[0].state, qioqio_contract::CircuitState::Closed);
        assert_eq!(snaps_closed[0].recovery_ramp_pct, 100);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
