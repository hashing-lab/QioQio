//! QioQio 本地内置工具（第一批与第二批）：
//! - 文件系统：`qioqio.fs.list_dir` / `find_files` / `read_file` / `search` / `edit_file` / `write_file`
//! - Git 只读：`qioqio.git.status` / `diff` / `log`
//! - 受控命令：`qioqio.shell.exec`
//! - 剪贴板：`qioqio.clipboard.read` / `write`
//! - 本地回环联调：`qioqio.http.local_request`
//!
//! 安全边界：
//! - 所有文件、Git 与 Shell 工具均强制校验工作区白名单（空配置一律 fail-closed）；
//! - 禁止访问敏感凭证路径（`.ssh` / `.env` / 私钥 / QioQio 控制令牌等）；
//! - `qioqio.http.local_request` 仅允许 loopback 地址，禁用代理与重定向，并封禁 QioQio 控制端口。

use std::collections::{BTreeMap, VecDeque};
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicU16, AtomicU64, Ordering};
use std::time::Duration;

use regex::RegexBuilder;
use serde_json::{Value, json};
#[cfg(target_os = "macos")]
use tokio::io::AsyncWriteExt;
use tokio::process::Command;
use tokio::sync::watch;

use crate::approvals::summarize_args;
use crate::capabilities::CapabilityStore;
use crate::tool_runtime::{ToolContext, ToolFuture, ToolHandler};

const MAX_READ_FILE_BYTES_CAP: usize = 64_000;
const DEFAULT_READ_FILE_BYTES: usize = 48_000;
const MAX_READABLE_FILE_SIZE: u64 = 10 * 1024 * 1024;
const MAX_SEARCH_FILE_SIZE: u64 = 2 * 1024 * 1024;
const MAX_WALK_VISITS: usize = 20_000;
const MAX_SHELL_STREAM_BYTES: usize = 32 * 1024;
const MAX_GIT_DIFF_BYTES: usize = 56 * 1024;
#[cfg(target_os = "macos")]
const MAX_CLIPBOARD_WRITE_BYTES: usize = 256 * 1024;
const MAX_LOCAL_HTTP_BODY_BYTES: usize = 48 * 1024;
const MAX_APPROVAL_PREVIEW_CHARS: usize = 1_350;

static TEMP_FILE_SEQ: AtomicU64 = AtomicU64::new(1);

/// 将所有 Batch 1 & Batch 2 本地内置工具注册到 `ToolRuntime` Handler 注册表。
pub(crate) fn register_local_tool_handlers<F>(
    mut insert_fn: F,
    capabilities: Arc<CapabilityStore>,
    blocked_control_port: Arc<AtomicU16>,
) where
    F: FnMut(String, Arc<dyn ToolHandler>),
{
    insert_fn(
        "qioqio.fs.list_dir".into(),
        Arc::new(FsListDirHandler {
            capabilities: Arc::clone(&capabilities),
        }),
    );
    insert_fn(
        "qioqio.fs.find_files".into(),
        Arc::new(FsFindFilesHandler {
            capabilities: Arc::clone(&capabilities),
        }),
    );
    insert_fn(
        "qioqio.fs.read_file".into(),
        Arc::new(FsReadFileHandler {
            capabilities: Arc::clone(&capabilities),
        }),
    );
    insert_fn(
        "qioqio.fs.search".into(),
        Arc::new(FsSearchHandler {
            capabilities: Arc::clone(&capabilities),
        }),
    );
    insert_fn(
        "qioqio.fs.edit_file".into(),
        Arc::new(FsEditFileHandler {
            capabilities: Arc::clone(&capabilities),
        }),
    );
    insert_fn(
        "qioqio.fs.write_file".into(),
        Arc::new(FsWriteFileHandler {
            capabilities: Arc::clone(&capabilities),
        }),
    );
    insert_fn(
        "qioqio.git.status".into(),
        Arc::new(GitStatusHandler {
            capabilities: Arc::clone(&capabilities),
        }),
    );
    insert_fn(
        "qioqio.git.diff".into(),
        Arc::new(GitDiffHandler {
            capabilities: Arc::clone(&capabilities),
        }),
    );
    insert_fn(
        "qioqio.git.log".into(),
        Arc::new(GitLogHandler {
            capabilities: Arc::clone(&capabilities),
        }),
    );
    insert_fn(
        "qioqio.shell.exec".into(),
        Arc::new(ShellExecHandler { capabilities }),
    );
    insert_fn(
        "qioqio.clipboard.read".into(),
        Arc::new(ClipboardReadHandler),
    );
    insert_fn(
        "qioqio.clipboard.write".into(),
        Arc::new(ClipboardWriteHandler),
    );
    insert_fn(
        "qioqio.http.local_request".into(),
        Arc::new(HttpLocalRequestHandler {
            blocked_control_port,
        }),
    );
}

/// 为审批请求生成可读摘要（对 `fs.edit_file` / `fs.write_file` / `shell.exec` / `http.local_request` 展示上下文预览）。
#[must_use]
pub fn format_approval_summary(tool_name: &str, args: &Value, _roots: &[String]) -> String {
    let text = match tool_name {
        "qioqio.fs.edit_file" => {
            let path = args.get("path").and_then(Value::as_str).unwrap_or("(unknown)");
            let old_text = args.get("oldText").and_then(Value::as_str).unwrap_or("");
            let new_text = args.get("newText").and_then(Value::as_str).unwrap_or("");
            let replace_all = args.get("replaceAll").and_then(Value::as_bool).unwrap_or(false);
            let mut lines = vec![format!(
                "文件：{path}{}",
                if replace_all { " (全部替换)" } else { "" }
            )];
            for line in old_text.lines().take(10) {
                lines.push(format!("- {line}"));
            }
            if old_text.lines().count() > 10 {
                lines.push(format!("- ... (+{} 行)", old_text.lines().count() - 10));
            }
            for line in new_text.lines().take(10) {
                lines.push(format!("+ {line}"));
            }
            if new_text.lines().count() > 10 {
                lines.push(format!("+ ... (+{} 行)", new_text.lines().count() - 10));
            }
            lines.join("\n")
        }
        "qioqio.fs.write_file" => {
            let path = args.get("path").and_then(Value::as_str).unwrap_or("(unknown)");
            let overwrite = args.get("overwrite").and_then(Value::as_bool).unwrap_or(false);
            let content = args.get("content").and_then(Value::as_str).unwrap_or("");
            let line_count = content.lines().count();
            let snippet = truncate_chars(content, 700);
            format!(
                "写入文件：{path}\n覆盖模式：{overwrite} · 共 {line_count} 行 ({} 字节)\n---\n{snippet}",
                content.len()
            )
        }
        "qioqio.shell.exec" => {
            let cwd = args.get("cwd").and_then(Value::as_str).unwrap_or("(默认工作区)");
            let cmd = args.get("command").and_then(Value::as_str).unwrap_or("");
            format!("目录：{cwd}\n$ {cmd}")
        }
        "qioqio.http.local_request" => {
            let method = args.get("method").and_then(Value::as_str).unwrap_or("GET");
            let url = args.get("url").and_then(Value::as_str).unwrap_or("");
            let body = args.get("body").and_then(Value::as_str).unwrap_or("");
            if body.is_empty() {
                format!("{method} {url}")
            } else {
                format!("{method} {url}\nBody:\n{}", truncate_chars(body, 500))
            }
        }
        "qioqio.clipboard.write" => {
            let content = args.get("content").and_then(Value::as_str).unwrap_or("");
            format!("写入剪贴板（{} 字符）：\n{}", content.chars().count(), truncate_chars(content, 600))
        }
        _ => return summarize_args(args),
    };
    truncate_chars(&text, MAX_APPROVAL_PREVIEW_CHARS)
}

fn truncate_chars(input: &str, max_chars: usize) -> String {
    let count = input.chars().count();
    if count <= max_chars {
        return input.to_string();
    }
    let mut out: String = input.chars().take(max_chars).collect();
    out.push_str("\n... (已截断)");
    out
}

fn truncate_utf8_bytes(input: &str, max_bytes: usize) -> (String, bool) {
    if input.len() <= max_bytes {
        return (input.to_string(), false);
    }
    let mut end = max_bytes;
    while end > 0 && !input.is_char_boundary(end) {
        end -= 1;
    }
    (input[..end].to_string(), true)
}

pub(crate) fn effective_roots(capabilities: &CapabilityStore, ctx: &ToolContext) -> Vec<String> {
    let mut roots = Vec::new();
    if let Some(ref default_ws) = ctx.default_workspace {
        let trimmed = default_ws.trim();
        if !trimmed.is_empty() {
            roots.push(trimmed.to_string());
        }
    }
    for extra in &ctx.extra_workspace_roots {
        if !extra.is_empty() && !roots.contains(extra) {
            roots.push(extra.clone());
        }
    }
    for root in capabilities.workspace_roots() {
        if !root.is_empty() && !roots.contains(&root) {
            roots.push(root);
        }
    }
    roots
}

/// 唤起系统原生目录选择器并返回选中的目录路径（用户取消返回 `Ok(None)`）。
///
/// # Errors
/// 无法启动或解析目录选择器返回时返回错误。
pub(crate) fn pick_workspace_directory_native(prompt: Option<&str>) -> Result<Option<String>, String> {
    #[cfg(target_os = "macos")]
    {
        let label = prompt
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("选择当前对话允许 QioQio 访问的工作目录")
            .replace(['\r', '\n'], " ")
            .replace('\\', "\\\\")
            .replace('"', "\\\"");
        let script = format!(
            "try\nPOSIX path of (choose folder with prompt \"{label}\")\non error number -128\nreturn \"__QIO_CANCELLED__\"\nend try"
        );
        let output = std::process::Command::new("/usr/bin/osascript")
            .args(["-e", &script])
            .output()
            .map_err(|e| format!("无法打开目录选择器：{e}"))?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
            return Err(if stderr.is_empty() {
                "目录选择器调用失败".to_string()
            } else {
                stderr
            });
        }
        let text = String::from_utf8_lossy(&output.stdout).trim().to_string();
        if text.is_empty() || text == "__QIO_CANCELLED__" {
            return Ok(None);
        }
        let clean = text.trim_end_matches('/');
        Ok(Some(if clean.is_empty() {
            "/".to_string()
        } else {
            clean.to_string()
        }))
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = prompt;
        Ok(None)
    }
}

fn expand_tilde_path(raw: &str) -> PathBuf {
    let trimmed = raw.trim();
    if trimmed == "~"
        && let Some(home) = std::env::var_os("HOME").filter(|s| !s.is_empty())
    {
        return PathBuf::from(home);
    }
    if let Some(rest) = trimmed.strip_prefix("~/")
        && let Some(home) = std::env::var_os("HOME").filter(|s| !s.is_empty())
    {
        return PathBuf::from(home).join(rest);
    }
    PathBuf::from(trimmed)
}

pub(crate) fn is_forbidden_grant_root(path: &Path) -> bool {
    if is_sensitive_path(path) {
        return true;
    }
    let norm = path.to_string_lossy();
    let trimmed = if norm == "/" {
        "/"
    } else {
        norm.trim_end_matches('/')
    };
    if let Some(home) = std::env::var_os("HOME").filter(|s| !s.is_empty()) {
        let home_path = PathBuf::from(home);
        let home_canon = std::fs::canonicalize(&home_path).unwrap_or(home_path);
        let home_str = home_canon.to_string_lossy();
        let home_trimmed = if home_str == "/" {
            "/"
        } else {
            home_str.trim_end_matches('/')
        };
        if trimmed == home_trimmed {
            return true;
        }
    }
    matches!(
        trimmed,
        "" | "/"
            | "/System"
            | "/Library"
            | "/usr"
            | "/bin"
            | "/sbin"
            | "/etc"
            | "/private"
            | "/private/etc"
            | "/private/var"
            | "/var"
            | "/dev"
            | "/proc"
    )
}

#[derive(Debug, Clone)]
pub(crate) struct WorkspaceGrantRequest {
    pub target_path: PathBuf,
    pub grant_root: PathBuf,
    pub display_name: String,
}

fn nearest_existing_ancestor(mut path: &Path) -> Result<PathBuf, String> {
    while !path.exists() {
        let Some(name) = path.file_name() else {
            return Err(format!("找不到有效父目录 '{}'", path.display()));
        };
        let part = name.to_string_lossy();
        if part == ".." || part == "." {
            return Err("路径包含非法相对组件".to_string());
        }
        path = path
            .parent()
            .ok_or_else(|| format!("路径 '{}' 找不到父目录", path.display()))?;
    }
    Ok(path.to_path_buf())
}

fn infer_grant_root(target: &Path) -> PathBuf {
    let base_dir = if target.is_dir() {
        target.to_path_buf()
    } else {
        target.parent().unwrap_or(target).to_path_buf()
    };
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let mut cur = base_dir.clone();
    for _ in 0..6 {
        if let Some(ref h) = home
            && &cur == h
        {
            break;
        }
        if is_forbidden_grant_root(&cur) {
            break;
        }
        if cur.join(".git").exists() {
            return cur;
        }
        let Some(parent) = cur.parent() else {
            break;
        };
        cur = parent.to_path_buf();
    }
    base_dir
}

pub(crate) fn detect_missing_workspace_grant(
    tool_name: &str,
    args: &Value,
    roots: &[String],
) -> Result<Option<WorkspaceGrantRequest>, String> {
    let raw_target: Option<&str> = match tool_name {
        "qioqio.fs.list_dir"
        | "qioqio.fs.find_files"
        | "qioqio.fs.read_file"
        | "qioqio.fs.search"
        | "qioqio.fs.edit_file"
        | "qioqio.fs.write_file" => args.get("path").and_then(Value::as_str),
        "qioqio.git.status" | "qioqio.git.diff" | "qioqio.git.log" => args
            .get("path")
            .and_then(Value::as_str)
            .or_else(|| args.get("repoPath").and_then(Value::as_str)),
        "qioqio.shell.exec" => args.get("cwd").and_then(Value::as_str),
        "qioqio.schedule.manage" => {
            let root = args
                .get("projectRoot")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());
            if root.is_none() {
                return Ok(None);
            }
            root
        }
        _ => return Ok(None),
    };

    let requested = raw_target.map(str::trim).filter(|s| !s.is_empty());
    let Some(raw) = requested else {
        if roots.is_empty() {
            return Err(
                "workspace_required: 尚未选择当前对话的工作目录，请先点击「选择工作目录」授权文件夹"
                    .to_string(),
            );
        }
        return Ok(None);
    };

    if raw.contains('\0') {
        return Err("路径包含非法空字符".to_string());
    }

    let expanded = expand_tilde_path(raw);
    if !expanded.is_absolute() {
        if roots.is_empty() {
            return Err(
                "workspace_required: 尚未选择当前对话的工作目录，请先点击「选择工作目录」授权文件夹"
                    .to_string(),
            );
        }
        return Ok(None);
    }

    if is_sensitive_path(&expanded) {
        return Err(format!("安全策略禁止访问敏感路径 '{}'", expanded.display()));
    }
    if expanded
        .components()
        .any(|c| matches!(c, Component::ParentDir))
    {
        return Err("路径不允许包含 '..'".to_string());
    }

    let canon_target = if expanded.exists() || fs::symlink_metadata(&expanded).is_ok() {
        fs::canonicalize(&expanded)
            .map_err(|e| format!("无法访问路径 '{}': {e}", expanded.display()))?
    } else if tool_name == "qioqio.fs.write_file" {
        let ancestor = nearest_existing_ancestor(&expanded)?;
        fs::canonicalize(&ancestor)
            .map_err(|e| format!("无法校验父目录 '{}': {e}", ancestor.display()))?
    } else {
        return Ok(None);
    };

    if is_sensitive_path(&canon_target) {
        return Err(format!("安全策略禁止访问敏感路径 '{}'", canon_target.display()));
    }

    let canon_roots: Vec<PathBuf> = roots
        .iter()
        .filter_map(|r| {
            let clean = r.trim();
            if clean.is_empty() || clean.contains('\0') {
                return None;
            }
            fs::canonicalize(clean).ok().filter(|p| p.is_dir())
        })
        .collect();

    if canon_roots.iter().any(|root| canon_target.starts_with(root)) {
        return Ok(None);
    }

    let grant_root = infer_grant_root(&canon_target);
    if is_forbidden_grant_root(&grant_root) {
        return Err(format!(
            "安全限制：不允许授权系统目录或敏感目录 '{}'",
            grant_root.display()
        ));
    }
    let display_name = grant_root
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| grant_root.display().to_string());

    Ok(Some(WorkspaceGrantRequest {
        target_path: canon_target,
        grant_root,
        display_name,
    }))
}

fn canonicalize_roots(roots: &[String]) -> Result<Vec<PathBuf>, String> {
    if roots.is_empty() {
        return Err(
            "尚未配置工作区白名单目录，请在 QioQio「能力中心 → 使用策略」中添加允许访问的目录"
                .to_string(),
        );
    }
    let mut out = Vec::new();
    for raw in roots {
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed.contains('\0') {
            continue;
        }
        if let Ok(canon) = fs::canonicalize(trimmed)
            && canon.is_dir()
            && !out.contains(&canon)
        {
            out.push(canon);
        }
    }
    if out.is_empty() {
        return Err(
            "工作区白名单目录不存在或不可访问，请在「能力中心 → 使用策略」重新配置有效目录"
                .to_string(),
        );
    }
    Ok(out)
}

/// 校验并解析目标路径是否严格位于工作区白名单根目录之内（禁止目录穿越与软链逃逸）。
pub(crate) fn resolve_allowed_path(
    raw_path: Option<&str>,
    roots: &[String],
    must_exist: bool,
) -> Result<(PathBuf, PathBuf), String> {
    let canon_roots = canonicalize_roots(roots)?;
    let requested = raw_path.map(str::trim).filter(|s| !s.is_empty());
    let Some(raw) = requested else {
        let first = canon_roots[0].clone();
        return Ok((first.clone(), first));
    };
    if raw.contains('\0') {
        return Err("路径包含非法空字符".to_string());
    }

    let raw_path_buf = expand_tilde_path(raw);
    let candidate = if raw_path_buf.is_absolute() {
        raw_path_buf
    } else {
        canon_roots[0].join(raw_path_buf)
    };

    if must_exist {
        let canon = fs::canonicalize(&candidate)
            .map_err(|e| format!("无法访问路径 '{}': {e}", candidate.display()))?;
        for root in &canon_roots {
            if canon.starts_with(root) {
                return Ok((canon, root.clone()));
            }
        }
        return Err(format!(
            "访问被拒绝：路径 '{}' 不在工作区白名单目录内",
            candidate.display()
        ));
    }

    // `must_exist == false`：若目标已存在，直接规范化校验；否则向上找到最近存在的祖先目录校验真实规范路径 + 余下无 `..`
    if candidate.exists() || fs::symlink_metadata(&candidate).is_ok() {
        let canon = fs::canonicalize(&candidate)
            .map_err(|e| format!("无法访问目标路径 '{}': {e}", candidate.display()))?;
        for root in &canon_roots {
            if canon.starts_with(root) {
                return Ok((canon, root.clone()));
            }
        }
        return Err(format!(
            "写入被拒绝：路径 '{}' 不在工作区白名单目录内",
            candidate.display()
        ));
    }

    let mut existing_ancestor = candidate.as_path();
    let mut tail_parts: Vec<String> = Vec::new();
    while !existing_ancestor.exists() {
        let Some(name) = existing_ancestor.file_name() else {
            return Err(format!("目标路径 '{}' 找不到有效父目录", candidate.display()));
        };
        let part = name.to_string_lossy().to_string();
        if part == ".." || part == "." {
            return Err("目标路径包含非法相对组件".to_string());
        }
        tail_parts.push(part);
        existing_ancestor = existing_ancestor
            .parent()
            .ok_or_else(|| format!("目标路径 '{}' 找不到父目录", candidate.display()))?;
    }
    for comp in candidate.components() {
        if matches!(comp, Component::ParentDir) {
            return Err("写入路径不允许包含 '..'".to_string());
        }
    }

    let canon_ancestor = fs::canonicalize(existing_ancestor)
        .map_err(|e| format!("无法校验父目录 '{}': {e}", existing_ancestor.display()))?;
    let matched_root = canon_roots
        .iter()
        .find(|r| canon_ancestor.starts_with(r))
        .cloned()
        .ok_or_else(|| {
            format!(
                "写入被拒绝：路径 '{}' 不在工作区白名单目录内",
                candidate.display()
            )
        })?;

    let mut rebuilt = canon_ancestor;
    for part in tail_parts.into_iter().rev() {
        rebuilt.push(part);
    }
    Ok((rebuilt, matched_root))
}

/// 判断路径是否为敏感凭证或受保护系统文件。
#[must_use]
pub(crate) fn is_sensitive_path(path: &Path) -> bool {
    for comp in path.components() {
        if let Component::Normal(os_name) = comp {
            let name = os_name.to_string_lossy();
            let lower = name.to_ascii_lowercase();
            if matches!(lower.as_str(), ".ssh" | ".gnupg" | ".aws" | ".kube" | "keychains") {
                return true;
            }
        }
    }
    let Some(file_name) = path.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    let lower = file_name.to_ascii_lowercase();
    if lower == ".env"
        || (lower.starts_with(".env.")
            && !matches!(
                lower.as_str(),
                ".env.example" | ".env.sample" | ".env.template"
            ))
    {
        return true;
    }
    if matches!(
        lower.as_str(),
        "id_rsa"
            | "id_ed25519"
            | "id_ecdsa"
            | "id_dsa"
            | ".npmrc"
            | ".netrc"
            | ".pypirc"
            | "credentials.json"
            | "control-api-token"
            | "ca-key.pem"
    ) {
        return true;
    }
    if lower.starts_with("service-account") && lower.ends_with(".json") {
        return true;
    }
    if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
        let ext_lower = ext.to_ascii_lowercase();
        if matches!(
            ext_lower.as_str(),
            "pem" | "key" | "p12" | "pfx" | "jks" | "kdbx"
        ) {
            return true;
        }
    }
    false
}

fn is_ignored_dir_name(name: &str) -> bool {
    matches!(
        name,
        ".git" | "node_modules" | "target" | "dist" | ".next" | ".turbo" | ".venv" | "__pycache__"
    )
}

fn relative_display(path: &Path, base: &Path) -> String {
    path.strip_prefix(base)
        .ok()
        .map(|rel| {
            let s = rel.to_string_lossy().replace('\\', "/");
            if s.is_empty() { ".".to_string() } else { s }
        })
        .unwrap_or_else(|| path.to_string_lossy().to_string())
}

fn glob_to_regex(pattern: &str) -> Result<regex::Regex, String> {
    let clean = pattern.trim().replace('\\', "/");
    if clean.is_empty() {
        return Err("glob pattern cannot be empty".to_string());
    }
    let chars: Vec<char> = clean.chars().collect();
    let mut re = String::from("^");
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '*' {
            if i + 1 < chars.len() && chars[i + 1] == '*' {
                if i + 2 < chars.len() && chars[i + 2] == '/' {
                    re.push_str("(?:.*/)?");
                    i += 3;
                } else {
                    re.push_str(".*");
                    i += 2;
                }
            } else {
                re.push_str("[^/]*");
                i += 1;
            }
        } else if chars[i] == '?' {
            re.push_str("[^/]");
            i += 1;
        } else {
            let ch = chars[i];
            if "\\^$.|+()[]{}".contains(ch) {
                re.push('\\');
            }
            re.push(ch);
            i += 1;
        }
    }
    re.push('$');
    RegexBuilder::new(&re)
        .size_limit(2 * 1024 * 1024)
        .build()
        .map_err(|e| format!("无效 glob 模式 '{pattern}': {e}"))
}

fn atomic_write_file(target: &Path, bytes: &[u8]) -> Result<(), String> {
    let parent = target
        .parent()
        .ok_or_else(|| format!("目标路径 '{}' 缺少父目录", target.display()))?;
    let seq = TEMP_FILE_SEQ.fetch_add(1, Ordering::Relaxed);
    let file_name = target
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("qioqio");
    let tmp_path = parent.join(format!(".{file_name}.qioqio-tmp-{}-{seq}", std::process::id()));
    fs::write(&tmp_path, bytes)
        .map_err(|e| format!("写入临时文件 '{}' 失败: {e}", tmp_path.display()))?;
    if let Err(err) = fs::rename(&tmp_path, target) {
        let _ = fs::remove_file(&tmp_path);
        return Err(format!("原子替换目标文件 '{}' 失败: {err}", target.display()));
    }
    Ok(())
}

async fn read_pipe_bounded(pipe: Option<impl tokio::io::AsyncRead + Unpin>, cap: usize) -> Vec<u8> {
    use tokio::io::AsyncReadExt;
    let Some(mut p) = pipe else {
        return Vec::new();
    };
    let mut out = Vec::with_capacity(cap.min(8192));
    let mut buf = [0u8; 4096];
    loop {
        match p.read(&mut buf).await {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                if out.len() < cap {
                    let take = n.min(cap - out.len());
                    out.extend_from_slice(&buf[..take]);
                }
            }
        }
    }
    out
}

async fn run_command_cancellable(
    mut cmd: Command,
    timeout: Duration,
    mut cancel_rx: watch::Receiver<bool>,
) -> Result<std::process::Output, String> {
    cmd.kill_on_drop(true);
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("启动子进程失败: {e}"))?;

    let cap = MAX_SHELL_STREAM_BYTES.saturating_add(1);
    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();
    let wait_fut = async {
        let (stdout, stderr, status) = tokio::join!(
            read_pipe_bounded(stdout_pipe, cap),
            read_pipe_bounded(stderr_pipe, cap),
            child.wait()
        );
        status.map(|status| std::process::Output {
            status,
            stdout,
            stderr,
        })
    };
    tokio::pin!(wait_fut);

    tokio::select! {
        res = &mut wait_fut => res.map_err(|e| format!("等待子进程结束失败: {e}")),
        () = tokio::time::sleep(timeout) => {
            Err(format!("命令执行超时（{} ms）", timeout.as_millis()))
        }
        _ = async {
            loop {
                if *cancel_rx.borrow() {
                    break;
                }
                if cancel_rx.changed().await.is_err() {
                    std::future::pending::<()>().await;
                }
            }
        } => {
            Err("命令执行已被取消".to_string())
        }
    }
}

// ---------- Batch 1: FS Read-Only Tools ----------

struct FsListDirHandler {
    capabilities: Arc<CapabilityStore>,
}

impl ToolHandler for FsListDirHandler {
    fn call(&self, args: Value, ctx: ToolContext) -> ToolFuture<'_> {
        let roots = effective_roots(&self.capabilities, &ctx);
        let default_ws = ctx.default_workspace.clone();
        Box::pin(async move {
            tokio::task::spawn_blocking(move || fs_list_dir_impl(&args, &roots, default_ws.as_deref()))
                .await
                .map_err(|e| format!("list_dir task failed: {e}"))?
        })
    }
}

fn fs_list_dir_impl(
    args: &Value,
    roots: &[String],
    default_workspace: Option<&str>,
) -> Result<Value, String> {
    let raw_path = args.get("path").and_then(Value::as_str).map(str::trim);
    let max_depth = usize::try_from(args.get("maxDepth").and_then(Value::as_u64).unwrap_or(2))
        .unwrap_or(2)
        .clamp(1, 5);
    let max_entries = usize::try_from(args.get("maxEntries").and_then(Value::as_u64).unwrap_or(200))
        .unwrap_or(200)
        .clamp(1, 500);
    let include_hidden = args.get("includeHidden").and_then(Value::as_bool).unwrap_or(false);

    let effective_raw = if raw_path.is_none_or(str::is_empty) {
        if let Some(ws) = default_workspace.map(str::trim).filter(|s| !s.is_empty()) {
            Some(ws)
        } else {
            let canon_roots = canonicalize_roots(roots)?;
            if canon_roots.len() > 1 {
                let root_entries: Vec<Value> = canon_roots
                    .iter()
                    .map(|r| {
                        json!({
                            "name": r.file_name().and_then(|n| n.to_str()).unwrap_or("/"),
                            "path": r.to_string_lossy(),
                            "kind": "dir",
                            "depth": 0,
                        })
                    })
                    .collect();
                return Ok(json!({
                    "workspaceRoots": canon_roots.iter().map(|p| p.to_string_lossy().to_string()).collect::<Vec<_>>(),
                    "entries": root_entries,
                    "truncated": false,
                }));
            }
            None
        }
    } else {
        raw_path
    };

    let (target, root) = resolve_allowed_path(effective_raw, roots, true)?;
    if !target.is_dir() {
        return Err(format!("目标路径 '{}' 不是目录", target.display()));
    }
    if is_sensitive_path(&target) {
        return Err("拒绝访问敏感目录".to_string());
    }

    let mut entries = Vec::new();
    let mut queue = VecDeque::new();
    queue.push_back((target.clone(), 0usize));
    let mut truncated = false;

    while let Some((dir, depth)) = queue.pop_front() {
        if depth >= max_depth {
            continue;
        }
        let Ok(read_dir) = fs::read_dir(&dir) else {
            continue;
        };
        let mut children: Vec<fs::DirEntry> = read_dir.filter_map(Result::ok).collect();
        children.sort_by_key(fs::DirEntry::file_name);

        for child in children {
            let name = child.file_name().to_string_lossy().to_string();
            if !include_hidden && name.starts_with('.') {
                continue;
            }
            let Ok(ft) = child.file_type() else {
                continue;
            };
            if ft.is_symlink() {
                continue;
            }
            let child_path = child.path();
            if is_sensitive_path(&child_path) {
                continue;
            }
            if ft.is_dir() && is_ignored_dir_name(&name) {
                continue;
            }
            let kind = if ft.is_dir() { "dir" } else { "file" };
            let size = if ft.is_file() {
                child.metadata().map(|m| m.len()).ok()
            } else {
                None
            };
            entries.push(json!({
                "path": relative_display(&child_path, &target),
                "absolutePath": child_path.to_string_lossy(),
                "kind": kind,
                "depth": depth + 1,
                "size": size,
            }));
            if entries.len() >= max_entries {
                truncated = true;
                break;
            }
            if ft.is_dir() && depth + 1 < max_depth {
                queue.push_back((child_path, depth + 1));
            }
        }
        if truncated {
            break;
        }
    }

    Ok(json!({
        "root": root.to_string_lossy(),
        "basePath": target.to_string_lossy(),
        "entries": entries,
        "truncated": truncated,
    }))
}

struct FsFindFilesHandler {
    capabilities: Arc<CapabilityStore>,
}

impl ToolHandler for FsFindFilesHandler {
    fn call(&self, args: Value, ctx: ToolContext) -> ToolFuture<'_> {
        let roots = effective_roots(&self.capabilities, &ctx);
        Box::pin(async move {
            tokio::task::spawn_blocking(move || fs_find_files_impl(&args, &roots))
                .await
                .map_err(|e| format!("find_files task failed: {e}"))?
        })
    }
}

fn fs_find_files_impl(args: &Value, roots: &[String]) -> Result<Value, String> {
    let pattern = args
        .get("pattern")
        .and_then(Value::as_str)
        .ok_or_else(|| "pattern is required".to_string())?;
    let raw_path = args.get("path").and_then(Value::as_str);
    let max_results = usize::try_from(args.get("maxResults").and_then(Value::as_u64).unwrap_or(100))
        .unwrap_or(100)
        .clamp(1, 500);
    let include_hidden = args.get("includeHidden").and_then(Value::as_bool).unwrap_or(false);

    let re = glob_to_regex(pattern)?;
    let basename_only = !pattern.contains('/');
    let (target, root) = resolve_allowed_path(raw_path, roots, true)?;
    if !target.is_dir() {
        return Err(format!("目标路径 '{}' 不是目录", target.display()));
    }

    let mut matches = Vec::new();
    let mut visited = 0usize;
    let mut truncated = false;
    let mut stack = vec![(target.clone(), 0usize)];

    while let Some((dir, depth)) = stack.pop() {
        if depth > 16 || visited >= MAX_WALK_VISITS || matches.len() >= max_results {
            if matches.len() >= max_results || visited >= MAX_WALK_VISITS {
                truncated = true;
            }
            continue;
        }
        let Ok(rd) = fs::read_dir(&dir) else {
            continue;
        };
        let mut children: Vec<fs::DirEntry> = rd.filter_map(Result::ok).collect();
        children.sort_by_key(fs::DirEntry::file_name);
        for child in children {
            visited += 1;
            if visited >= MAX_WALK_VISITS {
                truncated = true;
                break;
            }
            let name = child.file_name().to_string_lossy().to_string();
            if !include_hidden && name.starts_with('.') {
                continue;
            }
            let Ok(ft) = child.file_type() else {
                continue;
            };
            if ft.is_symlink() {
                continue;
            }
            let p = child.path();
            if is_sensitive_path(&p) {
                continue;
            }
            if ft.is_dir() {
                if !is_ignored_dir_name(&name) {
                    stack.push((p, depth + 1));
                }
                continue;
            }
            if ft.is_file() {
                let rel = relative_display(&p, &target);
                let hay = if basename_only { name.as_str() } else { rel.as_str() };
                if re.is_match(hay) {
                    let size = child.metadata().map(|m| m.len()).ok();
                    matches.push(json!({
                        "path": rel,
                        "absolutePath": p.to_string_lossy(),
                        "size": size,
                    }));
                    if matches.len() >= max_results {
                        truncated = true;
                        break;
                    }
                }
            }
        }
        if truncated {
            break;
        }
    }

    Ok(json!({
        "root": root.to_string_lossy(),
        "basePath": target.to_string_lossy(),
        "pattern": pattern,
        "files": matches,
        "truncated": truncated,
    }))
}

struct FsReadFileHandler {
    capabilities: Arc<CapabilityStore>,
}

impl ToolHandler for FsReadFileHandler {
    fn call(&self, args: Value, ctx: ToolContext) -> ToolFuture<'_> {
        let roots = effective_roots(&self.capabilities, &ctx);
        Box::pin(async move {
            tokio::task::spawn_blocking(move || fs_read_file_impl(&args, &roots))
                .await
                .map_err(|e| format!("read_file task failed: {e}"))?
        })
    }
}

fn fs_read_file_impl(args: &Value, roots: &[String]) -> Result<Value, String> {
    let raw_path = args
        .get("path")
        .and_then(Value::as_str)
        .ok_or_else(|| "path is required".to_string())?;
    let start_line = usize::try_from(args.get("startLine").and_then(Value::as_u64).unwrap_or(1))
        .unwrap_or(1)
        .max(1);
    let end_line = args
        .get("endLine")
        .and_then(Value::as_u64)
        .and_then(|v| usize::try_from(v).ok());
    let max_bytes = usize::try_from(
        args.get("maxBytes")
            .and_then(Value::as_u64)
            .unwrap_or(DEFAULT_READ_FILE_BYTES as u64),
    )
    .unwrap_or(DEFAULT_READ_FILE_BYTES)
    .clamp(256, MAX_READ_FILE_BYTES_CAP);

    let (target, root) = resolve_allowed_path(Some(raw_path), roots, true)?;
    if is_sensitive_path(&target) {
        return Err(format!("安全策略禁止读取敏感文件 '{}'", target.display()));
    }
    let meta = fs::metadata(&target).map_err(|e| format!("读取文件元数据失败: {e}"))?;
    if !meta.is_file() {
        return Err(format!("目标路径 '{}' 不是常规文件", target.display()));
    }
    if meta.len() > MAX_READABLE_FILE_SIZE {
        return Err(format!(
            "文件过大（{} 字节），超过 10 MiB 上限",
            meta.len()
        ));
    }

    let bytes = fs::read(&target).map_err(|e| format!("读取文件失败: {e}"))?;
    let probe_len = bytes.len().min(8192);
    if bytes[..probe_len].contains(&0) {
        return Err("检测到二进制文件，拒绝按文本读取".to_string());
    }
    let text = String::from_utf8(bytes)
        .map_err(|_| "文件不是有效 UTF-8 文本，拒绝按文本读取".to_string())?;

    let all_lines: Vec<&str> = text.lines().collect();
    let total_lines = all_lines.len();
    let effective_end = end_line
        .unwrap_or_else(|| start_line.saturating_add(199))
        .max(start_line)
        .min(total_lines);

    let mut out = String::new();
    let mut sliced_end = start_line.saturating_sub(1);
    let mut byte_truncated = false;
    if start_line <= total_lines {
        for (idx, line) in all_lines
            .iter()
            .enumerate()
            .skip(start_line - 1)
            .take(effective_end - start_line + 1)
        {
            let formatted = format!("{}: {}\n", idx + 1, line);
            if out.len() + formatted.len() > max_bytes {
                byte_truncated = true;
                break;
            }
            out.push_str(&formatted);
            sliced_end = idx + 1;
        }
    }

    Ok(json!({
        "root": root.to_string_lossy(),
        "path": target.to_string_lossy(),
        "totalLines": total_lines,
        "startLine": start_line,
        "endLine": sliced_end,
        "truncated": byte_truncated || effective_end < total_lines,
        "content": out,
    }))
}

struct FsSearchHandler {
    capabilities: Arc<CapabilityStore>,
}

impl ToolHandler for FsSearchHandler {
    fn call(&self, args: Value, ctx: ToolContext) -> ToolFuture<'_> {
        let roots = effective_roots(&self.capabilities, &ctx);
        Box::pin(async move {
            tokio::task::spawn_blocking(move || fs_search_impl(&args, &roots))
                .await
                .map_err(|e| format!("fs_search task failed: {e}"))?
        })
    }
}

fn fs_search_impl(args: &Value, roots: &[String]) -> Result<Value, String> {
    let query = args
        .get("query")
        .and_then(Value::as_str)
        .ok_or_else(|| "query is required".to_string())?;
    let raw_path = args.get("path").and_then(Value::as_str);
    let file_pattern = args.get("filePattern").and_then(Value::as_str);
    let is_regex = args.get("isRegex").and_then(Value::as_bool).unwrap_or(false);
    let case_sensitive = args
        .get("caseSensitive")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let max_matches = usize::try_from(args.get("maxMatches").and_then(Value::as_u64).unwrap_or(50))
        .unwrap_or(50)
        .clamp(1, 200);

    let (target, root) = resolve_allowed_path(raw_path, roots, true)?;
    let matcher_re = if is_regex {
        RegexBuilder::new(query)
            .case_insensitive(!case_sensitive)
            .size_limit(2 * 1024 * 1024)
            .build()
            .map_err(|e| format!("无效正则表达式 '{query}': {e}"))?
    } else {
        RegexBuilder::new(&regex::escape(query))
            .case_insensitive(!case_sensitive)
            .size_limit(2 * 1024 * 1024)
            .build()
            .map_err(|e| format!("构造搜索表达式失败: {e}"))?
    };

    let file_glob = file_pattern.map(glob_to_regex).transpose()?;
    let file_glob_basename = file_pattern.is_some_and(|p| !p.contains('/'));

    let mut matches = Vec::new();
    let mut visited = 0usize;
    let mut truncated = false;

    let mut files_to_scan = Vec::new();
    if target.is_file() {
        if !is_sensitive_path(&target) {
            files_to_scan.push(target.clone());
        }
    } else {
        let mut stack = vec![(target.clone(), 0usize)];
        while let Some((dir, depth)) = stack.pop() {
            if depth > 16 || visited >= MAX_WALK_VISITS {
                truncated = true;
                break;
            }
            let Ok(rd) = fs::read_dir(&dir) else {
                continue;
            };
            let mut children: Vec<fs::DirEntry> = rd.filter_map(Result::ok).collect();
            children.sort_by_key(fs::DirEntry::file_name);
            for child in children {
                visited += 1;
                if visited >= MAX_WALK_VISITS {
                    truncated = true;
                    break;
                }
                let name = child.file_name().to_string_lossy().to_string();
                if name.starts_with('.') {
                    continue;
                }
                let Ok(ft) = child.file_type() else {
                    continue;
                };
                if ft.is_symlink() {
                    continue;
                }
                let p = child.path();
                if is_sensitive_path(&p) {
                    continue;
                }
                if ft.is_dir() {
                    if !is_ignored_dir_name(&name) {
                        stack.push((p, depth + 1));
                    }
                    continue;
                }
                if ft.is_file() {
                    if let Some(ref g) = file_glob {
                        let rel = relative_display(&p, &target);
                        let hay = if file_glob_basename {
                            name.as_str()
                        } else {
                            rel.as_str()
                        };
                        if !g.is_match(hay) {
                            continue;
                        }
                    }
                    files_to_scan.push(p);
                }
            }
        }
    }

    for file in files_to_scan {
        let Ok(meta) = fs::metadata(&file) else {
            continue;
        };
        if meta.len() > MAX_SEARCH_FILE_SIZE {
            continue;
        }
        let Ok(bytes) = fs::read(&file) else {
            continue;
        };
        let probe = bytes.len().min(8192);
        if bytes[..probe].contains(&0) {
            continue;
        }
        let Ok(text) = String::from_utf8(bytes) else {
            continue;
        };
        for (idx, line) in text.lines().enumerate() {
            if matcher_re.is_match(line) {
                matches.push(json!({
                    "path": relative_display(&file, &target),
                    "absolutePath": file.to_string_lossy(),
                    "line": idx + 1,
                    "text": truncate_chars(line, 300),
                }));
                if matches.len() >= max_matches {
                    truncated = true;
                    break;
                }
            }
        }
        if matches.len() >= max_matches {
            break;
        }
    }

    Ok(json!({
        "root": root.to_string_lossy(),
        "basePath": target.to_string_lossy(),
        "matches": matches,
        "truncated": truncated,
    }))
}

// ---------- Batch 2: FS Edit & Write Tools ----------

struct FsEditFileHandler {
    capabilities: Arc<CapabilityStore>,
}

impl ToolHandler for FsEditFileHandler {
    fn call(&self, args: Value, ctx: ToolContext) -> ToolFuture<'_> {
        let roots = effective_roots(&self.capabilities, &ctx);
        Box::pin(async move {
            tokio::task::spawn_blocking(move || fs_edit_file_impl(&args, &roots))
                .await
                .map_err(|e| format!("edit_file task failed: {e}"))?
        })
    }
}

fn fs_edit_file_impl(args: &Value, roots: &[String]) -> Result<Value, String> {
    let raw_path = args
        .get("path")
        .and_then(Value::as_str)
        .ok_or_else(|| "path is required".to_string())?;
    let old_text = args
        .get("oldText")
        .and_then(Value::as_str)
        .ok_or_else(|| "oldText is required".to_string())?;
    let new_text = args
        .get("newText")
        .and_then(Value::as_str)
        .ok_or_else(|| "newText is required".to_string())?;
    let replace_all = args
        .get("replaceAll")
        .and_then(Value::as_bool)
        .unwrap_or(false);

    if old_text.is_empty() {
        return Err("oldText cannot be empty".to_string());
    }

    let (target, _root) = resolve_allowed_path(Some(raw_path), roots, true)?;
    if is_sensitive_path(&target) {
        return Err(format!("安全策略禁止修改敏感文件 '{}'", target.display()));
    }
    let meta = fs::metadata(&target).map_err(|e| format!("无法访问文件: {e}"))?;
    if !meta.is_file() {
        return Err(format!("目标 '{}' 不是文件", target.display()));
    }
    if meta.len() > MAX_READABLE_FILE_SIZE {
        return Err("文件超过 10 MiB 上限，拒绝直接编辑".to_string());
    }

    let original = fs::read_to_string(&target)
        .map_err(|e| format!("读取 UTF-8 文本失败（可能为二进制或无权限）: {e}"))?;
    let count = original.matches(old_text).count();
    if count == 0 {
        return Err("未在目标文件中找到完全匹配的 oldText".to_string());
    }
    if !replace_all && count > 1 {
        return Err(format!(
            "oldText 在文件中出现 {count} 次，请补充更多上下文或显式设置 replaceAll: true"
        ));
    }

    let updated = if replace_all {
        original.replace(old_text, new_text)
    } else {
        original.replacen(old_text, new_text, 1)
    };
    let replacements = if replace_all { count } else { 1 };
    atomic_write_file(&target, updated.as_bytes())?;

    Ok(json!({
        "path": target.to_string_lossy(),
        "replacements": replacements,
        "bytesWritten": updated.len(),
    }))
}

struct FsWriteFileHandler {
    capabilities: Arc<CapabilityStore>,
}

impl ToolHandler for FsWriteFileHandler {
    fn call(&self, args: Value, ctx: ToolContext) -> ToolFuture<'_> {
        let roots = effective_roots(&self.capabilities, &ctx);
        Box::pin(async move {
            tokio::task::spawn_blocking(move || fs_write_file_impl(&args, &roots))
                .await
                .map_err(|e| format!("write_file task failed: {e}"))?
        })
    }
}

fn fs_write_file_impl(args: &Value, roots: &[String]) -> Result<Value, String> {
    let raw_path = args
        .get("path")
        .and_then(Value::as_str)
        .ok_or_else(|| "path is required".to_string())?;
    let content = args
        .get("content")
        .and_then(Value::as_str)
        .ok_or_else(|| "content is required".to_string())?;
    let overwrite = args
        .get("overwrite")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let create_dirs = args
        .get("createDirs")
        .and_then(Value::as_bool)
        .unwrap_or(true);

    let (target, _root) = resolve_allowed_path(Some(raw_path), roots, false)?;
    if is_sensitive_path(&target) {
        return Err(format!("安全策略禁止写入敏感文件 '{}'", target.display()));
    }

    let existed = target.exists();
    if existed {
        if !overwrite {
            return Err(format!(
                "目标文件 '{}' 已存在，如需覆写请设置 overwrite: true",
                target.display()
            ));
        }
        let meta = fs::metadata(&target).map_err(|e| format!("读取目标文件状态失败: {e}"))?;
        if !meta.is_file() {
            return Err(format!("目标 '{}' 已存在且不是普通文件", target.display()));
        }
    } else if create_dirs
        && let Some(parent) = target.parent()
    {
        fs::create_dir_all(parent)
            .map_err(|e| format!("创建父目录 '{}' 失败: {e}", parent.display()))?;
    }

    atomic_write_file(&target, content.as_bytes())?;
    Ok(json!({
        "path": target.to_string_lossy(),
        "created": !existed,
        "overwritten": existed,
        "bytesWritten": content.len(),
        "lines": content.lines().count(),
    }))
}

// ---------- Batch 1: Git Read-Only Tools ----------

fn resolve_git_repo_path(raw_path: Option<&str>, roots: &[String]) -> Result<PathBuf, String> {
    let (target, _) = resolve_allowed_path(raw_path, roots, true)?;
    if is_sensitive_path(&target) {
        return Err("拒绝访问敏感目录".to_string());
    }
    if target.is_file() {
        Ok(target.parent().map_or(target.clone(), Path::to_path_buf))
    } else {
        Ok(target)
    }
}

fn validate_git_rel_file_path(raw: Option<&str>) -> Result<Option<String>, String> {
    let Some(p) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    if p.contains('\0') || p.starts_with('-') {
        return Err("非法 filePath 参数".to_string());
    }
    let path = Path::new(p);
    if path.is_absolute()
        || path
            .components()
            .any(|c| matches!(c, Component::ParentDir))
    {
        return Err("filePath 必须为仓库内相对路径且不能包含 '..'".to_string());
    }
    if is_sensitive_path(path) {
        return Err("拒绝查询敏感文件".to_string());
    }
    Ok(Some(p.to_string()))
}

struct GitStatusHandler {
    capabilities: Arc<CapabilityStore>,
}

impl ToolHandler for GitStatusHandler {
    fn call(&self, args: Value, ctx: ToolContext) -> ToolFuture<'_> {
        let roots = effective_roots(&self.capabilities, &ctx);
        Box::pin(async move {
            let repo = resolve_git_repo_path(args.get("path").and_then(Value::as_str), &roots)?;
            let mut cmd = Command::new("git");
            cmd.arg("-C")
                .arg(&repo)
                .args(["status", "--porcelain=v1", "-b"])
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
            let out = run_command_cancellable(cmd, Duration::from_secs(10), ctx.cancel_rx).await?;
            if !out.status.success() {
                let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
                return Err(if stderr.is_empty() {
                    "git status 执行失败".to_string()
                } else {
                    stderr
                });
            }
            let stdout = String::from_utf8_lossy(&out.stdout).to_string();
            let mut branch = String::new();
            let mut staged = Vec::new();
            let mut unstaged = Vec::new();
            let mut untracked = Vec::new();

            for line in stdout.lines() {
                if let Some(b) = line.strip_prefix("## ") {
                    branch = b.trim().to_string();
                    continue;
                }
                if line.len() < 4 {
                    continue;
                }
                let x = line.chars().next().unwrap_or(' ');
                let y = line.chars().nth(1).unwrap_or(' ');
                let file = line[3..].trim().to_string();
                if x == '?' && y == '?' {
                    untracked.push(file);
                } else {
                    if x != ' ' && x != '?' {
                        staged.push(json!({ "status": x.to_string(), "path": file }));
                    }
                    if y != ' ' && y != '?' {
                        unstaged.push(json!({ "status": y.to_string(), "path": file }));
                    }
                }
            }

            Ok(json!({
                "repoPath": repo.to_string_lossy(),
                "branch": branch,
                "staged": staged,
                "unstaged": unstaged,
                "untracked": untracked,
                "clean": staged.is_empty() && unstaged.is_empty() && untracked.is_empty(),
            }))
        })
    }
}

struct GitDiffHandler {
    capabilities: Arc<CapabilityStore>,
}

impl ToolHandler for GitDiffHandler {
    fn call(&self, args: Value, ctx: ToolContext) -> ToolFuture<'_> {
        let roots = effective_roots(&self.capabilities, &ctx);
        Box::pin(async move {
            let repo = resolve_git_repo_path(args.get("path").and_then(Value::as_str), &roots)?;
            let staged = args.get("staged").and_then(Value::as_bool).unwrap_or(false);
            let stat_only = args.get("statOnly").and_then(Value::as_bool).unwrap_or(false);
            let commit = args
                .get("commit")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());
            if let Some(c) = commit
                && (c.starts_with('-') || c.contains('\0') || c.chars().any(char::is_whitespace))
            {
                return Err("非法 commit 引用格式".to_string());
            }
            let file_path =
                validate_git_rel_file_path(args.get("filePath").and_then(Value::as_str))?;

            let mut cmd = Command::new("git");
            cmd.arg("-C").arg(&repo).arg("diff").arg("--no-color");
            if staged {
                cmd.arg("--staged");
            }
            if stat_only {
                cmd.arg("--stat");
            }
            if let Some(c) = commit {
                cmd.arg(c);
            }
            if let Some(ref fp) = file_path {
                cmd.arg("--").arg(fp);
            }
            cmd.stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());

            let out = run_command_cancellable(cmd, Duration::from_secs(15), ctx.cancel_rx).await?;
            if !out.status.success() {
                let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
                return Err(if stderr.is_empty() {
                    "git diff 执行失败".to_string()
                } else {
                    stderr
                });
            }
            let raw = String::from_utf8_lossy(&out.stdout).to_string();
            let (diff, truncated) = truncate_utf8_bytes(&raw, MAX_GIT_DIFF_BYTES);
            Ok(json!({
                "repoPath": repo.to_string_lossy(),
                "staged": staged,
                "commit": commit,
                "filePath": file_path,
                "truncated": truncated,
                "diff": diff,
            }))
        })
    }
}

struct GitLogHandler {
    capabilities: Arc<CapabilityStore>,
}

impl ToolHandler for GitLogHandler {
    fn call(&self, args: Value, ctx: ToolContext) -> ToolFuture<'_> {
        let roots = effective_roots(&self.capabilities, &ctx);
        Box::pin(async move {
            let repo = resolve_git_repo_path(args.get("path").and_then(Value::as_str), &roots)?;
            let limit = usize::try_from(args.get("limit").and_then(Value::as_u64).unwrap_or(20))
                .unwrap_or(20)
                .clamp(1, 100);
            let file_path =
                validate_git_rel_file_path(args.get("filePath").and_then(Value::as_str))?;

            let mut cmd = Command::new("git");
            cmd.arg("-C")
                .arg(&repo)
                .arg("log")
                .arg(format!("-n{limit}"))
                .arg("--pretty=format:%H%x1f%h%x1f%an%x1f%aI%x1f%s");
            if let Some(ref fp) = file_path {
                cmd.arg("--").arg(fp);
            }
            cmd.stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());

            let out = run_command_cancellable(cmd, Duration::from_secs(10), ctx.cancel_rx).await?;
            if !out.status.success() {
                let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
                return Err(if stderr.is_empty() {
                    "git log 执行失败".to_string()
                } else {
                    stderr
                });
            }
            let stdout = String::from_utf8_lossy(&out.stdout).to_string();
            let commits: Vec<Value> = stdout
                .lines()
                .filter_map(|line| {
                    let mut parts = line.splitn(5, '\x1f');
                    Some(json!({
                        "hash": parts.next()?,
                        "shortHash": parts.next()?,
                        "author": parts.next()?,
                        "date": parts.next()?,
                        "subject": parts.next().unwrap_or(""),
                    }))
                })
                .collect();

            Ok(json!({
                "repoPath": repo.to_string_lossy(),
                "commits": commits,
            }))
        })
    }
}

// ---------- Batch 1: Shell Execution ----------

struct ShellExecHandler {
    capabilities: Arc<CapabilityStore>,
}

impl ToolHandler for ShellExecHandler {
    fn call(&self, args: Value, ctx: ToolContext) -> ToolFuture<'_> {
        let roots = effective_roots(&self.capabilities, &ctx);
        Box::pin(async move {
            let command = args
                .get("command")
                .and_then(Value::as_str)
                .ok_or_else(|| "command is required".to_string())?;
            if command.trim().is_empty() {
                return Err("command cannot be empty".to_string());
            }
            let (cwd, _root) =
                resolve_allowed_path(args.get("cwd").and_then(Value::as_str), &roots, true)?;
            if !cwd.is_dir() {
                return Err(format!("cwd '{}' 不是目录", cwd.display()));
            }
            if is_sensitive_path(&cwd) {
                return Err("拒绝在敏感目录执行命令".to_string());
            }
            let timeout_ms = args
                .get("timeoutMs")
                .and_then(Value::as_u64)
                .unwrap_or(30_000)
                .clamp(1_000, 120_000);

            #[cfg(target_os = "macos")]
            let mut cmd = {
                let mut c = Command::new("/bin/zsh");
                c.arg("-lc").arg(command);
                c
            };
            #[cfg(not(target_os = "macos"))]
            let mut cmd = {
                let mut c = Command::new("/bin/sh");
                c.arg("-c").arg(command);
                c
            };

            cmd.current_dir(&cwd)
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());

            let out =
                run_command_cancellable(cmd, Duration::from_millis(timeout_ms), ctx.cancel_rx)
                    .await?;
            let (stdout, stdout_trunc) =
                truncate_utf8_bytes(&String::from_utf8_lossy(&out.stdout), MAX_SHELL_STREAM_BYTES);
            let (stderr, stderr_trunc) =
                truncate_utf8_bytes(&String::from_utf8_lossy(&out.stderr), MAX_SHELL_STREAM_BYTES);
            let exit_code = out.status.code();

            Ok(json!({
                "cwd": cwd.to_string_lossy(),
                "exitCode": exit_code,
                "success": out.status.success(),
                "stdout": stdout,
                "stderr": stderr,
                "stdoutTruncated": stdout_trunc,
                "stderrTruncated": stderr_trunc,
            }))
        })
    }
}

// ---------- Batch 2: Clipboard Tools ----------

struct ClipboardReadHandler;

impl ToolHandler for ClipboardReadHandler {
    fn call(&self, args: Value, ctx: ToolContext) -> ToolFuture<'_> {
        Box::pin(async move {
            #[cfg(not(target_os = "macos"))]
            {
                let _ = (args, ctx);
                Err("qioqio.clipboard.read 目前仅支持 macOS".to_string())
            }
            #[cfg(target_os = "macos")]
            {
                let max_chars = usize::try_from(
                    args.get("maxChars")
                        .and_then(Value::as_u64)
                        .unwrap_or(16_000),
                )
                .unwrap_or(16_000)
                .clamp(64, 64_000);

                let mut cmd = Command::new("/usr/bin/pbpaste");
                cmd.stdin(Stdio::null())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped());
                let out = run_command_cancellable(cmd, Duration::from_secs(5), ctx.cancel_rx).await?;
                if !out.status.success() {
                    return Err("读取系统剪贴板失败".to_string());
                }
                let raw = String::from_utf8_lossy(&out.stdout).to_string();
                let total_chars = raw.chars().count();
                let content = truncate_chars(&raw, max_chars);
                Ok(json!({
                    "content": content,
                    "totalChars": total_chars,
                    "truncated": total_chars > max_chars,
                }))
            }
        })
    }
}

struct ClipboardWriteHandler;

impl ToolHandler for ClipboardWriteHandler {
    fn call(&self, args: Value, ctx: ToolContext) -> ToolFuture<'_> {
        Box::pin(async move {
            #[cfg(not(target_os = "macos"))]
            {
                let _ = (args, ctx);
                Err("qioqio.clipboard.write 目前仅支持 macOS".to_string())
            }
            #[cfg(target_os = "macos")]
            {
                let content = args
                    .get("content")
                    .and_then(Value::as_str)
                    .ok_or_else(|| "content is required".to_string())?;
                if content.len() > MAX_CLIPBOARD_WRITE_BYTES {
                    return Err("写入剪贴板内容超过 256 KiB 上限".to_string());
                }

                let mut cmd = Command::new("/usr/bin/pbcopy");
                cmd.kill_on_drop(true)
                    .stdin(Stdio::piped())
                    .stdout(Stdio::null())
                    .stderr(Stdio::piped());
                let mut child = cmd
                    .spawn()
                    .map_err(|e| format!("启动 pbcopy 失败: {e}"))?;
                if let Some(mut stdin) = child.stdin.take() {
                    stdin
                        .write_all(content.as_bytes())
                        .await
                        .map_err(|e| format!("写入剪贴板数据失败: {e}"))?;
                    let _ = stdin.shutdown().await;
                }
                let wait_fut = child.wait_with_output();
                tokio::pin!(wait_fut);
                let mut cancel_rx = ctx.cancel_rx;
                let out = tokio::select! {
                    res = &mut wait_fut => res.map_err(|e| format!("等待 pbcopy 失败: {e}"))?,
                    () = tokio::time::sleep(Duration::from_secs(5)) => {
                        return Err("写入系统剪贴板超时".to_string());
                    }
                    _ = async {
                        loop {
                            if *cancel_rx.borrow() {
                                break;
                            }
                            if cancel_rx.changed().await.is_err() {
                                std::future::pending::<()>().await;
                            }
                        }
                    } => return Err("写入剪贴板已取消".to_string()),
                };
                if !out.status.success() {
                    return Err("pbcopy 返回非零退出码".to_string());
                }
                Ok(json!({
                    "bytesWritten": content.len(),
                    "charsWritten": content.chars().count(),
                }))
            }
        })
    }
}

// ---------- Batch 2: Local Loopback HTTP Request ----------

struct HttpLocalRequestHandler {
    blocked_control_port: Arc<AtomicU16>,
}

pub(crate) fn validate_local_http_url(
    raw_url: &str,
    blocked_control_port: u16,
) -> Result<(String, u16), String> {
    let trimmed = raw_url.trim();
    let uri: http::Uri = trimmed
        .parse()
        .map_err(|e| format!("无效 URL '{trimmed}': {e}"))?;
    let scheme = uri
        .scheme_str()
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();
    if !matches!(scheme.as_str(), "http" | "https") {
        return Err("仅支持 http 或 https 协议".to_string());
    }
    let host = uri
        .host()
        .map(|h| h.trim_start_matches('[').trim_end_matches(']').to_ascii_lowercase())
        .ok_or_else(|| "URL 缺少主机名".to_string())?;
    if !matches!(host.as_str(), "127.0.0.1" | "localhost" | "::1") {
        return Err(format!(
            "安全限制：仅允许访问本机回环地址（127.0.0.1 / localhost / [::1]），已拦截 '{host}'"
        ));
    }
    let port = uri
        .port_u16()
        .unwrap_or(if scheme == "https" { 443 } else { 80 });
    if blocked_control_port > 0 && port == blocked_control_port {
        return Err(format!(
            "安全限制：禁止通过工具请求 QioQio 本地控制端口 ({blocked_control_port})"
        ));
    }
    Ok((trimmed.to_string(), port))
}

impl ToolHandler for HttpLocalRequestHandler {
    fn call(&self, args: Value, ctx: ToolContext) -> ToolFuture<'_> {
        let blocked_port = self.blocked_control_port.load(Ordering::Relaxed);
        Box::pin(async move {
            let raw_url = args
                .get("url")
                .and_then(Value::as_str)
                .ok_or_else(|| "url is required".to_string())?;
            let (url, _port) = validate_local_http_url(raw_url, blocked_port)?;

            let method_str = args
                .get("method")
                .and_then(Value::as_str)
                .unwrap_or("GET")
                .to_ascii_uppercase();
            let method = http::Method::from_bytes(method_str.as_bytes())
                .map_err(|_| format!("不支持的 HTTP 方法 '{method_str}'"))?;
            if !matches!(
                method.as_str(),
                "GET" | "POST" | "PUT" | "PATCH" | "DELETE" | "HEAD"
            ) {
                return Err(format!("不支持的 HTTP 方法 '{}'", method.as_str()));
            }

            let timeout_ms = args
                .get("timeoutMs")
                .and_then(Value::as_u64)
                .unwrap_or(10_000)
                .clamp(500, 30_000);

            let client = wreq::Client::builder()
                .no_proxy()
                .redirect(wreq::redirect::Policy::none())
                .connect_timeout(Duration::from_millis(timeout_ms.min(5_000)))
                .timeout(Duration::from_millis(timeout_ms))
                .build()
                .map_err(|e| format!("构建本地 HTTP 客户端失败: {e}"))?;

            let mut req = client.request(method, &url);
            if let Some(headers) = args.get("headers").and_then(Value::as_object) {
                for (k, v) in headers {
                    if let Some(vs) = v.as_str() {
                        req = req.header(k.as_str(), vs);
                    }
                }
            }
            if let Some(body) = args.get("body").and_then(Value::as_str) {
                req = req.body(body.to_string());
            }

            let mut cancel_rx = ctx.cancel_rx;
            let resp = tokio::select! {
                res = req.send() => res.map_err(|e| format!("请求本地服务失败: {e}"))?,
                _ = async {
                    loop {
                        if *cancel_rx.borrow() {
                            break;
                        }
                        if cancel_rx.changed().await.is_err() {
                            std::future::pending::<()>().await;
                        }
                    }
                } => return Err("本地 HTTP 请求已被取消".to_string()),
            };

            let status = resp.status().as_u16();
            let mut resp_headers = BTreeMap::new();
            for (k, v) in resp.headers() {
                let name = k.as_str().to_ascii_lowercase();
                if name == "set-cookie" || name == "authorization" {
                    continue;
                }
                if let Ok(val) = v.to_str() {
                    resp_headers.insert(name, val.to_string());
                }
            }
            let bytes = resp
                .bytes()
                .await
                .map_err(|e| format!("读取本地响应正文失败: {e}"))?;
            let raw_text = String::from_utf8_lossy(&bytes).to_string();
            let (body_text, truncated) = truncate_utf8_bytes(&raw_text, MAX_LOCAL_HTTP_BODY_BYTES);

            Ok(json!({
                "url": url,
                "status": status,
                "headers": resp_headers,
                "body": body_text,
                "truncated": truncated,
            }))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    fn dummy_ctx() -> ToolContext {
        let (_tx, rx) = watch::channel(false);
        ToolContext {
            execution_id: "exec-test".into(),
            session_id: None,
            agent_id: None,
            site_domain: None,
            default_workspace: None,
            extra_workspace_roots: Vec::new(),
            cancel_rx: rx,
        }
    }

    #[test]
    fn path_security_rejects_empty_roots_traversal_symlink_escape_and_sensitive_files() {
        assert!(resolve_allowed_path(Some("/tmp"), &[], true).is_err());

        let base = std::env::temp_dir().join(format!("qioqio-local-sec-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let ws = base.join("ws");
        let outside = base.join("outside");
        fs::create_dir_all(&ws).unwrap();
        fs::create_dir_all(&outside).unwrap();
        fs::write(ws.join("ok.txt"), "hello").unwrap();
        fs::write(ws.join(".env"), "SECRET=1").unwrap();
        fs::write(ws.join(".env.example"), "SECRET=demo").unwrap();
        fs::write(outside.join("secret.txt"), "nope").unwrap();

        let roots = vec![ws.to_string_lossy().to_string()];

        assert!(resolve_allowed_path(Some("ok.txt"), &roots, true).is_ok());
        assert!(resolve_allowed_path(Some("../outside/secret.txt"), &roots, true).is_err());
        assert!(resolve_allowed_path(Some("../outside/new.txt"), &roots, false).is_err());

        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(outside.join("secret.txt"), ws.join("escape-link")).unwrap();
            assert!(resolve_allowed_path(Some("escape-link"), &roots, true).is_err());
        }

        assert!(is_sensitive_path(&ws.join(".env")));
        assert!(is_sensitive_path(&ws.join(".ssh/id_rsa")));
        assert!(is_sensitive_path(&ws.join("server.key")));
        assert!(!is_sensitive_path(&ws.join(".env.example")));

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn fs_read_search_edit_and_write_enforce_guards_and_work_atomically() {
        let base = std::env::temp_dir().join(format!("qioqio-local-fs-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let ws = base.join("repo");
        fs::create_dir_all(ws.join("src")).unwrap();
        fs::write(ws.join("src/main.rs"), "fn main() {\n    println!(\"hi\");\n}\n").unwrap();
        fs::write(ws.join("bin.dat"), b"abc\0def").unwrap();
        fs::write(ws.join(".env"), "TOKEN=xyz").unwrap();

        let roots = vec![ws.to_string_lossy().to_string()];

        let list = fs_list_dir_impl(&json!({}), &roots, None).unwrap();
        let list_paths: Vec<&str> = list["entries"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|e| e["path"].as_str())
            .collect();
        assert!(list_paths.contains(&"src"));
        assert!(!list_paths.iter().any(|p| p.contains(".env")));

        let found = fs_find_files_impl(&json!({ "pattern": "**/*.rs" }), &roots).unwrap();
        assert_eq!(found["files"].as_array().unwrap().len(), 1);

        let read = fs_read_file_impl(&json!({ "path": "src/main.rs", "startLine": 1, "endLine": 2 }), &roots).unwrap();
        assert!(read["content"].as_str().unwrap().contains("1: fn main()"));
        assert!(fs_read_file_impl(&json!({ "path": "bin.dat" }), &roots).is_err());
        assert!(fs_read_file_impl(&json!({ "path": ".env" }), &roots).is_err());

        let search = fs_search_impl(&json!({ "query": "println!", "filePattern": "*.rs" }), &roots).unwrap();
        assert_eq!(search["matches"].as_array().unwrap().len(), 1);

        // write new + guard overwrite
        let w1 = fs_write_file_impl(&json!({ "path": "src/new.txt", "content": "line1\nline2\n" }), &roots).unwrap();
        assert_eq!(w1["created"], true);
        assert!(fs_write_file_impl(&json!({ "path": "src/new.txt", "content": "x" }), &roots).is_err());
        let w2 = fs_write_file_impl(&json!({ "path": "src/new.txt", "content": "foo bar\nfoo baz\n", "overwrite": true }), &roots).unwrap();
        assert_eq!(w2["overwritten"], true);

        // edit unambiguous vs ambiguous + replaceAll
        assert!(fs_edit_file_impl(&json!({ "path": "src/new.txt", "oldText": "foo", "newText": "qux" }), &roots).is_err());
        let e1 = fs_edit_file_impl(&json!({ "path": "src/new.txt", "oldText": "foo", "newText": "qux", "replaceAll": true }), &roots).unwrap();
        assert_eq!(e1["replacements"], 2);
        assert_eq!(fs::read_to_string(ws.join("src/new.txt")).unwrap(), "qux bar\nqux baz\n");

        let preview = format_approval_summary(
            "qioqio.fs.edit_file",
            &json!({ "path": "src/new.txt", "oldText": "a", "newText": "b" }),
            &roots,
        );
        assert!(preview.contains("- a") && preview.contains("+ b"));

        let _ = fs::remove_dir_all(&base);
    }

    #[tokio::test]
    async fn git_shell_and_local_http_work_and_block_control_port() {
        let base = std::env::temp_dir().join(format!("qioqio-local-git-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let ws = base.join("repo");
        fs::create_dir_all(&ws).unwrap();

        let init = std::process::Command::new("git")
            .args(["init"])
            .current_dir(&ws)
            .output()
            .unwrap();
        assert!(init.status.success());
        let _ = std::process::Command::new("git")
            .args(["config", "user.email", "test@qioqio.local"])
            .current_dir(&ws)
            .output()
            .unwrap();
        let _ = std::process::Command::new("git")
            .args(["config", "user.name", "QioQio Test"])
            .current_dir(&ws)
            .output()
            .unwrap();
        fs::write(ws.join("README.md"), "# Demo\n").unwrap();
        let _ = std::process::Command::new("git")
            .args(["add", "README.md"])
            .current_dir(&ws)
            .output()
            .unwrap();
        let _ = std::process::Command::new("git")
            .args(["commit", "-m", "initial commit"])
            .current_dir(&ws)
            .output()
            .unwrap();
        fs::write(ws.join("README.md"), "# Demo Updated\n").unwrap();

        let caps = Arc::new(CapabilityStore::in_memory());
        let mut snap = caps.snapshot();
        snap.governance.policies.global.workspace_roots = vec![ws.to_string_lossy().to_string()];
        caps.update_governance(snap.governance, None).unwrap();

        let st = GitStatusHandler {
            capabilities: Arc::clone(&caps),
        }
        .call(json!({}), dummy_ctx())
        .await
        .unwrap();
        assert_eq!(st["clean"], false);

        let diff_h = GitDiffHandler {
            capabilities: Arc::clone(&caps),
        };
        let diff = diff_h.call(json!({}), dummy_ctx()).await.unwrap();
        assert!(diff["diff"].as_str().unwrap().contains("Demo Updated"));
        // Reject git option injection via commit arg
        assert!(
            diff_h
                .call(json!({ "commit": "--output=/tmp/evil" }), dummy_ctx())
                .await
                .is_err()
        );

        let log = GitLogHandler {
            capabilities: Arc::clone(&caps),
        }
        .call(json!({ "limit": 5 }), dummy_ctx())
        .await
        .unwrap();
        assert_eq!(log["commits"].as_array().unwrap().len(), 1);

        let shell = ShellExecHandler {
            capabilities: Arc::clone(&caps),
        }
        .call(json!({ "command": "printf hello-qioqio" }), dummy_ctx())
        .await
        .unwrap();
        assert_eq!(shell["success"], true);
        assert_eq!(shell["stdout"], "hello-qioqio");

        assert!(validate_local_http_url("https://example.com/test", 18082).is_err());
        assert!(validate_local_http_url("http://169.254.169.254/latest", 18082).is_err());
        assert!(validate_local_http_url("http://127.0.0.1:18082/api/health", 18082).is_err());

        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            if let Ok((mut sock, _)) = listener.accept().await {
                let mut buf = [0u8; 512];
                let _ = sock.read(&mut buf).await;
                let _ = sock
                    .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\nConnection: close\r\n\r\npong")
                    .await;
            }
        });
        let resp = HttpLocalRequestHandler {
            blocked_control_port: Arc::new(AtomicU16::new(18082)),
        }
        .call(json!({ "url": format!("http://127.0.0.1:{port}/ping") }), dummy_ctx())
        .await
        .unwrap();
        assert_eq!(resp["status"], 200);
        assert_eq!(resp["body"], "pong");
        let _ = server.await;

        let _ = fs::remove_dir_all(&base);
    }
}
