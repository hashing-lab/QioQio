use std::path::{Path, PathBuf};

use async_trait::async_trait;
use qioqio_core::{CoreResult, Tool, ToolContext, ToolOutput, ToolSpec};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::process::Command;

use crate::error::ToolError;
use crate::fs_tools::{SandboxPathChecker, build_object_schema, resolve_workspace_path};

use super::command::run_command_with_etxtbsy_retry;

const DEFAULT_MAX_RESULTS: usize = 200;
const MAX_RESULTS_CAP: usize = 2000;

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
