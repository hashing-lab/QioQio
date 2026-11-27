use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use async_trait::async_trait;
use qioqio_core::{CoreResult, Tool, ToolContext, ToolOutput, ToolSpec};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::process::Command;

use crate::error::{ToolError, ToolsResult};
use crate::fs_tools::{SandboxPathChecker, build_object_schema, resolve_workspace_path};

const DEFAULT_MAX_RESULTS: usize = 200;
const MAX_RESULTS_CAP: usize = 2000;
const ETXTBSY_MAX_RETRIES: usize = 5;
const ETXTBSY_RETRY_DELAY_MS: u64 = 10;

async fn run_command_with_etxtbsy_retry(
    cmd: &mut Command,
) -> std::io::Result<std::process::Output> {
    for attempt in 0..=ETXTBSY_MAX_RETRIES {
        match cmd.output().await {
            Ok(out) => return Ok(out),
            Err(err)
                if err.kind() == std::io::ErrorKind::ExecutableFileBusy
                    && attempt < ETXTBSY_MAX_RETRIES =>
            {
                tokio::time::sleep(std::time::Duration::from_millis(ETXTBSY_RETRY_DELAY_MS)).await;
            }
            Err(err) => return Err(err),
        }
    }
    unreachable!("retry loop always returns on final attempt")
}

// ============================================================================
// AuditedRgTool
// ============================================================================

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum RgMode {
    #[default]
    FilesWithMatches,
    Content,
    Count,
}

impl RgMode {
    fn as_str(self) -> &'static str {
        match self {
            Self::FilesWithMatches => "files_with_matches",
            Self::Content => "content",
            Self::Count => "count",
        }
    }
}

#[derive(Debug, Deserialize)]
struct AuditedRgArgs {
    pattern: String,
    #[serde(default)]
    path: Option<String>,
    #[serde(default)]
    mode: RgMode,
    #[serde(default)]
    glob: Option<String>,
    #[serde(default)]
    fixed_strings: bool,
    #[serde(default)]
    case_insensitive: bool,
    #[serde(default)]
    max_results: Option<usize>,
}

#[derive(Clone, Debug)]
pub struct AuditedRgTool {
    binary: PathBuf,
}

impl Default for AuditedRgTool {
    fn default() -> Self {
        Self::new()
    }
}

impl AuditedRgTool {
    pub fn new() -> Self {
        Self {
            binary: PathBuf::from("rg"),
        }
    }

    pub fn with_binary(binary: impl Into<PathBuf>) -> Self {
        Self {
            binary: binary.into(),
        }
    }
}

fn extract_content_line_path(line: &str) -> &str {
    for (idx, _) in line.match_indices(':') {
        let rest = &line[idx + 1..];
        let digits = rest
            .bytes()
            .take_while(u8::is_ascii_digit)
            .count();
        if digits > 0 && rest.as_bytes().get(digits) == Some(&b':') {
            return &line[..idx];
        }
    }
    if let Some((prefix, _)) = line.split_once(':') {
        return prefix;
    }
    line
}

fn extract_rg_count_path(line: &str) -> &str {
    let trimmed = line.trim_end_matches('\r');
    if let Some((path_part, count_part)) = trimmed.rsplit_once(':')
        && !count_part.is_empty()
        && count_part.bytes().all(|b| b.is_ascii_digit())
    {
        return path_part;
    }
    trimmed
}

fn filter_rg_lines<'a>(
    stdout: &'a str,
    mode: RgMode,
    resolved: &Path,
    checker: &SandboxPathChecker,
) -> Vec<&'a str> {
    if resolved.is_file() {
        return stdout.lines().collect();
    }
    stdout
        .lines()
        .filter(|line| {
            let candidate = match mode {
                RgMode::FilesWithMatches => line.trim_end_matches('\r'),
                RgMode::Content => extract_content_line_path(line),
                RgMode::Count => extract_rg_count_path(line),
            };
            checker.is_matched_path_allowed(candidate, resolved)
        })
        .collect()
}

fn rg_empty_output(mode: RgMode) -> ToolOutput {
    let empty_payload = json!({
        "matches": [],
        "exit_code": 1,
        "mode": mode.as_str()
    });
    ToolOutput::ok(empty_payload.to_string())
        .with_metadata("exit_code", json!(1))
        .with_metadata("mode", json!(mode.as_str()))
        .with_metadata("match_count", json!(0))
        .with_metadata("truncated", json!(false))
}

#[async_trait]
impl Tool for AuditedRgTool {
    fn spec(&self) -> ToolSpec {
        let schema = build_object_schema(
            vec![
                (
                    "case_insensitive",
                    json!({
                        "type": "boolean",
                        "default": false,
                        "description": "Perform case-insensitive matching (-i)."
                    }),
                ),
                (
                    "fixed_strings",
                    json!({
                        "type": "boolean",
                        "default": false,
                        "description": "Treat pattern as a literal string (-F)."
                    }),
                ),
                (
                    "glob",
                    json!({
                        "type": "string",
                        "description": "Optional ripgrep glob filter (--glob)."
                    }),
                ),
                (
                    "max_results",
                    json!({
                        "type": "integer",
                        "minimum": 1,
                        "maximum": MAX_RESULTS_CAP,
                        "default": DEFAULT_MAX_RESULTS,
                        "description": "Maximum number of result lines to return."
                    }),
                ),
                (
                    "mode",
                    json!({
                        "type": "string",
                        "enum": ["files_with_matches", "content", "count"],
                        "default": "files_with_matches",
                        "description": "Output mode (defaults to files_with_matches)."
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
                        "description": "Regex or literal search pattern."
                    }),
                ),
            ],
            &["pattern"],
        );
        ToolSpec::new(
            "audited_rg",
            "Exact ripgrep search defaulting to files_with_matches; cleanly separates exit 0 (matches), exit 1 (empty), and exit >=2 (error).",
            schema,
        )
        .with_read_only(true)
        .with_tags(vec!["search".to_owned(), "rg".to_owned(), "read".to_owned()])
    }

    fn is_concurrency_safe(&self) -> bool {
        true
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> CoreResult<ToolOutput> {
        if ctx.is_cancelled() {
            return Err(ToolError::Cancelled.into());
        }

        let parsed: AuditedRgArgs =
            serde_json::from_value(args).map_err(|e| ToolError::InvalidInput {
                tool: "audited_rg".to_owned(),
                message: e.to_string(),
            })?;
        if parsed.pattern.is_empty() {
            return Err(ToolError::InvalidInput {
                tool: "audited_rg".to_owned(),
                message: "pattern must not be empty".to_owned(),
            }
            .into());
        }

        let max_results = parsed.max_results.unwrap_or(DEFAULT_MAX_RESULTS);
        if max_results == 0 || max_results > MAX_RESULTS_CAP {
            return Err(ToolError::InvalidInput {
                tool: "audited_rg".to_owned(),
                message: format!("max_results must be between 1 and {MAX_RESULTS_CAP}"),
            }
            .into());
        }

        let raw_path = parsed.path.as_deref().unwrap_or(".");
        let resolved = resolve_workspace_path("audited_rg", raw_path, ctx, false, false)?;
        let checker = SandboxPathChecker::new("audited_rg", ctx)?;

        let mut cmd = Command::new(&self.binary);
        cmd.arg("--no-heading").arg("--color=never");
        match parsed.mode {
            RgMode::FilesWithMatches => {
                cmd.arg("--files-with-matches");
            }
            RgMode::Content => {
                cmd.arg("--line-number").arg("--column");
            }
            RgMode::Count => {
                cmd.arg("--count");
            }
        }
        if let Some(glob) = &parsed.glob {
            cmd.arg("--glob").arg(glob);
        }
        let target_is_dir = resolved.is_dir();
        if target_is_dir {
            cmd.current_dir(&resolved);
            for denied_glob in checker.denied_globs_for_dir(&resolved) {
                cmd.arg("--glob").arg(denied_glob);
            }
        }
        if parsed.fixed_strings {
            cmd.arg("--fixed-strings");
        }
        if parsed.case_insensitive {
            cmd.arg("--ignore-case");
        }
        cmd.arg("--").arg(&parsed.pattern);
        if target_is_dir {
            cmd.arg(".");
        } else {
            cmd.arg(&resolved);
        }

        let output = run_command_with_etxtbsy_retry(&mut cmd)
            .await
            .map_err(|e| {
                if e.kind() == std::io::ErrorKind::NotFound {
                    ToolError::BinaryNotFound {
                        tool: "audited_rg".to_owned(),
                        binary: self.binary.display().to_string(),
                        candidates: vec![self.binary.display().to_string()],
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
                let filtered = filter_rg_lines(&stdout, parsed.mode, &resolved, &checker);
                if filtered.is_empty() {
                    return Ok(rg_empty_output(parsed.mode));
                }
                let total_matches = filtered.len();
                let truncated = total_matches > max_results;
                let kept: Vec<&str> = filtered.into_iter().take(max_results).collect();
                let mut body = kept.join("\n");
                if truncated {
                    body.push_str(&format!(
                        "\n[truncated: showing {max_results} of {total_matches} lines]"
                    ));
                }
                Ok(ToolOutput::ok(body)
                    .with_metadata("exit_code", json!(0))
                    .with_metadata("mode", json!(parsed.mode.as_str()))
                    .with_metadata("match_count", json!(total_matches))
                    .with_metadata("truncated", json!(truncated)))
            }
            1 => Ok(rg_empty_output(parsed.mode)),
            _ => {
                let msg = if stderr.trim().is_empty() {
                    format!("rg exited with code {code}")
                } else {
                    format!("rg exited with code {code}: {}", stderr.trim())
                };
                Ok(ToolOutput::err(msg)
                    .with_metadata("exit_code", json!(code))
                    .with_metadata("mode", json!(parsed.mode.as_str()))
                    .with_metadata("stderr", json!(stderr)))
            }
        }
    }
}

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

#[cfg(test)]
mod tests {
    use super::*;
    use qioqio_core::{AgentId, SessionId};
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use tempfile::tempdir;

    fn test_ctx(root: &Path) -> ToolContext {
        ToolContext::new(SessionId::new(), AgentId::new(), root.to_path_buf())
    }

    fn write_exec_script(dir: &Path, name: &str, body: &str) -> PathBuf {
        use std::io::Write;
        let path = dir.join(name);
        let (mut file, temp_path) = tempfile::NamedTempFile::new_in(dir).unwrap().into_parts();
        file.write_all(body.as_bytes()).unwrap();
        file.sync_all().unwrap();
        let mut perms = file.metadata().unwrap().permissions();
        perms.set_mode(0o755);
        file.set_permissions(perms).unwrap();
        drop(file);
        temp_path.persist(&path).unwrap();
        path
    }

    #[tokio::test]
    async fn audited_rg_real_binary_exit_codes_and_flag_guard() {
        let dir = tempdir().unwrap();
        fs::write(dir.path().join("a.rs"), "fn target_fn() {}\nlet flag = \"-e\";\n").unwrap();
        fs::write(dir.path().join("b.rs"), "fn other() {}\n").unwrap();
        let ctx = test_ctx(dir.path());
        let rg = AuditedRgTool::new();

        // Exit 0 default files_with_matches
        let m0 = rg
            .execute(json!({"pattern": "target_fn"}), &ctx)
            .await
            .unwrap();
        assert!(!m0.is_error);
        assert_eq!(m0.metadata["exit_code"], json!(0));
        assert!(m0.content.contains("a.rs"));
        assert!(!m0.content.contains("b.rs"));

        // Content mode
        let mc = rg
            .execute(json!({"pattern": "target_fn", "mode": "content"}), &ctx)
            .await
            .unwrap();
        assert!(!mc.is_error);
        assert!(mc.content.contains("1:"));

        // Flag-like pattern guarded by `--`
        let flag_m = rg
            .execute(json!({"pattern": "-e", "fixed_strings": true}), &ctx)
            .await
            .unwrap();
        assert!(!flag_m.is_error);
        assert_eq!(flag_m.metadata["exit_code"], json!(0));
        assert!(flag_m.content.contains("a.rs"));

        // Exit 1 -> zero matches, NOT an error!
        let m1 = rg
            .execute(json!({"pattern": "definitely_not_found_xyz_123"}), &ctx)
            .await
            .unwrap();
        assert!(!m1.is_error);
        assert_eq!(m1.metadata["exit_code"], json!(1));
        assert_eq!(m1.metadata["match_count"], json!(0));

        // Exit 2 -> invalid regex -> is_error = true
        let m2 = rg
            .execute(json!({"pattern": "(unclosed"}), &ctx)
            .await
            .unwrap();
        assert!(m2.is_error);
        assert_eq!(m2.metadata["exit_code"], json!(2));

        // Path traversal blocked
        assert!(
            rg.execute(json!({"pattern": "x", "path": "../"}), &ctx)
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn audited_rg_mock_script_verifies_args_and_missing_binary() {
        let dir = tempdir().unwrap();
        let ws = dir.path().join("ws");
        fs::create_dir_all(&ws).unwrap();
        fs::write(ws.join("f.txt"), "hello").unwrap();

        let args_log = dir.path().join("rg_args.log");
        let mock_rg = write_exec_script(
            dir.path(),
            "mock_rg",
            &format!(
                "#!/bin/sh\nprintf '%s\\n' \"$@\" > \"{}\"\necho 'f.txt'\nexit 0\n",
                args_log.display()
            ),
        );

        let ctx = test_ctx(&ws);
        let tool = AuditedRgTool::with_binary(&mock_rg);
        let res = tool
            .execute(json!({"pattern": "hello", "glob": "*.txt"}), &ctx)
            .await
            .unwrap();
        assert!(!res.is_error);
        let logged = fs::read_to_string(&args_log).unwrap();
        assert!(logged.contains("--files-with-matches"));
        assert!(logged.contains("--glob"));
        assert!(logged.contains("--\nhello\n"));

        let missing = AuditedRgTool::with_binary(dir.path().join("no_such_rg"))
            .execute(json!({"pattern": "hello"}), &ctx)
            .await
            .unwrap_err();
        assert!(matches!(missing, qioqio_core::CoreError::Tool { .. }));
    }

    #[tokio::test]
    async fn ast_grep_wrapper_missing_probe_and_mock_execution() {
        let dir = tempdir().unwrap();
        let ws = dir.path().join("ws");
        fs::create_dir_all(&ws).unwrap();
        fs::write(ws.join("main.rs"), "fn main() {}\n").unwrap();
        let ctx = test_ctx(&ws);

        // Missing binary returns structured CoreError::Tool (from ToolError::BinaryNotFound)
        let missing_tool = AstGrepWrapperTool::with_probe_candidates(vec![
            "nonexistent-ast-grep-bin-1".to_owned(),
            "nonexistent-ast-grep-bin-2".to_owned(),
        ]);
        let err = missing_tool
            .execute(json!({"pattern": "fn $NAME()"}), &ctx)
            .await
            .unwrap_err();
        assert!(
            matches!(err, qioqio_core::CoreError::Tool { ref tool_name, .. } if tool_name == "ast_grep_wrapper")
        );

        // Rejects a fake `sg` (like shadow-utils sg) whose `--version` lacks `ast-grep`
        let bin_dir = dir.path().join("bin");
        fs::create_dir_all(&bin_dir).unwrap();
        let sg_shadow = write_exec_script(
            &bin_dir,
            "sg",
            "#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then echo 'shadow-utils 1.0'; exit 0; fi\nexit 99\n",
        );
        let shadow_probe = AstGrepWrapperTool::with_probe_candidates(vec![
            sg_shadow.display().to_string(),
        ]);
        let err_shadow = shadow_probe
            .execute(json!({"pattern": "fn $X()"}), &ctx)
            .await
            .unwrap_err();
        assert!(matches!(err_shadow, qioqio_core::CoreError::Tool { .. }));

        // Valid mock script: exit 0, exit 1, exit 2
        let args_log = dir.path().join("sg_args.log");
        let mock_sg = write_exec_script(
            &bin_dir,
            "ast-grep-mock",
            &format!(
                r#"#!/bin/sh
if [ "$1" = "--version" ]; then
  echo "ast-grep 0.30.0"
  exit 0
fi
printf '%s\n' "$@" > "{}"
case "$*" in
  *NO_MATCH*)
    exit 1
    ;;
  *BAD_SYNTAX*)
    echo "invalid pattern" >&2
    exit 2
    ;;
  *)
    echo '[{{"file":"main.rs","text":"fn main() {{}}"}}]'
    exit 0
    ;;
esac
"#,
                args_log.display()
            ),
        );

        // Probe fallback: missing first candidate, falls back to mock_sg
        let fallback_tool = AstGrepWrapperTool::with_probe_candidates(vec![
            "definitely-missing-ast-grep-xyz".to_owned(),
            mock_sg.display().to_string(),
        ]);
        let ok = fallback_tool
            .execute(json!({"pattern": "fn $NAME()", "lang": "rust"}), &ctx)
            .await
            .unwrap();
        assert!(!ok.is_error);
        assert_eq!(ok.metadata["exit_code"], json!(0));
        assert!(ok.content.contains("main.rs"));
        let logged = fs::read_to_string(&args_log).unwrap();
        assert!(logged.contains("run\n--pattern\nfn $NAME()\n--lang\nrust\n--json\n"));

        // Exit 1 -> empty, is_error = false
        let explicit = AstGrepWrapperTool::with_binary(&mock_sg);
        let empty = explicit
            .execute(json!({"pattern": "NO_MATCH"}), &ctx)
            .await
            .unwrap();
        assert!(!empty.is_error);
        assert_eq!(empty.metadata["exit_code"], json!(1));

        // Exit 2 -> is_error = true + stderr
        let bad = explicit
            .execute(json!({"pattern": "BAD_SYNTAX"}), &ctx)
            .await
            .unwrap();
        assert!(bad.is_error);
        assert_eq!(bad.metadata["exit_code"], json!(2));
        assert!(bad.content.contains("invalid pattern"));
    }

    #[tokio::test]
    async fn audited_rg_enforces_denied_paths_and_symlinks_across_all_modes() {
        use qioqio_core::{SandboxHandle, SandboxKind};
        use std::collections::BTreeMap;
        use std::os::unix::fs::symlink;

        let dir = tempdir().unwrap();
        let ws = dir.path().join("ws");
        fs::create_dir_all(ws.join("secrets")).unwrap();
        fs::create_dir_all(ws.join("other/secrets")).unwrap();
        fs::write(ws.join("public.txt"), "SHARED_TOKEN public_val\n").unwrap();
        fs::write(ws.join("other/secrets/ok.txt"), "SHARED_TOKEN allowed_nested\n").unwrap();
        fs::write(ws.join("secrets/key.txt"), "SHARED_TOKEN PRIVATE_CRED=hunter2\n").unwrap();
        symlink(ws.join("secrets"), ws.join("link_to_secrets")).unwrap();
        symlink(ws.join("secrets/key.txt"), ws.join("link_to_key.txt")).unwrap();

        let mut ctx = test_ctx(&ws);
        ctx.sandbox_handle = Some(SandboxHandle {
            id: "sb-rg".to_owned(),
            kind: SandboxKind::Local,
            workspace_root: ws.clone(),
            work_dir: ws.clone(),
            branch: None,
            container_id: None,
            writable_paths: vec![],
            denied_paths: vec![ws.join("secrets")],
            network_allowed: false,
            metadata: BTreeMap::new(),
        });

        let rg = AuditedRgTool::new();
        for mode in ["files_with_matches", "content", "count"] {
            // Mixed matches: public.txt + other/secrets/ok.txt kept; secrets/key.txt + symlinks excluded
            let out = rg
                .execute(
                    json!({"pattern": "SHARED_TOKEN", "path": ".", "mode": mode, "glob": "*"}),
                    &ctx,
                )
                .await
                .unwrap();
            assert!(!out.is_error, "mode={mode}");
            assert_eq!(out.metadata["exit_code"], json!(0));
            assert!(out.content.contains("public.txt"), "mode={mode}: {}", out.content);
            assert!(
                out.content.contains("other/secrets/ok.txt"),
                "nested non-denied dir with same name should remain visible: {}",
                out.content
            );
            assert!(!out.content.contains("PRIVATE_CRED"), "mode={mode} leaked secret");
            assert!(!out.content.contains("key.txt"), "mode={mode} leaked denied filename");

            // All matches inside denied_paths -> clean empty zero-match output (exit_code = 1, is_error = false)
            let only_denied = rg
                .execute(
                    json!({"pattern": "PRIVATE_CRED", "path": ".", "mode": mode}),
                    &ctx,
                )
                .await
                .unwrap();
            assert!(!only_denied.is_error, "mode={mode}");
            assert_eq!(only_denied.metadata["exit_code"], json!(1));
            assert_eq!(only_denied.metadata["match_count"], json!(0));
            assert!(!only_denied.content.contains("PRIVATE_CRED"));
            assert!(!only_denied.content.contains("key.txt"));
        }

        // Post-filter defense-in-depth: even if a binary ignores --glob and emits denied & symlink paths
        let mock_leaky_rg = write_exec_script(
            dir.path(),
            "leaky_rg",
            r#"#!/bin/sh
mode="files"
for a in "$@"; do
  case "$a" in
    --line-number) mode="content" ;;
    --count) mode="count" ;;
  esac
done
case "$mode" in
  files)
    echo "secrets/key.txt"
    echo "link_to_secrets/key.txt"
    echo "link_to_key.txt"
    echo "public.txt"
    ;;
  content)
    echo "secrets/key.txt:1:1:PRIVATE_CRED=hunter2"
    echo "link_to_secrets/key.txt:1:1:PRIVATE_CRED=hunter2"
    echo "link_to_key.txt:1:1:PRIVATE_CRED=hunter2"
    echo "public.txt:1:1:SHARED_TOKEN public_val"
    ;;
  count)
    echo "secrets/key.txt:1"
    echo "link_to_secrets/key.txt:1"
    echo "link_to_key.txt:1"
    echo "public.txt:1"
    ;;
esac
exit 0
"#,
        );
        let mock_tool = AuditedRgTool::with_binary(&mock_leaky_rg);
        for mode in ["files_with_matches", "content", "count"] {
            let res = mock_tool
                .execute(json!({"pattern": "anything", "path": ".", "mode": mode}), &ctx)
                .await
                .unwrap();
            assert!(!res.is_error);
            assert_eq!(res.metadata["match_count"], json!(1));
            assert!(res.content.contains("public.txt"));
            assert!(!res.content.contains("secrets/"));
            assert!(!res.content.contains("link_to_secrets"));
            assert!(!res.content.contains("link_to_key"));
            assert!(!res.content.contains("PRIVATE_CRED"));
        }
    }

    #[tokio::test]
    async fn ast_grep_wrapper_enforces_denied_paths_json_and_text_modes() {
        use qioqio_core::{SandboxHandle, SandboxKind};
        use std::collections::BTreeMap;
        use std::os::unix::fs::symlink;

        let dir = tempdir().unwrap();
        let ws = dir.path().join("ws");
        fs::create_dir_all(ws.join("src")).unwrap();
        fs::create_dir_all(ws.join("secrets")).unwrap();
        fs::write(ws.join("src/ok.rs"), "fn ok() {}\n").unwrap();
        fs::write(ws.join("secrets/secret.rs"), "fn secret() {}\n").unwrap();
        symlink(ws.join("secrets"), ws.join("link_to_secrets")).unwrap();

        let mut ctx = test_ctx(&ws);
        ctx.sandbox_handle = Some(SandboxHandle {
            id: "sb-sg".to_owned(),
            kind: SandboxKind::Local,
            workspace_root: ws.clone(),
            work_dir: ws.clone(),
            branch: None,
            container_id: None,
            writable_paths: vec![],
            denied_paths: vec![ws.join("secrets")],
            network_allowed: false,
            metadata: BTreeMap::new(),
        });

        let mock_sg = write_exec_script(
            dir.path(),
            "mock_ast_grep_denied",
            r#"#!/bin/sh
case "$*" in
  *ONLY_DENIED_JSON*)
    echo '[{"file":"secrets/secret.rs","text":"fn secret() {}"},{"path":"link_to_secrets/secret.rs","text":"fn secret() {}"}]'
    exit 0
    ;;
  *JSONL_STREAM*)
    echo '{"file":"secrets/secret.rs","text":"fn secret() {}"}'
    echo '{"path":"link_to_secrets/secret.rs","text":"fn secret() {}"}'
    echo '{"file":"src/ok.rs","text":"fn ok() {}"}'
    exit 0
    ;;
  *--json*)
    echo '[{"file":"secrets/secret.rs","text":"fn secret() {}"},{"file":"link_to_secrets/secret.rs","text":"fn secret() {}"},{"file":"src/ok.rs","text":"fn ok() {}"}]'
    exit 0
    ;;
  *ONLY_DENIED_TEXT*)
    echo "secrets/secret.rs:1:1:fn secret() {}"
    echo "link_to_secrets/secret.rs"
    echo "1 │ fn secret() {}"
    echo "  │ ^^^^^^^^^^^^^^"
    exit 0
    ;;
  *)
    echo "secrets/secret.rs:1:1:fn secret() {}"
    echo "link_to_secrets/secret.rs"
    echo "1 │ fn secret() {}"
    echo "  │ ^^^^^^^^^^^^^^"
    echo ""
    echo "src/ok.rs:1:1:fn ok() {}"
    exit 0
    ;;
esac
"#,
        );
        let tool = AstGrepWrapperTool::with_binary(&mock_sg);

        // 1) JSON array mode: drops denied + symlinked, keeps allowed, updates match_count
        let json_mixed = tool
            .execute(json!({"pattern": "fn $X()", "path": ".", "json": true}), &ctx)
            .await
            .unwrap();
        assert!(!json_mixed.is_error);
        assert_eq!(json_mixed.metadata["match_count"], json!(1));
        let arr: Value = serde_json::from_str(&json_mixed.content).unwrap();
        assert_eq!(arr.as_array().unwrap().len(), 1);
        assert_eq!(arr[0]["file"], json!("src/ok.rs"));

        // 2) JSON array mode when all matches are denied -> returns "[]" with is_error = false
        let json_all_denied = tool
            .execute(
                json!({"pattern": "ONLY_DENIED_JSON", "path": ".", "json": true}),
                &ctx,
            )
            .await
            .unwrap();
        assert!(!json_all_denied.is_error);
        assert_eq!(json_all_denied.content, "[]");
        assert_eq!(json_all_denied.metadata["match_count"], json!(0));

        // 3) JSON-lines stream mode
        let jsonl = tool
            .execute(
                json!({"pattern": "JSONL_STREAM", "path": ".", "json": true}),
                &ctx,
            )
            .await
            .unwrap();
        assert!(!jsonl.is_error);
        assert_eq!(jsonl.metadata["match_count"], json!(1));
        let jsonl_arr: Value = serde_json::from_str(&jsonl.content).unwrap();
        assert_eq!(jsonl_arr.as_array().unwrap().len(), 1);
        assert_eq!(jsonl_arr[0]["file"], json!("src/ok.rs"));

        // 4) Text mode (json: false): drops denied lines and heading blocks, keeps src/ok.rs
        let text_mixed = tool
            .execute(json!({"pattern": "fn $X()", "path": ".", "json": false}), &ctx)
            .await
            .unwrap();
        assert!(!text_mixed.is_error);
        assert!(text_mixed.content.contains("src/ok.rs"));
        assert!(!text_mixed.content.contains("secrets/"));
        assert!(!text_mixed.content.contains("link_to_secrets"));
        assert!(!text_mixed.content.contains("fn secret"));

        // 5) Text mode when all matches are denied -> clean empty output, is_error = false
        let text_all_denied = tool
            .execute(
                json!({"pattern": "ONLY_DENIED_TEXT", "path": ".", "json": false}),
                &ctx,
            )
            .await
            .unwrap();
        assert!(!text_all_denied.is_error);
        assert_eq!(text_all_denied.content, "");
        assert_eq!(text_all_denied.metadata["match_count"], json!(0));
    }

    #[tokio::test]
    async fn ast_grep_wrapper_enforces_denied_paths_whitespace_and_fail_closed_json() {
        use qioqio_core::{SandboxHandle, SandboxKind};
        use std::collections::BTreeMap;

        let dir = tempdir().unwrap();
        let ws = dir.path().join("ws");
        fs::create_dir_all(ws.join("secrets")).unwrap();
        fs::create_dir_all(ws.join("allowed dir")).unwrap();
        fs::write(
            ws.join("secrets/my secret.rs"),
            "fn space_leak() {}\n",
        )
        .unwrap();
        fs::write(
            ws.join("allowed dir/my file.rs"),
            "fn ok() {}\nlet note = \"secrets/my secret.rs:1:1:literal\";\n",
        )
        .unwrap();

        let mut ctx = test_ctx(&ws);
        ctx.sandbox_handle = Some(SandboxHandle {
            id: "sb-sg-ws".to_owned(),
            kind: SandboxKind::Local,
            workspace_root: ws.clone(),
            work_dir: ws.clone(),
            branch: None,
            container_id: None,
            writable_paths: vec![],
            denied_paths: vec![ws.join("secrets")],
            network_allowed: false,
            metadata: BTreeMap::new(),
        });

        let mock_sg = write_exec_script(
            dir.path(),
            "mock_ast_grep_spaces",
            r#"#!/bin/sh
case "$*" in
  *HEADING_SPACES*)
    echo "secrets/my secret.rs"
    echo "1 │ fn space_leak() {}"
    echo "  │ ^^^^^^^^^^^^^^^^^^"
    echo "^^^^^^^^^^^^^^^^^^^^^^"
    echo ""
    echo "allowed dir/my file.rs"
    echo "1 │ fn ok() {}"
    echo "2 │ let note = \"secrets/my secret.rs:1:1:literal\";"
    echo "  │ ^^^^^^^^^^"
    exit 0
    ;;
  *COLON_SPACES*)
    echo "secrets/my secret.rs:1:1:fn space_leak() {}"
    echo "secrets/my secret.rs:1:fn space_leak_no_col() {}"
    echo "allowed dir/my file.rs:1:1:fn ok() {}"
    exit 0
    ;;
  *JSON_MISSING_PATH*)
    echo '[{"text":"no_path_leak"},{"file":"secrets/my secret.rs","text":"fn space_leak() {}"},{"file":"allowed dir/my file.rs","text":"fn ok() {}"}]'
    exit 0
    ;;
  *JSONL_MISSING_PATH*)
    echo '{"text":"no_path_stream_leak"}'
    echo '{"path":"secrets/my secret.rs","text":"fn space_leak() {}"}'
    echo '{"file":"allowed dir/my file.rs","text":"fn ok() {}"}'
    exit 0
    ;;
  *)
    exit 1
    ;;
esac
"#,
        );
        let tool = AstGrepWrapperTool::with_binary(&mock_sg);

        // 1) Heading-block mode (json: false) with spaces in denied and allowed paths
        let heading_res = tool
            .execute(
                json!({"pattern": "HEADING_SPACES", "path": ".", "json": false}),
                &ctx,
            )
            .await
            .unwrap();
        assert!(!heading_res.is_error);
        assert!(heading_res.content.contains("allowed dir/my file.rs"));
        assert!(heading_res.content.contains("1 │ fn ok() {}"));
        assert!(
            heading_res
                .content
                .contains("2 │ let note = \"secrets/my secret.rs:1:1:literal\";")
        );
        assert!(!heading_res.content.contains("fn space_leak"));
        assert!(!heading_res.content.contains("^^^^^^^^^^^^^^^^^^"));
        assert!(
            !heading_res
                .content
                .lines()
                .any(|l| l.trim() == "secrets/my secret.rs")
        );

        // 2) Colon-line mode (json: false) with spaces in denied and allowed paths
        let colon_res = tool
            .execute(
                json!({"pattern": "COLON_SPACES", "path": ".", "json": false}),
                &ctx,
            )
            .await
            .unwrap();
        assert!(!colon_res.is_error);
        assert_eq!(
            colon_res.content,
            "allowed dir/my file.rs:1:1:fn ok() {}"
        );

        // 3) JSON array fail-closed when objects lack file/path metadata
        let json_res = tool
            .execute(
                json!({"pattern": "JSON_MISSING_PATH", "path": ".", "json": true}),
                &ctx,
            )
            .await
            .unwrap();
        assert!(!json_res.is_error);
        assert_eq!(json_res.metadata["match_count"], json!(1));
        let arr: Value = serde_json::from_str(&json_res.content).unwrap();
        assert_eq!(arr.as_array().unwrap().len(), 1);
        assert_eq!(arr[0]["file"], json!("allowed dir/my file.rs"));

        // 4) JSON-lines fail-closed when objects lack file/path metadata
        let jsonl_res = tool
            .execute(
                json!({"pattern": "JSONL_MISSING_PATH", "path": ".", "json": true}),
                &ctx,
            )
            .await
            .unwrap();
        assert!(!jsonl_res.is_error);
        assert_eq!(jsonl_res.metadata["match_count"], json!(1));
        let jsonl_arr: Value = serde_json::from_str(&jsonl_res.content).unwrap();
        assert_eq!(jsonl_arr.as_array().unwrap().len(), 1);
        assert_eq!(jsonl_arr[0]["file"], json!("allowed dir/my file.rs"));
    }
}
