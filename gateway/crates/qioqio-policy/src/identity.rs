//! 应用身份与稳定键（archive `router/policy.py` AppIdentity / `app_from_stable_key`
//! 语义迁移；plan §5.8 Discovery stableKey 优先级）。
//!
//! stableKey 优先级：`launch:`（launch 会话）> `exec:<script_path>`（解释器脚本，
//! 必须在 signing/bundle 之前）> `signing:` > `bundle:` > `exec:` > `pid:`（仅诊断）。
//! `applicationId = "app-" + sha1(stableKey)[:16]`。

use serde::{Deserialize, Serialize};
use sha1::{Digest, Sha1};

use qioqio_contract::AttributionConfidence;

use crate::error::PolicyError;

/// 归因来源（与 contract 的 `AttributionSource` 词表一致）。
pub use qioqio_contract::AttributionSource as IdentitySource;

/// 能证明流量经环境受控入口（console launch / CLI wrapper）的来源集合。
/// 只有这些来源能真正落地应用级 bypass（ARCH §5）。
pub fn is_launch_source(source: IdentitySource) -> bool {
    matches!(
        source,
        IdentitySource::ConsoleLaunch | IdentitySource::CliWrapper
    )
}

/// 应用身份（frozen 输入；评估期间不读取进程/文件）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppIdentity {
    #[serde(default = "default_name")]
    pub name: String,
    #[serde(default)]
    pub executable: String,
    #[serde(default)]
    pub bundle_id: String,
    #[serde(default)]
    pub signing_identifier: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub process_start_time: Option<f64>,
    #[serde(default)]
    pub launch_session_id: String,
    #[serde(default)]
    pub source: IdentitySource,
    #[serde(default)]
    pub confidence: AttributionConfidence,
    /// 解释器运行的脚本路径：脚本是 Agent 的稳定身份（stage-6 task B）。
    #[serde(default)]
    pub script_path: String,
    /// Web Agent 的规范化主域名（Phase 2：`web:<canonical_host>`）。
    #[serde(default)]
    pub web_domain: String,
}

fn default_name() -> String {
    "unknown".to_string()
}

impl Default for AppIdentity {
    fn default() -> Self {
        Self {
            name: default_name(),
            executable: String::new(),
            bundle_id: String::new(),
            signing_identifier: String::new(),
            pid: None,
            process_start_time: None,
            launch_session_id: String::new(),
            source: IdentitySource::Unknown,
            confidence: AttributionConfidence::Unknown,
            script_path: String::new(),
            web_domain: String::new(),
        }
    }
}

impl AppIdentity {
    /// 稳定身份键（archive `AppIdentity.stable_key` 语义逐条迁移）。
    pub fn stable_key(&self) -> String {
        if is_launch_source(self.source) && !self.launch_session_id.is_empty() {
            return format!("launch:{}:{}", self.executable, self.name);
        }
        if !self.web_domain.is_empty() {
            return format!("web:{}", self.web_domain);
        }
        if !self.script_path.is_empty() {
            // 脚本是 Agent；解释器的 signing/bundle 归解释器，不能合并不同脚本。
            return format!("exec:{}", self.script_path);
        }
        if !self.signing_identifier.is_empty() {
            return format!("signing:{}", self.signing_identifier);
        }
        if !self.bundle_id.is_empty() {
            return format!("bundle:{}", self.bundle_id);
        }
        if !self.executable.is_empty() {
            return format!("exec:{}", self.executable);
        }
        if !self.launch_session_id.is_empty() {
            return format!("launch:{}", self.launch_session_id);
        }
        if let Some(pid) = self.pid {
            let start = self.process_start_time.unwrap_or(0.0);
            return format!("pid:{pid}:{start}");
        }
        "unknown".to_string()
    }

    /// 应用级 bypass 是否可落地（环境受控入口 + launch 会话）。
    pub fn is_launch_controlled(&self) -> bool {
        is_launch_source(self.source) && !self.launch_session_id.is_empty()
    }

    /// applicationId：`app-` + sha1(stableKey)[:16]。
    pub fn application_id(&self) -> String {
        application_id_for(&self.stable_key())
    }
}

/// sha1 十六进制小写（40 字符）。
pub fn sha1_hex(data: &[u8]) -> String {
    let mut hasher = Sha1::new();
    hasher.update(data);
    let digest = hasher.finalize();
    let mut out = String::with_capacity(digest.len() * 2);
    for byte in digest {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

/// applicationId 推导：`app-` + sha1(stableKey)[:16]（discovery.py:33-34）。
pub fn application_id_for(stable_key: &str) -> String {
    format!("app-{}", &sha1_hex(stable_key.as_bytes())[..16])
}

/// agent 规则 id：`agent:` + sha1(stable_key)[:12]（policy.py agent_rule_id）。
pub fn agent_rule_id(stable_key: &str) -> String {
    format!("agent:{}", &sha1_hex(stable_key.as_bytes())[..12])
}

/// 拒绝诊断兜底键作为持久规则键（stage-6 task B）。
///
/// `pid:<pid>:<start>` 随 PID 复用漂移、`unknown` 归并所有未知来源；
/// 策略必须以 launch/signing/bundle/exec 身份为键。未知来源保持 Unknown，
/// 直到用户将其转正为 Agent。
pub fn validate_rule_key(stable_key: &str) -> Result<(), PolicyError> {
    let key = stable_key.trim();
    if key.is_empty() || key == "unknown" || key.starts_with("pid:") {
        return Err(PolicyError::InvalidStableKey(key.to_string()));
    }
    Ok(())
}

/// 从稳定键重建代表性 AppIdentity（dry-run 用；UI 永远看不到活 PID）。
///
/// 保证调用方只拿到 stable key 时，也走与数据面完全相同的匹配代码路径。
pub fn app_from_stable_key(stable_key: &str, name: &str) -> AppIdentity {
    let key = stable_key.trim();
    let fallback_name = if name.is_empty() { "unknown" } else { name };
    if let Some(rest) = key.strip_prefix("web:") {
        return AppIdentity {
            name: if name.is_empty() {
                rest.to_string()
            } else {
                name.to_string()
            },
            web_domain: rest.to_ascii_lowercase(),
            source: IdentitySource::SiteAdapter,
            confidence: AttributionConfidence::BestEffort,
            ..AppIdentity::default()
        };
    }
    if let Some(rest) = key.strip_prefix("signing:") {
        return AppIdentity {
            name: fallback_name.to_string(),
            signing_identifier: rest.to_string(),
            source: IdentitySource::SocketAttribution,
            confidence: AttributionConfidence::BestEffort,
            ..AppIdentity::default()
        };
    }
    if let Some(rest) = key.strip_prefix("bundle:") {
        return AppIdentity {
            name: fallback_name.to_string(),
            bundle_id: rest.to_string(),
            source: IdentitySource::SocketAttribution,
            confidence: AttributionConfidence::BestEffort,
            ..AppIdentity::default()
        };
    }
    if let Some(rest) = key.strip_prefix("exec:") {
        return AppIdentity {
            name: fallback_name.to_string(),
            executable: rest.to_string(),
            source: IdentitySource::SocketAttribution,
            confidence: AttributionConfidence::BestEffort,
            ..AppIdentity::default()
        };
    }
    if let Some(rest) = key.strip_prefix("launch:") {
        // Python `key.split(":", 2)`：executable 最多到第二个冒号，其余是 name。
        let (executable, launch_name) = match rest.split_once(':') {
            Some((exe, tail)) => (exe, tail),
            None => (rest, ""),
        };
        let launch_name = if launch_name.is_empty() {
            fallback_name
        } else {
            launch_name
        };
        return AppIdentity {
            name: launch_name.to_string(),
            executable: executable.to_string(),
            launch_session_id: launch_name.to_string(),
            source: IdentitySource::ConsoleLaunch,
            confidence: AttributionConfidence::Authoritative,
            ..AppIdentity::default()
        };
    }
    if let Some(rest) = key.strip_prefix("pid:") {
        let mut parts = rest.split(':');
        let pid = parts.next().and_then(|p| p.parse::<u32>().ok());
        let start = parts
            .next()
            .and_then(|p| p.replace('.', "").parse::<u64>().ok())
            .map(|v| v as f64);
        return AppIdentity {
            name: fallback_name.to_string(),
            pid,
            process_start_time: start,
            ..AppIdentity::default()
        };
    }
    AppIdentity {
        name: fallback_name.to_string(),
        ..AppIdentity::default()
    }
}

/// executable 的 basename（规则 `process` 匹配维度）。
pub fn basename(path: &str) -> &str {
    path.rsplit(['/', '\\']).next().unwrap_or(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stable_key_priority_matches_python() {
        let launch = AppIdentity {
            name: "codex".into(),
            executable: "/usr/bin/python3".into(),
            launch_session_id: "ls-1".into(),
            source: IdentitySource::ConsoleLaunch,
            confidence: AttributionConfidence::Authoritative,
            ..AppIdentity::default()
        };
        assert_eq!(launch.stable_key(), "launch:/usr/bin/python3:codex");

        let script = AppIdentity {
            script_path: "/work/agent.py".into(),
            signing_identifier: "com.interpreter".into(),
            ..AppIdentity::default()
        };
        assert_eq!(script.stable_key(), "exec:/work/agent.py");

        let signing = AppIdentity {
            signing_identifier: "com.example.agent".into(),
            bundle_id: "com.example.bundle".into(),
            executable: "/opt/agent".into(),
            ..AppIdentity::default()
        };
        assert_eq!(signing.stable_key(), "signing:com.example.agent");

        let bundle = AppIdentity {
            bundle_id: "com.example.bundle".into(),
            executable: "/opt/agent".into(),
            ..AppIdentity::default()
        };
        assert_eq!(bundle.stable_key(), "bundle:com.example.bundle");

        let exec = AppIdentity {
            executable: "/opt/agent".into(),
            ..AppIdentity::default()
        };
        assert_eq!(exec.stable_key(), "exec:/opt/agent");

        let bare_launch = AppIdentity {
            launch_session_id: "ls-2".into(),
            source: IdentitySource::Unknown,
            ..AppIdentity::default()
        };
        assert_eq!(bare_launch.stable_key(), "launch:ls-2");

        let pid = AppIdentity {
            pid: Some(42),
            process_start_time: None,
            ..AppIdentity::default()
        };
        assert_eq!(pid.stable_key(), "pid:42:0");

        assert_eq!(AppIdentity::default().stable_key(), "unknown");
    }

    #[test]
    fn launch_controlled_gate() {
        let socket = AppIdentity {
            source: IdentitySource::SocketAttribution,
            launch_session_id: "ls-1".into(),
            ..AppIdentity::default()
        };
        assert!(!socket.is_launch_controlled());
        let launch = AppIdentity {
            source: IdentitySource::CliWrapper,
            launch_session_id: "ls-1".into(),
            ..AppIdentity::default()
        };
        assert!(launch.is_launch_controlled());
        let launch_no_session = AppIdentity {
            source: IdentitySource::ConsoleLaunch,
            ..AppIdentity::default()
        };
        assert!(!launch_no_session.is_launch_controlled());
    }

    #[test]
    fn application_id_is_sha1_prefix() {
        // Python: hashlib.sha1(stable_key).hexdigest()[:16]
        let expected: String = {
            use sha1::{Digest, Sha1};
            let mut h = Sha1::new();
            h.update(b"signing:com.example.agent");
            h.finalize()
                .iter()
                .take(8)
                .map(|b| format!("{b:02x}"))
                .collect()
        };
        assert_eq!(
            application_id_for("signing:com.example.agent"),
            format!("app-{expected}")
        );
    }

    #[test]
    fn diagnostic_keys_rejected_for_rules() {
        assert!(validate_rule_key("pid:42:0").is_err());
        assert!(validate_rule_key("unknown").is_err());
        assert!(validate_rule_key("").is_err());
        assert!(validate_rule_key("signing:com.example").is_ok());
    }

    #[test]
    fn app_from_stable_key_roundtrip() {
        let identity = AppIdentity {
            name: "Agent".into(),
            executable: "/opt/agent".into(),
            signing_identifier: "com.example.agent".into(),
            source: IdentitySource::SocketAttribution,
            confidence: AttributionConfidence::BestEffort,
            ..AppIdentity::default()
        };
        let rebuilt = app_from_stable_key(&identity.stable_key(), "Agent");
        assert_eq!(rebuilt.stable_key(), identity.stable_key());

        let launch = AppIdentity {
            name: "codex".into(),
            executable: "/usr/bin/node".into(),
            launch_session_id: "codex".into(),
            source: IdentitySource::ConsoleLaunch,
            confidence: AttributionConfidence::Authoritative,
            ..AppIdentity::default()
        };
        let rebuilt = app_from_stable_key(&launch.stable_key(), "x");
        assert_eq!(rebuilt.stable_key(), launch.stable_key());
        assert_eq!(rebuilt.source, IdentitySource::ConsoleLaunch);

        let web = app_from_stable_key("web:chat.deepseek.com", "DeepSeek Web");
        assert_eq!(web.stable_key(), "web:chat.deepseek.com");
        assert_eq!(web.source, IdentitySource::SiteAdapter);
        assert_eq!(web.confidence, AttributionConfidence::BestEffort);
        assert!(validate_rule_key(&web.stable_key()).is_ok());

        let browser_with_web = AppIdentity {
            name: "DeepSeek Web".into(),
            bundle_id: "com.google.Chrome".into(),
            executable: "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome".into(),
            web_domain: "chat.deepseek.com".into(),
            source: IdentitySource::SiteAdapter,
            confidence: AttributionConfidence::BestEffort,
            ..AppIdentity::default()
        };
        assert_eq!(browser_with_web.stable_key(), "web:chat.deepseek.com");
    }

    #[test]
    fn basename_handles_unix_and_windows() {
        assert_eq!(basename("/opt/agent"), "agent");
        assert_eq!(basename("agent"), "agent");
        assert_eq!(basename("C:\\tools\\agent.exe"), "agent.exe");
    }
}
