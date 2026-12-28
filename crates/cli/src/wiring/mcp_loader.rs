//! Generic MCP configuration loader and connection helper (`stdio`, `streamable_http`, `sse`).
//!
//! Supports:
//! 1. Trusted workspace `.mcp.json` (via machine-local `$QIOQIO_HOME/mcp-trust.json` ledger OR
//!    legacy `"trusted": true`, skipped when `untrusted_repo = true`).
//! 2. User global `$QIOQIO_HOME/mcp.json` merged with `0600` `$QIOQIO_HOME/mcp-secrets.json`.
//! 3. Explicit operator-provided `--mcp-config <path>` JSON files (or `QIOQIO_MCP_CONFIG` env var).

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use anyhow::{Context, Result, bail};
use qioqio_adapters::{McpClientManager, McpServerConfig, McpTransport};
use qioqio_core::ToolRegistry;
use qioqio_plugins::m02_progressive_skills::ProgressiveSkillsPlugin;
use qioqio_profiles::capabilities::{
    McpTransportKind, ResolvedMcpServer, resolve_qioqio_home, resolve_runtime_mcp_configs,
};
use serde_json::Value;

/// Outcome of connecting managed + explicit MCP servers into a [`ToolRegistry`].
pub(crate) struct ConnectedMcpSession {
    pub manager: McpClientManager,
    pub registered_tools: Vec<String>,
    pub connected_servers: Vec<String>,
    pub warnings: Vec<String>,
}

/// Converts a resolved capability-store MCP server (with merged `0600` secrets) into an
/// [`McpServerConfig`] ready for [`McpClientManager::connect`].
pub(crate) fn resolved_to_adapter_config(srv: ResolvedMcpServer) -> Option<McpServerConfig> {
    let rec = srv.record;
    let mut cfg = match rec.transport {
        McpTransportKind::Stdio => {
            let cmd = rec.command?.trim().to_owned();
            if cmd.is_empty() {
                return None;
            }
            let mut c = McpServerConfig::new(rec.name, cmd)
                .with_args(rec.args)
                .with_envs(srv.env)
                .with_deferred_tools(rec.deferred);
            if let Some(cwd) = srv.effective_cwd {
                c = c.with_cwd(cwd);
            }
            c
        }
        McpTransportKind::StreamableHttp => {
            let url = rec.url?.trim().to_owned();
            if url.is_empty() {
                return None;
            }
            McpServerConfig::new_http(rec.name, url)
                .with_headers(srv.headers)
                .with_deferred_tools(rec.deferred)
        }
        McpTransportKind::Sse => {
            let url = rec.url?.trim().to_owned();
            if url.is_empty() {
                return None;
            }
            McpServerConfig::new_sse(rec.name, url)
                .with_headers(srv.headers)
                .with_deferred_tools(rec.deferred)
        }
    };
    if let Some(prefix) = rec.tool_prefix {
        cfg = cfg.with_tool_prefix(prefix);
    }
    Some(cfg)
}

/// Parses an MCP JSON document (`{"mcpServers": { ... }}`) into [`McpServerConfig`] entries
/// supporting `stdio`, `streamable_http`, and `sse` transports.
pub(crate) fn parse_mcp_servers_value(
    doc: &Value,
    default_cwd: &Path,
    source_label: &str,
) -> Result<Vec<McpServerConfig>> {
    let Some(obj) = doc.as_object() else {
        bail!("MCP config '{source_label}': top-level JSON value must be an object");
    };
    let Some(servers_val) = obj.get("mcpServers").or_else(|| obj.get("servers")) else {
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

        let explicit_transport = entry
            .get("transport")
            .or_else(|| entry.get("type"))
            .and_then(Value::as_str)
            .and_then(McpTransportKind::parse_str);

        let url = entry
            .get("url")
            .or_else(|| entry.get("serverUrl"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);

        let transport = match explicit_transport {
            Some(McpTransportKind::Stdio) => McpTransport::Stdio,
            Some(McpTransportKind::StreamableHttp) => McpTransport::StreamableHttp,
            Some(McpTransportKind::Sse) => McpTransport::Sse,
            None => {
                if let Some(ref u) = url {
                    if u.to_ascii_lowercase().contains("/sse") {
                        McpTransport::Sse
                    } else {
                        McpTransport::StreamableHttp
                    }
                } else {
                    McpTransport::Stdio
                }
            }
        };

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

        let mut cfg = match transport {
            McpTransport::Stdio => {
                let Some(command) = entry
                    .get("command")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                else {
                    bail!(
                        "MCP config '{source_label}': server '{name}' missing non-empty string 'command'"
                    );
                };

                let mut args = Vec::new();
                if let Some(raw_args) = entry.get("args") {
                    let Some(arr) = raw_args.as_array() else {
                        bail!(
                            "MCP config '{source_label}': server '{name}' field 'args' must be an array"
                        );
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
                        bail!(
                            "MCP config '{source_label}': server '{name}' field 'env' must be an object"
                        );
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

                McpServerConfig::new(name, command)
                    .with_args(args)
                    .with_envs(env)
                    .with_cwd(cwd)
                    .with_deferred_tools(deferred)
            }
            McpTransport::StreamableHttp | McpTransport::Sse => {
                let Some(url_str) = url else {
                    bail!(
                        "MCP config '{source_label}': server '{name}' missing non-empty string 'url'"
                    );
                };
                let mut headers = BTreeMap::new();
                if let Some(raw_headers) = entry.get("headers") {
                    let Some(map) = raw_headers.as_object() else {
                        bail!(
                            "MCP config '{source_label}': server '{name}' field 'headers' must be an object"
                        );
                    };
                    for (k, v) in map {
                        let Some(vs) = v.as_str() else {
                            bail!(
                                "MCP config '{source_label}': server '{name}' headers['{k}'] must be a string"
                            );
                        };
                        headers.insert(k.clone(), vs.to_owned());
                    }
                }
                let base = if transport == McpTransport::Sse {
                    McpServerConfig::new_sse(name, url_str)
                } else {
                    McpServerConfig::new_http(name, url_str)
                };
                base.with_headers(headers).with_deferred_tools(deferred)
            }
        };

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

async fn connect_and_register_one(
    manager: &McpClientManager,
    cfg: McpServerConfig,
    tool_registry: &Arc<RwLock<ToolRegistry>>,
) -> Result<Vec<String>> {
    let srv_name = cfg.name.clone();
    let tools = manager
        .connect(cfg)
        .await
        .map_err(|err| anyhow::anyhow!("failed to connect MCP server '{srv_name}': {err}"))?;

    let reg_res: Result<Vec<String>, String> = {
        let mut reg_guard = tool_registry.write().map_err(|_| {
            anyhow::anyhow!("tool registry lock poisoned while registering MCP tools")
        })?;
        let mut registered: Vec<String> = Vec::with_capacity(tools.len());
        let mut failure: Option<String> = None;
        for tool in tools {
            let tname = tool.spec().name;
            if let Err(err) = reg_guard.register(tool) {
                for prev in &registered {
                    reg_guard.unregister(prev);
                }
                failure = Some(format!(
                    "failed to register MCP tool '{tname}' from server '{srv_name}': {err}"
                ));
                break;
            }
            registered.push(tname);
        }
        match failure {
            Some(msg) => Err(msg),
            None => Ok(registered),
        }
    };
    let registered_names = match reg_res {
        Ok(names) => names,
        Err(msg) => {
            let _ = manager.disconnect(&srv_name).await;
            return Err(anyhow::anyhow!(msg));
        }
    };

    tracing::info!(
        mcp_server = %srv_name,
        tool_count = registered_names.len(),
        "connected MCP server and registered tools"
    );
    Ok(registered_names)
}

/// Resolves managed Global (`$QIOQIO_HOME/mcp.json` + `mcp-secrets.json`) + trusted Project
/// (`.mcp.json`) MCP servers and connects them with graceful degradation (warnings instead of
/// aborting the interactive session).
pub(crate) async fn connect_managed_mcp_servers(
    qioqio_home: &Path,
    workspace_root: &Path,
    untrusted_repo: bool,
    tool_registry: &Arc<RwLock<ToolRegistry>>,
) -> ConnectedMcpSession {
    let manager = McpClientManager::new();
    let mut registered_tools = Vec::new();
    let mut connected_servers = Vec::new();
    let mut warnings = Vec::new();

    let resolved =
        resolve_runtime_mcp_configs(qioqio_home, Some(workspace_root), untrusted_repo, None);
    for srv in resolved {
        let srv_name = srv.record.name.clone();
        let Some(cfg) = resolved_to_adapter_config(srv) else {
            continue;
        };
        match connect_and_register_one(&manager, cfg, tool_registry).await {
            Ok(names) => {
                connected_servers.push(srv_name);
                registered_tools.extend(names);
            }
            Err(err) => {
                tracing::warn!(mcp_server = %srv_name, error = %err, "managed MCP server failed to connect; continuing session");
                warnings.push(format!("MCP '{srv_name}': {err}"));
            }
        }
    }

    ConnectedMcpSession {
        manager,
        registered_tools,
        connected_servers,
        warnings,
    }
}

/// Resolves all managed + trusted workspace + explicit CLI/env MCP servers for `qioqio-harness run`,
/// connects them (`stdio` / `streamable_http` / `sse`), and registers their adapted tools.
///
/// Explicit `--mcp-config` / `QIOQIO_MCP_CONFIG` entries remain strict fail-fast; managed user
/// global/project entries degrade with a warning if unavailable.
pub(crate) async fn connect_mcp_servers_for_run(
    workspace_root: &Path,
    explicit_paths: &[PathBuf],
    progressive_skills: Option<&ProgressiveSkillsPlugin>,
    untrusted_repo: bool,
    include_managed_global: bool,
    tool_registry: &Arc<RwLock<ToolRegistry>>,
) -> Result<McpClientManager> {
    let manager = McpClientManager::new();
    let mut seen_names: BTreeSet<String> = BTreeSet::new();

    // 1. Managed Global + Trusted Project (via trust ledger or `"trusted": true`) with 0600 secrets.
    if include_managed_global {
        let qhome = resolve_qioqio_home();
        let resolved =
            resolve_runtime_mcp_configs(&qhome, Some(workspace_root), untrusted_repo, None);
        for srv in resolved {
            let srv_name = srv.record.name.clone();
            if !seen_names.insert(srv_name.to_ascii_lowercase()) {
                continue;
            }
            if let Some(cfg) = resolved_to_adapter_config(srv)
                && let Err(err) = connect_and_register_one(&manager, cfg, tool_registry).await
            {
                tracing::warn!(mcp_server = %srv_name, error = %err, "skipping unavailable managed MCP server");
            }
        }
    } else if !untrusted_repo && let Some(m02) = progressive_skills {
        // Fallback: legacy workspace `.mcp.json` check when managed global loading is bypassed in mock runs.
        match m02.load_mcp_config(workspace_root).await {
            Ok(Some(doc)) => {
                for cfg in parse_mcp_servers_value(&doc, workspace_root, ".mcp.json")? {
                    if seen_names.insert(cfg.name.to_ascii_lowercase()) {
                        connect_and_register_one(&manager, cfg, tool_registry).await?;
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
            if seen_names.insert(cfg.name.to_ascii_lowercase())
                && let Err(err) = connect_and_register_one(&manager, cfg, tool_registry).await
            {
                let _ = manager.shutdown_all().await;
                return Err(err);
            }
        }
    }

    Ok(manager)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_standard_stdio_and_http_mcp_servers_and_skips_disabled() {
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
                "remote_http": {
                    "type": "streamable_http",
                    "url": "https://mcp.example.com/v1",
                    "headers": { "Authorization": "Bearer tok" },
                    "deferred": true
                },
                "off": {
                    "command": "false",
                    "disabled": true
                }
            }
        });
        let parsed = parse_mcp_servers_value(&doc, Path::new("/tmp"), "test.json").unwrap();
        assert_eq!(parsed.len(), 2);
        let plat = parsed.iter().find(|c| c.name == "platform").unwrap();
        assert_eq!(plat.transport, McpTransport::Stdio);
        assert_eq!(plat.command, PathBuf::from("python3"));
        assert_eq!(plat.args, vec!["server.py", "--stdio"]);
        assert_eq!(
            plat.env.get("BRIDGE_URL").map(String::as_str),
            Some("http://127.0.0.1:9999")
        );
        assert_eq!(plat.tool_prefix.as_deref(), Some("p_"));

        let http = parsed.iter().find(|c| c.name == "remote_http").unwrap();
        assert_eq!(http.transport, McpTransport::StreamableHttp);
        assert_eq!(http.url.as_deref(), Some("https://mcp.example.com/v1"));
        assert_eq!(
            http.headers.get("Authorization").map(String::as_str),
            Some("Bearer tok")
        );
        assert!(http.deferred_tools);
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
        let mgr = connect_mcp_servers_for_run(tmp.path(), &[cfg_path], None, true, false, &reg)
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
