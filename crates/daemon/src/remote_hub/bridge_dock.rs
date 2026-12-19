//! Wire DTOs for Wave 2 Right-Dock parity (thread workspace files, Git operations,
//! M04 blackboard entries, thread tasks & milestones, and `events.jsonl` session tree).

use serde::{Deserialize, Serialize};

/// File or subdirectory entry inside a thread's sandboxed working directory.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteThreadFileEntry {
    pub name: String,
    pub rel_path: String,
    pub is_dir: bool,
    #[serde(default)]
    pub size_bytes: u64,
}

/// UTF-8 text preview of a file inside a thread's sandboxed working directory.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteThreadFileContent {
    pub rel_path: String,
    pub content: String,
    #[serde(default)]
    pub truncated: bool,
    #[serde(default)]
    pub size_bytes: u64,
    #[serde(default)]
    pub language: String,
}

/// Compact recent Git commit entry.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteGitCommitSummary {
    pub hash: String,
    pub subject: String,
}

/// Live Git repository summary for a thread's working directory.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteThreadGitStatus {
    pub is_git_repo: bool,
    #[serde(default)]
    pub branch: String,
    #[serde(default)]
    pub branches: Vec<String>,
    #[serde(default)]
    pub staged_paths: Vec<String>,
    #[serde(default)]
    pub recent_commits: Vec<RemoteGitCommitSummary>,
    #[serde(default)]
    pub total_added: usize,
    #[serde(default)]
    pub total_removed: usize,
}

/// Git action dispatched from the Web Diff & Git dock.
/// `StageFile` / `UnstageFile` / `Refresh` require `Operator+`;
/// `Commit` / `CheckoutBranch` / `CreateBranch` strictly require `Admin`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RemoteGitAction {
    Refresh,
    StageFile,
    UnstageFile,
    Commit,
    CheckoutBranch,
    CreateBranch,
}

impl RemoteGitAction {
    #[must_use]
    pub const fn requires_admin(self) -> bool {
        matches!(self, Self::Commit | Self::CheckoutBranch | Self::CreateBranch)
    }
}

/// Compact summary of one M04 blackboard entry.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteBlackboardEntry {
    pub key: String,
    #[serde(default)]
    pub owner: String,
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub preview: String,
}

/// Thread-scoped task / todo step item.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteTaskItem {
    pub id: String,
    pub title: String,
    /// `"pending"` | `"in_progress"` | `"completed"`
    pub status: String,
    #[serde(default)]
    pub source: String,
    #[serde(default)]
    pub detail: String,
}

/// Thread-scoped milestone item.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteMilestoneItem {
    pub id: String,
    pub title: String,
    /// `"planned"` | `"active"` | `"reached"`
    pub status: String,
    #[serde(default)]
    pub source: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checkpoint_git_ref: Option<String>,
}

/// Mutation action on a thread's tasks or milestones.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RemoteTaskAction {
    AddTask,
    ToggleTask,
    PromoteTask,
    RemoveTask,
    ClearCompletedTasks,
    AddMilestone,
    CycleMilestone,
    RemoveMilestone,
}

/// Compact node from a thread's `events.jsonl` tree log.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteSessionEventNode {
    pub event_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_id: Option<String>,
    pub kind: String,
    #[serde(default)]
    pub preview: String,
    #[serde(default)]
    pub is_head: bool,
    #[serde(default)]
    pub depth: usize,
}
