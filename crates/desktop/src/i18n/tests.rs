use super::*;

macro_rules! define_all_ui_text_keys {
    ($($variant:ident),+ $(,)?) => {
        const ALL_KEYS: &[UiText] = &[$(UiText::$variant),+];

        /// Compile-time exhaustive witness: adding any new `UiText` variant without
        /// listing it here fails compilation immediately.
        const fn assert_exhaustive_ui_text(key: UiText) -> &'static str {
            match key {
                $(UiText::$variant => stringify!($variant)),+
            }
        }
    };
}

define_all_ui_text_keys!(
    ModeWorkspace,
    ModeResources,
    ModeIntegrations,
    ModeSettings,
    TabProviders,
    TabModelsRouting,
    TabUsageCost,
    TabExternalAgents,
    TabSkills,
    TabMcp,
    TabRemoteExtensions,
    TabGeneral,
    TabEnvironment,
    TabSecurityAudit,
    TabSystemProxy,
    SidebarThreads,
    SidebarProjects,
    SidebarNewThread,
    SidebarAddProject,
    SidebarSearchPlaceholder,
    SidebarNoThreads,
    SidebarNoProjects,
    SidebarGitTooltip,
    SidebarThemeTooltip,
    SidebarSettingsTooltip,
    HeaderApprovals,
    HeaderFiles,
    HeaderDiff,
    HeaderTerminal,
    HeaderDevTools,
    HeaderNewThread,
    HeroGreetingPrefix,
    HeroStarterEnvCheck,
    HeroStarterExplainRepo,
    HeroStarterRunTests,
    HeroStarterReviewDiff,
    HeroStarterOpenProject,
    HeroQuickMockLabel,
    ScrollToBottom,
    SidebarNavProviders,
    SidebarNavAgents,
    BackToWorkspace,
    StatusGwOnline,
    StatusGwOffline,
    StatusDev,
    ComposerPlaceholder,
    ComposerSend,
    ComposerStop,
    ComposerModelPickerModels,
    ComposerModelPickerReasoning,
    ComposerModelPickerRouting,
    ComposerModelPickerDone,
    ComposerModeAuto,
    ComposerModeFullAccess,
    ComposerModeAsk,
    ComposerModePlan,
    ComposerModeAutoDesc,
    ComposerModeFullAccessDesc,
    ComposerModeAskDesc,
    ComposerModePlanDesc,
    ActionCopy,
    ActionRevert,
    ActionFork,
    ActionRetry,
    ActionAddApiKey,
    ActionSelfCheck,
    ActionDismiss,
    HandoffTitle,
    HandoffCancel,
    HandoffConfirm,
    ProvidersTitle,
    ProvidersConnectedSub,
    ProvidersDisconnectedSub,
    ProvidersStartDaemon,
    ProvidersScanCredentials,
    ProvidersScanning,
    ProvidersRefresh,
    ProvidersAddProvider,
    ProvidersDetectedTitle,
    ProvidersDetectedSub,
    ProvidersImportAll,
    ProvidersImportOAuth,
    ProvidersImportKeychain,
    ProvidersConnectLocal,
    ProvidersImported,
    ProvidersImporting,
    ProvidersDisplayName,
    ProvidersBaseUrl,
    ProvidersProtocol,
    ProvidersApiKeyOptional,
    ProvidersApiKeyKeychain,
    ProvidersCancel,
    ProvidersCreateAndSave,
    ProvidersSaving,
    ProvidersEmptyHint,
    ProvidersSubscriptionsTitle,
    ProvidersSubscriptionsSub,
    ProvidersSubscriptionsEmpty,
    ProvidersOAuthCodexDevice,
    ProvidersOAuthCodexBrowser,
    ProvidersOAuthClaude,
    ProvidersOAuthCopyUrl,
    ProvidersOAuthPollDevice,
    ProvidersOAuthComplete,
    ProvidersOAuthCompleting,
    ProvidersSubModels,
    ProvidersSubRefresh,
    ProvidersSubRemove,
    ProvidersLocalProxyTitle,
    ProvidersLocalProxySub,
    ProvidersProxyCopyOpenAi,
    ProvidersProxyCopyAnthropic,
    ProvidersProxyCopyCurl,
    ProvidersUnsupportedTitle,
    ProvidersDisabled,
    ModalEditProvider,
    ModalTabApiKey,
    ModalTabLocalServer,
    ModalTabOAuth,
    ModalTestConnection,
    ModalTesting,
    ModalProbeLocal,
    ModalLocalHint,
    ModalKeyKeepHint,
    ModalOAuthWizardTitle,
    ModalScanTitle,
    ModalReviewAndImport,
    ModalDeleteTitle,
    ModalDeleteConfirm,
    ModalClose,
    ProvidersEdit,
    ProvidersDelete,
    ProvidersTest,
    SettingsGeneralTitle,
    SettingsGeneralSub,
    SettingsThemeSectionTitle,
    SettingsThemeClassicLight,
    SettingsThemeClassicNight,
    SettingsThemeQioQio,
    SettingsBrandVariantLabel,
    SettingsBrandVariantDesc,
    SettingsAutoSaveLabel,
    SettingsAutoSaveDesc,
    SettingsThemeSystem,
    SettingsThemeSystemDesc,
    SettingsThemeCream,
    SettingsThemeCreamDesc,
    SettingsThemeMidnight,
    SettingsThemeMidnightDesc,
    SettingsLanguageLabel,
    SettingsLanguageDesc,
    SettingsLanguageSystem,
    SettingsFontSizeLabel,
    SettingsFontSizeDesc,
    SettingsCloseBehaviorLabel,
    SettingsCloseBehaviorDesc,
    SettingsCompactRowsLabel,
    SettingsCompactRowsDesc,
    SettingsAutoCheckpointLabel,
    SettingsAutoCheckpointDesc,
    SettingsCloseQuit,
    SettingsCloseHide,
    SettingsAutoStartLabel,
    SettingsAutoStartDesc,
    SettingsDevToolsLabel,
    SettingsDevToolsDesc,
    WelcomeTitle,
    WelcomeSub,
    WelcomeAgentsLabel,
    WelcomeReady,
    WelcomeSkip,
    WelcomeStart,
    PaletteSwitchLangZh,
    PaletteSwitchLangEn,
    PaletteSwitchLangSystem,
    ToastLangSwitched,
    FileTreeModeName,
    FileTreeModeContent,
    FileTreeSearchPlaceholder,
    FileTreeNoFiles,
    FileTreeEmptyHint,
    FileTreeMentionBtn,
    FileTreePreviewEmpty,
    FileTreeMatches,
    DiffEmptyTitle,
    DiffEmptySub,
    DiffFilterPlaceholder,
    DiffRefreshTooltip,
    DiffCommitBtn,
    DiffUnified,
    DiffSplit,
    DiffStaged,
    DiffStage,
    DevQuickMockToggleLabel,
    DevQuickMockToggleDesc,
    DevPresetsTitle,
    DevLoadShowcase,
    DevResetClean,
    AcpAgentsTitle,
    AcpAgentsSub,
    AcpRescanPath,
    AcpReprobeModels,
    AcpModelsReady,
    AcpActive,
    AcpUse,
    RoutingTitle,
    RoutingSub,
    UsageTitle,
    UsageRequests,
    UsageInputTokens,
    UsageOutputTokens,
    UsageErrors,
    UsageRecentRequests,
    UsageEmpty,
    SettingsResetConfig,
    SettingsRestoreProxy,
    SettingsOfflineRestore,
    HeroWelcomeTitle,
    SidebarGroupActive,
    SidebarGroupPinned,
    SidebarGroupRecent,
    SidebarGroupCompleted,
    SidebarPinHint,
    SidebarAllProjects,
    SidebarManageProjects,
    ActionBack,
    SettingsCodeSectionTitle,
    SettingsCodeThemeLabel,
    SettingsCodeThemeDesc,
    SettingsCodeThemeAuto,
    SettingsCodeFontLabel,
    SettingsCodeFontSizeLabel,
    SettingsCodePreviewLabel,
    ModelPickerAll,
    ModelPickerFavorites,
    ModelPickerEmpty,
    ThinkingEffortLabel,
    ThinkingEffortDefault,
    AgentSwitchTitle,
    AgentSwitchManage,
    NativeRoutingLabel,
    StatusServiceOnline,
    StatusServiceOffline,
    StatusContextLabel,
    ProvidersSearchPlaceholder,
    ToastClearAll,
    ToastCopyDetail,
    ToastDismiss,
);

#[test]
fn locale_parse_and_resolution_follow_precedence_and_fallback() {
    assert_eq!(Locale::parse("zh"), Some(Locale::ZhCn));
    assert_eq!(Locale::parse("zh-CN"), Some(Locale::ZhCn));
    assert_eq!(Locale::parse("zh_CN.UTF-8"), Some(Locale::ZhCn));
    assert_eq!(Locale::parse("en"), Some(Locale::EnUs));
    assert_eq!(Locale::parse("en_US.UTF-8"), Some(Locale::EnUs));
    assert_eq!(Locale::parse("ja_JP.UTF-8"), None);

    assert_eq!(
        LanguagePreference::EnUs.resolve_with_env(Some("zh-CN"), None, None, None),
        Locale::EnUs
    );
    assert_eq!(
        LanguagePreference::ZhCn.resolve_with_env(Some("en"), None, None, None),
        Locale::ZhCn
    );
    assert_eq!(
        LanguagePreference::System.resolve_with_env(None, None, None, Some("zh_CN.UTF-8")),
        Locale::ZhCn
    );
    assert_eq!(
        LanguagePreference::System.resolve_with_env(None, None, None, Some("fr_FR.UTF-8")),
        Locale::EnUs
    );
}

#[test]
fn all_keys_is_exhaustive_and_unique_across_ui_text_variants() {
    let mut seen = std::collections::HashSet::with_capacity(ALL_KEYS.len());
    for &key in ALL_KEYS {
        let name = assert_exhaustive_ui_text(key);
        assert!(!name.is_empty());
        assert!(seen.insert(key), "duplicate UiText key in ALL_KEYS: {key:?}");
    }
    assert!(seen.contains(&UiText::ComposerModeFullAccess));
    assert!(seen.contains(&UiText::ComposerModeFullAccessDesc));
}

#[test]
fn all_catalogs_provide_non_empty_strings_for_every_key() {
    for &loc in &Locale::ALL {
        assert_eq!(catalog_for(loc).locale(), loc);
        for &key in ALL_KEYS {
            let s = t(loc, key);
            assert!(!s.trim().is_empty(), "empty translation for {loc:?}::{key:?}");
        }
    }
    assert_ne!(
        t(Locale::EnUs, UiText::SettingsGeneralTitle),
        t(Locale::ZhCn, UiText::SettingsGeneralTitle)
    );
}

#[test]
fn inline_tr_and_localized_domain_infra_helpers_return_bilingual_text() {
    use crate::domain::{
        ApprovalDecision, DevPanelTab, DiffScope, ErrorKind, PlanStatus, PresetId,
        ReasoningEffort, ResolvedTheme, SessionStatus, ToolKind, ToolStatus, WorkMode,
        WorkspaceStrategy, mention_files_for, slash_commands_for,
    };
    use crate::infra::env_check::{
        DetectedCredentialKind, EnvCheckCategory, EnvCheckSeverity, EnvFixAction,
    };
    use crate::infra::http_client::MockHttpMode;

    assert_eq!(tr(Locale::EnUs, "Save", "保存"), "Save");
    assert_eq!(tr(Locale::ZhCn, "Save", "保存"), "保存");

    for &loc in &Locale::ALL {
        assert!(!ResolvedTheme::QioQioCream.label_for(loc).is_empty());
        assert!(!DiffScope::Uncommitted.label_for(loc).is_empty());
        assert!(!SessionStatus::Streaming.label_for(loc).is_empty());
        assert!(!WorkMode::Plan.label_for(loc).is_empty());
        assert!(!ReasoningEffort::High.label_for(loc).is_empty());
        assert!(!WorkspaceStrategy::Local.short_badge_for(loc).is_empty());
        assert!(!ToolKind::Bash.label_for(loc).is_empty());
        assert!(!ToolStatus::Running.label_for(loc).is_empty());
        assert!(!ApprovalDecision::AllowOnce.label_for(loc).is_empty());
        assert!(!ApprovalDecision::AllowSession.label_for(loc).is_empty());
        assert!(!ApprovalDecision::AllowSessionAll.label_for(loc).is_empty());
        assert!(!ApprovalDecision::Deny.label_for(loc).is_empty());
        assert!(!PlanStatus::Approved.label_for(loc).is_empty());
        assert!(!ErrorKind::RateLimit429.badge_for(loc).is_empty());
        assert!(!ErrorKind::ExecutionFailed.badge_for(loc).is_empty());
        assert!(!DevPanelTab::Presets.label_for(loc).is_empty());
        assert!(!PresetId::IdleWorkspace.title_for(loc).is_empty());
        assert!(!PresetId::IdleWorkspace.description_for(loc).is_empty());
        assert!(!slash_commands_for(loc).is_empty());
        assert!(!mention_files_for(loc).is_empty());
        assert!(!EnvCheckCategory::CoreRuntime.label_for(loc).is_empty());
        assert!(!EnvCheckSeverity::Blocking.label_for(loc).is_empty());
        assert!(!EnvFixAction::StartDaemon.button_label_for(loc).is_empty());
        assert!(
            !DetectedCredentialKind::ApiKey
                .badge_label_for(loc)
                .is_empty()
        );
        assert!(!MockHttpMode::Online.label_for(loc).is_empty());
    }

    assert_ne!(
        SessionStatus::Streaming.label_for(Locale::EnUs),
        SessionStatus::Streaming.label_for(Locale::ZhCn)
    );
    assert_ne!(
        DevPanelTab::Inspectors.label_for(Locale::EnUs),
        DevPanelTab::Inspectors.label_for(Locale::ZhCn)
    );
}
