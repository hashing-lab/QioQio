//! 网关运行配置与校验。
//!
//! 端口数字一律由 daemon 从 `qioqio_contract::PortsConfig` 传入；本 crate
//! 只做交叉校验（listen ≠ mitm、upstream 不撞任何 QioQio 服务端口），
//! 不提供端口默认值。绑定 host 恒为 `qioqio_contract::ports::BIND_HOST`。
//!
//! 校验码沿用契约 `PortViolation`：`port_conflict` / `upstream_conflict` /
//! `internal_token_missing` / `bind_not_loopback`。

use std::time::Duration;

use qioqio_contract::{IngressMode, PortViolation};

/// 显式上游路由（supervisor 已把 `auto` 解析为显式值后才传入；
/// [`qioqio_contract::UpstreamSpec::Auto`] 绝不进入本 crate）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpstreamRoute {
    /// 直连目标 host:port。
    Direct,
    /// 经 HTTP 代理 CONNECT 隧道转发。
    Http { host: String, port: u16 },
    /// 经 SOCKS5 上游代理（支持 RFC 1928/1929 无认证与用户名密码认证）转发。
    Socks5 {
        host: String,
        port: u16,
        username: Option<String>,
        password: Option<String>,
    },
}

impl UpstreamRoute {
    /// 从契约 `UpstreamSpec`（已解析）构造；`Auto` 必须被 supervisor 消化，
    /// 直接传入视为配置错误。
    ///
    /// # Errors
    /// `Auto` 时返回 `upstream_invalid` violation。
    pub fn from_resolved(spec: &qioqio_contract::UpstreamSpec) -> Result<Self, PortViolation> {
        match spec {
            qioqio_contract::UpstreamSpec::Direct => Ok(Self::Direct),
            qioqio_contract::UpstreamSpec::Explicit { host, port } => Ok(Self::Http {
                host: host.clone(),
                port: *port,
            }),
            qioqio_contract::UpstreamSpec::Auto => Err(PortViolation {
                code: "upstream_invalid".to_string(),
                message: "upstream=auto must be resolved to explicit http://host:port or none by the supervisor before entering the gateway".to_string(),
            }),
        }
    }

    /// 解析显式 HTTP / SOCKS5 上游探测或测试地址（支持可选 `user:pass@` 与 `[::1]:port`）。
    ///
    /// # Errors
    /// 当 scheme 不受支持、缺少端口或 host 非法时返回可读错误（不包含凭据）。
    pub fn parse_probe_str(raw: &str) -> Result<Self, String> {
        let trimmed = raw.trim();
        if trimmed.is_empty()
            || trimmed.eq_ignore_ascii_case("none")
            || trimmed.eq_ignore_ascii_case("direct")
        {
            return Ok(Self::Direct);
        }
        let (is_socks5, rest) = if let Some(r) = trimmed.strip_prefix("http://") {
            (false, r)
        } else if let Some(r) = trimmed.strip_prefix("socks5h://") {
            (true, r)
        } else if let Some(r) = trimmed.strip_prefix("socks5://") {
            (true, r)
        } else {
            return Err("unsupported upstream scheme (expected direct, none, http://, socks5://, or socks5h://)".to_string());
        };
        let rest = rest.trim_end_matches('/');
        let (auth_part, host_port) = match rest.rsplit_once('@') {
            Some((auth, hp)) => (Some(auth), hp),
            None => (None, rest),
        };
        let (username, password) = if let Some(auth) = auth_part {
            match auth.split_once(':') {
                Some((u, p)) => (Some(u.to_string()), Some(p.to_string())),
                None => (Some(auth.to_string()), None),
            }
        } else {
            (None, None)
        };
        let authority = crate::authority::Authority::parse(host_port, 0)
            .map_err(|_| "upstream host:port must specify an explicit valid port".to_string())?;
        if is_socks5 {
            Ok(Self::Socks5 {
                host: authority.host().to_string(),
                port: authority.port(),
                username,
                password,
            })
        } else {
            Ok(Self::Http {
                host: authority.host().to_string(),
                port: authority.port(),
            })
        }
    }

    /// 事件元数据用的 upstream 展示（无凭据字段，可安全落日志）。
    pub fn display(&self) -> String {
        match self {
            Self::Direct => "direct".to_string(),
            Self::Http { host, port } => {
                if host.contains(':') && !host.starts_with('[') {
                    format!("http://[{host}]:{port}")
                } else {
                    format!("http://{host}:{port}")
                }
            }
            Self::Socks5 { host, port, .. } => {
                if host.contains(':') && !host.starts_with('[') {
                    format!("socks5://[{host}]:{port}")
                } else {
                    format!("socks5://{host}:{port}")
                }
            }
        }
    }
}

/// 超时窗口（archive `SOCKET_TIMEOUT=15s` 语义的对齐点：头部读取与 MITM
/// 应答窗口 15s；上游 connect 10s；隧道建立后无空闲超时，长连接语义）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Timeouts {
    /// 请求头/CONNECT 协商读取窗口。
    pub head: Duration,
    /// 上游 TCP（或上游代理）connect 窗口。
    pub upstream_connect: Duration,
    /// MITM 链路：连 MITM + 读 200 + TLS 握手窗口。
    pub mitm_handshake: Duration,
}

impl Default for Timeouts {
    fn default() -> Self {
        Self {
            head: Duration::from_secs(15),
            upstream_connect: Duration::from_secs(10),
            mitm_handshake: Duration::from_secs(15),
        }
    }
}

/// 请求体上限与网关并发/建连重试限制（防无界缓冲；流式透传支持大文件上传）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// 单请求 body 最大字节数；超限显式 413。
    pub max_request_body_bytes: u64,
    /// 在途并发请求上限（`0` 表示不启用信号量限制；daemon 由 `settings.concurrency` 注入）。
    pub max_concurrent_requests: usize,
    /// 预发送阶段上游 TCP 建连瞬断/超时的重试次数（`0` 表示不重试；绝不重试已发送请求的响应错误）。
    pub upstream_connect_retries: u32,
}

impl Default for Limits {
    fn default() -> Self {
        // 大文件流式上传上限（2 GiB）；需改写检查的 JSON 另受 UploadConfig 控制。
        Self {
            max_request_body_bytes: 2 * 1024 * 1024 * 1024,
            max_concurrent_requests: 0,
            upstream_connect_retries: 0,
        }
    }
}

/// 大文件上传与溢写缓冲配置。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UploadConfig {
    /// 需检查/改写 model 的请求体内存阈值（默认 8 MiB；超过则溢写临时文件）。
    pub in_memory_inspect_bytes: usize,
    /// 允许检查/改写 model 的请求体最大字节数（默认 128 MiB；超过则降级流式直通）。
    pub max_inspect_body_bytes: u64,
    /// 溢写临时文件目录（None 时落 `std::env::temp_dir()`）。
    pub spool_dir: Option<std::path::PathBuf>,
    /// 大文件传输的无进展空闲超时（默认 60s）。
    pub body_idle_timeout: Duration,
}

impl Default for UploadConfig {
    fn default() -> Self {
        Self {
            in_memory_inspect_bytes: 8 * 1024 * 1024,
            max_inspect_body_bytes: 128 * 1024 * 1024,
            spool_dir: None,
            body_idle_timeout: Duration::from_secs(60),
        }
    }
}

/// 正文捕获默认截断上限（每侧；超过即截断并带标记，转发不受影响）。
pub const DEFAULT_BODY_CAPTURE_BYTES: usize = 64 * 1024;

/// 开发模式正文捕获上限（每侧）：等于请求体上限 [`Limits::default`]——网关
/// 接受并整段缓冲的请求体全量保留；响应侧同值，只作内存护栏。
pub const DEV_BODY_CAPTURE_BYTES: usize = 64 * 1024 * 1024;

/// 请求/响应正文捕获（settings `storeBodies`；2026-11-23 起默认开启，
/// 用户决策移除「正文永不落盘」契约）。
///
/// 边界：只捕获 LLM 对话正文；头部/query 里的凭据值不进正文通道
/// （开发模式下由 [`crate::redact`] 掩码）。
#[derive(Debug, Clone)]
pub struct BodyCapture {
    pub enabled: bool,
    pub max_bytes: usize,
}

impl BodyCapture {
    /// 由 settings 派生：`devMode` 恒蕴含捕获且不截断（护栏
    /// [`DEV_BODY_CAPTURE_BYTES`]）；否则跟随 `storeBodies`（64KiB/侧）。
    #[must_use]
    pub fn from_settings(store_bodies: bool, dev_mode: bool) -> Self {
        if dev_mode {
            Self {
                enabled: true,
                max_bytes: DEV_BODY_CAPTURE_BYTES,
            }
        } else {
            Self {
                enabled: store_bodies,
                max_bytes: DEFAULT_BODY_CAPTURE_BYTES,
            }
        }
    }
}

impl Default for BodyCapture {
    fn default() -> Self {
        Self {
            enabled: true,
            max_bytes: DEFAULT_BODY_CAPTURE_BYTES,
        }
    }
}

/// 开发模式（settings `devMode`）：记录保留所有字段——正文不截断、
/// 请求/上游请求/响应头与 query 入记录、FlowRecord→RequestLog 不丢元数据。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DevMode {
    pub enabled: bool,
    /// 头部/query 中凭据值掩码（settings `redact`，默认 true；false = 原样
    /// 保留——记录只在 daemon 内存 ring，不落盘）。
    pub redact_credentials: bool,
}

impl Default for DevMode {
    fn default() -> Self {
        Self {
            enabled: false,
            redact_credentials: true,
        }
    }
}

/// 网关配置（Frontend + 内部 MITM 共享一份）。
#[derive(Debug, Clone)]
pub struct GatewayConfig {
    /// Frontend 监听端口（daemon 传 `PortsConfig.frontend`；0 仅供测试用
    /// 临时端口，validate 会跳过 0 参与的冲突比较）。
    pub frontend_port: u16,
    /// 内部 MITM 监听端口（`PortsConfig.mitm`；UI 只读）。
    pub mitm_port: u16,
    /// 其他 QioQio 服务端口（gateway/control/socks），用于防代理环与
    /// upstream 冲突检查（archive `--reserved-ports` 语义）。
    pub reserved_ports: Vec<u16>,
    /// 显式上游（Direct / Http）。
    pub upstream: UpstreamRoute,
    /// 内部 MITM token（必填；空 = 校验失败，fail-closed）。
    pub internal_token: String,
    /// Console Launch 会话凭据（Some 时 Proxy-Authorization 错误 → 407）。
    pub session_secret: Option<String>,
    /// 策略评估的接入方式。
    pub ingress_mode: IngressMode,
    /// 请求体上限。
    pub limits: Limits,
    /// 大文件上传与溢写缓冲配置。
    pub upload: UploadConfig,
    /// 超时窗口。
    pub timeouts: Timeouts,
    /// 正文捕获（settings `storeBodies`；默认开，64KiB/侧截断）。
    pub body_capture: BodyCapture,
    /// 开发模式（settings `devMode`；默认关）。
    pub dev_mode: DevMode,
}

impl GatewayConfig {
    /// 本地受保护端口：frontend + mitm + reserved（防代理环判定用）。
    pub fn local_service_ports(&self) -> Vec<u16> {
        let mut ports = vec![self.frontend_port, self.mitm_port];
        ports.extend(self.reserved_ports.iter().copied());
        ports
    }

    /// 交叉校验。0 端口（测试临时端口）跳过冲突比较。
    ///
    /// # Errors
    /// 返回全部 [`PortViolation`]（daemon 以 409 冲突详情返回）。
    pub fn validate(&self) -> Result<(), Vec<PortViolation>> {
        let mut violations = Vec::new();

        if self.internal_token.is_empty() {
            violations.push(PortViolation {
                code: "internal_token_missing".to_string(),
                message: "internal MITM token must be configured (fail-closed)".to_string(),
            });
        }

        if self.frontend_port != 0 && self.mitm_port != 0 && self.frontend_port == self.mitm_port {
            violations.push(PortViolation {
                code: "port_conflict".to_string(),
                message: format!("frontend and mitm both use port {}", self.frontend_port),
            });
        }

        if let UpstreamRoute::Http { port, .. } | UpstreamRoute::Socks5 { port, .. } =
            &self.upstream
        {
            // 防代理环：upstream 端口不得等于任何 QioQio 服务端口
            // （archive frontend.py `_validate_ports` 语义，与 host 无关）。
            if *port != 0 {
                for service_port in self.local_service_ports() {
                    if *port == service_port && service_port != 0 {
                        violations.push(PortViolation {
                            code: "upstream_conflict".to_string(),
                            message: format!(
                                "upstream port {port} equals a QioQio service port (proxy loop)"
                            ),
                        });
                    }
                }
            }
        }

        if violations.is_empty() {
            Ok(())
        } else {
            Err(violations)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base_config() -> GatewayConfig {
        GatewayConfig {
            frontend_port: 18080,
            mitm_port: 18081,
            reserved_ports: vec![8787, 18082, 18083],
            upstream: UpstreamRoute::Direct,
            internal_token: "t".to_string(),
            session_secret: None,
            ingress_mode: IngressMode::SystemProxy,
            limits: Limits::default(),
            upload: UploadConfig::default(),
            timeouts: Timeouts::default(),
            body_capture: BodyCapture::default(),
            dev_mode: DevMode::default(),
        }
    }

    #[test]
    fn valid_config_passes() {
        assert!(base_config().validate().is_ok());
    }

    #[test]
    fn rejects_empty_token() {
        let mut cfg = base_config();
        cfg.internal_token = String::new();
        let violations = cfg.validate().unwrap_err();
        assert!(
            violations
                .iter()
                .any(|v| v.code == "internal_token_missing")
        );
    }

    #[test]
    fn rejects_listen_equals_mitm() {
        let mut cfg = base_config();
        cfg.mitm_port = cfg.frontend_port;
        let violations = cfg.validate().unwrap_err();
        assert!(violations.iter().any(|v| v.code == "port_conflict"));
    }

    #[test]
    fn rejects_upstream_hitting_service_ports() {
        for port in [18080, 18081, 8787, 18082, 18083] {
            let mut cfg = base_config();
            cfg.upstream = UpstreamRoute::Http {
                host: "127.0.0.1".to_string(),
                port,
            };
            let violations = cfg.validate().unwrap_err();
            assert!(
                violations.iter().any(|v| v.code == "upstream_conflict"),
                "upstream port {port} must conflict"
            );
        }
    }

    #[test]
    fn allows_upstream_on_user_port() {
        let mut cfg = base_config();
        cfg.upstream = UpstreamRoute::Http {
            host: "127.0.0.1".to_string(),
            port: 7890,
        };
        assert!(cfg.validate().is_ok());
    }

    #[test]
    fn ephemeral_zero_ports_skip_conflict_checks() {
        let mut cfg = base_config();
        cfg.frontend_port = 0;
        cfg.mitm_port = 0;
        cfg.reserved_ports = vec![];
        assert!(cfg.validate().is_ok(), "port 0 = ephemeral test listener");
    }

    #[test]
    fn body_capture_follows_settings() {
        // 默认：storeBodies 开 → 64KiB/侧。
        let on = BodyCapture::from_settings(true, false);
        assert!(on.enabled);
        assert_eq!(on.max_bytes, DEFAULT_BODY_CAPTURE_BYTES);
        // storeBodies 关 → 纯元数据。
        assert!(!BodyCapture::from_settings(false, false).enabled);
        // devMode 恒蕴含捕获且不截断（护栏上限），与 storeBodies 取值无关。
        for store in [true, false] {
            let dev = BodyCapture::from_settings(store, true);
            assert!(dev.enabled, "devMode implies capture (storeBodies={store})");
            assert_eq!(dev.max_bytes, DEV_BODY_CAPTURE_BYTES);
            assert_eq!(
                DEV_BODY_CAPTURE_BYTES,
                64 * 1024 * 1024,
                "开发模式正文内存护栏固定 64 MiB"
            );
        }
    }
}
