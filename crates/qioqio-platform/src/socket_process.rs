//! 只读本机 TCP Socket -> 进程（PID/可执行文件/脚本）归因解析器。
//!
//! 约束：
//! - 仅使用只读系统命令（`/usr/sbin/lsof` 与 `/bin/ps` 参数数组，绝不经由 shell，绝不触发 sudo）；
//! - 绝不把含提示词或凭据的原始完整命令行写入日志/归因契约（仅提取安全 `executable`、`script_path` 与规范 `app_name`）；
//! - 带进程 `start_time` 校验与有界短时缓存（256 项 / 2s），防止 PID 复用或瞬时端口复用误归因。

use std::collections::BTreeMap;
use std::path::Path;
use std::process::Command;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use crate::process::{ProcessInfo, PsProcessInfo, parse_lstart};
use qioqio_contract::{AttributionConfidence, AttributionSource};

const CACHE_CAPACITY: usize = 256;
const CACHE_TTL: Duration = Duration::from_secs(2);

/// 由本机 socket 解析得到的对端进程摘要（不含原始命令行参数中的提示词或凭据）。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SocketPeerProcess {
    pub pid: u32,
    pub ppid: Option<u32>,
    pub start_time: Option<f64>,
    pub comm: String,
    pub executable: String,
    pub script_path: String,
    pub signing_identifier: Option<String>,
    pub app_name: String,
    pub is_known_agent: bool,
}

impl SocketPeerProcess {
    /// 转换为政策层统一使用的强归因元数据字段集合。
    #[must_use]
    pub fn attribution_source(&self) -> AttributionSource {
        AttributionSource::SocketAttribution
    }

    /// 本机 socket->PID 归因在契约中的置信度语义。
    #[must_use]
    pub fn attribution_confidence(&self) -> AttributionConfidence {
        AttributionConfidence::BestEffort
    }
}

/// 只读本机 TCP 客户端端口 -> 进程解析抽象（支持测试注入 Fake）。
pub trait SocketProcessResolver: Send + Sync + 'static {
    fn resolve_client_port(
        &self,
        client_port: u16,
        listener_port: u16,
    ) -> Option<SocketPeerProcess>;
}

/// 空实现（显式禁用 OS 探测时使用）。
#[derive(Debug, Default)]
pub struct NoopSocketProcessResolver;

impl SocketProcessResolver for NoopSocketProcessResolver {
    fn resolve_client_port(
        &self,
        _client_port: u16,
        _listener_port: u16,
    ) -> Option<SocketPeerProcess> {
        None
    }
}

/// 测试用确定性 Socket -> 进程映射实现。
#[derive(Debug, Default)]
pub struct FakeSocketProcessResolver {
    entries: Mutex<BTreeMap<(u16, u16), SocketPeerProcess>>,
}

impl FakeSocketProcessResolver {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub fn insert(&self, client_port: u16, process: SocketPeerProcess) {
        self.insert_for_listener(0, client_port, process);
    }

    pub fn insert_for_listener(
        &self,
        listener_port: u16,
        client_port: u16,
        process: SocketPeerProcess,
    ) {
        let mut guard = self
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.insert((listener_port, client_port), process);
    }

    pub fn clear(&self) {
        let mut guard = self
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.clear();
    }
}

impl SocketProcessResolver for FakeSocketProcessResolver {
    fn resolve_client_port(
        &self,
        client_port: u16,
        listener_port: u16,
    ) -> Option<SocketPeerProcess> {
        let guard = self
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard
            .get(&(listener_port, client_port))
            .or_else(|| guard.get(&(0, client_port)))
            .cloned()
    }
}

#[derive(Debug, Clone)]
struct CachedSocketEntry {
    inserted_at: Instant,
    last_used_at: Instant,
    process: SocketPeerProcess,
}

#[derive(Debug, Default)]
struct ResolverCache {
    entries: BTreeMap<(u16, u16), CachedSocketEntry>,
}

impl ResolverCache {
    fn get(&mut self, key: (u16, u16), now: Instant) -> Option<SocketPeerProcess> {
        self.evict_expired(now);
        let entry = self.entries.get_mut(&key)?;
        entry.last_used_at = now;
        Some(entry.process.clone())
    }

    fn insert(&mut self, key: (u16, u16), process: SocketPeerProcess, now: Instant) {
        self.evict_expired(now);
        if self.entries.len() >= CACHE_CAPACITY
            && !self.entries.contains_key(&key)
            && let Some(oldest_key) = self
                .entries
                .iter()
                .min_by_key(|(_, entry)| entry.last_used_at)
                .map(|(k, _)| *k)
        {
            self.entries.remove(&oldest_key);
        }
        self.entries.insert(
            key,
            CachedSocketEntry {
                inserted_at: now,
                last_used_at: now,
                process,
            },
        );
    }

    fn evict_expired(&mut self, now: Instant) {
        self.entries
            .retain(|_, entry| now.duration_since(entry.inserted_at) < CACHE_TTL);
    }
}

/// macOS 只读 `lsof` + `ps` 归因解析器（有界短时缓存 + `start_time` 校验）。
#[derive(Debug)]
pub struct MacosSocketProcessResolver {
    self_pid: u32,
    cache: Mutex<ResolverCache>,
}

impl Default for MacosSocketProcessResolver {
    fn default() -> Self {
        Self::new()
    }
}

impl MacosSocketProcessResolver {
    #[must_use]
    pub fn new() -> Self {
        Self {
            self_pid: std::process::id(),
            cache: Mutex::new(ResolverCache::default()),
        }
    }
}

impl SocketProcessResolver for MacosSocketProcessResolver {
    fn resolve_client_port(
        &self,
        client_port: u16,
        listener_port: u16,
    ) -> Option<SocketPeerProcess> {
        if client_port == 0 {
            return None;
        }
        let now = Instant::now();
        let cache_key = (listener_port, client_port);
        {
            let mut guard = self
                .cache
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(cached) = guard.get(cache_key, now) {
                let still_same_process = cached.start_time.is_none()
                    || PsProcessInfo.matches_start_time(cached.pid, cached.start_time);
                if still_same_process {
                    return Some(cached);
                }
                guard.entries.remove(&cache_key);
            }
        }

        let (pid, lsof_comm) = probe_lsof_client_pid(client_port, listener_port, self.self_pid)?;
        let (start_time, ppid, args_line) = probe_ps_lstart_ppid_args(pid);
        let mut process = classify_process(
            &lsof_comm,
            args_line.as_deref().unwrap_or(""),
            pid,
            start_time,
        );
        process.ppid = ppid;

        let mut guard = self
            .cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.insert(cache_key, process.clone(), now);
        Some(process)
    }
}

fn lsof_binary() -> &'static str {
    if Path::new("/usr/sbin/lsof").exists() {
        "/usr/sbin/lsof"
    } else {
        "lsof"
    }
}

fn ps_binary() -> &'static str {
    if Path::new("/bin/ps").exists() {
        "/bin/ps"
    } else {
        "ps"
    }
}

fn probe_lsof_client_pid(
    client_port: u16,
    listener_port: u16,
    self_pid: u32,
) -> Option<(u32, String)> {
    let port_filter = format!("-iTCP:{client_port}");
    let output = Command::new(lsof_binary())
        .arg("-nP")
        .arg("-F")
        .arg("pcn")
        .arg(port_filter)
        .arg("-sTCP:ESTABLISHED")
        .output()
        .ok()?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    parse_lsof_pcn(&stdout, client_port, listener_port, self_pid)
}

fn probe_ps_lstart_ppid_args(pid: u32) -> (Option<f64>, Option<u32>, Option<String>) {
    let Ok(output) = Command::new(ps_binary())
        .arg("-p")
        .arg(pid.to_string())
        .arg("-o")
        .arg("lstart=,ppid=,args=")
        .env("TZ", "UTC0")
        .env("LC_ALL", "C")
        .output()
    else {
        return (None, None, None);
    };
    if !output.status.success() {
        return (None, None, None);
    }
    let text = String::from_utf8_lossy(&output.stdout);
    parse_ps_lstart_ppid_and_args(&text)
}

/// 解析 `ps -p <pid> -o lstart=,ppid=,args=` 输出。
#[must_use]
pub fn parse_ps_lstart_ppid_and_args(output: &str) -> (Option<f64>, Option<u32>, Option<String>) {
    let (start_time, rest) = parse_ps_lstart_and_args(output);
    let Some(rest_text) = rest else {
        return (start_time, None, None);
    };
    let trimmed = rest_text.trim_start();
    let mut parts = trimmed.splitn(2, char::is_whitespace);
    let first = parts.next().unwrap_or("");
    if let Ok(ppid) = first.parse::<u32>() {
        let args = parts
            .next()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);
        (start_time, Some(ppid), args)
    } else {
        (start_time, None, Some(rest_text))
    }
}

/// 解析 `lsof -nP -F pcn` 输出，寻找本地发起端等于 `client_port` 且非当前 daemon 进程的 PID。
#[must_use]
pub fn parse_lsof_pcn(
    output: &str,
    client_port: u16,
    listener_port: u16,
    self_pid: u32,
) -> Option<(u32, String)> {
    let mut current_pid: Option<u32> = None;
    let mut current_comm = String::new();

    for raw_line in output.lines() {
        let line = raw_line.trim_end_matches('\r');
        if let Some(pid_text) = line.strip_prefix('p') {
            current_pid = pid_text.trim().parse::<u32>().ok();
            current_comm.clear();
        } else if let Some(comm_text) = line.strip_prefix('c') {
            current_comm = comm_text.trim().to_string();
        } else if let Some(name_text) = line.strip_prefix('n')
            && let Some(pid) = current_pid
        {
            if pid == 0 || pid == self_pid {
                continue;
            }
            let Some((local, remote)) = name_text.split_once("->") else {
                continue;
            };
            let Some(local_port) = extract_port(local) else {
                continue;
            };
            if local_port != client_port {
                continue;
            }
            if listener_port != 0 && extract_port(remote) != Some(listener_port) {
                continue;
            }
            return Some((pid, current_comm));
        }
    }
    None
}

fn extract_port(endpoint: &str) -> Option<u16> {
    let (_, port_part) = endpoint.rsplit_once(':')?;
    port_part.trim().parse::<u16>().ok()
}

/// 解析 `ps -p <pid> -o lstart=,args=` 输出，拆分 5 段 UTC 启动时间与命令行文本。
#[must_use]
pub fn parse_ps_lstart_and_args(output: &str) -> (Option<f64>, Option<String>) {
    let Some(line) = output.lines().find(|l| !l.trim().is_empty()) else {
        return (None, None);
    };
    let trimmed = line.trim_start();
    let mut token_count = 0usize;
    let mut in_token = false;
    let mut fifth_end = None;

    for (idx, ch) in trimmed.char_indices() {
        if ch.is_whitespace() {
            if in_token {
                token_count += 1;
                if token_count == 5 {
                    fifth_end = Some(idx);
                    break;
                }
                in_token = false;
            }
        } else {
            in_token = true;
        }
    }

    if let Some(end_idx) = fifth_end {
        let lstart_str = &trimmed[..end_idx];
        let args_str = trimmed[end_idx..].trim();
        let start_time = parse_lstart(lstart_str);
        let args = if args_str.is_empty() {
            None
        } else {
            Some(args_str.to_string())
        };
        (start_time, args)
    } else if let Some(start_time) = parse_lstart(trimmed) {
        (Some(start_time), None)
    } else {
        // 兼容异常精简 ps 行：无 lstart 时退回 PsProcessInfo 无 args
        (None, Some(trimmed.to_string()))
    }
}

/// 对 `(comm, args)` 做脱敏进程分类与入口脚本提取（不保留提示词与敏感参数）。
#[must_use]
pub fn classify_process(
    comm: &str,
    args: &str,
    pid: u32,
    start_time: Option<f64>,
) -> SocketPeerProcess {
    let _ = &PsProcessInfo; // 确保与 process.rs 时钟与 ps 约定同源
    let tokens: Vec<&str> = args.split_whitespace().collect();
    let mut idx = 0usize;

    // 剥离 `/usr/bin/env [-i] [KEY=VAL]...`
    if let Some(first) = tokens.first()
        && basename_str(first).eq_ignore_ascii_case("env")
    {
        idx = 1;
        while idx < tokens.len() {
            let tok = tokens[idx];
            if tok.starts_with('-') || tok.contains('=') {
                idx += 1;
            } else {
                break;
            }
        }
    }

    let exec_token = tokens.get(idx).copied().unwrap_or("");
    let exec_base = if exec_token.is_empty() {
        basename_str(comm)
    } else {
        basename_str(exec_token)
    };
    let executable = if !exec_token.is_empty() {
        exec_token.to_string()
    } else if !comm.trim().is_empty() {
        comm.trim().to_string()
    } else {
        String::new()
    };

    let mut script_path = String::new();
    if is_script_interpreter(&exec_base) && idx + 1 < tokens.len() {
        script_path = extract_interpreter_script(&tokens[(idx + 1)..]);
    }

    let (app_name, is_known_agent) =
        normalize_known_app(&executable, &script_path, &exec_base, comm);

    SocketPeerProcess {
        pid,
        ppid: None,
        start_time,
        comm: comm.trim().to_string(),
        executable,
        script_path,
        signing_identifier: None,
        app_name,
        is_known_agent,
    }
}

fn is_script_interpreter(exec_base: &str) -> bool {
    let lower = exec_base.to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "node" | "nodejs" | "bun" | "deno" | "python" | "ruby" | "bash" | "sh" | "zsh"
    ) || lower.starts_with("python3")
}

fn extract_interpreter_script(args: &[&str]) -> String {
    let mut skip_next = false;
    for &tok in args {
        if skip_next {
            skip_next = false;
            continue;
        }
        if tok == "--" {
            break;
        }
        if matches!(
            tok,
            "-e" | "--eval" | "-p" | "--print" | "-c" | "-m" | "-r" | "--require" | "--import"
        ) {
            skip_next = true;
            continue;
        }
        if tok.starts_with('-') {
            continue;
        }
        if looks_like_script_or_path(tok) {
            return tok.to_string();
        }
        // 非路径、非开关参数说明可能是 inline subcommand，停止向右抓取以免误收提示词文本
        break;
    }
    String::new()
}

fn looks_like_script_or_path(tok: &str) -> bool {
    tok.contains('/')
        || tok.ends_with(".js")
        || tok.ends_with(".mjs")
        || tok.ends_with(".cjs")
        || tok.ends_with(".ts")
        || tok.ends_with(".py")
        || tok.ends_with(".rb")
        || tok.ends_with(".sh")
}

fn normalize_known_app(
    executable: &str,
    script_path: &str,
    exec_base: &str,
    comm: &str,
) -> (String, bool) {
    let haystack = format!(
        "{} {} {} {}",
        executable.to_ascii_lowercase(),
        script_path.to_ascii_lowercase(),
        exec_base.to_ascii_lowercase(),
        comm.to_ascii_lowercase()
    );

    if haystack.contains("pi-coding-agent")
        || has_component_named(script_path, "pi")
        || exec_base.eq_ignore_ascii_case("pi")
    {
        return ("pi".to_string(), true);
    }
    if has_component_named(executable, "claude")
        || has_component_named(script_path, "claude")
        || haystack.contains("claude-code")
        || exec_base.eq_ignore_ascii_case("claude")
        || comm.eq_ignore_ascii_case("claude")
    {
        return ("claude".to_string(), true);
    }
    if has_component_named(executable, "codex")
        || has_component_named(script_path, "codex")
        || haystack.contains("@openai/codex")
    {
        return ("codex".to_string(), true);
    }
    if haystack.contains("cursor") {
        return ("cursor".to_string(), true);
    }
    if has_component_named(executable, "opencode") || has_component_named(script_path, "opencode") {
        return ("opencode".to_string(), true);
    }
    if has_component_named(executable, "aider") || has_component_named(script_path, "aider") {
        return ("aider".to_string(), true);
    }
    if has_component_named(executable, "gemini")
        || has_component_named(script_path, "gemini")
        || haystack.contains("gemini-cli")
    {
        return ("gemini".to_string(), true);
    }
    if has_component_named(executable, "goose") || has_component_named(script_path, "goose") {
        return ("goose".to_string(), true);
    }

    if exec_base.eq_ignore_ascii_case("curl") || comm.eq_ignore_ascii_case("curl") {
        return ("curl".to_string(), false);
    }
    if exec_base.to_ascii_lowercase().starts_with("node") {
        if !script_path.is_empty() {
            let script_base = clean_script_basename(script_path);
            if !script_base.is_empty() && !matches!(script_base.as_str(), "cli" | "index" | "main")
            {
                return (script_base, false);
            }
        }
        return ("node".to_string(), false);
    }

    if !script_path.is_empty() {
        let base = clean_script_basename(script_path);
        if !base.is_empty() {
            return (base, false);
        }
    }
    if !exec_base.is_empty() {
        return (exec_base.to_ascii_lowercase(), false);
    }
    let comm_base = basename_str(comm).to_ascii_lowercase();
    if comm_base.is_empty() {
        ("unknown".to_string(), false)
    } else {
        (comm_base, false)
    }
}

fn has_component_named(path: &str, name: &str) -> bool {
    if path.is_empty() {
        return false;
    }
    let lower = basename_str(path).to_ascii_lowercase();
    let stem = lower
        .strip_suffix(".js")
        .or_else(|| lower.strip_suffix(".mjs"))
        .or_else(|| lower.strip_suffix(".ts"))
        .or_else(|| lower.strip_suffix(".py"))
        .unwrap_or(&lower);
    stem == name
}

fn clean_script_basename(path: &str) -> String {
    let base = basename_str(path).to_ascii_lowercase();
    base.strip_suffix(".mjs")
        .or_else(|| base.strip_suffix(".cjs"))
        .or_else(|| base.strip_suffix(".js"))
        .or_else(|| base.strip_suffix(".ts"))
        .or_else(|| base.strip_suffix(".py"))
        .or_else(|| base.strip_suffix(".rb"))
        .or_else(|| base.strip_suffix(".sh"))
        .unwrap_or(&base)
        .to_string()
}

fn basename_str(path: &str) -> String {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    Path::new(trimmed)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(trimmed)
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_lsof_pcn_matches_ipv4_and_ipv6_client_side_only() {
        let self_pid = 9999;
        let sample = "\
p9999
cqioqio-daemon
f12
n127.0.0.1:18080->127.0.0.1:54321
p36700
cnode
f21
n127.0.0.1:54321->127.0.0.1:18080
p36800
cclaude
f22
n[::1]:54322->[::1]:18080
";
        assert_eq!(
            parse_lsof_pcn(sample, 54321, 18080, self_pid),
            Some((36700, "node".to_string()))
        );
        assert_eq!(
            parse_lsof_pcn(sample, 54322, 18080, self_pid),
            Some((36800, "claude".to_string()))
        );
        // Daemon's accepted socket (18080 -> 54321) must NOT match as client side
        assert_eq!(parse_lsof_pcn(sample, 18080, 54321, self_pid), None);
        // Unknown port -> None
        assert_eq!(parse_lsof_pcn(sample, 60000, 18080, self_pid), None);
    }

    #[test]
    fn parse_ps_lstart_and_args_extracts_utc_timestamp_and_command() {
        let line = "Tue Nov 24 00:56:54 2026     /opt/homebrew/bin/node /Users/test/.npm/node_modules/@earendil-works/pi-coding-agent/dist/bundle/cli.js -p secret_prompt\n";
        let (ts, args) = parse_ps_lstart_and_args(line);
        assert!(ts.is_some());
        assert!(
            args.as_deref()
                .unwrap()
                .starts_with("/opt/homebrew/bin/node")
        );
    }

    #[test]
    fn classify_process_distinguishes_pi_from_bare_node_and_protects_prompt_args() {
        let pi_proc = classify_process(
            "env",
            "/usr/bin/env node /opt/node_modules/@earendil-works/pi-coding-agent/dist/bundle/cli.js -p DO_NOT_LEAK_PROMPT --api-key sk-secret",
            36700,
            Some(1234.0),
        );
        assert_eq!(pi_proc.app_name, "pi");
        assert!(pi_proc.is_known_agent);
        assert!(pi_proc.script_path.contains("pi-coding-agent"));
        // Verify zero prompt/secret strings exist in any public field
        let debug_repr = format!("{pi_proc:?}");
        assert!(!debug_repr.contains("DO_NOT_LEAK_PROMPT"));
        assert!(!debug_repr.contains("sk-secret"));

        let node_proc = classify_process(
            "node",
            "/opt/homebrew/bin/node -e fetch('https://api.anthropic.com')",
            35501,
            Some(1235.0),
        );
        assert_eq!(node_proc.app_name, "node");
        assert!(!node_proc.is_known_agent);
        assert_eq!(node_proc.script_path, "");

        let claude_proc = classify_process(
            "claude",
            "/opt/homebrew/bin/claude -p DO_NOT_LEAK",
            35870,
            Some(1236.0),
        );
        assert_eq!(claude_proc.app_name, "claude");
        assert!(claude_proc.is_known_agent);
        assert!(!format!("{claude_proc:?}").contains("DO_NOT_LEAK"));

        let curl_proc = classify_process(
            "curl",
            "/usr/bin/curl https://api.anthropic.com",
            35281,
            None,
        );
        assert_eq!(curl_proc.app_name, "curl");
        assert!(!curl_proc.is_known_agent);
    }

    #[test]
    fn resolver_cache_evicts_when_over_capacity() {
        let mut cache = ResolverCache::default();
        let now = Instant::now();
        for port in 1..=(CACHE_CAPACITY as u16 + 10) {
            cache.insert(
                (18080, port),
                SocketPeerProcess {
                    pid: u32::from(port),
                    comm: "claude".into(),
                    executable: "/opt/homebrew/bin/claude".into(),
                    app_name: "claude".into(),
                    is_known_agent: true,
                    ..SocketPeerProcess::default()
                },
                now + Duration::from_millis(u64::from(port)),
            );
        }
        assert!(cache.entries.len() <= CACHE_CAPACITY);
    }

    #[test]
    fn fake_resolver_matches_listener_or_wildcard() {
        let fake = FakeSocketProcessResolver::new();
        let proc = SocketPeerProcess {
            pid: 4242,
            ppid: Some(100),
            start_time: Some(100.0),
            comm: "pi".into(),
            executable: "/opt/homebrew/bin/node".into(),
            script_path: "/opt/@earendil-works/pi-coding-agent/cli.js".into(),
            signing_identifier: Some("org.nodejs.node".into()),
            app_name: "pi".into(),
            is_known_agent: true,
        };
        fake.insert(51001, proc.clone());
        assert_eq!(fake.resolve_client_port(51001, 18080), Some(proc));
        assert_eq!(fake.resolve_client_port(51002, 18080), None);
    }

    #[test]
    fn parses_lstart_ppid_and_args_preserving_start_time() {
        let sample = "Sun Nov 23 04:00:00 2026   1234 /opt/homebrew/bin/node /tmp/app.js";
        let (ts, ppid, args) = parse_ps_lstart_ppid_and_args(sample);
        assert!(ts.is_some());
        assert_eq!(ppid, Some(1234));
        assert_eq!(args.as_deref(), Some("/opt/homebrew/bin/node /tmp/app.js"));
    }
}
