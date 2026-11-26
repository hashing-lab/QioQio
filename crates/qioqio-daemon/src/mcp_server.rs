//! QioQio MCP Server：通过 Streamable HTTP (`POST/DELETE /api/mcp`) 暴露统一能力入口。
//!
//! 职责与安全边界（Phase 8）：
//! - 为 Claude Code、Codex、Pi、Cursor 等本地 Agent 提供统一的能力访问入口；
//! - **绝不**主动改写 `~/.claude.json`、`~/.codex/config.toml`、`~/.pi` 等任何外部 Agent 配置文件；
//!   通过 `GET /api/mcp/client-snippets` 生成可读配置片段与 CLI 桥接命令（`qioqio mcp serve`）；
//! - 每次 `tools/list` / `tools/call` / `resources/list` / `resources/read` 实时受
//!   `CapabilityStore` + `SkillRuntime` + `ToolRuntime` 权限控制约束，禁用立即生效。

use std::collections::{BTreeMap, VecDeque};
use std::path::Path;
use std::sync::{Arc, Mutex};

use http::StatusCode;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::approvals::ApprovalMode;
use crate::capabilities::{CapabilityDecision, CapabilityStore};
use crate::capability_sync::CapabilitySyncService;
use crate::events::now_unix_ms;
use crate::skill_runtime::SkillRuntime;
use crate::tool_runtime::ToolRuntime;

const MAX_MCP_SERVER_SESSIONS: usize = 256;
const MCP_PROTOCOL_VERSION: &str = "2024-11-05";

#[derive(Debug, Clone)]
struct McpServerSession {
    agent_id: Option<String>,
    site_domain: Option<String>,
    seen_revision: u64,
    last_seen_at: u64,
}

#[derive(Debug, Default)]
struct ServerSessionsInner {
    order: VecDeque<String>,
    map: BTreeMap<String, McpServerSession>,
}

impl ServerSessionsInner {
    fn create_session(
        &mut self,
        id: String,
        agent_id: Option<&str>,
        site_domain: Option<&str>,
        rev: u64,
    ) -> McpServerSession {
        let now = now_unix_ms();
        while self.map.len() >= MAX_MCP_SERVER_SESSIONS {
            let Some(oldest) = self.order.pop_front() else {
                break;
            };
            self.map.remove(&oldest);
        }
        let s = McpServerSession {
            agent_id: agent_id.map(str::to_string),
            site_domain: site_domain.map(str::to_string),
            seen_revision: rev,
            last_seen_at: now,
        };
        self.order.push_back(id.clone());
        self.map.insert(id, s.clone());
        s
    }

    fn validate_and_touch(
        &mut self,
        id: &str,
        req_agent: Option<&str>,
        req_site: Option<&str>,
    ) -> Result<McpServerSession, (StatusCode, &'static str)> {
        let now = now_unix_ms();
        let Some(existing) = self.map.get_mut(id) else {
            return Err((StatusCode::NOT_FOUND, "unknown or expired Mcp-Session-Id"));
        };
        if let Some(a) = req_agent
            && existing.agent_id.as_deref() != Some(a)
        {
            return Err((
                StatusCode::FORBIDDEN,
                "X-QioQio-Agent-Id does not match session bound at initialize",
            ));
        }
        if let Some(d) = req_site
            && existing.site_domain.as_deref() != Some(d)
        {
            return Err((
                StatusCode::FORBIDDEN,
                "X-QioQio-Site-Domain does not match session bound at initialize",
            ));
        }
        existing.last_seen_at = now;
        Ok(existing.clone())
    }

    fn remove(&mut self, id: &str) -> bool {
        self.order.retain(|k| k != id);
        self.map.remove(id).is_some()
    }
}

pub struct McpServerHttpReply {
    pub status: StatusCode,
    pub session_id: String,
    pub capability_revision: u64,
    pub body: Option<Value>,
}

/// QioQio Streamable HTTP MCP Server 状态与 JSON-RPC 2.0 处理器。
pub struct McpServerState {
    capabilities: Arc<CapabilityStore>,
    skill_runtime: Arc<SkillRuntime>,
    tool_runtime: Arc<ToolRuntime>,
    sync: Arc<CapabilitySyncService>,
    sessions: Mutex<ServerSessionsInner>,
}

impl McpServerState {
    #[must_use]
    pub fn new(
        capabilities: Arc<CapabilityStore>,
        skill_runtime: Arc<SkillRuntime>,
        tool_runtime: Arc<ToolRuntime>,
        sync: Arc<CapabilitySyncService>,
    ) -> Arc<Self> {
        Arc::new(Self {
            capabilities,
            skill_runtime,
            tool_runtime,
            sync,
            sessions: Mutex::new(ServerSessionsInner::default()),
        })
    }

    #[must_use]
    pub fn has_session(&self, session_id: &str) -> bool {
        self.sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .map
            .contains_key(session_id)
    }

    pub fn validate_session_headers(
        &self,
        session_id: &str,
        req_agent: Option<&str>,
        req_site: Option<&str>,
    ) -> Result<(), (StatusCode, &'static str)> {
        let mut inner = self
            .sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        inner
            .validate_and_touch(session_id, req_agent, req_site)
            .map(|_| ())
    }

    /// 处理 `POST /api/mcp` JSON-RPC 2.0 请求或通知。
    pub async fn handle_post(
        &self,
        incoming_session_id: Option<&str>,
        agent_id: Option<&str>,
        site_domain: Option<&str>,
        payload: Option<Value>,
    ) -> McpServerHttpReply {
        let cur_rev = self.capabilities.snapshot().capability_revision;
        let incoming_sid = incoming_session_id.map(str::trim).filter(|s| !s.is_empty());
        let norm_agent = agent_id.map(str::trim).filter(|s| !s.is_empty());
        let norm_site = site_domain.map(str::trim).filter(|s| !s.is_empty());

        let Some(msg) = payload else {
            return McpServerHttpReply {
                status: StatusCode::BAD_REQUEST,
                session_id: incoming_sid.unwrap_or("").to_string(),
                capability_revision: cur_rev,
                body: Some(jsonrpc_error(
                    Value::Null,
                    -32600,
                    "missing JSON-RPC request body",
                )),
            };
        };
        let Some(obj) = msg.as_object() else {
            return McpServerHttpReply {
                status: StatusCode::BAD_REQUEST,
                session_id: incoming_sid.unwrap_or("").to_string(),
                capability_revision: cur_rev,
                body: Some(jsonrpc_error(
                    Value::Null,
                    -32600,
                    "JSON-RPC payload must be an object",
                )),
            };
        };

        let id = obj.get("id").cloned();
        let method = obj.get("method").and_then(Value::as_str).unwrap_or("");
        let params = obj.get("params").cloned().unwrap_or_else(|| json!({}));
        let err_id = id.clone().unwrap_or(Value::Null);

        let (session_id, session) = if method == "initialize" {
            if let Some(existing_sid) = incoming_sid {
                let res = {
                    let mut inner = self
                        .sessions
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    inner.validate_and_touch(existing_sid, norm_agent, norm_site)
                };
                match res {
                    Ok(s) => (existing_sid.to_string(), s),
                    Err((status, msg)) => {
                        return McpServerHttpReply {
                            status,
                            session_id: existing_sid.to_string(),
                            capability_revision: cur_rev,
                            body: Some(jsonrpc_error(err_id, -32001, msg)),
                        };
                    }
                }
            } else {
                let new_sid = format!("qio-mcp-{}", Uuid::new_v4());
                let created = {
                    let mut inner = self
                        .sessions
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    inner.create_session(new_sid.clone(), norm_agent, norm_site, cur_rev)
                };
                (new_sid, created)
            }
        } else {
            let Some(existing_sid) = incoming_sid else {
                return McpServerHttpReply {
                    status: StatusCode::BAD_REQUEST,
                    session_id: String::new(),
                    capability_revision: cur_rev,
                    body: Some(jsonrpc_error(
                        err_id,
                        -32001,
                        "missing Mcp-Session-Id; call initialize first",
                    )),
                };
            };
            let res = {
                let mut inner = self
                    .sessions
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                inner.validate_and_touch(existing_sid, norm_agent, norm_site)
            };
            match res {
                Ok(s) => (existing_sid.to_string(), s),
                Err((status, msg)) => {
                    return McpServerHttpReply {
                        status,
                        session_id: existing_sid.to_string(),
                        capability_revision: cur_rev,
                        body: Some(jsonrpc_error(err_id, -32001, msg)),
                    };
                }
            }
        };

        let _ = self.sync.register_or_touch_session(
            &session_id,
            session.agent_id.as_deref(),
            session.site_domain.as_deref(),
        );

        // JSON-RPC Notification (no id) -> 202 Accepted
        if id.is_none()
            || matches!(id.as_ref(), Some(Value::Null)) && method.starts_with("notifications/")
        {
            return McpServerHttpReply {
                status: StatusCode::ACCEPTED,
                session_id,
                capability_revision: cur_rev,
                body: None,
            };
        }
        let req_id = id.unwrap_or(Value::Null);
        if method.is_empty() {
            return McpServerHttpReply {
                status: StatusCode::BAD_REQUEST,
                session_id,
                capability_revision: cur_rev,
                body: Some(jsonrpc_error(req_id, -32600, "missing JSON-RPC method")),
            };
        }

        let eff_agent = session.agent_id.as_deref();
        let eff_site = session.site_domain.as_deref();

        let result: Result<Value, (i64, String)> = match method {
            "initialize" => {
                if let Some(entry) = self
                    .sessions
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .map
                    .get_mut(&session_id)
                {
                    entry.seen_revision = cur_rev;
                }
                Ok(json!({
                    "protocolVersion": MCP_PROTOCOL_VERSION,
                    "capabilities": {
                        "tools": { "listChanged": true },
                        "resources": { "listChanged": true },
                        "prompts": {}
                    },
                    "serverInfo": {
                        "name": "qioqio-mcp-server",
                        "version": crate::VERSION,
                    },
                    "instructions": "Use QioQio discovery tools (`qioqio.skills.search`, `qioqio.skills.load`, `qioqio.tools.search`) or invoke permitted QioQio / connected MCP tools dynamically.",
                }))
            }
            "ping" => Ok(json!({})),
            "tools/list" => {
                let snap = self.capabilities.snapshot();
                let agent_pol = self.tool_runtime.agent_registry_policy_for(eff_agent);
                let mut seen_names: BTreeMap<String, usize> = BTreeMap::new();
                let callable_tools: Vec<_> = snap
                    .tools
                    .iter()
                    .filter_map(|t| {
                        if !t.has_handler {
                            return None;
                        }
                        let eval = self.capabilities.evaluate_tool_policy(
                            &t.id,
                            eff_agent,
                            eff_site,
                            agent_pol.as_deref(),
                        );
                        if eval.decision == CapabilityDecision::Deny {
                            None
                        } else {
                            Some((t, eval.decision == CapabilityDecision::Ask))
                        }
                    })
                    .collect();
                for (t, _) in &callable_tools {
                    *seen_names.entry(t.name.clone()).or_insert(0) += 1;
                }
                let list: Vec<Value> = callable_tools
                    .into_iter()
                    .map(|(t, requires_approval)| {
                        let exposed_name = if seen_names.get(&t.name).copied().unwrap_or(0) > 1 {
                            t.id.clone()
                        } else {
                            t.name.clone()
                        };
                        let approval_tag = if requires_approval {
                            " [requires approval]"
                        } else {
                            ""
                        };
                        json!({
                            "name": exposed_name,
                            "description": format!("[{}]{approval_tag} {}", t.source_label, t.description),
                            "inputSchema": t.schema,
                        })
                    })
                    .collect();
                if let Some(entry) = self
                    .sessions
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .map
                    .get_mut(&session_id)
                {
                    entry.seen_revision = snap.capability_revision;
                }
                self.sync
                    .mark_session_synced(&session_id, snap.capability_revision);
                Ok(json!({ "tools": list }))
            }
            "tools/call" => {
                let tool_name = params
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .trim();
                if tool_name.is_empty() {
                    Err((-32602, "params.name is required".into()))
                } else {
                    let args = params
                        .get("arguments")
                        .cloned()
                        .unwrap_or_else(|| json!({}));
                    let res = self
                        .tool_runtime
                        .execute_tool(
                            tool_name,
                            args,
                            Some(&session_id),
                            eff_agent,
                            eff_site,
                            None,
                        )
                        .await;
                    if res.ok
                        && res.tool_name == "qioqio.skills.load"
                        && let Some(sid) = res.output.get("skillId").and_then(Value::as_str)
                    {
                        self.sync.record_loaded_skill(&session_id, sid);
                    }
                    let delta_opt = self.sync.sync_delta_for_session(&session_id);
                    if res.ok {
                        let text = serde_json::to_string_pretty(&res.output).unwrap_or_default();
                        let mut content = vec![json!({ "type": "text", "text": text })];
                        if let Some(delta) = delta_opt {
                            content.push(json!({ "type": "text", "text": delta.compact_notice }));
                        }
                        Ok(json!({
                            "content": content,
                            "structuredContent": res.output,
                            "isError": false,
                        }))
                    } else {
                        let err_msg = res.error.unwrap_or_else(|| "tool execution failed".into());
                        Ok(json!({
                            "content": [{ "type": "text", "text": err_msg }],
                            "isError": true,
                        }))
                    }
                }
            }
            "resources/list" => {
                let snap = self.capabilities.snapshot();
                let agent_pol = self.tool_runtime.agent_registry_policy_for(eff_agent);
                let resources: Vec<Value> = snap
                    .skills
                    .into_iter()
                    .filter(|s| {
                        self.capabilities
                            .evaluate_skill_policy(&s.id, eff_agent, eff_site, agent_pol.as_deref())
                            .decision
                            != CapabilityDecision::Deny
                    })
                    .map(|s| {
                        json!({
                            "uri": format!("qioqio://skill/{}", s.id),
                            "name": s.name,
                            "description": format!("[{}] {}", s.source_label, s.description),
                            "mimeType": "text/markdown",
                        })
                    })
                    .collect();
                Ok(json!({ "resources": resources }))
            }
            "resources/read" => {
                let uri = params
                    .get("uri")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .trim();
                let Some(rest) = uri.strip_prefix("qioqio://skill/") else {
                    return McpServerHttpReply {
                        status: StatusCode::OK,
                        session_id,
                        capability_revision: cur_rev,
                        body: Some(jsonrpc_error(
                            req_id,
                            -32602,
                            format!("unsupported resource URI '{uri}'"),
                        )),
                    };
                };
                let (skill_id, ref_path) = match rest.split_once('/') {
                    Some((sid, rel)) => (sid, Some(rel)),
                    None => (rest, None),
                };
                match self
                    .skill_runtime
                    .load_skill_checked(
                        skill_id,
                        ref_path,
                        eff_agent,
                        eff_site,
                        Some(&session_id),
                        ApprovalMode::default(),
                    )
                    .await
                {
                    Ok(loaded) => {
                        self.sync.record_loaded_skill(&session_id, &loaded.skill_id);
                        let text = loaded.reference_content.unwrap_or(loaded.content);
                        Ok(json!({
                            "contents": [{
                                "uri": uri,
                                "mimeType": "text/markdown",
                                "text": text,
                            }]
                        }))
                    }
                    Err(err) => Err((-32004, err)),
                }
            }
            "prompts/list" => Ok(json!({ "prompts": [] })),
            other => Err((-32601, format!("method '{other}' not found"))),
        };

        let body = match result {
            Ok(res) => json!({
                "jsonrpc": "2.0",
                "id": req_id,
                "result": res,
            }),
            Err((code, message)) => jsonrpc_error(req_id, code, message),
        };
        let _ = session.seen_revision;
        let _ = session.last_seen_at;
        McpServerHttpReply {
            status: StatusCode::OK,
            session_id,
            capability_revision: self.capabilities.snapshot().capability_revision,
            body: Some(body),
        }
    }

    pub fn close_session(&self, session_id: &str) -> bool {
        self.sync.remove_session(session_id);
        self.sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(session_id)
    }

    /// 生成仅供用户按需复制配置到各本地 Agent 的只读接入片段（绝不触碰外部配置文件）。
    #[must_use]
    pub fn client_snippets(control_port: u16, qioqio_home: &Path) -> Value {
        let home_str = qioqio_home.display().to_string();
        let mcp_url = format!("http://127.0.0.1:{control_port}/api/mcp");
        json!({
            "mcpEndpoint": mcp_url,
            "controlPort": control_port,
            "readOnlyExternalConfigs": true,
            "note": "复制以下配置片段到对应客户端（QioQio 绝不自动修改 ~/.claude.json、~/.codex/config.toml 或 ~/.pi）。",
            "snippets": {
                "claudeCode": {
                    "targetFile": "~/.claude.json",
                    "transport": "stdio",
                    "config": {
                        "mcpServers": {
                            "qioqio": {
                                "command": "qioqio",
                                "args": ["--home", home_str, "mcp", "serve", "--agent", "claude-code"]
                            }
                        }
                    }
                },
                "codex": {
                    "targetFile": "~/.codex/config.toml",
                    "transport": "stdio",
                    "toml": format!(
                        "[mcp_servers.qioqio]\ncommand = \"qioqio\"\nargs = [\"--home\", \"{home_str}\", \"mcp\", \"serve\", \"--agent\", \"codex\"]\nenabled = true\n"
                    )
                },
                "pi": {
                    "targetFile": "~/.pi/agent/settings.json",
                    "transport": "stdio",
                    "config": {
                        "mcpServers": {
                            "qioqio": {
                                "command": "qioqio",
                                "args": ["--home", home_str, "mcp", "serve", "--agent", "pi"]
                            }
                        }
                    }
                },
                "cursor": {
                    "targetFile": "~/.cursor/mcp.json",
                    "transport": "stdio",
                    "config": {
                        "mcpServers": {
                            "qioqio": {
                                "command": "qioqio",
                                "args": ["--home", home_str, "mcp", "serve", "--agent", "cursor"]
                            }
                        }
                    }
                },
                "streamableHttp": {
                    "url": mcp_url,
                    "headers": {
                        "Authorization": "Bearer <from <home>/runtime/router/state/control-api-token>"
                    }
                }
            }
        })
    }
}

fn jsonrpc_error(id: Value, code: i64, message: impl Into<String>) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {
            "code": code,
            "message": message.into(),
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[tokio::test]
    async fn mcp_server_lists_and_calls_tools_reads_skills_and_respects_revocation() {
        let tmp = std::env::temp_dir().join(format!("qioqio-mcp-srv-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        let fake_home = tmp.join("home");
        fs::create_dir_all(fake_home.join(".claude/skills/runbook")).unwrap();
        fs::write(
            fake_home.join(".claude/skills/runbook/SKILL.md"),
            "---\nname: runbook\ndescription: Ops runbook\n---\nStep 1: Verify health\n",
        )
        .unwrap();

        let caps = Arc::new(CapabilityStore::load_or_init(tmp.join("capabilities.json")));
        let skills_dir = tmp.join("skills");
        let skill_rt = Arc::new(SkillRuntime::new(Arc::clone(&caps), skills_dir.clone()));
        let plane = Arc::new(qioqio_gateway::PolicyPlane::new(
            qioqio_policy::BypassConfig::empty(),
            qioqio_policy::OrderedRuleStore::new(),
            qioqio_policy::EndpointRegistry::from_document(
                &qioqio_policy::EndpointDocument::builtin(),
            )
            .unwrap(),
        ));
        let agents = Arc::new(crate::agents::AgentRegistry::load_or_init(
            tmp.join("agents.json"),
            tmp.join("profiles.json"),
        ));
        let requests = Arc::new(crate::requests::RequestStore::new());
        let process: Arc<dyn qioqio_platform::process::ProcessInfo> =
            Arc::new(qioqio_platform::process::FakeProcessInfo::new());
        let bus = Arc::new(crate::events::EventBus::new(128));
        let tool_rt = ToolRuntime::new(crate::tool_runtime::ToolRuntimeDeps {
            capabilities: Arc::clone(&caps),
            skills: Arc::clone(&skill_rt),
            plane,
            agents,
            requests,
            process,
            bus: Arc::clone(&bus),
        });
        let sync = CapabilitySyncService::new(
            Arc::clone(&caps),
            Arc::clone(&skill_rt),
            Arc::clone(&tool_rt),
            Arc::clone(&bus),
        );
        caps.scan_with_dirs(
            Some(&fake_home),
            &[],
            None,
            &[],
            &[],
            Some(&skills_dir),
            1_000,
        );

        let srv = McpServerState::new(caps.clone(), skill_rt.clone(), tool_rt, sync);

        let init = srv
            .handle_post(
                None,
                Some("claude-agent"),
                None,
                Some(json!({"jsonrpc": "2.0", "id": 1, "method": "initialize"})),
            )
            .await;
        assert_eq!(init.status, StatusCode::OK);
        let sid = init.session_id.clone();

        let notif = srv
            .handle_post(
                Some(&sid),
                None,
                None,
                Some(json!({"jsonrpc": "2.0", "method": "notifications/initialized"})),
            )
            .await;
        assert_eq!(notif.status, StatusCode::ACCEPTED);

        let list_res = srv
            .handle_post(
                Some(&sid),
                None,
                None,
                Some(json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"})),
            )
            .await;
        let tools = list_res.body.unwrap()["result"]["tools"]
            .as_array()
            .unwrap()
            .clone();
        assert_eq!(
            tools.len(),
            crate::capabilities::default_builtin_handler_ids().len()
        );

        let res_list = srv
            .handle_post(
                Some(&sid),
                None,
                None,
                Some(json!({"jsonrpc": "2.0", "id": 3, "method": "resources/list"})),
            )
            .await;
        let uri = res_list.body.unwrap()["result"]["resources"][0]["uri"]
            .as_str()
            .unwrap()
            .to_string();

        let res_read = srv
            .handle_post(Some(&sid), None, None, Some(json!({"jsonrpc": "2.0", "id": 4, "method": "resources/read", "params": { "uri": uri }})))
            .await;
        assert!(
            res_read.body.unwrap()["result"]["contents"][0]["text"]
                .as_str()
                .unwrap()
                .contains("Step 1")
        );

        // Default Auto policy allows read-only tools; explicit Ask fails closed offline
        let auto_ok = srv
            .handle_post(
                Some(&sid),
                None,
                None,
                Some(json!({
                    "jsonrpc": "2.0",
                    "id": 39,
                    "method": "tools/call",
                    "params": { "name": "qioqio.runtime.status", "arguments": {} }
                })),
            )
            .await;
        assert_eq!(auto_ok.body.unwrap()["result"]["isError"], false);

        caps.set_policy_decision("tool", "tool-native-runtime-status", "ask", 1_900)
            .unwrap();
        let offline_ask = srv
            .handle_post(
                Some(&sid),
                None,
                None,
                Some(json!({
                    "jsonrpc": "2.0",
                    "id": 40,
                    "method": "tools/call",
                    "params": { "name": "qioqio.runtime.status", "arguments": {} }
                })),
            )
            .await;
        let err_res = offline_ask.body.unwrap();
        assert_eq!(err_res["result"]["isError"], true);
        assert!(
            err_res["result"]["content"][0]["text"]
                .as_str()
                .unwrap_or("")
                .contains("approval_required")
        );

        // Disable skill -> next resources/read fails immediately
        let skill_id = caps.snapshot().skills[0].id.clone();
        caps.set_item_enabled("skill", &skill_id, false, 2_000)
            .unwrap();
        let revoked_read = srv
            .handle_post(Some(&sid), None, None, Some(json!({"jsonrpc": "2.0", "id": 5, "method": "resources/read", "params": { "uri": uri }})))
            .await;
        assert!(revoked_read.body.unwrap().get("error").is_some());

        let snippets = McpServerState::client_snippets(18082, &tmp);
        assert!(
            snippets["snippets"]["codex"]["toml"]
                .as_str()
                .unwrap()
                .contains("mcp_servers.qioqio")
        );
        assert!(
            snippets["snippets"]["codex"]["toml"]
                .as_str()
                .unwrap()
                .contains("\"--agent\", \"codex\"")
        );
        assert!(
            snippets["snippets"]["claudeCode"]["config"]["mcpServers"]["qioqio"]["args"]
                .as_array()
                .unwrap()
                .iter()
                .any(|v| v.as_str() == Some("claude-code"))
        );

        // Non-initialize without Mcp-Session-Id -> 400 BAD_REQUEST
        let missing_sid = srv
            .handle_post(
                None,
                None,
                None,
                Some(json!({"jsonrpc": "2.0", "id": 91, "method": "tools/list"})),
            )
            .await;
        assert_eq!(missing_sid.status, StatusCode::BAD_REQUEST);

        // Unknown / closed Mcp-Session-Id -> 404 NOT_FOUND
        let unknown_sid = srv
            .handle_post(
                Some("qio-mcp-does-not-exist"),
                None,
                None,
                Some(json!({"jsonrpc": "2.0", "id": 92, "method": "tools/list"})),
            )
            .await;
        assert_eq!(unknown_sid.status, StatusCode::NOT_FOUND);

        // Spoofing X-QioQio-Agent-Id on existing session -> 403 FORBIDDEN
        let spoofed = srv
            .handle_post(
                Some(&sid),
                Some("spoofed-agent"),
                None,
                Some(json!({"jsonrpc": "2.0", "id": 93, "method": "tools/list"})),
            )
            .await;
        assert_eq!(spoofed.status, StatusCode::FORBIDDEN);

        // Same bound agent header succeeds cleanly
        let same_agent = srv
            .handle_post(
                Some(&sid),
                Some("claude-agent"),
                None,
                Some(json!({"jsonrpc": "2.0", "id": 94, "method": "ping"})),
            )
            .await;
        assert_eq!(same_agent.status, StatusCode::OK);

        assert!(srv.close_session(&sid));
        assert!(!srv.has_session(&sid));

        // Closed session is immediately rejected
        let after_close = srv
            .handle_post(
                Some(&sid),
                None,
                None,
                Some(json!({"jsonrpc": "2.0", "id": 95, "method": "ping"})),
            )
            .await;
        assert_eq!(after_close.status, StatusCode::NOT_FOUND);

        let _ = fs::remove_dir_all(&tmp);
    }
}
