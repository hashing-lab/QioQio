pub use std::collections::{BTreeMap, BTreeSet};
pub use std::fs;
pub use std::path::Path;
pub use std::sync::atomic::{AtomicUsize, Ordering};
pub use std::sync::{Arc, Mutex, RwLock};
pub use std::time::Duration;

pub use async_trait::async_trait;
pub use qioqio_adapters::{
    AcpAgentAdapter, AcpAgentAdapterConfig, AcpMcpInjectionMode, AcpMcpServerSpec,
    AcpPermissionDecision, AcpPermissionPolicy, AcpWorkspacePolicyConfig, AdapterError,
    BlackboardMcpServer, GenericCliAdapter, GenericCliConfig, McpClientManager, McpServerConfig,
    NativeExecutor, NativeExecutorConfig, is_safe_permission_request,
};
pub use qioqio_core::{
    AgentExecutor, AgentId, AgentTask, BlackboardEntry, BlackboardLayer,
    BlackboardStore, BudgetLimits, CoreError, CoreResult, DefaultSessionState,
    EventLog, EventPayload, ExecutionContext, ExecutorKind, FinishReason, InMemoryBlackboardStore,
    InMemoryEventLog, LlmProvider, LlmRequest, LlmResponse, PluginManager,
    RunTermination, SessionId, SessionState, SessionStatus, TaskId, TokenUsage, Tool, ToolCallId,
    ToolCallSpec, ToolContext, ToolOutput, ToolRegistry, ToolSpec,
};
pub use serde_json::{Value, json};
pub use tempfile::TempDir;
pub use tokio::sync::watch;
pub use tokio_util::sync::CancellationToken;

#[path = "adapters_tests/part_a.rs"]
mod part_a;
#[path = "adapters_tests/part_b.rs"]
mod part_b;
#[path = "adapters_tests/part_c.rs"]
mod part_c;
#[path = "adapters_tests/part_d.rs"]
mod part_d;
#[path = "adapters_tests/part_e.rs"]
mod part_e;
#[path = "adapters_tests/part_f.rs"]
mod part_f;
#[path = "adapters_tests/part_g.rs"]
mod part_g;

fn make_ctx(
    work_dir: &Path,
    bb_path: Option<&Path>,
    blackboard: Arc<dyn BlackboardStore>,
    cancel_rx: Option<watch::Receiver<bool>>,
) -> (
    Arc<InMemoryEventLog>,
    Arc<DefaultSessionState>,
    ExecutionContext,
) {
    let event_log = Arc::new(InMemoryEventLog::new());
    let session_id = SessionId::from_string("sess-test-1");
    let agent_id = AgentId::from_string("agent-test-1");
    let session = Arc::new(DefaultSessionState::new(
        session_id.clone(),
        event_log.clone(),
        BudgetLimits::default(),
        Vec::new(),
    ));
    let ctx = ExecutionContext {
        session_id,
        agent_id,
        workspace_root: work_dir.to_path_buf(),
        work_dir: work_dir.to_path_buf(),
        session: session.clone(),
        event_log: event_log.clone(),
        blackboard,
        sandbox: None,
        sandbox_handle: None,
        plugin_manager: None,
        tool_registry: None,
        blackboard_path: bb_path.map(Path::to_path_buf),
        env: BTreeMap::new(),
        cancel_rx,
    };
    (event_log, session, ctx)
}

fn make_task(prompt: impl Into<String>, budget: BudgetLimits) -> AgentTask {
    AgentTask {
        task_id: TaskId::new(),
        prompt: prompt.into(),
        role: "worker".to_owned(),
        static_system_prefix: "You are a deterministic test agent.".to_owned(),
        model: "mock-model".to_owned(),
        budget,
        metadata: BTreeMap::new(),
    }
}

struct MockLlm {
    calls: AtomicUsize,
    delay_ms: u64,
}

#[async_trait]
impl LlmProvider for MockLlm {
    fn provider_id(&self) -> &str {
        "mock-llm"
    }

    async fn complete(&self, _req: LlmRequest) -> CoreResult<LlmResponse> {
        if self.delay_ms > 0 {
            tokio::time::sleep(Duration::from_millis(self.delay_ms)).await;
        }
        let n = self.calls.fetch_add(1, Ordering::SeqCst);
        if n == 0 {
            Ok(LlmResponse {
                model: "mock-model".to_owned(),
                content: "calling echo tool".to_owned(),
                reasoning_content: None,
                tool_calls: vec![ToolCallSpec::new(
                    ToolCallId::from_string("call-1"),
                    "echo_tool",
                    json!({ "msg": "hello" }),
                )],
                usage: TokenUsage {
                    input_tokens: 10,
                    output_tokens: 5,
                    ..TokenUsage::default()
                },
                finish_reason: FinishReason::ToolCalls,
                opaque_state: None,
            })
        } else {
            Ok(LlmResponse {
                model: "mock-model".to_owned(),
                content: "done: echoed hello".to_owned(),
                reasoning_content: None,
                tool_calls: Vec::new(),
                usage: TokenUsage {
                    input_tokens: 12,
                    output_tokens: 6,
                    ..TokenUsage::default()
                },
                finish_reason: FinishReason::Stop,
                opaque_state: None,
            })
        }
    }
}

struct EchoTool;

#[async_trait]
impl Tool for EchoTool {
    fn spec(&self) -> ToolSpec {
        let mut schema = BTreeMap::new();
        schema.insert("type".to_owned(), json!("object"));
        schema.insert(
            "properties".to_owned(),
            json!({ "msg": { "type": "string" } }),
        );
        ToolSpec::new("echo_tool", "Echo a message", schema).with_read_only(true)
    }

    fn is_concurrency_safe(&self) -> bool {
        true
    }

    async fn execute(&self, args: Value, _ctx: &ToolContext) -> CoreResult<ToolOutput> {
        let msg = args
            .get("msg")
            .and_then(Value::as_str)
            .unwrap_or("missing");
        Ok(ToolOutput::ok(format!("echo:{msg}")))
    }
}

fn write_mock_acp_script(dir: &Path, capture_path: &Path) -> std::path::PathBuf {
    let script_path = dir.join("mock_acp_agent.py");
    let capture_json = serde_json::to_string(&capture_path.display().to_string()).unwrap();
    let script = format!(
        r#"import json, os, sys, time

CAPTURE_PATH = {capture_json}

def send(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

def read_msg():
    while True:
        line = sys.stdin.readline()
        if not line:
            return None
        line = line.strip()
        if line:
            return json.loads(line)

session_id = "acp-sess-1"
next_req_id = 100

while True:
    msg = read_msg()
    if msg is None:
        break
    method = msg.get("method")
    req_id = msg.get("id")
    params = msg.get("params", {{}})

    if method == "initialize":
        send({{
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {{
                "protocolVersion": 1,
                "agentCapabilities": {{}},
                "authMethods": [],
                "agentInfo": {{"name": "mock-acp-agent", "version": "0.1.0"}}
            }}
        }})
    elif method == "session/new":
        captured = {{
            "cwd": params.get("cwd"),
            "mcpServers": params.get("mcpServers", []),
            "env": {{
                "QIOQIO_BLACKBOARD_PATH": os.environ.get("QIOQIO_BLACKBOARD_PATH"),
                "QIOQIO_SESSION_ID": os.environ.get("QIOQIO_SESSION_ID"),
                "QIOQIO_AGENT_ID": os.environ.get("QIOQIO_AGENT_ID"),
            }}
        }}
        with open(CAPTURE_PATH, "w") as f:
            json.dump(captured, f)
        send({{
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {{"sessionId": session_id}}
        }})
    elif method == "session/prompt":
        prompt_blocks = params.get("prompt", [])
        prompt_text = "".join(b.get("text", "") for b in prompt_blocks if b.get("type") == "text")
        sys.stderr.write("mock-acp stderr line\n")
        sys.stderr.flush()

        if "MODE_HIGH_USAGE" in prompt_text:
            send({{
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": {{
                    "sessionId": session_id,
                    "update": {{"sessionUpdate": "usage_update", "used": 5000, "size": 8192}}
                }}
            }})
            # Wait briefly for client to send cancel
            for _ in range(20):
                m = read_msg()
                if m and m.get("method") == "session/cancel":
                    send({{"jsonrpc": "2.0", "id": req_id, "result": {{"stopReason": "cancelled"}}}})
                    break
            else:
                send({{"jsonrpc": "2.0", "id": req_id, "result": {{"stopReason": "end_turn"}}}})
            continue

        if "MODE_SLOW" in prompt_text:
            while True:
                m = read_msg()
                if m is None:
                    break
                if m.get("method") == "session/cancel":
                    send({{"jsonrpc": "2.0", "id": req_id, "result": {{"stopReason": "cancelled"}}}})
                    break
            continue

        if "MODE_REFUSAL" in prompt_text:
            send({{"jsonrpc": "2.0", "id": req_id, "result": {{"stopReason": "refusal"}}}})
            continue

        # Stream thought, plan, tool_call, tool_call_update, permissions, usage, message chunks
        send({{
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {{
                "sessionId": session_id,
                "update": {{
                    "sessionUpdate": "agent_thought_chunk",
                    "content": {{"type": "text", "text": "thinking first"}}
                }}
            }}
        }})
        send({{
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {{
                "sessionId": session_id,
                "update": {{
                    "sessionUpdate": "plan",
                    "entries": [{{"content": "inspect repo", "priority": "high", "status": "in_progress"}}]
                }}
            }}
        }})
        send({{
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {{
                "sessionId": session_id,
                "update": {{
                    "sessionUpdate": "tool_call",
                    "toolCallId": "tc-1",
                    "title": "Read README",
                    "name": "read_file",
                    "status": "in_progress",
                    "rawInput": {{"path": "README.md"}}
                }}
            }}
        }})

        # Request permission for safe read
        next_req_id += 1
        safe_perm_id = next_req_id
        send({{
            "jsonrpc": "2.0",
            "id": safe_perm_id,
            "method": "session/request_permission",
            "params": {{
                "sessionId": session_id,
                "toolCall": {{"toolCallId": "tc-1", "title": "read_file README.md", "name": "read_file"}},
                "options": [
                    {{"optionId": "allow-once", "name": "Allow once", "kind": "allow_once"}},
                    {{"optionId": "reject-once", "name": "Reject once", "kind": "reject_once"}}
                ]
            }}
        }})
        perm1 = read_msg()
        safe_outcome = perm1.get("result", {{}}).get("outcome", {{}})

        # Request permission for unsafe write
        next_req_id += 1
        write_perm_id = next_req_id
        send({{
            "jsonrpc": "2.0",
            "id": write_perm_id,
            "method": "session/request_permission",
            "params": {{
                "sessionId": session_id,
                "toolCall": {{"toolCallId": "tc-2", "title": "write_file .env", "name": "write_file"}},
                "options": [
                    {{"optionId": "allow-once", "name": "Allow once", "kind": "allow_once"}},
                    {{"optionId": "reject-once", "name": "Reject once", "kind": "reject_once"}}
                ]
            }}
        }})
        perm2 = read_msg()
        write_outcome = perm2.get("result", {{}}).get("outcome", {{}})

        send({{
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {{
                "sessionId": session_id,
                "update": {{
                    "sessionUpdate": "tool_call_update",
                    "toolCallId": "tc-1",
                    "status": "completed",
                    "rawOutput": {{"ok": True}}
                }}
            }}
        }})
        send({{
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {{
                "sessionId": session_id,
                "update": {{"sessionUpdate": "usage_update", "used": 120, "size": 8192}}
            }}
        }})
        send({{
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {{
                "sessionId": session_id,
                "update": {{
                    "sessionUpdate": "agent_message_chunk",
                    "content": {{"type": "text", "text": f"safe={{safe_outcome.get('optionId', safe_outcome.get('outcome'))}}; "}}
                }}
            }}
        }})
        send({{
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {{
                "sessionId": session_id,
                "update": {{
                    "sessionUpdate": "agent_message_chunk",
                    "content": {{"type": "text", "text": f"write={{write_outcome.get('optionId', write_outcome.get('outcome'))}}"}}
                }}
            }}
        }})
        send({{"jsonrpc": "2.0", "id": req_id, "result": {{"stopReason": "end_turn"}}}})
"#
    );
    fs::write(&script_path, script).unwrap();
    script_path
}

async fn assert_pid_reaped(pid: u32) {
    let deadline = tokio::time::Instant::now() + Duration::from_millis(1000);
    loop {
        let proc_dir = format!("/proc/{pid}");
        let alive_via_kill = std::process::Command::new("kill")
            .args(["-0", &pid.to_string()])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        let proc_exists = Path::new(&proc_dir).exists();
        if !alive_via_kill && !proc_exists {
            return;
        }
        if tokio::time::Instant::now() >= deadline {
            panic!(
                "child PID {pid} was not reaped in time (alive_via_kill={alive_via_kill}, proc_exists={proc_exists})"
            );
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}
