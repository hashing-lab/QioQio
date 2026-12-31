pub mod app_state;
pub mod blackboard;
pub mod harness_bridge;
pub mod live_turn;
pub mod mock_engine;
pub mod remote_bridge;
pub mod remote_workspace;
pub mod research;
pub(crate) mod sidebar_selection;

pub use app_state::{
    ACP_TARGET_AGENT_OPTIONS, AppState, AssetEditorModalState, AssetGraphSubView, AssetScopeCounts,
    AssetScopeFilter, AssetSpaceState, AssetViewMode, AttachmentPreviewTarget,
    BlackboardActivation, BlackboardUiState,
    CapabilitiesUiState, CapabilityScopeFilter, CompactionSupport, ComposerNextSuggestion,
    ComposerPopupKind, DeleteConfirmTarget, DesktopStore, FEEDBACK_MAX_ATTACHMENTS,
    FactCloudExplorerState, FactCloudTab, FeedbackAttachment, FeedbackCategory, FeedbackModalState,
    FileTreeSearchMode, GraphDragState, IntegrationsTab, M16LiveStatus, McpAddModalState,
    McpAddTab, McpProbeState, ModulesPopover, ModulesPopupTarget, NavSnapshot,
    NewProjectModalState, PendingAgentSwitch, PendingUndoConfirm, PrimaryMode, ProviderModalTab,
    ReasoningEffortSupport, ResearchChannelReadiness, ResearchUiState, ResourcesTab,
    RevertedPrompt, ScheduleDraftState, ScheduleScope, ScheduleTriggerKind,
    SessionCompactionCapability, SettingsTab, SkillAddModalState, SkillAddTab,
    StructuredImportMode, StructuredImportWizardState, SubmittedFeedbackRecord,
    SummaryPanelExpandState, SummaryQuickAddTarget, SummarySectionKind, ThreadCopyTargets,
    ThreadRenameState, ThreadRenameSurface, TraceInspectorState, UndoChangedFile,
    fact_version_drift_warning, local_tz_offset_secs, resolve_desktop_facts_dir,
    sanitize_thinking_text, supported_reasoning_efforts,
};
pub use blackboard::{
    BlackboardBackendKind, BlackboardKindFilter, BlackboardLayerFilter, BlackboardSnapshot,
    BlackboardSubTab,
};
pub use harness_bridge::{HarnessSessionBridge, HarnessUiDelta, translate_server_frame};
pub use live_turn::{
    AcpChoiceMeta, AcpConfigChoice, AcpDynamicConfigOption, BlackboardEntrySummary,
    CompactionInvokeError, HarnessCompactOutcome, HarnessCompactRouting, HarnessDoctorSnapshot,
    LiveTurnEvent, LiveTurnHandle, SessionCompactionRecord, SessionEventSummary,
    SessionLineageProjection, estimate_session_active_context_tokens,
    load_thread_session_events, load_workspace_blackboard_entries, parse_acp_config_options,
    probe_acp_backend_config_options, read_session_lineage_projection,
    rollback_single_session_before_user_message, rollback_thread_session_head,
    rollback_thread_session_to,
    run_harness_compact_blocking, run_harness_doctor_blocking,
};
pub use mock_engine::MockStreamDelta;
pub use research::{
    CitationVerificationStatus, RESEARCH_CITE_SCHEME, ResearchChallengeNotice,
    ResearchFrontierMetrics, ResearchPanelSnapshot, ResearchSourceCard, ResearchSubTab,
    detect_human_action_required, format_channel_label, parse_citation_href,
    project_research_snapshot, rewrite_research_citations,
};
