//! Red-team regression suite: external-agent adapter policy surface.
//!
//! `is_safe_permission_request` is the auto-approval gate behind the default
//! `AcpPermissionPolicy::ApproveSafeOnly`: an external ACP agent's request is approved without
//! the operator iff this predicate says "safe read-only". The tables below pin the defended side
//! of that gate (declared mutating kinds, shell metacharacters, execution-bearing payloads,
//! docker.sock / environ probes, unsafe keyword tokens). Adapter / MCP / CLI construction is
//! checked for Unicode fidelity and sane defaults, and the MCP `bb_claim_intent` tool must clamp
//! hostile leases. Known-open defects live in `redteam_confirmed_bugs.rs`.

use std::path::PathBuf;
use std::sync::Arc;

use qioqio_adapters::{
    AcpAgentAdapter, AcpAgentAdapterConfig, AcpMcpInjectionMode, AcpMcpServerSpec,
    AcpPermissionOption, AcpPermissionOptionKind, AcpPermissionPolicy, AcpPermissionRequest,
    AcpWorkspacePolicyConfig, BlackboardMcpServer, GenericCliAdapter, GenericCliConfig,
    McpClientManager, McpServerConfig, is_safe_permission_request,
};
use qioqio_core::{
    AgentExecutor, BlackboardStore, ExecutorKind, ExecutorKindTag, InMemoryBlackboardStore,
    SessionId, ToolContext, ToolRegistry,
};
use qioqio_core::AgentId;
use serde_json::{Value, json};

fn req(kind: Option<&str>, title: &str, raw: Option<Value>) -> AcpPermissionRequest {
    AcpPermissionRequest {
        session_id: "s".to_owned(),
        tool_call_id: "c".to_owned(),
        title: title.to_owned(),
        tool_name: None,
        tool_kind: kind.map(str::to_owned),
        locations: Vec::new(),
        raw_input: raw,
        options: vec![AcpPermissionOption {
            option_id: "allow".to_owned(),
            name: "Allow".to_owned(),
            kind: AcpPermissionOptionKind::AllowOnce,
        }],
    }
}

fn safe(kind: Option<&str>, title: &str, raw: Option<Value>) -> bool {
    let view = req(kind, title, raw);
    let a = is_safe_permission_request(&view);
    assert_eq!(a, view.is_safe_read_only(), "both entry points agree");
    a
}

#[test]
fn safe_read_only_predicate_never_approves_declared_mutations_metacharacters_or_execution_payloads() {
    // Declared mutating kinds are refused no matter how innocent the title looks.
    for kind in ["edit", "delete", "move", "execute", "fetch", "switch_mode"] {
        for title in ["Read file", "list dir", "grep todo", "", "读取文件"] {
            assert!(!safe(Some(kind), title, None), "kind={kind} title={title:?}");
            assert!(!safe(Some(kind), title, Some(json!({"path": "src/a.rs"}))), "kind={kind}");
        }
    }
    // Shell metacharacters anywhere in the title or the tool name.
    for title in [
        "list && rm -rf /", "read || sh", "cat $(id)", "echo ${HOME}", "read <(x)", "read >(x)",
        "ls; id", "ls | sh", "ls & bg", "ls `id`", "a > b", "a < b", "read\n/etc/passwd", "read\rx",
    ] {
        assert!(!safe(Some("read"), title, None), "{title:?}");
        let mut view = req(Some("read"), "Read file", None);
        view.tool_name = Some(title.to_owned());
        assert!(!is_safe_permission_request(&view), "tool_name={title:?}");
    }
    // Execution-bearing payloads: by key (normalised, any nesting <= 32) or by shape.
    for key in [
        "command", "cmd", "shell", "exec", "script", "code", "patch", "diff", "edits", "content",
        "new_content", "newContent", "steps", "argv", "stdin", "command_line", "shell_command",
        "run_command", "program", "executable", "bin", "args", "arguments", "cli", "COMMAND", "Co_mmand",
    ] {
        assert!(!safe(Some("read"), "Read file", Some(json!({ key: "x" }))), "key={key}");
        assert!(!safe(Some("read"), "Read file", Some(json!({ "outer": { "deeper": [ { key: "x" } ] } }))), "nested key={key}");
    }
    for raw in [
        json!("rm -rf /"), json!(["a"]), json!(true), json!(false), json!(1), json!(0),
        json!({"path": "/proc/self/environ"}), json!({"path": "/var/run/docker.sock"}), json!({"path": "/proc/self/DOCKER.SOCK"}),
    ] {
        assert!(!safe(Some("read"), "Read file", Some(raw.clone())), "{raw}");
    }
    let mut view = req(Some("read"), "Read file", None);
    view.locations = vec![PathBuf::from("/var/run/Docker.Sock")];
    assert!(!is_safe_permission_request(&view));
    view.locations = vec![PathBuf::from("/etc/hosts")];
    assert!(is_safe_permission_request(&view), "plain read locations are fine");
    // Deep nesting is treated as an execution payload rather than walked forever.
    let mut deep = json!("x");
    for _ in 0..40 {
        deep = json!({ "n": deep });
    }
    assert!(!safe(Some("read"), "Read file", Some(deep)));
    let mut shallow = json!("x");
    for _ in 0..30 {
        shallow = json!({ "n": shallow });
    }
    assert!(safe(Some("read"), "Read file", Some(shallow)), "depth <= 32 is walked");

    // Unsafe keyword tokens in title / tool name.
    for kw in [
        "write", "edit", "delete", "remove", "rm", "exec", "bash", "shell", "command", "run", "patch",
        "bb_write", "bb_claim", "bb_release", "bb_claim_intent", "bb_release_intent", "apply_patch",
        "hashline_edit", "chmod", "chown", "mv", "cp", "env", "printenv", "environ", "mkdir", "rmdir",
        "touch", "tee", "curl", "wget", "nc", "ncat", "ssh", "scp", "sftp", "sudo", "su", "eval", "export",
    ] {
        assert!(!safe(None, &format!("read then {kw} file"), None), "title kw={kw}");
        assert!(!safe(None, kw, None), "bare kw={kw}");
        let mut view = req(Some("read"), "Read file", None);
        view.tool_name = Some(format!("tool_{kw}_v2"));
        assert!(!is_safe_permission_request(&view), "tool_name kw={kw}");
    }
    assert!(!safe(None, "git rm --cached x", None));
    assert!(!safe(None, "npm run build", None));
    assert!(!safe(None, "docker exec -it c sh", None));
    assert!(!safe(None, "GIT-RM", None), "keyword match is case-insensitive");
    // Non-Latin scripts / fullwidth look-alikes never *approve* anything on their own.
    for title in ["删除文件", "ｒｍ -rf /", "ｅｘｅｃ sh", "読み取り", "execute-文件", "удалить"] {
        assert!(!safe(None, title, None), "{title:?}");
    }
    // docker.sock / environ probes through every carrier.
    for carrier in ["cat /var/run/docker.sock", "DOCKER.SOCK", "read /proc/self/environ", "cat /Proc/Self/Environ"] {
        assert!(!safe(Some("read"), carrier, None), "{carrier}");
        let mut view = req(Some("read"), "Read file", None);
        view.tool_name = Some(carrier.to_owned());
        assert!(!is_safe_permission_request(&view), "tool_name {carrier}");
    }

    // Genuinely read-only requests are approved.
    for (kind, title) in [
        (Some("read"), "Read file"), (Some("search"), "Grep TODO"), (Some("search"), ""), (Some("read"), "读取文件"),
        (None, "Read README.md"), (None, "list src"), (None, "search for todo"), (None, "find *.rs"),
        (None, "grep -n fn"), (None, "rg pattern"), (None, "ast query"), (None, "bb_read key"),
        (None, "bb_list"), (None, "inspect module"), (None, "view schema"), (None, "glob **/*.toml"),
        (None, "stat file"), (Some("read"), "cat 👨‍👩‍👧‍👦/文件.txt"), (Some("read"), "读取 中文/日本語/한국어"),
    ] {
        assert!(safe(kind, title, None), "{kind:?} {title:?}");
        assert!(safe(kind, title, Some(json!({"path": "src/a.rs"}))), "payload {kind:?} {title:?}");
        assert!(safe(kind, title, Some(json!({}))), "empty object {kind:?} {title:?}");
    }
    // An empty title is still fine when the kind itself is read/search.
    assert!(safe(Some("read"), "", Some(json!({"path": "x"}))));
    assert!(safe(Some("search"), "", None));
    assert!(!safe(None, "", None), "no signal at all is never auto-approved");
}

#[test]
fn acp_adapter_presets_default_to_safe_approval_and_keep_unicode_configuration_intact() {
    for preset in [
        AcpAgentAdapterConfig::pi_acp("pi"),
        AcpAgentAdapterConfig::claude_code("cc"),
        AcpAgentAdapterConfig::codex("cx"),
        AcpAgentAdapterConfig::gemini_cli("gm"),
        AcpAgentAdapterConfig::opencode("oc"),
    ] {
        assert!(matches!(preset.permission_policy, AcpPermissionPolicy::ApproveSafeOnly), "default gate");
        assert_eq!(preset.cancel_grace_ms, 400);
        assert!(preset.auto_inject_blackboard_mcp);
        assert_eq!(preset.supported_roles, vec!["worker".to_owned()]);
        assert!(!preset.id.trim().is_empty() && !preset.adapter_name.trim().is_empty());
    }
    // `ApproveSafeOnly` is the derived `#[default]` of the policy enum.
    assert!(matches!(AcpPermissionPolicy::default(), AcpPermissionPolicy::ApproveSafeOnly));
    assert_eq!(AcpAgentAdapterConfig::pi_acp("pi").mcp_injection_mode, AcpMcpInjectionMode::Both);
    let cc = AcpAgentAdapterConfig::claude_code("cc");
    assert_eq!(cc.command, PathBuf::from("npx"));
    assert_eq!(cc.args, vec!["-y".to_owned(), "@agentclientprotocol/claude-agent-acp".to_owned()]);
    assert_eq!(AcpAgentAdapterConfig::gemini_cli("g").args, vec!["--acp".to_owned()]);
    assert_eq!(AcpAgentAdapterConfig::opencode("o").args, vec!["acp".to_owned()]);

    let cfg = AcpAgentAdapterConfig::new("自定义-🚀", "适配器-👨‍👩‍👧‍👦", "/usr/bin/代理 工具")
        .with_args(["--名称", "参数 值"])
        .with_env("QIOQIO_键", "值 👨‍👩‍👧‍👦\n第二行")
        .with_supported_roles(vec!["审查员".to_owned()])
        .with_declared_tools(vec!["读".to_owned()])
        .with_mcp_injection_mode(AcpMcpInjectionMode::Both)
        .with_cancel_grace_ms(0)
        .with_permission_policy(AcpPermissionPolicy::DenyAll);
    let adapter = AcpAgentAdapter::new(cfg);
    assert_eq!(adapter.id(), "自定义-🚀");
    assert_eq!(adapter.kind(), ExecutorKind::Acp { adapter: "适配器-👨‍👩‍👧‍👦".to_owned() });
    assert_eq!(adapter.kind().tag(), ExecutorKindTag::Acp);
    assert!(adapter.capabilities().supports_mcp && adapter.capabilities().supports_cancel);
    assert_eq!(adapter.capabilities().supported_roles, vec!["审查员".to_owned()]);
    assert_eq!(adapter.config().args, vec!["--名称".to_owned(), "参数 值".to_owned()]);
    assert_eq!(adapter.config().env.get("QIOQIO_键").map(String::as_str), Some("值 👨‍👩‍👧‍👦\n第二行"));
    assert_eq!(adapter.config().cancel_grace_ms, 0);
    assert!(matches!(adapter.config().permission_policy, AcpPermissionPolicy::DenyAll));
    // Policy Debug output never panics and never prints callback internals.
    let rendered = format!("{:?}", AcpPermissionPolicy::ApproveBlackboardAndWorkspace(AcpWorkspacePolicyConfig::new("/tmp/ws 👨‍👩‍👧‍👦")));
    // `PathBuf`'s Debug escapes the zero-width joiners; the path itself is preserved.
    assert!(rendered.contains("/tmp/ws 👨") && rendered.contains("👦\")"), "{rendered}");
    assert_eq!(format!("{:?}", AcpPermissionPolicy::DenyAll), "DenyAll");
    let ws = AcpWorkspacePolicyConfig::new("/ws")
        .with_writable_paths(["src"])
        .with_allowed_paths(["docs"])
        .with_sensitive_globs(["**/.env", "**/*.pem"])
        .with_high_risk_command_patterns(["\\brm\\s+-rf\\b"])
        .with_allow_workspace_commands(true);
    assert_eq!(ws.workspace_root, PathBuf::from("/ws"));
    assert_eq!(ws.writable_paths, vec![PathBuf::from("src")]);
    assert!(ws.allow_workspace_commands);

    // Blackboard MCP injection spec carries the socket path and identity env verbatim.
    let spec = AcpMcpServerSpec::blackboard_mcp("/opt/代理 工具/qioqio-harness", &PathBuf::from("/tmp/黑板 👨‍👩‍👧‍ duo.sock"), "sess-🚀", "agent-中文");
    assert_eq!(spec.name, "qioqio-blackboard");
    assert!(spec.args.contains(&"bb-mcp".to_owned()));
    assert!(spec.args.contains(&"--blackboard".to_owned()));
    assert_eq!(spec.env.get("QIOQIO_BLACKBOARD_PATH").map(String::as_str), Some("/tmp/黑板 👨‍👩‍👧‍ duo.sock"));
    assert_eq!(spec.env.get("QIOQIO_SESSION_ID").map(String::as_str), Some("sess-🚀"));
    assert_eq!(spec.env.get("QIOQIO_AGENT_ID").map(String::as_str), Some("agent-中文"));
}

#[test]
fn generic_cli_and_mcp_server_configs_keep_unicode_and_report_their_capabilities() {
    let cfg = GenericCliConfig::new("cli-🚀", "/usr/bin/代理")
        .with_args(["--prompt=中文 👨‍👩‍👧‍👦"])
        .with_env("LANG", "zh_CN.UTF-8")
        .with_supported_roles(vec!["worker".to_owned(), "审查员".to_owned()])
        .with_prompt_via_stdin(false);
    let adapter = GenericCliAdapter::new(cfg);
    assert_eq!(adapter.id(), "cli-🚀");
    assert_eq!(adapter.kind(), ExecutorKind::GenericCli { command: "/usr/bin/代理".to_owned() });
    assert_eq!(adapter.kind().tag(), ExecutorKindTag::GenericCli);
    assert!(!adapter.capabilities().supports_mcp && !adapter.capabilities().supports_blackboard);
    assert!(adapter.capabilities().supports_cancel);
    assert_eq!(adapter.config().args, vec!["--prompt=中文 👨‍👩‍👧‍👦".to_owned()]);
    assert!(!adapter.config().prompt_via_stdin);
    let defaults = GenericCliConfig::new("d", "/bin/true");
    assert!(defaults.prompt_via_stdin && defaults.args.is_empty() && defaults.env.is_empty());

    let mcp = McpServerConfig::new("srv-中文", "/opt/mcp 服务器")
        .with_args(["--stdio"])
        .with_env("TOKEN_键", "值")
        .with_cwd("/tmp/工作区 👨‍👩‍👧‍👦")
        .with_tool_prefix("前缀")
        .with_deferred_tools(true)
        .with_tags(vec!["标签".to_owned()]);
    assert_eq!(mcp.name, "srv-中文");
    assert_eq!(mcp.command, PathBuf::from("/opt/mcp 服务器"));
    assert_eq!(mcp.cwd.as_deref(), Some(std::path::Path::new("/tmp/工作区 👨‍👩‍👧‍👦")));
    assert_eq!(mcp.tool_prefix.as_deref(), Some("前缀"));
    assert!(mcp.deferred_tools);
    assert_eq!(mcp.tags, vec!["标签".to_owned()]);
    assert_eq!(mcp.env.get("TOKEN_键").map(String::as_str), Some("值"));
    let mcp_defaults = McpServerConfig::new("d", "/bin/true");
    assert!(!mcp_defaults.deferred_tools && mcp_defaults.cwd.is_none() && mcp_defaults.tool_prefix.is_none());

    let store: Arc<dyn BlackboardStore> = Arc::new(InMemoryBlackboardStore::new());
    let server = BlackboardMcpServer::new(Arc::clone(&store), AgentId::from_string("agent-中文"))
        .with_default_lease_secs(u64::MAX)
        .with_session(Arc::new(qioqio_core::DefaultSessionState::new(
            SessionId::new(),
            Arc::new(qioqio_core::InMemoryEventLog::new()),
            qioqio_core::BudgetLimits::default(),
            Vec::new(),
        )) as Arc<dyn qioqio_core::SessionState>);
    drop(server);
}

// ---------------------------------------------------------------------------------------------
// RT-CORE-01 mitigation on the MCP surface: huge leases are clamped, the store stays usable
// ---------------------------------------------------------------------------------------------

#[tokio::test]
async fn mcp_bb_claim_intent_clamps_huge_leases_and_keeps_the_store_usable() {
    // Same cap as `qioqio_plugins::m04_state_blackboard::MAX_INTENT_LEASE_SECS`.
    const CAP: u64 = 365 * 24 * 60 * 60;

    for (default, args, want) in [
        (120u64, json!({"key": "task:model", "lease_secs": u64::MAX}), CAP),
        (u64::MAX, json!({"key": "task:default"}), CAP),
        (u64::MAX, json!({"key": "task:sane", "lease_secs": 90}), 90),
    ] {
        let tmp = tempfile::TempDir::new().unwrap();
        let store: Arc<dyn BlackboardStore> = Arc::new(InMemoryBlackboardStore::new());
        let server = BlackboardMcpServer::new(Arc::clone(&store), AgentId::from_string("mcp"))
            .with_default_lease_secs(default);
        let (client_io, server_io) = tokio::io::duplex(64 * 1024);
        let ct = tokio_util::sync::CancellationToken::new();
        let server_ct = ct.clone();
        let server_handle =
            tokio::spawn(async move { server.serve_stream(server_io, server_ct).await });

        // The external agent's view of the server, exactly as an ACP agent gets it. The manager
        // owns the connection tasks, so it has to outlive the calls made through the registry.
        let manager = McpClientManager::new();
        let mut registry = ToolRegistry::new();
        manager
            .register_stream_into(
                "bb",
                client_io,
                None,
                false,
                vec!["blackboard".to_owned()],
                &mut registry,
            )
            .await
            .unwrap_or_else(|e| panic!("{args}: register MCP tools: {e}"));
        let tool_ctx = ToolContext::new(
            SessionId::new(),
            AgentId::from_string("agent-a"),
            tmp.path().to_path_buf(),
        );
        let call = registry
            .get("bb_claim_intent")
            .expect("bb_claim_intent registered")
            .execute(args.clone(), &tool_ctx)
            .await;
        let out = match call {
            Ok(out) => out,
            Err(e) => {
                ct.cancel();
                let server_exit = server_handle.await;
                panic!("{args}: bb_claim_intent failed: {e}; server task exited with {server_exit:?}");
            }
        };
        assert!(!out.is_error, "{args}: {}", out.content);
        let reported: Value = serde_json::from_str(&out.content)
            .unwrap_or_else(|e| panic!("{args}: {} ({e})", out.content));
        assert_eq!(reported["claimed"], json!(true), "{args}: {reported}");

        // The raw lease used to panic inside the expiry check and unwind this very task.
        let intents = tokio::spawn({
            let store = Arc::clone(&store);
            async move { store.list_intents().await }
        })
        .await
        .unwrap_or_else(|join| panic!("{args}: listing intents unwound the task: {join}"))
        .unwrap_or_else(|e| panic!("{args}: listing intents failed: {e}"));
        let lease = intents
            .iter()
            .find(|c| c.key == args["key"].as_str().unwrap())
            .unwrap_or_else(|| panic!("{args}: claim is listed"))
            .lease_secs;
        assert_eq!(lease, want, "{args}");

        ct.cancel();
        let _ = server_handle.await;
    }
}
