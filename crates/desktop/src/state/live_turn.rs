//! Local native Desktop bridge to the interactive Harness session owner over NDJSON.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use qioqio_daemon::local_session::{
    LocalSessionAction, LocalSessionInput, LocalSessionOutput, LocalSessionStart, LocalWorkMode,
    RoomMemberSpec, RoomTaskIsolation,
};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;
use tokio::sync::mpsc;

use crate::domain::{
    LiveViewEntry, LiveViewHealth, LiveViewSource, MilestoneSource, MilestoneStatus, TaskSource,
    TaskStepStatus, ThreadMilestone, ThreadTaskItem, ToolKind, ToolStatus, WorkLogEntry,
};
use crate::infra::service::{AgentBackend, find_tool_binary};

/// Payload entry decoded from a `live_view_update` stream-json frame.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LiveViewEventItem {
    pub id: Option<String>,
    pub title: String,
    pub subtitle: String,
    pub url: String,
    pub source: LiveViewSource,
}

/// Live streaming event emitted by a real `qioqio-harness` subprocess turn.
#[derive(Clone, Debug)]
pub enum LiveTurnEvent {
    ThinkingDelta {
        thread_id: String,
        turn_id: String,
        delta: String,
    },
    MarkdownChunk {
        thread_id: String,
        turn_id: String,
        chunk: String,
    },
    ToolUpdate {
        thread_id: String,
        turn_id: String,
        entry: WorkLogEntry,
    },
    DelegationProgress {
        thread_id: String,
        turn_id: String,
        call_id: String,
        step: u64,
    },
    DelegationSettled {
        thread_id: String,
        turn_id: String,
        call_id: String,
        failed: bool,
    },
    LocalOutput {
        thread_id: String,
        turn_id: String,
        output: LocalSessionOutput,
    },
    SessionActionFinished {
        thread_id: String,
        turn_id: String,
        error: Option<String>,
    },
    TurnCancelled {
        thread_id: String,
        turn_id: String,
    },
    AcpCapabilities {
        thread_id: String,
        turn_id: String,
        executor_id: String,
        options: Vec<AcpDynamicConfigOption>,
    },
    ContextUsage {
        thread_id: String,
        turn_id: String,
        used_tokens: Option<u64>,
        limit_tokens: Option<u64>,
        input_tokens: u64,
        output_tokens: u64,
        cached_tokens: u64,
        is_provider_usage: bool,
        is_cumulative: Option<bool>,
        usage_by_category: Vec<(String, u64)>,
    },
    PlanUpdated {
        thread_id: String,
        turn_id: String,
        tasks: Vec<ThreadTaskItem>,
        milestones: Vec<ThreadMilestone>,
        replace_all: bool,
    },
    ScheduleUpdated {
        thread_id: String,
        turn_id: String,
        action: String,
    },
    LiveViewUpdated {
        thread_id: String,
        turn_id: String,
        action: String,
        entry: Option<LiveViewEventItem>,
        items: Vec<LiveViewEventItem>,
        open_hint: Option<bool>,
    },
    ScenarioUpdated {
        thread_id: String,
        turn_id: String,
        scenario_id: String,
    },
    TurnComplete {
        thread_id: String,
        turn_id: String,
        final_text: Option<String>,
        tokens_in: u64,
        tokens_out: u64,
        cached_tokens: u64,
    },
    TurnError {
        thread_id: String,
        turn_id: String,
        message: String,
    },
}

/// Handle allowing the UI Stop button and Room controls to interact with an in-flight
/// local `qioqio-harness` subprocess (single-agent turn, action, or persistent Room Host).
pub struct LiveTurnHandle {
    input: mpsc::UnboundedSender<LocalSessionInput>,
    pub turn_id: String,
    pub is_turn: bool,
    pub is_room: bool,
}

impl LiveTurnHandle {
    #[cfg(test)]
    pub(crate) fn for_test_turn(
        turn_id: impl Into<String>,
    ) -> (Self, mpsc::UnboundedReceiver<LocalSessionInput>) {
        let (input, rx) = mpsc::unbounded_channel();
        (
            Self {
                input,
                turn_id: turn_id.into(),
                is_turn: true,
                is_room: false,
            },
            rx,
        )
    }

    #[cfg(test)]
    pub(crate) fn for_test_room(
        turn_id: impl Into<String>,
    ) -> (Self, mpsc::UnboundedReceiver<LocalSessionInput>) {
        let (input, rx) = mpsc::unbounded_channel();
        (
            Self {
                input,
                turn_id: turn_id.into(),
                is_turn: false,
                is_room: true,
            },
            rx,
        )
    }

    pub(crate) fn send_child(&self, session_id: String, request_id: String, message: String) -> bool {
        self.is_turn && self.input.send(LocalSessionInput::MessageChild {
            session_id, request_id, message,
        }).is_ok()
    }

    pub(crate) fn inspect_background_job(&self, job_id: String, tail_lines: Option<usize>) -> bool {
        self.is_turn
            && self
                .input
                .send(LocalSessionInput::InspectBackgroundJob { job_id, tail_lines })
                .is_ok()
    }

    pub(crate) fn kill_background_job(&self, job_id: String) -> bool {
        self.is_turn
            && self
                .input
                .send(LocalSessionInput::KillBackgroundJob { job_id })
                .is_ok()
    }

    pub fn cancel(&self) {
        let cmd = if self.is_room {
            LocalSessionInput::RoomClose
        } else {
            LocalSessionInput::Cancel
        };
        let _ = self.input.send(cmd);
    }

    /// Sends a non-destructive mid-run steering prompt to the active leader turn without
    /// cancelling running tool waves or subagents.
    pub fn send_steer(&self, prompt: &str) -> bool {
        let trimmed = prompt.trim();
        !trimmed.is_empty()
            && self.is_turn
            && self
                .input
                .send(LocalSessionInput::Steer {
                    prompt: trimmed.to_owned(),
                })
                .is_ok()
    }

    pub fn set_work_mode(&self, work_mode: qioqio_daemon::local_session::LocalWorkMode) -> bool {
        self.input
            .send(LocalSessionInput::SetWorkMode { work_mode })
            .is_ok()
    }

    pub fn resolve(&self, request_id: &str, choice: Option<usize>) -> bool {
        self.resolve_with_answer(request_id, choice, None)
    }

    pub fn resolve_with_answer(
        &self,
        request_id: &str,
        choice: Option<usize>,
        answer: Option<String>,
    ) -> bool {
        self.input
            .send(LocalSessionInput::Resolve {
                request_id: request_id.to_owned(),
                choice,
                answer,
            })
            .is_ok()
    }

    pub fn send_room_message(
        &self,
        request_id: String,
        prompt: String,
        target_member_ids: Vec<String>,
        isolation: RoomTaskIsolation,
        task_label: Option<String>,
    ) -> bool {
        self.send_room_message_ex(
            request_id,
            prompt,
            target_member_ids,
            isolation,
            task_label,
            false,
        )
    }

    pub fn send_room_message_ex(
        &self,
        request_id: String,
        prompt: String,
        target_member_ids: Vec<String>,
        isolation: RoomTaskIsolation,
        task_label: Option<String>,
        private: bool,
    ) -> bool {
        self.is_room
            && self
                .input
                .send(LocalSessionInput::RoomSend {
                    request_id,
                    prompt,
                    target_member_ids,
                    isolation,
                    task_label,
                    private,
                })
                .is_ok()
    }

    pub fn steer_room_member(&self, member_id: &str, prompt: &str) -> bool {
        self.steer_room_member_ex(member_id, prompt, None, false)
    }

    pub fn steer_room_member_ex(
        &self,
        member_id: &str,
        prompt: &str,
        request_id: Option<String>,
        private: bool,
    ) -> bool {
        let trimmed = prompt.trim();
        !trimmed.is_empty()
            && self.is_room
            && self
                .input
                .send(LocalSessionInput::RoomSteer {
                    member_id: member_id.to_owned(),
                    prompt: trimmed.to_owned(),
                    request_id,
                    private,
                })
                .is_ok()
    }

    pub fn cancel_room_member(&self, member_id: &str) -> bool {
        self.is_room
            && self
                .input
                .send(LocalSessionInput::RoomCancelMember {
                    member_id: member_id.to_owned(),
                })
                .is_ok()
    }

    pub fn upsert_room_member(&self, member: RoomMemberSpec) -> bool {
        self.is_room
            && self
                .input
                .send(LocalSessionInput::RoomUpsertMember { member })
                .is_ok()
    }

    pub fn remove_room_member(&self, member_id: &str) -> bool {
        self.is_room
            && self
                .input
                .send(LocalSessionInput::RoomRemoveMember {
                    member_id: member_id.to_owned(),
                })
                .is_ok()
    }

    pub fn reset_room_member(&self, member_id: &str) -> bool {
        self.is_room
            && self
                .input
                .send(LocalSessionInput::RoomResetMember {
                    member_id: member_id.to_owned(),
                })
                .is_ok()
    }

    pub fn rewind_room(&self, request_id: String, target_seq: u64) -> bool {
        self.is_room
            && self
                .input
                .send(LocalSessionInput::RoomRewind {
                    request_id,
                    target_seq,
                })
                .is_ok()
    }

    pub fn set_room_default_target(&self, member_id: Option<String>) -> bool {
        self.is_room
            && self
                .input
                .send(LocalSessionInput::RoomSetDefaultTarget { member_id })
                .is_ok()
    }

    pub fn close_room(&self) -> bool {
        self.is_room && self.input.send(LocalSessionInput::RoomClose).is_ok()
    }
}

/// Parses a Node.js version directory/alias string like `"v24.22.2"` or `"24.22.2"` into `(major, minor, patch)`.
#[must_use]
pub fn parse_node_semver(raw: &str) -> Option<(u64, u64, u64)> {
    let trimmed = raw.trim().strip_prefix('v').unwrap_or(raw.trim());
    let mut parts = trimmed.split('.');
    let major = parts.next()?.parse::<u64>().ok()?;
    let minor = parts.next().unwrap_or("0").parse::<u64>().ok()?;
    let patch = parts
        .next()
        .unwrap_or("0")
        .split(['-', '+'])
        .next()?
        .parse::<u64>()
        .ok()?;
    Some((major, minor, patch))
}

/// Resolves the preferred nvm `bin` directory under `home/.nvm`:
/// 1. Honors `home/.nvm/alias/default` when it points to an installed `versions/node/<ver>/bin`.
/// 2. Falls back to the highest semver under `home/.nvm/versions/node/*/bin`.
#[must_use]
pub fn resolve_preferred_nvm_bin(home: &Path) -> Option<PathBuf> {
    let nvm_nodes = home.join(".nvm/versions/node");
    if let Ok(default_raw) = std::fs::read_to_string(home.join(".nvm/alias/default")) {
        let alias = default_raw.trim();
        if !alias.is_empty() {
            let normalized = if alias.starts_with('v') {
                alias.to_owned()
            } else if alias.chars().next().is_some_and(|c| c.is_ascii_digit()) {
                format!("v{alias}")
            } else {
                alias.to_owned()
            };
            for candidate_name in [alias, normalized.as_str()] {
                let candidate_bin = nvm_nodes.join(candidate_name).join("bin");
                if candidate_bin.is_dir() {
                    return Some(candidate_bin);
                }
            }
        }
    }
    let entries = std::fs::read_dir(&nvm_nodes).ok()?;
    entries
        .flatten()
        .filter_map(|entry| {
            let bin_dir = entry.path().join("bin");
            if !bin_dir.is_dir() {
                return None;
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            let ver = parse_node_semver(&name);
            Some((ver, name, bin_dir))
        })
        .max_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)))
        .map(|(_, _, bin_dir)| bin_dir)
}

/// Pure helper constructing a GUI-safe `PATH` where an active/preferred nvm Node `bin` directory
/// is placed ahead of `~/.local/bin` and system directories so stale `node` binaries do not shadow nvm.
#[must_use]
pub fn build_enriched_gui_path(
    exe_dir: Option<PathBuf>,
    existing_path: Option<&str>,
    home: Option<&Path>,
) -> String {
    let mut dirs: Vec<PathBuf> = Vec::new();
    if let Some(parent) = exe_dir {
        dirs.push(parent);
    }
    if let Some(existing) = existing_path {
        for p in std::env::split_paths(existing) {
            if !p.as_os_str().is_empty() && !dirs.contains(&p) {
                dirs.push(p);
            }
        }
    }
    let nvm_bin = dirs
        .iter()
        .find(|p| p.to_string_lossy().contains(".nvm/versions/node/"))
        .cloned()
        .or_else(|| home.and_then(resolve_preferred_nvm_bin));
    let local_bin = home.map(|h| h.join(".local/bin"));
    let is_shadow_dir = |p: &PathBuf| {
        local_bin.as_ref().is_some_and(|lb| p == lb)
            || matches!(
                p.to_str(),
                Some("/opt/homebrew/bin" | "/usr/local/bin" | "/usr/bin" | "/bin")
            )
    };
    if let Some(nvm) = nvm_bin {
        let shadow_idx = dirs.iter().position(is_shadow_dir);
        if let Some(cur_idx) = dirs.iter().position(|p| *p == nvm) {
            if let Some(s_idx) = shadow_idx
                && cur_idx > s_idx
            {
                dirs.remove(cur_idx);
                dirs.insert(s_idx, nvm);
            }
        } else if let Some(s_idx) = shadow_idx {
            dirs.insert(s_idx, nvm);
        } else {
            dirs.push(nvm);
        }
    }
    if let Some(h) = home {
        for rel in [
            ".bun/bin",
            ".codebuddy/bin",
            ".cargo/bin",
            ".local/bin",
            ".npm-global/bin",
        ] {
            let p = h.join(rel);
            if p.is_dir() && !dirs.contains(&p) {
                dirs.push(p);
            }
        }
    }
    for sys in ["/opt/homebrew/bin", "/usr/local/bin", "/usr/bin", "/bin"] {
        let p = PathBuf::from(sys);
        if p.is_dir() && !dirs.contains(&p) {
            dirs.push(p);
        }
    }
    std::env::join_paths(dirs)
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|_| existing_path.unwrap_or_default().to_owned())
}

/// Builds a macOS/Linux GUI-safe `PATH` that preserves the existing `PATH` while appending
/// standard user/Homebrew/Cargo/nvm binary locations that macOS Finder/Dock launches omit.
#[must_use]
pub fn enriched_gui_path() -> String {
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(Path::to_path_buf));
    let existing = std::env::var("PATH").ok();
    let home = std::env::var("HOME").ok().map(PathBuf::from);
    build_enriched_gui_path(exe_dir, existing.as_deref(), home.as_deref())
}

/// Locates the `qioqio-harness` CLI binary (`QIOQIO_HARNESS_BIN` > sibling of current exe >
/// `PATH` > standard macOS/Linux user & Homebrew bin directories).
#[must_use]
pub fn find_qioqio_harness_bin() -> Option<PathBuf> {
    if let Ok(explicit) = std::env::var("QIOQIO_HARNESS_BIN") {
        let p = PathBuf::from(explicit.trim());
        if p.is_file() {
            return Some(p);
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        for dir in exe.ancestors().skip(1).take(5) {
            let candidate = dir.join("qioqio-harness");
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    for dir in std::env::split_paths(&enriched_gui_path()) {
        let candidate = dir.join("qioqio-harness");
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

/// One-shot callback slot returning a freshly connected `(canonical_host_key, RemoteHostClient)`
/// back to `AppState` so the Desktop host pool caches auto-reconnected SSH clients.
pub type RemoteClientConnectedSlot = Arc<
    std::sync::Mutex<
        Option<tokio::sync::oneshot::Sender<(String, Arc<qioqio_daemon::RemoteHostClient>)>>,
    >,
>;

/// Target metadata for executing a Desktop turn or action over a persistent
/// `qioqio-remote-server` Mux v2 SSH channel instead of spawning a local subprocess.
#[derive(Clone)]
pub struct RemoteSshTurnTarget {
    pub host_spec: String,
    pub remote_workdir: String,
    pub client: Option<Arc<qioqio_daemon::RemoteHostClient>>,
    pub local_llm_gateway_addr: Option<std::net::SocketAddr>,
    pub accept_new_host_key: bool,
    pub remote_binary_override: Option<String>,
    pub on_connected: Option<RemoteClientConnectedSlot>,
}

impl std::fmt::Debug for RemoteSshTurnTarget {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RemoteSshTurnTarget")
            .field("host_spec", &self.host_spec)
            .field("remote_workdir", &self.remote_workdir)
            .field("has_client", &self.client.is_some())
            .field("local_llm_gateway_addr", &self.local_llm_gateway_addr)
            .field("accept_new_host_key", &self.accept_new_host_key)
            .field("remote_binary_override", &self.remote_binary_override)
            .finish()
    }
}

/// Parameters for spawning a real local or Remote-SSH `qioqio-harness` streaming turn.
#[derive(Clone, Debug)]
pub struct LiveTurnRequest {
    pub harness_bin: PathBuf,
    pub workdir: PathBuf,
    pub thread_id: String,
    pub turn_id: String,
    pub prompt: String,
    pub client_msg_id: Option<String>,
    pub provider: Option<String>,
    pub model_id: Option<String>,
    pub effort: Option<String>,
    pub executor: Option<String>,
    pub scenario_id: Option<String>,
    pub session_dir: Option<PathBuf>,
    pub profile_overlays: Vec<PathBuf>,
    pub mock_script: Option<PathBuf>,
    pub adaptive_plugins: bool,
    pub extra_env: Vec<(String, String)>,
    pub remote_ssh: Option<RemoteSshTurnTarget>,
}

/// Helper checking whether `dir` is a valid real project directory eligible for live execution.
#[must_use]
pub fn is_live_project_dir(dir: &Path) -> bool {
    dir.is_dir()
}

mod acp;
mod compaction;
mod decode;
mod process;
mod runner;
mod session_files;

pub use acp::*;
pub use compaction::*;
pub use decode::*;
pub use session_files::*;
pub use runner::*;

#[cfg(test)]
mod tests;
