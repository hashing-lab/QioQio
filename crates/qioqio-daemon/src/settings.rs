//! settings.json 存储（daemon Control API 的 `GET/PATCH /api/settings`）。
//!
//! 单一事实来源原则：`ports`/`launchAtLogin` 属 config.json（`config.rs`），
//! settings.json 不重复存储；`GET /api/settings` 的 canonical `AppSettings`
//! 由这里拼装（补 config 的 ports/launchAtLogin 与 ingress 视图）。
//! 原子 0600 写走 [`crate::paths::write_private_atomic`]。

use serde::{Deserialize, Serialize};

use qioqio_contract::{
    AppSettings, Appearance, CloseBehavior, IngressMode, IngressState, PortsConfig,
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
    /// 是否存储响应体（本阶段恒不存储；字段保留为 UI 兼容）。
    pub store_bodies: bool,
    /// 日志保留天数。
    pub log_retention: u32,
    /// 脱敏开关。
    pub redact: bool,
    /// 上游超时（秒）。
    pub timeout: u32,
    /// 重试次数。
    pub retries: u32,
    /// 并发上限。
    pub concurrency: u32,
    /// telemetry（恒 false：无任何遥测出口）。
    pub telemetry: bool,
    /// HTTPS 检查（MITM）意图。
    pub https_inspection: bool,
    /// 各接入方式用户意图（canonical `IngressState[]`）。
    pub ingress: Vec<IngressState>,
}

fn default_ingress() -> Vec<IngressState> {
    vec![
        IngressState {
            mode: IngressMode::SystemProxy,
            enabled: false,
            active: false,
            detail: Some("system proxy takeover is not implemented in this daemon stage".into()),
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
            store_bodies: false,
            log_retention: 7,
            redact: true,
            timeout: 30,
            retries: 2,
            concurrency: 8,
            telemetry: false,
            https_inspection: true,
            ingress: default_ingress(),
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
            redact: self.redact,
            timeout: self.timeout,
            retries: self.retries,
            concurrency: self.concurrency,
            telemetry: self.telemetry,
            https_inspection: self.https_inspection,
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
        set!(redact);
        set!(timeout);
        set!(retries);
        set!(concurrency);
        set!(telemetry);
        set!(https_inspection);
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
