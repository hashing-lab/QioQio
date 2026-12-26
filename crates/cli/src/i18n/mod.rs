pub mod en_us;
pub mod zh_cn;
#[cfg(test)]
mod tests_i18n;

/// Supported UI / CLI locales (extensible by adding variants and catalog modules).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Locale {
    #[default]
    EnUs,
    ZhCn,
}

impl Locale {
    /// Canonical BCP-47 tag persisted to `$QIOQIO_HOME/config.toml` `[ui].language`.
    pub const fn code(self) -> &'static str {
        match self {
            Self::EnUs => "en-US",
            Self::ZhCn => "zh-CN",
        }
    }

    /// Human-readable display label.
    pub const fn display_name(self) -> &'static str {
        match self {
            Self::EnUs => "English (en-US)",
            Self::ZhCn => "简体中文 (zh-CN)",
        }
    }

    /// Parses user/config/env locale strings (`en`, `en-US`, `zh`, `zh-CN`, etc.).
    /// Returns `None` for unrecognized/unsupported locale identifiers.
    pub fn parse(raw: &str) -> Option<Self> {
        let norm = raw.trim().to_ascii_lowercase();
        let base = norm.split('.').next().unwrap_or(norm.as_str());
        match base {
            "en" | "en-us" | "en_us" | "english" => Some(Self::EnUs),
            "zh" | "zh-cn" | "zh_cn" | "zh-hans" | "zh-hans-cn" | "chinese" => Some(Self::ZhCn),
            _ => match raw.trim() {
                "中文" | "简体中文" => Some(Self::ZhCn),
                _ => None,
            },
        }
    }

    /// Detects the active locale from the current process environment and optional configured
    /// `[ui].language` value: `QIOQIO_LANG > configured > LC_ALL > LC_MESSAGES > LANG > EnUs`.
    pub fn from_env_and_user(configured: Option<&str>) -> Self {
        detect_locale(configured)
    }
}

/// Detects the active locale from the process environment (`QIOQIO_LANG`, `LC_ALL`,
/// `LC_MESSAGES`, `LANG`) and optional configured `[ui].language`.
pub fn detect_locale(configured: Option<&str>) -> Locale {
    let qioqio_lang = std::env::var("QIOQIO_LANG").ok();
    let lc_all = std::env::var("LC_ALL").ok();
    let lc_messages = std::env::var("LC_MESSAGES").ok();
    let lang = std::env::var("LANG").ok();
    detect_locale_with(
        configured,
        qioqio_lang.as_deref(),
        lc_all.as_deref(),
        lc_messages.as_deref(),
        lang.as_deref(),
    )
}

/// Pure deterministic locale resolver (`QIOQIO_LANG > configured > LC_ALL > LC_MESSAGES > LANG > EnUs`).
/// Unrecognized or corrupted locale strings safely fall through or default to `Locale::EnUs`.
pub fn detect_locale_with(
    configured: Option<&str>,
    qioqio_lang: Option<&str>,
    lc_all: Option<&str>,
    lc_messages: Option<&str>,
    lang: Option<&str>,
) -> Locale {
    if let Some(raw) = qioqio_lang.map(str::trim).filter(|s| !s.is_empty())
        && let Some(loc) = Locale::parse(raw)
    {
        return loc;
    }
    if let Some(raw) = configured.map(str::trim).filter(|s| !s.is_empty())
        && let Some(loc) = Locale::parse(raw)
    {
        return loc;
    }
    for env_val in [lc_all, lc_messages, lang] {
        if let Some(raw) = env_val.map(str::trim).filter(|s| !s.is_empty()) {
            let lower = raw.to_ascii_lowercase();
            if lower.contains("zh") {
                return Locale::ZhCn;
            }
            if let Some(loc) = Locale::parse(raw) {
                return loc;
            }
            return Locale::EnUs;
        }
    }
    Locale::EnUs
}

/// Extensible catalog trait for future locales.
pub trait MessageCatalog {
    fn locale(&self) -> Locale;
    fn lookup(&self, key: TextKey) -> Option<&'static str>;
}

/// Typed translation keys across TUI, plain REPL, slash commands, setup, and diagnostics.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TextKey {
    // TUI chrome & status bar
    ProfileLabel,
    RoleModelLabel,
    StateLabel,
    StepsLabel,
    TokensLabel,
    CacheLabel,
    ShortStepsLabel,
    ShortTokensLabel,
    ShortCacheLabel,
    StateIdle,
    StateRunning,
    StateAwaitingApproval,
    TranscriptTitle,
    InputTitle,
    FooterHintFmt,
    OnLabel,
    OffLabel,
    ApprovalRequiredTitle,
    AgentQuestionTitle,
    PressCtrlCAgain,
    CancellingTurn,
    MouseEnabled,
    MouseDisabled,
    MouseTuiOnly,
    ViewCleared,

    // Slash help & parsing
    HelpHeader,
    CmdSetup,
    CmdSettings,
    CmdConfig,
    CmdPlugins,
    CmdModel,
    CmdProvider,
    CmdLogin,
    CmdLogout,
    CmdEffort,
    CmdStatus,
    CmdDoctor,
    CmdRewind,
    CmdSandbox,
    SandboxStatusFmt,
    SandboxSwitchedFmt,
    SandboxAllowedFmt,
    SandboxInvalidArgErr,
    SandboxCrossWarnFmt,
    SandboxNoGrants,
    CmdDistill,
    CmdNew,
    CmdResume,
    CmdCopy,
    CmdStats,
    CmdContext,
    CmdTree,
    CmdTreeRollback,
    CmdBb,
    CmdBbRead,
    CmdBbWrite,
    CmdHud,
    CmdCompact,
    CompactUsage,
    CmdClear,
    CmdMouse,
    CmdLang,
    CmdHelp,
    CmdExit,
    CmdQuit,

    // /lang & generic notices
    LangCurrentPrefix,
    LangSwitchedPrefix,
    LangUsage,
    LangInvalidPrefix,
    UnknownSlashPrefix,
    TryHelpSuffix,
    UpcomingNoticeSuffix,

    // /setup wizard
    SetupBanner,
    SetupStep1Lang,
    SetupStep2Creds,
    SetupStep2NoCreds,
    SetupStep2Prompt,
    SetupStep2ActionPrompt,
    SetupStep2ProviderPrompt,
    SetupStep2ApiKeyPrompt,
    SetupStep2BaseUrlPrompt,
    SetupStep3Model,
    SetupStep4Scenario,
    SetupStep5Summary,
    SetupCompleted,
    SetupCancelled,
    SetupEmptyKeyRejected,
    SetupTuiHint,
    SetupEscSkip,

    // /login, /logout, /provider, /status, /doctor
    LoginUsage,
    LoginPromptBaseUrl,
    LoginPromptApiKey,
    LoginPromptProvider,
    LoginEmptyKeyRejected,
    LoginInvalidUrl,
    LoginSavedFmt,
    LoginRescanDone,
    LogoutUsage,
    LogoutRemoved,
    LogoutNotFound,
    ProviderHeader,
    ProviderReadyBadge,
    ProviderMissingBadge,
    ProviderOAuthBadge,
    StatusHeader,
    DoctorHeader,

    // M3: Palette, /settings, /plugins, /model, /provider, /effort, NL config
    PaletteTitleCommands,
    PaletteTitleSettings,
    PaletteTitlePlugins,
    PaletteTitleModels,
    PaletteTitleProviders,
    PaletteTitleEffort,
    PaletteTitleFiles,
    PaletteTitleSessions,
    PaletteTitleRewind,
    PaletteNoMatches,
    PaletteCustomModelHint,
    PaletteFooterHint,
    PaletteModelFooterHint,
    NlDiffTitle,
    NlDiffFooter,
    NlDiffConfirmPrompt,
    NlDiffCancelled,
    NlUnsupportedErr,
    NlSecretRejectedErr,
    SettingsSecGeneral,
    SettingsSecPlugins,
    SettingsSecInfra,
    KvBadgeLive,
    KvBadgeResetPrefix,
    ScopeSession,
    ScopeUser,
    ScopeProject,
    EffortCurrentPrefix,
    EffortUpdatedPrefix,
    EffortInvalidPrefix,
    ModelCurrentPrefix,
    ModelUpdatedSessionPrefix,
    ModelSavedGlobalPrefix,
    ModelEmptyRejected,
    ProviderSwitchedPrefix,
    ProviderUnknownPrefix,
    SettingsActiveTurnRejected,
    SettingsScopeUpdatedPrefix,
    SettingsUnknownKeyPrefix,
    SettingsInvalidValuePrefix,
    PluginsUnknownPrefix,
    PluginsM10DisableWarn,

    // M4: HUD, /rewind, @, !/!!, Paste Pill, /new & /resume, OSC 52, Bell/OSC 9
    HudEnabledNotice,
    HudDisabledNotice,
    BbWrittenFmt,
    RewindEmpty,
    RewindSelectTurnPrompt,
    RewindSelectModePrompt,
    RewindCancelled,
    RewindMode1Label,
    RewindMode2Label,
    RewindNoSnapshotProviderWarn,
    RewindMissingSnapshotWarn,
    RewindOutOfRangeErr,
    RewindInvalidModeErr,
    RewindActiveTurnRejected,
    PastePillLabelFmt,
    Osc52CopiedFmt,
    Osc52NothingToCopy,
    NewSessionStarted,
    ResumeNoSessions,
    ResumeSelectPrompt,
    ResumeCancelled,
    ResumeNotFoundPrefix,
    ResumeActiveTurnRejected,
    BangEmptyRejected,
    BangContextInjected,
    BangLocalOnlyNote,
    NotifyTurnDone,
    NotifyHitlNeeded,

    // Session self-heal (quota retry) & content-policy repair
    SelfHealArmedFmt,
    SelfHealRearmedFmt,
    SelfHealRetryFmt,
    SelfHealRecovered,
    SelfHealCancelled,
    RepairPromptFmt,
    RepairHint,
    RepairDoneFmt,
    RepairDeclined,
    RepairNoTarget,

    // M5: Actionable Interception Banner & /distill (ACE-Lite)
    InterceptionNetHeaderFmt,
    InterceptionM10HeaderFmt,
    InterceptionNetOptions,
    InterceptionM10Options,
    InterceptionPromptChoice,
    InterceptionAllowedOnceFmt,
    InterceptionAllowedSessionFmt,
    InterceptionKeptBlockedFmt,
    InterceptionM10AckFmt,
    InterceptionRejectedDomainErr,
    DistillRecoveryToast,
    DistillNoRecoveryErr,
    DistillInvalidNameErr,
    DistillPreviewTitle,
    DistillOverwriteWarnFmt,
    DistillConfirmPrompt,
    DistillModalFooter,
    DistillCancelled,
    DistillWrittenFmt,
    DistillActiveTurnRejected,

    // R2–R6 Delta Slots & Extended Doctor
    CmdHistory,
    CmdSeed,
    CmdPlan,
    CmdApprove,
    CmdFocus,
    CmdKill,
    CmdSpawn,
    CmdTeam,
    CmdRetest,
    CmdGraph,
    CmdDetach,
    PaletteTitleHistory,
    SeedUsage,
    SpawnUsage,
    TeamUsage,
    HistorySlotOffline,
    SeedSlotOffline,
    PlanSlotOffline,
    ApproveSlotOffline,
    DoctorAuditChainHeader,
    DoctorTerminalMuxHeader,
    DoctorToolFoundLabel,
    DoctorToolOptionalMissing,
    DoctorTmuxMissingFallback,
    DoctorActiveMuxBackend,

    // M2: # Project Memory & FTS5 /history
    MemorySavedToastFmt,
    MemorySavedUntrustedToastFmt,
    MemoryEmptyUsage,
    MemoryOverflowRejectedFmt,
    HistoryEmptyFtsNotice,
    HistoryPlainHeaderFmt,
    HistoryPlainRecentHeader,
    HistoryPlainPrompt,
    HistoryPlainCancelled,

    // M3: /seed HAR/curl auth traffic import
    SeedFileNotFoundErrFmt,
    SeedFileReadErrFmt,
    SeedMalformedHarErrFmt,
    SeedHarNoValidEntriesErr,
    SeedInvalidCurlErr,
    SeedInvalidUrlErrFmt,
    SeedSummaryHeaderFmt,
    SeedSummaryOriginFmt,
    SeedSummaryOriginsFmt,
    SeedSummaryHeadersLabel,
    SeedSummaryCookiesLabel,
    SeedSummaryRoutesLabel,
    SeedSummaryNoneLabel,
    SeedSummaryRedactedFmt,
    SeedSourceHarLabel,
    SeedSourceCurlLabel,

    // M4: Shift+Tab mode capsule, Plan Mode -> /approve, Turn-0.5, Ctrl+Z /undo
    CmdMode,
    CmdUndo,
    ModeCapsuleNormal,
    ModeCapsulePlan,
    ModeSwitchedFmt,
    ModeActiveFmt,
    ModeUsage,
    ModeUnknownPrefix,
    ModeSavedProjectFmt,
    PlanModeEnabled,
    PlanModeDisabled,
    PlanModeStatusFmt,
    PlanApprovedFmt,
    PlanApproveNoPlanNote,
    PlanApproveAlreadyFmt,
    PlanActiveTurnRejected,
    Turn05BannerFmt,
    Turn05PlainBannerFmt,
    Turn05UndoneFmt,
    Turn05NothingToUndo,
    Turn05UndoActiveTurnRejected,

    // M5: R6 Swarm HUD focus, @agent steering, /kill
    FocusCurrentFmt,
    FocusSwitchedFmt,
    FocusUnknownAgentErrFmt,
    FocusUsage,
    HudFocusedTagPrefix,
    KillMainRejectedErr,
    KillUsage,
    RetestUsage,
    SteerEmptyMessageErrFmt,
    SteerUnknownTargetErrFmt,
    HudM13SavedFmt,

    // v0.7.0: /curate curator, /goal sticky goal, /distill patch mode
    CmdCurate,
    CmdGoal,
    CmdDiff,
    CmdReview,
    CmdFork,
    CmdRename,
    CmdInit,
    CmdExport,
    CmdPs,
    CmdMcp,
    CmdPermissions,
    CmdCost,
    CmdMemory,
    CmdAddDir,
    CmdTodos,
    CmdSkills,
    CmdHooks,
    CmdSecurityReview,
    CmdVim,
    CmdTheme,
    CmdSchedule,
    CurateUsage,
    CurateActiveTurnRejected,
    CuratePreviewTitle,
    CurateModalFooter,
    CurateConfirmPrompt,
    CurateCancelled,
    CurateNothing,
    CurateDoneFmt,
    CurateDryRunDoneFmt,
    CurateHintFmt,
    CurateSkillsMissing,
    CuratePlanArchivedFmt,
    CuratePlanMergedFmt,
    CuratePlanKeptFmt,
    CurateSkippedChangedFmt,
    CurateProtectedLabel,
    GoalUsage,
    GoalCurrentFmt,
    GoalNone,
    GoalUpdatedFmt,
    GoalEmptyErr,
    GoalTooLongErrFmt,
    DistillPatchTitle,
    DistillPatchConfirmPrompt,
    DistillPatchModalFooter,
    DistillPatchedFmt,
    DistillIndexDeferredNote,
    DistillUntrustedSanitizedFmt,
    DistillPatchChangedErr,

    // Headless UI core (ui_core) operator notices
    UiApprovalUnknownId,
    UiAskUserMissingAnswer,
    UiAutoApprovedSessionScopeFmt,
    UiModeChangedFmt,
    UiConfirmRejected,
    UiConfirmUnknownId,
    UiPasteLabelAmbiguousFmt,

    // Scenarios
    ScenarioZeroDayAudit,
}

/// Resolves a `TextKey` for `locale`, falling back to `en_us` if missing.
pub fn tr(locale: Locale, key: TextKey) -> &'static str {
    let catalog: &dyn MessageCatalog = match locale {
        Locale::EnUs => &en_us::EnUsCatalog,
        Locale::ZhCn => &zh_cn::ZhCnCatalog,
    };
    catalog
        .lookup(key)
        .unwrap_or_else(|| en_us::EnUsCatalog.lookup(key).unwrap_or(""))
}
