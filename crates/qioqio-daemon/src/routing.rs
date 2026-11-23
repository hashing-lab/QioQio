//! Stage 04 daemon 路由引擎、Routing Groups、Intent Routing 与有序规则 CRUD 持久化。
//!
//! 职责与约束：
//! - 唯一评估真相在 [`qioqio_policy::routing_engine`] 与 [`OrderedRuleStore`]；
//! - 每次配置变更递增单调 `config_version`，并原子 0600 写入 `routing-groups.json` / `intent-routing.json` / `rules.json`；
//! - 运行中请求在入口按 `freeze_snapshot()` 冻结整份路由配置，避免并发写破坏在途请求；
//! - Intent Classifier 与主候选路由解耦且可选：超时、HTTP 失败、无效 JSON 或模型不可用均确定性回退，绝不丢请求。

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use http::Method;
use qioqio_contract::{
    IntentDecisionTrace, IntentRouterConfig, ProviderProtocol, RoutingCandidate,
    RoutingExplanation, RoutingGroup, RoutingStrategy, Rule, RuleAction, RuleMatch, RuleOrigin,
    Strategy,
};
use qioqio_gateway::PolicyPlane;
use qioqio_policy::routing_engine::{
    CandidateRuntimeFacts, ProviderHealthSnapshot, RoutingEngineConfig, RoutingRequestContext,
    RoutingRuntimeState, build_classifier_input_summary, evaluate_intent_rule_based,
    parse_classifier_json_output, resolve_group, validate_routing_group,
};
use qioqio_policy::rules::{OrderedRuleStore, RoutingRule, RulePatch, RuleUpdate};
use serde::{Deserialize, Serialize};

use crate::models::ModelCatalogStore;
use crate::paths::write_private_atomic;
use crate::providers::{KeychainKeyStore, http_request_bytes, scrub_secrets};
use crate::subscriptions::SubscriptionStore;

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
    pub use_intent: Option<bool>,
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
            write_json(rules_path, &next_store.to_document())
                .map_err(GroupDeleteError::Storage)?;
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
        let req = RoutingRequestContext {
            agent_id: input.agent_id.clone(),
            endpoint_id: input.endpoint_id.clone(),
            requested_model: input.requested_model.clone(),
            required_api_family: input.required_api_family.clone(),
            required_context_tokens: input.required_context_tokens,
            reasoning_effort: input.reasoning_effort.clone(),
            prompt_snippet: input.prompt_snippet.clone(),
            session_id: input.session_id.clone(),
            now_secs,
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
                fallback_reason: Some("no_target_group_specified".into()),
                ..RoutingExplanation::default()
            };
        };

        let providers_opt = plane.providers();
        let catalog = models.list_catalog();
        let sub_accounts = subscriptions.list(now_secs);

        let facts_fn = |cand: &RoutingCandidate| -> CandidateRuntimeFacts {
            let mut facts = CandidateRuntimeFacts::default();
            let Some(ref reg) = providers_opt else {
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
            facts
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
        let (url, headers, body_bytes) =
            build_classifier_http_payload(meta.protocol, &meta.base_url, &secret, clf_model, &prompt);
        let timeout = Duration::from_millis(intent_cfg.timeout_ms.clamp(100, 15_000));
        let started = Instant::now();
        let resp = http_request_bytes(Method::POST, &url, &headers, Some(body_bytes), timeout).await;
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
    let store = plane.rules();
    let ordered = store.ordered_rules();
    let mut out: Vec<Rule> = ordered.iter().map(RoutingRule::to_contract).collect();
    let max_order = out.iter().map(|r| r.order).max().unwrap_or(0);
    out.push(Rule {
        id: "default".to_string(),
        name: "Default".to_string(),
        enabled: true,
        origin: RuleOrigin::Default,
        order: max_order + 100,
        match_: RuleMatch::default(),
        action: store.default_action().clone(),
        hits24h: 0,
        last_hit_at: None,
        updated_at: None,
    });
    out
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
        return Ok(list_canonical_rules(plane).into_iter().find(|r| r.id == "default"));
    }
    let updated = match next.update_rule(rule_id, patch, now_ms).map_err(|e| e.to_string())? {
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
pub fn delete_rule(
    rule_id: &str,
    plane: &PolicyPlane,
    rules_path: &Path,
) -> Result<bool, String> {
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
            updated_at: None,
        };
        let (ver, _) = store.create_group(g_ok, 1.0).unwrap();
        assert_eq!(ver, 2);
    }

    #[tokio::test]
    async fn explain_isolates_frozen_snapshot_and_handles_missing_classifier_safely() {
        let dir = std::env::temp_dir().join(format!(
            "qioqio-routing-test-{}",
            uuid::Uuid::new_v4()
        ));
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
}
