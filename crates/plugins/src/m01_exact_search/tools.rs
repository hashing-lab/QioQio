use std::collections::BTreeMap;

use async_trait::async_trait;
use qioqio_core::{CoreError, CoreResult, Tool, ToolContext, ToolOutput, ToolSpec};
use serde_json::{Value, json};

use super::cli::{
    CliRunResult, resolve_ast_grep_binary, resolve_contained_target, run_cli_in_context,
};
use super::plugin::ExactSearchConfig;

pub struct AuditedRgTool {
    pub(super) config: ExactSearchConfig,
}

impl AuditedRgTool {
    pub fn new(config: ExactSearchConfig) -> Self {
        Self { config }
    }
}

pub struct AstGrepTool {
    pub(super) config: ExactSearchConfig,
}

impl AstGrepTool {
    pub fn new(config: ExactSearchConfig) -> Self {
        Self { config }
    }
}

fn rg_schema() -> BTreeMap<String, Value> {
    let mut map = BTreeMap::new();
    map.insert("type".to_owned(), json!("object"));
    map.insert(
        "properties".to_owned(),
        json!({
            "pattern": { "type": "string", "description": "Regex or literal search pattern" },
            "path": { "type": "string", "description": "Relative directory or file within work_dir (default '.')" },
            "mode": {
                "type": "string",
                "enum": ["files_with_matches", "matches", "count"],
                "description": "Search output mode (default: files_with_matches)"
            },
            "glob": { "type": "string", "description": "Optional ripgrep glob filter" },
            "case_insensitive": { "type": "boolean", "description": "Case-insensitive search" },
            "fixed_strings": { "type": "boolean", "description": "Treat pattern as literal fixed string" },
            "max_results": { "type": "integer", "minimum": 1, "maximum": 500 }
        }),
    );
    map.insert("required".to_owned(), json!(["pattern"]));
    map
}

fn ast_grep_schema() -> BTreeMap<String, Value> {
    let mut map = BTreeMap::new();
    map.insert("type".to_owned(), json!("object"));
    map.insert(
        "properties".to_owned(),
        json!({
            "pattern": { "type": "string", "description": "Structural ast-grep pattern" },
            "lang": { "type": "string", "description": "Optional language hint (e.g. rust, python, ts)" },
            "path": { "type": "string", "description": "Relative directory or file within work_dir (default '.')" },
            "max_results": { "type": "integer", "minimum": 1, "maximum": 500 }
        }),
    );
    map.insert("required".to_owned(), json!(["pattern"]));
    map
}

#[async_trait]
impl Tool for AuditedRgTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec::new(
            "audited_rg",
            "Audited ripgrep search defaulting to files_with_matches and distinguishing exit 1 (no matches) from exit 2 (error).",
            rg_schema(),
        )
        .with_read_only(true)
        .with_tags(vec![
            "search".to_owned(),
            "ripgrep".to_owned(),
            "exact".to_owned(),
        ])
    }

    fn is_concurrency_safe(&self) -> bool {
        true
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> CoreResult<ToolOutput> {
        let pattern = args
            .get("pattern")
            .and_then(Value::as_str)
            .ok_or_else(|| CoreError::tool("audited_rg", "missing required string 'pattern'"))?;
        if pattern.is_empty() {
            return Err(CoreError::tool("audited_rg", "'pattern' must not be empty"));
        }

        let raw_path = args.get("path").and_then(Value::as_str).unwrap_or(".");
        let target_rel = resolve_contained_target(
            &ctx.session_id,
            &ctx.work_dir,
            raw_path,
            self.config.allow_outside_workdir,
        )?;

        let mode = args
            .get("mode")
            .and_then(Value::as_str)
            .unwrap_or("files_with_matches");

        let max_results = args
            .get("max_results")
            .and_then(Value::as_u64)
            .and_then(|v| usize::try_from(v).ok())
            .unwrap_or(self.config.default_max_results)
            .clamp(1, 500);

        let mut rg_args = vec!["--no-heading".to_owned(), "--color=never".to_owned()];
        match mode {
            "files_with_matches" => rg_args.push("--files-with-matches".to_owned()),
            "matches" => {
                rg_args.push("--line-number".to_owned());
                rg_args.push("--column".to_owned());
            }
            "count" => rg_args.push("--count".to_owned()),
            other => {
                return Err(CoreError::tool(
                    "audited_rg",
                    format!("unsupported mode '{other}'"),
                ));
            }
        }

        if args
            .get("case_insensitive")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            rg_args.push("-i".to_owned());
        }
        if args
            .get("fixed_strings")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            rg_args.push("-F".to_owned());
        }
        if let Some(glob) = args.get("glob").and_then(Value::as_str)
            && !glob.is_empty()
        {
            rg_args.push("--glob".to_owned());
            rg_args.push(glob.to_owned());
        }

        rg_args.push("--".to_owned());
        rg_args.push(pattern.to_owned());
        rg_args.push(target_rel);

        let audit_args = rg_args.clone();
        match run_cli_in_context(ctx, &self.config.rg_binary, &rg_args, self.config.timeout_ms)
            .await?
        {
            CliRunResult::NotFound(detail) => Ok(ToolOutput::err(format!(
                "ripgrep binary '{}' not found: {detail}",
                self.config.rg_binary.display()
            ))
            .with_metadata("available", json!(false))),
            CliRunResult::Completed(outcome) => {
                if outcome.timed_out {
                    return Ok(ToolOutput::err(outcome.stderr)
                        .with_metadata("exit_code", json!(outcome.exit_code))
                        .with_metadata("timed_out", json!(true)));
                }
                match outcome.exit_code {
                    0 => {
                        let all_lines: Vec<&str> =
                            outcome.stdout.lines().filter(|l| !l.is_empty()).collect();
                        let total = all_lines.len();
                        let truncated = total > max_results;
                        let body = all_lines
                            .into_iter()
                            .take(max_results)
                            .collect::<Vec<_>>()
                            .join("\n");
                        let shown = body.lines().count();
                        Ok(ToolOutput::ok(body)
                            .with_metadata("exit_code", json!(0))
                            .with_metadata("match_count", json!(shown))
                            .with_metadata("total_lines", json!(total))
                            .with_metadata("truncated", json!(truncated))
                            .with_metadata("mode", json!(mode))
                            .with_metadata("audit_args", json!(audit_args)))
                    }
                    1 => Ok(ToolOutput::ok("No matches found.")
                        .with_metadata("exit_code", json!(1))
                        .with_metadata("match_count", json!(0))
                        .with_metadata("truncated", json!(false))
                        .with_metadata("mode", json!(mode))
                        .with_metadata("audit_args", json!(audit_args))),
                    code => {
                        let err_msg = if outcome.stderr.trim().is_empty() {
                            format!("ripgrep failed (exit {code})")
                        } else {
                            format!("ripgrep failed (exit {code}): {}", outcome.stderr.trim())
                        };
                        Ok(ToolOutput::err(err_msg)
                            .with_metadata("exit_code", json!(code))
                            .with_metadata("mode", json!(mode))
                            .with_metadata("audit_args", json!(audit_args)))
                    }
                }
            }
        }
    }
}

#[async_trait]
impl Tool for AstGrepTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec::new(
            "ast_grep_wrapper",
            "Zero-index structural AST search via ast-grep (gracefully degrades if absent).",
            ast_grep_schema(),
        )
        .with_read_only(true)
        .with_tags(vec![
            "search".to_owned(),
            "ast".to_owned(),
            "structural".to_owned(),
        ])
    }

    fn is_concurrency_safe(&self) -> bool {
        true
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> CoreResult<ToolOutput> {
        let pattern = args
            .get("pattern")
            .and_then(Value::as_str)
            .ok_or_else(|| {
                CoreError::tool("ast_grep_wrapper", "missing required string 'pattern'")
            })?;
        if pattern.is_empty() {
            return Err(CoreError::tool(
                "ast_grep_wrapper",
                "'pattern' must not be empty",
            ));
        }

        let raw_path = args.get("path").and_then(Value::as_str).unwrap_or(".");
        let trimmed_path = raw_path.trim();
        if trimmed_path.starts_with('-') {
            return Err(CoreError::SafetyViolation(format!(
                "ast_grep_wrapper rejected flag-like target path '{raw_path}'"
            )));
        }
        let target_rel = resolve_contained_target(
            &ctx.session_id,
            &ctx.work_dir,
            trimmed_path,
            self.config.allow_outside_workdir,
        )?;

        let max_results = args
            .get("max_results")
            .and_then(Value::as_u64)
            .and_then(|v| usize::try_from(v).ok())
            .unwrap_or(self.config.default_max_results)
            .clamp(1, 500);

        let Some(binary) = resolve_ast_grep_binary(ctx, &self.config).await else {
            return Ok(ToolOutput::err(
                "ast-grep binary not found on PATH; use 'audited_rg' for exact search",
            )
            .with_metadata("available", json!(false)));
        };

        let mut sg_args = vec![
            "run".to_owned(),
            "--pattern".to_owned(),
            pattern.to_owned(),
            "--json=compact".to_owned(),
        ];
        if let Some(lang) = args.get("lang").and_then(Value::as_str)
            && !lang.is_empty()
        {
            sg_args.push("--lang".to_owned());
            sg_args.push(lang.to_owned());
        }
        sg_args.push(target_rel);

        match run_cli_in_context(ctx, &binary, &sg_args, self.config.timeout_ms).await? {
            CliRunResult::NotFound(_) => Ok(ToolOutput::err(
                "ast-grep binary not found on PATH; use 'audited_rg' for exact search",
            )
            .with_metadata("available", json!(false))),
            CliRunResult::Completed(outcome) => {
                if outcome.timed_out {
                    return Ok(ToolOutput::err(outcome.stderr)
                        .with_metadata("exit_code", json!(outcome.exit_code))
                        .with_metadata("timed_out", json!(true)));
                }
                match outcome.exit_code {
                    0 => {
                        let trimmed = outcome.stdout.trim();
                        if trimmed.is_empty() || trimmed == "[]" {
                            return Ok(ToolOutput::ok("No structural AST matches found.")
                                .with_metadata("exit_code", json!(0))
                                .with_metadata("match_count", json!(0))
                                .with_metadata("available", json!(true)));
                        }
                        if let Ok(Value::Array(arr)) = serde_json::from_str::<Value>(trimmed) {
                            let total = arr.len();
                            if total == 0 {
                                return Ok(ToolOutput::ok("No structural AST matches found.")
                                    .with_metadata("exit_code", json!(0))
                                    .with_metadata("match_count", json!(0))
                                    .with_metadata("available", json!(true)));
                            }
                            let truncated = total > max_results;
                            let sliced: Vec<Value> = arr.into_iter().take(max_results).collect();
                            let count = sliced.len();
                            let body = serde_json::to_string_pretty(&sliced)?;
                            return Ok(ToolOutput::ok(body)
                                .with_metadata("exit_code", json!(0))
                                .with_metadata("match_count", json!(count))
                                .with_metadata("truncated", json!(truncated))
                                .with_metadata("available", json!(true)));
                        }
                        // Try JSONL lines
                        let mut parsed = Vec::new();
                        let mut all_jsonl = true;
                        for line in trimmed.lines().filter(|l| !l.trim().is_empty()) {
                            match serde_json::from_str::<Value>(line) {
                                Ok(v) => parsed.push(v),
                                Err(_) => {
                                    all_jsonl = false;
                                    break;
                                }
                            }
                        }
                        if all_jsonl && !parsed.is_empty() {
                            let total = parsed.len();
                            let truncated = total > max_results;
                            let sliced: Vec<Value> = parsed.into_iter().take(max_results).collect();
                            let count = sliced.len();
                            let body = serde_json::to_string_pretty(&sliced)?;
                            return Ok(ToolOutput::ok(body)
                                .with_metadata("exit_code", json!(0))
                                .with_metadata("match_count", json!(count))
                                .with_metadata("truncated", json!(truncated))
                                .with_metadata("available", json!(true)));
                        }
                        let lines: Vec<&str> = trimmed.lines().collect();
                        let truncated = lines.len() > max_results;
                        let body = lines
                            .into_iter()
                            .take(max_results)
                            .collect::<Vec<_>>()
                            .join("\n");
                        Ok(ToolOutput::ok(body)
                            .with_metadata("exit_code", json!(0))
                            .with_metadata("truncated", json!(truncated))
                            .with_metadata("available", json!(true)))
                    }
                    1 => Ok(ToolOutput::ok("No structural AST matches found.")
                        .with_metadata("exit_code", json!(1))
                        .with_metadata("match_count", json!(0))
                        .with_metadata("available", json!(true))),
                    code => {
                        let msg = if outcome.stderr.trim().is_empty() {
                            format!("ast-grep failed (exit {code})")
                        } else {
                            format!("ast-grep failed (exit {code}): {}", outcome.stderr.trim())
                        };
                        Ok(ToolOutput::err(msg)
                            .with_metadata("exit_code", json!(code))
                            .with_metadata("available", json!(true)))
                    }
                }
            }
        }
    }
}
