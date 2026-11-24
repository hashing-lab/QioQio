//! Stage 04 可解释路由引擎（Routing Groups + 12 种策略 + 可选 Intent Routing）。
//!
//! 纯数据、零 I/O：消费冻结后的 `RoutingEngineConfig` 快照与调用方提供的可观测
//! `CandidateRuntimeFacts`，执行以下 7 步管道：
//! 1. Request Classification（可选规则匹配 / 解耦轻量模型分类；失败确定性回退）
//! 2. Candidate Discovery（展开组内候选，浅层嵌套 <= 2，严格防环）
//! 3. Eligibility Filter（检查启用、健康、协议、上下文、凭据、额度；策略绝不绕过过滤）
//! 4. Strategy Ranking（12 种明确输入/缺失处理/并列/回退语义的可解释排序）
//! 5. Session Affinity（严格按 `session_id` 隔离，绝不跨 Session 泄漏，绝不绕过资格检查）
//! 6. Execution / Failover（若主 Group 无合格候选则切换 `fallback_group_id` 或记录 deterministic fallback）
//! 7. Decision Trace（生成完整 [`RoutingExplanation`]）

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};

use qioqio_contract::{
    AffinityMode, ExcludedCandidate, IntentCategory, IntentDecisionTrace, IntentRouterConfig,
    ProviderHealth, RankedCandidate, RoutingCandidate, RoutingExplanation, RoutingGroup,
    RoutingStrategy, SessionKeySource, SubscriptionAuthStatus, SubscriptionQuota,
};
use serde::{Deserialize, Serialize};

use crate::error::PolicyError;
use crate::glob::fnmatch_ci;

const MAX_NESTING_DEPTH: usize = 2;
const MAX_WEIGHT_SLOTS: usize = 32;

/// 版本化的路由引擎配置快照（供请求开始时冻结，避免配置变更撕裂在途请求）。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RoutingEngineConfig {
    pub version: u64,
    #[serde(default)]
    pub groups: BTreeMap<String, RoutingGroup>,
    #[serde(default)]
    pub intent: IntentRouterConfig,
}

/// 单个候选在决策时刻的实时可观测事实（缺失指标保持 `None`，绝不伪造 0）。
#[derive(Debug, Clone, Default)]
pub struct CandidateRuntimeFacts {
    pub provider_exists: bool,
    pub provider_enabled: bool,
    pub provider_health: ProviderHealthSnapshot,
    pub provider_api_family: Option<String>,
    pub credentials_ready: bool,
    pub subscription_status: Option<SubscriptionAuthStatus>,
    pub context_window: Option<u64>,
    pub price_in_per_1m: Option<f64>,
    pub price_out_per_1m: Option<f64>,
    pub observed_p50_ms: Option<f64>,
    pub observed_ttft_ms: Option<f64>,
    pub observed_tps: Option<f64>,
    pub observed_requests: u64,
    pub quota: Option<SubscriptionQuota>,
    pub rate_limited: bool,
    pub circuit_open: bool,
    pub circuit_probe_saturated: bool,
}

/// Provider 健康快照适配枚举。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ProviderHealthSnapshot {
    Ok,
    Degraded,
    Down,
    #[default]
    Unknown,
}

impl From<ProviderHealth> for ProviderHealthSnapshot {
    fn from(h: ProviderHealth) -> Self {
        match h {
            ProviderHealth::Ok => Self::Ok,
            ProviderHealth::Degraded => Self::Degraded,
            ProviderHealth::Down => Self::Down,
            ProviderHealth::Unknown => Self::Unknown,
        }
    }
}

/// 路由评估请求上下文（只包含真实可获取字段）。
#[derive(Debug, Clone, Default)]
pub struct RoutingRequestContext {
    pub agent_id: Option<String>,
    pub endpoint_id: Option<String>,
    pub requested_model: Option<String>,
    pub required_api_family: Option<String>,
    pub required_context_tokens: Option<u64>,
    pub reasoning_effort: Option<String>,
    pub prompt_snippet: Option<String>,
    pub session_id: Option<String>,
    pub session_key_source: SessionKeySource,
    pub session_key_limitation: Option<String>,
    pub now_secs: f64,
}

/// 运行时有状态游标（RoundRobin/Weighted/Drain 与按 `session_id` 严格隔离的粘性/Intent 记忆）。
#[derive(Debug, Clone, Default)]
pub struct RoutingRuntimeState {
    pub rr_cursors: BTreeMap<String, usize>,
    pub weighted_cursors: BTreeMap<String, usize>,
    pub drain_active: BTreeMap<String, String>,
    pub session_affinity: BTreeMap<String, (String, String)>,
    pub session_intent: BTreeMap<String, String>,
}

/// 校验 Routing Group 定义：禁止空 ID、自引用、深层嵌套 (> 2) 与环。
///
/// # Errors
/// 命名非法、引用自环、超深嵌套或检测到循环引用时返回 `PolicyError::InvalidDocument`。
pub fn validate_routing_group(
    group: &RoutingGroup,
    all_groups: &BTreeMap<String, RoutingGroup>,
) -> Result<(), PolicyError> {
    if group.id.trim().is_empty() {
        return Err(PolicyError::InvalidDocument(
            "routing group id cannot be empty".into(),
        ));
    }
    if group.name.trim().is_empty() {
        return Err(PolicyError::InvalidDocument(
            "routing group name cannot be empty".into(),
        ));
    }
    if group.fallback_group_id.as_deref() == Some(group.id.as_str()) {
        return Err(PolicyError::InvalidDocument(format!(
            "routing group '{}' cannot fallback to itself",
            group.id
        )));
    }
    let mut temp = all_groups.clone();
    temp.insert(group.id.clone(), group.clone());
    let mut visiting = BTreeSet::new();
    check_group_acyclic(&group.id, &temp, 0, &mut visiting)
}

fn check_group_acyclic(
    group_id: &str,
    groups: &BTreeMap<String, RoutingGroup>,
    depth: usize,
    visiting: &mut BTreeSet<String>,
) -> Result<(), PolicyError> {
    if depth > MAX_NESTING_DEPTH {
        return Err(PolicyError::InvalidDocument(format!(
            "routing group nesting exceeds max depth {MAX_NESTING_DEPTH} at '{group_id}'"
        )));
    }
    if !visiting.insert(group_id.to_string()) {
        return Err(PolicyError::InvalidDocument(format!(
            "routing group cycle detected involving '{group_id}'"
        )));
    }
    if let Some(group) = groups.get(group_id) {
        for cand in &group.candidates {
            if let Some(ref child_id) = cand.nested_group_id {
                check_group_acyclic(child_id, groups, depth + 1, visiting)?;
            }
        }
        if let Some(ref fb) = group.fallback_group_id
            && visiting.contains(fb)
        {
            return Err(PolicyError::InvalidDocument(format!(
                "routing group fallback cycle detected between '{group_id}' and '{fb}'"
            )));
        }
    }
    visiting.remove(group_id);
    Ok(())
}

/// 按规则条件执行纯确定性 Intent 匹配（只使用真实可获取的元数据字段）。
#[must_use]
pub fn evaluate_intent_rule_based(
    config: &IntentRouterConfig,
    req: &RoutingRequestContext,
) -> Option<(String, String, String)> {
    let mut cats: Vec<&IntentCategory> = config.categories.iter().filter(|c| c.enabled).collect();
    cats.sort_by(|a, b| b.priority.cmp(&a.priority).then_with(|| a.id.cmp(&b.id)));

    for cat in cats {
        let cond = &cat.match_conditions;
        let mut reasons = Vec::new();
        let mut has_constraint = false;

        if let Some(ref pat) = cond.agent {
            has_constraint = true;
            let Some(ref actual) = req.agent_id else {
                continue;
            };
            if !fnmatch_ci(pat, actual) {
                continue;
            }
            reasons.push(format!("agent={actual}"));
        }
        if let Some(ref pat) = cond.endpoint {
            has_constraint = true;
            let Some(ref actual) = req.endpoint_id else {
                continue;
            };
            if !fnmatch_ci(pat, actual) {
                continue;
            }
            reasons.push(format!("endpoint={actual}"));
        }
        if let Some(ref pat) = cond.model {
            has_constraint = true;
            let Some(ref actual) = req.requested_model else {
                continue;
            };
            if !fnmatch_ci(pat, actual) {
                continue;
            }
            reasons.push(format!("model={actual}"));
        }
        if let Some(min_ctx) = cond.min_context_tokens {
            has_constraint = true;
            let Some(actual) = req.required_context_tokens else {
                continue;
            };
            if actual < min_ctx {
                continue;
            }
            reasons.push(format!("context>={min_ctx}"));
        }
        if let Some(max_ctx) = cond.max_context_tokens {
            has_constraint = true;
            let Some(actual) = req.required_context_tokens else {
                continue;
            };
            if actual > max_ctx {
                continue;
            }
            reasons.push(format!("context<={max_ctx}"));
        }
        if let Some(ref effort) = cond.reasoning_effort {
            has_constraint = true;
            let Some(ref actual) = req.reasoning_effort else {
                continue;
            };
            if !actual.eq_ignore_ascii_case(effort) {
                continue;
            }
            reasons.push(format!("reasoning_effort={actual}"));
        }
        if !cond.keywords.is_empty() {
            has_constraint = true;
            let Some(ref snippet) = req.prompt_snippet else {
                continue;
            };
            let lower = snippet.to_lowercase();
            let hit = cond
                .keywords
                .iter()
                .find(|kw| !kw.trim().is_empty() && lower.contains(&kw.trim().to_lowercase()));
            let Some(kw) = hit else {
                continue;
            };
            reasons.push(format!("keyword={kw}"));
        }

        if has_constraint {
            return Some((
                cat.id.clone(),
                cat.target_group_id.clone(),
                reasons.join(", "),
            ));
        }
    }
    None
}

/// 构造最小化 Intent 分类输入摘要（遵循输入最小化原则，不携带完整历史对话）。
#[must_use]
pub fn build_classifier_input_summary(
    config: &IntentRouterConfig,
    req: &RoutingRequestContext,
) -> String {
    let snippet = req.prompt_snippet.as_deref().unwrap_or("");
    let capped: String = if config.minimize_input {
        snippet.chars().take(400).collect()
    } else {
        snippet.chars().take(1600).collect()
    };
    let categories_desc: Vec<String> = config
        .categories
        .iter()
        .filter(|c| c.enabled)
        .map(|c| format!("- {}: {}", c.id, c.description))
        .collect();
    format!(
        "Classify the request into ONE of these category IDs and respond ONLY with JSON {{\"intent\":\"<id>\",\"confidence\":<0..1>}}.\nCategories:\n{}\nMetadata: agent={}, endpoint={}, model={}, contextTokens={}, reasoningEffort={}\nPromptSnippet: {}",
        categories_desc.join("\n"),
        req.agent_id.as_deref().unwrap_or("unknown"),
        req.endpoint_id.as_deref().unwrap_or("unknown"),
        req.requested_model.as_deref().unwrap_or("unknown"),
        req.required_context_tokens
            .map_or_else(|| "unknown".into(), |v| v.to_string()),
        req.reasoning_effort.as_deref().unwrap_or("unknown"),
        capped,
    )
}

/// 严格解析分类模型 JSON 输出；无效 JSON 或未知意图 ID 均返回错误触发确定性回退。
///
/// # Errors
/// JSON 语法非法、缺失 `intent` 字段或返回不在白名单内的意图 ID。
pub fn parse_classifier_json_output(
    raw: &str,
    valid_category_ids: &[&str],
) -> Result<(String, Option<f64>), String> {
    let trimmed = raw.trim();
    let stripped = trimmed
        .strip_prefix("```json")
        .or_else(|| trimmed.strip_prefix("```"))
        .map(|s| s.trim_end_matches("```").trim())
        .unwrap_or(trimmed);
    let val: serde_json::Value = serde_json::from_str(stripped)
        .map_err(|e| format!("classifier output invalid JSON: {e}"))?;
    let intent = val
        .get("intent")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "classifier JSON missing non-empty 'intent'".to_string())?;
    if !valid_category_ids.contains(&intent) {
        return Err(format!("classifier returned unknown intent '{intent}'"));
    }
    let confidence = val
        .get("confidence")
        .and_then(serde_json::Value::as_f64)
        .map(|c| c.clamp(0.0, 1.0));
    Ok((intent.to_string(), confidence))
}

#[derive(Debug, Clone)]
struct EligibleItem {
    index: usize,
    candidate: RoutingCandidate,
    facts: CandidateRuntimeFacts,
}

/// 对指定 `group_id` 执行可解释路由评估（阶段 2~7）；支持主 Group 不可用时切换 `fallback_group_id`。
pub fn resolve_group<F>(
    snapshot: &RoutingEngineConfig,
    group_id: &str,
    req: &RoutingRequestContext,
    facts_fn: F,
    state: &mut RoutingRuntimeState,
) -> RoutingExplanation
where
    F: Fn(&RoutingCandidate) -> CandidateRuntimeFacts + Copy,
{
    let mut visited_groups = BTreeSet::new();
    resolve_group_inner(
        snapshot,
        group_id,
        req,
        facts_fn,
        state,
        &mut visited_groups,
        false,
        None,
    )
}

#[allow(clippy::too_many_arguments)]
fn resolve_group_inner<F>(
    snapshot: &RoutingEngineConfig,
    group_id: &str,
    req: &RoutingRequestContext,
    facts_fn: F,
    state: &mut RoutingRuntimeState,
    visited_groups: &mut BTreeSet<String>,
    failover_used: bool,
    failover_reason: Option<String>,
) -> RoutingExplanation
where
    F: Fn(&RoutingCandidate) -> CandidateRuntimeFacts + Copy,
{
    let mut explanation = RoutingExplanation {
        config_version: snapshot.version,
        group_id: Some(group_id.to_string()),
        failover_used,
        failover_reason: failover_reason.clone(),
        ..RoutingExplanation::default()
    };

    if !visited_groups.insert(group_id.to_string()) {
        explanation.fallback_reason = Some(format!("group_cycle_detected:{group_id}"));
        return explanation;
    }

    let Some(group) = snapshot.groups.get(group_id) else {
        explanation.fallback_reason = Some(format!("routing_group_not_found:{group_id}"));
        return explanation;
    };
    explanation.strategy = Some(group.strategy);

    if !group.enabled {
        if let Some(ref fb_id) = group.fallback_group_id {
            return resolve_group_inner(
                snapshot,
                fb_id,
                req,
                facts_fn,
                state,
                visited_groups,
                true,
                Some(format!("primary_group_disabled:{group_id}")),
            );
        }
        explanation.fallback_reason = Some(format!("routing_group_disabled:{group_id}"));
        return explanation;
    }

    // 2. Candidate Discovery（扁平展开浅层嵌套 Group）
    let mut discovered: Vec<RoutingCandidate> = Vec::new();
    let mut expand_visited = visited_groups.clone();
    collect_candidates(snapshot, group, 0, &mut expand_visited, &mut discovered);

    if discovered.is_empty() {
        if let Some(ref fb_id) = group.fallback_group_id {
            return resolve_group_inner(
                snapshot,
                fb_id,
                req,
                facts_fn,
                state,
                visited_groups,
                true,
                Some(format!("primary_group_empty:{group_id}")),
            );
        }
        explanation.fallback_reason = Some("empty_candidates".to_string());
        return explanation;
    }

    // 3. Eligibility Filter（绝不绕过）
    let mut eligible: Vec<EligibleItem> = Vec::new();
    let mut excluded: Vec<ExcludedCandidate> = Vec::new();

    for (idx, cand) in discovered.into_iter().enumerate() {
        let facts = facts_fn(&cand);
        if let Some(reason) = check_eligibility(&cand, &facts, req) {
            excluded.push(ExcludedCandidate {
                candidate_id: cand.id,
                provider_id: cand.provider_id,
                model_id: cand.model_id,
                account_id: cand.subscription_account_id,
                reason,
            });
        } else {
            eligible.push(EligibleItem {
                index: idx,
                candidate: cand,
                facts,
            });
        }
    }
    explanation.excluded_candidates = excluded;

    if eligible.is_empty() {
        if group.affinity_mode == AffinityMode::Strict
            && let Some(ref sess_id) = req.session_id
            && !sess_id.trim().is_empty()
            && let Some((pg, pinned_cand_id)) = state.session_affinity.get(sess_id).cloned()
            && pg == group_id
        {
            explanation.affinity_mode = Some(AffinityMode::Strict);
            explanation.session_key_source = Some(req.session_key_source);
            explanation
                .session_key_limitation
                .clone_from(&req.session_key_limitation);
            explanation.strict_error = Some(format!(
                "strict_affinity_target_unavailable:{pinned_cand_id}"
            ));
            explanation.affinity_note = Some(format!(
                "strict affinity target '{pinned_cand_id}' unavailable; silent failover refused"
            ));
            explanation.fallback_reason = Some("strict_affinity_target_unavailable".to_string());
            return explanation;
        }
        if let Some(ref fb_id) = group.fallback_group_id {
            let mut fb_expl = resolve_group_inner(
                snapshot,
                fb_id,
                req,
                facts_fn,
                state,
                visited_groups,
                true,
                Some(format!("no_eligible_candidates_in:{group_id}")),
            );
            // 保留主 Group 被排除候选以便 UI 完整解释为什么切到了 fallback group
            let mut merged_excluded = explanation.excluded_candidates;
            merged_excluded.extend(fb_expl.excluded_candidates);
            fb_expl.excluded_candidates = merged_excluded;
            return fb_expl;
        }
        explanation.fallback_reason = Some("no_eligible_candidates".to_string());
        return explanation;
    }

    // 4. Strategy Ranking（只对合格候选排序）
    let ranked = rank_eligible(group, req, &eligible, state);
    explanation.ranked_candidates = ranked
        .iter()
        .enumerate()
        .map(|(rank_idx, (item, summary))| RankedCandidate {
            rank: rank_idx + 1,
            candidate_id: item.candidate.id.clone(),
            provider_id: item.candidate.provider_id.clone(),
            model_id: item.candidate.model_id.clone(),
            account_id: item.candidate.subscription_account_id.clone(),
            score_summary: summary.clone(),
        })
        .collect();

    // 5. Session Affinity（支持 auto / session / turn / off / strict 五种模式）
    explanation.affinity_mode = Some(group.affinity_mode);
    explanation.session_key_source = Some(req.session_key_source);
    explanation
        .session_key_limitation
        .clone_from(&req.session_key_limitation);

    let mut selected_item = &ranked[0].0;
    match group.affinity_mode {
        AffinityMode::Off => {
            explanation.affinity_note =
                Some("affinity disabled (mode=off); fresh strategy ranking applied".into());
        }
        AffinityMode::Turn => {
            explanation.affinity_note =
                Some("turn-scoped affinity (mode=turn); bound for current request only".into());
        }
        AffinityMode::Auto | AffinityMode::Session | AffinityMode::Strict => {
            let valid_sess = req
                .session_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty());
            if let Some(sess_id) = valid_sess {
                if let Some((pinned_group, pinned_cand_id)) =
                    state.session_affinity.get(sess_id).cloned()
                    && pinned_group == group_id
                {
                    if let Some((found, _)) = ranked
                        .iter()
                        .find(|(item, _)| item.candidate.id == pinned_cand_id)
                    {
                        selected_item = found;
                        explanation.affinity_applied = true;
                        explanation.affinity_note = Some(format!(
                            "reused eligible {} affinity candidate '{}' for session '{}'",
                            if group.affinity_mode == AffinityMode::Strict {
                                "strict"
                            } else {
                                "session"
                            },
                            pinned_cand_id,
                            sess_id
                        ));
                    } else if group.affinity_mode == AffinityMode::Strict {
                        explanation.strict_error = Some(format!(
                            "strict_affinity_target_unavailable:{pinned_cand_id}"
                        ));
                        explanation.affinity_note = Some(format!(
                            "strict affinity target '{}' no longer eligible; refusing silent switch",
                            pinned_cand_id
                        ));
                        explanation.fallback_reason =
                            Some("strict_affinity_target_unavailable".into());
                        return explanation;
                    } else {
                        explanation.affinity_note = Some(format!(
                            "previous session candidate '{pinned_cand_id}' no longer eligible; re-selecting"
                        ));
                    }
                }
                state.session_affinity.insert(
                    sess_id.to_string(),
                    (group_id.to_string(), selected_item.candidate.id.clone()),
                );
            }
        }
    }

    if group.strategy == RoutingStrategy::Drain {
        state
            .drain_active
            .insert(group_id.to_string(), selected_item.candidate.id.clone());
    }

    explanation.selected_provider = selected_item.candidate.provider_id.clone();
    explanation.selected_model = selected_item
        .candidate
        .model_id
        .clone()
        .or_else(|| group.default_model.clone())
        .or_else(|| req.requested_model.clone());
    explanation.selected_account_id = selected_item.candidate.subscription_account_id.clone();
    explanation
}

fn collect_candidates(
    snapshot: &RoutingEngineConfig,
    group: &RoutingGroup,
    depth: usize,
    visited: &mut BTreeSet<String>,
    out: &mut Vec<RoutingCandidate>,
) {
    if depth > MAX_NESTING_DEPTH {
        return;
    }
    for cand in &group.candidates {
        if let Some(ref child_id) = cand.nested_group_id {
            if visited.insert(child_id.clone()) {
                if let Some(child) = snapshot.groups.get(child_id)
                    && child.enabled
                {
                    collect_candidates(snapshot, child, depth + 1, visited, out);
                }
                visited.remove(child_id);
            }
        } else {
            out.push(cand.clone());
        }
    }
}

fn check_eligibility(
    cand: &RoutingCandidate,
    facts: &CandidateRuntimeFacts,
    req: &RoutingRequestContext,
) -> Option<String> {
    if !cand.enabled {
        return Some("candidate_disabled".into());
    }
    if cand.provider_id.as_deref().unwrap_or("").is_empty() {
        return Some("missing_provider_id".into());
    }
    if !facts.provider_exists {
        return Some("provider_not_found".into());
    }
    if !facts.provider_enabled {
        return Some("provider_disabled".into());
    }
    if facts.provider_health == ProviderHealthSnapshot::Down {
        return Some("provider_down".into());
    }
    if let (Some(req_fam), Some(prov_fam)) = (&req.required_api_family, &facts.provider_api_family)
        && !req_fam.eq_ignore_ascii_case(prov_fam)
    {
        return Some(format!("protocol_incompatible:{prov_fam}!={req_fam}"));
    }
    if facts.circuit_open {
        return Some("circuit_open".into());
    }
    if facts.circuit_probe_saturated {
        return Some("circuit_half_open_probe_busy".into());
    }
    if facts.rate_limited {
        return Some("rate_limited".into());
    }
    if let Some(sub_st) = facts.subscription_status
        && !matches!(
            sub_st,
            SubscriptionAuthStatus::Active | SubscriptionAuthStatus::Expiring
        )
    {
        return Some(format!("subscription_unavailable:{sub_st:?}").to_lowercase());
    }
    if !facts.credentials_ready {
        return Some("credentials_not_configured".into());
    }
    if let (Some(req_ctx), Some(cand_ctx)) = (req.required_context_tokens, facts.context_window)
        && cand_ctx < req_ctx
    {
        return Some(format!("context_window_too_small:{cand_ctx}<{req_ctx}"));
    }
    if let Some(ref q) = facts.quota
        && q.known
        && q.remaining.is_some_and(|rem| rem <= 0.0)
    {
        return Some("quota_exhausted".into());
    }
    None
}

fn rank_eligible<'a>(
    group: &RoutingGroup,
    req: &RoutingRequestContext,
    eligible: &'a [EligibleItem],
    state: &mut RoutingRuntimeState,
) -> Vec<(&'a EligibleItem, String)> {
    let mut items: Vec<(&EligibleItem, String)> = match group.strategy {
        RoutingStrategy::Fixed => {
            let target_model = group.default_model.as_deref();
            let mut v: Vec<(&EligibleItem, String)> = eligible
                .iter()
                .map(|item| {
                    let match_default = target_model
                        .is_some_and(|dm| item.candidate.model_id.as_deref() == Some(dm));
                    let summary = format!(
                        "fixed priority={}, matches_default={match_default}",
                        item.candidate.priority
                    );
                    (item, summary)
                })
                .collect();
            v.sort_by(|(a, _), (b, _)| {
                let a_def =
                    target_model.is_some_and(|dm| a.candidate.model_id.as_deref() == Some(dm));
                let b_def =
                    target_model.is_some_and(|dm| b.candidate.model_id.as_deref() == Some(dm));
                b_def
                    .cmp(&a_def)
                    .then_with(|| b.candidate.priority.cmp(&a.candidate.priority))
                    .then_with(|| a.index.cmp(&b.index))
            });
            v
        }
        RoutingStrategy::InOrder => eligible
            .iter()
            .map(|item| (item, format!("in_order index={}", item.index)))
            .collect(),
        RoutingStrategy::RoundRobin => {
            let n = eligible.len();
            let cursor = state.rr_cursors.entry(group.id.clone()).or_insert(0);
            let start = *cursor % n;
            *cursor = (*cursor + 1) % n;
            (0..n)
                .map(|offset| {
                    let idx = (start + offset) % n;
                    let item = &eligible[idx];
                    (
                        item,
                        format!(
                            "round_robin slot={start}, offset={offset}, index={}",
                            item.index
                        ),
                    )
                })
                .collect()
        }
        RoutingStrategy::Weighted => {
            let mut schedule: Vec<&EligibleItem> = Vec::new();
            for item in eligible {
                let slots = (item.candidate.weight as usize).clamp(1, MAX_WEIGHT_SLOTS);
                for _ in 0..slots {
                    schedule.push(item);
                }
            }
            let total = schedule.len();
            let cursor = state.weighted_cursors.entry(group.id.clone()).or_insert(0);
            let start = *cursor % total;
            *cursor = (*cursor + 1) % total;
            let chosen = schedule[start];
            let mut out = vec![(
                chosen,
                format!(
                    "weighted selected weight={}, slot={start}/{total}",
                    chosen.candidate.weight.max(1)
                ),
            )];
            for item in eligible {
                if item.candidate.id != chosen.candidate.id {
                    out.push((
                        item,
                        format!("weighted backup weight={}", item.candidate.weight.max(1)),
                    ));
                }
            }
            out
        }
        RoutingStrategy::LeastUsed => {
            let mut v: Vec<(&EligibleItem, String)> = eligible
                .iter()
                .map(|item| {
                    (
                        item,
                        format!("least_used requests={}", item.facts.observed_requests),
                    )
                })
                .collect();
            v.sort_by(|(a, _), (b, _)| {
                a.facts
                    .observed_requests
                    .cmp(&b.facts.observed_requests)
                    .then_with(|| b.candidate.priority.cmp(&a.candidate.priority))
                    .then_with(|| a.index.cmp(&b.index))
            });
            v
        }
        RoutingStrategy::SpeedFirst => {
            let mut v: Vec<(&EligibleItem, String)> = eligible
                .iter()
                .map(|item| {
                    let metric = item.facts.observed_ttft_ms.or(item.facts.observed_p50_ms);
                    let summary = match metric {
                        Some(m) => format!("speed_first observed_ms={m:.1}"),
                        None => "speed_first latency=Unknown (ranked after measured)".into(),
                    };
                    (item, summary)
                })
                .collect();
            v.sort_by(|(a, _), (b, _)| {
                let am = a.facts.observed_ttft_ms.or(a.facts.observed_p50_ms);
                let bm = b.facts.observed_ttft_ms.or(b.facts.observed_p50_ms);
                cmp_opt_f64_asc(am, bm)
                    .then_with(|| b.candidate.priority.cmp(&a.candidate.priority))
                    .then_with(|| a.index.cmp(&b.index))
            });
            v
        }
        RoutingStrategy::CheapestFirst => {
            let mut v: Vec<(&EligibleItem, String)> = eligible
                .iter()
                .map(|item| {
                    let cost = effective_cost_score(&item.candidate, &item.facts);
                    let summary = match cost {
                        Some(c) => format!("cheapest_first score=${c:.4}/1M"),
                        None => "cheapest_first price=Unknown (ranked after priced)".into(),
                    };
                    (item, summary)
                })
                .collect();
            v.sort_by(|(a, _), (b, _)| {
                cmp_opt_f64_asc(
                    effective_cost_score(&a.candidate, &a.facts),
                    effective_cost_score(&b.candidate, &b.facts),
                )
                .then_with(|| b.candidate.priority.cmp(&a.candidate.priority))
                .then_with(|| a.index.cmp(&b.index))
            });
            v
        }
        RoutingStrategy::SmallContextFirst => {
            let mut v: Vec<(&EligibleItem, String)> = eligible
                .iter()
                .map(|item| {
                    let summary = match item.facts.context_window {
                        Some(w) => format!("small_context window={w}"),
                        None => "small_context window=Unknown (ranked after known)".into(),
                    };
                    (item, summary)
                })
                .collect();
            v.sort_by(|(a, _), (b, _)| {
                cmp_opt_u64_asc(a.facts.context_window, b.facts.context_window)
                    .then_with(|| b.candidate.priority.cmp(&a.candidate.priority))
                    .then_with(|| a.index.cmp(&b.index))
            });
            v
        }
        RoutingStrategy::QuotaFirst => {
            let mut v: Vec<(&EligibleItem, String)> = eligible
                .iter()
                .map(|item| {
                    let score = known_quota_remaining(&item.facts);
                    let summary = match score {
                        Some(r) => format!("quota_first remaining={r:.2}"),
                        None => "quota_first quota=Unknown (in_order fallback)".into(),
                    };
                    (item, summary)
                })
                .collect();
            v.sort_by(|(a, _), (b, _)| {
                cmp_opt_f64_desc(
                    known_quota_remaining(&a.facts),
                    known_quota_remaining(&b.facts),
                )
                .then_with(|| b.candidate.priority.cmp(&a.candidate.priority))
                .then_with(|| a.index.cmp(&b.index))
            });
            v
        }
        RoutingStrategy::UseBeforeExpiry => {
            let mut v: Vec<(&EligibleItem, String)> = eligible
                .iter()
                .map(|item| {
                    let reset = known_quota_reset(&item.facts, req.now_secs);
                    let summary = match reset {
                        Some(ts) => format!("use_before_expiry reset_at={ts:.0}"),
                        None => "use_before_expiry reset=Unknown (in_order fallback)".into(),
                    };
                    (item, summary)
                })
                .collect();
            v.sort_by(|(a, _), (b, _)| {
                cmp_opt_f64_asc(
                    known_quota_reset(&a.facts, req.now_secs),
                    known_quota_reset(&b.facts, req.now_secs),
                )
                .then_with(|| b.candidate.priority.cmp(&a.candidate.priority))
                .then_with(|| a.index.cmp(&b.index))
            });
            v
        }
        RoutingStrategy::FreeFirst => {
            let mut v: Vec<(&EligibleItem, String)> = eligible
                .iter()
                .map(|item| {
                    let free = is_verified_free(&item.candidate, &item.facts);
                    let summary = if free {
                        "free_first verified_free=true".into()
                    } else {
                        "free_first verified_free=false".into()
                    };
                    (item, summary)
                })
                .collect();
            v.sort_by(|(a, _), (b, _)| {
                let af = is_verified_free(&a.candidate, &a.facts);
                let bf = is_verified_free(&b.candidate, &b.facts);
                bf.cmp(&af)
                    .then_with(|| {
                        cmp_opt_f64_asc(
                            effective_cost_score(&a.candidate, &a.facts),
                            effective_cost_score(&b.candidate, &b.facts),
                        )
                    })
                    .then_with(|| a.index.cmp(&b.index))
            });
            v
        }
        RoutingStrategy::Drain => {
            let active_id = state.drain_active.get(&group.id).cloned();
            let mut v: Vec<(&EligibleItem, String)> = eligible
                .iter()
                .map(|item| {
                    let pinned = active_id.as_deref() == Some(item.candidate.id.as_str());
                    let summary = if pinned {
                        "drain active_pinned=true".into()
                    } else {
                        "drain active_pinned=false (standby)".into()
                    };
                    (item, summary)
                })
                .collect();
            v.sort_by(|(a, _), (b, _)| {
                let ap = active_id.as_deref() == Some(a.candidate.id.as_str());
                let bp = active_id.as_deref() == Some(b.candidate.id.as_str());
                bp.cmp(&ap)
                    .then_with(|| b.candidate.priority.cmp(&a.candidate.priority))
                    .then_with(|| a.index.cmp(&b.index))
            });
            v
        }
    };
    if matches!(group.strategy, RoutingStrategy::InOrder) {
        items.sort_by_key(|(a, _)| a.index);
    }
    items
}

fn effective_cost_score(cand: &RoutingCandidate, facts: &CandidateRuntimeFacts) -> Option<f64> {
    if cand.is_free {
        return Some(0.0);
    }
    match (facts.price_in_per_1m, facts.price_out_per_1m) {
        (Some(i), Some(o)) if i >= 0.0 && o >= 0.0 => Some((i + o) * 0.5),
        _ => None,
    }
}

fn is_verified_free(cand: &RoutingCandidate, facts: &CandidateRuntimeFacts) -> bool {
    cand.is_free
        || matches!(
            (facts.price_in_per_1m, facts.price_out_per_1m),
            (Some(i), Some(o)) if i == 0.0 && o == 0.0
        )
}

fn known_quota_remaining(facts: &CandidateRuntimeFacts) -> Option<f64> {
    let q = facts.quota.as_ref()?;
    if !q.known {
        return None;
    }
    q.remaining
}

fn known_quota_reset(facts: &CandidateRuntimeFacts, now_secs: f64) -> Option<f64> {
    let q = facts.quota.as_ref()?;
    if !q.known {
        return None;
    }
    if q.remaining.is_some_and(|r| r <= 0.0) {
        return None;
    }
    q.reset_at.filter(|ts| *ts > now_secs)
}

fn cmp_opt_f64_asc(a: Option<f64>, b: Option<f64>) -> Ordering {
    match (a, b) {
        (Some(x), Some(y)) => x.total_cmp(&y),
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => Ordering::Equal,
    }
}

fn cmp_opt_f64_desc(a: Option<f64>, b: Option<f64>) -> Ordering {
    match (a, b) {
        (Some(x), Some(y)) => y.total_cmp(&x),
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => Ordering::Equal,
    }
}

fn cmp_opt_u64_asc(a: Option<u64>, b: Option<u64>) -> Ordering {
    match (a, b) {
        (Some(x), Some(y)) => x.cmp(&y),
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => Ordering::Equal,
    }
}

/// 辅助创建空白 Trace：用于未命中 Intent 或 Intent 降级场景。
#[must_use]
pub fn intent_disabled_trace() -> IntentDecisionTrace {
    IntentDecisionTrace {
        enabled: false,
        classifier: None,
        matched_intent_id: None,
        raw_confidence: None,
        confidence_note: None,
        latency_ms: None,
        matched_rule: None,
        fallback_reason: None,
        inherited_from_session: false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use qioqio_contract::IntentMatchConditions;

    fn cand(id: &str, provider: &str, model: &str) -> RoutingCandidate {
        RoutingCandidate {
            id: id.into(),
            provider_id: Some(provider.into()),
            model_id: Some(model.into()),
            subscription_account_id: None,
            nested_group_id: None,
            weight: 1,
            priority: 0,
            enabled: true,
            is_free: false,
        }
    }

    fn healthy_facts() -> CandidateRuntimeFacts {
        CandidateRuntimeFacts {
            provider_exists: true,
            provider_enabled: true,
            provider_health: ProviderHealthSnapshot::Ok,
            provider_api_family: Some("openai".into()),
            credentials_ready: true,
            ..CandidateRuntimeFacts::default()
        }
    }

    fn base_cfg(strategy: RoutingStrategy, cands: Vec<RoutingCandidate>) -> RoutingEngineConfig {
        let mut groups = BTreeMap::new();
        groups.insert(
            "g1".into(),
            RoutingGroup {
                id: "g1".into(),
                name: "Primary".into(),
                description: None,
                enabled: true,
                strategy,
                default_model: Some("gpt-4o".into()),
                candidates: cands,
                fallback_group_id: None,
                affinity_mode: qioqio_contract::AffinityMode::Auto,
                failover_policy: qioqio_contract::FailoverPolicy::default(),
                updated_at: None,
            },
        );
        RoutingEngineConfig {
            version: 7,
            groups,
            intent: IntentRouterConfig::default(),
        }
    }

    #[test]
    fn empty_candidates_and_offline_or_incompatible_provider_fallback() {
        let cfg = base_cfg(RoutingStrategy::InOrder, Vec::new());
        let mut st = RoutingRuntimeState::default();
        let exp = resolve_group(
            &cfg,
            "g1",
            &RoutingRequestContext::default(),
            |_| healthy_facts(),
            &mut st,
        );
        assert_eq!(exp.config_version, 7);
        assert_eq!(exp.selected_provider, None);
        assert_eq!(exp.fallback_reason.as_deref(), Some("empty_candidates"));

        // c1=Down, c2=protocol mismatch, c3=context too small -> excluded cleanly; c4 wins.
        let cfg2 = base_cfg(
            RoutingStrategy::InOrder,
            vec![
                cand("c1", "p-down", "m1"),
                cand("c2", "p-anth", "m2"),
                cand("c3", "p-small", "m3"),
                cand("c4", "p-ok", "m4"),
            ],
        );
        let req = RoutingRequestContext {
            required_api_family: Some("openai".into()),
            required_context_tokens: Some(64_000),
            ..RoutingRequestContext::default()
        };
        let exp2 = resolve_group(
            &cfg2,
            "g1",
            &req,
            |c| {
                let mut f = healthy_facts();
                match c.id.as_str() {
                    "c1" => f.provider_health = ProviderHealthSnapshot::Down,
                    "c2" => f.provider_api_family = Some("anthropic".into()),
                    "c3" => f.context_window = Some(32_000),
                    "c4" => f.context_window = Some(128_000),
                    _ => {}
                }
                f
            },
            &mut st,
        );
        assert_eq!(exp2.selected_provider.as_deref(), Some("p-ok"));
        assert_eq!(exp2.excluded_candidates.len(), 3);
        assert_eq!(exp2.excluded_candidates[0].reason, "provider_down");
        assert!(
            exp2.excluded_candidates[1]
                .reason
                .contains("protocol_incompatible")
        );
        assert!(
            exp2.excluded_candidates[2]
                .reason
                .contains("context_window_too_small")
        );
    }

    #[test]
    fn missing_metrics_never_impersonate_zero_or_free() {
        let mut c1 = cand("c-unknown", "p1", "m1");
        c1.is_free = false;
        let c2 = cand("c-priced", "p2", "m2");
        let cfg = base_cfg(RoutingStrategy::CheapestFirst, vec![c1.clone(), c2.clone()]);
        let mut st = RoutingRuntimeState::default();
        let exp = resolve_group(
            &cfg,
            "g1",
            &RoutingRequestContext::default(),
            |c| {
                let mut f = healthy_facts();
                if c.id == "c-priced" {
                    f.price_in_per_1m = Some(1.0);
                    f.price_out_per_1m = Some(2.0);
                }
                f
            },
            &mut st,
        );
        // 即使 c-unknown 排在前面，缺失价格绝不被视为 $0 或免费！
        assert_eq!(exp.selected_provider.as_deref(), Some("p2"));

        // SpeedFirst：缺失延迟不视为 0ms
        let cfg_speed = base_cfg(RoutingStrategy::SpeedFirst, vec![c1, c2]);
        let exp_s = resolve_group(
            &cfg_speed,
            "g1",
            &RoutingRequestContext::default(),
            |c| {
                let mut f = healthy_facts();
                if c.id == "c-priced" {
                    f.observed_ttft_ms = Some(250.0);
                }
                f
            },
            &mut st,
        );
        assert_eq!(exp_s.selected_provider.as_deref(), Some("p2"));

        // QuotaFirst：全部缺失额度时回退确定性 InOrder
        let cfg_q = base_cfg(
            RoutingStrategy::QuotaFirst,
            vec![cand("a", "pa", "ma"), cand("b", "pb", "mb")],
        );
        let exp_q = resolve_group(
            &cfg_q,
            "g1",
            &RoutingRequestContext::default(),
            |_| healthy_facts(),
            &mut st,
        );
        assert_eq!(exp_q.selected_provider.as_deref(), Some("pa"));
    }

    #[test]
    fn round_robin_weighted_drain_and_cross_session_isolation() {
        let mut w1 = cand("c1", "p1", "m1");
        w1.weight = 2;
        let mut w2 = cand("c2", "p2", "m2");
        w2.weight = 1;
        let cfg_rr = base_cfg(RoutingStrategy::RoundRobin, vec![w1.clone(), w2.clone()]);
        let mut st = RoutingRuntimeState::default();
        let p_first = resolve_group(
            &cfg_rr,
            "g1",
            &RoutingRequestContext::default(),
            |_| healthy_facts(),
            &mut st,
        );
        let p_second = resolve_group(
            &cfg_rr,
            "g1",
            &RoutingRequestContext::default(),
            |_| healthy_facts(),
            &mut st,
        );
        let p_third = resolve_group(
            &cfg_rr,
            "g1",
            &RoutingRequestContext::default(),
            |_| healthy_facts(),
            &mut st,
        );
        assert_eq!(p_first.selected_provider.as_deref(), Some("p1"));
        assert_eq!(p_second.selected_provider.as_deref(), Some("p2"));
        assert_eq!(p_third.selected_provider.as_deref(), Some("p1"));

        // Weighted [2, 1] -> p1, p1, p2
        let cfg_w = base_cfg(RoutingStrategy::Weighted, vec![w1.clone(), w2.clone()]);
        let mut wst = RoutingRuntimeState::default();
        let seq: Vec<_> = (0..3)
            .map(|_| {
                resolve_group(
                    &cfg_w,
                    "g1",
                    &RoutingRequestContext::default(),
                    |_| healthy_facts(),
                    &mut wst,
                )
                .selected_provider
                .unwrap()
            })
            .collect();
        assert_eq!(seq, vec!["p1", "p1", "p2"]);

        // Drain + 跨 Session 隔离：Session A 粘性到 c2，Session B 绝不继承 Session A！
        let cfg_d = base_cfg(RoutingStrategy::Drain, vec![w1, w2]);
        let mut dst = RoutingRuntimeState::default();
        dst.drain_active.insert("g1".into(), "c1".into());
        let sess_a = RoutingRequestContext {
            session_id: Some("sess-A".into()),
            ..RoutingRequestContext::default()
        };
        let exp_a = resolve_group(&cfg_d, "g1", &sess_a, |_| healthy_facts(), &mut dst);
        assert_eq!(exp_a.selected_provider.as_deref(), Some("p1"));

        // 模拟 p1 耗尽/限流 -> 切换到 p2，且仅在 p1 耗尽时切换
        let exp_a2 = resolve_group(
            &cfg_d,
            "g1",
            &sess_a,
            |c| {
                let mut f = healthy_facts();
                if c.id == "c1" {
                    f.rate_limited = true;
                }
                f
            },
            &mut dst,
        );
        assert_eq!(exp_a2.selected_provider.as_deref(), Some("p2"));

        // 验证 sess-A 与 sess-B 粘性严格隔离
        dst.session_affinity
            .insert("sess-A".into(), ("g1".into(), "c2".into()));
        let sess_b = RoutingRequestContext {
            session_id: Some("sess-B".into()),
            ..RoutingRequestContext::default()
        };
        let exp_b = resolve_group(&cfg_rr, "g1", &sess_b, |_| healthy_facts(), &mut dst);
        assert!(!exp_b.affinity_applied);
    }

    #[test]
    fn cycle_detection_intent_fallback_and_frozen_snapshot_isolation() {
        let mut groups = BTreeMap::new();
        let g1 = RoutingGroup {
            id: "g1".into(),
            name: "G1".into(),
            description: None,
            enabled: true,
            strategy: RoutingStrategy::InOrder,
            default_model: None,
            candidates: vec![RoutingCandidate {
                id: "link".into(),
                provider_id: None,
                model_id: None,
                subscription_account_id: None,
                nested_group_id: Some("g2".into()),
                weight: 1,
                priority: 0,
                enabled: true,
                is_free: false,
            }],
            fallback_group_id: None,
            affinity_mode: qioqio_contract::AffinityMode::Auto,
            failover_policy: qioqio_contract::FailoverPolicy::default(),
            updated_at: None,
        };
        let g2 = RoutingGroup {
            id: "g2".into(),
            name: "G2".into(),
            description: None,
            enabled: true,
            strategy: RoutingStrategy::InOrder,
            default_model: None,
            candidates: vec![RoutingCandidate {
                id: "back".into(),
                provider_id: None,
                model_id: None,
                subscription_account_id: None,
                nested_group_id: Some("g1".into()),
                weight: 1,
                priority: 0,
                enabled: true,
                is_free: false,
            }],
            fallback_group_id: None,
            affinity_mode: qioqio_contract::AffinityMode::Auto,
            failover_policy: qioqio_contract::FailoverPolicy::default(),
            updated_at: None,
        };
        groups.insert("g1".into(), g1.clone());
        groups.insert("g2".into(), g2);
        assert!(validate_routing_group(&g1, &groups).is_err());

        // Intent JSON 解析：无效 JSON 与未知分类拒绝
        assert!(parse_classifier_json_output("not json", &["code"]).is_err());
        assert!(parse_classifier_json_output(r#"{"intent":"hallucinated"}"#, &["code"]).is_err());
        let (intent_id, conf) = parse_classifier_json_output(
            "```json\n{\"intent\":\"code\",\"confidence\":0.85}\n```",
            &["code"],
        )
        .unwrap();
        assert_eq!(intent_id, "code");
        assert_eq!(conf, Some(0.85));

        // Rule-based intent + Frozen snapshot 隔离测试
        let mut cfg = base_cfg(RoutingStrategy::InOrder, vec![cand("c1", "p-old", "m1")]);
        cfg.intent = IntentRouterConfig {
            enabled: true,
            categories: vec![IntentCategory {
                id: "code".into(),
                name: "Code".into(),
                description: "Coding".into(),
                target_group_id: "g1".into(),
                priority: 10,
                enabled: true,
                match_conditions: IntentMatchConditions {
                    agent: Some("codex".into()),
                    keywords: vec!["rust".into()],
                    ..IntentMatchConditions::default()
                },
            }],
            ..IntentRouterConfig::default()
        };
        let req = RoutingRequestContext {
            agent_id: Some("codex".into()),
            prompt_snippet: Some("refactor rust routing".into()),
            ..RoutingRequestContext::default()
        };
        assert_eq!(
            evaluate_intent_rule_based(&cfg.intent, &req).map(|x| x.0),
            Some("code".into())
        );

        let frozen = cfg.clone();
        // 控制面热更新 cfg 到 v8，但已冻结的 frozen 仍为 v7 并选出 p-old
        cfg.version = 8;
        cfg.groups.get_mut("g1").unwrap().candidates[0].provider_id = Some("p-new".into());
        let mut st = RoutingRuntimeState::default();
        let exp_frozen = resolve_group(&frozen, "g1", &req, |_| healthy_facts(), &mut st);
        assert_eq!(exp_frozen.config_version, 7);
        assert_eq!(exp_frozen.selected_provider.as_deref(), Some("p-old"));
    }

    #[test]
    fn five_affinity_modes_strict_guard_and_circuit_exclusion() {
        let c1 = cand("c1", "p1", "gpt-4o");
        let c2 = cand("c2", "p2", "gpt-4o");

        // 1. Off: never maintains stickiness
        let mut cfg_off = base_cfg(RoutingStrategy::RoundRobin, vec![c1.clone(), c2.clone()]);
        cfg_off.groups.get_mut("g1").unwrap().affinity_mode = AffinityMode::Off;
        let mut st_off = RoutingRuntimeState::default();
        let req_s = RoutingRequestContext {
            session_id: Some("sess-1".into()),
            session_key_source: SessionKeySource::ExplicitHeader,
            ..RoutingRequestContext::default()
        };
        let r1 = resolve_group(&cfg_off, "g1", &req_s, |_| healthy_facts(), &mut st_off);
        let r2 = resolve_group(&cfg_off, "g1", &req_s, |_| healthy_facts(), &mut st_off);
        assert_ne!(r1.selected_provider, r2.selected_provider);
        assert!(!r2.affinity_applied);

        // 2. Strict: pins to p1; when p1 goes down or circuit opens, refuses silent failover!
        let mut cfg_strict = base_cfg(RoutingStrategy::InOrder, vec![c1.clone(), c2.clone()]);
        cfg_strict.groups.get_mut("g1").unwrap().affinity_mode = AffinityMode::Strict;
        let mut st_strict = RoutingRuntimeState::default();
        let s1 = resolve_group(
            &cfg_strict,
            "g1",
            &req_s,
            |_| healthy_facts(),
            &mut st_strict,
        );
        assert_eq!(s1.selected_provider.as_deref(), Some("p1"));

        let s2 = resolve_group(
            &cfg_strict,
            "g1",
            &req_s,
            |c| {
                let mut f = healthy_facts();
                if c.id == "c1" {
                    f.circuit_open = true;
                }
                f
            },
            &mut st_strict,
        );
        assert_eq!(s2.selected_provider, None);
        assert!(s2.strict_error.as_deref().is_some_and(|e| e.contains("c1")));

        // 3. Turn: does not persist across calls
        let mut cfg_turn = base_cfg(RoutingStrategy::RoundRobin, vec![c1, c2]);
        cfg_turn.groups.get_mut("g1").unwrap().affinity_mode = AffinityMode::Turn;
        let mut st_turn = RoutingRuntimeState::default();
        let t1 = resolve_group(&cfg_turn, "g1", &req_s, |_| healthy_facts(), &mut st_turn);
        let t2 = resolve_group(&cfg_turn, "g1", &req_s, |_| healthy_facts(), &mut st_turn);
        assert_ne!(t1.selected_provider, t2.selected_provider);
    }
}
