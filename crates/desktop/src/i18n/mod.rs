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

    /// Synchronizes `gpui-kit` built-in widget translations (`Input`, `Tooltip`, etc.) with this locale.
    pub fn sync_gpui_kit(self) {
        gpui_kit::component::set_locale(self.tag());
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

/// Concise inline bilingual selector for UI copy that doesn't require a dedicated [`UiText`] key.
#[inline]
#[must_use]
pub const fn tr(locale: Locale, en: &'static str, zh: &'static str) -> &'static str {
    match locale {
        Locale::EnUs => en,
        Locale::ZhCn => zh,
    }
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

    // Integrations & standalone Capability tabs
    TabExternalAgents,
    TabSkills,
    TabMcp,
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
    ComposerModeFullAccess,
    ComposerModeAsk,
    ComposerModePlan,
    ComposerModeAutoDesc,
    ComposerModeFullAccessDesc,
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

    // Visual-reference alignment & toast controls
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
}

#[cfg(test)]
mod tests;
