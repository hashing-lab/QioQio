//! Bypass / keep / route / passthrough 的配置层（archive `router/policy.py`
//! BypassPolicy 数据面输入迁移；纯内存，文件持久化归 daemon）。
//!
//! 层级：
//! - `global_bypass_hosts`：pre-TLS 硬门禁（最高优先级）；
//! - `bypass_endpoints`：endpoint host(+paths) bypass；
//! - `applications` + overrides：legacy 应用策略层（`inherit|bypass_llm|bypass_all`），
//!   读取兼容，新写入一律走 canonical 五策略（agent 规则）。

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use qioqio_contract::{BypassPolicyKind, BypassRule, BypassScope, BypassSnapshot, StrategyKind};

use crate::error::PolicyError;
use crate::glob;
use crate::identity::{AppIdentity, is_launch_source, sha1_hex};
use crate::rules::OrderedRuleStore;

/// legacy 词表（迁移期读取兼容；canonical 映射见 [`legacy_to_canonical`]）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LegacyPolicy {
    Inherit,
    BypassLlm,
    BypassAll,
}

impl LegacyPolicy {
    pub fn as_str(&self) -> &'static str {
        match self {
            LegacyPolicy::Inherit => "inherit",
            LegacyPolicy::BypassLlm => "bypass_llm",
            LegacyPolicy::BypassAll => "bypass_all",
        }
    }
}

/// legacy → canonical（契约 §1.5 迁移表）。
pub fn legacy_to_canonical(legacy: LegacyPolicy) -> StrategyKind {
    match legacy {
        LegacyPolicy::Inherit => StrategyKind::Inherit,
        LegacyPolicy::BypassLlm => StrategyKind::Bypass,
        LegacyPolicy::BypassAll => StrategyKind::Bypass,
    }
}

/// 应用级 bypass 不可落地的原因（如实降级为 passthrough，ARCH §5）。
pub const BYPASS_UNAVAILABLE_REASON: &str = "application_bypass_unavailable_on_ingress";
/// 不可落地时的 trace 说明文本（保持 archive 原文以对齐 trace 断言）。
pub const BYPASS_UNAVAILABLE_NOTE: &str = "application-level bypass is only realizable through an env-controlled ingress (console launch / CLI wrapper session); a system-proxy or network-extension ingress cannot exempt a single process - use passthrough or an endpoint/host bypass instead";

/// endpoint bypass 规则（policy.json `bypass_endpoints` 条目）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EndpointBypass {
    pub host: String,
    #[serde(default)]
    pub paths: Vec<String>,
}

impl EndpointBypass {
    /// host glob（大小写不敏感；归一去尾点）。
    pub fn host_matches(&self, host: &str) -> bool {
        let normalized = normalize_host(host);
        glob::fnmatch_ci(&self.host.to_lowercase(), &normalized)
    }

    /// path 匹配：无 paths = 全部路径；剥离 query 后逐条 fnmatch（大小写敏感）。
    pub fn path_matches(&self, path: &str) -> bool {
        if self.paths.is_empty() {
            return true;
        }
        let clean = path.split('?').next().unwrap_or("/");
        let clean = if clean.is_empty() { "/" } else { clean };
        self.paths
            .iter()
            .any(|pattern| glob::fnmatch(pattern, clean))
    }
}

/// legacy 应用规则（policy.json `applications` 条目；字段名保持 snake_case）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApplicationRule {
    #[serde(default = "default_inherit")]
    pub policy: LegacyPolicy,
    #[serde(default)]
    pub signing_identifier: String,
    #[serde(default)]
    pub bundle_id: String,
    #[serde(default)]
    pub executable: String,
}

fn default_inherit() -> LegacyPolicy {
    LegacyPolicy::Inherit
}

impl ApplicationRule {
    /// 匹配（Python `ApplicationRule.matches`：按声明维度精确/通配）。
    pub fn matches(&self, app: &AppIdentity) -> bool {
        if !self.signing_identifier.is_empty() {
            return !app.signing_identifier.is_empty()
                && app.signing_identifier == self.signing_identifier;
        }
        if !self.bundle_id.is_empty() {
            return !app.bundle_id.is_empty() && app.bundle_id == self.bundle_id;
        }
        if !self.executable.is_empty() {
            if app.executable.is_empty() {
                return false;
            }
            if self.executable.contains(['*', '?', '[']) {
                return glob::fnmatch(&self.executable, &app.executable);
            }
            return app.executable == self.executable;
        }
        false
    }
}

/// policy.json 文档形状。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct BypassDocument {
    #[serde(default = "default_doc_version")]
    pub version: u32,
    #[serde(default)]
    pub global_bypass_hosts: Vec<String>,
    #[serde(default)]
    pub bypass_endpoints: Vec<EndpointBypass>,
    #[serde(default)]
    pub applications: Vec<ApplicationRule>,
}

fn default_doc_version() -> u32 {
    1
}

/// overrides 文档形状（stable_key → legacy policy）。
pub type OverridesDocument = BTreeMap<String, LegacyPolicy>;

/// bypass 配置（纯内存）。
#[derive(Debug, Clone, Default)]
pub struct BypassConfig {
    global_hosts: Vec<String>,
    endpoints: Vec<EndpointBypass>,
    applications: Vec<ApplicationRule>,
    overrides: OverridesDocument,
}

impl BypassConfig {
    /// 空配置（未命中默认 keep 的来源）。
    pub fn empty() -> Self {
        Self::default()
    }

    /// 内置默认（archive config/policy.json）。
    pub fn builtin() -> Self {
        Self::from_documents(
            &serde_json::from_str(crate::defaults::POLICY_JSON)
                .expect("built-in policy fixture parses"),
            None,
        )
        .expect("built-in policy fixture validates")
    }

    /// 从 policy.json + overrides.json 文档构造（读取宽容：未知 policy 词归
    /// inherit / 忽略，等价 Python `_parse_app_rule` / `reload_overrides`）。
    pub fn from_documents(
        policy_doc: &BypassDocument,
        overrides_doc: Option<&OverridesDocument>,
    ) -> Result<Self, PolicyError> {
        let global_hosts = policy_doc
            .global_bypass_hosts
            .iter()
            .filter(|h| !h.trim().is_empty())
            .map(|h| normalize_host(h))
            .collect();
        let endpoints = policy_doc
            .bypass_endpoints
            .iter()
            .filter(|item| !item.host.trim().is_empty())
            .map(|item| EndpointBypass {
                host: normalize_host(&item.host),
                paths: item.paths.clone(),
            })
            .collect();
        let applications = policy_doc.applications.clone();
        let overrides = overrides_doc.cloned().unwrap_or_default();
        Ok(Self {
            global_hosts,
            endpoints,
            applications,
            overrides,
        })
    }

    /// 从原始 JSON 值构造（宽容解析，坏文档 → 空，等价 Python `reload(force)`）。
    /// overrides 逐键过滤未知 policy 词（等价 `reload_overrides`）。
    pub fn from_json(
        policy_doc: &Value,
        overrides_doc: Option<&Value>,
    ) -> Result<Self, PolicyError> {
        let parsed: BypassDocument = serde_json::from_value(policy_doc.clone()).unwrap_or_default();
        let mut overrides = OverridesDocument::new();
        if let Some(Value::Object(map)) = overrides_doc {
            for (key, value) in map {
                let Some(word) = value.as_str() else { continue };
                let Ok(policy) = serde_json::from_value::<LegacyPolicy>(Value::String(word.into()))
                else {
                    continue;
                };
                overrides.insert(key.clone(), policy);
            }
        }
        Self::from_documents(&parsed, Some(&overrides))
    }

    pub fn global_hosts(&self) -> &[String] {
        &self.global_hosts
    }

    pub fn endpoint_rules(&self) -> &[EndpointBypass] {
        &self.endpoints
    }

    pub fn applications(&self) -> &[ApplicationRule] {
        &self.applications
    }

    pub fn overrides(&self) -> &OverridesDocument {
        &self.overrides
    }

    /// global bypass host 判定（pre-TLS 硬门禁）。
    pub fn global_bypass(&self, host: &str) -> bool {
        let normalized = normalize_host(host);
        self.global_hosts
            .iter()
            .any(|pattern| glob::fnmatch(&pattern.to_lowercase(), &normalized))
    }

    /// pre-TLS endpoint bypass：仅 host-only 规则在该阶段生效。
    pub fn endpoint_bypass_host(&self, host: &str) -> Option<&EndpointBypass> {
        self.endpoints
            .iter()
            .find(|rule| rule.paths.is_empty() && rule.host_matches(host))
    }

    /// request 阶段 endpoint bypass：host + path。
    pub fn endpoint_bypass_request(&self, host: &str, path: &str) -> Option<&EndpointBypass> {
        self.endpoints
            .iter()
            .find(|rule| rule.host_matches(host) && rule.path_matches(path))
    }

    /// legacy application policy：override 优先，其次 applications 模式规则。
    pub fn application_policy(&self, app: &AppIdentity) -> LegacyPolicy {
        if let Some(policy) = self.overrides.get(&app.stable_key()) {
            return *policy;
        }
        for rule in &self.applications {
            if rule.matches(app) {
                return rule.policy;
            }
        }
        LegacyPolicy::Inherit
    }

    /// legacy policy 读取（stable key 形式；跳过 applications 模式层）。
    pub fn application_policy_for_key(&self, stable_key: &str) -> LegacyPolicy {
        self.overrides
            .get(stable_key)
            .copied()
            .unwrap_or(LegacyPolicy::Inherit)
    }

    /// canonical 策略：override（映射）→ applications 模式规则（映射）→
    /// agent 规则动作 → inherit。
    pub fn application_strategy(
        &self,
        app: &AppIdentity,
        rules: &OrderedRuleStore,
    ) -> StrategyKind {
        self.strategy_for_key(&app.stable_key(), Some(app), rules)
    }

    /// 只知道 stable key 时的 canonical 策略（dry-run 路径）。
    pub fn strategy_for_key(
        &self,
        stable_key: &str,
        app: Option<&AppIdentity>,
        rules: &OrderedRuleStore,
    ) -> StrategyKind {
        if let Some(legacy) = self.overrides.get(stable_key) {
            return legacy_to_canonical(*legacy);
        }
        if let Some(app) = app {
            for rule in &self.applications {
                if rule.matches(app) {
                    return legacy_to_canonical(rule.policy);
                }
            }
        }
        if rules
            .agent_rule(stable_key)
            .is_some_and(|rule| rule.enabled)
        {
            return rules.agent_rule(stable_key).unwrap().action.kind();
        }
        StrategyKind::Inherit
    }

    /// console 可编辑的 override 层写入（daemon 负责落盘）。
    pub fn set_override(
        &mut self,
        stable_key: &str,
        policy: LegacyPolicy,
    ) -> Result<(), PolicyError> {
        crate::identity::validate_rule_key(stable_key)?;
        self.overrides.insert(stable_key.to_string(), policy);
        Ok(())
    }

    pub fn remove_override(&mut self, stable_key: &str) {
        self.overrides.remove(stable_key);
    }

    /// canonical bypass 视图（契约 §1.8 / §3.6）。
    ///
    /// endpoint 行 id 由 host+paths 派生，保证刷新间稳定；app 行来自
    /// overrides 层（稳定键 → legacy policy 映射）；`inherit` 行无数据面
    /// 效果，不输出。
    pub fn bypass_snapshot(&self) -> BypassSnapshot {
        let mut endpoints = Vec::new();
        for rule in &self.endpoints {
            let digest = sha1_hex(format!("{}|{}", rule.host, rule.paths.join(",")).as_bytes());
            endpoints.push(BypassRule {
                id: format!("bep-{}", &digest[..10]),
                scope: BypassScope::Endpoint,
                host: Some(rule.host.clone()),
                paths: if rule.paths.is_empty() {
                    None
                } else {
                    Some(rule.paths.clone())
                },
                app_stable_key: None,
                policy: BypassPolicyKind::Bypass,
                enabled: true,
                reason: None,
            });
        }
        let mut apps = Vec::new();
        for (stable_key, legacy) in &self.overrides {
            if *legacy == LegacyPolicy::Inherit {
                continue;
            }
            let digest = sha1_hex(stable_key.as_bytes());
            let policy = match legacy {
                LegacyPolicy::BypassAll | LegacyPolicy::BypassLlm => BypassPolicyKind::Bypass,
                LegacyPolicy::Inherit => unreachable!("filtered above"),
            };
            apps.push(BypassRule {
                id: format!("bapp-{}", &digest[..10]),
                scope: BypassScope::App,
                host: None,
                paths: None,
                app_stable_key: Some(stable_key.clone()),
                policy,
                enabled: true,
                reason: None,
            });
        }
        BypassSnapshot {
            global: self.global_hosts.clone(),
            endpoints,
            apps,
        }
    }
}

/// host 归一：trim + lower + 去尾点（archive `str(item).lower().rstrip(".")`）。
pub fn normalize_host(host: &str) -> String {
    host.trim().to_lowercase().trim_end_matches('.').to_string()
}

/// 应用级 bypass 是否可落地（环境受控入口；ARCH §5）。
pub fn application_bypass_available(app: &AppIdentity) -> bool {
    is_launch_source(app.source) && !app.launch_session_id.is_empty()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn doc() -> BypassDocument {
        serde_json::from_str(
            r#"{
                "version": 1,
                "global_bypass_hosts": ["github.com", "*.github.com"],
                "bypass_endpoints": [
                    {"host": "private.example.com"},
                    {"host": "api.openai.com", "paths": ["/v1/models"]}
                ],
                "applications": [
                    {"policy": "bypass_llm", "signing_identifier": "com.example.private"},
                    {"policy": "bypass_all", "executable": "/opt/private-agent"}
                ]
            }"#,
        )
        .unwrap()
    }

    #[test]
    fn global_bypass_glob() {
        let cfg = BypassConfig::from_documents(&doc(), None).unwrap();
        assert!(cfg.global_bypass("github.com"));
        assert!(cfg.global_bypass("api.github.com"));
        assert!(!cfg.global_bypass("github.com.evil"));
        assert!(!cfg.global_bypass("api.openai.com"));
    }

    #[test]
    fn endpoint_bypass_host_vs_path_phases() {
        let cfg = BypassConfig::from_documents(&doc(), None).unwrap();
        // host-only 规则 pre-TLS 生效。
        assert!(cfg.endpoint_bypass_host("private.example.com").is_some());
        // path-only bypass 在 pre-TLS 不生效（TLS 后才能看路径）。
        assert!(cfg.endpoint_bypass_host("api.openai.com").is_none());
        assert!(
            cfg.endpoint_bypass_request("api.openai.com", "/v1/models")
                .is_some()
        );
        assert!(
            cfg.endpoint_bypass_request("api.openai.com", "/v1/responses")
                .is_none()
        );
    }

    #[test]
    fn application_policy_layers() {
        let mut cfg = BypassConfig::from_documents(&doc(), None).unwrap();
        let private = AppIdentity {
            signing_identifier: "com.example.private".into(),
            ..AppIdentity::default()
        };
        assert_eq!(cfg.application_policy(&private), LegacyPolicy::BypassLlm);
        let private_exec = AppIdentity {
            executable: "/opt/private-agent".into(),
            ..AppIdentity::default()
        };
        assert_eq!(
            cfg.application_policy(&private_exec),
            LegacyPolicy::BypassAll
        );
        let other = AppIdentity {
            executable: "/opt/agent".into(),
            ..AppIdentity::default()
        };
        assert_eq!(cfg.application_policy(&other), LegacyPolicy::Inherit);
        // override 优先于模式规则。
        cfg.set_override(&private.stable_key(), LegacyPolicy::BypassAll)
            .unwrap();
        assert_eq!(cfg.application_policy(&private), LegacyPolicy::BypassAll);
    }

    #[test]
    fn wildcard_executable_rule() {
        let doc = BypassDocument {
            version: 1,
            global_bypass_hosts: vec![],
            bypass_endpoints: vec![],
            applications: vec![ApplicationRule {
                policy: LegacyPolicy::BypassAll,
                signing_identifier: String::new(),
                bundle_id: String::new(),
                executable: "/opt/agent*".into(),
            }],
        };
        let cfg = BypassConfig::from_documents(&doc, None).unwrap();
        let app = AppIdentity {
            executable: "/opt/agent-2".into(),
            ..AppIdentity::default()
        };
        assert!(cfg.applications()[0].matches(&app));
        let other = AppIdentity {
            executable: "/usr/bin/agent-2".into(),
            ..AppIdentity::default()
        };
        assert!(!cfg.applications()[0].matches(&other));
    }

    #[test]
    fn bypass_snapshot_stable_ids() {
        let cfg = BypassConfig::from_documents(&doc(), None).unwrap();
        let snapshot = cfg.bypass_snapshot();
        assert_eq!(snapshot.global, vec!["github.com", "*.github.com"]);
        let bep = &snapshot.endpoints[1];
        assert_eq!(bep.host.as_deref(), Some("api.openai.com"));
        assert_eq!(bep.paths.as_deref(), Some(&["/v1/models".to_string()][..]));
        assert_eq!(bep.policy, BypassPolicyKind::Bypass);
        // id 稳定：同一输入两次快照 id 相同。
        let again = cfg.bypass_snapshot();
        assert_eq!(snapshot.endpoints[0].id, again.endpoints[0].id);
    }

    #[test]
    fn overrides_filter_unknown_values_per_key() {
        // 未知 policy 词在读取层逐键过滤，不影响合法键（Python reload_overrides）。
        let overrides_doc: Value = serde_json::from_str(
            r#"{"signing:ok": "bypass_llm", "signing:bad": "totally-unknown"}"#,
        )
        .unwrap();
        let cfg = BypassConfig::from_json(&serde_json::json!({}), Some(&overrides_doc)).unwrap();
        assert_eq!(
            cfg.application_policy_for_key("signing:ok"),
            LegacyPolicy::BypassLlm
        );
        assert_eq!(
            cfg.application_policy_for_key("signing:bad"),
            LegacyPolicy::Inherit
        );
    }

    #[test]
    fn builtin_policy_document_has_global_hosts() {
        let cfg = BypassConfig::builtin();
        assert!(cfg.global_bypass("github.com"));
        assert!(cfg.global_bypass("registry.npmjs.org"));
        assert!(
            cfg.endpoint_bypass_request("api.anthropic.com", "/v1/models")
                .is_some()
        );
    }
}
