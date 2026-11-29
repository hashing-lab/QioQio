use qioqio_core::ReasoningEffort;
use qioqio_profiles::{ProfileConfig, UserAuxConfig};

use crate::auth::BUILTIN_PROVIDERS;
use crate::i18n::{Locale, TextKey, tr};
pub use crate::interactive::palette_items::{
    build_command_palette_items, build_effort_picker_items, build_file_picker_items,
    build_model_picker_items, build_plugins_palette_items, build_provider_picker_items,
    build_rewind_mode_items, build_rewind_timeline_items, build_session_picker_items,
    build_settings_palette_items,
};
use crate::interactive::settings::{DurabilityBadge, KvCacheImpact, SettingScope, SettingsSection};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PaletteMode {
    CommandPalette,
    SettingsConsole,
    PluginsConsole,
    ModelPicker,
    ProviderPicker,
    EffortPicker,
    FilePicker,
    SessionPicker,
    RewindTimeline,
    HistorySearch,
    OptionPicker,
}

impl PaletteMode {
    pub fn title(self, locale: Locale) -> &'static str {
        match self {
            Self::CommandPalette => tr(locale, TextKey::PaletteTitleCommands),
            Self::SettingsConsole => tr(locale, TextKey::PaletteTitleSettings),
            Self::PluginsConsole => tr(locale, TextKey::PaletteTitlePlugins),
            Self::ModelPicker => tr(locale, TextKey::PaletteTitleModels),
            Self::ProviderPicker => tr(locale, TextKey::PaletteTitleProviders),
            Self::EffortPicker => tr(locale, TextKey::PaletteTitleEffort),
            Self::FilePicker => tr(locale, TextKey::PaletteTitleFiles),
            Self::SessionPicker => tr(locale, TextKey::PaletteTitleSessions),
            Self::RewindTimeline => tr(locale, TextKey::PaletteTitleRewind),
            Self::HistorySearch => tr(locale, TextKey::PaletteTitleHistory),
            Self::OptionPicker => match locale {
                Locale::EnUs => "Select Option",
                Locale::ZhCn => "选择操作",
            },
        }
    }

    pub fn supports_section_tabs(self) -> bool {
        matches!(self, Self::SettingsConsole | Self::PluginsConsole)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PaletteSection {
    Commands,
    General,
    Plugins,
    InfraAndRoles,
    Models,
    Providers,
    Effort,
    Files,
    Sessions,
    Timeline,
    History,
    Options,
}

impl PaletteSection {
    pub fn title(self, locale: Locale) -> &'static str {
        match self {
            Self::Commands => match locale {
                Locale::EnUs => "Commands & Quick Actions",
                Locale::ZhCn => "斜杠命令与快捷切换",
            },
            Self::General => SettingsSection::General.title(locale),
            Self::Plugins => SettingsSection::Plugins.title(locale),
            Self::InfraAndRoles => SettingsSection::InfraAndRoles.title(locale),
            Self::Models => match locale {
                Locale::EnUs => "Models",
                Locale::ZhCn => "模型列表",
            },
            Self::Providers => match locale {
                Locale::EnUs => "Providers",
                Locale::ZhCn => "模型厂商",
            },
            Self::Effort => match locale {
                Locale::EnUs => "Reasoning Effort",
                Locale::ZhCn => "推理深度",
            },
            Self::Files => match locale {
                Locale::EnUs => "Workspace Files",
                Locale::ZhCn => "工作区文件",
            },
            Self::Sessions => match locale {
                Locale::EnUs => "Sessions",
                Locale::ZhCn => "历史会话",
            },
            Self::Timeline => match locale {
                Locale::EnUs => "Timeline",
                Locale::ZhCn => "时间线节点",
            },
            Self::History => match locale {
                Locale::EnUs => "History Search (FTS5)",
                Locale::ZhCn => "历史对话检索 (FTS5)",
            },
            Self::Options => match locale {
                Locale::EnUs => "Options",
                Locale::ZhCn => "可选项",
            },
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PaletteAction {
    SubmitCommand(String),
    OpenMode(PaletteMode),
    ToggleSetting { key: String },
    SelectModel {
        model: String,
        provider: Option<String>,
        import_from_agent: bool,
        available: bool,
    },
    SelectProvider { provider: String },
    SelectEffort { effort: ReasoningEffort },
    SwitchRoleExecutor { role: String, executor: String },
    SelectHistorySession { session_dir: String },
    FocusAgent { target: String },
    SwitchTeam { preset: String },
    Custom(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PaletteItem {
    pub id: String,
    pub section: PaletteSection,
    pub slash_alias: Option<String>,
    pub label_en: String,
    pub label_zh: String,
    pub desc_en: String,
    pub desc_zh: String,
    pub keywords: Vec<String>,
    pub value_display: Option<String>,
    pub kv_impact: Option<KvCacheImpact>,
    pub durability: Option<DurabilityBadge>,
    pub scope: Option<SettingScope>,
    pub action: PaletteAction,
}

impl PaletteItem {
    pub fn label(&self, locale: Locale) -> &str {
        match locale {
            Locale::EnUs => &self.label_en,
            Locale::ZhCn => &self.label_zh,
        }
    }

    pub fn desc(&self, locale: Locale) -> &str {
        match locale {
            Locale::EnUs => &self.desc_en,
            Locale::ZhCn => &self.desc_zh,
        }
    }

    pub fn provider_group(&self) -> Option<&str> {
        match &self.action {
            PaletteAction::SelectModel { provider, .. } => provider.as_deref(),
            _ => None,
        }
    }

    pub fn is_unavailable(&self) -> bool {
        if let PaletteAction::SelectModel { available, .. } = &self.action {
            return !*available;
        }
        self.value_display
            .as_deref()
            .is_some_and(|v| v.contains('✗') || v.contains("no key") || v.contains("missing"))
    }
}

#[derive(Clone, Debug)]
pub struct PaletteState {
    pub mode: PaletteMode,
    pub query: String,
    pub items: Vec<PaletteItem>,
    pub filtered_indices: Vec<usize>,
    pub selected: usize,
    pub scroll_offset: usize,
    pub section_filter: Option<PaletteSection>,
    pub slash_composer_linked: bool,
    pub at_composer_linked: Option<usize>,
    pub scope: SettingScope,
    pub allow_custom_input: bool,
    pub title_override: Option<(String, String)>,
}

impl PaletteState {
    pub fn for_mode(mode: PaletteMode) -> Self {
        let items = match mode {
            PaletteMode::CommandPalette => build_command_palette_items(
                &ProfileConfig::default(),
                &UserAuxConfig::default(),
                SettingScope::Session,
                Locale::EnUs,
            ),
            PaletteMode::SettingsConsole => build_settings_palette_items(
                &ProfileConfig::default(),
                &UserAuxConfig::default(),
                SettingScope::Session,
                Locale::EnUs,
            ),
            PaletteMode::PluginsConsole => build_plugins_palette_items(
                &ProfileConfig::default(),
                SettingScope::Session,
                Locale::EnUs,
            ),
            PaletteMode::ModelPicker => build_model_picker_items(&[], "claude-sonnet-4-5", &[]),
            PaletteMode::ProviderPicker => {
                let mut list = Vec::new();
                for p in BUILTIN_PROVIDERS {
                    list.push(PaletteItem {
                        id: format!("provider:{p}"),
                        section: PaletteSection::Providers,
                        slash_alias: Some(format!("/provider {p}")),
                        label_en: (*p).to_owned(),
                        label_zh: (*p).to_owned(),
                        desc_en: format!("Switch active provider to {p}"),
                        desc_zh: format!("切换当前模型厂商为 {p}"),
                        keywords: vec![(*p).to_owned(), "provider".to_owned(), "厂商".to_owned()],
                        value_display: None,
                        kv_impact: Some(KvCacheImpact::ResetPrefix),
                        durability: None,
                        scope: None,
                        action: PaletteAction::SelectProvider {
                            provider: (*p).to_owned(),
                        },
                    });
                }
                list
            }
            PaletteMode::EffortPicker => build_effort_picker_items(ReasoningEffort::Medium),
            PaletteMode::FilePicker
            | PaletteMode::SessionPicker
            | PaletteMode::RewindTimeline
            | PaletteMode::HistorySearch
            | PaletteMode::OptionPicker => Vec::new(),
        };
        let mut st = Self::with_items(mode, items);
        st.allow_custom_input = mode == PaletteMode::ModelPicker;
        st
    }

    pub fn with_items(mode: PaletteMode, items: Vec<PaletteItem>) -> Self {
        let mut state = Self {
            mode,
            query: String::new(),
            items,
            filtered_indices: Vec::new(),
            selected: 0,
            scroll_offset: 0,
            section_filter: None,
            slash_composer_linked: false,
            at_composer_linked: None,
            scope: SettingScope::Session,
            allow_custom_input: mode == PaletteMode::ModelPicker,
            title_override: None,
        };
        state.refilter();
        state
    }

    pub fn active_title(&self, locale: Locale) -> &str {
        if let Some((en, zh)) = &self.title_override {
            match locale {
                Locale::EnUs => en.as_str(),
                Locale::ZhCn => zh.as_str(),
            }
        } else {
            self.mode.title(locale)
        }
    }

    pub fn set_items(&mut self, items: Vec<PaletteItem>) {
        self.items = items;
        self.refilter();
    }

    pub fn replace_items_preserving_query(&mut self, items: Vec<PaletteItem>) {
        let prev_sel_id = self.selected_item().map(|i| i.id.clone());
        let prev_idx = self.selected;
        self.items = items;
        self.refilter();
        if let Some(id) = prev_sel_id
            && let Some(pos) = self
                .filtered_indices
                .iter()
                .position(|&idx| self.items.get(idx).is_some_and(|it| it.id == id))
        {
            self.selected = pos;
        } else if !self.filtered_indices.is_empty() {
            self.selected = prev_idx.min(self.filtered_indices.len().saturating_sub(1));
        }
        self.clamp_scroll(10);
    }

    pub fn mode(&self) -> PaletteMode {
        self.mode
    }

    pub fn filtered_items(&self) -> Vec<&PaletteItem> {
        self.filtered_indices
            .iter()
            .filter_map(|&idx| self.items.get(idx))
            .collect()
    }

    pub fn selected_item(&self) -> Option<&PaletteItem> {
        self.filtered_indices
            .get(self.selected)
            .and_then(|&idx| self.items.get(idx))
    }

    pub fn set_query(&mut self, query: String) {
        self.query = query;
        self.refilter();
    }

    pub fn push_char(&mut self, ch: char) {
        self.query.push(ch);
        self.refilter();
    }

    pub fn backspace(&mut self) {
        self.query.pop();
        self.refilter();
    }

    pub fn move_up(&mut self) {
        if self.filtered_indices.is_empty() {
            self.selected = 0;
            self.scroll_offset = 0;
            return;
        }
        if self.selected == 0 {
            self.selected = self.filtered_indices.len().saturating_sub(1);
        } else {
            self.selected -= 1;
        }
        self.clamp_scroll(10);
    }

    pub fn move_down(&mut self) {
        if self.filtered_indices.is_empty() {
            self.selected = 0;
            self.scroll_offset = 0;
            return;
        }
        self.selected = (self.selected + 1) % self.filtered_indices.len();
        self.clamp_scroll(10);
    }

    pub fn cycle_section(&mut self) {
        if !self.mode.supports_section_tabs() {
            return;
        }
        self.section_filter = match (self.mode, self.section_filter) {
            (PaletteMode::SettingsConsole, None) => Some(PaletteSection::General),
            (PaletteMode::SettingsConsole, Some(PaletteSection::General)) => {
                Some(PaletteSection::Plugins)
            }
            (PaletteMode::SettingsConsole, Some(PaletteSection::Plugins)) => {
                Some(PaletteSection::InfraAndRoles)
            }
            _ => None,
        };
        self.refilter();
    }

    pub fn clamp_scroll(&mut self, visible_rows: usize) {
        let vis = visible_rows.max(1);
        if self.selected < self.scroll_offset {
            self.scroll_offset = self.selected;
        } else if self.selected >= self.scroll_offset + vis {
            self.scroll_offset = self.selected + 1 - vis;
        }
    }

    pub fn refilter(&mut self) {
        let q = self.query.trim();
        if q.is_empty() {
            self.filtered_indices = self
                .items
                .iter()
                .enumerate()
                .filter(|(_, it)| self.section_filter.is_none_or(|s| it.section == s))
                .map(|(i, _)| i)
                .collect();
        } else {
            let tokens: Vec<String> = q
                .split_whitespace()
                .map(str::to_ascii_lowercase)
                .collect();
            let mut scored: Vec<(i32, usize)> = Vec::new();
            for (idx, item) in self.items.iter().enumerate() {
                if self.section_filter.is_some_and(|s| item.section != s) {
                    continue;
                }
                if let Some(score) = score_palette_item(item, &tokens) {
                    scored.push((score, idx));
                }
            }
            if self.mode == PaletteMode::ModelPicker {
                struct ProviderMatchGroup {
                    has_available: bool,
                    best_score: i32,
                    earliest_idx: usize,
                    matches: Vec<(bool, i32, usize)>,
                }
                let mut groups: std::collections::BTreeMap<&str, ProviderMatchGroup> =
                    std::collections::BTreeMap::new();
                for (score, idx) in scored {
                    let item = &self.items[idx];
                    let prov = item.provider_group().unwrap_or("");
                    let avail = !item.is_unavailable();
                    let entry = groups.entry(prov).or_insert_with(|| ProviderMatchGroup {
                        has_available: false,
                        best_score: i32::MIN,
                        earliest_idx: idx,
                        matches: Vec::new(),
                    });
                    entry.has_available |= avail;
                    entry.best_score = entry.best_score.max(score);
                    entry.earliest_idx = entry.earliest_idx.min(idx);
                    entry.matches.push((avail, score, idx));
                }
                let mut ordered_groups: Vec<ProviderMatchGroup> = groups.into_values().collect();
                ordered_groups.sort_by(|a, b| {
                    b.has_available
                        .cmp(&a.has_available)
                        .then_with(|| b.best_score.cmp(&a.best_score))
                        .then_with(|| a.earliest_idx.cmp(&b.earliest_idx))
                });
                let mut out = Vec::new();
                for mut grp in ordered_groups {
                    grp.matches.sort_by(|a, b| {
                        b.0.cmp(&a.0)
                            .then_with(|| b.1.cmp(&a.1))
                            .then_with(|| a.2.cmp(&b.2))
                    });
                    out.extend(grp.matches.into_iter().map(|(_, _, idx)| idx));
                }
                self.filtered_indices = out;
            } else {
                scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
                self.filtered_indices = scored.into_iter().map(|(_, idx)| idx).collect();
            }
        }

        if self.filtered_indices.is_empty() || self.selected >= self.filtered_indices.len() {
            self.selected = 0;
            self.scroll_offset = 0;
        }
    }
}

fn score_palette_item(item: &PaletteItem, tokens: &[String]) -> Option<i32> {
    let mut total = 0i32;
    let alias_lower = item.slash_alias.as_deref().unwrap_or("").to_ascii_lowercase();
    let id_lower = item.id.to_ascii_lowercase();
    let en_lower = item.label_en.to_ascii_lowercase();
    let zh_lower = item.label_zh.to_ascii_lowercase();
    let desc_en_lower = item.desc_en.to_ascii_lowercase();
    let desc_zh_lower = item.desc_zh.to_ascii_lowercase();

    for tok in tokens {
        let stripped = tok.trim_start_matches('/');
        let mut best: Option<i32> = None;

        if !alias_lower.is_empty() && (alias_lower == *tok || alias_lower.starts_with(tok.as_str())) {
            best = Some(best.unwrap_or(0).max(1000));
        }
        if id_lower == stripped || id_lower.starts_with(stripped) {
            best = Some(best.unwrap_or(0).max(900));
        }
        for field in [&alias_lower, &id_lower, &en_lower, &zh_lower] {
            if !field.is_empty() && (field.contains(tok.as_str()) || (!stripped.is_empty() && field.contains(stripped))) {
                best = Some(best.unwrap_or(0).max(500));
            }
        }
        for field in [&desc_en_lower, &desc_zh_lower] {
            if field.contains(tok.as_str()) || (!stripped.is_empty() && field.contains(stripped)) {
                best = Some(best.unwrap_or(0).max(250));
            }
        }
        for kw in &item.keywords {
            let kw_l = kw.to_ascii_lowercase();
            if kw_l.contains(tok.as_str()) || (!stripped.is_empty() && kw_l.contains(stripped)) {
                best = Some(best.unwrap_or(0).max(300));
            }
        }
        if best.is_none() {
            let needle = if stripped.is_empty() { tok.as_str() } else { stripped };
            if let Some(sub_score) = subsequence_score(&en_lower, needle)
                .or_else(|| subsequence_score(&alias_lower, needle))
                .or_else(|| subsequence_score(&id_lower, needle))
            {
                best = Some(sub_score);
            }
        }
        total += best?;
    }
    Some(total)
}

fn subsequence_score(haystack: &str, needle: &str) -> Option<i32> {
    if needle.is_empty() {
        return Some(0);
    }
    let mut h_chars = haystack.chars();
    let mut gaps = 0i32;
    for nc in needle.chars() {
        let mut found = false;
        for hc in h_chars.by_ref() {
            if hc == nc {
                found = true;
                break;
            }
            gaps += 1;
        }
        if !found {
            return None;
        }
    }
    Some((80 - gaps.min(60)).max(10))
}
