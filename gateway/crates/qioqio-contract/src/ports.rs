//! 端口契约（docs/implementation/00-port-map.md §1/§3；plan §5.1）。
//!
//! **默认值是全 workspace 唯一来源**：任何 crate 需要端口数字时引用这里的
//! 常量或 [`PortsConfig::default`]，禁止再写死数字。绑定 host 恒为
//! `127.0.0.1`，不提供配置项。
//!
//! 校验规则（00-port-map.md §3，PATCH /api/config 逐条执行）：
//! - 五个服务端口在 1024–65535、互不相等、不落在 launchPool 区间；
//! - launchPool 恰好 `[low, high]` 且 `low <= high`（长度由类型固定为 2）；
//! - upstream ∈ `auto` | `none` | `http://host:port`，且其端口不等于任何服务端口；
//! - `none` 表示直连；`auto` 的解析（读系统代理/防环/PAC 拒绝）由 supervisor 负责，
//!   本 crate 只校验形状。

use serde::{Deserialize, Serialize};

/// HTTP Proxy Frontend 默认端口（系统代理入口）。
pub const DEFAULT_FRONTEND_PORT: u16 = 18080;
/// 内部 MITM 默认端口（仅 Frontend 携带私有 token 访问，UI 只读）。
pub const DEFAULT_MITM_PORT: u16 = 18081;
/// 本地 LLM Gateway 默认端口。
pub const DEFAULT_GATEWAY_PORT: u16 = 8787;
/// Control API 默认端口。
pub const DEFAULT_CONTROL_PORT: u16 = 18082;
/// SOCKS5 Frontend 默认端口（socks 关闭时不监听，但端口字段保留）。
pub const DEFAULT_SOCKS_PORT: u16 = 18083;
/// Console Launch 端口池默认区间（00-port-map.md §5）。
pub const DEFAULT_LAUNCH_POOL: [u16; 2] = [18100, 18199];
/// upstream 默认值：`auto`（由 supervisor 解析为显式值或直连）。
pub const DEFAULT_UPSTREAM: &str = "auto";
/// 唯一绑定 host；不是配置项。
pub const BIND_HOST: &str = "127.0.0.1";

/// 合法监听端口下界（00-port-map.md §3：全部在 1024-65535）。
pub const MIN_PORT: u16 = 1024;
/// 合法监听端口上界。
pub const MAX_PORT: u16 = 65535;

/// 端口配置（00-port-map.md §3 `PortsConfig`；UI `schema.ts` 镜像）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PortsConfig {
    /// HTTP Proxy Frontend（默认 18080）。
    pub frontend: u16,
    /// 内部 MITM（默认 18081，只读）。
    pub mitm: u16,
    /// Gateway（默认 8787）。
    pub gateway: u16,
    /// Control API（默认 18082）。
    pub control: u16,
    /// SOCKS5 Frontend（默认 18083；socksEnabled=false 时不监听）。
    pub socks: u16,
    /// Launch 端口池（默认 `[18100, 18199]`，长度恒为 2）。
    pub launch_pool: [u16; 2],
    /// upstream：`auto` | `none` | `http://host:port`（默认 `auto`）。
    pub upstream: String,
}

impl Default for PortsConfig {
    fn default() -> Self {
        Self {
            frontend: DEFAULT_FRONTEND_PORT,
            mitm: DEFAULT_MITM_PORT,
            gateway: DEFAULT_GATEWAY_PORT,
            control: DEFAULT_CONTROL_PORT,
            socks: DEFAULT_SOCKS_PORT,
            launch_pool: DEFAULT_LAUNCH_POOL,
            upstream: DEFAULT_UPSTREAM.to_string(),
        }
    }
}

/// 端口校验冲突明细（daemon 以 409 + 冲突详情返回，见 00-port-map.md §3）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PortViolation {
    /// 机器码，如 `port_conflict` / `port_range` / `pool_conflict` / `upstream_invalid`。
    pub code: String,
    /// 人类可读说明（元数据，不含敏感信息）。
    pub message: String,
}

impl PortViolation {
    fn new(code: &str, message: impl Into<String>) -> Self {
        Self {
            code: code.to_string(),
            message: message.into(),
        }
    }
}

/// upstream 声明的解析结果（纯形状解析；`auto`/系统的实际解析在 supervisor）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpstreamSpec {
    /// `auto`：supervisor 读取系统代理后给出显式值或直连。
    Auto,
    /// `none`：直连。
    Direct,
    /// `http://host:port`：显式上游。
    Explicit { host: String, port: u16 },
}

impl PortsConfig {
    /// 五个服务端口：frontend、mitm、gateway、control、socks。
    pub fn service_ports(&self) -> [u16; 5] {
        [
            self.frontend,
            self.mitm,
            self.gateway,
            self.control,
            self.socks,
        ]
    }

    /// 端口是否落在 launchPool 区间内（含端点）。
    pub fn in_launch_pool(&self, port: u16) -> bool {
        let [low, high] = self.launch_pool;
        low <= high && port >= low && port <= high
    }

    /// 解析 upstream 字符串为形状（不做网络探测；`auto` 防环/PAC 检查在 supervisor）。
    pub fn parse_upstream(&self) -> Result<UpstreamSpec, PortViolation> {
        parse_upstream_str(&self.upstream)
    }

    /// 全量校验（00-port-map.md §3；全部通过返回 `Ok(())`，否则返回所有冲突）。
    pub fn validate(&self) -> Result<(), Vec<PortViolation>> {
        let mut violations = Vec::new();
        let ports = self.service_ports();
        let names = ["frontend", "mitm", "gateway", "control", "socks"];

        for (idx, &port) in ports.iter().enumerate() {
            if !(MIN_PORT..=MAX_PORT).contains(&port) {
                violations.push(PortViolation::new(
                    "port_range",
                    format!(
                        "{} port {} outside {}-{}",
                        names[idx], port, MIN_PORT, MAX_PORT
                    ),
                ));
            }
            if self.in_launch_pool(port) {
                violations.push(PortViolation::new(
                    "pool_conflict",
                    format!(
                        "{} port {} falls inside launchPool {:?}",
                        names[idx], port, self.launch_pool
                    ),
                ));
            }
        }

        for i in 0..ports.len() {
            for j in (i + 1)..ports.len() {
                if ports[i] == ports[j] {
                    violations.push(PortViolation::new(
                        "port_conflict",
                        format!("{} and {} both use port {}", names[i], names[j], ports[i]),
                    ));
                }
            }
        }

        let [low, high] = self.launch_pool;
        if low > high {
            violations.push(PortViolation::new(
                "pool_range",
                format!("launchPool low {low} > high {high}"),
            ));
        }
        for &bound in &self.launch_pool {
            if !(MIN_PORT..=MAX_PORT).contains(&bound) {
                violations.push(PortViolation::new(
                    "port_range",
                    format!("launchPool bound {bound} outside {MIN_PORT}-{MAX_PORT}"),
                ));
            }
        }

        match self.parse_upstream() {
            Ok(UpstreamSpec::Explicit { port, .. }) => {
                for (idx, &service) in ports.iter().enumerate() {
                    if port == service {
                        violations.push(PortViolation::new(
                            "upstream_conflict",
                            format!("upstream port {port} equals {} port", names[idx]),
                        ));
                    }
                }
            }
            Ok(_) => {}
            Err(violation) => violations.push(violation),
        }

        if violations.is_empty() {
            Ok(())
        } else {
            Err(violations)
        }
    }
}

/// 解析 upstream 字符串（`auto` | `none` | `http://host:port`）。
pub fn parse_upstream_str(raw: &str) -> Result<UpstreamSpec, PortViolation> {
    let trimmed = raw.trim();
    match trimmed {
        "auto" => return Ok(UpstreamSpec::Auto),
        "none" | "" => return Ok(UpstreamSpec::Direct),
        _ => {}
    }
    let rest = trimmed
        .strip_prefix("http://")
        .ok_or_else(|| invalid_upstream(trimmed))?;
    let (host, port_str) = rest
        .rsplit_once(':')
        .ok_or_else(|| invalid_upstream(trimmed))?;
    if host.is_empty() {
        return Err(invalid_upstream(trimmed));
    }
    let port: u16 = port_str.parse().map_err(|_| invalid_upstream(trimmed))?;
    if !(1..=MAX_PORT).contains(&port) {
        return Err(invalid_upstream(trimmed));
    }
    // 去尾斜杠等杂质的 host 不接受路径。
    if host.contains('/') {
        return Err(invalid_upstream(trimmed));
    }
    Ok(UpstreamSpec::Explicit {
        host: host.to_string(),
        port,
    })
}

fn invalid_upstream(raw: &str) -> PortViolation {
    PortViolation::new(
        "upstream_invalid",
        format!("upstream {raw:?} must be \"auto\", \"none\" or \"http://host:port\""),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_match_port_map() {
        let ports = PortsConfig::default();
        // 00-port-map.md §1 基线表逐项对拍。
        assert_eq!(ports.frontend, 18080);
        assert_eq!(ports.mitm, 18081);
        assert_eq!(ports.gateway, 8787);
        assert_eq!(ports.control, 18082);
        assert_eq!(ports.socks, 18083);
        assert_eq!(ports.launch_pool, [18100, 18199]);
        assert_eq!(ports.upstream, "auto");
        assert_eq!(BIND_HOST, "127.0.0.1");
        assert!(ports.validate().is_ok(), "defaults must validate clean");
    }

    #[test]
    fn serializes_camel_case_launch_pool() {
        let json = serde_json::to_value(PortsConfig::default()).unwrap();
        assert_eq!(json["frontend"], 18080);
        assert_eq!(json["mitm"], 18081);
        assert_eq!(json["gateway"], 8787);
        assert_eq!(json["control"], 18082);
        assert_eq!(json["socks"], 18083);
        assert_eq!(json["launchPool"], serde_json::json!([18100, 18199]));
        assert_eq!(json["upstream"], "auto");
        // 与 UI schema.ts DEFAULT_PORTS 往返一致。
        let round: PortsConfig = serde_json::from_value(json).unwrap();
        assert_eq!(round, PortsConfig::default());
    }

    #[test]
    fn rejects_equal_service_ports() {
        let ports = PortsConfig {
            socks: DEFAULT_FRONTEND_PORT,
            ..PortsConfig::default()
        };
        let violations = ports.validate().unwrap_err();
        assert!(
            violations.iter().any(|v| v.code == "port_conflict"),
            "expected port_conflict, got {violations:?}"
        );
    }

    #[test]
    fn rejects_service_port_inside_launch_pool() {
        let ports = PortsConfig {
            frontend: 18150,
            ..PortsConfig::default()
        };
        let violations = ports.validate().unwrap_err();
        assert!(violations.iter().any(|v| v.code == "pool_conflict"));
    }

    #[test]
    fn rejects_out_of_range_port() {
        let ports = PortsConfig {
            gateway: 80,
            ..PortsConfig::default()
        };
        let violations = ports.validate().unwrap_err();
        assert!(violations.iter().any(|v| v.code == "port_range"));
    }

    #[test]
    fn rejects_inverted_launch_pool() {
        let ports = PortsConfig {
            launch_pool: [18199, 18100],
            ..PortsConfig::default()
        };
        let violations = ports.validate().unwrap_err();
        assert!(violations.iter().any(|v| v.code == "pool_range"));
    }

    #[test]
    fn upstream_parsing_and_conflicts() {
        let ports = PortsConfig::default();
        assert_eq!(ports.parse_upstream().unwrap(), UpstreamSpec::Auto);
        let direct = PortsConfig {
            upstream: "none".into(),
            ..PortsConfig::default()
        };
        assert_eq!(direct.parse_upstream().unwrap(), UpstreamSpec::Direct);
        let explicit = PortsConfig {
            upstream: "http://127.0.0.1:7890".into(),
            ..PortsConfig::default()
        };
        assert_eq!(
            explicit.parse_upstream().unwrap(),
            UpstreamSpec::Explicit {
                host: "127.0.0.1".into(),
                port: 7890
            }
        );
        assert!(explicit.validate().is_ok());
        // 7890 是用户自己的上游端口，绝不等于 QioQio 服务端口。
        let conflict = PortsConfig {
            upstream: "http://127.0.0.1:18080".into(),
            ..PortsConfig::default()
        };
        let violations = conflict.validate().unwrap_err();
        assert!(violations.iter().any(|v| v.code == "upstream_conflict"));
        // 非法形状：socks5 scheme / 缺端口 / 空主机。
        for bad in [
            "socks5://127.0.0.1:7890",
            "http://127.0.0.1",
            "http://:7890",
        ] {
            let ports = PortsConfig {
                upstream: bad.into(),
                ..PortsConfig::default()
            };
            assert_eq!(
                ports.validate().unwrap_err()[0].code,
                "upstream_invalid",
                "bad upstream {bad:?}"
            );
        }
    }

    #[test]
    fn empty_upstream_means_direct() {
        // 迁移期兼容：Python upstream=auto 的形状保留；空串按直连处理。
        assert_eq!(parse_upstream_str("").unwrap(), UpstreamSpec::Direct);
    }
}
