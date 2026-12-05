//! 真实 System Proxy 后端：scproxy helper（只读）+ networksetup（写）。
//!
//! 职责划分（任务书 §3）：Rust 负责事务与状态，Swift 只做 Apple API 边界
//! （`resources/scproxy.swift`，JSON I/O 语义与
//! `archive/python-legacy/tools/scproxy.swift` 一致）。
//!
//! **显式使用**：这个类型只有被显式构造才会触碰真实系统；自动化测试一律
//! 使用 [`crate::fake::FakeSystemProxyBackend`]，绝不调用 networksetup /
//! scutil / scproxy（不写真实系统代理）。测试对本模块的覆盖通过注入
//! [`CliRunner`] 的脚本化 runner 完成（只断言 argv 形状与 JSON 解析）。
//!
//! 写路径语义（Python `CommandRunner` + `SystemProxyManager`）：
//! - 20s 超时、`LC_ALL=C`、参数数组（无 shell）；
//! - 失败抛 [`PlatformError::Command`]，由事务层回滚已写部分；
//! - 调用记录（[`CallEntry`]）只含 argv 与「是否用了 stdin」，绝不记录
//!   stdin 内容——密钥永不进日志。

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::backend::{SystemProxyBackend, TakeoverSpec, VerifyExpectation, VerifyReport};
use crate::error::{PlatformError, Result};
use crate::model::{JsonMap, ProxySnapshot, boolish, int_of, string_of, strip_internal};

/// 内嵌 `scproxy.swift` 源码，生产路径自动同步到 runtime bin 目录并在需要接管时按 SHA-256 按需编译。
pub const SCPROXY_SWIFT_SOURCE: &str = include_str!("../resources/scproxy.swift");

/// 返回内嵌 `scproxy.swift` 的 SHA-256 十六进制摘要（用于增量编译校验）。
#[must_use]
pub fn embedded_source_sha256() -> String {
    let digest = Sha256::digest(SCPROXY_SWIFT_SOURCE.as_bytes());
    let mut hex = String::with_capacity(digest.len() * 2);
    for b in digest {
        hex.push_str(&format!("{b:02x}"));
    }
    hex
}

/// networksetup 默认路径（Python `shutil.which` 回退值一致）。
pub const NETWORKSETUP: &str = "/usr/sbin/networksetup";
/// 子进程超时（Python `timeout=20.0` 语义）。
pub const COMMAND_TIMEOUT_SECS: u64 = 20;

/// 一次 CLI 调用的元数据记录（日志安全：无 stdin 内容）。
#[derive(Debug, Clone, PartialEq)]
pub struct CallEntry {
    pub argv: Vec<String>,
    pub used_stdin: bool,
}

/// CLI 子进程执行抽象（真实 [`StdRunner`] / 测试注入 runner）。
pub trait CliRunner: Send + Sync {
    /// 执行 argv（无 shell）；`stdin` 非空时通过 stdin 传入（密钥永不进 argv）。
    ///
    /// # Errors
    /// 启动失败 / 超时 / 非零退出（错误信息只保留 stderr/stdout 摘要）。
    fn run(&self, argv: &[String], stdin: Option<&str>, timeout: Duration) -> Result<RunOutput>;
}

/// CLI 输出。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RunOutput {
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
}

/// 真实子进程执行器。
///
/// 已知限制：stdout/stderr 用管道读取，输出超过 pipe 缓冲（约 64KB）且进程
/// 不退出时会等到超时才 kill——scproxy/networksetup/security 的输出都远小于
/// 该阈值，满足本 crate 用途；更大输出场景需改用流式读取（当前不需要）。
#[derive(Debug, Default)]
pub struct StdRunner;

impl StdRunner {
    /// 阻塞 wait 的超时轮询（std 无 wait_timeout；50ms 步进，超时即 kill）。
    fn wait_with_timeout(child: &mut std::process::Child, timeout: Duration) -> Result<()> {
        let deadline = Instant::now() + timeout;
        loop {
            match child.try_wait() {
                Ok(Some(status)) => {
                    if !status.success() {
                        // 退出码与输出由 wait_with_output 之后的统一路径处理；
                        // 这里先记录成功退出。
                    }
                    return Ok(());
                }
                Ok(None) => {
                    if Instant::now() >= deadline {
                        let _ = child.kill();
                        let _ = child.wait();
                        return Err(PlatformError::Command {
                            argv0: "timeout".into(),
                            detail: format!("command exceeded {timeout:?}"),
                        });
                    }
                    std::thread::sleep(Duration::from_millis(50));
                }
                Err(err) => return Err(PlatformError::Io(err)),
            }
        }
    }
}

impl CliRunner for StdRunner {
    fn run(&self, argv: &[String], stdin: Option<&str>, timeout: Duration) -> Result<RunOutput> {
        use std::io::Write;
        let argv0 = argv.first().cloned().unwrap_or_default();
        let mut child = Command::new(&argv0)
            .args(argv.iter().skip(1))
            .env("LC_ALL", "C")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .map_err(|err| PlatformError::Command {
                argv0: argv0.clone(),
                detail: err.to_string(),
            })?;
        if let Some(input) = stdin
            && let Some(handle) = child.stdin.as_mut()
        {
            // 写入失败不致命（部分 CLI 不读 stdin）。
            let _ = handle.write_all(input.as_bytes());
            let _ = handle.flush();
        }
        child.stdin.take(); // 关闭写端，避免下游读阻塞
        Self::wait_with_timeout(&mut child, timeout)?;
        let output = child
            .wait_with_output()
            .map_err(|err| PlatformError::Command {
                argv0: argv0.clone(),
                detail: err.to_string(),
            })?;
        let stdout = String::from_utf8_lossy(&output.stdout).to_string();
        let stderr = String::from_utf8_lossy(&output.stderr).to_string();
        let code = output.status.code().unwrap_or(1);
        if code != 0 {
            let detail = if stderr.trim().is_empty() {
                stdout.trim().chars().take(300).collect()
            } else {
                stderr.trim().chars().take(300).collect()
            };
            return Err(PlatformError::Command { argv0, detail });
        }
        Ok(RunOutput {
            code,
            stdout,
            stderr,
        })
    }
}

/// 真实后端（显式构造；默认不做任何事）。
pub struct ScProxySystemProxyBackend {
    /// 已编译的 scproxy helper 路径（只读快照）。
    helper: PathBuf,
    /// networksetup 可执行文件路径。
    networksetup: PathBuf,
    /// CLI runner（真实 [`StdRunner`]；测试注入脚本化 runner）。
    runner: Box<dyn CliRunner>,
    /// 是否由测试注入了自定义 `CliRunner`（测试桩路径不检查宿主磁盘 `helper` 文件存在性）。
    using_custom_runner: bool,
    /// 调用记录（诊断；不含 stdin 内容）。
    call_log: Mutex<Vec<CallEntry>>,
}

impl std::fmt::Debug for ScProxySystemProxyBackend {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ScProxySystemProxyBackend")
            .field("helper", &self.helper)
            .field("networksetup", &self.networksetup)
            .finish_non_exhaustive()
    }
}

impl ScProxySystemProxyBackend {
    /// 显式构造：`helper` 必须已编译好（[`Self::ensure_helper`]）。
    #[must_use]
    pub fn new(helper: PathBuf) -> Self {
        Self {
            helper,
            networksetup: PathBuf::from(NETWORKSETUP),
            runner: Box::new(StdRunner),
            using_custom_runner: false,
            call_log: Mutex::new(Vec::new()),
        }
    }

    /// 生产路径只读解析 `scproxy` helper 位置（优先级：`QIOQIO_SCPROXY_BIN` > 同目录兄弟二进制 > `<bin_dir>/scproxy`）。
    /// 本方法绝不触发 `swiftc` 编译或写入磁盘。
    #[must_use]
    pub fn resolve_helper_path(bin_dir: &Path) -> PathBuf {
        if let Ok(env_bin) = std::env::var("QIOQIO_SCPROXY_BIN") {
            let trimmed = env_bin.trim();
            if !trimmed.is_empty() {
                let candidate = PathBuf::from(trimmed);
                if candidate.is_file() {
                    return candidate;
                }
            }
        }
        if let Ok(exe) = std::env::current_exe()
            && let Some(dir) = exe.parent()
        {
            let sibling = dir.join("scproxy");
            if sibling.is_file() {
                return sibling;
            }
        }
        bin_dir.join("scproxy")
    }

    /// 生产路径只读构造：绑定解析后的 `scproxy` 路径，绝不在只读探测/启动时触发编译。
    #[must_use]
    pub fn resolve_for_production(bin_dir: &Path) -> Self {
        Self::new(Self::resolve_helper_path(bin_dir))
    }

    /// 返回绑定 helper 的路径。
    #[must_use]
    pub fn helper_path(&self) -> &Path {
        &self.helper
    }

    /// 在显式执行接管 / doctor 时按需编译内嵌 `scproxy.swift` 到 `bin_dir/scproxy`（通过 SHA-256 戳跳过重复编译）。
    pub fn ensure_embedded_helper(bin_dir: &Path) -> Result<PathBuf> {
        use std::os::unix::fs::PermissionsExt;

        let resolved = Self::resolve_helper_path(bin_dir);
        if resolved != bin_dir.join("scproxy") && resolved.is_file() {
            return Ok(resolved);
        }

        let expected_sha = embedded_source_sha256();
        let sha_file = bin_dir.join("scproxy.sha256");
        let target = bin_dir.join("scproxy");
        if target.is_file()
            && let Ok(existing_sha) = std::fs::read_to_string(&sha_file)
            && existing_sha.trim() == expected_sha
        {
            return Ok(target);
        }

        std::fs::create_dir_all(bin_dir).map_err(|err| {
            PlatformError::ScProxy(format!(
                "create scproxy bin dir {}: {err}",
                bin_dir.display()
            ))
        })?;
        let _ = std::fs::set_permissions(bin_dir, std::fs::Permissions::from_mode(0o700));

        let src_path = bin_dir.join("scproxy.swift");
        std::fs::write(&src_path, SCPROXY_SWIFT_SOURCE).map_err(|err| {
            PlatformError::ScProxy(format!("write embedded scproxy.swift: {err}"))
        })?;
        let _ = std::fs::set_permissions(&src_path, std::fs::Permissions::from_mode(0o600));

        let tmp_out = bin_dir.join(format!("scproxy.tmp.{}", std::process::id()));
        Self::ensure_helper(&src_path, &tmp_out)?;
        std::fs::set_permissions(&tmp_out, std::fs::Permissions::from_mode(0o700))
            .map_err(|err| PlatformError::ScProxy(format!("chmod scproxy helper: {err}")))?;
        std::fs::rename(&tmp_out, &target).map_err(|err| {
            let _ = std::fs::remove_file(&tmp_out);
            PlatformError::ScProxy(format!("rename scproxy helper: {err}"))
        })?;
        std::fs::write(&sha_file, format!("{expected_sha}\n"))
            .map_err(|err| PlatformError::ScProxy(format!("write scproxy sha256 stamp: {err}")))?;
        let _ = std::fs::set_permissions(&sha_file, std::fs::Permissions::from_mode(0o600));
        Ok(target)
    }

    /// 替换 runner（诊断 / 审计 / 测试）。
    #[must_use]
    pub fn with_runner(mut self, runner: Box<dyn CliRunner>) -> Self {
        self.runner = runner;
        self.using_custom_runner = true;
        self
    }

    /// 替换 networksetup 路径（PATH 解析后的显式路径）。
    #[must_use]
    pub fn with_networksetup(mut self, path: PathBuf) -> Self {
        self.networksetup = path;
        self
    }

    /// 调用记录快照（诊断用；不含 stdin 内容）。
    #[must_use]
    pub fn call_log(&self) -> Vec<CallEntry> {
        self.call_log.lock().expect("scproxy call log lock").clone()
    }

    /// 编译 scproxy helper（**只允许 daemon 安装/doctor 显式调用**；
    /// 读端点绝不触发编译）。产物 0700/0600 放 runtime 目录由调用方保证。
    ///
    /// # Errors
    /// swiftc 失败时返回 [`PlatformError::Command`]。
    pub fn ensure_helper(source: &Path, output: &Path) -> Result<()> {
        let argv = vec![
            "swiftc".to_string(),
            "-O".to_string(),
            source.display().to_string(),
            "-o".to_string(),
            output.display().to_string(),
            "-framework".to_string(),
            "SystemConfiguration".to_string(),
            "-framework".to_string(),
            "Foundation".to_string(),
        ];
        StdRunner.run(&argv, None, Duration::from_secs(120))?;
        Ok(())
    }

    fn exec(&self, parts: &[&str], stdin: Option<&str>) -> Result<RunOutput> {
        let mut argv = vec![self.networksetup.display().to_string()];
        argv.extend(parts.iter().map(|part| (*part).to_string()));
        let output = self
            .runner
            .run(&argv, stdin, Duration::from_secs(COMMAND_TIMEOUT_SECS))?;
        self.call_log
            .lock()
            .expect("scproxy call log lock")
            .push(CallEntry {
                argv,
                used_stdin: stdin.is_some(),
            });
        Ok(output)
    }

    fn helper_command(&self, command: &str) -> Result<Value> {
        if !self.using_custom_runner && !self.helper.is_file() {
            return Err(PlatformError::ScProxy(format!(
                "helper_not_built: scproxy helper not found at {}",
                self.helper.display()
            )));
        }
        let argv = vec![self.helper.display().to_string(), command.to_string()];
        let output = self
            .runner
            .run(&argv, None, Duration::from_secs(COMMAND_TIMEOUT_SECS))?;
        self.call_log
            .lock()
            .expect("scproxy call log lock")
            .push(CallEntry {
                argv,
                used_stdin: false,
            });
        serde_json::from_str(output.stdout.trim())
            .map_err(|err| PlatformError::ScProxy(format!("invalid JSON from scproxy: {err}")))
    }

    fn set_proxy(&self, verb: &str, service: &str, host: &str, port: u16) -> Result<()> {
        self.exec(&[verb, service, host, &port.to_string()], None)?;
        Ok(())
    }

    fn set_state(&self, verb: &str, service: &str, on: bool) -> Result<()> {
        self.exec(&[verb, service, if on { "on" } else { "off" }], None)?;
        Ok(())
    }

    fn restore_scheme(
        &self,
        proxy_verb: &str,
        state_verb: &str,
        prefix: &str,
        service: &str,
        config: &JsonMap,
    ) -> Result<()> {
        let host = string_of(config.get(&format!("{prefix}Proxy")));
        let port = int_of(config.get(&format!("{prefix}Port")), 0);
        let enable_key = format!("{prefix}Enable");
        if !host.is_empty() && port > 0 {
            self.set_proxy(proxy_verb, service, &host, u16::try_from(port).unwrap_or(0))?;
            self.set_state(
                state_verb,
                service,
                boolish(config.get(enable_key.as_str())),
            )?;
        } else if config.get(enable_key.as_str()).is_some() {
            // enable 键存在但 host/port 缺席 → 显式关闭该 scheme。
            self.set_state(state_verb, service, false)?;
        }
        Ok(())
    }
    fn verify_once(&self, expected: &VerifyExpectation) -> Result<VerifyReport> {
        // Python verify_active：读 effective dictionary 对拍。
        let active = self.read_active()?;
        let http = boolish(active.get("HTTPEnable"))
            && string_of(active.get("HTTPProxy")) == expected.host
            && int_of(active.get("HTTPPort"), 0) == i64::from(expected.http_port);
        let https = boolish(active.get("HTTPSEnable"))
            && string_of(active.get("HTTPSProxy")) == expected.host
            && int_of(active.get("HTTPSPort"), 0) == i64::from(expected.http_port);
        let socks = expected.socks_port.map(|socks_port| {
            boolish(active.get("SOCKSEnable"))
                && string_of(active.get("SOCKSProxy")) == expected.host
                && int_of(active.get("SOCKSPort"), 0) == i64::from(socks_port)
        });
        let mut ok = http && https;
        if let Some(socks_ok) = socks {
            ok = ok && socks_ok;
        }
        Ok(VerifyReport {
            ok,
            http,
            https,
            socks,
            active,
        })
    }
}

impl SystemProxyBackend for ScProxySystemProxyBackend {
    fn read_snapshot(&self) -> Result<ProxySnapshot> {
        let value = self.helper_command("snapshot")?;
        ProxySnapshot::from_scproxy_json(&value)
    }

    fn read_active(&self) -> Result<JsonMap> {
        let value = self.helper_command("active")?;
        let stripped = strip_internal(&value);
        Ok(stripped
            .get("active")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default())
    }

    fn apply(&self, service: &str, spec: &TakeoverSpec) -> Result<()> {
        // `_set_https` → `_set_http` →（可选）`_set_socks` 顺序；PAC/bypass 不触碰。
        self.set_proxy(
            "-setsecurewebproxy",
            service,
            &spec.listen_host,
            spec.listen_port,
        )?;
        self.set_state("-setsecurewebproxystate", service, true)?;
        self.set_proxy("-setwebproxy", service, &spec.listen_host, spec.listen_port)?;
        self.set_state("-setwebproxystate", service, true)?;
        if let Some(socks) = &spec.socks {
            self.set_proxy("-setsocksfirewallproxy", service, &socks.host, socks.port)?;
            self.set_state("-setsocksfirewallproxystate", service, true)?;
        }
        Ok(())
    }

    fn restore(&self, service: &str, config: &JsonMap) -> Result<()> {
        // 与 fake 相同的「缺席键不触碰」语义（backend trait 契约）。
        self.restore_scheme(
            "-setsecurewebproxy",
            "-setsecurewebproxystate",
            "HTTPS",
            service,
            config,
        )?;
        self.restore_scheme("-setwebproxy", "-setwebproxystate", "HTTP", service, config)?;
        self.restore_scheme(
            "-setsocksfirewallproxy",
            "-setsocksfirewallproxystate",
            "SOCKS",
            service,
            config,
        )?;
        let pac_url = string_of(config.get("ProxyAutoConfigURLString"));
        if !pac_url.is_empty() {
            self.exec(&["-setautoproxyurl", service, &pac_url], None)?;
            self.set_state(
                "-setautoproxystate",
                service,
                boolish(config.get("ProxyAutoConfigEnable")),
            )?;
        } else if config.contains_key("ProxyAutoConfigEnable") {
            self.set_state("-setautoproxystate", service, false)?;
        }
        if config.contains_key("ProxyAutoDiscoveryEnable") {
            self.set_state(
                "-setproxyautodiscovery",
                service,
                boolish(config.get("ProxyAutoDiscoveryEnable")),
            )?;
        }
        if let Some(items) = config.get("ExceptionsList") {
            let domains: Vec<String> = items
                .as_array()
                .map(|values| {
                    values
                        .iter()
                        .filter_map(Value::as_str)
                        .filter(|value| !value.is_empty())
                        .map(ToString::to_string)
                        .collect()
                })
                .unwrap_or_default();
            if domains.is_empty() {
                self.exec(&["-setproxybypassdomains", service, "Empty"], None)?;
            } else {
                let mut parts: Vec<&str> = vec!["-setproxybypassdomains", service];
                parts.extend(domains.iter().map(String::as_str));
                self.exec(&parts, None)?;
            }
        }
        Ok(())
    }

    fn verify(&self, expected: &VerifyExpectation) -> Result<VerifyReport> {
        let mut report = self.verify_once(expected)?;
        if report.ok || self.using_custom_runner {
            return Ok(report);
        }
        // macOS configd 异步把 networksetup 写入合并进 SCDynamicStoreCopyProxies，
        // 紧接着读取时短轮询最多 600ms，避免瞬间旧缓存导致误判回滚。
        for _ in 0..4 {
            std::thread::sleep(Duration::from_millis(150));
            report = self.verify_once(expected)?;
            if report.ok {
                break;
            }
        }
        Ok(report)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::SocksTarget;
    use std::collections::VecDeque;
    use std::sync::Mutex as StdMutex;

    /// 记录 argv/stdin 使用，并按序弹出预置输出（scproxy JSON）。
    struct ScriptedRunner {
        calls: StdMutex<Vec<CallEntry>>,
        canned: StdMutex<VecDeque<RunOutput>>,
    }

    impl ScriptedRunner {
        fn new(outputs: Vec<RunOutput>) -> Self {
            Self {
                calls: StdMutex::new(Vec::new()),
                canned: StdMutex::new(outputs.into_iter().collect()),
            }
        }
    }

    impl CliRunner for ScriptedRunner {
        fn run(
            &self,
            argv: &[String],
            stdin: Option<&str>,
            _timeout: Duration,
        ) -> Result<RunOutput> {
            self.calls
                .lock()
                .expect("scripted runner lock")
                .push(CallEntry {
                    argv: argv.to_vec(),
                    used_stdin: stdin.is_some(),
                });
            let mut canned = self.canned.lock().expect("scripted runner lock");
            Ok(canned.pop_front().unwrap_or_default())
        }
    }

    fn scproxy_snapshot_json() -> String {
        serde_json::json!({
            "capturedAt": "2026-11-21T00:00:00Z",
            "active": {"HTTPEnable": 0, "HTTPSEnable": 0, "SOCKSEnable": 0},
            "services": [
                {"name": "Wi-Fi", "serviceId": "svc-0", "device": "en0",
                 "enabled": true, "protocolEnabled": true, "config": {}}
            ],
            "__internal": {"hidden": true},
        })
        .to_string()
    }

    #[test]
    fn read_snapshot_and_active_go_through_helper_readonly() {
        let runner = ScriptedRunner::new(vec![
            RunOutput {
                code: 0,
                stdout: scproxy_snapshot_json(),
                stderr: String::new(),
            },
            RunOutput {
                code: 0,
                stdout: r#"{"active": {"HTTPEnable": 1, "HTTPPort": 18080}}"#.into(),
                stderr: String::new(),
            },
        ]);
        let backend = ScProxySystemProxyBackend::new(PathBuf::from("/opt/runtime/bin/scproxy"))
            .with_runner(Box::new(runner));
        let snapshot = backend.read_snapshot().unwrap();
        assert_eq!(snapshot.captured_at, "2026-11-21T00:00:00Z");
        assert_eq!(snapshot.services.len(), 1);
        assert_eq!(snapshot.services[0].name, "Wi-Fi");
        // `__internal` 被剔除（strip_internal 语义）。
        assert!(!snapshot.active.contains_key("__internal"));
        let active = backend.read_active().unwrap();
        assert_eq!(active.get("HTTPPort"), Some(&serde_json::json!(18080)));
        // helper 只收到只读子命令。
        let log = backend.call_log();
        assert_eq!(log[0].argv, vec!["/opt/runtime/bin/scproxy", "snapshot"]);
        assert_eq!(log[1].argv, vec!["/opt/runtime/bin/scproxy", "active"]);
    }

    #[test]
    fn helper_bad_json_is_reported() {
        let runner = ScriptedRunner::new(vec![RunOutput {
            code: 0,
            stdout: "not json".into(),
            stderr: String::new(),
        }]);
        let backend = ScProxySystemProxyBackend::new(PathBuf::from("/opt/runtime/bin/scproxy"))
            .with_runner(Box::new(runner));
        let err = backend.read_snapshot().unwrap_err();
        assert!(matches!(err, PlatformError::ScProxy(_)));
    }

    #[test]
    fn apply_argv_order_matches_python() {
        let runner = ScriptedRunner::new(Vec::new());
        let backend = ScProxySystemProxyBackend::new(PathBuf::from("/opt/runtime/bin/scproxy"))
            .with_runner(Box::new(runner));
        let spec = TakeoverSpec {
            listen_host: "127.0.0.1".into(),
            listen_port: 18_080,
            socks: Some(SocksTarget {
                host: "127.0.0.1".into(),
                port: 18_083,
            }),
        };
        backend.apply("Wi-Fi", &spec).unwrap();
        let verbs: Vec<String> = backend
            .call_log()
            .iter()
            .map(|entry| entry.argv[1].clone())
            .collect();
        assert_eq!(
            verbs,
            vec![
                "-setsecurewebproxy",
                "-setsecurewebproxystate",
                "-setwebproxy",
                "-setwebproxystate",
                "-setsocksfirewallproxy",
                "-setsocksfirewallproxystate",
            ]
        );
        // 完整 argv 形状（networksetup verb service host port）。
        let first = backend.call_log()[0].argv.clone();
        assert_eq!(
            first,
            vec![
                "/usr/sbin/networksetup",
                "-setsecurewebproxy",
                "Wi-Fi",
                "127.0.0.1",
                "18080",
            ]
        );
    }

    #[test]
    fn explicit_off_restore_emits_off_verbs() {
        let runner = ScriptedRunner::new(Vec::new());
        let backend = ScProxySystemProxyBackend::new(PathBuf::from("/opt/runtime/bin/scproxy"))
            .with_runner(Box::new(runner));
        backend
            .restore("Wi-Fi", &crate::restore::explicit_off_config())
            .unwrap();
        let verbs: Vec<String> = backend
            .call_log()
            .iter()
            .map(|entry| entry.argv[1].clone())
            .collect();
        assert_eq!(
            verbs,
            vec![
                "-setsecurewebproxystate",
                "-setwebproxystate",
                "-setsocksfirewallproxystate",
                "-setautoproxystate",
                "-setproxyautodiscovery",
                "-setproxybypassdomains",
            ]
        );
        // 最后一个 argv 带 Empty（显式清空 bypass）。
        let last = backend.call_log().last().unwrap().argv.clone();
        assert_eq!(last.last().unwrap(), "Empty");
    }

    #[test]
    fn verify_uses_effective_dictionary() {
        let runner = ScriptedRunner::new(vec![RunOutput {
            code: 0,
            stdout: r#"{"active": {"HTTPEnable": 1, "HTTPProxy": "127.0.0.1",
                        "HTTPPort": 18080, "HTTPSEnable": 1, "HTTPSProxy": "127.0.0.1",
                        "HTTPSPort": 18080}}"#
                .into(),
            stderr: String::new(),
        }]);
        let backend = ScProxySystemProxyBackend::new(PathBuf::from("/opt/runtime/bin/scproxy"))
            .with_runner(Box::new(runner));
        let report = backend
            .verify(&VerifyExpectation {
                host: "127.0.0.1".into(),
                http_port: 18_080,
                socks_port: None,
            })
            .unwrap();
        assert!(report.ok);
        assert!(report.http && report.https);
        assert!(report.socks.is_none());
    }
}
