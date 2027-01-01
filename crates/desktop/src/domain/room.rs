//! Multi-agent Room domain models, validation, deterministic accent slots, and built-in team presets.

pub use qioqio_daemon::local_session::{
    RoomFeedEntry, RoomFeedKind, RoomMemberSpec, RoomMemberState, RoomTaskIsolation,
    RoomTaskWorktree,
};
use serde::{Deserialize, Serialize};

use crate::i18n::{Locale, tr};
use crate::infra::service::AgentBackend;

use super::{ReasoningEffort, TurnSegment, WorkLogEntry};

/// Number of deterministic UI accent slots cycled across room participants.
pub const ROOM_ACCENT_SLOT_COUNT: u8 = 6;

/// Deterministically maps a participant's roster index to an accent slot (`0..ROOM_ACCENT_SLOT_COUNT`).
/// Never persisted on [`RoomParticipant`]; computed on demand from roster position.
#[must_use]
pub const fn participant_accent_slot(index: usize) -> u8 {
    (index % (ROOM_ACCENT_SLOT_COUNT as usize)) as u8
}

/// Validates and normalizes a room member `@handle`.
///
/// Accepts ASCII lowercase `[a-z0-9_-]` (normalizing uppercase input and stripping a leading `@`),
/// and rejects empty handles, handles without any alphanumeric character, handles longer than
/// 32 characters, and the reserved broadcast handles `"all"` and `"everyone"`.
pub fn validate_room_handle(raw: &str) -> Result<String, &'static str> {
    let normalized = raw.trim().trim_start_matches('@').to_ascii_lowercase();
    if normalized.is_empty() {
        return Err("Handle cannot be empty");
    }
    if normalized.len() > 32 {
        return Err("Handle must be 32 characters or fewer");
    }
    if !normalized
        .bytes()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
    {
        return Err("Handle may only contain lowercase letters, digits, '_' and '-'");
    }
    if !normalized.bytes().any(|b| b.is_ascii_alphanumeric()) {
        return Err("Handle must contain at least one letter or digit");
    }
    if matches!(normalized.as_str(), "all" | "everyone") {
        return Err("Handle is reserved");
    }
    Ok(normalized)
}

/// Default canonical handle for an execution backend when promoting a 1v1 thread or adding a member.
#[must_use]
pub const fn default_handle_for_backend(backend: AgentBackend) -> &'static str {
    match backend {
        AgentBackend::Native => "qioqio",
        AgentBackend::AcpClaudeCode => "claude",
        AgentBackend::AcpCodex => "codex",
        AgentBackend::AcpAntigravity => "antigravity",
        AgentBackend::AcpZcode => "zcode",
        AgentBackend::AcpCodeBuddy => "codebuddy",
        AgentBackend::AcpPi => "pi",
    }
}

/// Generates a unique valid handle derived from `base` that does not collide with `existing`.
#[must_use]
pub fn unique_room_handle(base: &str, existing: &[RoomParticipant]) -> String {
    let root = validate_room_handle(base).unwrap_or_else(|_| "member".to_owned());
    if !existing
        .iter()
        .any(|p| p.handle.eq_ignore_ascii_case(&root))
    {
        return root;
    }
    for n in 2..=999 {
        let candidate = format!("{root}-{n}");
        if candidate.len() <= 32
            && !existing
                .iter()
                .any(|p| p.handle.eq_ignore_ascii_case(&candidate))
        {
            return candidate;
        }
    }
    format!("m-{}", &uuid::Uuid::new_v4().simple().to_string()[..6])
}

/// One configured participant in a multi-agent Room thread (persisted inside `RoomConfig`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoomParticipant {
    pub id: String,
    pub handle: String,
    pub display_name: String,
    pub backend: AgentBackend,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<ReasoningEffort>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role_prompt: Option<String>,
    /// Honest read-only flag: honored strictly by [`AgentBackend::Native`] members.
    /// External ACP adapters control their own tool mode, so ACP members coerce this to `false`.
    #[serde(default)]
    pub read_only: bool,
    #[serde(default)]
    pub is_lead: bool,
}

impl RoomParticipant {
    /// Returns `true` only when this participant is Native and marked `read_only`.
    #[must_use]
    pub const fn effective_read_only(&self) -> bool {
        matches!(self.backend, AgentBackend::Native) && self.read_only
    }

    /// Converts this participant into the local-session wire [`RoomMemberSpec`].
    ///
    /// Maps [`AgentBackend::executor_flag`] to `"native"` or `"acp:*"` (Antigravity is strictly
    /// `"acp:antigravity"`), and honestly coerces `read_only` to `false` for non-Native members.
    #[must_use]
    pub fn to_wire_spec(
        &self,
        fallback_model: &str,
        fallback_effort: ReasoningEffort,
    ) -> RoomMemberSpec {
        let executor = self.backend.executor_flag().unwrap_or("native").to_owned();
        let model_id = self
            .model_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .or_else(|| {
                let fb = fallback_model.trim();
                (!fb.is_empty() && self.backend == AgentBackend::Native).then(|| fb.to_owned())
            });
        let effort = if self.backend == AgentBackend::Native {
            Some(
                self.reasoning_effort
                    .unwrap_or(fallback_effort)
                    .as_cli_arg()
                    .to_owned(),
            )
        } else {
            self.reasoning_effort.map(|e| e.as_cli_arg().to_owned())
        };
        RoomMemberSpec {
            id: self.id.clone(),
            handle: self.handle.clone(),
            display_name: self.display_name.clone(),
            executor,
            provider: None,
            model_id,
            context_window: None,
            effort,
            role_prompt: self
                .role_prompt
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned),
            read_only: self.effective_read_only(),
            is_lead: self.is_lead,
        }
    }
}

/// Sentinel `default_target_member_id` value representing explicit broadcast to every participant.
pub const ROOM_TARGET_ALL: &str = "@all";

/// Persisted multi-agent Room configuration stored as JSON in `threads.room_config_json`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoomConfig {
    #[serde(default)]
    pub participants: Vec<RoomParticipant>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_target_member_id: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub task_worktrees: Vec<RoomTaskWorktree>,
}

impl RoomConfig {
    #[must_use]
    pub fn participant(&self, member_id: &str) -> Option<&RoomParticipant> {
        self.participants.iter().find(|p| p.id == member_id)
    }

    #[must_use]
    pub fn participant_index(&self, member_id: &str) -> Option<usize> {
        self.participants.iter().position(|p| p.id == member_id)
    }

    #[must_use]
    pub fn participant_by_handle(&self, handle: &str) -> Option<&RoomParticipant> {
        self.participants
            .iter()
            .find(|p| p.handle.eq_ignore_ascii_case(handle))
    }

    #[must_use]
    pub fn participant_tag(&self, member_id: &str) -> Option<ParticipantTag> {
        let idx = self.participant_index(member_id)?;
        let member = &self.participants[idx];
        Some(ParticipantTag {
            member_id: member.id.clone(),
            handle: member.handle.clone(),
            display_name: member.display_name.clone(),
            accent_slot: participant_accent_slot(idx),
        })
    }

    #[must_use]
    pub fn participant_tag_by_handle(&self, handle: &str) -> Option<ParticipantTag> {
        let idx = self
            .participants
            .iter()
            .position(|p| p.handle.eq_ignore_ascii_case(handle))?;
        let member = &self.participants[idx];
        Some(ParticipantTag {
            member_id: member.id.clone(),
            handle: member.handle.clone(),
            display_name: member.display_name.clone(),
            accent_slot: participant_accent_slot(idx),
        })
    }

    #[must_use]
    pub fn lead(&self) -> Option<&RoomParticipant> {
        self.participants.iter().find(|p| p.is_lead)
    }

    /// Returns `true` when the user explicitly selected `@all` as the composer routing target.
    #[must_use]
    pub fn is_broadcast_all_target(&self) -> bool {
        self.default_target_member_id
            .as_deref()
            .is_some_and(|id| id.eq_ignore_ascii_case(ROOM_TARGET_ALL))
    }

    /// Resolves the active single fallback room target:
    /// `default_target_member_id > Lead > first participant`.
    ///
    /// Assigning a Room Lead updates `default_target_member_id` to the Lead automatically, while
    /// switching the routing target later preserves the Lead's orchestration role.
    #[must_use]
    pub fn default_target(&self) -> Option<&RoomParticipant> {
        self.default_target_member_id
            .as_deref()
            .and_then(|id| self.participant(id))
            .or_else(|| self.lead())
            .or_else(|| self.participants.first())
    }

    /// Resolves the authoritative recipient(s) selected in the composer target selector:
    /// all participants when `@all` is selected, otherwise the single selected member.
    #[must_use]
    pub fn selected_targets(&self) -> Vec<&RoomParticipant> {
        if self.is_broadcast_all_target() {
            self.participants.iter().collect()
        } else {
            self.default_target().into_iter().collect()
        }
    }
}

/// Lightweight attribution tag embedded on Room timeline items (`AssistantTurn`, `ApprovalCard`, `AskUserCard`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParticipantTag {
    pub member_id: String,
    pub handle: String,
    pub display_name: String,
    #[serde(default)]
    pub accent_slot: u8,
}

/// One private direct-message exchange shown exclusively in the Right Dock Member Inspector
/// (not posted to the shared public Room timeline or other members' `<room_delta>`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct MemberPrivateTurn {
    pub id: String,
    pub request_id: String,
    pub user_prompt: String,
    pub is_steer_note: bool,
    pub model_id: String,
    pub thinking: String,
    pub thinking_active: bool,
    pub thinking_expanded: bool,
    pub thinking_duration_ms: u64,
    pub tools: Vec<WorkLogEntry>,
    pub work_log_collapsed: bool,
    pub markdown: String,
    pub segments: Vec<TurnSegment>,
    pub is_streaming: bool,
    pub duration_ms: u64,
    pub tokens_in: u64,
    pub tokens_out: u64,
    pub error: Option<String>,
    pub timestamp: String,
}

/// In-memory runtime projection for a Room participant (volatile status fields are ephemeral;
/// `private_turns` are persisted in `room_private_turns`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MemberRuntimeView {
    pub state: RoomMemberState,
    pub active_tool: Option<String>,
    pub active_turn_id: Option<String>,
    pub draft_steer: String,
    pub recent_tools: Vec<WorkLogEntry>,
    /// Private DM & mid-flight steer history shown solely inside this member's Right Inspector.
    pub private_turns: Vec<MemberPrivateTurn>,
}

impl MemberRuntimeView {
    #[must_use]
    pub const fn is_active_work(&self) -> bool {
        matches!(
            self.state,
            RoomMemberState::Thinking | RoomMemberState::Streaming | RoomMemberState::RunningTools
        )
    }

    #[must_use]
    pub const fn needs_attention(&self) -> bool {
        matches!(
            self.state,
            RoomMemberState::PendingApproval
                | RoomMemberState::WaitingUserInput
                | RoomMemberState::Error
        )
    }
}

/// Domain-agnostic built-in team preset selectable in Desktop UI (later merged with TOML presets).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BuiltInTeamPreset {
    pub id: &'static str,
    pub name_en: &'static str,
    pub name_zh: &'static str,
    pub description_en: &'static str,
    pub description_zh: &'static str,
    pub members: Vec<RoomParticipant>,
}

impl BuiltInTeamPreset {
    #[must_use]
    pub const fn name_for(&self, locale: Locale) -> &'static str {
        tr(locale, self.name_en, self.name_zh)
    }

    #[must_use]
    pub const fn description_for(&self, locale: Locale) -> &'static str {
        tr(locale, self.description_en, self.description_zh)
    }

    #[must_use]
    pub fn all() -> Vec<Self> {
        vec![
            Self {
                id: "dev-squad",
                name_en: "Dev Squad",
                name_zh: "研发小队",
                description_en: "Lead coordinates, Coder implements, Reviewer audits read-only",
                description_zh: "Lead 统筹拆解，Coder 实现，Reviewer 只读评审",
                members: vec![
                    RoomParticipant {
                        id: "member-lead".to_owned(),
                        handle: "lead".to_owned(),
                        display_name: "Lead".to_owned(),
                        backend: AgentBackend::Native,
                        model_id: None,
                        reasoning_effort: Some(ReasoningEffort::High),
                        role_prompt: Some(
                            "Coordinate work, break down tasks clearly, and synthesize final results."
                                .to_owned(),
                        ),
                        read_only: false,
                        is_lead: true,
                    },
                    RoomParticipant {
                        id: "member-coder".to_owned(),
                        handle: "coder".to_owned(),
                        display_name: "Coder".to_owned(),
                        backend: AgentBackend::Native,
                        model_id: None,
                        reasoning_effort: Some(ReasoningEffort::High),
                        role_prompt: Some(
                            "Implement focused changes cleanly and run targeted verification."
                                .to_owned(),
                        ),
                        read_only: false,
                        is_lead: false,
                    },
                    RoomParticipant {
                        id: "member-reviewer".to_owned(),
                        handle: "reviewer".to_owned(),
                        display_name: "Reviewer".to_owned(),
                        backend: AgentBackend::Native,
                        model_id: None,
                        reasoning_effort: Some(ReasoningEffort::High),
                        role_prompt: Some(
                            "Review changes read-only for correctness, regressions, and clarity."
                                .to_owned(),
                        ),
                        read_only: true,
                        is_lead: false,
                    },
                ],
            },
            Self {
                id: "dual-review",
                name_en: "Dual Review",
                name_zh: "双人结对评审",
                description_en: "Builder implements while Reviewer independently checks in read-only mode",
                description_zh: "Builder 负责实现，Reviewer 只读独立审查",
                members: vec![
                    RoomParticipant {
                        id: "member-builder".to_owned(),
                        handle: "builder".to_owned(),
                        display_name: "Builder".to_owned(),
                        backend: AgentBackend::Native,
                        model_id: None,
                        reasoning_effort: Some(ReasoningEffort::High),
                        role_prompt: Some(
                            "Build and verify the requested changes cleanly.".to_owned(),
                        ),
                        read_only: false,
                        is_lead: false,
                    },
                    RoomParticipant {
                        id: "member-reviewer".to_owned(),
                        handle: "reviewer".to_owned(),
                        display_name: "Reviewer".to_owned(),
                        backend: AgentBackend::Native,
                        model_id: None,
                        reasoning_effort: Some(ReasoningEffort::High),
                        role_prompt: Some(
                            "Review changes read-only and report concrete findings.".to_owned(),
                        ),
                        read_only: true,
                        is_lead: false,
                    },
                ],
            },
        ]
    }

    #[must_use]
    pub fn find(id: &str) -> Option<Self> {
        let needle = id.trim().to_ascii_lowercase();
        Self::all().into_iter().find(|preset| preset.id == needle)
    }

    /// Resolves a team preset by id across layered TOML presets (`$QIOQIO_HOME/team_presets.toml`
    /// and `<project>/.qioqio/team_presets.toml`) with fallback to built-in presets.
    #[must_use]
    pub fn resolve_members(
        id: &str,
        qioqio_home: Option<&std::path::Path>,
        project_dir: Option<&std::path::Path>,
    ) -> Option<Vec<RoomParticipant>> {
        let needle = id.trim().to_ascii_lowercase();
        if let Ok(specs) = qioqio_profiles::load_team_presets(qioqio_home, project_dir)
            && let Some(spec) = specs.into_iter().find(|p| p.id.eq_ignore_ascii_case(&needle))
        {
            let mut resolved: Vec<RoomParticipant> = Vec::with_capacity(spec.members.len());
            let mut has_lead = false;
            for m in spec.members {
                let backend = backend_from_executor_str(&m.executor);
                let reasoning_effort = m.effort.as_deref().and_then(parse_effort_str);
                let raw_handle = validate_room_handle(&m.handle)
                    .unwrap_or_else(|_| default_handle_for_backend(backend).to_owned());
                let handle = unique_room_handle(&raw_handle, &resolved);
                let is_lead = if m.is_lead && !has_lead {
                    has_lead = true;
                    true
                } else {
                    false
                };
                resolved.push(RoomParticipant {
                    id: format!("member-{handle}"),
                    handle,
                    display_name: m.display_name,
                    backend,
                    model_id: m.model_id,
                    reasoning_effort,
                    role_prompt: m.role_prompt,
                    read_only: matches!(backend, AgentBackend::Native) && m.read_only,
                    is_lead,
                });
            }
            return Some(resolved);
        }
        Self::find(&needle).map(|p| p.members)
    }
}

fn backend_from_executor_str(executor: &str) -> AgentBackend {
    match executor.trim().to_ascii_lowercase().as_str() {
        "acp:claude_code" => AgentBackend::AcpClaudeCode,
        "acp:codex" => AgentBackend::AcpCodex,
        "acp:antigravity" => AgentBackend::AcpAntigravity,
        "acp:zcode" => AgentBackend::AcpZcode,
        "acp:codebuddy" => AgentBackend::AcpCodeBuddy,
        "acp:pi" => AgentBackend::AcpPi,
        _ => AgentBackend::Native,
    }
}

fn parse_effort_str(raw: &str) -> Option<ReasoningEffort> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "low" => Some(ReasoningEffort::Low),
        "medium" => Some(ReasoningEffort::Medium),
        "high" => Some(ReasoningEffort::High),
        "max" => Some(ReasoningEffort::Max),
        _ => None,
    }
}


