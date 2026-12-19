//! Unified workspace bridge trait and multiplexed RPC/stream protocol for Mobile & Browser
//! Remote Companion clients (shared identically across direct LAN/Tailscale WS and E2EE Relay).

use serde::{Deserialize, Serialize};
use tokio::sync::broadcast;

use crate::error::{DaemonError, DaemonResult};
use crate::protocol::OutboundRedactor;

fn default_minimal_scenario() -> String {
    "minimal".to_owned()
}

fn default_search_limit() -> usize {
    40
}

/// Project summary exposed to remote mobile/browser clients for thread creation and grouping.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteProjectSummary {
    pub id: String,
    pub name: String,
    pub root_path: String,
    pub default_branch: String,
    #[serde(default)]
    pub is_remote: bool,
}

/// Summary of one Desktop or hosted workspace thread exposed in the remote session list.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteThreadSummary {
    pub id: String,
    pub project_id: String,
    pub project_name: String,
    pub title: String,
    pub status: String,
    pub model_id: String,
    pub agent_backend: String,
    pub work_mode: String,
    pub updated_at: String,
    pub last_activity_ms: i64,
    pub pending_approval_count: usize,
    pub diff_added: usize,
    pub diff_removed: usize,
    pub is_streaming: bool,
    pub revision: u64,
    #[serde(default = "default_minimal_scenario")]
    pub scenario: String,
}

/// One tool step inside an assistant turn projected for mobile/browser rendering.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteWorkLogEntry {
    pub id: String,
    pub kind: String,
    pub title: String,
    pub target: String,
    pub status: String,
    pub duration_ms: u64,
    pub summary: String,
    pub detail_output: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diff_stats: Option<(usize, usize)>,
}

/// Option inside an interactive AskUser card.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteQuestionOption {
    pub id: String,
    pub label: String,
    pub description: String,
}

/// Structured timeline item projected from Desktop threads for rich mobile/web rendering.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RemoteTimelineItem {
    UserMessage {
        id: String,
        text: String,
        timestamp: String,
    },
    AssistantTurn {
        id: String,
        model_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        agent_backend: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        thinking_text: Option<String>,
        #[serde(default)]
        thinking_duration_ms: u64,
        #[serde(default)]
        thinking_active: bool,
        #[serde(default)]
        work_log: Vec<RemoteWorkLogEntry>,
        markdown: String,
        is_streaming: bool,
        duration_ms: u64,
        tokens_in: u64,
        tokens_out: u64,
    },
    ApprovalCard {
        id: String,
        high_risk: bool,
        tool_name: String,
        target: String,
        preview: String,
        reason: String,
        supports_session: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        resolution: Option<String>,
    },
    AskUserCard {
        id: String,
        question: String,
        options: Vec<RemoteQuestionOption>,
        multi_select: bool,
        selected_ids: Vec<String>,
        custom_note: String,
        submitted: bool,
    },
    ProposedPlanCard {
        id: String,
        title: String,
        markdown: String,
        status: String,
    },
    ContextCompaction {
        id: String,
        summary: String,
        before_messages: usize,
        after_messages: usize,
        timestamp: String,
    },
    ErrorBanner {
        id: String,
        title: String,
        detail: String,
        dismissed: bool,
    },
}

/// Single diff line inside a unified diff hunk.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteDiffLine {
    pub kind: String,
    pub old_line: Option<usize>,
    pub new_line: Option<usize>,
    pub content: String,
}

/// Single diff hunk inside a changed file.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteDiffHunk {
    pub header: String,
    pub lines: Vec<RemoteDiffLine>,
}

/// Changed file diff projected for mobile/browser code review.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteDiffFile {
    pub id: String,
    pub path: String,
    pub status: String,
    pub added: usize,
    pub removed: usize,
    pub hunks: Vec<RemoteDiffHunk>,
}

/// Full point-in-time snapshot of a Desktop thread (timeline + diff counts + revision).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RemoteThreadSnapshot {
    pub thread: RemoteThreadSummary,
    pub timeline: Vec<RemoteTimelineItem>,
    pub diffs: Vec<RemoteDiffFile>,
}

/// Parameters for creating a new Desktop thread remotely.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteCreateThreadRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub initial_prompt: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scenario: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub work_mode: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_backend: Option<String>,
    #[serde(default)]
    pub use_git_worktree: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workdir_override: Option<String>,
}

/// Filter kind for `SearchWorkspaceEntries`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RemoteSearchKind {
    File,
    Skill,
    #[default]
    All,
}

/// Entry kind returned by `SearchWorkspaceEntries`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RemoteWorkspaceEntryKind {
    File,
    Skill,
}

/// Workspace file or skill entry returned by `SearchWorkspaceEntries`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteWorkspaceEntry {
    pub kind: RemoteWorkspaceEntryKind,
    /// Relative path for files (`crates/daemon/src/lib.rs`) or skill name (`smart-contract-audit`).
    pub name: String,
    /// Human-readable description (skill frontmatter description or relative directory).
    #[serde(default)]
    pub description: String,
    /// Source tag (`"workspace"`, `".qioqio"`, `"user"`, or file extension).
    #[serde(default)]
    pub source: String,
}

/// Directory entry returned by `BrowseHostDir`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteBrowseDirEntry {
    pub name: String,
    pub path: String,
    pub is_dir: bool,
    #[serde(default)]
    pub is_git_repo: bool,
}

/// Sandboxed host directory listing returned by `RemoteWorkspaceBridge::browse_host_dir`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostDirListing {
    pub current_path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_path: Option<String>,
    pub entries: Vec<RemoteBrowseDirEntry>,
}

/// Selectable model entry exposed by `GetHostCatalog`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteModelOption {
    pub id: String,
    pub label: String,
    #[serde(default)]
    pub provider: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_backend: Option<String>,
}

/// Selectable agent backend entry exposed by `GetHostCatalog`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteAgentOption {
    /// Canonical id slug (`"native"`, `"claude_code"`, `"codex"`, `"antigravity"`, `"zcode"`, `"pi_agent"`).
    /// Clients MUST send this `id` in `CreateThread.agent_backend` and `SetThreadConfig.agent_backend`.
    pub id: String,
    /// Display name (`"QioQio"`, `"Claude Code"`, `"Codex"`, `"Antigravity"`, `"ZCode"`, `"Pi"`).
    pub label: String,
    pub available: bool,
}

/// Selectable scenario profile entry exposed by `GetHostCatalog`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteScenarioOption {
    pub id: String,
    pub label: String,
    #[serde(default)]
    pub description: String,
}

/// Host capability catalog returned by `GetHostCatalog`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteHostCatalog {
    pub models: Vec<RemoteModelOption>,
    pub agents: Vec<RemoteAgentOption>,
    pub scenarios: Vec<RemoteScenarioOption>,
    /// Canonical work modes: `["act", "plan", "auto"]`.
    pub work_modes: Vec<String>,
    #[serde(default = "default_minimal_scenario")]
    pub default_scenario: String,
}

/// Canonical default host catalog aligned with repository `CANONICAL_SCENARIOS`.
#[must_use]
pub fn default_host_catalog() -> RemoteHostCatalog {
    RemoteHostCatalog {
        models: Vec::new(),
        agents: vec![
            RemoteAgentOption {
                id: "native".to_owned(),
                label: "QioQio".to_owned(),
                available: true,
            },
            RemoteAgentOption {
                id: "claude_code".to_owned(),
                label: "Claude Code".to_owned(),
                available: false,
            },
            RemoteAgentOption {
                id: "codex".to_owned(),
                label: "Codex".to_owned(),
                available: false,
            },
            RemoteAgentOption {
                id: "antigravity".to_owned(),
                label: "Antigravity".to_owned(),
                available: false,
            },
            RemoteAgentOption {
                id: "zcode".to_owned(),
                label: "ZCode".to_owned(),
                available: false,
            },
            RemoteAgentOption {
                id: "pi_agent".to_owned(),
                label: "Pi".to_owned(),
                available: false,
            },
        ],
        scenarios: vec![
            RemoteScenarioOption {
                id: "minimal".to_owned(),
                label: "Minimal".to_owned(),
                description: "Clean, lightweight general assistant".to_owned(),
            },
            RemoteScenarioOption {
                id: "software-dev".to_owned(),
                label: "Software Dev".to_owned(),
                description: "Engineering, debugging, and verification".to_owned(),
            },
            RemoteScenarioOption {
                id: "code-audit".to_owned(),
                label: "Code Audit".to_owned(),
                description: "Read-only security and architecture review".to_owned(),
            },
            RemoteScenarioOption {
                id: "cyber".to_owned(),
                label: "Cyber".to_owned(),
                description: "Security assessment and CTF analysis".to_owned(),
            },
            RemoteScenarioOption {
                id: "general-collab-proposal".to_owned(),
                label: "Proposal & Collab".to_owned(),
                description: "Structured planning and collaborative proposals".to_owned(),
            },
            RemoteScenarioOption {
                id: "infinity".to_owned(),
                label: "Infinity".to_owned(),
                description: "Long-horizon autonomous execution".to_owned(),
            },
            RemoteScenarioOption {
                id: "research-fast".to_owned(),
                label: "Research Fast".to_owned(),
                description: "Rapid synthesis and source lookup".to_owned(),
            },
            RemoteScenarioOption {
                id: "deep-research".to_owned(),
                label: "Deep Research".to_owned(),
                description: "Thorough multi-source investigation".to_owned(),
            },
        ],
        work_modes: vec!["act".to_owned(), "plan".to_owned(), "auto".to_owned()],
        default_scenario: default_minimal_scenario(),
    }
}

/// Decision sent by a remote client on an ApprovalCard.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RemoteApprovalDecision {
    AllowOnce,
    AllowSession,
    Deny,
}

/// Real-time notification emitted by the host bridge when Desktop threads change.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum RemoteBridgeEvent {
    ThreadsListChanged,
    ThreadUpdated {
        thread_id: String,
        revision: u64,
        #[serde(default)]
        has_pending_approval: bool,
    },
}

/// Host-side bridge implemented by `qioqio-desktop` to expose live local threads to RemoteHub
/// without breaking Desktop's authoritative single-owner persistence model.
#[async_trait::async_trait]
pub trait RemoteWorkspaceBridge: Send + Sync + 'static {
    async fn list_projects(&self) -> Vec<RemoteProjectSummary>;
    async fn list_threads(&self) -> Vec<RemoteThreadSummary>;
    async fn get_thread_snapshot(&self, thread_id: &str) -> Option<RemoteThreadSnapshot>;
    async fn create_thread(
        &self,
        req: RemoteCreateThreadRequest,
    ) -> DaemonResult<RemoteThreadSummary>;
    async fn send_prompt(&self, thread_id: &str, prompt: String) -> DaemonResult<()>;
    async fn resolve_approval(
        &self,
        thread_id: &str,
        card_id: &str,
        decision: RemoteApprovalDecision,
    ) -> DaemonResult<()>;
    async fn answer_question(
        &self,
        thread_id: &str,
        card_id: &str,
        selected_ids: Vec<String>,
        custom_note: String,
    ) -> DaemonResult<()>;
    async fn cancel_turn(&self, thread_id: &str) -> DaemonResult<()>;
    async fn compact_thread(&self, thread_id: &str) -> DaemonResult<()>;
    async fn list_workspaces(&self) -> (Vec<RemoteProjectSummary>, Vec<String>) {
        (self.list_projects().await, Vec::new())
    }
    async fn browse_host_dir(&self, _path: Option<String>) -> DaemonResult<HostDirListing> {
        Err(DaemonError::Backend("unsupported by bridge".to_owned()))
    }
    async fn search_workspace_entries(
        &self,
        _thread_id: &str,
        _query: &str,
        _kind: RemoteSearchKind,
        _limit: usize,
    ) -> DaemonResult<Vec<RemoteWorkspaceEntry>> {
        Err(DaemonError::Backend("unsupported by bridge".to_owned()))
    }
    async fn get_host_catalog(&self) -> RemoteHostCatalog {
        default_host_catalog()
    }
    async fn set_thread_config(
        &self,
        _thread_id: &str,
        _scenario: Option<String>,
        _work_mode: Option<String>,
        _model_id: Option<String>,
        _agent_backend: Option<String>,
    ) -> DaemonResult<RemoteThreadSummary> {
        Err(DaemonError::Backend("unsupported by bridge".to_owned()))
    }
    async fn resolve_plan(
        &self,
        _thread_id: &str,
        _card_id: &str,
        _approve: bool,
    ) -> DaemonResult<()> {
        Err(DaemonError::Backend("unsupported by bridge".to_owned()))
    }
    async fn rewind_thread(
        &self,
        _thread_id: &str,
        _target_message_id: &str,
        _revert_files: bool,
    ) -> DaemonResult<()> {
        Err(DaemonError::Backend("unsupported by bridge".to_owned()))
    }
    fn subscribe_events(&self) -> broadcast::Receiver<RemoteBridgeEvent>;
}

/// Multiplexed client-to-host message carried either inside E2EE Relay envelopes or direct WS v2.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum RemoteMuxClientMsg {
    /// Authenticate an already-paired device over E2EE Relay (proves knowledge of `device_token`).
    AuthVerify {
        device_token: String,
    },
    /// Claim a QR pairing challenge over E2EE Relay (runs inside the bootstrap-PSK E2EE channel).
    PairClaim {
        pair_id: String,
        #[serde(default)]
        device_name: String,
        #[serde(default)]
        requested_role: super::pairing::DeviceRole,
    },
    /// Poll a claimed pairing challenge over E2EE Relay until approved/rejected/expired.
    PairPoll {
        pair_id: String,
        poll_secret: String,
    },
    ListProjects {
        #[serde(default)]
        req_id: String,
    },
    ListWorkspaces {
        #[serde(default)]
        req_id: String,
    },
    BrowseHostDir {
        #[serde(default)]
        req_id: String,
        #[serde(default)]
        path: Option<String>,
    },
    SearchWorkspaceEntries {
        #[serde(default)]
        req_id: String,
        thread_id: String,
        #[serde(default)]
        query: String,
        #[serde(default)]
        kind: RemoteSearchKind,
        #[serde(default = "default_search_limit")]
        limit: usize,
    },
    GetHostCatalog {
        #[serde(default)]
        req_id: String,
    },
    ListThreads {
        #[serde(default)]
        req_id: String,
    },
    SubscribeThread {
        #[serde(default)]
        req_id: String,
        thread_id: String,
        #[serde(default)]
        last_revision: u64,
    },
    UnsubscribeThread,
    CreateThread {
        #[serde(default)]
        req_id: String,
        #[serde(default)]
        project_id: Option<String>,
        #[serde(default)]
        title: Option<String>,
        #[serde(default)]
        initial_prompt: Option<String>,
        #[serde(default)]
        scenario: Option<String>,
        #[serde(default)]
        work_mode: Option<String>,
        #[serde(default)]
        model_id: Option<String>,
        #[serde(default)]
        agent_backend: Option<String>,
        #[serde(default)]
        use_git_worktree: bool,
        #[serde(default)]
        workdir_override: Option<String>,
    },
    SetThreadConfig {
        #[serde(default)]
        req_id: String,
        thread_id: String,
        #[serde(default)]
        scenario: Option<String>,
        #[serde(default)]
        work_mode: Option<String>,
        #[serde(default)]
        model_id: Option<String>,
        #[serde(default)]
        agent_backend: Option<String>,
    },
    SendPrompt {
        #[serde(default)]
        req_id: String,
        thread_id: String,
        prompt: String,
    },
    ResolveApproval {
        #[serde(default)]
        req_id: String,
        thread_id: String,
        card_id: String,
        decision: RemoteApprovalDecision,
    },
    AnswerQuestion {
        #[serde(default)]
        req_id: String,
        thread_id: String,
        card_id: String,
        #[serde(default)]
        selected_ids: Vec<String>,
        #[serde(default)]
        custom_note: String,
    },
    ResolvePlan {
        #[serde(default)]
        req_id: String,
        thread_id: String,
        card_id: String,
        approve: bool,
    },
    RewindThread {
        #[serde(default)]
        req_id: String,
        thread_id: String,
        target_message_id: String,
        #[serde(default)]
        revert_files: bool,
    },
    CancelTurn {
        #[serde(default)]
        req_id: String,
        thread_id: String,
    },
    CompactThread {
        #[serde(default)]
        req_id: String,
        thread_id: String,
    },
    Ping {
        ts_ms: u64,
    },
}

/// Multiplexed host-to-client message (always scrubbed by `OutboundRedactor` before leaving host).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum RemoteMuxServerMsg {
    AuthOk {
        device_id: String,
        role: super::pairing::DeviceRole,
        host_name: String,
    },
    PairClaimed {
        pair_id: String,
        poll_secret: String,
        confirm_code: String,
    },
    PairPollResult {
        outcome: super::pairing::PairPollOutcome,
    },
    Projects {
        #[serde(default)]
        req_id: String,
        projects: Vec<RemoteProjectSummary>,
    },
    Workspaces {
        #[serde(default)]
        req_id: String,
        recent_projects: Vec<RemoteProjectSummary>,
        allowed_roots: Vec<String>,
    },
    HostDirListing {
        #[serde(default)]
        req_id: String,
        current_path: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        parent_path: Option<String>,
        entries: Vec<RemoteBrowseDirEntry>,
    },
    WorkspaceEntries {
        #[serde(default)]
        req_id: String,
        thread_id: String,
        entries: Vec<RemoteWorkspaceEntry>,
    },
    HostCatalog {
        #[serde(default)]
        req_id: String,
        catalog: RemoteHostCatalog,
    },
    Threads {
        #[serde(default)]
        req_id: String,
        threads: Vec<RemoteThreadSummary>,
    },
    ThreadSnapshot {
        #[serde(default)]
        req_id: String,
        snapshot: RemoteThreadSnapshot,
    },
    ThreadCreated {
        #[serde(default)]
        req_id: String,
        thread: RemoteThreadSummary,
    },
    Ack {
        #[serde(default)]
        req_id: String,
        ok: bool,
    },
    Notice {
        kind: String,
        message: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        thread_id: Option<String>,
    },
    Error {
        #[serde(default)]
        req_id: String,
        code: String,
        message: String,
    },
    Pong {
        ts_ms: u64,
    },
}

/// Serializes a [`RemoteMuxServerMsg`] with mandatory [`OutboundRedactor`] scrubbing.
pub fn encode_redacted_mux_msg(
    msg: &RemoteMuxServerMsg,
    redactor: &dyn OutboundRedactor,
) -> DaemonResult<String> {
    let mut val = serde_json::to_value(msg)?;
    // Preserve one-time `device_token` inside `PairPollResult::Approved` (it is only minted once
    // inside the authenticated E2EE channel) while redacting all workspace/thread content.
    if !matches!(
        msg,
        RemoteMuxServerMsg::PairPollResult { .. } | RemoteMuxServerMsg::PairClaimed { .. }
    ) {
        redactor.redact_value(&mut val);
    }
    Ok(serde_json::to_string(&val)?)
}
