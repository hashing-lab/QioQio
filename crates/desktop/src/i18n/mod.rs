//! Extensible Desktop internationalization (`i18n`) subsystem.
//!
//! Architecture:
//! - [`LanguagePreference`]: user-selected preference persisted to `desktop.toml`
//!   (`system` | `en` | `zh-CN`; extensible by adding future locale variants).
//! - [`Locale`]: resolved concrete locale (`EnUs` | `ZhCn`; future locales only add
//!   a variant + a catalog module implementing [`DesktopCatalog`]).
//! - [`UiText`]: strongly-typed message key enum enforced exhaustively by the compiler
//!   across every catalog so no translation can silently drift or go missing.

mod en_us;
mod zh_cn;

use serde::{Deserialize, Serialize};

/// Concrete resolved UI locale.
/// Adding a new language later (e.g. `JaJp`, `KoKr`) requires only:
/// 1. Adding a variant here and to [`LanguagePreference`]
/// 2. Adding a catalog file implementing [`DesktopCatalog`]
/// 3. Wiring it into [`catalog_for`]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Locale {
    EnUs,
    ZhCn,
}

impl Locale {
    pub const ALL: [Self; 2] = [Self::EnUs, Self::ZhCn];

    /// Canonical BCP-47 tag (consistent with `qioqio-cli` `[ui].language`).
    #[must_use]
    pub const fn tag(self) -> &'static str {
        match self {
            Self::EnUs => "en",
            Self::ZhCn => "zh-CN",
        }
    }

    /// Native language name shown inside language pickers regardless of active locale.
    #[must_use]
    pub const fn native_name(self) -> &'static str {
        match self {
            Self::EnUs => "English",
            Self::ZhCn => "简体中文",
        }
    }

    /// Parses BCP-47 / POSIX locale strings (`en`, `en_US.UTF-8`, `zh`, `zh-CN`, `zh_Hans`, `中文`).
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return None;
        }
        let low = trimmed.to_ascii_lowercase();
        let base = low
            .split('.')
            .next()
            .unwrap_or(&low)
            .split('@')
            .next()
            .unwrap_or(&low);
        if base == "zh"
            || base.starts_with("zh-")
            || base.starts_with("zh_")
            || trimmed == "中文"
            || trimmed == "简体中文"
        {
            return Some(Self::ZhCn);
        }
        if base == "en"
            || base.starts_with("en-")
            || base.starts_with("en_")
            || base == "english"
        {
            return Some(Self::EnUs);
        }
        None
    }
}

/// User language setting persisted in `desktop.toml`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum LanguagePreference {
    #[default]
    #[serde(rename = "system", alias = "auto")]
    System,
    #[serde(rename = "en", alias = "en-US", alias = "en_US")]
    EnUs,
    #[serde(rename = "zh-CN", alias = "zh", alias = "zh_CN")]
    ZhCn,
}

impl LanguagePreference {
    pub const ALL: [Self; 3] = [Self::System, Self::EnUs, Self::ZhCn];

    /// Stable machine key used in `ElementId`s (`set-lang-system`, `set-lang-en`, `set-lang-zh`).
    #[must_use]
    pub const fn id_slug(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::EnUs => "en",
            Self::ZhCn => "zh",
        }
    }

    /// Resolves this preference against the current environment (`QIOQIO_LANG > LC_ALL > LC_MESSAGES > LANG`).
    #[must_use]
    pub fn resolve(self) -> Locale {
        match self {
            Self::EnUs => Locale::EnUs,
            Self::ZhCn => Locale::ZhCn,
            Self::System => detect_system_locale(),
        }
    }

    /// Pure deterministic resolver for unit tests.
    #[must_use]
    pub fn resolve_with_env(
        self,
        qioqio_lang: Option<&str>,
        lc_all: Option<&str>,
        lc_messages: Option<&str>,
        lang: Option<&str>,
    ) -> Locale {
        match self {
            Self::EnUs => Locale::EnUs,
            Self::ZhCn => Locale::ZhCn,
            Self::System => detect_locale_from_env(qioqio_lang, lc_all, lc_messages, lang),
        }
    }
}

#[must_use]
pub fn detect_system_locale() -> Locale {
    detect_locale_from_env(
        std::env::var("QIOQIO_LANG").ok().as_deref(),
        std::env::var("LC_ALL").ok().as_deref(),
        std::env::var("LC_MESSAGES").ok().as_deref(),
        std::env::var("LANG").ok().as_deref(),
    )
}

#[must_use]
pub fn detect_locale_from_env(
    qioqio_lang: Option<&str>,
    lc_all: Option<&str>,
    lc_messages: Option<&str>,
    lang: Option<&str>,
) -> Locale {
    for cand in [qioqio_lang, lc_all, lc_messages, lang].into_iter().flatten() {
        if let Some(loc) = Locale::parse(cand) {
            return loc;
        }
    }
    Locale::EnUs
}

/// Extensible catalog trait for future locales.
pub trait DesktopCatalog: Send + Sync {
    fn locale(&self) -> Locale;
    fn lookup(&self, key: UiText) -> &'static str;
}

static EN_US_CATALOG: en_us::EnUsCatalog = en_us::EnUsCatalog;
static ZH_CN_CATALOG: zh_cn::ZhCnCatalog = zh_cn::ZhCnCatalog;

#[must_use]
pub fn catalog_for(locale: Locale) -> &'static dyn DesktopCatalog {
    match locale {
        Locale::EnUs => &EN_US_CATALOG,
        Locale::ZhCn => &ZH_CN_CATALOG,
    }
}

/// Primary translation helper: returns the localized `&'static str` for `(locale, key)`.
#[must_use]
pub fn t(locale: Locale, key: UiText) -> &'static str {
    catalog_for(locale).lookup(key)
}

/// Strongly-typed UI message keys for QioQio Desktop.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum UiText {
    // Primary modes & navigation
    ModeWorkspace,
    ModeResources,
    ModeIntegrations,
    ModeSettings,

    // Resources sub-tabs
    TabProviders,
    TabModelsRouting,
    TabUsageCost,

    // Integrations sub-tabs
    TabExternalAgents,
    TabSkillsMcp,
    TabRemoteExtensions,

    // Settings sub-tabs
    TabGeneral,
    TabEnvironment,
    TabSecurityAudit,
    TabSystemProxy,

    // Sidebar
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

    // Title bar & chat header
    HeaderApprovals,
    HeaderFiles,
    HeaderDiff,
    HeaderTerminal,
    HeaderDevTools,
    HeaderNewThread,

    // Empty hero & timeline
    HeroGreetingPrefix,
    HeroStarterEnvCheck,
    HeroStarterExplainRepo,
    HeroStarterRunTests,
    HeroStarterReviewDiff,
    HeroStarterOpenProject,
    HeroQuickMockLabel,
    ScrollToBottom,

    // Unified sidebar & global status bar
    SidebarNavProviders,
    SidebarNavAgents,
    BackToWorkspace,
    StatusGwOnline,
    StatusGwOffline,
    StatusDev,

    // Composer & permissions
    ComposerPlaceholder,
    ComposerSend,
    ComposerStop,
    ComposerModelPickerModels,
    ComposerModelPickerReasoning,
    ComposerModelPickerRouting,
    ComposerModelPickerDone,
    ComposerModeAuto,
    ComposerModeAsk,
    ComposerModePlan,
    ComposerModeAutoDesc,
    ComposerModeAskDesc,
    ComposerModePlanDesc,

    // Timeline actions & error banner
    ActionCopy,
    ActionRevert,
    ActionFork,
    ActionRetry,
    ActionAddApiKey,
    ActionSelfCheck,
    ActionDismiss,

    // Agent switch handoff modal
    HandoffTitle,
    HandoffCancel,
    HandoffConfirm,

    // Providers & Accounts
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

    // Settings -> General & Appearance
    SettingsGeneralTitle,
    SettingsGeneralSub,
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
    SettingsCloseQuit,
    SettingsCloseHide,
    SettingsAutoStartLabel,
    SettingsAutoStartDesc,
    SettingsDevToolsLabel,
    SettingsDevToolsDesc,

    // Welcome overlay
    WelcomeTitle,
    WelcomeSub,
    WelcomeAgentsLabel,
    WelcomeReady,
    WelcomeSkip,
    WelcomeStart,

    // Command palette language actions
    PaletteSwitchLangZh,
    PaletteSwitchLangEn,
    PaletteSwitchLangSystem,
    ToastLangSwitched,

    // Phase 4: File Tree, Diff, Dev Panel, ACP Agents, Routing, Usage & Settings
    FileTreeModeName,
    FileTreeModeContent,
    FileTreeSearchPlaceholder,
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
}

#[cfg(test)]
mod tests {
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
        UiText::TabSkillsMcp,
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
}
