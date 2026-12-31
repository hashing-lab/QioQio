//! `upstream=auto` 的只读系统代理解析（t-upstream-scutil）。
//!
//! 职责边界（任务书硬性要求）：
//! - **纯解析**：[`parse_scutil_proxy_output`] 只吃注入的字符串，提取
//!   `HTTPSEnable`/`HTTPSProxy`/`HTTPSPort`；`ProxyAutoConfigEnable=1`（PAC
//!   无法静态求值）或 `HTTPSEnable≠1`（含键缺失/空输出）→ 拒绝；host 仅接受
//!   裸 IP/hostname、port 1..=65535。成功产出
//!   [`qioqio_contract::UpstreamSpec::Explicit`]（形状与
//!   `qioqio_contract::ports::parse_upstream_str` 的 host/port 语义一致），
//!   由 supervisor 走既有 `UpstreamRoute::from_resolved`。
//! - **失败安全回退**：拒绝/执行异常一律由 supervisor 记
//!   `upstream_auto_resolved_direct` 警告 + 诊断后回退 [`Direct`](qioqio_contract::UpstreamSpec::Direct)
//!   ——绝不静默改写系统设置。
//! - **可注入执行点**：[`ScutilProxyReader`] 是唯一的 scutil 执行抽象。
//!   生产路径用 [`RealScutilProxyReader`] spawn 只读 `scutil --proxy`
//!   （参数数组无 shell、无 stdin、5s 超时、`LC_ALL=C`，与 platform
//!   `StdRunner` 写路径同一套子进程纪律）；**测试一律注入桩**（daemon
//!   测试绝不执行真实 scutil——`tests/support/mod.rs` 缺省 `scutil_proxy:
//!   None` + ephemeral 测试路径直接短路为 [`NoScutilReader`]）。
//! - **metadata-only 日志**：[`AutoUpstreamReject::reason`] 只含键名/端口/
//!   截断后的 host 值（沿用 `UpstreamRoute::display` 的 `host:port` 无凭据
//!   语义），绝不携带 scutil 原始输出全文。

use std::collections::HashMap;
use std::path::PathBuf;
use std::time::Duration;

use qioqio_contract::UpstreamSpec;
use qioqio_platform::scproxy::{CliRunner, StdRunner};

/// macOS `scutil` 固定路径（系统自带；只读 `--proxy` 子命令）。
pub const SCUTIL_PATH: &str = "/usr/sbin/scutil";
/// scutil 只读读取超时（启动路径一次性调用；远小于 platform 写路径 20s）。
pub const SCUTIL_TIMEOUT_SECS: u64 = 5;

/// scutil 只读执行抽象（生产 spawn `scutil --proxy`；测试注入固定输出/错误）。
///
/// 错误即结构化的 [`AutoUpstreamReject`]（metadata-only by construction：
/// 原始 scutil 输出/凭据内容进不了错误面）。
pub trait ScutilProxyReader: Send + Sync {
    /// 返回 `scutil --proxy` 的 stdout。
    ///
    /// # Errors
    /// spawn/超时/非零退出时返回 `AutoUpstreamReject::ScutilFailed`
    /// （metadata-only 摘要，无凭据内容）。
    fn proxy_output(&self) -> Result<String, AutoUpstreamReject>;

    /// 将只读系统代理快照解析为 [`UpstreamSpec`]。
    /// 默认路径读取 `scutil --proxy` 并交给 [`parse_scutil_proxy_output`]；
    /// 非 macOS 生产路径可覆写以读取环境变量而不调用不存在的 `scutil`。
    ///
    /// # Errors
    /// 读取或解析失败时返回 [`AutoUpstreamReject`]。
    fn resolve_spec(&self) -> Result<UpstreamSpec, AutoUpstreamReject> {
        self.proxy_output()
            .and_then(|output| parse_scutil_proxy_output(&output))
    }
}

/// 非 macOS 生产只读 reader：按序读取 `HTTPS_PROXY`/`https_proxy`/`HTTP_PROXY`/`http_proxy`，
/// 未配置时直接返回 [`UpstreamSpec::Direct`]，避免在 Linux/Windows 上调用不存在的 `/usr/sbin/scutil`。
pub struct EnvProxyReader;

impl EnvProxyReader {
    fn read_env_proxy() -> Option<String> {
        for key in ["HTTPS_PROXY", "https_proxy", "HTTP_PROXY", "http_proxy"] {
            if let Ok(val) = std::env::var(key) {
                let trimmed = val.trim();
                if !trimmed.is_empty() {
                    return Some(trimmed.to_string());
                }
            }
        }
        None
    }
}

impl ScutilProxyReader for EnvProxyReader {
    fn proxy_output(&self) -> Result<String, AutoUpstreamReject> {
        Err(AutoUpstreamReject::Disabled)
    }

    fn resolve_spec(&self) -> Result<UpstreamSpec, AutoUpstreamReject> {
        match Self::read_env_proxy() {
            Some(raw) => parse_env_proxy_value(&raw),
            None => Ok(UpstreamSpec::Direct),
        }
    }
}

/// 构造当前平台生产环境的 `upstream=auto` 只读解析器：
/// macOS 使用只读 `scutil --proxy`，其他平台读取标准代理环境变量并在未配置时返回 `Direct`。
#[must_use]
pub fn platform_auto_upstream_reader() -> std::sync::Arc<dyn ScutilProxyReader> {
    #[cfg(target_os = "macos")]
    {
        std::sync::Arc::new(RealScutilProxyReader::new())
    }
    #[cfg(not(target_os = "macos"))]
    {
        std::sync::Arc::new(EnvProxyReader)
    }
}

/// 解析 Linux/跨平台代理环境变量（`http://host:port`、`https://host:port` 或 `host:port`）。
/// 拒绝内嵌凭据（`user:pass@`）、路径、非法主机或越界端口，保持与 scutil 同等安全边界。
///
/// # Errors
/// 代理值格式非法时返回 [`AutoUpstreamReject::Malformed`]。
pub fn parse_env_proxy_value(raw: &str) -> Result<UpstreamSpec, AutoUpstreamReject> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(UpstreamSpec::Direct);
    }
    let rest = if let Some(after) = trimmed.strip_prefix("http://") {
        after
    } else if let Some(after) = trimmed.strip_prefix("https://") {
        after
    } else if trimmed.contains("://") {
        return Err(AutoUpstreamReject::Malformed(
            "unsupported proxy scheme in environment variable".to_string(),
        ));
    } else {
        trimmed
    };
    let authority = rest.trim_end_matches('/');
    if authority.contains('@') {
        return Err(AutoUpstreamReject::Malformed(
            "proxy environment variable contains embedded credentials".to_string(),
        ));
    }
    if authority.contains('/') || authority.contains('?') || authority.contains('#') {
        return Err(AutoUpstreamReject::Malformed(
            "proxy environment variable contains path/query".to_string(),
        ));
    }
    let (host, raw_port) = if let Some(after_open) = authority.strip_prefix('[') {
        let Some((ipv6, tail)) = after_open.split_once(']') else {
            return Err(AutoUpstreamReject::Malformed(
                "unclosed IPv6 bracket in proxy environment variable".to_string(),
            ));
        };
        let Some(port_str) = tail.strip_prefix(':') else {
            return Err(AutoUpstreamReject::Malformed(
                "proxy environment variable missing port".to_string(),
            ));
        };
        (ipv6, port_str)
    } else {
        let Some((h, p)) = authority.rsplit_once(':') else {
            return Err(AutoUpstreamReject::Malformed(
                "proxy environment variable missing port".to_string(),
            ));
        };
        (h, p)
    };
    if !is_bare_host(host) {
        return Err(AutoUpstreamReject::Malformed(format!(
            "proxy env host is not a bare IP/hostname: {}",
            truncate_for_log(host)
        )));
    }
    let port: i64 = raw_port.parse().map_err(|_| {
        AutoUpstreamReject::Malformed(format!(
            "proxy env port is not an integer: {}",
            truncate_for_log(raw_port)
        ))
    })?;
    if !(1..=i64::from(u16::MAX)).contains(&port) {
        return Err(AutoUpstreamReject::Malformed(format!(
            "proxy env port out of range 1-65535: {}",
            truncate_for_log(raw_port)
        )));
    }
    let port = u16::try_from(port).expect("range-checked above");
    Ok(UpstreamSpec::Explicit {
        host: host.to_string(),
        port,
    })
}

/// 测试路径占位（ephemeral 且未注入 reader）：绝不 spawn 真实 scutil，
/// 解析如实回退 direct（`AutoUpstreamReject::Unavailable`）。
pub struct NoScutilReader;

impl ScutilProxyReader for NoScutilReader {
    fn proxy_output(&self) -> Result<String, AutoUpstreamReject> {
        Err(AutoUpstreamReject::Unavailable)
    }
}

/// 生产只读 reader：spawn `scutil --proxy`。
///
/// 只读保证：argv 恒为 `[scutil, --proxy]`（无任何写子命令），无 stdin、
/// 参数数组无 shell；超时杀进程（platform `StdRunner` 纪律）。
pub struct RealScutilProxyReader {
    runner: Box<dyn CliRunner>,
    scutil: PathBuf,
}

impl Default for RealScutilProxyReader {
    fn default() -> Self {
        Self::new()
    }
}

impl RealScutilProxyReader {
    /// 生产构造（真实 [`StdRunner`] + 固定 [`SCUTIL_PATH`]）。
    #[must_use]
    pub fn new() -> Self {
        Self {
            runner: Box::new(StdRunner),
            scutil: PathBuf::from(SCUTIL_PATH),
        }
    }

    /// 注入 runner（仅 `#[cfg(test)]`：单测断言 argv 只读形状，
    /// 绝不 spawn 真实 scutil）。
    #[cfg(test)]
    #[must_use]
    fn with_runner(runner: Box<dyn CliRunner>) -> Self {
        Self {
            runner,
            scutil: PathBuf::from(SCUTIL_PATH),
        }
    }
}

impl ScutilProxyReader for RealScutilProxyReader {
    fn proxy_output(&self) -> Result<String, AutoUpstreamReject> {
        let argv = vec![self.scutil.display().to_string(), "--proxy".to_string()];
        let output = self
            .runner
            .run(&argv, None, Duration::from_secs(SCUTIL_TIMEOUT_SECS))
            .map_err(|err| AutoUpstreamReject::ScutilFailed(err.to_string()))?;
        Ok(output.stdout)
    }
}

/// `auto` 解析失败原因（metadata-only：进 `upstream_auto_resolved_direct`
/// 日志字段与诊断 detail；无凭据、无 scutil 原始输出全文）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AutoUpstreamReject {
    /// 只读读取未执行（ephemeral 测试路径且未注入 reader）。
    Unavailable,
    /// scutil spawn/超时/非零退出（附 metadata-only 摘要）。
    ScutilFailed(String),
    /// PAC 启用（`ProxyAutoConfigEnable=1`，无法静态求值 → 绝不猜测）。
    Pac,
    /// HTTPS 代理未启用（`HTTPSEnable≠1`，含键缺失/空输出）。
    Disabled,
    /// 输出形状/取值非法（键缺失、host 非裸 IP/hostname、端口越界/非数字）。
    Malformed(String),
    /// 解析出的端口撞 QioQio 服务端口（防代理环；绝不把指着自己的系统代理
    /// 当 upstream——接管恢复窗口内系统代理指向 frontend 是真实场景）。
    SelfLoop(u16),
}

impl AutoUpstreamReject {
    /// 日志/诊断用的 metadata-only 原因串。
    #[must_use]
    pub fn reason(&self) -> String {
        match self {
            Self::Unavailable => {
                "scutil read skipped (ephemeral test path, no reader injected)".to_string()
            }
            Self::ScutilFailed(detail) => format!("scutil --proxy failed: {detail}"),
            Self::Pac => {
                "PAC enabled (ProxyAutoConfigEnable=1); static resolution refused".to_string()
            }
            Self::Disabled => "HTTPS proxy disabled or absent (HTTPSEnable != 1)".to_string(),
            Self::Malformed(why) => format!("malformed scutil --proxy output: {why}"),
            Self::SelfLoop(port) => format!(
                "resolved upstream port {port} collides with a QioQio service port (proxy loop guard)"
            ),
        }
    }
}

/// 解析 `scutil --proxy` 输出（纯函数，字符串注入）。
///
/// 形状（macOS 实测）：`<dictionary> {` 开头、每行 `  Key : value`、`}` 结尾；
/// `ExceptionsList` 等嵌套字典展开为多行（其行键与本解析无关）。
///
/// # Errors
/// [`AutoUpstreamReject`]：PAC / 未启用 / 键值形状非法（含端口越界）。
pub fn parse_scutil_proxy_output(output: &str) -> Result<UpstreamSpec, AutoUpstreamReject> {
    // 行级 `Key : value` 抽取（同键重复以后者为准；无冒号的骨架行跳过）。
    let mut values: HashMap<&str, &str> = HashMap::new();
    for line in output.lines() {
        if let Some((key, value)) = line.split_once(':') {
            values.insert(key.trim(), value.trim());
        }
    }

    // PAC：值由脚本运行时决定，静态解析只会猜错 → 如实拒绝。
    if flag_of(values.get("ProxyAutoConfigEnable").copied()) {
        return Err(AutoUpstreamReject::Pac);
    }

    // HTTPS 代理未启用（`HTTPSEnable≠1`，键缺失/空输出同义）。
    if !flag_of(values.get("HTTPSEnable").copied()) {
        return Err(AutoUpstreamReject::Disabled);
    }

    // host：裸 IP/hostname（含 IPv6 冒号形态）；带 scheme/空白/路径一律拒绝。
    let host = values
        .get("HTTPSProxy")
        .copied()
        .filter(|host| !host.is_empty())
        .ok_or_else(|| AutoUpstreamReject::Malformed("HTTPSProxy missing or empty".to_string()))?;
    if !is_bare_host(host) {
        return Err(AutoUpstreamReject::Malformed(format!(
            "HTTPSProxy is not a bare IP/hostname: {}",
            truncate_for_log(host)
        )));
    }

    // port：1..=65535（与 parse_upstream_str 同域）。
    let raw_port = values
        .get("HTTPSPort")
        .copied()
        .ok_or_else(|| AutoUpstreamReject::Malformed("HTTPSPort missing".to_string()))?;
    let port: i64 = raw_port.parse().map_err(|_| {
        AutoUpstreamReject::Malformed(format!(
            "HTTPSPort is not an integer: {}",
            truncate_for_log(raw_port)
        ))
    })?;
    if !(1..=u16::MAX as i64).contains(&port) {
        return Err(AutoUpstreamReject::Malformed(format!(
            "HTTPSPort out of range 1-65535: {}",
            truncate_for_log(raw_port)
        )));
    }
    let port = u16::try_from(port).expect("range-checked above");

    Ok(UpstreamSpec::Explicit {
        host: host.to_string(),
        port,
    })
}

/// 读取 + 解析一步走（supervisor `auto` 分支入口）。
///
/// # Errors
/// [`AutoUpstreamReject`]（读取失败原样透传；解析失败原样透传）。
pub fn resolve_auto_upstream(
    reader: &dyn ScutilProxyReader,
) -> Result<UpstreamSpec, AutoUpstreamReject> {
    reader.resolve_spec()
}

/// 布尔键语义：整值 `1` 为真（scutil 输出是裸数字；其余一律假）。
fn flag_of(raw: Option<&str>) -> bool {
    raw.and_then(|value| value.parse::<i64>().ok()) == Some(1)
}

/// 裸 IP/hostname 白名单字符集（ASCII 字母数字 + `. - _ : %`）：
/// 拒绝 scheme（`/`）、空白、引号等一切杂质；IPv6 冒号与 zone `%` 放行。
fn is_bare_host(host: &str) -> bool {
    !host.is_empty()
        && host.len() <= 253
        && host
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | ':' | '%'))
}

/// 日志安全截断（metadata-only；防超长值进日志）。
fn truncate_for_log(raw: &str) -> String {
    raw.chars().take(64).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use qioqio_gateway::config::UpstreamRoute;
    use qioqio_platform::scproxy::RunOutput;

    /// 形如 `scutil --proxy` 的固定输出（含嵌套 ExceptionsList 噪声键）。
    fn scutil_output(host: &str, port: &str, https_enable: &str, pac: &str) -> String {
        format!(
            "<dictionary> {{\n  ExceptionsList : {{\n    0 : *.local\n    1 : 169.254/16\n  }}\n  HTTPSEnable : {https_enable}\n  HTTPSPort : {port}\n  HTTPSProxy : {host}\n  SOCKSEnable : 0\n  ProxyAutoConfigEnable : {pac}\n  ProxyAutoDiscoveryEnable : 0\n}}\n"
        )
    }

    /// 注入桩：固定输出/错误（绝不 spawn 真实 scutil）。
    struct StubReader(Result<String, AutoUpstreamReject>);

    impl ScutilProxyReader for StubReader {
        fn proxy_output(&self) -> Result<String, AutoUpstreamReject> {
            self.0.clone()
        }
    }

    // -- 纯解析：成功路径 ------------------------------------------------------

    #[test]
    fn parses_https_proxy_to_explicit_and_maps_to_http_route() {
        // 验收①：HTTPSEnable=1、HTTPSProxy=127.0.0.1、HTTPSPort=7890
        // → Explicit{host:"127.0.0.1", port:7890}，经 from_resolved → Http。
        let spec = parse_scutil_proxy_output(&scutil_output("127.0.0.1", "7890", "1", "0"))
            .expect("fixed output must resolve");
        assert_eq!(
            spec,
            UpstreamSpec::Explicit {
                host: "127.0.0.1".to_string(),
                port: 7890,
            }
        );
        let route = UpstreamRoute::from_resolved(&spec).expect("explicit must map");
        assert_eq!(
            route,
            UpstreamRoute::Http {
                host: "127.0.0.1".to_string(),
                port: 7890,
            }
        );
        assert_eq!(route.display(), "http://127.0.0.1:7890");
    }

    #[test]
    fn parses_hostname_and_ipv6_hosts() {
        // 裸 hostname 与 IPv6 冒号形态都属「裸 IP/hostname」。
        let hostname =
            parse_scutil_proxy_output(&scutil_output("proxy.corp.example", "3128", "1", "0"))
                .expect("hostname must resolve");
        assert_eq!(
            hostname,
            UpstreamSpec::Explicit {
                host: "proxy.corp.example".to_string(),
                port: 3128,
            }
        );
        let v6 = parse_scutil_proxy_output(&scutil_output("::1", "7890", "1", "0"))
            .expect("ipv6 loopback must resolve");
        assert_eq!(
            v6,
            UpstreamSpec::Explicit {
                host: "::1".to_string(),
                port: 7890,
            }
        );
    }

    // -- 纯解析：失败安全回退（验收②的 parse 半边） ----------------------------

    #[test]
    fn empty_output_falls_back_disabled() {
        assert_eq!(
            parse_scutil_proxy_output(""),
            Err(AutoUpstreamReject::Disabled),
            "empty output = HTTPSEnable absent != 1"
        );
    }

    #[test]
    fn https_disabled_falls_back() {
        assert_eq!(
            parse_scutil_proxy_output(&scutil_output("127.0.0.1", "7890", "0", "0")),
            Err(AutoUpstreamReject::Disabled),
        );
    }

    #[test]
    fn pac_enabled_refused_even_with_https_on() {
        assert_eq!(
            parse_scutil_proxy_output(&scutil_output("127.0.0.1", "7890", "1", "1")),
            Err(AutoUpstreamReject::Pac),
            "PAC must be refused: value is script-decided"
        );
    }

    #[test]
    fn malformed_shapes_fall_back() {
        // host 键缺失（空输出只有 PAC 键）。
        assert_eq!(
            parse_scutil_proxy_output("HTTPSEnable : 1\n"),
            Err(AutoUpstreamReject::Malformed(
                "HTTPSProxy missing or empty".to_string()
            )),
        );
        // host 为空值。
        assert_eq!(
            parse_scutil_proxy_output("HTTPSEnable : 1\nHTTPSProxy : \nHTTPSPort : 7890\n"),
            Err(AutoUpstreamReject::Malformed(
                "HTTPSProxy missing or empty".to_string()
            )),
        );
        // port 键缺失 / 非数字 / 越界（0 与 70000）。
        assert_eq!(
            parse_scutil_proxy_output("HTTPSEnable : 1\nHTTPSProxy : 127.0.0.1\n"),
            Err(AutoUpstreamReject::Malformed(
                "HTTPSPort missing".to_string()
            )),
        );
        let port_is_integer =
            parse_scutil_proxy_output(&scutil_output("127.0.0.1", "abc", "1", "0"));
        assert!(
            matches!(&port_is_integer, Err(AutoUpstreamReject::Malformed(why)) if why.contains("not an integer")),
            "non-integer port must be rejected: {port_is_integer:?}"
        );
        for bad_port in ["0", "70000"] {
            let out_of_range =
                parse_scutil_proxy_output(&scutil_output("127.0.0.1", bad_port, "1", "0"));
            assert!(
                matches!(&out_of_range, Err(AutoUpstreamReject::Malformed(why)) if why.contains("out of range")),
                "port {bad_port} must be rejected: {out_of_range:?}"
            );
        }
        // host 带 scheme / 空白 / 路径 → 不是裸 IP/hostname。
        for bad_host in ["http://1.2.3.4", "1.2.3.4/x", "a b", "\"proxy\""] {
            let bad = parse_scutil_proxy_output(&scutil_output(bad_host, "7890", "1", "0"));
            assert!(
                matches!(&bad, Err(AutoUpstreamReject::Malformed(why)) if why.contains("not a bare IP/hostname")),
                "host {bad_host:?} must be rejected: {bad:?}"
            );
        }
    }

    // -- 读取 + 解析（注入桩） --------------------------------------------------

    #[test]
    fn resolve_uses_injected_reader_output() {
        let reader = StubReader(Ok(scutil_output("127.0.0.1", "7890", "1", "0")));
        assert_eq!(
            resolve_auto_upstream(&reader),
            Ok(UpstreamSpec::Explicit {
                host: "127.0.0.1".to_string(),
                port: 7890,
            })
        );
    }

    #[test]
    fn resolve_maps_spawn_failure_to_scutil_failed() {
        let reader = StubReader(Err(AutoUpstreamReject::ScutilFailed(
            "exit 2: <stderr summary>".to_string(),
        )));
        assert_eq!(
            resolve_auto_upstream(&reader),
            Err(AutoUpstreamReject::ScutilFailed(
                "exit 2: <stderr summary>".to_string()
            ))
        );
    }

    #[test]
    fn no_scutil_reader_is_unavailable() {
        let reader = NoScutilReader;
        assert_eq!(
            resolve_auto_upstream(&reader),
            Err(AutoUpstreamReject::Unavailable),
        );
        assert!(
            reader
                .proxy_output()
                .expect_err("must be unavailable")
                .reason()
                .contains("ephemeral test path"),
            "reason must reveal the skip, not fake data"
        );
    }

    // -- 生产 reader：argv 只读形状（ScriptedRunner，零真实子进程） --------------

    /// 记录 argv 的脚本 runner（同 platform scproxy.rs 测试惯例；calls 句柄
    /// 由测试持有，runner 本体被 Box 进 reader）。
    struct ArgvRecorder {
        calls: std::sync::Arc<std::sync::Mutex<Vec<Vec<String>>>>,
        canned: RunOutput,
    }

    impl CliRunner for ArgvRecorder {
        fn run(
            &self,
            argv: &[String],
            _stdin: Option<&str>,
            timeout: Duration,
        ) -> qioqio_platform::error::Result<RunOutput> {
            assert!(
                timeout <= Duration::from_secs(SCUTIL_TIMEOUT_SECS),
                "startup read must stay within the short timeout: {timeout:?}"
            );
            self.calls
                .lock()
                .expect("recorder lock")
                .push(argv.to_vec());
            Ok(self.canned.clone())
        }
    }

    #[test]
    fn real_reader_spawns_readonly_scutil_proxy_argv() {
        let calls = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let reader = RealScutilProxyReader::with_runner(Box::new(ArgvRecorder {
            calls: std::sync::Arc::clone(&calls),
            canned: RunOutput {
                code: 0,
                stdout: scutil_output("127.0.0.1", "7890", "1", "0"),
                stderr: String::new(),
            },
        }));
        let spec = resolve_auto_upstream(&reader).expect("canned output must resolve");
        assert_eq!(
            spec,
            UpstreamSpec::Explicit {
                host: "127.0.0.1".to_string(),
                port: 7890,
            }
        );
        let recorded = calls.lock().expect("recorder lock").clone();
        assert_eq!(recorded.len(), 1, "exactly one read");
        // 只读形状：argv 恒为 [scutil, --proxy]，无任何写子命令、无 shell。
        assert_eq!(
            recorded[0],
            vec![SCUTIL_PATH.to_string(), "--proxy".to_string()],
        );
    }

    #[test]
    fn parses_env_proxy_values_and_rejects_credentials_or_malformed() {
        assert_eq!(parse_env_proxy_value(""), Ok(UpstreamSpec::Direct));
        assert_eq!(
            parse_env_proxy_value("http://127.0.0.1:7890/"),
            Ok(UpstreamSpec::Explicit {
                host: "127.0.0.1".to_string(),
                port: 7890,
            })
        );
        assert_eq!(
            parse_env_proxy_value("https://proxy.corp.example:3128"),
            Ok(UpstreamSpec::Explicit {
                host: "proxy.corp.example".to_string(),
                port: 3128,
            })
        );
        assert_eq!(
            parse_env_proxy_value("http://[::1]:7890"),
            Ok(UpstreamSpec::Explicit {
                host: "::1".to_string(),
                port: 7890,
            })
        );
        assert!(matches!(
            parse_env_proxy_value("http://user:pass@127.0.0.1:7890"),
            Err(AutoUpstreamReject::Malformed(_))
        ));
        assert!(matches!(
            parse_env_proxy_value("socks5://127.0.0.1:1080"),
            Err(AutoUpstreamReject::Malformed(_))
        ));
        assert!(matches!(
            parse_env_proxy_value("http://127.0.0.1:70000"),
            Err(AutoUpstreamReject::Malformed(_))
        ));
    }
}
