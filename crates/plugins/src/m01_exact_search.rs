use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use qioqio_core::{
    CoreError, CoreResult, Durability, ExecRequest, HarnessPlugin, PluginMetadata, Tool,
    ToolContext, ToolOutput, ToolSpec,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::process::Command;

pub const PLUGIN_ID: &str = "m01_exact_search";

fn default_true() -> bool {
    true
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExactSearchConfig {
    pub rg_binary: PathBuf,
    pub ast_grep_binary: Option<PathBuf>,
    #[serde(default = "default_true")]
    pub enable_ast_grep: bool,
    pub default_max_results: usize,
    pub timeout_ms: u64,
    pub allow_outside_workdir: bool,
}

impl Default for ExactSearchConfig {
    fn default() -> Self {
        Self {
            rg_binary: PathBuf::from("rg"),
            ast_grep_binary: None,
            enable_ast_grep: true,
            default_max_results: 100,
            timeout_ms: 15_000,
            allow_outside_workdir: false,
        }
    }
}

pub struct ExactSearchPlugin {
    meta: PluginMetadata,
    config: ExactSearchConfig,
}

impl ExactSearchPlugin {
    pub fn new(config: ExactSearchConfig) -> Self {
        Self {
            meta: PluginMetadata {
                id: PLUGIN_ID.to_owned(),
                name: "exact_search".to_owned(),
                version: "0.1.0".to_owned(),
                durability: Durability::Substrate,
                description: "Audited ripgrep (files_with_matches default, exit 1 vs 2) and zero-index ast-grep wrapper.".to_owned(),
            },
            config,
        }
    }

    pub fn config(&self) -> &ExactSearchConfig {
        &self.config
    }
}

impl Default for ExactSearchPlugin {
    fn default() -> Self {
        Self::new(ExactSearchConfig::default())
    }
}

#[async_trait]
impl HarnessPlugin for ExactSearchPlugin {
    fn metadata(&self) -> &PluginMetadata {
        &self.meta
    }

    fn tools(&self) -> Vec<Arc<dyn Tool>> {
        let mut tools: Vec<Arc<dyn Tool>> = vec![Arc::new(AuditedRgTool {
            config: self.config.clone(),
        })];
        if self.config.enable_ast_grep {
            tools.push(Arc::new(AstGrepTool {
                config: self.config.clone(),
            }));
        }
        tools
    }
}

pub struct AuditedRgTool {
    config: ExactSearchConfig,
}

impl AuditedRgTool {
    pub fn new(config: ExactSearchConfig) -> Self {
        Self { config }
    }
}

pub struct AstGrepTool {
    config: ExactSearchConfig,
}

impl AstGrepTool {
    pub fn new(config: ExactSearchConfig) -> Self {
        Self { config }
    }
}

#[derive(Debug)]
struct CliOutcome {
    exit_code: i32,
    stdout: String,
    stderr: String,
    timed_out: bool,
}

enum CliRunResult {
    NotFound(String),
    Completed(CliOutcome),
}

fn lexical_normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::Prefix(p) => out.push(p.as_os_str()),
            Component::RootDir => out.push(Component::RootDir.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    out.push(Component::ParentDir.as_os_str());
                }
            }
            Component::Normal(seg) => out.push(seg),
        }
    }
    out
}

fn canonicalize_with_nonexistent_tail(path: &Path) -> std::io::Result<PathBuf> {
    if path.exists() {
        return std::fs::canonicalize(path);
    }
    let mut current = path.to_path_buf();
    let mut tail = Vec::new();
    while !current.exists() {
        let Some(name) = current.file_name() else {
            return Ok(lexical_normalize(path));
        };
        tail.push(name.to_os_string());
        if !current.pop() {
            return Ok(lexical_normalize(path));
        }
    }
    let mut base = std::fs::canonicalize(&current)?;
    for seg in tail.into_iter().rev() {
        base.push(seg);
    }
    Ok(base)
}

fn resolve_contained_target(
    work_dir: &Path,
    raw_target: &str,
    allow_outside_workdir: bool,
) -> CoreResult<String> {
    let req_path = Path::new(raw_target);
    let candidate = if req_path.is_absolute() {
        req_path.to_path_buf()
    } else {
        work_dir.join(req_path)
    };

    if !allow_outside_workdir {
        let canon_root = canonicalize_with_nonexistent_tail(work_dir).map_err(|e| {
            CoreError::SafetyViolation(format!(
                "cannot canonicalize work_dir '{}': {e}",
                work_dir.display()
            ))
        })?;
        let canon_target = canonicalize_with_nonexistent_tail(&candidate).map_err(|e| {
            CoreError::SafetyViolation(format!(
                "cannot canonicalize target '{}': {e}",
                candidate.display()
            ))
        })?;
        if !canon_target.starts_with(&canon_root) {
            return Err(CoreError::SafetyViolation(format!(
                "path '{}' escapes work_dir '{}'",
                raw_target,
                work_dir.display()
            )));
        }
    }

    Ok(raw_target.to_owned())
}

async fn run_cli_in_context(
    ctx: &ToolContext,
    program: &Path,
    args: &[String],
    timeout_ms: u64,
) -> CoreResult<CliRunResult> {
    let prog_str = program.to_string_lossy().into_owned();
    if let (Some(sb), Some(handle)) = (&ctx.sandbox, &ctx.sandbox_handle) {
        let mut req = ExecRequest::new(prog_str.clone(), args.to_vec());
        req.cwd = Some(ctx.work_dir.clone());
        req.env = ctx.env.clone();
        req.timeout_ms = Some(timeout_ms);
        req.max_output_bytes = Some(1_048_576);
        match sb.exec(handle, req).await {
            Ok(out) => {
                return Ok(CliRunResult::Completed(CliOutcome {
                    exit_code: out.exit_code,
                    stdout: out.stdout,
                    stderr: out.stderr,
                    timed_out: out.timed_out,
                }));
            }
            Err(CoreError::NotFound(msg)) => return Ok(CliRunResult::NotFound(msg)),
            Err(err) => return Err(err),
        }
    }

    let mut cmd = Command::new(program);
    cmd.args(args)
        .current_dir(&ctx.work_dir)
        .env_clear()
        .envs(&ctx.env)
        .kill_on_drop(true);
    // Preserve PATH if caller's ToolContext.env didn't set it explicitly so host binaries resolve
    if !ctx.env.contains_key("PATH")
        && let Ok(path_val) = std::env::var("PATH")
    {
        cmd.env("PATH", path_val);
    }

    let fut = cmd.output();
    match tokio::time::timeout(Duration::from_millis(timeout_ms), fut).await {
        Err(_) => Ok(CliRunResult::Completed(CliOutcome {
            exit_code: -1,
            stdout: String::new(),
            stderr: format!("command '{prog_str}' timed out after {timeout_ms}ms"),
            timed_out: true,
        })),
        Ok(Err(err)) if err.kind() == std::io::ErrorKind::NotFound => {
            Ok(CliRunResult::NotFound(err.to_string()))
        }
        Ok(Err(err)) => Err(CoreError::Io(err)),
        Ok(Ok(output)) => Ok(CliRunResult::Completed(CliOutcome {
            exit_code: output.status.code().unwrap_or(-1),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
            timed_out: false,
        })),
    }
}

async fn verify_ast_grep_binary(ctx: &ToolContext, binary: &Path, timeout_ms: u64) -> bool {
    let args = vec!["--version".to_owned()];
    match run_cli_in_context(ctx, binary, &args, timeout_ms.min(3_000)).await {
        Ok(CliRunResult::Completed(out)) => {
            out.exit_code == 0 && out.stdout.to_lowercase().contains("ast-grep")
        }
        _ => false,
    }
}

async fn resolve_ast_grep_binary(
    ctx: &ToolContext,
    config: &ExactSearchConfig,
) -> Option<PathBuf> {
    if let Some(configured) = &config.ast_grep_binary {
        if verify_ast_grep_binary(ctx, configured, config.timeout_ms).await {
            return Some(configured.clone());
        }
        return None;
    }

    for candidate in ["ast-grep", "sg"] {
        let p = PathBuf::from(candidate);
        if verify_ast_grep_binary(ctx, &p, config.timeout_ms).await {
            return Some(p);
        }
    }
    None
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
        let target_rel =
            resolve_contained_target(&ctx.work_dir, raw_path, self.config.allow_outside_workdir)?;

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

#[cfg(test)]
mod tests {
    use super::*;
    use qioqio_core::{AgentId, SessionId};
    use tempfile::TempDir;

    fn test_ctx(dir: &Path) -> ToolContext {
        ToolContext::new(SessionId::new(), AgentId::from_string("a1"), dir.to_path_buf())
    }

    #[tokio::test]
    async fn m01_rg_exit_codes_modes_and_path_traversal() {
        let dir = TempDir::new().unwrap();
        std::fs::write(dir.path().join("alpha.rs"), "fn target_fn() {}\nlet x = 1;\n").unwrap();
        std::fs::write(dir.path().join("beta.rs"), "fn target_fn() {}\n").unwrap();

        let plugin = ExactSearchPlugin::default();
        assert_eq!(plugin.metadata().durability, Durability::Substrate);
        let tools = plugin.tools();
        let rg = tools.iter().find(|t| t.spec().name == "audited_rg").unwrap();
        assert!(rg.is_concurrency_safe());

        let ctx = test_ctx(dir.path());

        // Exit 0 default files_with_matches
        let out = rg
            .execute(json!({"pattern": "target_fn"}), &ctx)
            .await
            .unwrap();
        assert!(!out.is_error);
        assert_eq!(out.metadata.get("exit_code"), Some(&json!(0)));
        assert_eq!(out.metadata.get("mode"), Some(&json!("files_with_matches")));
        assert!(out.content.contains("alpha.rs"));
        assert!(out.content.contains("beta.rs"));
        assert!(!out.content.contains("fn target_fn"));

        // Matches mode
        let out_m = rg
            .execute(json!({"pattern": "target_fn", "mode": "matches"}), &ctx)
            .await
            .unwrap();
        assert!(!out_m.is_error);
        assert!(out_m.content.contains("fn target_fn"));

        // Exit 1 -> non-error empty result
        let out_empty = rg
            .execute(json!({"pattern": "definitely_absent_xyz_999"}), &ctx)
            .await
            .unwrap();
        assert!(!out_empty.is_error);
        assert_eq!(out_empty.metadata.get("exit_code"), Some(&json!(1)));
        assert_eq!(out_empty.metadata.get("match_count"), Some(&json!(0)));

        // Exit 2 -> real error (invalid regex)
        let out_err = rg
            .execute(json!({"pattern": "[unclosed_regex"}), &ctx)
            .await
            .unwrap();
        assert!(out_err.is_error);
        assert_eq!(out_err.metadata.get("exit_code"), Some(&json!(2)));

        // Path traversal rejected fail-closed
        let err = rg
            .execute(
                json!({"pattern": "root", "path": "../../etc/passwd"}),
                &ctx,
            )
            .await
            .unwrap_err();
        assert!(matches!(err, CoreError::SafetyViolation(_)));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn m01_ast_grep_absent_and_mock_binary() {
        use std::os::unix::fs::PermissionsExt;

        let dir = TempDir::new().unwrap();
        let ctx = test_ctx(dir.path());

        // 1. Non-existent ast-grep degrades cleanly without panicking
        let missing_cfg = ExactSearchConfig {
            ast_grep_binary: Some(dir.path().join("no-such-ast-grep")),
            ..Default::default()
        };
        let missing_tool = AstGrepTool::new(missing_cfg);
        let out_missing = missing_tool
            .execute(json!({"pattern": "fn $NAME()"}), &ctx)
            .await
            .unwrap();
        assert!(out_missing.is_error);
        assert_eq!(out_missing.metadata.get("available"), Some(&json!(false)));

        // 2. Linux /usr/bin/sg lookalike whose --version lacks "ast-grep" must be rejected
        let fake_sg = dir.path().join("fake-sg");
        std::fs::write(&fake_sg, "#!/bin/sh\necho 'shadow setgroups 1.0'\n").unwrap();
        let mut perms = std::fs::metadata(&fake_sg).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&fake_sg, perms).unwrap();
        let fake_tool = AstGrepTool::new(ExactSearchConfig {
            ast_grep_binary: Some(fake_sg),
            ..Default::default()
        });
        let out_fake = fake_tool
            .execute(json!({"pattern": "fn $NAME()"}), &ctx)
            .await
            .unwrap();
        assert!(out_fake.is_error);
        assert_eq!(out_fake.metadata.get("available"), Some(&json!(false)));

        // 3. Valid mock ast-grep script covering exit 0, 1, 2
        let mock_sg = dir.path().join("mock-ast-grep");
        std::fs::write(
            &mock_sg,
            r#"#!/bin/sh
if [ "$1" = "--version" ]; then
  echo "ast-grep 0.30.0"
  exit 0
fi
case "$*" in
  *MATCH_EMPTY*)
    exit 1
    ;;
  *MATCH_ERR*)
    echo "invalid syntax" >&2
    exit 2
    ;;
  *)
    echo '[{"file":"a.rs","text":"fn demo()"},{"file":"b.rs","text":"fn demo2()"}]'
    exit 0
    ;;
esac
"#,
        )
        .unwrap();
        let mut perms = std::fs::metadata(&mock_sg).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&mock_sg, perms).unwrap();

        let mock_tool = AstGrepTool::new(ExactSearchConfig {
            ast_grep_binary: Some(mock_sg),
            ..Default::default()
        });

        let ok = mock_tool
            .execute(json!({"pattern": "fn demo()", "max_results": 1}), &ctx)
            .await
            .unwrap();
        assert!(!ok.is_error);
        assert_eq!(ok.metadata.get("match_count"), Some(&json!(1)));
        assert_eq!(ok.metadata.get("truncated"), Some(&json!(true)));
        assert!(ok.content.contains("a.rs"));

        let empty = mock_tool
            .execute(json!({"pattern": "MATCH_EMPTY"}), &ctx)
            .await
            .unwrap();
        assert!(!empty.is_error);
        assert_eq!(empty.metadata.get("exit_code"), Some(&json!(1)));

        let err = mock_tool
            .execute(json!({"pattern": "MATCH_ERR"}), &ctx)
            .await
            .unwrap();
        assert!(err.is_error);
        assert_eq!(err.metadata.get("exit_code"), Some(&json!(2)));

        // 4. Reject leading '-' target paths to prevent ast-grep flag injection
        for flag_path in ["--update-all", "-U", "  --update-all"] {
            let inj = mock_tool
                .execute(json!({"pattern": "fn demo()", "path": flag_path}), &ctx)
                .await
                .unwrap_err();
            assert!(
                matches!(inj, CoreError::SafetyViolation(_)),
                "expected SafetyViolation for '{flag_path}', got {inj:?}"
            );
        }
    }
}
