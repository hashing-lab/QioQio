//! 有序路由规则与规则快照（archive `router/policy.py` OrderedRuleStore 迁移）。
//!
//! - 存储 `custom`/`agent` 规则（显式 `order`）；`default` 规则不存储，
//!   由 `defaultAction` 在评估最后合成（ARCH §6）。
//! - `freeze()` 在请求开始时冻结快照；之后的编辑只影响新请求。
//! - `reorder` 重复 id 拒绝；保留 id/origin `default` 拒绝（plan §3.1）。

use serde::{Deserialize, Serialize};
use serde_json::Value;

use qioqio_contract::{RuleAction, RuleMatch, RuleOrigin, Strategy, StrategyKind};

use crate::error::PolicyError;
use crate::glob;
use crate::identity::{AppIdentity, agent_rule_id, basename, validate_rule_key};

/// 评估阶段（与 contract `PolicyPhase` 同值）。
pub use qioqio_contract::PolicyPhase;

/// 存储/评估用的路由规则（rules.json 条目形状与 contract `Rule` 一致）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RoutingRule {
    pub id: String,
    #[serde(default)]
    pub name: String,
    // archive 语义：缺省 enabled=true（`bool(raw.get("enabled", True))`）。
    #[serde(default = "default_enabled")]
    pub enabled: bool,
    #[serde(default)]
    pub origin: RuleOrigin,
    #[serde(default)]
    pub order: i64,
    #[serde(rename = "match", default)]
    pub match_: RuleMatch,
    #[serde(default = "default_keep_action")]
    pub action: RuleAction,
    /// 契约字段；本阶段如实上报 0。
    #[serde(default)]
    pub hits24h: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_hit_at: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<f64>,
}

fn default_enabled() -> bool {
    true
}

fn default_keep_action() -> RuleAction {
    RuleAction::Keep
}

impl RoutingRule {
    /// 从 JSON 值解析（id 形状/origin 校验同 Python `RoutingRule.from_dict`）。
    pub fn from_value(raw: &Value) -> Result<Self, PolicyError> {
        let rule: RoutingRule = serde_json::from_value(raw.clone())
            .map_err(|e| PolicyError::InvalidDocument(format!("rule: {e}")))?;
        rule.validate()?;
        Ok(rule)
    }

    /// 规则校验。
    pub fn validate(&self) -> Result<(), PolicyError> {
        if !valid_rule_id(&self.id) {
            return Err(PolicyError::InvalidRuleId(self.id.clone()));
        }
        Ok(())
    }

    /// 规则匹配（Python `RoutingRule.matches`）：所有非空字段都按 glob 命中
    /// （大小写不敏感）。返回 (matched, note)。
    pub fn matches(
        &self,
        app: &AppIdentity,
        endpoint_id: &str,
        original_model: &str,
        phase: PolicyPhase,
    ) -> (bool, String) {
        let m = &self.match_;
        if let Some(pattern) = non_empty(&m.app) {
            let key = app.stable_key();
            if !glob::fnmatch_ci(pattern, &key) && !glob::fnmatch_ci(pattern, &app.name) {
                return (false, format!("app '{key}' !~ '{pattern}'"));
            }
        }
        if let Some(pattern) = non_empty(&m.endpoint)
            && (endpoint_id.is_empty() || !glob::fnmatch_ci(pattern, endpoint_id))
        {
            return (false, format!("endpoint '{endpoint_id}' !~ '{pattern}'"));
        }
        if let Some(pattern) = non_empty(&m.model) {
            if phase != PolicyPhase::Request {
                return (false, "model matchers decide after TLS only".to_string());
            }
            if original_model.is_empty() || !glob::fnmatch_ci(pattern, original_model) {
                return (false, format!("model '{original_model}' !~ '{pattern}'"));
            }
        }
        if let Some(pattern) = non_empty(&m.process) {
            let base = basename(&app.executable);
            let hit = (!base.is_empty() && glob::fnmatch_ci(pattern, base))
                || (!app.name.is_empty() && glob::fnmatch_ci(pattern, &app.name));
            if !hit {
                let shown = if base.is_empty() {
                    app.name.as_str()
                } else {
                    base
                };
                return (false, format!("process '{shown}' !~ '{pattern}'"));
            }
        }
        (true, "all matchers matched".to_string())
    }

    /// canonical `Rule` 视图（contract §1.6）。
    pub fn to_contract(&self) -> qioqio_contract::Rule {
        qioqio_contract::Rule {
            id: self.id.clone(),
            name: self.name.clone(),
            enabled: self.enabled,
            origin: self.origin,
            order: self.order,
            match_: self.match_.clone(),
            action: self.action.clone(),
            hits24h: self.hits24h,
            last_hit_at: self.last_hit_at,
            updated_at: self.updated_at,
        }
    }
}

fn non_empty(v: &Option<String>) -> Option<&str> {
    v.as_deref().filter(|s| !s.is_empty())
}

/// 规则 id 白名单：`[A-Za-z0-9._:-]{1,120}`。
pub fn valid_rule_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 120
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | ':' | '-'))
}

/// 规则存储文档（rules.json 形状）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RulesDocument {
    #[serde(default = "default_doc_version")]
    pub version: u32,
    #[serde(default = "default_keep_action")]
    pub default_action: RuleAction,
    #[serde(default)]
    pub rules: Vec<RoutingRule>,
}

fn default_doc_version() -> u32 {
    1
}

/// 规则补丁（PATCH 语义；`action.kind=inherit` 在 agent 规则上等价删除）。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RulePatch {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(rename = "match", default, skip_serializing_if = "Option::is_none")]
    pub match_: Option<RuleMatch>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action: Option<Strategy>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
}

/// `update_rule` 的结果：agent 规则上的 inherit 等价于删除。
#[derive(Debug, Clone, PartialEq)]
pub enum RuleUpdate {
    /// 更新后的规则。
    Updated(RoutingRule),
    /// 因 inherit 而删除（仅 agent 规则）。
    Deleted(RoutingRule),
    /// id 不存在。
    NotFound,
}

/// 请求开始时冻结的规则快照；之后的编辑永不影响它（契约 §1.6）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FrozenPolicy {
    /// 有序 custom/agent 规则（default 由 `default_action` 合成，恒最后）。
    pub rules: Vec<RoutingRule>,
    pub default_action: RuleAction,
    pub frozen_at: f64,
}

impl FrozenPolicy {
    /// 默认动作词。
    pub fn default_kind(&self) -> StrategyKind {
        self.default_action.kind()
    }
}

/// 持久有序规则集（纯内存；持久化由 daemon 调 [`OrderedRuleStore::to_document`]）。
#[derive(Debug, Clone, Default)]
pub struct OrderedRuleStore {
    rules: Vec<RoutingRule>,
    default_action: RuleAction,
}

impl OrderedRuleStore {
    /// 空存储：无规则 + 默认 keep（首次接触默认，ARCH §9）。
    pub fn new() -> Self {
        Self::default()
    }

    /// 从 JSON 文档构造。origin=default 的存储条目被忽略（default 永远合成）；
    /// 重复 id 报错（不污染已有状态）。
    pub fn from_document_str(json: &str) -> Result<Self, PolicyError> {
        let doc: RulesDocument = serde_json::from_str(json)
            .map_err(|e| PolicyError::InvalidDocument(format!("rules: {e}")))?;
        Self::from_document(&doc)
    }

    /// 从文档构造。
    pub fn from_document(doc: &RulesDocument) -> Result<Self, PolicyError> {
        let mut rules = Vec::new();
        let mut seen = std::collections::BTreeSet::new();
        for raw in &doc.rules {
            if raw.origin == RuleOrigin::Default {
                // default 是合成的，永不存储。
                continue;
            }
            raw.validate()?;
            if !seen.insert(raw.id.clone()) {
                return Err(PolicyError::DuplicateRuleId(raw.id.clone()));
            }
            rules.push(raw.clone());
        }
        rules.sort_by(|a, b| (a.order, a.id.as_str()).cmp(&(b.order, b.id.as_str())));
        Ok(Self {
            rules,
            default_action: doc.default_action.clone(),
        })
    }

    /// 序列化为 rules.json 文档。
    pub fn to_document(&self) -> RulesDocument {
        RulesDocument {
            version: 1,
            default_action: self.default_action.clone(),
            rules: self.rules.clone(),
        }
    }

    /// 有序 custom/agent 规则（default 不在其中）。
    pub fn ordered_rules(&self) -> &[RoutingRule] {
        &self.rules
    }

    pub fn default_action(&self) -> &RuleAction {
        &self.default_action
    }

    /// 修改默认动作（未命中默认；契约 §1.5/§2：keep 为首次接触默认）。
    pub fn set_default_action(&mut self, action: RuleAction) -> Result<(), PolicyError> {
        validate_action(&action)?;
        self.default_action = action;
        Ok(())
    }

    /// 按 id 查规则。
    pub fn rule(&self, rule_id: &str) -> Option<&RoutingRule> {
        self.rules.iter().find(|rule| rule.id == rule_id)
    }

    /// 某 stable key 的 agent 规则。
    pub fn agent_rule(&self, stable_key: &str) -> Option<&RoutingRule> {
        self.rule(&agent_rule_id(stable_key))
    }

    /// 新增规则。order<=0 时追加到末尾（10/20/30…）；重复 id 报错。
    pub fn add_rule(
        &mut self,
        mut rule: RoutingRule,
        now: f64,
    ) -> Result<RoutingRule, PolicyError> {
        rule.validate()?;
        if rule.origin == RuleOrigin::Default || rule.id == "default" {
            return Err(PolicyError::ReservedDefaultRule);
        }
        if self.rules.iter().any(|item| item.id == rule.id) {
            return Err(PolicyError::RuleExists(rule.id.clone()));
        }
        validate_action(&rule.action)?;
        if rule.order <= 0 {
            let next_order = self.rules.iter().map(|item| item.order).max().unwrap_or(0) + 10;
            rule.order = next_order;
        }
        rule.updated_at = Some(now);
        self.rules.push(rule.clone());
        self.rules
            .sort_by(|a, b| (a.order, a.id.as_str()).cmp(&(b.order, b.id.as_str())));
        Ok(rule)
    }

    /// PATCH name/match/action/enabled。agent 规则上的 inherit = 删除；
    /// custom 规则上的 inherit 报错（inherit 是 UI 态）。
    pub fn update_rule(
        &mut self,
        rule_id: &str,
        patch: &RulePatch,
        now: f64,
    ) -> Result<RuleUpdate, PolicyError> {
        let index = self
            .rules
            .iter()
            .position(|item| item.id == rule_id)
            .ok_or_else(|| PolicyError::InvalidDocument(format!("rule {rule_id:?} not found")))?;
        if let Some(Strategy::Inherit) = patch.action {
            // inherit 是 UI 态：agent 规则等价删除（ARCH §6）；custom 规则拒绝。
            if self.rules[index].origin == RuleOrigin::Agent {
                return Ok(RuleUpdate::Deleted(self.rules.remove(index)));
            }
            return Err(PolicyError::InheritNotStorable);
        }
        let existing = self.rules[index].clone();
        let action = match &patch.action {
            Some(strategy) => {
                let action = strategy_to_action(strategy)?;
                validate_action(&action)?;
                action
            }
            None => existing.action.clone(),
        };
        let match_ = patch
            .match_
            .clone()
            .unwrap_or_else(|| existing.match_.clone());
        let enabled = patch.enabled.unwrap_or(existing.enabled);
        let name = patch
            .name
            .clone()
            .map(|n| n.chars().take(120).collect())
            .unwrap_or_else(|| existing.name.clone());
        let updated = RoutingRule {
            id: existing.id.clone(),
            name,
            origin: existing.origin,
            match_,
            action,
            enabled,
            order: existing.order,
            hits24h: existing.hits24h,
            last_hit_at: existing.last_hit_at,
            updated_at: Some(now),
        };
        self.rules[index] = updated.clone();
        Ok(RuleUpdate::Updated(updated))
    }

    /// 删除规则；不存在返回 None。
    pub fn delete_rule(&mut self, rule_id: &str) -> Option<RoutingRule> {
        let index = self.rules.iter().position(|item| item.id == rule_id)?;
        Some(self.rules.remove(index))
    }

    /// 全量重排。`ids` 必须覆盖全部非 default 规则、无重复；缺失的规则追加在末尾；
    /// order 重排为 (position+1)*10（Python `reorder`）。
    pub fn reorder(&mut self, ids: &[String]) -> Result<Vec<RoutingRule>, PolicyError> {
        let mut seen = std::collections::BTreeSet::new();
        for id in ids {
            if !seen.insert(id.as_str()) {
                return Err(PolicyError::DuplicateReorderIds);
            }
        }
        let unknown: Vec<String> = ids
            .iter()
            .filter(|id| self.rule(id).is_none())
            .cloned()
            .collect();
        if !unknown.is_empty() {
            return Err(PolicyError::UnknownRuleIds(unknown));
        }
        let missing: Vec<String> = self
            .rules
            .iter()
            .map(|r| r.id.clone())
            .filter(|id| !seen.contains(id.as_str()))
            .collect();
        let mut full_order: Vec<String> = ids.to_vec();
        full_order.extend(missing);
        let mut reordered = Vec::with_capacity(self.rules.len());
        for (position, id) in full_order.iter().enumerate() {
            let Some(existing) = self.rule(id) else {
                continue;
            };
            let mut item = existing.clone();
            item.order = (position as i64 + 1) * 10;
            reordered.push(item);
        }
        self.rules = reordered.clone();
        Ok(reordered)
    }

    /// 首页快捷策略：每个应用一条 `origin=agent` 规则（upsert）。
    /// `inherit` = 删除该规则（ARCH §6）。
    pub fn upsert_agent_rule(
        &mut self,
        stable_key: &str,
        action: RuleAction,
        now: f64,
    ) -> Result<RoutingRule, PolicyError> {
        validate_rule_key(stable_key)?;
        validate_action(&action)?;
        if let Some(removed) = self.delete_agent_rule(stable_key) {
            let _ = removed;
        }
        let rule_id = agent_rule_id(stable_key);
        let name: String = format!("agent:{stable_key}").chars().take(120).collect();
        let rule = RoutingRule {
            id: rule_id,
            name,
            origin: RuleOrigin::Agent,
            match_: RuleMatch {
                app: Some(stable_key.to_string()),
                ..RuleMatch::default()
            },
            action,
            enabled: true,
            order: 10,
            hits24h: 0,
            last_hit_at: None,
            updated_at: Some(now),
        };
        self.rules.push(rule.clone());
        self.rules
            .sort_by(|a, b| (a.order, a.id.as_str()).cmp(&(b.order, b.id.as_str())));
        Ok(rule)
    }

    /// 删除 agent 规则（inherit 语义）。
    pub fn delete_agent_rule(&mut self, stable_key: &str) -> Option<RoutingRule> {
        self.delete_rule(&agent_rule_id(stable_key))
    }

    /// 请求开始时冻结快照（契约 §1.6；ARCH §6）。
    pub fn freeze(&self, now: f64) -> FrozenPolicy {
        FrozenPolicy {
            rules: self.rules.clone(),
            default_action: self.default_action.clone(),
            frozen_at: now,
        }
    }
}

/// `Strategy` → 存储动作（inherit 不允许作为存储动作）。
pub fn strategy_to_action(strategy: &Strategy) -> Result<RuleAction, PolicyError> {
    match strategy {
        Strategy::Inherit => Err(PolicyError::InheritNotStorable),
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

/// 动作校验：普通直连 route 必须携带 model；`group:<id>` / `intent:auto` 可由候选池动态选型。
pub fn validate_action(action: &RuleAction) -> Result<(), PolicyError> {
    match action {
        RuleAction::Route {
            model, provider, ..
        } if model.is_empty() && !provider.starts_with("group:") && provider != "intent:auto" => {
            Err(PolicyError::RouteNeedsModel)
        }
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rule(id: &str, action: RuleAction) -> RoutingRule {
        RoutingRule {
            id: id.to_string(),
            name: id.to_string(),
            origin: RuleOrigin::Custom,
            match_: RuleMatch::default(),
            action,
            enabled: true,
            order: 0,
            hits24h: 0,
            last_hit_at: None,
            updated_at: None,
        }
    }

    #[test]
    fn add_appends_order_tens() {
        let mut store = OrderedRuleStore::new();
        let second = store
            .add_rule(rule("second", RuleAction::Keep), 1.0)
            .unwrap();
        assert_eq!(second.order, 10);
        let first = store
            .add_rule(rule("first", RuleAction::Keep), 2.0)
            .unwrap();
        assert_eq!(first.order, 20);
        store.reorder(&["first".into(), "second".into()]).unwrap();
        let ordered: Vec<String> = store.ordered_rules().iter().map(|r| r.id.clone()).collect();
        assert_eq!(ordered, ["first", "second"]);
        assert_eq!(store.ordered_rules()[0].order, 10);
        assert_eq!(store.ordered_rules()[1].order, 20);
    }

    #[test]
    fn duplicate_and_reserved_ids_rejected() {
        let mut store = OrderedRuleStore::new();
        store.add_rule(rule("x", RuleAction::Keep), 1.0).unwrap();
        assert!(matches!(
            store.add_rule(rule("x", RuleAction::Keep), 2.0),
            Err(PolicyError::RuleExists(_))
        ));
        let mut reserved = rule("default", RuleAction::Keep);
        reserved.origin = RuleOrigin::Default;
        assert!(matches!(
            store.add_rule(reserved, 3.0),
            Err(PolicyError::ReservedDefaultRule)
        ));
    }

    #[test]
    fn invalid_rule_id_rejected() {
        let mut store = OrderedRuleStore::new();
        let mut bad = rule("bad id!", RuleAction::Keep);
        bad.id = "bad id!".into();
        assert!(matches!(
            store.add_rule(bad, 1.0),
            Err(PolicyError::InvalidRuleId(_))
        ));
    }

    #[test]
    fn route_action_requires_model() {
        let mut store = OrderedRuleStore::new();
        let bad = rule(
            "r",
            RuleAction::Route {
                model: String::new(),
                provider: "mock".into(),
                fallback_provider: None,
            },
        );
        assert!(matches!(
            store.add_rule(bad, 1.0),
            Err(PolicyError::RouteNeedsModel)
        ));
    }

    #[test]
    fn reorder_unknown_and_duplicate_rejected() {
        let mut store = OrderedRuleStore::new();
        store.add_rule(rule("a", RuleAction::Keep), 1.0).unwrap();
        store.add_rule(rule("b", RuleAction::Keep), 2.0).unwrap();
        assert!(matches!(
            store.reorder(&["b".into(), "ghost".into()]),
            Err(PolicyError::UnknownRuleIds(_))
        ));
        assert!(matches!(
            store.reorder(&["a".into(), "a".into()]),
            Err(PolicyError::DuplicateReorderIds)
        ));
        // 缺失的规则追加在末尾。
        store.reorder(&["b".into()]).unwrap();
        let ids: Vec<String> = store.ordered_rules().iter().map(|r| r.id.clone()).collect();
        assert_eq!(ids, ["b", "a"]);
    }

    #[test]
    fn agent_rule_inherit_deletes_custom_inherit_errors() {
        let mut store = OrderedRuleStore::new();
        store
            .upsert_agent_rule(
                "signing:com.example.agent",
                RuleAction::Route {
                    model: "mock-strong".into(),
                    provider: String::new(),
                    fallback_provider: None,
                },
                1.0,
            )
            .unwrap();
        let id = agent_rule_id("signing:com.example.agent");
        let patch = RulePatch {
            action: Some(Strategy::Inherit),
            ..RulePatch::default()
        };
        match store.update_rule(&id, &patch, 2.0).unwrap() {
            RuleUpdate::Deleted(removed) => assert_eq!(removed.origin, RuleOrigin::Agent),
            other => panic!("expected deletion, got {other:?}"),
        }
        assert!(store.agent_rule("signing:com.example.agent").is_none());

        store
            .add_rule(rule("custom-x", RuleAction::Keep), 3.0)
            .unwrap();
        assert!(matches!(
            store.update_rule("custom-x", &patch, 4.0),
            Err(PolicyError::InheritNotStorable)
        ));
    }

    #[test]
    fn stored_rule_defaults_enabled_true() {
        // archive `RoutingRule.from_dict`：缺省 enabled=true（不是 false）。
        let raw = serde_json::json!({
            "id": "a", "origin": "custom", "match": {}, "action": {"kind": "keep"}
        });
        let rule = RoutingRule::from_value(&raw).unwrap();
        assert!(rule.enabled);
        assert_eq!(rule.order, 0);
        // 显式 false 必须被尊重。
        let raw = serde_json::json!({
            "id": "b", "origin": "custom", "enabled": false, "match": {}, "action": {"kind": "keep"}
        });
        let rule = RoutingRule::from_value(&raw).unwrap();
        assert!(!rule.enabled);
    }

    #[test]
    fn document_roundtrip_and_default_skip() {
        let mut store = OrderedRuleStore::new();
        store.add_rule(rule("a", RuleAction::Keep), 1.0).unwrap();
        store.set_default_action(RuleAction::Passthrough).unwrap();
        let doc = store.to_document();
        let json = serde_json::to_value(&doc).unwrap();
        assert_eq!(
            json["defaultAction"],
            serde_json::json!({"kind": "passthrough"})
        );
        // origin=default 的存储条目被忽略；坏 JSON 报错而不是污染状态。
        let raw = serde_json::json!({
            "version": 1,
            "defaultAction": {"kind": "keep"},
            "rules": [
                {"id": "a", "name": "a", "origin": "custom", "match": {}, "action": {"kind": "keep"}},
                {"id": "synthetic", "origin": "default", "match": {}, "action": {"kind": "keep"}}
            ]
        });
        let parsed: RulesDocument = serde_json::from_value(raw).unwrap();
        let store2 = OrderedRuleStore::from_document(&parsed).unwrap();
        assert_eq!(store2.ordered_rules().len(), 1);
    }

    #[test]
    fn freeze_snapshot_is_json_serializable() {
        let mut store = OrderedRuleStore::new();
        store.add_rule(rule("a", RuleAction::Keep), 1.0).unwrap();
        let frozen = store.freeze(1710000000.0);
        let payload = serde_json::to_value(&frozen).unwrap();
        assert!(payload.get("defaultAction").is_some());
        assert_eq!(payload["frozenAt"], 1710000000.0);
    }

    #[test]
    fn model_matcher_note_mentions_tls() {
        let mut store = OrderedRuleStore::new();
        let mut r = rule("route-gpt5", RuleAction::Keep);
        r.match_ = RuleMatch {
            model: Some("gpt-5*".into()),
            ..RuleMatch::default()
        };
        store.add_rule(r, 1.0).unwrap();
        let app = AppIdentity::default();
        let frozen = store.freeze(1.0);
        let rule = &frozen.rules[0];
        let (matched, note) = rule.matches(&app, "", "", PolicyPhase::PreTls);
        assert!(!matched);
        assert!(note.contains("after TLS"), "note: {note}");
    }
}
