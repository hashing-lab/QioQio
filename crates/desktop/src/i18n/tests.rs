use super::*;

const ALL_KEYS: &[UiText] = &[
    UiText::ModeWorkspace,
    UiText::ModeResources,
    UiText::ModeIntegrations,
    UiText::ModeSettings,
    UiText::TabProviders,
    UiText::TabModelsRouting,
    UiText::TabUsageCost,
    UiText::TabExternalAgents,
    UiText::TabSkills,
    UiText::TabMcp,
    UiText::TabRemoteExtensions,
    UiText::TabGeneral,
    UiText::TabEnvironment,
    UiText::TabSecurityAudit,
    UiText::TabSystemProxy,
    UiText::SidebarThreads,
    UiText::SidebarProjects,
    UiText::SidebarNewThread,
    UiText::SidebarAddProject,
    UiText::SidebarSearchPlaceholder,
    UiText::SidebarNoThreads,
    UiText::SidebarNoProjects,
    UiText::SidebarGitTooltip,
    UiText::SidebarThemeTooltip,
    UiText::SidebarSettingsTooltip,
    UiText::HeaderApprovals,
    UiText::HeaderFiles,
    UiText::HeaderDiff,
    UiText::HeaderTerminal,
    UiText::HeaderDevTools,
    UiText::HeaderNewThread,
    UiText::HeroGreetingPrefix,
    UiText::HeroStarterEnvCheck,
    UiText::HeroStarterExplainRepo,
    UiText::HeroStarterRunTests,
    UiText::HeroStarterReviewDiff,
    UiText::HeroStarterOpenProject,
    UiText::HeroQuickMockLabel,
    UiText::ScrollToBottom,
    UiText::SidebarNavProviders,
    UiText::SidebarNavAgents,
    UiText::BackToWorkspace,
    UiText::StatusGwOnline,
    UiText::StatusGwOffline,
    UiText::StatusDev,
    UiText::ComposerPlaceholder,
    UiText::ComposerSend,
    UiText::ComposerStop,
    UiText::ComposerModelPickerModels,
    UiText::ComposerModelPickerReasoning,
    UiText::ComposerModelPickerRouting,
    UiText::ComposerModelPickerDone,
    UiText::ComposerModeAuto,
    UiText::ComposerModeAsk,
    UiText::ComposerModePlan,
    UiText::ComposerModeAutoDesc,
    UiText::ComposerModeAskDesc,
    UiText::ComposerModePlanDesc,
    UiText::ActionCopy,
    UiText::ActionRevert,
    UiText::ActionFork,
    UiText::ActionRetry,
    UiText::ActionAddApiKey,
    UiText::ActionSelfCheck,
    UiText::ActionDismiss,
    UiText::HandoffTitle,
    UiText::HandoffCancel,
    UiText::HandoffConfirm,
    UiText::ProvidersTitle,
    UiText::ProvidersConnectedSub,
    UiText::ProvidersDisconnectedSub,
    UiText::ProvidersStartDaemon,
    UiText::ProvidersScanCredentials,
    UiText::ProvidersScanning,
    UiText::ProvidersRefresh,
    UiText::ProvidersAddProvider,
    UiText::ProvidersDetectedTitle,
    UiText::ProvidersDetectedSub,
    UiText::ProvidersImportAll,
    UiText::ProvidersImportOAuth,
    UiText::ProvidersImportKeychain,
    UiText::ProvidersConnectLocal,
    UiText::ProvidersImported,
    UiText::ProvidersImporting,
    UiText::ProvidersDisplayName,
    UiText::ProvidersBaseUrl,
    UiText::ProvidersProtocol,
    UiText::ProvidersApiKeyOptional,
    UiText::ProvidersApiKeyKeychain,
    UiText::ProvidersCancel,
    UiText::ProvidersCreateAndSave,
    UiText::ProvidersSaving,
    UiText::ProvidersEmptyHint,
    UiText::ProvidersSubscriptionsTitle,
    UiText::ProvidersSubscriptionsSub,
    UiText::ProvidersSubscriptionsEmpty,
    UiText::ProvidersOAuthCodexDevice,
    UiText::ProvidersOAuthCodexBrowser,
    UiText::ProvidersOAuthClaude,
    UiText::ProvidersOAuthCopyUrl,
    UiText::ProvidersOAuthPollDevice,
    UiText::ProvidersOAuthComplete,
    UiText::ProvidersOAuthCompleting,
    UiText::ProvidersSubModels,
    UiText::ProvidersSubRefresh,
    UiText::ProvidersSubRemove,
    UiText::ProvidersLocalProxyTitle,
    UiText::ProvidersLocalProxySub,
    UiText::ProvidersProxyCopyOpenAi,
    UiText::ProvidersProxyCopyAnthropic,
    UiText::ProvidersProxyCopyCurl,
    UiText::ProvidersUnsupportedTitle,
    UiText::ProvidersDisabled,
    UiText::ModalEditProvider,
    UiText::ModalTabApiKey,
    UiText::ModalTabLocalServer,
    UiText::ModalTabOAuth,
    UiText::ModalTestConnection,
    UiText::ModalTesting,
    UiText::ModalProbeLocal,
    UiText::ModalLocalHint,
    UiText::ModalKeyKeepHint,
    UiText::ModalOAuthWizardTitle,
    UiText::ModalScanTitle,
    UiText::ModalReviewAndImport,
    UiText::ModalDeleteTitle,
    UiText::ModalDeleteConfirm,
    UiText::ModalClose,
    UiText::ProvidersEdit,
    UiText::ProvidersDelete,
    UiText::ProvidersTest,
    UiText::SettingsGeneralTitle,
    UiText::SettingsGeneralSub,
    UiText::SettingsThemeSectionTitle,
    UiText::SettingsThemeClassicLight,
    UiText::SettingsThemeClassicNight,
    UiText::SettingsThemeQioQio,
    UiText::SettingsBrandVariantLabel,
    UiText::SettingsBrandVariantDesc,
    UiText::SettingsAutoSaveLabel,
    UiText::SettingsAutoSaveDesc,
    UiText::SettingsThemeSystem,
    UiText::SettingsThemeSystemDesc,
    UiText::SettingsThemeCream,
    UiText::SettingsThemeCreamDesc,
    UiText::SettingsThemeMidnight,
    UiText::SettingsThemeMidnightDesc,
    UiText::SettingsLanguageLabel,
    UiText::SettingsLanguageDesc,
    UiText::SettingsLanguageSystem,
    UiText::SettingsFontSizeLabel,
    UiText::SettingsFontSizeDesc,
    UiText::SettingsCloseBehaviorLabel,
    UiText::SettingsCloseBehaviorDesc,
    UiText::SettingsCompactRowsLabel,
    UiText::SettingsCompactRowsDesc,
    UiText::SettingsAutoCheckpointLabel,
    UiText::SettingsAutoCheckpointDesc,
    UiText::SettingsCloseQuit,
    UiText::SettingsCloseHide,
    UiText::SettingsAutoStartLabel,
    UiText::SettingsAutoStartDesc,
    UiText::SettingsDevToolsLabel,
    UiText::SettingsDevToolsDesc,
    UiText::WelcomeTitle,
    UiText::WelcomeSub,
    UiText::WelcomeAgentsLabel,
    UiText::WelcomeReady,
    UiText::WelcomeSkip,
    UiText::WelcomeStart,
    UiText::PaletteSwitchLangZh,
    UiText::PaletteSwitchLangEn,
    UiText::PaletteSwitchLangSystem,
    UiText::ToastLangSwitched,
    UiText::FileTreeModeName,
    UiText::FileTreeModeContent,
    UiText::FileTreeSearchPlaceholder,
    UiText::FileTreeNoFiles,
    UiText::FileTreeEmptyHint,
    UiText::FileTreeMentionBtn,
    UiText::FileTreePreviewEmpty,
    UiText::FileTreeMatches,
    UiText::DiffEmptyTitle,
    UiText::DiffEmptySub,
    UiText::DiffFilterPlaceholder,
    UiText::DiffRefreshTooltip,
    UiText::DiffCommitBtn,
    UiText::DiffUnified,
    UiText::DiffSplit,
    UiText::DiffStaged,
    UiText::DiffStage,
    UiText::DevQuickMockToggleLabel,
    UiText::DevQuickMockToggleDesc,
    UiText::DevPresetsTitle,
    UiText::DevLoadShowcase,
    UiText::DevResetClean,
    UiText::AcpAgentsTitle,
    UiText::AcpAgentsSub,
    UiText::AcpRescanPath,
    UiText::AcpReprobeModels,
    UiText::AcpModelsReady,
    UiText::AcpActive,
    UiText::AcpUse,
    UiText::RoutingTitle,
    UiText::RoutingSub,
    UiText::UsageTitle,
    UiText::UsageRequests,
    UiText::UsageInputTokens,
    UiText::UsageOutputTokens,
    UiText::UsageErrors,
    UiText::UsageRecentRequests,
    UiText::UsageEmpty,
    UiText::SettingsResetConfig,
    UiText::SettingsRestoreProxy,
    UiText::SettingsOfflineRestore,
    UiText::HeroWelcomeTitle,
    UiText::SidebarGroupActive,
    UiText::SidebarGroupPinned,
    UiText::SidebarGroupRecent,
    UiText::SidebarGroupCompleted,
    UiText::SidebarPinHint,
    UiText::SidebarAllProjects,
    UiText::SidebarManageProjects,
    UiText::ActionBack,
    UiText::SettingsCodeSectionTitle,
    UiText::SettingsCodeThemeLabel,
    UiText::SettingsCodeThemeDesc,
    UiText::SettingsCodeThemeAuto,
    UiText::SettingsCodeFontLabel,
    UiText::SettingsCodeFontSizeLabel,
    UiText::SettingsCodePreviewLabel,
    UiText::ModelPickerAll,
    UiText::ModelPickerFavorites,
    UiText::ModelPickerEmpty,
    UiText::ThinkingEffortLabel,
    UiText::ThinkingEffortDefault,
    UiText::AgentSwitchTitle,
    UiText::AgentSwitchManage,
    UiText::NativeRoutingLabel,
    UiText::StatusServiceOnline,
    UiText::StatusServiceOffline,
    UiText::StatusContextLabel,
    UiText::ProvidersSearchPlaceholder,
    UiText::ToastClearAll,
    UiText::ToastCopyDetail,
    UiText::ToastDismiss,
];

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
