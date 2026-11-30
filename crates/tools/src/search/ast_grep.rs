use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use async_trait::async_trait;
use qioqio_core::{CoreResult, Tool, ToolContext, ToolOutput, ToolSpec};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::process::Command;

use crate::error::{ToolError, ToolsResult};
use crate::fs_tools::{SandboxPathChecker, build_object_schema, resolve_workspace_path};

use super::command::run_command_with_etxtbsy_retry;

// ============================================================================
// AstGrepWrapperTool
// ============================================================================

#[derive(Debug, Deserialize)]
struct AstGrepArgs {
    pattern: String,
    #[serde(default)]
    path: Option<String>,
    #[serde(default)]
    lang: Option<String>,
    #[serde(default = "default_true")]
    json: bool,
}

fn default_true() -> bool {
    true
}

#[derive(Clone, Debug)]
pub struct AstGrepWrapperTool {
    explicit_binary: Option<PathBuf>,
    probe_candidates: Vec<String>,
    verify_version: bool,
}

impl Default for AstGrepWrapperTool {
    fn default() -> Self {
        Self::new()
    }
}

impl AstGrepWrapperTool {
    pub fn new() -> Self {
        Self {
            explicit_binary: None,
            probe_candidates: vec!["ast-grep".to_owned(), "sg".to_owned()],
            verify_version: true,
        }
    }

    pub fn with_binary(binary: impl Into<PathBuf>) -> Self {
        Self {
            explicit_binary: Some(binary.into()),
            probe_candidates: Vec::new(),
            verify_version: false,
        }
    }

    pub fn with_probe_candidates(candidates: Vec<String>) -> Self {
        Self {
            explicit_binary: None,
            probe_candidates: candidates,
            verify_version: true,
        }
    }

    pub fn with_verify_version(mut self, verify: bool) -> Self {
        self.verify_version = verify;
        self
    }

    async fn resolve_binary(&self) -> ToolsResult<PathBuf> {
        if let Some(bin) = &self.explicit_binary {
            if is_executable_file(bin) {
                return Ok(bin.clone());
            }
            return Err(ToolError::BinaryNotFound {
                tool: "ast_grep_wrapper".to_owned(),
                binary: bin.display().to_string(),
                candidates: vec![bin.display().to_string()],
            });
        }

        let path_env = std::env::var_os("PATH");
        for candidate in &self.probe_candidates {
            let cand_path = Path::new(candidate);
            let found = if candidate.contains(std::path::MAIN_SEPARATOR) || candidate.contains('/')
            {
                is_executable_file(cand_path).then(|| cand_path.to_path_buf())
            } else {
                find_in_path(candidate, path_env.as_deref())
            };

            if let Some(bin_path) = found {
                let is_sg = cand_path.file_stem().and_then(OsStr::to_str) == Some("sg");
                if is_sg && self.verify_version && !is_ast_grep_binary(&bin_path).await {
                    continue;
                }
                return Ok(bin_path);
            }
        }

        Err(ToolError::BinaryNotFound {
            tool: "ast_grep_wrapper".to_owned(),
            binary: "ast-grep".to_owned(),
            candidates: self.probe_candidates.clone(),
        })
    }
}

fn is_executable_file(path: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

fn find_in_path(binary_name: &str, path_env: Option<&OsStr>) -> Option<PathBuf> {
    let path_var = path_env?;
    for dir in std::env::split_paths(path_var) {
        let candidate = dir.join(binary_name);
        if is_executable_file(&candidate) {
            return Some(candidate);
        }
    }
    None
}

async fn is_ast_grep_binary(bin_path: &Path) -> bool {
    let mut cmd = Command::new(bin_path);
    cmd.arg("--version");
    let Ok(out) = run_command_with_etxtbsy_retry(&mut cmd).await else {
        return false;
    };
    if !out.status.success() {
        return false;
    }
    let stdout = String::from_utf8_lossy(&out.stdout).to_lowercase();
    let stderr = String::from_utf8_lossy(&out.stderr).to_lowercase();
    stdout.contains("ast-grep") || stderr.contains("ast-grep")
}

fn extract_content_line_path_strict(line: &str) -> Option<&str> {
    for (idx, _) in line.match_indices(':') {
        let rest = &line[idx + 1..];
        let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
        if digits > 0 && rest.as_bytes().get(digits) == Some(&b':') {
            return Some(&line[..idx]);
        }
    }
    None
}

fn extract_ast_grep_colon_path(line: &str) -> Option<&str> {
    if let Some(p) = extract_content_line_path_strict(line) {
        return Some(p);
    }
    for (idx, _) in line.match_indices(':') {
        let prefix = &line[..idx];
        if prefix.is_empty() || prefix.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        let rest = &line[idx + 1..];
        let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
        if digits > 0 && matches!(rest.as_bytes().get(digits), None | Some(b':')) {
            return Some(prefix);
        }
    }
    None
}

fn is_ast_grep_gutter_line(line: &str) -> bool {
    if line.starts_with(char::is_whitespace) {
        return true;
    }
    let trimmed = line.trim_start();
    if trimmed.starts_with('│') || trimmed.starts_with('|') {
        return true;
    }
    let digits = trimmed.bytes().take_while(u8::is_ascii_digit).count();
    if digits > 0 {
        let after = trimmed[digits..].trim_start();
        if after.starts_with('│') || after.starts_with('|') {
            return true;
        }
    }
    false
}

fn is_ast_grep_caret_line(trimmed: &str) -> bool {
    !trimmed.is_empty()
        && trimmed
            .chars()
            .all(|c| matches!(c, '^' | '-' | '~' | '=' | '│' | '|') || c.is_whitespace())
}

fn filter_ast_grep_text(stdout: &str, resolved: &Path, checker: &SandboxPathChecker) -> String {
    if resolved.is_file() {
        return stdout.to_owned();
    }
    let mut kept: Vec<&str> = Vec::new();
    let mut in_denied_block = false;
    for line in stdout.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            if !in_denied_block && !kept.is_empty() {
                kept.push("");
            }
            in_denied_block = false;
            continue;
        }

        if is_ast_grep_gutter_line(line) || is_ast_grep_caret_line(trimmed) {
            if !in_denied_block {
                kept.push(line);
            }
            continue;
        }

        if let Some(path_part) = extract_ast_grep_colon_path(trimmed) {
            if checker.is_matched_path_allowed(path_part, resolved) {
                in_denied_block = false;
                kept.push(line);
            } else {
                in_denied_block = true;
            }
            continue;
        }

        let allowed = checker.is_matched_path_allowed(trimmed, resolved)
            && trimmed
                .split_once(':')
                .filter(|(prefix, _)| {
                    !prefix.is_empty() && !prefix.bytes().all(|b| b.is_ascii_digit())
                })
                .is_none_or(|(prefix, _)| checker.is_matched_path_allowed(prefix, resolved));

        if allowed {
            in_denied_block = false;
            kept.push(line);
        } else {
            in_denied_block = true;
        }
    }
    while kept.last().is_some_and(|l| l.is_empty()) {
        kept.pop();
    }
    if kept.is_empty() {
        String::new()
    } else {
        kept.join("\n")
    }
}

fn json_match_path(item: &Value) -> Option<&str> {
    item.get("file")
        .and_then(Value::as_str)
        .or_else(|| item.get("path").and_then(Value::as_str))
}

fn filter_ast_grep_json(
    stdout: &str,
    resolved: &Path,
    checker: &SandboxPathChecker,
) -> (String, Option<usize>) {
    let trimmed = stdout.trim();
    if trimmed.is_empty() {
        return ("[]".to_owned(), Some(0));
    }

    if let Ok(Value::Array(items)) = serde_json::from_str::<Value>(trimmed) {
        let filtered: Vec<Value> = items
            .into_iter()
            .filter(|item| match json_match_path(item) {
                Some(p) => checker.is_matched_path_allowed(p, resolved),
                None => false,
            })
            .collect();
        let count = filtered.len();
        let serialized = serde_json::to_string(&filtered).unwrap_or_else(|_| "[]".to_owned());
        return (serialized, Some(count));
    }

    // Check JSON-lines (--json=stream)
    let mut parsed_lines = Vec::new();
    let mut all_objects = true;
    for line in trimmed.lines() {
        let l = line.trim();
        if l.is_empty() {
            continue;
        }
        match serde_json::from_str::<Value>(l) {
            Ok(val @ Value::Object(_)) => parsed_lines.push(val),
            _ => {
                all_objects = false;
                break;
            }
        }
    }
    if all_objects && !parsed_lines.is_empty() {
        let filtered: Vec<Value> = parsed_lines
            .into_iter()
            .filter(|item| match json_match_path(item) {
                Some(p) => checker.is_matched_path_allowed(p, resolved),
                None => false,
            })
            .collect();
        let count = filtered.len();
        let serialized = serde_json::to_string(&filtered).unwrap_or_else(|_| "[]".to_owned());
        return (serialized, Some(count));
    }

    // Fallback: line/block filter so unparseable output still cannot leak denied paths
    let text = filter_ast_grep_text(stdout, resolved, checker);
    (text, None)
}

#[async_trait]
impl Tool for AstGrepWrapperTool {
    fn spec(&self) -> ToolSpec {
        let schema = build_object_schema(
            vec![
                (
                    "json",
                    json!({
                        "type": "boolean",
                        "default": true,
                        "description": "Pass --json to ast-grep for structured matches."
                    }),
                ),
                (
                    "lang",
                    json!({
                        "type": "string",
                        "description": "Optional target language (e.g. rust, python, typescript)."
                    }),
                ),
                (
                    "path",
                    json!({
                        "type": "string",
                        "default": ".",
                        "description": "Workspace file or directory to search."
                    }),
                ),
                (
                    "pattern",
                    json!({
                        "type": "string",
                        "description": "Structural ast-grep pattern."
                    }),
                ),
            ],
            &["pattern"],
        );
        ToolSpec::new(
            "ast_grep_wrapper",
            "Structural AST search via ast-grep (or verified sg binary), returning structured BinaryNotFound if absent.",
            schema,
        )
        .with_read_only(true)
        .with_tags(vec![
            "search".to_owned(),
            "ast-grep".to_owned(),
            "ast".to_owned(),
            "read".to_owned(),
        ])
    }

    fn is_concurrency_safe(&self) -> bool {
        true
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> CoreResult<ToolOutput> {
        if ctx.is_cancelled() {
            return Err(ToolError::Cancelled.into());
        }

        let parsed: AstGrepArgs =
            serde_json::from_value(args).map_err(|e| ToolError::InvalidInput {
                tool: "ast_grep_wrapper".to_owned(),
                message: e.to_string(),
            })?;
        if parsed.pattern.trim().is_empty() {
            return Err(ToolError::InvalidInput {
                tool: "ast_grep_wrapper".to_owned(),
                message: "pattern must not be empty".to_owned(),
            }
            .into());
        }

        let raw_path = parsed.path.as_deref().unwrap_or(".");
        let resolved = resolve_workspace_path("ast_grep_wrapper", raw_path, ctx, false, false)?;
        let checker = SandboxPathChecker::new("ast_grep_wrapper", ctx)?;

        let bin = self.resolve_binary().await?;
        let mut cmd = Command::new(&bin);
        cmd.arg("run").arg("--pattern").arg(&parsed.pattern);
        if let Some(lang) = &parsed.lang {
            cmd.arg("--lang").arg(lang);
        }
        if parsed.json {
            cmd.arg("--json");
        }
        cmd.arg(&resolved);

        let output = run_command_with_etxtbsy_retry(&mut cmd)
            .await
            .map_err(|e| {
                if e.kind() == std::io::ErrorKind::NotFound {
                    ToolError::BinaryNotFound {
                        tool: "ast_grep_wrapper".to_owned(),
                        binary: bin.display().to_string(),
                        candidates: vec![bin.display().to_string()],
                    }
                } else {
                    ToolError::Io(e)
                }
            })?;

        let code = output.status.code().unwrap_or(2);
        let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
        let stderr = String::from_utf8_lossy(&output.stderr).into_owned();

        match code {
            0 => {
                if parsed.json {
                    let (filtered, match_count) =
                        filter_ast_grep_json(&stdout, &resolved, &checker);
                    let mut out = ToolOutput::ok(filtered)
                        .with_metadata("exit_code", json!(0))
                        .with_metadata("binary", json!(bin.display().to_string()));
                    if let Some(cnt) = match_count {
                        out = out.with_metadata("match_count", json!(cnt));
                    }
                    Ok(out)
                } else {
                    let filtered = filter_ast_grep_text(&stdout, &resolved, &checker);
                    let line_count = filtered.lines().filter(|l| !l.trim().is_empty()).count();
                    Ok(ToolOutput::ok(filtered)
                        .with_metadata("exit_code", json!(0))
                        .with_metadata("match_count", json!(line_count))
                        .with_metadata("binary", json!(bin.display().to_string())))
                }
            }
            1 => Ok(ToolOutput::ok(
                json!({
                    "matches": [],
                    "exit_code": 1
                })
                .to_string(),
            )
            .with_metadata("exit_code", json!(1))
            .with_metadata("match_count", json!(0))
            .with_metadata("binary", json!(bin.display().to_string()))),
            _ => {
                let msg = if stderr.trim().is_empty() {
                    format!("ast-grep exited with code {code}")
                } else {
                    format!("ast-grep exited with code {code}: {}", stderr.trim())
                };
                Ok(ToolOutput::err(msg)
                    .with_metadata("exit_code", json!(code))
                    .with_metadata("stderr", json!(stderr))
                    .with_metadata("binary", json!(bin.display().to_string())))
            }
        }
    }
}
