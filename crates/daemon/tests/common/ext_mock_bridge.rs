//! Shared mock bridge & HTTP/WS frame helpers for `remote_hub_extensions` integration tests.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use futures::{SinkExt, StreamExt};
use qioqio_daemon::fs_browse::{browse_host_dir, search_workspace_entries};
use qioqio_daemon::fs_thread::{list_thread_files_sandboxed, read_thread_file_sandboxed};
use qioqio_daemon::{
    DaemonError, DaemonResult, HostDirListing, RemoteAgentOption, RemoteApprovalDecision,
    RemoteBridgeEvent, RemoteCreateThreadRequest, RemoteGitAction, RemoteHostCatalog,
    RemoteModelOption, RemoteMuxClientMsg, RemoteMuxServerMsg, RemotePendingApprovalSummary,
    RemoteProjectSummary, RemoteQueueAction, RemoteSearchKind, RemoteThreadFileContent,
    RemoteThreadFileEntry, RemoteThreadGitStatus, RemoteThreadMetaUpdate, RemoteThreadSnapshot,
    RemoteThreadSummary, RemoteTimelineItem, RemoteWorkspaceBridge, RemoteWorkspaceEntry,
    RemoteWorkspaceEntryKind, default_host_catalog,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::broadcast;
use tokio_tungstenite::tungstenite::protocol::Message;

pub(crate) async fn http_raw(
    addr: SocketAddr,
    method: &str,
    path: &str,
    extra_headers: &[(&str, &str)],
    body: &str,
) -> (u16, String, Vec<u8>) {
    let mut sock = TcpStream::connect(addr).await.expect("tcp connect");
    let mut req = format!("{method} {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n");
    for (k, v) in extra_headers {
        req.push_str(&format!("{k}: {v}\r\n"));
    }
    if !body.is_empty() {
        req.push_str(&format!("Content-Length: {}\r\n", body.len()));
    }
    req.push_str("\r\n");
    req.push_str(body);
    sock.write_all(req.as_bytes()).await.unwrap();
    sock.flush().await.unwrap();

    let mut raw = Vec::new();
    sock.read_to_end(&mut raw).await.unwrap();
    let split_pos = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .expect("HTTP header separator");
    let head = String::from_utf8_lossy(&raw[..split_pos]).into_owned();
    let body_bytes = raw[split_pos + 4..].to_vec();
    let status = head
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|s| s.parse::<u16>().ok())
        .unwrap_or(0);
    (status, head, body_bytes)
}

pub(crate) struct ExtMockBridge {
    pub(crate) allowed_roots: Vec<PathBuf>,
    pub(crate) workspace_root: PathBuf,
    pub(crate) threads: Mutex<Vec<RemoteThreadSnapshot>>,
    pub(crate) plan_resolutions: Mutex<Vec<(String, String, bool)>>,
    pub(crate) rewinds: Mutex<Vec<(String, String, bool)>>,
    pub(crate) queue_actions: Mutex<Vec<(String, RemoteQueueAction, Option<String>)>>,
    pub(crate) dismissed_banners: Mutex<Vec<(String, String)>>,
    pub(crate) closed_terminals: Mutex<Vec<String>>,
    pub(crate) events_tx: broadcast::Sender<RemoteBridgeEvent>,
}

impl ExtMockBridge {
    pub(crate) fn new(allowed_roots: Vec<PathBuf>, workspace_root: PathBuf) -> Arc<Self> {
        let (events_tx, _) = broadcast::channel(32);
        let snap = RemoteThreadSnapshot {
            thread: RemoteThreadSummary {
                id: "thread-1".to_owned(),
                project_id: "proj-1".to_owned(),
                project_name: "demo".to_owned(),
                title: "Initial".to_owned(),
                status: "idle".to_owned(),
                model_id: "claude-sonnet-4-5".to_owned(),
                agent_backend: "QioQio".to_owned(),
                work_mode: "act".to_owned(),
                updated_at: "12:00".to_owned(),
                last_activity_ms: 1_700_000_000_000,
                pending_approval_count: 0,
                diff_added: 0,
                diff_removed: 0,
                is_streaming: false,
                revision: 7,
                scenario: "minimal".to_owned(),
                reasoning_effort: "high".to_owned(),
                ..RemoteThreadSummary::default()
            },
            timeline: vec![
                RemoteTimelineItem::UserMessage {
                    id: "msg-1".to_owned(),
                    text: "hello".to_owned(),
                    chips: Vec::new(),
                    timestamp: "12:00".to_owned(),
                },
                RemoteTimelineItem::ProposedPlanCard {
                    id: "plan-1".to_owned(),
                    title: "Refactor".to_owned(),
                    markdown: "Step 1".to_owned(),
                    steps: Vec::new(),
                    status: "pending".to_owned(),
                },
            ],
            diffs: Vec::new(),
            queued_messages: Vec::new(),
            next_suggestion: None,
            room_members: Vec::new(),
        };
        Arc::new(Self {
            allowed_roots,
            workspace_root,
            threads: Mutex::new(vec![snap]),
            plan_resolutions: Mutex::new(Vec::new()),
            rewinds: Mutex::new(Vec::new()),
            queue_actions: Mutex::new(Vec::new()),
            dismissed_banners: Mutex::new(Vec::new()),
            closed_terminals: Mutex::new(Vec::new()),
            events_tx,
        })
    }
}

#[qioqio_daemon::async_trait]
impl RemoteWorkspaceBridge for ExtMockBridge {
    async fn list_projects(&self) -> Vec<RemoteProjectSummary> {
        vec![RemoteProjectSummary {
            id: "proj-1".to_owned(),
            name: "demo".to_owned(),
            root_path: self.workspace_root.to_string_lossy().into_owned(),
            default_branch: "main".to_owned(),
            is_remote: false,
        }]
    }

    async fn list_threads(&self) -> Vec<RemoteThreadSummary> {
        self.threads
            .lock()
            .unwrap()
            .iter()
            .map(|s| s.thread.clone())
            .collect()
    }

    async fn get_thread_snapshot(&self, thread_id: &str) -> Option<RemoteThreadSnapshot> {
        self.threads
            .lock()
            .unwrap()
            .iter()
            .find(|s| s.thread.id == thread_id)
            .cloned()
    }

    async fn create_thread(
        &self,
        req: RemoteCreateThreadRequest,
    ) -> DaemonResult<RemoteThreadSummary> {
        let summary = RemoteThreadSummary {
            id: "thread-created".to_owned(),
            project_id: req.project_id.unwrap_or_else(|| "proj-1".to_owned()),
            project_name: "demo".to_owned(),
            title: req.title.unwrap_or_else(|| "New thread".to_owned()),
            status: "idle".to_owned(),
            model_id: req.model_id.unwrap_or_else(|| "claude-sonnet-4-5".to_owned()),
            agent_backend: req.agent_backend.unwrap_or_else(|| "native".to_owned()),
            work_mode: req.work_mode.unwrap_or_else(|| "act".to_owned()),
            updated_at: "12:05".to_owned(),
            last_activity_ms: 1_700_000_000_100,
            pending_approval_count: 0,
            diff_added: 0,
            diff_removed: 0,
            is_streaming: false,
            revision: 1,
            scenario: req.scenario.unwrap_or_else(|| "minimal".to_owned()),
            ..RemoteThreadSummary::default()
        };
        self.threads.lock().unwrap().push(RemoteThreadSnapshot {
            thread: summary.clone(),
            timeline: Vec::new(),
            diffs: Vec::new(),
            queued_messages: Vec::new(),
            next_suggestion: None,
            room_members: Vec::new(),
        });
        Ok(summary)
    }

    async fn send_prompt(&self, _thread_id: &str, _prompt: String) -> DaemonResult<()> {
        Ok(())
    }

    async fn resolve_approval(
        &self,
        _thread_id: &str,
        _card_id: &str,
        _decision: RemoteApprovalDecision,
    ) -> DaemonResult<()> {
        Ok(())
    }

    async fn answer_question(
        &self,
        _thread_id: &str,
        _card_id: &str,
        _selected_ids: Vec<String>,
        _custom_note: String,
    ) -> DaemonResult<()> {
        Ok(())
    }

    async fn cancel_turn(&self, _thread_id: &str) -> DaemonResult<()> {
        Ok(())
    }

    async fn compact_thread(&self, _thread_id: &str) -> DaemonResult<()> {
        Ok(())
    }

    async fn list_workspaces(&self) -> (Vec<RemoteProjectSummary>, Vec<String>) {
        let projects = self.list_projects().await;
        let roots = self
            .allowed_roots
            .iter()
            .map(|p| p.to_string_lossy().into_owned())
            .collect();
        (projects, roots)
    }

    async fn browse_host_dir(&self, path: Option<String>) -> DaemonResult<HostDirListing> {
        browse_host_dir(path.as_deref(), &self.allowed_roots)
    }

    async fn search_workspace_entries(
        &self,
        thread_id: &str,
        query: &str,
        kind: RemoteSearchKind,
        limit: usize,
    ) -> DaemonResult<Vec<RemoteWorkspaceEntry>> {
        if thread_id == "secret-leak-test" {
            return Ok(vec![RemoteWorkspaceEntry {
                kind: RemoteWorkspaceEntryKind::File,
                name: "notes.txt".to_owned(),
                description: "sk-proj-SecretTokenValue1234567890".to_owned(),
                source: "txt".to_owned(),
            }]);
        }
        search_workspace_entries(&self.workspace_root, query, kind, limit, None)
    }

    async fn get_host_catalog(&self) -> RemoteHostCatalog {
        let mut cat = default_host_catalog();
        cat.models.push(RemoteModelOption {
            id: "claude-sonnet-4-5".to_owned(),
            label: "Claude Sonnet 4.5".to_owned(),
            provider: "anthropic".to_owned(),
            agent_backend: Some("native".to_owned()),
        });
        cat.agents = vec![RemoteAgentOption {
            id: "native".to_owned(),
            label: "QioQio".to_owned(),
            available: true,
        }];
        cat
    }

    async fn set_thread_config(
        &self,
        thread_id: &str,
        scenario: Option<String>,
        work_mode: Option<String>,
        model_id: Option<String>,
        agent_backend: Option<String>,
        reasoning_effort: Option<String>,
    ) -> DaemonResult<RemoteThreadSummary> {
        let mut guard = self.threads.lock().unwrap();
        let snap = guard
            .iter_mut()
            .find(|s| s.thread.id == thread_id)
            .ok_or_else(|| DaemonError::InvalidTarget("thread not found".to_owned()))?;
        if let Some(sc) = scenario {
            snap.thread.scenario = sc;
        }
        if let Some(wm) = work_mode {
            snap.thread.work_mode = wm;
        }
        if let Some(m) = model_id {
            snap.thread.model_id = m;
        }
        if let Some(ab) = agent_backend {
            snap.thread.agent_backend = ab;
        }
        if let Some(re) = reasoning_effort {
            snap.thread.reasoning_effort = re;
        }
        snap.thread.revision += 1;
        Ok(snap.thread.clone())
    }

    async fn update_thread_meta(
        &self,
        thread_id: &str,
        update: RemoteThreadMetaUpdate,
    ) -> DaemonResult<RemoteThreadSummary> {
        let mut guard = self.threads.lock().unwrap();
        let snap = guard
            .iter_mut()
            .find(|s| s.thread.id == thread_id)
            .ok_or_else(|| DaemonError::InvalidTarget("thread not found".to_owned()))?;
        if let Some(title) = update.title {
            snap.thread.title = title;
        }
        if let Some(pinned) = update.pinned {
            snap.thread.pinned = pinned;
        }
        if let Some(archived) = update.archived {
            snap.thread.archived = archived;
        }
        snap.thread.revision += 1;
        Ok(snap.thread.clone())
    }

    async fn delete_thread(&self, thread_id: &str) -> DaemonResult<()> {
        let mut guard = self.threads.lock().unwrap();
        let before = guard.len();
        guard.retain(|s| s.thread.id != thread_id);
        if guard.len() == before {
            return Err(DaemonError::InvalidTarget("thread not found".to_owned()));
        }
        Ok(())
    }

    async fn manage_queue(
        &self,
        thread_id: &str,
        action: RemoteQueueAction,
        msg_id: Option<String>,
    ) -> DaemonResult<()> {
        self.queue_actions
            .lock()
            .unwrap()
            .push((thread_id.to_owned(), action, msg_id));
        Ok(())
    }

    async fn dismiss_error_banner(&self, thread_id: &str, banner_id: &str) -> DaemonResult<()> {
        self.dismissed_banners
            .lock()
            .unwrap()
            .push((thread_id.to_owned(), banner_id.to_owned()));
        Ok(())
    }

    async fn list_pending_approvals(&self) -> Vec<RemotePendingApprovalSummary> {
        vec![RemotePendingApprovalSummary {
            thread_id: "thread-1".to_owned(),
            thread_title: "Initial".to_owned(),
            card_id: "ap-global-1".to_owned(),
            high_risk: true,
            tool_name: "bash_pty".to_owned(),
            target: "echo sk-proj-SecretTokenValue1234567890".to_owned(),
            reason: "Command approval".to_owned(),
            supports_session: false,
        }]
    }

    async fn list_thread_files(
        &self,
        _thread_id: &str,
        rel_dir: Option<String>,
    ) -> DaemonResult<(String, Vec<RemoteThreadFileEntry>)> {
        list_thread_files_sandboxed(&self.workspace_root, rel_dir.as_deref())
    }

    async fn read_thread_file(
        &self,
        _thread_id: &str,
        rel_path: &str,
    ) -> DaemonResult<RemoteThreadFileContent> {
        read_thread_file_sandboxed(&self.workspace_root, rel_path, None)
    }

    async fn git_thread_action(
        &self,
        _thread_id: &str,
        _action: RemoteGitAction,
        _path: Option<String>,
        _message: Option<String>,
        _branch: Option<String>,
        _stage_all_if_none: bool,
    ) -> DaemonResult<RemoteThreadGitStatus> {
        Ok(RemoteThreadGitStatus {
            is_git_repo: true,
            branch: "main".to_owned(),
            ..RemoteThreadGitStatus::default()
        })
    }

    async fn terminal_open(
        &self,
        _thread_id: &str,
        _cols: u16,
        _rows: u16,
    ) -> DaemonResult<(String, String, String)> {
        let tid = "pty-mock-1".to_owned();
        let _ = self.events_tx.send(RemoteBridgeEvent::TerminalOutput {
            terminal_id: tid.clone(),
            data: "hello sk-proj-SecretTokenValue1234567890\r\n".to_owned(),
        });
        Ok((
            tid,
            self.workspace_root.display().to_string(),
            "bash".to_owned(),
        ))
    }

    async fn terminal_input(&self, _terminal_id: &str, _data: &str) -> DaemonResult<()> {
        Ok(())
    }

    async fn terminal_resize(
        &self,
        _terminal_id: &str,
        _cols: u16,
        _rows: u16,
    ) -> DaemonResult<()> {
        Ok(())
    }

    async fn terminal_close(&self, terminal_id: &str) -> DaemonResult<()> {
        self.closed_terminals
            .lock()
            .unwrap()
            .push(terminal_id.to_owned());
        Ok(())
    }

    async fn resolve_plan(
        &self,
        thread_id: &str,
        card_id: &str,
        approve: bool,
    ) -> DaemonResult<()> {
        self.plan_resolutions
            .lock()
            .unwrap()
            .push((thread_id.to_owned(), card_id.to_owned(), approve));
        Ok(())
    }

    async fn rewind_thread(
        &self,
        thread_id: &str,
        target_message_id: &str,
        revert_files: bool,
    ) -> DaemonResult<()> {
        self.rewinds.lock().unwrap().push((
            thread_id.to_owned(),
            target_message_id.to_owned(),
            revert_files,
        ));
        Ok(())
    }

    fn subscribe_events(&self) -> broadcast::Receiver<RemoteBridgeEvent> {
        self.events_tx.subscribe()
    }
}

pub(crate) async fn send_ws_mux(
    ws: &mut qioqio_daemon::RelayWsClient,
    msg: &RemoteMuxClientMsg,
) -> RemoteMuxServerMsg {
    ws.send(Message::Text(serde_json::to_string(msg).unwrap().into()))
        .await
        .unwrap();
    loop {
        match ws.next().await.unwrap().unwrap() {
            Message::Text(t) => return serde_json::from_str(t.as_str()).unwrap(),
            Message::Ping(p) => {
                let _ = ws.send(Message::Pong(p)).await;
            }
            other => panic!("unexpected ws frame: {other:?}"),
        }
    }
}
