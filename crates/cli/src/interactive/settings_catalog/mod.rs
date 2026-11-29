use crate::i18n::{Locale, TextKey, tr};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum SettingScope {
    #[default]
    Session,
    User,
    Project,
}

impl SettingScope {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "session" | "local" | "会话" => Some(Self::Session),
            "user" | "global" | "用户" | "全局" => Some(Self::User),
            "project" | "workspace" | "repo" | "项目" => Some(Self::Project),
            _ => None,
        }
    }

    pub fn code(self) -> &'static str {
        match self {
            Self::Session => "session",
            Self::User => "user",
            Self::Project => "project",
        }
    }

    pub fn label(self, locale: Locale) -> &'static str {
        match self {
            Self::Session => tr(locale, TextKey::ScopeSession),
            Self::User => tr(locale, TextKey::ScopeUser),
            Self::Project => tr(locale, TextKey::ScopeProject),
        }
    }

    pub fn step(self, forward: bool) -> Self {
        match (self, forward) {
            (Self::Session, true) | (Self::Project, false) => Self::User,
            (Self::User, true) | (Self::Session, false) => Self::Project,
            (Self::Project, true) | (Self::User, false) => Self::Session,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum KvCacheImpact {
    Live,
    ResetPrefix,
}

impl KvCacheImpact {
    pub fn badge(self, locale: Locale) -> &'static str {
        match self {
            Self::Live => tr(locale, TextKey::KvBadgeLive),
            Self::ResetPrefix => tr(locale, TextKey::KvBadgeResetPrefix),
        }
    }

    pub fn short_badge(self) -> &'static str {
        match self {
            Self::Live => "🟢 Live",
            Self::ResetPrefix => "🟡 Reset Prefix",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DurabilityBadge {
    Substrate,
    Capability,
    Scaffold,
}

impl DurabilityBadge {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Substrate => "[Substrate]",
            Self::Capability => "[Capability]",
            Self::Scaffold => "[Scaffold]",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SettingsSection {
    General,
    Plugins,
    InfraAndRoles,
}

impl SettingsSection {
    pub fn title(self, locale: Locale) -> &'static str {
        match self {
            Self::General => tr(locale, TextKey::SettingsSecGeneral),
            Self::Plugins => tr(locale, TextKey::SettingsSecPlugins),
            Self::InfraAndRoles => tr(locale, TextKey::SettingsSecInfra),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SettingEntryMeta {
    pub id: &'static str,
    pub aliases: &'static [&'static str],
    pub section: SettingsSection,
    pub title_en: &'static str,
    pub title_zh: &'static str,
    pub desc_en: &'static str,
    pub desc_zh: &'static str,
    pub kv_impact: KvCacheImpact,
    pub durability: Option<DurabilityBadge>,
}

impl SettingEntryMeta {
    pub fn title(&self, locale: Locale) -> &'static str {
        match locale {
            Locale::EnUs => self.title_en,
            Locale::ZhCn => self.title_zh,
        }
    }

    pub fn desc(&self, locale: Locale) -> &'static str {
        match locale {
            Locale::EnUs => self.desc_en,
            Locale::ZhCn => self.desc_zh,
        }
    }
}

mod catalog_data;

pub use catalog_data::*;
