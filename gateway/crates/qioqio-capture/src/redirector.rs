//! 官方 Mitmproxy Redirector.app 集成检查（**只读**，不改官方 app）。
//!
//! 边界（任务书与 stage-9 plan §6 一致）：
//! - QioQio 不构建、不签署、不嵌入 Network Extension，不修改官方 bundle / entitlement；
//! - 本模块只做只读探测（bundle 存在性、`CFBundleShortVersionString`、`codesign`、
//!   `systemextensionsctl list`），把结果映射为 [`RedirectorStatus`] 供 daemon
//!   状态 API / 诊断呈现；
//! - 缺失、签名无效、未授权、extension 不可用都必须给出明确诊断；
//!   **绝不静默切换流量路径**；System Proxy 回退只能由用户显式选择。
//!
//! 与 mitmproxy Rust core 的兼容组合记录（stage-9 spike + 本机只读实测）：
//! - Rust core：mitmproxy v0.12.10，git rev `07dae2c9e6609eb9840b2355450139bdeef0360a`
//!   （MSRV 1.88，rustc 1.93.1 下实测编译通过，需上游 lock pins，见根 `Cargo.toml`；
//!   crates.io 的 `mitmproxy` 只有 0.0.1 占位，不可用版本号依赖）；
//! - Redirector.app：上游 `src/packet_sources/macos.rs:25` 硬编码拉起
//!   `/Applications/Mitmproxy Redirector.app`，不做版本协商，因此本 crate 只校验
//!   存在性/签名/授权，不做版本白名单；
//! - 本机实测（2026-11-22，只读命令）：app `CFBundleShortVersionString = 2.0`、
//!   bundle id `org.mitmproxy.macos-redirector`、`codesign --verify --strict` 通过、
//!   `TeamIdentifier = S8XHQB96PW`、扩展
//!   `org.mitmproxy.macos-redirector.network-extension [activated enabled]`
//!   → `probe_redirector()` + `classify()` 判定 `Ready { version: "2.0" }`；
//! - **功能级版本组合兼容性：NOT TESTED**——验证它需要真实驱动 Network Extension
//!   流量过桥，按任务边界禁触碰（复现方式见 `manual_real_machine_probe` 测试）。

use serde::{Deserialize, Serialize};

/// 官方安装路径（上游 `src/packet_sources/macos.rs` 硬编码的同一路径）。
pub const REDIRECTOR_APP_PATH: &str = "/Applications/Mitmproxy Redirector.app";

/// 上游 redirector 的 Network Extension bundle id
/// （upstream `mitmproxy-macos/redirector/macos-redirector.xcodeproj`，PRODUCT_BUNDLE_IDENTIFIER，
/// rev 07dae2c9）。`systemextensionsctl list` 中以此开头的一行即为目标扩展。
pub const EXPECTED_EXTENSION_ID: &str = "org.mitmproxy.macos-redirector.network-extension";

/// 规划阶段实测的官方签名 Team ID（planning spike：codesign -dv TeamIdentifier）。
pub const EXPECTED_TEAM_IDENTIFIER: &str = "S8XHQB96PW";

/// Redirector.app 集成状态。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum RedirectorStatus {
    /// 就绪：bundle 在、签名与 Team ID 匹配、扩展已激活启用。
    Ready { version: String },
    /// 扩展存在但尚未获得用户授权——需要用户在系统设置中批准，QioQio 绝不代批。
    AuthorizationRequired {
        extension_id: String,
        /// systemextensionsctl 原文状态，如 `activated pending user authorization`。
        state: String,
    },
    /// 不可用，原因见 [`UnavailableReason`]。
    Unavailable { reason: UnavailableReason },
}

impl RedirectorStatus {
    pub fn is_ready(&self) -> bool {
        matches!(self, RedirectorStatus::Ready { .. })
    }
}

/// 不可用的具体原因（诊断信息直接呈现给用户）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "reason", rename_all = "snake_case")]
pub enum UnavailableReason {
    /// `/Applications/Mitmproxy Redirector.app` 不存在。
    BundleMissing { path: String },
    /// bundle 在但读不到版本号。
    VersionUnknown { detail: String },
    /// 代码签名校验失败（`codesign --verify` 非零）。
    CodeSignatureInvalid { detail: String },
    /// 签名的 Team ID 与官方不符（例如被重签过）。
    TeamIdentifierMismatch {
        found: Option<String>,
        expected: String,
    },
    /// systemextensionsctl list 里没有目标扩展。
    ExtensionNotInstalled { extension_id: String },
    /// 扩展已安装但处于禁用/失效状态。
    ExtensionDisabled { extension_id: String, state: String },
}

/// `probe_redirector()` 采集到的只读观测值。
///
/// [`classify`] 是纯函数：单测直接构造本结构，不依赖本机是否装了官方 app。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RedirectorProbe {
    pub bundle_exists: bool,
    /// Info.plist `CFBundleShortVersionString`。
    pub bundle_version: Option<String>,
    /// Info.plist `CFBundleIdentifier`。
    pub bundle_id: Option<String>,
    /// `codesign --verify --strict` 是否退出 0；命令失败为 `None`。
    pub signature_valid: Option<bool>,
    /// `codesign -dv` 输出中的 `TeamIdentifier=`。
    pub team_identifier: Option<String>,
    /// `systemextensionsctl list` 中目标扩展的观测；没看到为 `None`。
    pub extension_state: Option<ExtensionState>,
}

/// 一条 system extension 的观测值。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtensionState {
    pub identifier: String,
    /// `systemextensionsctl list` 行尾方括号内原文，如 `activated enabled`。
    pub flags: String,
}

/// 把只读观测值分类为 [`RedirectorStatus`]。纯函数、无副作用、无网络/命令调用。
pub fn classify(probe: &RedirectorProbe) -> RedirectorStatus {
    if !probe.bundle_exists {
        return RedirectorStatus::Unavailable {
            reason: UnavailableReason::BundleMissing {
                path: REDIRECTOR_APP_PATH.to_string(),
            },
        };
    }

    let Some(version) = probe.bundle_version.clone() else {
        return RedirectorStatus::Unavailable {
            reason: UnavailableReason::VersionUnknown {
                detail: format!(
                    "{}: CFBundleShortVersionString unreadable",
                    REDIRECTOR_APP_PATH
                ),
            },
        };
    };

    // 先验签名与 Team ID，再看扩展状态：被重签的 bundle 即使扩展在也判不可用。
    if probe.signature_valid != Some(true) {
        let detail = if probe.signature_valid.is_none() {
            "codesign could not run".to_string()
        } else {
            "codesign --verify --strict failed".to_string()
        };
        return RedirectorStatus::Unavailable {
            reason: UnavailableReason::CodeSignatureInvalid { detail },
        };
    }
    match probe.team_identifier.as_deref() {
        Some(EXPECTED_TEAM_IDENTIFIER) => {}
        found => {
            return RedirectorStatus::Unavailable {
                reason: UnavailableReason::TeamIdentifierMismatch {
                    found: found.map(str::to_string),
                    expected: EXPECTED_TEAM_IDENTIFIER.to_string(),
                },
            };
        }
    }

    let Some(ext) = &probe.extension_state else {
        return RedirectorStatus::Unavailable {
            reason: UnavailableReason::ExtensionNotInstalled {
                extension_id: EXPECTED_EXTENSION_ID.to_string(),
            },
        };
    };
    if ext.identifier != EXPECTED_EXTENSION_ID {
        return RedirectorStatus::Unavailable {
            reason: UnavailableReason::ExtensionNotInstalled {
                extension_id: EXPECTED_EXTENSION_ID.to_string(),
            },
        };
    }

    let flags = ext.flags.to_ascii_lowercase();
    if flags.split_whitespace().any(|word| word == "enabled") {
        RedirectorStatus::Ready { version }
    } else if flags.contains("authoriz") || flags.contains("approval") || flags.contains("user") {
        // 如 `activated pending user authorization` / `activated awaiting user approval`。
        RedirectorStatus::AuthorizationRequired {
            extension_id: ext.identifier.clone(),
            state: ext.flags.clone(),
        }
    } else {
        RedirectorStatus::Unavailable {
            reason: UnavailableReason::ExtensionDisabled {
                extension_id: ext.identifier.clone(),
                state: ext.flags.clone(),
            },
        }
    }
}

/// 解析 `systemextensionsctl list` 的一行。真实数据行是列制格式（列间为 tab）：
///
/// ```text
/// *  *  S8XHQB96PW  org.mitmproxy.macos-redirector.network-extension (2.0/1)  network-extension  [activated enabled]
/// ```
///
/// bundle id 是行内唯一的 reverse-DNS 形态 token（含点、字符受限），不是第一个
/// 列。表头、空行、`---` 分隔线、说明行返回 `None`。
pub fn parse_extension_line(line: &str) -> Option<ExtensionState> {
    let line = line.trim();
    if line.is_empty() || line.starts_with('-') {
        return None;
    }
    let open = line.rfind('[')?;
    let close = line.rfind(']')?;
    if close < open {
        return None;
    }
    let flags = line[open + 1..close].trim().to_string();
    if flags.is_empty() {
        return None;
    }
    let identifier = line[..open]
        .split_whitespace()
        .rev()
        .find(|token| looks_like_bundle_id(token))?
        .to_string();
    Some(ExtensionState { identifier, flags })
}

/// `com.example.something` 形态的 bundle id（排除 `(2.0/1)`、`*`、`S8XHQB96PW`、
/// `network-extension` 这类相邻列）。
fn looks_like_bundle_id(token: &str) -> bool {
    token.contains('.')
        && token.split('.').all(|part| {
            !part.is_empty()
                && part
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        })
}

/// 对本机做**只读**探测：bundle 存在性、Info.plist 版本、codesign、systemextensionsctl。
///
/// 只运行 `/usr/bin/plutil`、`/usr/bin/codesign`、`/usr/bin/systemextensionsctl`
/// 三个只读命令；不授权、不移除、不重签、不触碰任何系统状态。同步执行，
/// daemon 侧可放 `spawn_blocking`。任一命令失败都折算成观测值而不是报错。
pub fn probe_redirector() -> std::io::Result<RedirectorProbe> {
    let mut probe = RedirectorProbe::default();
    let bundle_path = std::path::Path::new(REDIRECTOR_APP_PATH);
    probe.bundle_exists = bundle_path.is_dir();
    if !probe.bundle_exists {
        return Ok(probe);
    }

    let info_plist = bundle_path.join("Contents/Info.plist");
    probe.bundle_version = read_plist_string(&info_plist, "CFBundleShortVersionString");
    probe.bundle_id = read_plist_string(&info_plist, "CFBundleIdentifier");

    probe.signature_valid = match std::process::Command::new("/usr/bin/codesign")
        .arg("--verify")
        .arg("--strict")
        .arg(bundle_path)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
    {
        Ok(status) => Some(status.success()),
        Err(_) => None,
    };

    probe.team_identifier = read_codesign_team_identifier(bundle_path);
    probe.extension_state = read_extension_state();

    Ok(probe)
}

/// `plutil -extract <key> raw -o - <plist>`；键不存在或命令失败返回 `None`。
fn read_plist_string(plist: &std::path::Path, key: &str) -> Option<String> {
    let output = std::process::Command::new("/usr/bin/plutil")
        .arg("-extract")
        .arg(key)
        .arg("raw")
        .arg("-o")
        .arg("-")
        .arg(plist)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if text.is_empty() { None } else { Some(text) }
}

/// `codesign -dv` 的 stderr 里找 `TeamIdentifier=…`。
fn read_codesign_team_identifier(bundle: &std::path::Path) -> Option<String> {
    let output = std::process::Command::new("/usr/bin/codesign")
        .arg("-dv")
        .arg(bundle)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    for line in stderr.lines() {
        if let Some(rest) = line.trim().strip_prefix("TeamIdentifier=") {
            let value = rest.trim().to_string();
            if !value.is_empty() {
                return Some(value);
            }
        }
    }
    None
}

/// `systemextensionsctl list` 里找目标扩展行。
fn read_extension_state() -> Option<ExtensionState> {
    let output = std::process::Command::new("/usr/bin/systemextensionsctl")
        .arg("list")
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    for line in stdout.lines() {
        if let Some(state) = parse_extension_line(line)
            && state.identifier == EXPECTED_EXTENSION_ID
        {
            return Some(state);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    fn ready_probe() -> RedirectorProbe {
        RedirectorProbe {
            bundle_exists: true,
            bundle_version: Some("11.2.1".to_string()),
            bundle_id: Some("org.mitmproxy.macos-redirector".to_string()),
            signature_valid: Some(true),
            team_identifier: Some(EXPECTED_TEAM_IDENTIFIER.to_string()),
            extension_state: Some(ExtensionState {
                identifier: EXPECTED_EXTENSION_ID.to_string(),
                flags: "activated enabled".to_string(),
            }),
        }
    }

    #[test]
    fn ready_when_bundle_signature_and_extension_all_ok() {
        let status = classify(&ready_probe());
        assert_eq!(
            status,
            RedirectorStatus::Ready {
                version: "11.2.1".to_string()
            }
        );
        assert!(status.is_ready());
    }

    #[test]
    fn missing_bundle_is_first_gate() {
        let mut probe = ready_probe();
        probe.bundle_exists = false;
        assert_eq!(
            classify(&probe),
            RedirectorStatus::Unavailable {
                reason: UnavailableReason::BundleMissing {
                    path: REDIRECTOR_APP_PATH.to_string()
                }
            }
        );
    }

    #[test]
    fn unreadable_version_reports_unknown() {
        let mut probe = ready_probe();
        probe.bundle_version = None;
        match classify(&probe) {
            RedirectorStatus::Unavailable {
                reason: UnavailableReason::VersionUnknown { .. },
            } => {}
            other => panic!("expected VersionUnknown, got {other:?}"),
        }
    }

    #[test]
    fn invalid_signature_rejected_even_with_extension_enabled() {
        let mut probe = ready_probe();
        probe.signature_valid = Some(false);
        assert!(matches!(
            classify(&probe),
            RedirectorStatus::Unavailable {
                reason: UnavailableReason::CodeSignatureInvalid { .. }
            }
        ));
    }

    #[test]
    fn team_identifier_mismatch_reports_found_and_expected() {
        let mut probe = ready_probe();
        probe.team_identifier = Some("OTHERTEAM1234".to_string());
        match classify(&probe) {
            RedirectorStatus::Unavailable {
                reason: UnavailableReason::TeamIdentifierMismatch { found, expected },
            } => {
                assert_eq!(found.as_deref(), Some("OTHERTEAM1234"));
                assert_eq!(expected, EXPECTED_TEAM_IDENTIFIER);
            }
            other => panic!("expected TeamIdentifierMismatch, got {other:?}"),
        }

        let mut probe = ready_probe();
        probe.team_identifier = None;
        assert!(matches!(
            classify(&probe),
            RedirectorStatus::Unavailable {
                reason: UnavailableReason::TeamIdentifierMismatch { found: None, .. }
            }
        ));
    }

    #[test]
    fn missing_or_foreign_extension_is_not_installed() {
        let mut probe = ready_probe();
        probe.extension_state = None;
        assert!(matches!(
            classify(&probe),
            RedirectorStatus::Unavailable {
                reason: UnavailableReason::ExtensionNotInstalled { .. }
            }
        ));

        let mut probe = ready_probe();
        probe.extension_state = Some(ExtensionState {
            identifier: "com.other.vendor.extension".to_string(),
            flags: "activated enabled".to_string(),
        });
        assert!(matches!(
            classify(&probe),
            RedirectorStatus::Unavailable {
                reason: UnavailableReason::ExtensionNotInstalled { .. }
            }
        ));
    }

    #[test]
    fn pending_user_authorization_maps_to_authorization_required() {
        for flags in [
            "activated pending user authorization",
            "awaiting user authorization",
            "activated awaiting user approval",
        ] {
            let mut probe = ready_probe();
            probe.extension_state = Some(ExtensionState {
                identifier: EXPECTED_EXTENSION_ID.to_string(),
                flags: flags.to_string(),
            });
            match classify(&probe) {
                RedirectorStatus::AuthorizationRequired {
                    extension_id,
                    state,
                } => {
                    assert_eq!(extension_id, EXPECTED_EXTENSION_ID);
                    assert_eq!(state, flags);
                }
                other => panic!("expected AuthorizationRequired for {flags:?}, got {other:?}"),
            }
        }
    }

    #[test]
    fn disabled_or_invalid_extension_maps_to_unavailable() {
        for flags in [
            "activated disabled",
            "terminated invalid",
            "unloaded not found",
        ] {
            let mut probe = ready_probe();
            probe.extension_state = Some(ExtensionState {
                identifier: EXPECTED_EXTENSION_ID.to_string(),
                flags: flags.to_string(),
            });
            match classify(&probe) {
                RedirectorStatus::Unavailable {
                    reason: UnavailableReason::ExtensionDisabled { state, .. },
                } => assert_eq!(state, flags),
                other => panic!("expected ExtensionDisabled for {flags:?}, got {other:?}"),
            }
        }
    }

    #[test]
    fn parses_extension_lines_and_rejects_headers() {
        // 列制真实格式（本机 systemextensionsctl list 实测，tab 分隔、前缀状态列）。
        let real_line = "*\t*\tS8XHQB96PW\torg.mitmproxy.macos-redirector.network-extension \
                         (2.0/1)\tnetwork-extension\t[activated enabled]";
        assert_eq!(
            parse_extension_line(real_line),
            Some(ExtensionState {
                identifier: EXPECTED_EXTENSION_ID.to_string(),
                flags: "activated enabled".to_string(),
            })
        );

        // 简化形态。
        let line = "org.mitmproxy.macos-redirector.network-extension \
                    (org.mitmproxy.macos-redirector/11.2.1) [activated enabled]";
        assert_eq!(
            parse_extension_line(line),
            Some(ExtensionState {
                identifier: EXPECTED_EXTENSION_ID.to_string(),
                flags: "activated enabled".to_string(),
            })
        );

        // 表头带 [state] 方括号，但没有 reverse-DNS token。
        assert_eq!(
            parse_extension_line("enabled\tactive\tteamID\tbundleID (version)\tname\t[state]"),
            None
        );
        assert_eq!(parse_extension_line("There are 3 extension(s)"), None);
        assert_eq!(
            parse_extension_line(
                "--- com.apple.system_extension.network_extension (Go to 'System Settings') ---"
            ),
            None
        );
        assert_eq!(parse_extension_line(""), None);
        assert_eq!(parse_extension_line("   "), None);
    }

    /// 本机真实探测（只读命令：plutil / codesign / systemextensionsctl）。
    /// 默认忽略——CI 环境没有官方 app；本机验证用
    /// `cargo test -p qioqio-capture -- --ignored --nocapture`。
    #[test]
    #[ignore = "requires the official Redirector.app on this machine"]
    fn manual_real_machine_probe() {
        let probe = probe_redirector().expect("probe must not fail");
        println!("probe = {probe:?}");
        let status = classify(&probe);
        println!("status = {status:?}");
        // 不在断言里写死本机状态；只要求探测与分类都能完整执行。
    }

    #[test]
    fn status_serializes_tagged_for_daemon_api() {
        let ready: Value = serde_json::to_value(classify(&ready_probe())).unwrap();
        assert_eq!(ready.get("status"), Some(&serde_json::json!("ready")));
        assert_eq!(ready.get("version"), Some(&serde_json::json!("11.2.1")));

        let mut probe = ready_probe();
        probe.extension_state = Some(ExtensionState {
            identifier: EXPECTED_EXTENSION_ID.to_string(),
            flags: "activated pending user authorization".to_string(),
        });
        let pending: Value = serde_json::to_value(classify(&probe)).unwrap();
        assert_eq!(
            pending.get("status"),
            Some(&serde_json::json!("authorization_required"))
        );
    }
}
