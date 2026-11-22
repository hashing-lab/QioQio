//! config.json 文档：load/save/migrate（原子 + 0600；损坏隔离
//! `config.json.corrupt-<epoch>`，原字节保留）。
//!
//! 读端点用 [`load_readonly`]（损坏 → 503 `config_invalid`，绝不写盘）；
//! daemon 启动用 [`load_migrating`]（损坏隔离 + 缺省字段补齐后回写）。
//! 端口默认值唯一来源仍是 `qioqio_contract::PortsConfig`。

use serde::{Deserialize, Serialize};

use qioqio_contract::PortsConfig;
use qioqio_core::LogLevel;

use crate::error::{DaemonError, Result};
use crate::paths::write_private_atomic;

/// 当前 schema 版本。
pub const SCHEMA_VERSION: u32 = 1;

/// config.json 顶层文档（camelCase，与 UI/契约 `AppConfig` 对齐的字段子集）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ConfigDocument {
    /// schema 版本（迁移判定）。
    pub schema_version: u32,
    /// 端口与 upstream 声明（唯一来源 `qioqio_contract::PortsConfig`）。
    pub ports: PortsConfig,
    /// 登录时启动意图。
    pub launch_at_login: bool,
    /// 结构化日志级别。
    pub log_level: LogLevel,
}

impl Default for ConfigDocument {
    fn default() -> Self {
        Self {
            schema_version: SCHEMA_VERSION,
            ports: PortsConfig::default(),
            launch_at_login: false,
            log_level: LogLevel::Info,
        }
    }
}

impl ConfigDocument {
    /// 序列化字节（canonical JSON，一行换行结尾）。
    #[must_use]
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut text = serde_json::to_string_pretty(self).unwrap_or_default();
        text.push('\n');
        text.into_bytes()
    }

    /// 原子 0600 保存。
    ///
    /// # Errors
    /// 序列化或落盘失败。
    pub fn save(&self, path: &std::path::Path) -> Result<()> {
        write_private_atomic(path, &self.to_bytes())?;
        Ok(())
    }
}

/// 只读装载的结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfigLoad {
    /// 文件不存在 → 默认值（不写盘）。
    Missing(ConfigDocument),
    /// 读取成功。
    Loaded(ConfigDocument),
}

/// 只读装载（GET /api/config、诊断用；损坏返回 Err，不隔离不写回）。
///
/// # Errors
/// [`DaemonError::Config`]（损坏/非法）或 I/O 失败。
pub fn load_readonly(path: &std::path::Path) -> Result<ConfigLoad> {
    match std::fs::read_to_string(path) {
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            Ok(ConfigLoad::Missing(ConfigDocument::default()))
        }
        Err(err) => Err(err.into()),
        Ok(text) => {
            let doc: ConfigDocument = serde_json::from_str(&text)
                .map_err(|err| DaemonError::Config(format!("{}: {err}", path.display())))?;
            Ok(ConfigLoad::Loaded(doc))
        }
    }
}

/// 迁移式装载（daemon 启动 / `migrate --apply` 专用）。
///
/// - 文件缺失 → 写入默认（首次运行）；
/// - 损坏 → 原字节保留，隔离为 `<name>.corrupt-<epoch>`，再写默认；
/// - `schema_version` 缺失或偏旧 / 权限过宽 → 补齐后回写（迁移）。
///
/// 返回（文档, 是否发生过迁移/隔离）。
///
/// # Errors
/// I/O 失败。
pub fn load_migrating(path: &std::path::Path) -> Result<(ConfigDocument, bool)> {
    match std::fs::read_to_string(path) {
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            let doc = ConfigDocument::default();
            doc.save(path)?;
            Ok((doc, false))
        }
        Err(err) => Err(err.into()),
        Ok(text) => {
            let parsed: Result<ConfigDocument> = serde_json::from_str(&text)
                .map_err(|err| DaemonError::Config(format!("{}: {err}", path.display())));
            match parsed {
                Ok(doc) => {
                    let mut migrated = false;
                    let mut final_doc = doc;
                    if final_doc.schema_version < SCHEMA_VERSION {
                        final_doc.schema_version = SCHEMA_VERSION;
                        migrated = true;
                    }
                    if final_doc.schema_version > SCHEMA_VERSION {
                        return Err(DaemonError::Config(format!(
                            "{}: schema_version {} is newer than supported {}",
                            path.display(),
                            final_doc.schema_version,
                            SCHEMA_VERSION
                        )));
                    }
                    if let crate::paths::FileModeCheck::TooOpen(_) = crate::paths::file_mode(path) {
                        crate::paths::enforce_private_mode(path)?;
                        migrated = true;
                    }
                    if migrated {
                        final_doc.save(path)?;
                    }
                    Ok((final_doc, migrated))
                }
                Err(corrupt) => {
                    let epoch = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map(|d| d.as_secs())
                        .unwrap_or(0);
                    let corrupt_path = path.with_extension(format!("json.corrupt-{epoch}"));
                    std::fs::write(&corrupt_path, text.as_bytes())?;
                    crate::paths::enforce_private_mode(&corrupt_path)?;
                    let doc = ConfigDocument::default();
                    doc.save(path)?;
                    eprintln!(
                        "qioqio-daemon: config file was corrupt; original bytes preserved at {} ({corrupt})",
                        corrupt_path.display()
                    );
                    Ok((doc, true))
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::paths::{FileModeCheck, Paths};

    fn temp_home(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "qioqio-daemon-config-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn missing_file_migrating_writes_default_0600() {
        let home = temp_home("missing");
        let paths = Paths::under(&home);
        paths.ensure_layout().unwrap();
        let file = paths.config_file();
        let (doc, migrated) = load_migrating(&file).unwrap();
        assert_eq!(doc, ConfigDocument::default());
        assert!(!migrated);
        assert_eq!(crate::paths::file_mode(&file), FileModeCheck::Ok);
        // 只读装载在文件已存在时读同一份。
        assert_eq!(load_readonly(&file).unwrap(), ConfigLoad::Loaded(doc));
        std::fs::remove_dir_all(&home).unwrap();
    }

    #[test]
    fn corrupt_file_is_isolated_with_original_bytes() {
        let home = temp_home("corrupt");
        let paths = Paths::under(&home);
        paths.ensure_layout().unwrap();
        let file = paths.config_file();
        std::fs::write(&file, b"{ not json !!!").unwrap();
        let (doc, migrated) = load_migrating(&file).unwrap();
        assert_eq!(doc, ConfigDocument::default());
        assert!(migrated);
        let mut entries: Vec<_> = std::fs::read_dir(file.parent().unwrap())
            .unwrap()
            .filter_map(std::result::Result::ok)
            .map(|e| e.path())
            .filter(|p| {
                p.file_name()
                    .map(|n| n.to_string_lossy().contains("corrupt-"))
                    .unwrap_or(false)
            })
            .collect();
        assert_eq!(entries.len(), 1, "exactly one corrupt isolate");
        let isolate = entries.pop().unwrap();
        assert_eq!(std::fs::read(&isolate).unwrap(), b"{ not json !!!");
        // 新 config.json 可读且 0600。
        assert!(matches!(
            load_readonly(&file).unwrap(),
            ConfigLoad::Loaded(_)
        ));
        assert_eq!(crate::paths::file_mode(&file), FileModeCheck::Ok);
        std::fs::remove_dir_all(&home).unwrap();
    }

    #[test]
    fn readonly_load_reports_corrupt_without_touching_disk() {
        let home = temp_home("readonly");
        let paths = Paths::under(&home);
        paths.ensure_layout().unwrap();
        let file = paths.config_file();
        std::fs::write(&file, "null").unwrap();
        let err = load_readonly(&file).unwrap_err();
        assert!(matches!(err, DaemonError::Config(_)), "got {err:?}");
        // 原字节原样保留（只读路径绝不写盘）。
        assert_eq!(std::fs::read(&file).unwrap(), b"null");
        std::fs::remove_dir_all(&home).unwrap();
    }

    #[test]
    fn older_schema_version_is_bumped() {
        let home = temp_home("schema");
        let paths = Paths::under(&home);
        paths.ensure_layout().unwrap();
        let file = paths.config_file();
        std::fs::write(
            &file,
            r#"{"ports":{"frontend":18080,"mitm":18081,"gateway":8787,"control":18082,"socks":18083,"launchPool":[18100,18199],"upstream":"auto"},"launchAtLogin":true}"#,
        )
        .unwrap();
        let (doc, migrated) = load_migrating(&file).unwrap();
        assert!(migrated);
        assert_eq!(doc.schema_version, SCHEMA_VERSION);
        assert!(doc.launch_at_login);
        std::fs::remove_dir_all(&home).unwrap();
    }
}
