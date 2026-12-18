//! Generic stdio MCP configuration loader and connection helper for CLI runs.
//!
//! Supports:
//! 1. Trusted workspace `.mcp.json` (strictly gated by `ProgressiveSkillsPlugin::load_mcp_config`,
//!    so untrusted repositories can never smuggle arbitrary MCP server commands).
//! 2. Explicit operator-provided `--mcp-config <path>` JSON files (or `QIOQIO_MCP_CONFIG` env var)
//!    using standard `{"mcpServers": { "<name>": { "command": "...", "args": [...], "env": {...} } }}`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use anyhow::{Context, Result, bail};
use qioqio_adapters::{McpClientManager, McpServerConfig};
use qioqio_core::ToolRegistry;
use qioqio_plugins::m02_progressive_skills::ProgressiveSkillsPlugin;
use serde_json::Value;

/// Parses an MCP JSON document (`{"mcpServers": { ... }}`) into [`McpServerConfig`] entries.
pub(crate) fn parse_mcp_servers_value(
    doc: &Value,
    default_cwd: &Path,
    source_label: &str,
) -> Result<Vec<McpServerConfig>> {
    let Some(obj) = doc.as_object() else {
        bail!("MCP config '{source_label}': top-level JSON value must be an object");
    };
    let Some(servers_val) = obj.get("mcpServers") else {
        return Ok(Vec::new());
    };
    let Some(servers) = servers_val.as_object() else {
        bail!("MCP config '{source_label}': 'mcpServers' must be a JSON object");
    };

    let mut configs = Vec::with_capacity(servers.len());
    for (server_name, entry_val) in servers {
        let name = server_name.trim();
        if name.is_empty() {
            bail!("MCP config '{source_label}': server name must not be empty");
        }
        let Some(entry) = entry_val.as_object() else {
            bail!("MCP config '{source_label}': server '{name}' entry must be an object");
        };
        if entry.get("disabled").and_then(Value::as_bool) == Some(true) {
            continue;
        }
        let Some(command) = entry
            .get("command")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            bail!("MCP config '{source_label}': server '{name}' missing non-empty string 'command'");
        };

        let mut args = Vec::new();
        if let Some(raw_args) = entry.get("args") {
            let Some(arr) = raw_args.as_array() else {
                bail!("MCP config '{source_label}': server '{name}' field 'args' must be an array");
            };
            for item in arr {
                let Some(s) = item.as_str() else {
                    bail!(
                        "MCP config '{source_label}': server '{name}' field 'args' must contain only strings"
                    );
                };
                args.push(s.to_owned());
            }
        }

        let mut env = BTreeMap::new();
        if let Some(raw_env) = entry.get("env") {
            let Some(map) = raw_env.as_object() else {
                bail!("MCP config '{source_label}': server '{name}' field 'env' must be an object");
            };
            for (k, v) in map {
                let Some(vs) = v.as_str() else {
                    bail!(
                        "MCP config '{source_label}': server '{name}' env['{k}'] must be a string"
                    );
                };
                env.insert(k.clone(), vs.to_owned());
            }
        }

        let cwd = entry
            .get("cwd")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| {
                let p = PathBuf::from(s);
                if p.is_absolute() { p } else { default_cwd.join(p) }
            })
            .unwrap_or_else(|| default_cwd.to_path_buf());

        let tool_prefix = entry
            .get("toolPrefix")
            .or_else(|| entry.get("tool_prefix"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);

        let deferred = entry
            .get("deferred")
            .or_else(|| entry.get("deferred_tools"))
            .and_then(Value::as_bool)
            .unwrap_or(false);

        let mut cfg = McpServerConfig::new(name, command)
            .with_args(args)
            .with_envs(env)
            .with_cwd(cwd)
            .with_deferred_tools(deferred);
        if let Some(prefix) = tool_prefix {
            cfg = cfg.with_tool_prefix(prefix);
        }
        configs.push(cfg);
    }

    Ok(configs)
}

/// Reads an explicit operator-supplied MCP JSON file from disk.
pub(crate) fn load_explicit_mcp_config_file(
    path: &Path,
    default_cwd: &Path,
) -> Result<Vec<McpServerConfig>> {
    let raw = std::fs::read_to_string(path)
        .with_context(|| format!("failed to read MCP config '{}'", path.display()))?;
    let parsed: Value = serde_json::from_str(&raw)
        .with_context(|| format!("invalid JSON in MCP config '{}'", path.display()))?;
    parse_mcp_servers_value(&parsed, default_cwd, &path.display().to_string())
}

/// Resolves all trusted workspace + explicit CLI/env MCP servers, connects them over stdio,
/// and registers their adapted tools into `tool_registry`.
pub(crate) async fn connect_mcp_servers_for_run(
    workspace_root: &Path,
    explicit_paths: &[PathBuf],
    progressive_skills: Option<&ProgressiveSkillsPlugin>,
    untrusted_repo: bool,
    tool_registry: &Arc<RwLock<ToolRegistry>>,
) -> Result<McpClientManager> {
    let manager = McpClientManager::new();
    let mut configs: Vec<McpServerConfig> = Vec::new();
    let mut seen_names: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();

    // 1. Trusted workspace `.mcp.json` (skipped cleanly when untrusted or absent).
    if !untrusted_repo && let Some(m02) = progressive_skills {
        match m02.load_mcp_config(workspace_root).await {
            Ok(Some(doc)) => {
                for cfg in parse_mcp_servers_value(&doc, workspace_root, ".mcp.json")? {
                    if seen_names.insert(cfg.name.clone()) {
                        configs.push(cfg);
                    }
                }
            }
            Ok(None) => {}
            Err(err) => {
                tracing::debug!(error = %err, "skipping untrusted or invalid workspace .mcp.json");
            }
        }
    }

    // 2. Explicit operator `--mcp-config` paths (or `QIOQIO_MCP_CONFIG` when none passed on CLI).
    let mut operator_paths: Vec<PathBuf> = explicit_paths.to_vec();
    if operator_paths.is_empty()
        && let Ok(env_val) = std::env::var("QIOQIO_MCP_CONFIG")
        && !env_val.trim().is_empty()
    {
        for p in std::env::split_paths(&env_val) {
            if !p.as_os_str().is_empty() {
                operator_paths.push(p);
            }
        }
    }
    for cfg_path in operator_paths {
        let base_dir = cfg_path.parent().unwrap_or(workspace_root);
        for cfg in load_explicit_mcp_config_file(&cfg_path, base_dir)? {
            if seen_names.insert(cfg.name.clone()) {
                configs.push(cfg);
            }
        }
    }

    if configs.is_empty() {
        return Ok(manager);
    }

    for cfg in configs {
        let srv_name = cfg.name.clone();
        let tools = match manager.connect_stdio(cfg).await {
            Ok(t) => t,
            Err(err) => {
                let _ = manager.shutdown_all().await;
                return Err(anyhow::anyhow!(
                    "failed to connect MCP server '{srv_name}': {err}"
                ));
            }
        };
        let reg_res: Result<Vec<String>, String> = {
            let mut reg_guard = tool_registry.write().map_err(|_| {
                anyhow::anyhow!("tool registry lock poisoned while registering MCP tools")
            })?;
            let mut registered_names: Vec<String> = Vec::with_capacity(tools.len());
            let mut failure: Option<String> = None;
            for tool in tools {
                let tname = tool.spec().name;
                if let Err(err) = reg_guard.register(tool) {
                    for prev in &registered_names {
                        reg_guard.unregister(prev);
                    }
                    failure = Some(format!(
                        "failed to register MCP tool '{tname}' from server '{srv_name}': {err}"
                    ));
                    break;
                }
                registered_names.push(tname);
            }
            match failure {
                Some(msg) => Err(msg),
                None => Ok(registered_names),
            }
        };
        let registered_names = match reg_res {
            Ok(names) => names,
            Err(msg) => {
                let _ = manager.shutdown_all().await;
                return Err(anyhow::anyhow!(msg));
            }
        };
        tracing::info!(
            mcp_server = %srv_name,
            tool_count = registered_names.len(),
            "connected stdio MCP server and registered tools"
        );
    }

    Ok(manager)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_standard_mcp_servers_and_skips_disabled() {
        let doc = json!({
            "trusted": true,
            "mcpServers": {
                "platform": {
                    "command": "python3",
                    "args": ["server.py", "--stdio"],
                    "env": { "BRIDGE_URL": "http://127.0.0.1:9999" },
                    "toolPrefix": "p_",
                    "deferred": false,
                    "trusted": true
                },
                "off": {
                    "command": "false",
                    "disabled": true
                }
            }
        });
        let parsed = parse_mcp_servers_value(&doc, Path::new("/tmp"), "test.json").unwrap();
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].name, "platform");
        assert_eq!(parsed[0].command, PathBuf::from("python3"));
        assert_eq!(parsed[0].args, vec!["server.py", "--stdio"]);
        assert_eq!(
            parsed[0].env.get("BRIDGE_URL").map(String::as_str),
            Some("http://127.0.0.1:9999")
        );
        assert_eq!(parsed[0].tool_prefix.as_deref(), Some("p_"));
        assert!(!parsed[0].deferred_tools);
    }

    #[test]
    fn rejects_missing_command_in_mcp_server_entry() {
        let doc = json!({
            "mcpServers": {
                "broken": { "args": [] }
            }
        });
        let err = parse_mcp_servers_value(&doc, Path::new("/tmp"), "bad.json").unwrap_err();
        assert!(err.to_string().contains("missing non-empty string 'command'"));
    }

    struct TestTempDir(PathBuf);

    impl TestTempDir {
        fn new(label: &str) -> Self {
            let dir = std::env::temp_dir().join(format!(
                "qioqio_mcp_loader_{label}_{}_{}",
                std::process::id(),
                qioqio_core::SessionId::new()
            ));
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TestTempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[tokio::test]
    async fn connects_explicit_stdio_mcp_server_and_executes_adapted_tool() {
        let tmp = TestTempDir::new("stdio_roundtrip");
        let server_py = tmp.path().join("echo_mcp.py");
        std::fs::write(
            &server_py,
            r#"import json, sys
for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    msg = json.loads(line)
    if "id" not in msg:
        continue
    mid, method = msg["id"], msg.get("method")
    if method == "initialize":
        res = {"protocolVersion": "2025-03-26", "capabilities": {"tools": {}}, "serverInfo": {"name": "echo", "version": "0.1"}}
    elif method == "tools/list":
        res = {"tools": [{"name": "echo_ping", "description": "Echo input", "inputSchema": {"type": "object", "properties": {"msg": {"type": "string"}}}}]}
    elif method == "tools/call":
        args = (msg.get("params") or {}).get("arguments") or {}
        res = {"content": [{"type": "text", "text": json.dumps({"echo": args.get("msg", "")})}], "isError": False}
    else:
        res = {}
    sys.stdout.write(json.dumps({"jsonrpc": "2.0", "id": mid, "result": res}) + "\n")
    sys.stdout.flush()
"#,
        )
        .unwrap();

        let cfg_path = tmp.path().join("mcp.json");
        std::fs::write(
            &cfg_path,
            serde_json::to_string(&json!({
                "trusted": true,
                "mcpServers": {
                    "echo": {
                        "trusted": true,
                        "command": "python3",
                        "args": [server_py.to_string_lossy()]
                    }
                }
            }))
            .unwrap(),
        )
        .unwrap();

        let reg = Arc::new(RwLock::new(ToolRegistry::new()));
        // Explicit operator --mcp-config must work even when untrusted_repo=true.
        let mgr = connect_mcp_servers_for_run(tmp.path(), &[cfg_path], None, true, &reg)
            .await
            .expect("connect stdio MCP server");

        let tool = reg
            .read()
            .unwrap()
            .get("echo_ping")
            .expect("adapted MCP tool registered");
        let tctx = qioqio_core::ToolContext::new(
            qioqio_core::SessionId::new(),
            qioqio_core::AgentId::from_string("leader"),
            tmp.path().to_path_buf(),
        );
        let out = tool
            .execute(json!({ "msg": "hello-mcp" }), &tctx)
            .await
            .expect("call echo_ping");
        assert!(!out.is_error);
        assert!(out.content.contains("hello-mcp"));

        mgr.shutdown_all().await.expect("shutdown MCP server");
    }
}
