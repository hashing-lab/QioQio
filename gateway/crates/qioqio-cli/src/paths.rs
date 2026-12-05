//! CLI 侧运行时布局解析与 Control 目标发现（与 daemon `paths.rs` 同语义）。
//!
//! plan §4.2 要求 CLI 不依赖 daemon crate，因此这里保留一份轻量镜像实现；
//! 路径形状由集成测试与 daemon 侧对拍（同一 `QIOQIO_HOME` 布局）：
//!
//! - home：`QIOQIO_HOME` > `QIOQIO_APP_SUPPORT` >
//!   `$HOME/Library/Application Support/QioQio`；
//! - Control 端口：`--port` > `--home/config.json` 的 `ports.control` >
//!   契约默认 `DEFAULT_CONTROL_PORT`；
//! - token：`--token` > `<home>/runtime/router/state/control-api-token`（0600）。

use std::path::{Path, PathBuf};

use qioqio_contract::ports::DEFAULT_CONTROL_PORT;

/// 解析后的 CLI 目标。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ControlTarget {
    /// Control API 端口。
    pub port: u16,
    /// Bearer token（缺失 = 匿名，仅 /api/health 可用）。
    pub token: Option<String>,
}

/// 解析 home 目录（与 daemon `Paths::resolve` 同优先级）。
#[must_use]
pub fn resolve_home() -> PathBuf {
    let override_dir = std::env::var("QIOQIO_HOME")
        .ok()
        .filter(|v| !v.trim().is_empty())
        .or_else(|| {
            std::env::var("QIOQIO_APP_SUPPORT")
                .ok()
                .filter(|v| !v.trim().is_empty())
        });
    override_dir.map_or_else(
        || {
            let home = std::env::var("HOME").unwrap_or_else(|_| ".".to_string());
            PathBuf::from(home)
                .join("Library")
                .join("Application Support")
                .join("QioQio")
        },
        PathBuf::from,
    )
}

/// config.json 的 `ports.control`（缺失/非法 → None）。
#[must_use]
pub fn parse_control_port(config_text: &str) -> Option<u16> {
    let value: serde_json::Value = serde_json::from_str(config_text).ok()?;
    let port = value.get("ports")?.get("control")?.as_i64()?;
    if (1024..=65535).contains(&port) {
        Some(port as u16)
    } else {
        None
    }
}

/// `runtime-ports.json` 的 `control`（缺失/非法 → None）。
#[must_use]
pub fn parse_runtime_control_port(runtime_ports_text: &str) -> Option<u16> {
    let value: serde_json::Value = serde_json::from_str(runtime_ports_text).ok()?;
    let port = value.get("control")?.as_i64()?;
    if (1024..=65535).contains(&port) {
        Some(port as u16)
    } else {
        None
    }
}

/// 发现 Control 目标（`--port` / `--token` 显式值优先，其次 `runtime-ports.json`、再其次 `config.json`）。
#[must_use]
pub fn resolve_target(
    home: &Path,
    port_override: Option<u16>,
    token_override: Option<String>,
) -> ControlTarget {
    let port = port_override.unwrap_or_else(|| {
        std::fs::read_to_string(home.join("runtime/router/state/runtime-ports.json"))
            .ok()
            .and_then(|text| parse_runtime_control_port(&text))
            .or_else(|| {
                std::fs::read_to_string(home.join("config.json"))
                    .ok()
                    .and_then(|text| parse_control_port(&text))
            })
            .unwrap_or(DEFAULT_CONTROL_PORT)
    });
    let token = token_override.or_else(|| {
        let path = home.join("runtime/router/state/control-api-token");
        std::fs::read_to_string(path)
            .ok()
            .map(|text| text.trim().to_string())
            .filter(|token| !token.is_empty())
    });
    ControlTarget { port, token }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn control_port_parse_matches_daemon_config_shape() {
        assert_eq!(
            parse_control_port(r#"{"schemaVersion":1,"ports":{"control":18082,"frontend":18080}}"#,),
            Some(18082)
        );
        // 缺失/非法/越界 → None。
        assert_eq!(parse_control_port("{}"), None);
        assert_eq!(parse_control_port(r#"{"ports":{"control":80}}"#), None);
        assert_eq!(parse_control_port("not json"), None);
    }

    #[test]
    fn target_resolution_prefers_explicit_overrides() {
        let home = std::env::temp_dir().join(format!(
            "qioqio-cli-targets-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
        ));
        std::fs::create_dir_all(&home).unwrap();
        // 无 config → 契约默认端口；无 token 文件 → None。
        let target = resolve_target(&home, None, None);
        assert_eq!(target.port, DEFAULT_CONTROL_PORT);
        assert_eq!(target.token, None);
        // config.json 提供端口；token 文件提供 token。
        std::fs::write(home.join("config.json"), r#"{"ports":{"control":19099}}"#).unwrap();
        std::fs::create_dir_all(home.join("runtime/router/state")).unwrap();
        std::fs::write(
            home.join("runtime/router/state/control-api-token"),
            "tok-1\n",
        )
        .unwrap();
        let target = resolve_target(&home, None, None);
        assert_eq!(target.port, 19099);
        assert_eq!(target.token.as_deref(), Some("tok-1"));
        // runtime-ports.json 存在时优先于 config.json（兼容 --ephemeral-ports）。
        std::fs::write(
            home.join("runtime/router/state/runtime-ports.json"),
            r#"{"control":19123}"#,
        )
        .unwrap();
        let target = resolve_target(&home, None, None);
        assert_eq!(target.port, 19123);
        // 显式覆盖优先。
        let target = resolve_target(&home, Some(19500), Some("tok-2".into()));
        assert_eq!(target.port, 19500);
        assert_eq!(target.token.as_deref(), Some("tok-2"));
        std::fs::remove_dir_all(&home).unwrap();
    }
}
