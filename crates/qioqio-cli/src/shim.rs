//! CLI PATH Shim 与 Launch Wrapper（`qioqio shim` / `qioqio launch`）。
//!
//! 设计红线（Stage 02）：
//! - 默认目录 `$QIOQIO_SHIM_DIR` 或 `$HOME/.local/share/qioqio/bin`；
//! - 只编写并管理包含 `# qioqio cli-integration shim` 标记的脚本，绝不覆盖
//!   用户既有的非 QioQio 可执行文件；
//! - 生成的 POSIX wrapper 保留原始参数 `"$@"`、工作目录、用户环境变量与退出码，
//!   仅注入代理环境变量与可选 CA 路径，绝不修改原始二进制或 Agent 配置文件；
//! - 绝不静默改写用户的 `~/.zshrc` / `~/.bashrc`（仅在显式 `--rc-file` 时修改
//!   可逆 marker 块 `# >>> qioqio cli-integration >>>` ... `# <<< qioqio cli-integration <<<`）。

use std::collections::BTreeMap;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use qioqio_contract::ports::DEFAULT_FRONTEND_PORT;
use serde::{Deserialize, Serialize};

use crate::error::CliError;

/// shim 文件头归属标记（唯一判定是否由 QioQio 创建）。
pub const SHIM_MARKER: &str = "# qioqio cli-integration shim";
pub const PATH_BLOCK_START: &str = "# >>> qioqio cli-integration >>>";
pub const PATH_BLOCK_END: &str = "# <<< qioqio cli-integration <<<";

/// 默认接管的常见 AI CLI 工具集。
pub const DEFAULT_SHIM_TOOLS: &[&str] = &["claude", "codex", "gemini", "aider", "opencode", "pi"];

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ShimToolEntry {
    pub tool: String,
    pub shim_path: String,
    pub installed: bool,
    pub real_binary: Option<String>,
    pub foreign_conflict: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ShimStatusReport {
    pub shim_dir: String,
    pub in_path: bool,
    pub proxy_port: u16,
    pub tools: Vec<ShimToolEntry>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ShimManifest {
    version: u32,
    proxy_port: u16,
    tools: BTreeMap<String, String>,
}

/// 解析 shim 安装目录：`QIOQIO_SHIM_DIR` > `$HOME/.local/share/qioqio/bin`。
#[must_use]
pub fn resolve_shim_dir(explicit: Option<&Path>) -> PathBuf {
    if let Some(dir) = explicit {
        return dir.to_path_buf();
    }
    if let Ok(env_dir) = std::env::var("QIOQIO_SHIM_DIR")
        && !env_dir.trim().is_empty()
    {
        return PathBuf::from(env_dir);
    }
    let home = std::env::var("HOME").unwrap_or_else(|_| ".".to_string());
    PathBuf::from(home)
        .join(".local")
        .join("share")
        .join("qioqio")
        .join("bin")
}

/// 从 `<home>/config.json` 读取 `ports.frontend`，缺失则取契约默认 18080。
#[must_use]
pub fn resolve_frontend_port(home: &Path, override_port: Option<u16>) -> u16 {
    if let Some(port) = override_port {
        return port;
    }
    std::fs::read_to_string(home.join("config.json"))
        .ok()
        .and_then(|raw| serde_json::from_str::<serde_json::Value>(&raw).ok())
        .and_then(|val| val.get("ports")?.get("frontend")?.as_i64())
        .filter(|port| (1024..=65535).contains(port))
        .map_or(DEFAULT_FRONTEND_PORT, |port| port as u16)
}

fn validate_tool_name(name: &str) -> Result<String, CliError> {
    let trimmed = name.trim();
    if trimmed.is_empty()
        || trimmed.contains('/')
        || trimmed.contains('\\')
        || trimmed.contains("..")
        || !trimmed
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    {
        return Err(CliError::Usage(format!("invalid shim tool name: {name:?}")));
    }
    Ok(trimmed.to_string())
}

fn has_shim_marker(path: &Path) -> bool {
    let Ok(bytes) = std::fs::read(path) else {
        return false;
    };
    let head = String::from_utf8_lossy(&bytes[..bytes.len().min(512)]);
    head.contains(SHIM_MARKER)
}

/// 在 `PATH` 中查找真正目标二进制，严格跳过 `shim_dir` 与 QioQio shim 文件。
#[must_use]
pub fn resolve_real_command(tool: &str, path_env: &str, shim_dir: &Path) -> Option<PathBuf> {
    let canon_shim = std::fs::canonicalize(shim_dir).ok();
    for entry in std::env::split_paths(path_env) {
        if let Some(ref cshim) = canon_shim
            && std::fs::canonicalize(&entry).ok().as_ref() == Some(cshim)
        {
            continue;
        }
        let cand = entry.join(tool);
        if cand.is_file()
            && !has_shim_marker(&cand)
            && std::fs::metadata(&cand)
                .map(|m| m.permissions().mode() & 0o111 != 0)
                .unwrap_or(false)
        {
            return Some(cand);
        }
    }
    None
}

fn shell_single_quote(value: &str) -> String {
    let escaped = value.replace('\'', "'\"'\"'");
    format!("'{escaped}'")
}

fn render_wrapper_script(tool: &str, proxy_port: u16, ca_cert_path: Option<&Path>) -> String {
    let ca_snippet = if let Some(ca_path) = ca_cert_path {
        let quoted_ca = shell_single_quote(&ca_path.display().to_string());
        format!(
            "QIOQIO_CA={quoted_ca}\nif [ -f \"$QIOQIO_CA\" ]; then\n  export SSL_CERT_FILE=\"${{SSL_CERT_FILE:-$QIOQIO_CA}}\"\n  export NODE_EXTRA_CA_CERTS=\"${{NODE_EXTRA_CA_CERTS:-$QIOQIO_CA}}\"\nfi\n"
        )
    } else {
        String::new()
    };
    let quoted_tool = shell_single_quote(tool);
    format!(
        "#!/bin/sh\n{SHIM_MARKER}\nset -eu\nTOOL={quoted_tool}\nSHIM_DIR=$(CDPATH= cd -- \"$(dirname -- \"$0\")\" && pwd -P)\nREAL_BIN=\"\"\nOLD_IFS=\"$IFS\"\nIFS=:\nfor DIR in ${{PATH:-}}; do\n  [ -n \"$DIR\" ] || continue\n  CAND_DIR=$(CDPATH= cd -- \"$DIR\" 2>/dev/null && pwd -P || printf '%s' \"$DIR\")\n  if [ \"$CAND_DIR\" = \"$SHIM_DIR\" ]; then\n    continue\n  fi\n  CAND=\"$DIR/$TOOL\"\n  if [ -f \"$CAND\" ] && [ -x \"$CAND\" ]; then\n    if head -n 4 \"$CAND\" 2>/dev/null | grep -Fq {marker}; then\n      continue\n    fi\n    REAL_BIN=\"$CAND\"\n    break\n  fi\ndone\nIFS=\"$OLD_IFS\"\nif [ -z \"$REAL_BIN\" ]; then\n  printf 'qioqio shim: real %s executable not found in PATH\\n' \"$TOOL\" >&2\n  exit 127\nfi\nPROXY_URL=\"${{QIOQIO_PROXY_URL:-http://127.0.0.1:{proxy_port}}}\"\nexport HTTP_PROXY=\"$PROXY_URL\" HTTPS_PROXY=\"$PROXY_URL\" ALL_PROXY=\"$PROXY_URL\"\nexport http_proxy=\"$PROXY_URL\" https_proxy=\"$PROXY_URL\" all_proxy=\"$PROXY_URL\"\nexport NO_PROXY=\"${{NO_PROXY:-127.0.0.1,localhost,::1}}\" no_proxy=\"${{no_proxy:-127.0.0.1,localhost,::1}}\"\nexport QIOQIO_CLI_WRAPPER=1 QIOQIO_AGENT=\"$TOOL\"\n{ca_snippet}exec \"$REAL_BIN\" \"$@\"\n",
        marker = shell_single_quote(SHIM_MARKER),
    )
}

/// 安装 CLI PATH shim 脚本（存在非 QioQio 文件时拒绝覆盖）。
///
/// # Errors
/// 工具名非法、目标已存在非 QioQio 文件、或 I/O 失败。
pub fn install_shims(
    shim_dir: &Path,
    tools: &[String],
    proxy_port: u16,
    ca_cert_path: Option<&Path>,
) -> Result<ShimStatusReport, CliError> {
    let selected: Vec<String> = if tools.is_empty() {
        DEFAULT_SHIM_TOOLS
            .iter()
            .map(|s| (*s).to_string())
            .collect()
    } else {
        tools
            .iter()
            .map(|t| validate_tool_name(t))
            .collect::<Result<Vec<_>, _>>()?
    };

    std::fs::create_dir_all(shim_dir)
        .map_err(|err| CliError::Local(format!("create shim dir failed: {err}")))?;
    std::fs::set_permissions(shim_dir, std::fs::Permissions::from_mode(0o755))
        .map_err(|err| CliError::Local(format!("chmod shim dir failed: {err}")))?;

    for tool in &selected {
        let target = shim_dir.join(tool);
        if (target.exists() || target.is_symlink()) && !has_shim_marker(&target) {
            return Err(CliError::Local(format!(
                "refusing to overwrite existing non-qioqio binary at {}",
                target.display()
            )));
        }
    }

    let manifest_path = shim_dir.join("shims.json");
    let mut manifest = std::fs::read_to_string(&manifest_path)
        .ok()
        .and_then(|s| serde_json::from_str::<ShimManifest>(&s).ok())
        .unwrap_or(ShimManifest {
            version: 1,
            proxy_port,
            tools: BTreeMap::new(),
        });
    manifest.version = 1;
    manifest.proxy_port = proxy_port;

    for tool in &selected {
        let target = shim_dir.join(tool);
        let script = render_wrapper_script(tool, proxy_port, ca_cert_path);
        write_atomic_executable(&target, script.as_bytes())?;
        manifest
            .tools
            .insert(tool.clone(), target.display().to_string());
    }

    let manifest_bytes = serde_json::to_vec_pretty(&manifest)
        .map_err(|err| CliError::Local(format!("serialize shims.json failed: {err}")))?;
    write_atomic_mode(&manifest_path, &manifest_bytes, 0o600)?;

    let path_env = std::env::var("PATH").unwrap_or_default();
    Ok(status_with_path(shim_dir, &selected, proxy_port, &path_env))
}

/// 卸载 QioQio shim 脚本（绝不删除非 QioQio 文件）。
///
/// # Errors
/// 工具名非法、遇到非 QioQio 文件、或 I/O 失败。
pub fn uninstall_shims(shim_dir: &Path, tools: &[String]) -> Result<Vec<String>, CliError> {
    let selected: Vec<String> = if tools.is_empty() {
        DEFAULT_SHIM_TOOLS
            .iter()
            .map(|s| (*s).to_string())
            .collect()
    } else {
        tools
            .iter()
            .map(|t| validate_tool_name(t))
            .collect::<Result<Vec<_>, _>>()?
    };

    let mut removed = Vec::new();
    let manifest_path = shim_dir.join("shims.json");
    let mut manifest = std::fs::read_to_string(&manifest_path)
        .ok()
        .and_then(|s| serde_json::from_str::<ShimManifest>(&s).ok())
        .unwrap_or_default();

    for tool in &selected {
        let target = shim_dir.join(tool);
        if target.exists() || target.is_symlink() {
            if !has_shim_marker(&target) {
                return Err(CliError::Local(format!(
                    "refusing to remove non-qioqio file at {}",
                    target.display()
                )));
            }
            std::fs::remove_file(&target).map_err(|err| {
                CliError::Local(format!("remove {} failed: {err}", target.display()))
            })?;
            removed.push(tool.clone());
        }
        manifest.tools.remove(tool);
    }

    if manifest_path.exists() {
        if manifest.tools.is_empty() {
            let _ = std::fs::remove_file(&manifest_path);
        } else if let Ok(bytes) = serde_json::to_vec_pretty(&manifest) {
            let _ = write_atomic_mode(&manifest_path, &bytes, 0o600);
        }
    }
    Ok(removed)
}

/// 查询当前 shim 状态。
#[must_use]
pub fn status_with_path(
    shim_dir: &Path,
    tools: &[String],
    proxy_port: u16,
    path_env: &str,
) -> ShimStatusReport {
    let check_list: Vec<String> = if tools.is_empty() {
        DEFAULT_SHIM_TOOLS
            .iter()
            .map(|s| (*s).to_string())
            .collect()
    } else {
        tools.to_vec()
    };
    let canon_shim = std::fs::canonicalize(shim_dir).ok();
    let in_path = std::env::split_paths(path_env).any(|dir| {
        dir == shim_dir || (canon_shim.is_some() && std::fs::canonicalize(&dir).ok() == canon_shim)
    });

    let entries = check_list
        .into_iter()
        .map(|tool| {
            let target = shim_dir.join(&tool);
            let exists = target.exists() || target.is_symlink();
            let is_qioqio = exists && has_shim_marker(&target);
            ShimToolEntry {
                real_binary: resolve_real_command(&tool, path_env, shim_dir)
                    .map(|p| p.display().to_string()),
                shim_path: target.display().to_string(),
                installed: is_qioqio,
                foreign_conflict: exists && !is_qioqio,
                tool,
            }
        })
        .collect();

    ShimStatusReport {
        shim_dir: shim_dir.display().to_string(),
        in_path,
        proxy_port,
        tools: entries,
    }
}

/// 生成用户可审阅或写入 rc 文件的可逆 PATH marker 块。
#[must_use]
pub fn format_path_block(shim_dir: &Path) -> String {
    let quoted = shell_single_quote(&shim_dir.display().to_string());
    format!("{PATH_BLOCK_START}\nexport PATH={quoted}:\"$PATH\"\n{PATH_BLOCK_END}\n")
}

/// 仅在用户显式指定 `rc_file` 时幂等写入/更新 PATH marker 块。
///
/// # Errors
/// 读写 rc 文件失败。
pub fn apply_path_block(rc_file: &Path, shim_dir: &Path) -> Result<(), CliError> {
    let existing = match std::fs::read_to_string(rc_file) {
        Ok(text) => text,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(err) => {
            return Err(CliError::Local(format!(
                "read rc file {} failed: {err}",
                rc_file.display()
            )));
        }
    };
    let cleaned = strip_path_block(&existing);
    let block = format_path_block(shim_dir);
    let mut updated = cleaned;
    if !updated.is_empty() && !updated.ends_with('\n') {
        updated.push('\n');
    }
    updated.push_str(&block);
    if let Some(parent) = rc_file.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|err| CliError::Local(format!("create rc parent dir failed: {err}")))?;
    }
    write_atomic_mode(rc_file, updated.as_bytes(), 0o644)
}

/// 从显式指定 `rc_file` 移除 PATH marker 块（保留其他所有内容不变）。
///
/// # Errors
/// 读写 rc 文件失败。
pub fn remove_path_block(rc_file: &Path) -> Result<bool, CliError> {
    let existing = match std::fs::read_to_string(rc_file) {
        Ok(text) => text,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(err) => {
            return Err(CliError::Local(format!(
                "read rc file {} failed: {err}",
                rc_file.display()
            )));
        }
    };
    let cleaned = strip_path_block(&existing);
    if cleaned == existing {
        return Ok(false);
    }
    write_atomic_mode(rc_file, cleaned.as_bytes(), 0o644)?;
    Ok(true)
}

fn strip_path_block(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut skipping = false;
    for line in text.split_inclusive('\n') {
        let trimmed = line.trim();
        if trimmed == PATH_BLOCK_START {
            skipping = true;
            continue;
        }
        if skipping {
            if trimmed == PATH_BLOCK_END {
                skipping = false;
            }
            continue;
        }
        out.push_str(line);
    }
    out
}

/// 运行临时 launch wrapper：保留全部参数、cwd、用户环境变量，仅注入代理环境变量并返回子进程真实退出码。
///
/// # Errors
/// 无法执行子进程（如未找到或权限不足）。
pub fn run_launch_wrapper(
    executable: &str,
    args: &[String],
    proxy_url: &str,
    ca_cert_path: Option<&Path>,
    agent_label: Option<&str>,
) -> Result<i32, CliError> {
    let mut cmd = Command::new(executable);
    cmd.args(args);
    for key in [
        "HTTP_PROXY",
        "HTTPS_PROXY",
        "ALL_PROXY",
        "http_proxy",
        "https_proxy",
        "all_proxy",
    ] {
        cmd.env(key, proxy_url);
    }
    cmd.env("NO_PROXY", "127.0.0.1,localhost,::1");
    cmd.env("no_proxy", "127.0.0.1,localhost,::1");
    cmd.env("QIOQIO_CLI_WRAPPER", "1");
    if let Some(label) = agent_label.filter(|s| !s.trim().is_empty()) {
        cmd.env("QIOQIO_AGENT", label);
    }
    if let Some(ca_path) = ca_cert_path
        && ca_path.exists()
    {
        cmd.env("SSL_CERT_FILE", ca_path);
        cmd.env("NODE_EXTRA_CA_CERTS", ca_path);
    }
    let status = cmd
        .status()
        .map_err(|err| CliError::Local(format!("failed to execute {executable}: {err}")))?;
    if let Some(code) = status.code() {
        return Ok(code);
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        if let Some(sig) = status.signal() {
            return Ok(128 + sig);
        }
    }
    Ok(1)
}

fn write_atomic_executable(path: &Path, bytes: &[u8]) -> Result<(), CliError> {
    write_atomic_mode(path, bytes, 0o755)
}

fn write_atomic_mode(path: &Path, bytes: &[u8], mode: u32) -> Result<(), CliError> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;

    let dir = path
        .parent()
        .ok_or_else(|| CliError::Local("path has no parent directory".into()))?;
    std::fs::create_dir_all(dir)
        .map_err(|err| CliError::Local(format!("create parent dir failed: {err}")))?;
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| CliError::Local("path has no file name".into()))?;
    let tmp = dir.join(format!(".{name}.tmp-{}", std::process::id()));
    {
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(mode)
            .open(&tmp)
            .map_err(|err| CliError::Local(format!("open temp file failed: {err}")))?;
        f.write_all(bytes)
            .map_err(|err| CliError::Local(format!("write temp file failed: {err}")))?;
        f.sync_all()
            .map_err(|err| CliError::Local(format!("sync temp file failed: {err}")))?;
    }
    std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(mode))
        .map_err(|err| CliError::Local(format!("chmod temp file failed: {err}")))?;
    std::fs::rename(&tmp, path)
        .map_err(|err| CliError::Local(format!("rename {} failed: {err}", path.display())))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(prefix: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "qioqio-cli-{prefix}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn shim_refuses_to_overwrite_non_qioqio_binary() {
        let root = temp_dir("conflict");
        let shim_dir = root.join("shims");
        std::fs::create_dir_all(&shim_dir).unwrap();
        let existing = shim_dir.join("claude");
        std::fs::write(&existing, "#!/bin/sh\necho user custom binary\n").unwrap();
        std::fs::set_permissions(&existing, std::fs::Permissions::from_mode(0o755)).unwrap();

        let err = install_shims(&shim_dir, &["claude".into()], 18080, None).unwrap_err();
        assert!(matches!(err, CliError::Local(_)));
        assert!(
            std::fs::read_to_string(&existing)
                .unwrap()
                .contains("user custom binary")
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn installed_shim_preserves_args_cwd_env_and_exit_code() {
        let root = temp_dir("exec");
        let shim_dir = root.join("shims");
        let real_dir = root.join("real");
        let work_dir = root.join("workdir");
        std::fs::create_dir_all(&real_dir).unwrap();
        std::fs::create_dir_all(&work_dir).unwrap();
        let out_file = work_dir.join("captured.txt");

        // 模拟真实 `claude` 二进制：打印 cwd、各参数与关键环境变量，并以非零状态码 42 退出。
        let real_bin = real_dir.join("claude");
        std::fs::write(
            &real_bin,
            format!(
                "#!/bin/sh\nset -eu\n{{\n  printf 'PWD=%s\\n' \"$(pwd -P)\"\n  printf 'USER_ENV=%s\\n' \"${{MY_USER_ENV:-}}\"\n  printf 'HTTP_PROXY=%s\\n' \"${{HTTP_PROXY:-}}\"\n  printf 'AGENT=%s\\n' \"${{QIOQIO_AGENT:-}}\"\n  printf 'ARGC=%s\\n' \"$#\"\n  for a in \"$@\"; do\n    printf 'ARG=[%s]\\n' \"$a\"\n  done\n}} > {}\nexit 42\n",
                shell_single_quote(&out_file.display().to_string())
            ),
        )
        .unwrap();
        std::fs::set_permissions(&real_bin, std::fs::Permissions::from_mode(0o755)).unwrap();

        install_shims(&shim_dir, &["claude".into()], 19191, None).unwrap();
        let combined_path = format!(
            "{}:{}:/usr/bin:/bin",
            shim_dir.display(),
            real_dir.display()
        );
        let status = status_with_path(&shim_dir, &["claude".into()], 19191, &combined_path);
        assert!(status.in_path);
        assert!(status.tools[0].installed);
        assert_eq!(
            status.tools[0].real_binary.as_deref(),
            Some(real_bin.to_string_lossy().as_ref())
        );

        let child_status = Command::new(shim_dir.join("claude"))
            .current_dir(&work_dir)
            .env("PATH", &combined_path)
            .env("MY_USER_ENV", "keep-me")
            .args(["--prompt", "hello world with spaces", "--flag=v"])
            .status()
            .unwrap();
        assert_eq!(child_status.code(), Some(42));

        let captured = std::fs::read_to_string(&out_file).unwrap();
        let canon_work = std::fs::canonicalize(&work_dir).unwrap();
        assert!(captured.contains(&format!("PWD={}", canon_work.display())));
        assert!(captured.contains("USER_ENV=keep-me"));
        assert!(captured.contains("HTTP_PROXY=http://127.0.0.1:19191"));
        assert!(captured.contains("AGENT=claude"));
        assert!(captured.contains("ARGC=3"));
        assert!(captured.contains("ARG=[hello world with spaces]"));
        assert!(captured.contains("ARG=[--flag=v]"));

        // 卸载后清理干净
        let removed = uninstall_shims(&shim_dir, &["claude".into()]).unwrap();
        assert_eq!(removed, vec!["claude"]);
        assert!(!shim_dir.join("claude").exists());

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn launch_wrapper_and_rc_block_preserve_user_state() {
        let root = temp_dir("launch-rc");
        let work_dir = root.join("work");
        std::fs::create_dir_all(&work_dir).unwrap();
        let out = work_dir.join("launch_out.txt");

        let code = run_launch_wrapper(
            "/bin/sh",
            &[
                "-c".into(),
                format!(
                    "printf '%s|%s|%s' \"$HTTP_PROXY\" \"${{USER_KEY:-}}\" \"$1\" > {}; exit 7",
                    shell_single_quote(&out.display().to_string())
                ),
                "ignored-arg0".into(),
                "two words arg".into(),
            ],
            "http://127.0.0.1:18080",
            None,
            Some("custom"),
        )
        .unwrap();
        assert_eq!(code, 7);
        let text = std::fs::read_to_string(&out).unwrap();
        assert_eq!(text, "http://127.0.0.1:18080||two words arg");

        // rc block 可逆写入与清理
        let rc = root.join("zshrc");
        std::fs::write(&rc, "export FOO=bar\n").unwrap();
        apply_path_block(&rc, &root.join("bin")).unwrap();
        let with_block = std::fs::read_to_string(&rc).unwrap();
        assert!(with_block.contains("export FOO=bar"));
        assert!(with_block.contains(PATH_BLOCK_START));
        assert!(remove_path_block(&rc).unwrap());
        assert_eq!(std::fs::read_to_string(&rc).unwrap(), "export FOO=bar\n");

        let _ = std::fs::remove_dir_all(&root);
    }
}
