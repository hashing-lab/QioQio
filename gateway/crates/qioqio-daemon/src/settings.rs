//! settings.json 存储（daemon Control API 的 `GET/PATCH /api/settings`）。
//!
//! 单一事实来源原则：`ports`/`launchAtLogin` 属 config.json（`config.rs`），
//! settings.json 不重复存储；`GET /api/settings` 的 canonical `AppSettings`
//! 由这里拼装（补 config 的 ports/launchAtLogin 与 ingress 视图）。
//! 原子 0600 写走 [`crate::paths::write_private_atomic`]。

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use qioqio_contract::{
    AppSettings, Appearance, BabelTeleMode, BabelTeleOptions, CloseBehavior,
    DEFAULT_LOG_STORAGE_LIMIT_MB, GlobalTrafficMode, IngressMode, IngressState, PortsConfig,
};

use crate::error::Result;
use crate::paths::write_private_atomic;

/// settings.json 顶层文档（camelCase，字段名与契约 `AppSettings` 一致，
/// 除 ports/launchAtLogin——它们由 config.json 提供）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SettingsDocument {
    /// 关窗行为（hide|quit）。
    pub close_behavior: CloseBehavior,
    /// 外观。
    pub appearance: Appearance,
    /// 菜单栏图标意图。
    pub menubar_icon: bool,
    /// 是否存储响应体（默认 true；64KiB/侧截断。2026-11-23 用户决策移除
    /// 「正文永不落盘」契约）。
    pub store_bodies: bool,
    /// 日志保留天数。
    pub log_retention: u32,
    /// 日志与正文磁盘空间总上限（MiB，默认 5120 = 5 GiB）。
    pub log_storage_limit_mb: u32,
    /// 凭据掩码：作用于开发模式记录里头部/query 的凭据值（默认 true）。
    pub redact: bool,
    /// 开发模式（2026-11-23 用户决策）：记录保留所有字段——正文不截断
    /// （64MiB/侧内存护栏）、请求/上游请求/响应头与 query 入记录、`dev`
    /// 下补齐被默认映射省略的元数据；恒蕴含正文捕获。gateway config 是
    /// 启动快照，PATCH 后**下次 daemon 启动生效**（无热重载）。
    pub dev_mode: bool,
    /// 上游等待上限（秒，默认 30）。已接线（t-settings-wire）：supervisor
    /// `derive_timeouts` 派生 gateway `upstream_connect`（clamp 1..=10，
    /// 仅收紧方向；默认 30 → 历史默认 10s）。gateway config 是启动快照，
    /// PATCH 后**下次 daemon 启动生效**（无热重载）。
    pub timeout: u32,
    /// 预发送阶段上游 TCP 建连瞬断/超时的重试次数（Stage 11.6 已接线，范围
    /// `0..=5`，下次 daemon 启动生效；绝不重试已发送请求体或响应状态码）。
    pub retries: u32,
    /// 网关在途并发请求上限（Stage 11.6 已接线为前端并发信号量，范围
    /// `1..=512`，下次 daemon 启动生效）。
    pub concurrency: u32,
    /// telemetry 偏好（本地只读偏好：daemon **无任何外发遥测出口**，接受
    /// 任意布尔并持久化/回显）。
    pub telemetry: bool,
    /// HTTPS 检查（MITM）意图。
    pub https_inspection: bool,
    /// 全局流量运行模式（立即热生效，独立于持久化路由规则）。
    #[serde(default)]
    pub traffic_mode: GlobalTrafficMode,
    /// 各接入方式用户意图（canonical `IngressState[]`）。
    pub ingress: Vec<IngressState>,
    /// 实验性 BabelTele 上下文优化按 Agent 配置（默认空 = 全部关闭）。
    #[serde(default)]
    pub babel_tele_agents: BTreeMap<String, BabelTeleMode>,
    /// 实验性 BabelTele 全局选项（压缩后端 / 阈值 / 可选模型覆写）。
    #[serde(default)]
    pub babel_tele_options: BabelTeleOptions,
    /// 按 Egress Provider / Endpoint / Host 显式绑定的出站 TLS Profile。
    #[serde(default)]
    pub egress_tls_profiles: BTreeMap<String, qioqio_contract::EgressTlsProfileBinding>,
}

fn default_ingress() -> Vec<IngressState> {
    vec![
        IngressState {
            mode: IngressMode::SystemProxy,
            enabled: false,
            active: false,
            detail: None,
        },
        IngressState {
            mode: IngressMode::CliWrapper,
            enabled: false,
            active: false,
            detail: None,
        },
        IngressState {
            mode: IngressMode::ConsoleLaunch,
            enabled: false,
            active: false,
            detail: None,
        },
        IngressState {
            mode: IngressMode::NetworkExtension,
            enabled: false,
            active: false,
            detail: None,
        },
    ]
}

impl Default for SettingsDocument {
    fn default() -> Self {
        Self {
            close_behavior: CloseBehavior::Hide,
            appearance: Appearance::System,
            menubar_icon: true,
            // 2026-11-23 用户决策：正文默认落盘（原 false = metadata-only 契约
            // 已移除；凭据脱敏不受本开关影响）。
            store_bodies: true,
            log_retention: 7,
            log_storage_limit_mb: DEFAULT_LOG_STORAGE_LIMIT_MB,
            redact: true,
            dev_mode: false,
            timeout: 30,
            retries: 2,
            concurrency: 8,
            telemetry: false,
            https_inspection: true,
            traffic_mode: GlobalTrafficMode::NormalRouting,
            ingress: default_ingress(),
            babel_tele_agents: BTreeMap::new(),
            babel_tele_options: BabelTeleOptions::default(),
            egress_tls_profiles: BTreeMap::new(),
        }
    }
}

impl SettingsDocument {
    /// 装载（缺失 → 默认；只读路径，损坏返回 Err 不写盘）。
    ///
    /// # Errors
    /// I/O 或 JSON 解析失败。
    pub fn load(path: &std::path::Path) -> Result<Self> {
        match std::fs::read_to_string(path) {
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(err) => Err(err.into()),
            Ok(text) => serde_json::from_str(&text)
                .map_err(|err| crate::error::DaemonError::Config(format!("settings: {err}"))),
        }
    }

    /// 原子 0600 保存。
    ///
    /// # Errors
    /// 落盘失败。
    pub fn save(&self, path: &std::path::Path) -> Result<()> {
        let mut text = serde_json::to_string_pretty(self)?;
        text.push('\n');
        write_private_atomic(path, text.as_bytes())?;
        Ok(())
    }

    /// 拼装 canonical `AppSettings`（ports/launchAtLogin 来自 config）。
    #[must_use]
    pub fn to_app_settings(&self, ports: &PortsConfig, launch_at_login: bool) -> AppSettings {
        AppSettings {
            launch_at_login,
            close_behavior: self.close_behavior,
            appearance: self.appearance,
            menubar_icon: self.menubar_icon,
            ingress: self.ingress.clone(),
            ports: ports.clone(),
            store_bodies: self.store_bodies,
            log_retention: self.log_retention,
            log_storage_limit_mb: self.log_storage_limit_mb,
            redact: self.redact,
            dev_mode: self.dev_mode,
            timeout: self.timeout,
            retries: self.retries,
            concurrency: self.concurrency,
            telemetry: self.telemetry,
            https_inspection: self.https_inspection,
            traffic_mode: self.traffic_mode,
            babel_tele_agents: self.babel_tele_agents.clone(),
            babel_tele_options: self.babel_tele_options.clone(),
            egress_tls_profiles: self.egress_tls_profiles.clone(),
        }
    }

    /// 应用 PATCH（非 ports/launchAtLogin 部分；返回是否发生变化）。
    pub fn apply_patch(&mut self, patch: &qioqio_contract::SettingsPatch) -> bool {
        let mut changed = false;
        macro_rules! set {
            ($field:ident) => {
                if let Some(value) = &patch.$field {
                    if self.$field != *value {
                        self.$field = value.clone();
                        changed = true;
                    }
                }
            };
        }
        set!(close_behavior);
        set!(appearance);
        set!(menubar_icon);
        set!(store_bodies);
        set!(log_retention);
        set!(log_storage_limit_mb);
        set!(redact);
        set!(dev_mode);
        set!(timeout);
        set!(retries);
        set!(concurrency);
        set!(telemetry);
        set!(https_inspection);
        set!(traffic_mode);
        if let Some(agents) = &patch.babel_tele_agents {
            let mut normalized = BTreeMap::new();
            for (k, v) in agents {
                let trimmed = k.trim();
                if !trimmed.is_empty() && *v != BabelTeleMode::Off {
                    normalized.insert(trimmed.to_string(), *v);
                }
            }
            if self.babel_tele_agents != normalized {
                self.babel_tele_agents = normalized;
                changed = true;
            }
        }
        if let Some(opts) = &patch.babel_tele_options {
            let mut normalized = opts.clone();
            if normalized.llm_min_segment_tokens == 0 {
                normalized.llm_min_segment_tokens = 2000;
            }
            if self.babel_tele_options != normalized {
                self.babel_tele_options = normalized;
                changed = true;
            }
        }
        if let Some(profiles) = &patch.egress_tls_profiles {
            let normalized = normalize_egress_profiles(profiles);
            if self.egress_tls_profiles != normalized {
                self.egress_tls_profiles = normalized;
                changed = true;
            }
        }
        if let Some(ingress) = &patch.ingress {
            // 只接受合法 mode 词；重复 mode 拒绝（400 由调用方负责，这里保守跳过）。
            if ingress_valid(ingress) && self.ingress != *ingress {
                self.ingress = ingress.clone();
                changed = true;
            }
        }
        changed
    }
}

/// 规范化 Egress TLS Profile 映射 key（trim 去空，值统一 lowercase target）。
#[must_use]
pub fn normalize_egress_profiles(
    profiles: &BTreeMap<String, qioqio_contract::EgressTlsProfileBinding>,
) -> BTreeMap<String, qioqio_contract::EgressTlsProfileBinding> {
    let mut normalized = BTreeMap::new();
    for (k, v) in profiles {
        let trimmed = k.trim();
        if trimmed.is_empty() {
            continue;
        }
        let mut binding = v.clone();
        binding.profile = binding.profile.trim().to_string();
        if binding.profile.is_empty() {
            binding.profile = "standard".to_string();
        }
        normalized.insert(trimmed.to_ascii_lowercase(), binding);
    }
    normalized
}

/// ingress 列表校验：mode 合法且不重复。
#[must_use]
pub fn ingress_valid(ingress: &[IngressState]) -> bool {
    let modes: Vec<IngressMode> = ingress.iter().map(|s| s.mode).collect();
    modes.len() == ingress.len()
        && modes
            .iter()
            .all(|m| modes.iter().filter(|m2| **m2 == *m).count() == 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_file(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "qioqio-daemon-settings-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir.join("settings.json")
    }

    #[test]
    fn defaults_round_trip_and_assemble() {
        let file = temp_file("roundtrip");
        let doc = SettingsDocument::default();
        doc.save(&file).unwrap();
        let loaded = SettingsDocument::load(&file).unwrap();
        assert_eq!(loaded, doc);
        let app = loaded.to_app_settings(&PortsConfig::default(), true);
        assert!(app.launch_at_login);
        assert_eq!(app.close_behavior, CloseBehavior::Hide);
        assert_eq!(app.ports.frontend, 18080);
        // JSON 键是 camelCase。
        let json = serde_json::to_value(&doc).unwrap();
        assert!(json.get("closeBehavior").is_some());
        assert!(json.get("storeBodies").is_some());
        std::fs::remove_dir_all(file.parent().unwrap()).unwrap();
    }

    #[test]
    fn patch_changes_only_listed_fields() {
        let mut doc = SettingsDocument::default();
        let patch = qioqio_contract::SettingsPatch {
            redact: Some(false),
            timeout: Some(45),
            ..Default::default()
        };
        assert!(doc.apply_patch(&patch));
        assert!(!doc.redact);
        assert_eq!(doc.timeout, 45);
        assert_eq!(doc.retries, 2, "untouched field unchanged");
        // 幂等：同 patch 再打 → 无变化。
        assert!(!doc.apply_patch(&patch));
    }

    #[test]
    fn telemetry_and_reserved_fields_persist_without_runtime_effect() {
        // t-settings-wire 消解注释矛盾：telemetry 接受任意布尔并持久化/回显
        // （UI 冻结面有真实开关，Settings.tsx:281），daemon 无任何遥测出口
        // ——值不影响行为，因此不 400 拒绝；retries/concurrency 为保留字段，
        // 同样只做偏好持久化（落点 t-settings-limits）。
        let mut doc = SettingsDocument::default();
        assert!(!doc.telemetry);
        let changed = doc.apply_patch(&qioqio_contract::SettingsPatch {
            telemetry: Some(true),
            retries: Some(5),
            concurrency: Some(16),
            ..Default::default()
        });
        assert!(changed);
        assert!(
            doc.telemetry,
            "telemetry=true accepted and stored (echo-only)"
        );
        assert_eq!(doc.retries, 5);
        assert_eq!(doc.concurrency, 16);
        // 回写 false 同样接受（纯偏好持久化，无出口）。
        assert!(doc.apply_patch(&qioqio_contract::SettingsPatch {
            telemetry: Some(false),
            ..Default::default()
        }));
        assert!(!doc.telemetry);
    }

    #[test]
    fn dev_mode_defaults_off_and_round_trips() {
        // 开发模式默认关（默认记录形状不变）；显式开启后落盘 camelCase
        // `devMode` 并经 GET /api/settings 回显。
        let mut doc = SettingsDocument::default();
        assert!(!doc.dev_mode);
        assert!(!doc.to_app_settings(&PortsConfig::default(), false).dev_mode);
        assert!(doc.apply_patch(&qioqio_contract::SettingsPatch {
            dev_mode: Some(true),
            ..Default::default()
        }));
        let file = temp_file("devmode");
        doc.save(&file).unwrap();
        let text = std::fs::read_to_string(&file).unwrap();
        assert!(text.contains("\"devMode\": true"), "{text}");
        let loaded = SettingsDocument::load(&file).unwrap();
        assert_eq!(loaded, doc);
        assert!(
            loaded
                .to_app_settings(&PortsConfig::default(), false)
                .dev_mode
        );
        // 旧 settings.json（无 devMode / logStorageLimitMb 键）照常装载为默认。
        std::fs::write(&file, "{\"storeBodies\":true}").unwrap();
        let legacy = SettingsDocument::load(&file).unwrap();
        assert!(!legacy.dev_mode);
        assert_eq!(legacy.log_storage_limit_mb, DEFAULT_LOG_STORAGE_LIMIT_MB);
        std::fs::remove_dir_all(file.parent().unwrap()).unwrap();
    }

    #[test]
    fn ingress_patch_rejects_duplicate_modes() {
        let mut doc = SettingsDocument::default();
        let dup = vec![
            IngressState {
                mode: IngressMode::CliWrapper,
                enabled: true,
                active: false,
                detail: None,
            },
            IngressState {
                mode: IngressMode::CliWrapper,
                enabled: false,
                active: false,
                detail: None,
            },
        ];
        assert!(!ingress_valid(&dup));
        assert!(!doc.apply_patch(&qioqio_contract::SettingsPatch {
            ingress: Some(dup),
            ..Default::default()
        }));
    }
}
