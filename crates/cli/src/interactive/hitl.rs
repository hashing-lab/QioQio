use async_trait::async_trait;
use qioqio_core::CoreResult;
use qioqio_plugins::m10_safety_guard::{
    ApprovalRequest, ApprovalResponse, AskUserRequest, AskUserResponse, HitlApprover,
};
use tokio::sync::{mpsc, oneshot};

fn prev_char_boundary(s: &str, idx: usize) -> usize {
    if idx == 0 {
        return 0;
    }
    let mut i = idx.min(s.len()).saturating_sub(1);
    while i > 0 && !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

fn next_char_boundary(s: &str, idx: usize) -> usize {
    if idx >= s.len() {
        return s.len();
    }
    let mut i = idx.saturating_add(1);
    while i < s.len() && !s.is_char_boundary(i) {
        i += 1;
    }
    i.min(s.len())
}

fn text_insert_char(buf: &mut String, cursor_byte: &mut usize, ch: char) {
    let pos = (*cursor_byte).min(buf.len());
    buf.insert(pos, ch);
    *cursor_byte = pos + ch.len_utf8();
}

fn text_backspace(buf: &mut String, cursor_byte: &mut usize) {
    if *cursor_byte > 0 && *cursor_byte <= buf.len() {
        let prev = prev_char_boundary(buf, *cursor_byte);
        buf.drain(prev..*cursor_byte);
        *cursor_byte = prev;
    }
}

/// Active modal overlay waiting for a synchronous operator decision via `ChannelHitlApprover`.
#[derive(Debug)]
pub enum PendingHitlModal {
    Approve {
        request: ApprovalRequest,
        reply: Option<oneshot::Sender<ApprovalResponse>>,
    },
    AskUser {
        request: AskUserRequest,
        reply: Option<oneshot::Sender<AskUserResponse>>,
        answer: String,
        cursor_byte: usize,
        selected_option: Option<usize>,
    },
}

impl PendingHitlModal {
    pub fn approve(
        request: ApprovalRequest,
        reply: oneshot::Sender<ApprovalResponse>,
    ) -> Self {
        Self::Approve {
            request,
            reply: Some(reply),
        }
    }

    pub fn ask_user(
        request: AskUserRequest,
        reply: oneshot::Sender<AskUserResponse>,
    ) -> Self {
        // Start the highlight on the listed default option, so Enter-without-typing submits the
        // default whether or not it is listed first, and an Up/Down move is what gets submitted.
        let selected_option = match request.default_option.as_deref() {
            Some(def) => request.options.iter().position(|opt| opt == def),
            None if request.options.is_empty() => None,
            None => Some(0),
        };
        Self::AskUser {
            request,
            reply: Some(reply),
            answer: String::new(),
            cursor_byte: 0,
            selected_option,
        }
    }

    pub fn send_approval(&mut self, approved: bool, note: Option<String>) {
        if let Self::Approve { reply, .. } = self
            && let Some(tx) = reply.take()
        {
            let _ = tx.send(ApprovalResponse { approved, note });
        }
    }

    pub fn cancel_fail_closed(&mut self) {
        match self {
            Self::Approve { reply, .. } => {
                if let Some(tx) = reply.take() {
                    let _ = tx.send(ApprovalResponse {
                        approved: false,
                        note: Some("cancelled by user".to_owned()),
                    });
                }
            }
            Self::AskUser { reply, .. } => {
                if let Some(tx) = reply.take() {
                    let _ = tx.send(AskUserResponse {
                        answered: false,
                        answer: "cancelled by user".to_owned(),
                    });
                }
            }
        }
    }

    pub fn submit_ask_user(&mut self) -> Result<(), String> {
        let Self::AskUser {
            request,
            reply,
            answer,
            selected_option,
            ..
        } = self
        else {
            return Ok(());
        };
        let trimmed = answer.trim();
        let chosen = if !trimmed.is_empty() {
            answer.trim_end_matches(['\r', '\n']).to_owned()
        } else if let Some(idx) = *selected_option
            && let Some(opt) = request.options.get(idx)
        {
            // The option the operator highlighted outranks the request's default.
            opt.clone()
        } else if let Some(def) = &request.default_option {
            def.clone()
        } else {
            return Err("Enter an answer or press Esc to cancel.".to_owned());
        };
        if let Some(tx) = reply.take() {
            let _ = tx.send(AskUserResponse {
                answered: true,
                answer: chosen,
            });
        }
        Ok(())
    }

    pub fn insert_char(&mut self, ch: char) {
        if let Self::AskUser { answer, cursor_byte, .. } = self && ch != '\n' && ch != '\r' {
            text_insert_char(answer, cursor_byte, ch);
        }
    }

    pub fn insert_str(&mut self, text: &str) {
        for ch in text.chars() {
            if ch != '\n' && ch != '\r' {
                self.insert_char(ch);
            }
        }
    }

    pub fn backspace(&mut self) {
        if let Self::AskUser { answer, cursor_byte, .. } = self {
            text_backspace(answer, cursor_byte);
        }
    }

    pub fn move_left(&mut self) {
        if let Self::AskUser { answer, cursor_byte, .. } = self {
            *cursor_byte = prev_char_boundary(answer, *cursor_byte);
        }
    }

    pub fn move_right(&mut self) {
        if let Self::AskUser { answer, cursor_byte, .. } = self {
            *cursor_byte = next_char_boundary(answer, *cursor_byte);
        }
    }

    pub fn select_prev_option(&mut self) {
        if let Self::AskUser { request, selected_option, .. } = self && !request.options.is_empty() {
            *selected_option = Some(match *selected_option {
                Some(idx) if idx > 0 => idx - 1,
                _ => request.options.len() - 1,
            });
        }
    }

    pub fn select_next_option(&mut self) {
        if let Self::AskUser { request, selected_option, .. } = self && !request.options.is_empty() {
            *selected_option = Some(match *selected_option {
                Some(idx) => (idx + 1) % request.options.len(),
                None => 0,
            });
        }
    }
}

/// Interactive HITL UI request forwarded from `ChannelHitlApprover` to the active frontend.
#[derive(Debug)]
pub enum HitlUiRequest {
    Approve {
        request: ApprovalRequest,
        reply: oneshot::Sender<ApprovalResponse>,
    },
    AskUser {
        request: AskUserRequest,
        reply: oneshot::Sender<AskUserResponse>,
    },
}

/// Async channel-backed `HitlApprover` for interactive `chat` mode.
///
/// Strictly Fail-Closed: if the UI channel is closed (`SendError`) or the UI drops the
/// oneshot reply sender (`RecvError`), all approvals and `ask_user` prompts deny safely.
#[derive(Clone, Debug)]
pub struct ChannelHitlApprover {
    tx: mpsc::Sender<HitlUiRequest>,
}

impl ChannelHitlApprover {
    pub fn new(tx: mpsc::Sender<HitlUiRequest>) -> Self {
        Self { tx }
    }
}

#[async_trait]
impl HitlApprover for ChannelHitlApprover {
    async fn request_approval(&self, req: ApprovalRequest) -> CoreResult<ApprovalResponse> {
        let tool_name = req.tool_name.clone();
        let (reply_tx, reply_rx) = oneshot::channel();
        if self
            .tx
            .send(HitlUiRequest::Approve {
                request: req,
                reply: reply_tx,
            })
            .await
            .is_err()
        {
            return Ok(ApprovalResponse {
                approved: false,
                note: Some(format!(
                    "fail-closed: interactive UI channel closed before approval for '{tool_name}'"
                )),
            });
        }

        match reply_rx.await {
            Ok(resp) => Ok(resp),
            Err(_) => Ok(ApprovalResponse {
                approved: false,
                note: Some(format!(
                    "fail-closed: interactive UI dropped approval response for '{tool_name}'"
                )),
            }),
        }
    }

    async fn ask_user(&self, req: AskUserRequest) -> CoreResult<AskUserResponse> {
        let (reply_tx, reply_rx) = oneshot::channel();
        if self
            .tx
            .send(HitlUiRequest::AskUser {
                request: req,
                reply: reply_tx,
            })
            .await
            .is_err()
        {
            return Ok(AskUserResponse {
                answered: false,
                answer: "fail-closed: interactive UI channel closed before ask_user completed"
                    .to_owned(),
            });
        }

        match reply_rx.await {
            Ok(resp) => Ok(resp),
            Err(_) => Ok(AskUserResponse {
                answered: false,
                answer: "fail-closed: interactive UI dropped ask_user response".to_owned(),
            }),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};
    use std::path::PathBuf;
    use std::sync::Arc;

    use qioqio_core::{
        AgentId, DefaultSessionState, EventLog, ExecutorKind, HarnessPlugin,
        InMemoryBlackboardStore, InMemoryEventLog, PluginContext, SessionId, SessionState,
        ToolCallId, ToolCallNext, ToolCallSpec, ToolContext, ToolOutput,
    };
    use qioqio_plugins::m10_safety_guard::{SafetyGuardConfig, SafetyGuardPlugin};
    use serde_json::json;

    use super::*;

    fn sample_approval_req(tool_name: &str) -> ApprovalRequest {
        ApprovalRequest {
            session_id: SessionId::new(),
            agent_id: AgentId::from_string("worker"),
            tool_name: tool_name.to_owned(),
            arguments: json!({"command": "rm -rf build"}),
            reason: "high risk command".to_owned(),
        }
    }

    fn sample_ask_req(default_option: Option<&str>) -> AskUserRequest {
        AskUserRequest {
            session_id: SessionId::new(),
            agent_id: AgentId::from_string("worker"),
            question: "Proceed with migration?".to_owned(),
            options: vec!["yes".to_owned(), "no".to_owned()],
            default_option: default_option.map(str::to_owned),
            multi_select: false,
            high_risk: false,
        }
    }

    #[tokio::test]
    async fn request_approval_forwards_approve_and_reject() {
        let (tx, mut rx) = mpsc::channel(4);
        let approver = ChannelHitlApprover::new(tx);

        let responder = tokio::spawn(async move {
            let first = rx.recv().await.expect("first approval request");
            match first {
                HitlUiRequest::Approve { request, reply } => {
                    assert_eq!(request.tool_name, "bash_pty");
                    reply
                        .send(ApprovalResponse {
                            approved: true,
                            note: Some("approved by user".to_owned()),
                        })
                        .expect("send approve");
                }
                other => panic!("unexpected request: {other:?}"),
            }

            let second = rx.recv().await.expect("second approval request");
            match second {
                HitlUiRequest::Approve { request, reply } => {
                    assert_eq!(request.tool_name, "apply_patch");
                    reply
                        .send(ApprovalResponse {
                            approved: false,
                            note: Some("rejected by user".to_owned()),
                        })
                        .expect("send reject");
                }
                other => panic!("unexpected request: {other:?}"),
            }
        });

        let r1 = approver
            .request_approval(sample_approval_req("bash_pty"))
            .await
            .expect("approval result 1");
        assert!(r1.approved);
        assert_eq!(r1.note.as_deref(), Some("approved by user"));

        let r2 = approver
            .request_approval(sample_approval_req("apply_patch"))
            .await
            .expect("approval result 2");
        assert!(!r2.approved);
        assert_eq!(r2.note.as_deref(), Some("rejected by user"));

        responder.await.expect("responder finishes");
    }

    #[tokio::test]
    async fn request_approval_fails_closed_on_send_error() {
        let (tx, rx) = mpsc::channel(1);
        drop(rx);
        let approver = ChannelHitlApprover::new(tx);

        let resp = approver
            .request_approval(sample_approval_req("bash_pty"))
            .await
            .expect("ok fail-closed response");
        assert!(!resp.approved);
        assert!(
            resp.note
                .as_deref()
                .is_some_and(|n| n.contains("fail-closed"))
        );
    }

    #[tokio::test]
    async fn request_approval_fails_closed_on_recv_error() {
        let (tx, mut rx) = mpsc::channel(1);
        let approver = ChannelHitlApprover::new(tx);

        let responder = tokio::spawn(async move {
            let req = rx.recv().await.expect("receive request");
            drop(req);
        });

        let resp = approver
            .request_approval(sample_approval_req("bash_pty"))
            .await
            .expect("ok fail-closed response");
        assert!(!resp.approved);
        assert!(
            resp.note
                .as_deref()
                .is_some_and(|n| n.contains("fail-closed"))
        );
        responder.await.expect("responder finishes");
    }

    #[tokio::test]
    async fn ask_user_forwards_answer_and_fails_closed_ignoring_default_option() {
        let (tx, mut rx) = mpsc::channel(4);
        let approver = ChannelHitlApprover::new(tx);

        let responder = tokio::spawn(async move {
            match rx.recv().await.expect("first ask_user") {
                HitlUiRequest::AskUser { request, reply } => {
                    assert_eq!(request.question, "Proceed with migration?");
                    reply
                        .send(AskUserResponse {
                            answered: true,
                            answer: "yes".to_owned(),
                        })
                        .expect("send answer");
                }
                other => panic!("unexpected request: {other:?}"),
            }

            // Drop reply sender on second call to verify RecvError fail-closed
            let second = rx.recv().await.expect("second ask_user");
            drop(second);
        });

        let ok_resp = approver
            .ask_user(sample_ask_req(Some("yes")))
            .await
            .expect("ask_user result");
        assert!(ok_resp.answered);
        assert_eq!(ok_resp.answer, "yes");

        let recv_err_resp = approver
            .ask_user(sample_ask_req(Some("yes")))
            .await
            .expect("ask_user recv fail-closed");
        assert!(!recv_err_resp.answered);
        assert!(recv_err_resp.answer.contains("fail-closed"));

        responder.await.expect("responder finishes");

        // Now test SendError (receiver dropped) with default_option = Some("yes")
        let (tx2, rx2) = mpsc::channel(1);
        drop(rx2);
        let disconnected = ChannelHitlApprover::new(tx2);
        let send_err_resp = disconnected
            .ask_user(sample_ask_req(Some("yes")))
            .await
            .expect("ask_user send fail-closed");
        assert!(!send_err_resp.answered);
        assert!(send_err_resp.answer.contains("fail-closed"));
    }

    #[tokio::test]
    async fn safety_guard_plugin_integrates_with_channel_hitl_approver() {
        let (tx, mut rx) = mpsc::channel(4);
        let approver: Arc<dyn HitlApprover> = Arc::new(ChannelHitlApprover::new(tx));

        let mut require_approval_tools = BTreeSet::new();
        require_approval_tools.insert("bash_pty".to_owned());
        let cfg = SafetyGuardConfig {
            require_approval_tools,
            capture_process_env: false,
            pin_safety_constraints: false,
            ..SafetyGuardConfig::default()
        };
        let plugin = SafetyGuardPlugin::try_new(cfg, Some(approver)).expect("valid safety config");

        let log: Arc<dyn EventLog> = Arc::new(InMemoryEventLog::new());
        let session: Arc<dyn SessionState> = Arc::new(DefaultSessionState::new(
            SessionId::new(),
            Arc::clone(&log),
            Default::default(),
            Vec::new(),
        ));
        let pctx = PluginContext {
            session_id: session.session_id().clone(),
            agent_id: AgentId::from_string("worker"),
            executor_kind: ExecutorKind::Native,
            workspace_root: PathBuf::from("."),
            work_dir: PathBuf::from("."),
            session,
            event_log: log,
            blackboard: Arc::new(InMemoryBlackboardStore::new()),
            sandbox: None,
            sandbox_handle: None,
            metadata: BTreeMap::new(),
        };
        let tctx = ToolContext::new(
            pctx.session_id.clone(),
            pctx.agent_id.clone(),
            PathBuf::from("."),
        );

        let responder = tokio::spawn(async move {
            match rx.recv().await.expect("approve call 1") {
                HitlUiRequest::Approve { reply, .. } => {
                    let _ = reply.send(ApprovalResponse {
                        approved: true,
                        note: None,
                    });
                }
                other => panic!("unexpected request: {other:?}"),
            }
            match rx.recv().await.expect("reject call 2") {
                HitlUiRequest::Approve { reply, .. } => {
                    let _ = reply.send(ApprovalResponse {
                        approved: false,
                        note: Some("denied by operator".to_owned()),
                    });
                }
                other => panic!("unexpected request: {other:?}"),
            }
            // Drop rx on exit so call 3 hits SendError fail-closed.
        });

        let c1 = ToolCallSpec::new(
            ToolCallId::from_string("c1"),
            "bash_pty",
            json!({"command": "echo hi"}),
        );
        let res1 = plugin
            .wrap_tool_call(
                &pctx,
                &tctx,
                c1,
                ToolCallNext::new(|_| Box::pin(async { Ok(ToolOutput::ok("ran")) })),
            )
            .await;
        assert!(res1.is_ok(), "approved call should succeed: {res1:?}");

        let c2 = ToolCallSpec::new(
            ToolCallId::from_string("c2"),
            "bash_pty",
            json!({"command": "echo blocked"}),
        );
        let out2 = plugin
            .wrap_tool_call(
                &pctx,
                &tctx,
                c2,
                ToolCallNext::new(|_| Box::pin(async { Ok(ToolOutput::ok("should not run")) })),
            )
            .await
            .expect("rejected call must return soft ToolOutput::err");
        assert!(
            out2.is_error && out2.metadata.get("policy_blocked") == Some(&json!(true)),
            "rejected call must return soft policy_blocked ToolOutput::err, got: {out2:?}"
        );
        assert!(!out2.content.contains("should not run"));

        responder.await.expect("responder finished");

        let c3 = ToolCallSpec::new(
            ToolCallId::from_string("c3"),
            "bash_pty",
            json!({"command": "echo disconnected"}),
        );
        let out3 = plugin
            .wrap_tool_call(
                &pctx,
                &tctx,
                c3,
                ToolCallNext::new(|_| Box::pin(async { Ok(ToolOutput::ok("should not run")) })),
            )
            .await
            .expect("disconnected UI must fail closed via soft ToolOutput::err");
        assert!(
            out3.is_error && out3.metadata.get("policy_blocked") == Some(&json!(true)),
            "disconnected UI must return soft policy_blocked ToolOutput::err, got: {out3:?}"
        );
        assert!(!out3.content.contains("should not run"));
    }
}
