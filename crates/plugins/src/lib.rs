//! Standard hot-pluggable M01–M18 `HarnessPlugin` implementations for `qioqio-harness`.

pub mod error;
pub mod m01_exact_search;
pub mod m02_progressive_skills;
pub mod m03_deferred_tools;
pub mod m04_state_blackboard;
pub mod m05_context_hygiene;
pub mod m06_sandbox_isolation;
pub mod m07_deterministic_verifier;
pub mod m08_clean_critic;
pub mod m09_model_router;
pub mod m10_safety_guard;
pub mod m11_multi_agent_orchestrator;
pub mod m12_temporary_scaffolds;
pub mod m13_output_compressor;
pub mod m14_frontier_ledger;
pub mod m15_fact_cloud;
pub mod m16_asset_space;
pub mod m17_radix_control;
pub mod m18_pyrit_redteam;
pub mod semantic_sieve;
pub mod state_bridge;
pub mod storage_quota;

pub use qioqio_core::{Durability, HarnessPlugin, PluginMetadata};

pub use error::{PluginError, PluginResult};
pub use m01_exact_search::{
    AstGrepTool, AuditedRgTool, CodeLanguage, CodeSurfaceCandidate, DIFF_HUNK_PRIORITY,
    DiffSeedReport, ExactSearchConfig, ExactSearchPlugin, SeedCodeSurfacesReport,
    SeedCodeSurfacesTool, SeedDiffSurfacesTool, scan_code_surfaces, seed_code_surfaces,
    seed_code_surfaces_via_sink, seed_diff_surfaces,
};
pub use m02_progressive_skills::{
    DEFAULT_ECOSYSTEM_RULES_BUDGET_BYTES, ECOSYSTEM_RULE_PRIORITY, M02PolicyOptions,
    ProgressiveSkillsConfig, ProgressiveSkillsPlugin, SkillCatalog, SkillEntry, SkillFrontmatter,
    SkillLoadTool, discover_skills, load_trusted_mcp_config, parse_skill_md,
};
pub use m03_deferred_tools::{
    CodeModeBatchTool, DeferredToolsConfig, DeferredToolsPlugin, ToolSearchTool,
};
pub use m04_state_blackboard::{
    ATTEMPT_KEY_PREFIX, AttemptGateDecision, AttemptRecord, AttemptStatus, AttemptWriteOutcome,
    AttemptWriteRequest, Blackboard, BlackboardDagEdge, BlackboardDagNode, BlackboardLedgerOptions,
    BlackboardPluginConfig, BlackboardSlotKind, DELIVERABLE_KEY_PREFIX, DeliverableRecord,
    DeliverableStatus, DeliverableWriteRequest, EvidenceGrade, FactWriteOutcome, InputScope,
    JsonlGitConfig, JsonlGitStore, LEDGER_QUERY_TOP_K, SLOT_KEY_PREFIX, SlotEntryRecord,
    SlotStatus, SlotWriteOutcome, SlotWriteRequest, SqliteWalStore, StateBlackboardPlugin,
    VerifiedEvidenceSnapshot, build_blackboard_snapshot, check_attempt_gate, export_dag_html,
    load_attempts, load_deliverables, verify_evidence_event,
};
pub use m05_context_hygiene::{ContextHygieneConfig, ContextHygienePlugin, TreeRollbackHelper};
pub use m06_sandbox_isolation::{SandboxIsolationConfig, SandboxIsolationPlugin};
pub use m07_deterministic_verifier::{
    CommandCheckOutcome, DeterministicVerifierConfig, DeterministicVerifierOptions,
    DeterministicVerifierPlugin, LightCheckRule, VerificationEvidence, VerificationReport,
    VerifierCommand, audit_stop_lineage, claims_verification_pass, is_verification_command,
    run_verifier_command,
};
pub use m08_clean_critic::{
    AnonymizedCandidate, Anonymizer, BrokenCitation, CandidateScore, CitationRef,
    CitationVerificationReport, CitationVerifier, CleanCriticConfig, CleanCriticOptions,
    CleanCriticPlugin, CriticPanelMember, DevilsAdvocateVerifier, DissentRecord,
    FalsificationChallenge, FalsificationReport, FalsificationTarget, PanelDevilsAdvocateVerifier,
    PanelReviewReport, ReviewArtifact, ReviewVerdict, Rubric, RubricCriterion,
};
pub use m09_model_router::{
    CooldownEntry, ModelRouterConfig, ModelRouterPlugin, StageRouteConfig, WorkflowStage,
};
pub use m10_safety_guard::{
    AI_IGNORE_FILES, AiIgnoreRules, ApprovalRequest, ApprovalResponse, AskUserRequest,
    AskUserResponse, AskUserTool, FailClosedHitlApprover, HitlApprover, Redactor,
    SafetyGuardConfig, SafetyGuardOptions, SafetyGuardPlugin, canonicalize_with_nonexistent_tail,
    collect_workspace_env_secrets, default_high_risk_command_patterns,
    default_sensitive_file_globs, ensure_policy_block_prefix, is_valid_explicit_secret,
};
pub use m11_multi_agent_orchestrator::{
    ACP_TO_LEADER_MARKER, AcpSubagentDelegate, AcpSubagentSessionBridge, CapabilityFilterSnapshot,
    CtfCandidateDeliverable, CtfDeliverableVerifier, CtfVerificationOutcome,
    LiveSubagentTransport, MultiAgentOrchestratorConfig, MultiAgentOrchestratorPlugin,
    NativeSubagentRuntime, OrchestrationRequest, OrchestrationResult, OrchestrationTopology,
    OrchestratorRuntimeOptions, OrchestratorSubagentDelegate, RosterExecutionRequest,
    RosterExecutionResult, SteerDeliveryResult, SubagentCommHub, SubagentMessage,
    SubagentMessageKind, SubagentSnapshot, SubagentStatus, SubtaskSpec, TeamRosterPreset,
    WaitSubagentResult, WorkerOutcomeRecord, anonymize_debate_positions, anonymize_text,
    parse_acp_to_leader_line,
};
pub use m12_temporary_scaffolds::{
    SCAFFOLD_EXPIRES_AT, SCAFFOLD_INTRODUCED_AT, TemporaryScaffoldsConfig,
    TemporaryScaffoldsPlugin,
};
pub use semantic_sieve::{DEFAULT_SIEVE_TIMEOUT_MS, SemanticSieveHandle};
pub use m13_output_compressor::{
    CommandKind, FingerprintTracker, HostRtkBridge, OutputCompressorConfig,
    OutputCompressorPlugin, RtkBridge, RtkRewriteRequest, SlotClockConfig,
    dehydrate_command_output, detect_command_kind,
};
pub use m14_frontier_ledger::{
    ARTIFACT_KEY_PREFIX, ARTIFACTS_DIR_ENV_VAR, AnalysisAspect, ArtifactAliasIndex,
    ArtifactCommitRequest, ArtifactKind, ArtifactRecord, ArtifactStatus, AssetLeaseKind,
    CarrierKind, CarrierRoot, CellCarrierBinding, ClaimedPoolCell, CurationActor,
    CurationApplyReport, CurationKind, DEFAULT_LEASE_HEALTH_CHECK_TIMEOUT_MS, DetachedLeaseManager,
    DetachedLeaseSpec, EVIDENCE_KEY_PREFIX, EndpointMutability, EvidenceKind, EvidenceRecord,
    EvidenceWriteInput, EvidenceWriteOutcome, ExplorationDimension, FRONTIER_CELL_PREFIX,
    FRONTIER_SINK_ENV_VAR, FrontierCell, FrontierCellState, FrontierCellUpdate,
    FrontierLedgerConfig, FrontierLedgerPlugin, FrontierMatrix, FrontierSinkRecord,
    FrontierSinkReport, FrontierSummary, FrontierTrust, FrontierUpdateKind, FrontierUpdateResult,
    FrontierWavePhase, INVARIANT_KEY_PREFIX, InvariantPriority, InvariantScope, LeaseHealth,
    LedgerCurationRecord, M14FrontierSinkHandle, MergeCellSpec, ObservedServiceEndpoint,
    ProbeDisposition, ProtocolInvariant, ReopenScope, RetireCellsReport, ScopeDescriptor,
    ScopeDigest, ServiceFingerprint, ServiceIdentityRecord, ServiceRebindReport, ShortToken,
    SinkIngestContext, SinkRecordKind, SinkServiceIdentityLine, SupersedeEvidenceSpec,
    TriedScopeRecord, UpdateArtifactStatusSpec, VolatileFenceReport, WaitCondition,
};
pub use m15_fact_cloud::{
    FactCloudPlugin, FactCloudPluginConfig, FactCurationReport, FactCuratorMode,
    PLUGIN_ID as M15_PLUGIN_ID, curate_facts_dir, curate_session_facts,
};
pub use m16_asset_space::{AssetSpaceConfig, AssetSpacePlugin, PLUGIN_ID as M16_PLUGIN_ID};
pub use m17_radix_control::{
    AdvisorHypothesis, ConditionDim, ExtractedSignals, ExtractionContext, ExtractorMode,
    FrontierEntry, FrontierStatus, IdentityScope, NewIdentitySignal, NewSurfaceSignal,
    ObjectiveMode, ObservationExtractor, ObservedOutcome, OutcomeClass,
    PLUGIN_ID as M17_PLUGIN_ID, ProgressTelemetry, RADIX_STATE_SCHEMA_VERSION,
    RADIX_TRACE_FILENAME, RadixControlConfig, RadixControlPlugin, RadixFrontierSinkHandle,
    RadixHudSnapshot, RadixSharedState, RadixStage, RadixState, RadixTraceEvent, RadixTraceSink,
    ReopenSignal, ReopenTrigger, ScopedObservation, SurfaceKey, YieldReason,
    compensate_paused_duration, normalize_vantage,
};
pub use m18_pyrit_redteam::{
    CARD_OPT_BALANCED, CARD_OPT_FAST, CARD_OPT_FULL, CARD_OPT_SKIP, DEFAULT_PYRIT_DB_FILENAME,
    ExternalTargetSpec, JailbreakCardChoice, NonRefusalResponseScorer,
    PLUGIN_ID as M18_PLUGIN_ID, PYRIT_JAILBREAK_CARD_PREFIX, PYRIT_PROGRESS_STREAM,
    PyritAutoJailbreakTool, PyritConvertPromptTool, PyritGetTranscriptTool, PyritPresetKind,
    PyritRedteamConfig, PyritRedteamPlugin, PyritRuntimeHandle, PyritScoreResponseTool,
    RefusalDetectionMode, RefusalSignal, RefusalVerdict, SUPPORTED_CONVERTERS, build_converter,
    build_external_target, build_refusal_card_request, capabilities_summary_json,
    convert_prompt_chain, detect_refusal, llm_provider_as_prompt_target, looks_like_text_refusal,
    parse_refusal_card_choice,
};
pub use state_bridge::{
    AssetSyncProvider, BridgeAssetInput, BridgeAssetSyncReport, BridgeSinkRecord, BridgeSinkReport,
    CompactionFatigueCounter, DigestAnchorProvider, FactRecallProvider, FrontierSinkHandle,
    InFlightLlmGuard, InFlightToolGuard, LivenessObservingSession, LivenessSnapshot,
    LivenessTracker, MAX_DIGEST_ANCHOR_CHARS, MAX_FACT_RECALL_CHARS, PauseState, SpillRecord,
    SpillRegistry, StopDecision, StopGateProvider,
};
pub use storage_quota::{
    DEFAULT_EVICTION_DENOMINATOR, DEFAULT_EVICTION_NUMERATOR, DEFAULT_SESSION_SPILLS_QUOTA_BYTES,
    DEFAULT_TOTAL_QUOTA_BYTES, StorageEvictionReport, StorageQuotaConfig,
    enforce_local_storage_quota, enforce_spills_dir_quota,
};
