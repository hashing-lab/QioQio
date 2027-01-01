//! Unified workspace bridge trait and multiplexed RPC/stream protocol for Mobile & Browser
//! Remote Companion clients (shared identically across direct LAN/Tailscale WS and E2EE Relay).

use serde::{Deserialize, Serialize};
use tokio::sync::broadcast;

use crate::error::{DaemonError, DaemonResult};

pub use super::bridge_dock::{
    RemoteBlackboardEntry, RemoteGitAction, RemoteGitCommitSummary, RemoteMilestoneItem,
    RemoteSessionEventNode, RemoteTaskAction, RemoteTaskItem, RemoteThreadFileContent,
    RemoteThreadFileEntry, RemoteThreadGitStatus,
};
pub use super::bridge_ext::{
    RemoteContextChip, RemotePendingApprovalSummary, RemotePlanStep, RemoteQueueAction,
    RemoteQueuedMessage, RemoteThreadMetaUpdate,
};
pub use super::bridge_settings::{
    RemoteDeviceAdminAction, RemoteEnvCheckItem, RemoteModuleSummary, RemoteProviderSummary,
    RemoteScheduleAction, RemoteScheduleItem, RemoteScheduleRunItem, RemoteSettingsOverview,
    RemoteSkillSummary, RemoteUpsertScheduleRequest,
};
pub use super::mux_messages::{RemoteMuxClientMsg, RemoteMuxServerMsg, encode_redacted_mux_msg};

fn default_minimal_scenario() -> String {
    "minimal".to_owned()
}

fn default_reasoning_effort() -> String {
    "high".to_owned()
}

fn default_workspace_strategy() -> String {
    "local".to_owned()
}

#[allow(clippy::trivially_copy_pass_by_ref)]
fn is_zero_usize(value: &usize) -> bool {
    *value == 0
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
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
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
    #[serde(default)]
    pub pinned: bool,
    #[serde(default)]
    pub archived: bool,
    #[serde(default)]
    pub unread: bool,
    #[serde(default = "default_reasoning_effort")]
    pub reasoning_effort: String,
    #[serde(default = "default_workspace_strategy")]
    pub workspace_strategy: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree_branch: Option<String>,
    #[serde(default)]
    pub project_branch: String,
    #[serde(default)]
    pub context_used_tokens: u64,
    #[serde(default)]
    pub context_limit_tokens: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_input_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_context_tokens_est: Option<u64>,
    #[serde(default)]
    pub compaction_supported: bool,
    #[serde(default)]
    pub compaction_in_flight: bool,
    #[serde(default)]
    pub queued_count: usize,
    #[serde(default)]
    pub task_done: usize,
    #[serde(default)]
    pub task_total: usize,
    #[serde(default, skip_serializing_if = "is_zero_usize")]
    pub participant_count: usize,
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
        #[serde(default)]
        chips: Vec<RemoteContextChip>,
        timestamp: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        target_member_handles: Vec<String>,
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
        #[serde(default)]
        cached_tokens: u64,
        #[serde(default)]
        cost_usd: f64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        participant_handle: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        participant_member_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        participant_display_name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        participant_accent_slot: Option<u8>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        task_worktree_id: Option<String>,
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
        #[serde(default, skip_serializing_if = "Option::is_none")]
        participant_handle: Option<String>,
    },
    AskUserCard {
        id: String,
        question: String,
        options: Vec<RemoteQuestionOption>,
        multi_select: bool,
        selected_ids: Vec<String>,
        custom_note: String,
        submitted: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        participant_handle: Option<String>,
    },
    ProposedPlanCard {
        id: String,
        title: String,
        markdown: String,
        #[serde(default)]
        steps: Vec<RemotePlanStep>,
        status: String,
    },
    CheckpointMarker {
        id: String,
        turn_index: usize,
        git_ref: String,
        files_changed: usize,
        added: usize,
        removed: usize,
        #[serde(default)]
        summary: String,
    },
    SessionHandoff {
        id: String,
        from_backend: String,
        to_backend: String,
        source_title: String,
        #[serde(default)]
        message_count: usize,
        #[serde(default)]
        turn_count: usize,
        #[serde(default)]
        summary: String,
        #[serde(default)]
        status: String,
        #[serde(default)]
        timestamp: String,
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
    #[serde(default)]
    pub staged: bool,
    pub added: usize,
    pub removed: usize,
    pub hunks: Vec<RemoteDiffHunk>,
}

/// Per-member volatile Room runtime state projected for remote mobile/browser clients.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteRoomMemberRuntime {
    pub member_id: String,
    pub state: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_tool: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_turn_id: Option<String>,
}

/// Full point-in-time snapshot of a Desktop thread (timeline + diff counts + revision).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct RemoteThreadSnapshot {
    pub thread: RemoteThreadSummary,
    pub timeline: Vec<RemoteTimelineItem>,
    pub diffs: Vec<RemoteDiffFile>,
    #[serde(default)]
    pub queued_messages: Vec<RemoteQueuedMessage>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_suggestion: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub room_members: Vec<crate::local_session::RoomMemberSpec>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_target_member_id: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub task_worktrees: Vec<crate::local_session::RoomTaskWorktree>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub member_runtime: Vec<RemoteRoomMemberRuntime>,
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
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteHostCatalog {
    pub models: Vec<RemoteModelOption>,
    pub agents: Vec<RemoteAgentOption>,
    pub scenarios: Vec<RemoteScenarioOption>,
    /// Canonical work modes: `["act", "plan", "auto"]`.
    pub work_modes: Vec<String>,
    #[serde(default = "default_minimal_scenario")]
    pub default_scenario: String,
    #[serde(default)]
    pub reasoning_efforts: Vec<String>,
    #[serde(default)]
    pub desktop_theme: String,
    #[serde(default)]
    pub desktop_locale: String,
    #[serde(default)]
    pub desktop_font_size_ui: u32,
    #[serde(default)]
    pub desktop_density: String,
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
        reasoning_efforts: vec![
            "low".to_owned(),
            "medium".to_owned(),
            "high".to_owned(),
            "max".to_owned(),
        ],
        desktop_theme: "system".to_owned(),
        desktop_locale: "en-US".to_owned(),
        desktop_font_size_ui: 16,
        desktop_density: "comfortable".to_owned(),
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
    TerminalOutput {
        terminal_id: String,
        data: String,
    },
    TerminalExited {
        terminal_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        exit_code: Option<i32>,
        #[serde(default)]
        reason: String,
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
    async fn send_prompt_with_chips(
        &self,
        thread_id: &str,
        prompt: String,
        _chips: Vec<RemoteContextChip>,
    ) -> DaemonResult<()> {
        self.send_prompt(thread_id, prompt).await
    }
    async fn send_prompt_with_targets(
        &self,
        thread_id: &str,
        prompt: String,
        chips: Vec<RemoteContextChip>,
        _target_member_ids: Vec<String>,
    ) -> DaemonResult<()> {
        self.send_prompt_with_chips(thread_id, prompt, chips).await
    }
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
        _reasoning_effort: Option<String>,
    ) -> DaemonResult<RemoteThreadSummary> {
        Err(DaemonError::Backend("unsupported by bridge".to_owned()))
    }
    async fn update_thread_meta(
        &self,
        _thread_id: &str,
        _update: RemoteThreadMetaUpdate,
    ) -> DaemonResult<RemoteThreadSummary> {
        Err(DaemonError::Backend("unsupported by bridge".to_owned()))
    }
    async fn delete_thread(&self, _thread_id: &str) -> DaemonResult<()> {
        Err(DaemonError::Backend("unsupported by bridge".to_owned()))
    }
    async fn manage_queue(
        &self,
        _thread_id: &str,
        _action: RemoteQueueAction,
        _msg_id: Option<String>,
    ) -> DaemonResult<()> {
        Err(DaemonError::Backend("unsupported by bridge".to_owned()))
    }
    async fn dismiss_error_banner(&self, _thread_id: &str, _banner_id: &str) -> DaemonResult<()> {
        Err(DaemonError::Backend("unsupported by bridge".to_owned()))
    }
    async fn list_pending_approvals(&self) -> Vec<RemotePendingApprovalSummary> {
        Vec::new()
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
    async fn list_thread_files(
        &self,
        _thread_id: &str,
        _rel_dir: Option<String>,
    ) -> DaemonResult<(String, Vec<RemoteThreadFileEntry>)> {
        Err(DaemonError::Backend("unsupported by bridge".to_owned()))
    }
    async fn read_thread_file(
        &self,
        _thread_id: &str,
        _rel_path: &str,
    ) -> DaemonResult<RemoteThreadFileContent> {
        Err(DaemonError::Backend("unsupported by bridge".to_owned()))
    }
    async fn get_thread_git_status(&self, _thread_id: &str) -> DaemonResult<RemoteThreadGitStatus> {
        Err(DaemonError::Backend("unsupported by bridge".to_owned()))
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
        Err(DaemonError::Backend("unsupported by bridge".to_owned()))
    }
    async fn get_thread_blackboard(
        &self,
        _thread_id: &str,
    ) -> DaemonResult<Vec<RemoteBlackboardEntry>> {
        Ok(Vec::new())
    }
    async fn get_thread_tasks(
        &self,
        _thread_id: &str,
    ) -> DaemonResult<(Vec<RemoteTaskItem>, Vec<RemoteMilestoneItem>)> {
        Ok((Vec::new(), Vec::new()))
    }
    async fn mutate_thread_task(
        &self,
        _thread_id: &str,
        _action: RemoteTaskAction,
        _item_id: Option<String>,
        _title: Option<String>,
    ) -> DaemonResult<(Vec<RemoteTaskItem>, Vec<RemoteMilestoneItem>)> {
        Err(DaemonError::Backend("unsupported by bridge".to_owned()))
    }
    async fn get_thread_session_tree(
        &self,
        _thread_id: &str,
    ) -> DaemonResult<Vec<RemoteSessionEventNode>> {
        Ok(Vec::new())
    }
    async fn rewind_session_event(&self, _thread_id: &str, _event_id: &str) -> DaemonResult<()> {
        Err(DaemonError::Backend("unsupported by bridge".to_owned()))
    }
    async fn list_schedules(&self) -> (Vec<RemoteScheduleItem>, Vec<RemoteScheduleRunItem>) {
        (Vec::new(), Vec::new())
    }
    async fn upsert_schedule(
        &self,
        _schedule: RemoteUpsertScheduleRequest,
    ) -> DaemonResult<(Vec<RemoteScheduleItem>, Vec<RemoteScheduleRunItem>)> {
        Err(DaemonError::Backend("unsupported by bridge".to_owned()))
    }
    async fn schedule_action(
        &self,
        _schedule_id: &str,
        _action: RemoteScheduleAction,
    ) -> DaemonResult<(Vec<RemoteScheduleItem>, Vec<RemoteScheduleRunItem>)> {
        Err(DaemonError::Backend("unsupported by bridge".to_owned()))
    }
    async fn get_settings_overview(&self) -> RemoteSettingsOverview {
        RemoteSettingsOverview::default()
    }
    async fn toggle_module(
        &self,
        _module_id: &str,
        _scope: Option<String>,
        _project_id: Option<String>,
        _thread_id: Option<String>,
    ) -> DaemonResult<RemoteSettingsOverview> {
        Err(DaemonError::Backend("unsupported by bridge".to_owned()))
    }
    async fn terminal_open(
        &self,
        _thread_id: &str,
        _cols: u16,
        _rows: u16,
    ) -> DaemonResult<(String, String, String)> {
        Err(DaemonError::Backend("remote terminal unsupported by bridge".to_owned()))
    }
    async fn terminal_input(&self, _terminal_id: &str, _data: &str) -> DaemonResult<()> {
        Err(DaemonError::Backend("remote terminal unsupported by bridge".to_owned()))
    }
    async fn terminal_resize(
        &self,
        _terminal_id: &str,
        _cols: u16,
        _rows: u16,
    ) -> DaemonResult<()> {
        Err(DaemonError::Backend("remote terminal unsupported by bridge".to_owned()))
    }
    async fn terminal_close(&self, _terminal_id: &str) -> DaemonResult<()> {
        Ok(())
    }
    fn subscribe_events(&self) -> broadcast::Receiver<RemoteBridgeEvent>;
}
