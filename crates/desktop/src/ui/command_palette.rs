use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::{FocusTrapElement as _, TestSupportExt as _};
use gpui_kit::component::input::{Escape, Input, InputState};
use gpui_kit::EntityInputHandler as _;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, ElementId, Entity, FocusHandle, InteractiveElement as _, IntoElement, ParentElement as _,
    PathPromptOptions, ScrollHandle, SharedString, StatefulInteractiveElement as _, Styled as _, Window, div, px,
};

use crate::domain::{PresetId, RightDockTab, SessionStatus, Thread, TimelineItem, ToastLevel};
use crate::i18n::{LanguagePreference, Locale, UiText, t, tr};
use crate::infra::config::DesktopConfig;
use crate::state::{AppState, DesktopStore, PrimaryMode, SettingsTab};
use crate::theme::{DesktopPalette, apply_desktop_theme};
use crate::ui::controls::{
    ControlSize, icon_button,
};
use crate::ui::motion::{self, SessionDotKind};
use crate::ui::sidebar::format_sidebar_age;

/// Opens the native OS folder picker and attaches the selected directory as a workspace project.
pub fn prompt_open_local_folder(app_state: &Entity<AppState>, locale: Locale, cx: &mut App) {
    let prompt_label = tr(locale, "Select project folder", "选择项目文件夹");
    let rx = cx.prompt_for_paths(PathPromptOptions {
        files: false,
        directories: true,
        multiple: false,
        prompt: Some(prompt_label.into()),
    });
    let weak = app_state.downgrade();
    cx.spawn(async move |cx| {
        if let Ok(Ok(Some(paths))) = rx.await
            && let Some(dir) = paths.first()
        {
            let dir = dir.clone();
            let _ = weak.update(cx, |s, cx| {
                s.store.add_project_from_path(&dir);
                s.refresh_live_git_diff(cx);
                cx.notify();
            });
        }
    })
    .detach();
}

#[derive(Clone)]
enum QuickSearchAction {
    NewThread,
    NewStandaloneThread,
    OpenFolder,
    OpenNewProjectModal,
    OpenFeedbackModal,
    CloneGitRepo(String),
    PromptGitCloneUrl,
    OpenModels,
    OpenSkills,
    OpenMcp,
    OpenExtensions,
    OpenSettings,
    OpenModulesSettings,
    OpenFactCloud,
    ToggleFactCloud,
    OpenAssets,
    EnvSelfCheck,
    ToggleDiff,
    ToggleSummaryPanel,
    FoldSummaryToPill,
    ManageSchedules,
    ToggleTerminal,
    ToggleBlackboard,
    ToggleEventTree,
    ToggleTheme,
    SwitchLang(LanguagePreference),
    OpenWelcome,
    ToggleDevPanel,
    SelectThread(String),
    SelectProject(String),
    ApplyPreset(PresetId),
}

#[derive(Clone, Copy, Eq, Ord, PartialEq, PartialOrd)]
enum QuickSearchSection {
    Actions,
    Chats,
    Projects,
}

#[derive(Clone)]
enum RowLeading {
    Icon(LucideIcon),
    ThreadStatus {
        status: SessionStatus,
        unread: bool,
        project: Option<SharedString>,
    },
}

#[derive(Clone)]
struct QuickSearchEntry {
    id: String,
    section: QuickSearchSection,
    leading: RowLeading,
    title: SharedString,
    trailing: Option<SharedString>,
    trailing_is_shortcut: bool,
    action: QuickSearchAction,
}

fn looks_like_git_target(raw: &str) -> bool {
    let trimmed = raw.trim();
    trimmed.starts_with("http://")
        || trimmed.starts_with("https://")
        || trimmed.starts_with("git@")
        || (trimmed.contains('/') && !trimmed.contains(' ') && trimmed.len() >= 3)
}

fn thread_matches_query(
    store: &DesktopStore,
    thread: &Thread,
    project_name: &str,
    query: &str,
) -> bool {
    if query.is_empty() {
        return true;
    }
    if thread.title.to_ascii_lowercase().contains(query)
        || thread.display_title(store.active_locale()).to_ascii_lowercase().contains(query)
        || project_name.to_ascii_lowercase().contains(query)
        || store
            .thread_agent_backend(&thread.id)
            .display_name()
            .to_ascii_lowercase()
            .contains(query)
        || thread
            .workspace_strategy
            .short_badge()
            .to_ascii_lowercase()
            .contains(query)
    {
        return true;
    }
    store.timelines.get(&thread.id).is_some_and(|items| {
        items.iter().rev().take(16).any(|item| match item {
            TimelineItem::UserMessage { text, .. } => text.to_ascii_lowercase().contains(query),
            TimelineItem::AssistantTurn { markdown, .. } => {
                markdown.to_ascii_lowercase().contains(query)
            }
            _ => false,
        })
    })
}

fn build_quick_search_entries(store: &DesktopStore) -> Vec<QuickSearchEntry> {
    let locale = store.active_locale();
    let raw_query = store.command_palette_query.trim();
    let query = raw_query.to_ascii_lowercase();
    let mod_key = if cfg!(target_os = "macos") {
        "⌘"
    } else {
        "Ctrl+"
    };

    let mut entries: Vec<QuickSearchEntry> = Vec::new();

    // 1. Quick Actions — keep `act-new-thread` (index 0) and `src-local` (index 1) first, expanded dynamically on search
    let has_live_git_target = !query.is_empty() && looks_like_git_target(raw_query);
    if has_live_git_target {
        entries.push(QuickSearchEntry {
            id: "src-git-url".to_owned(),
            section: QuickSearchSection::Actions,
            leading: RowLeading::Icon(LucideIcon::Link),
            title: format!(
                "{}: {raw_query}",
                tr(locale, "Clone Git repo", "克隆 Git 仓库")
            )
            .into(),
            trailing: None,
            trailing_is_shortcut: false,
            action: QuickSearchAction::CloneGitRepo(raw_query.to_owned()),
        });
    }

    let mut action_candidates: Vec<(QuickSearchEntry, &'static str, bool)> = vec![
        (
            QuickSearchEntry {
                id: "act-new-thread".to_owned(),
                section: QuickSearchSection::Actions,
                leading: RowLeading::Icon(LucideIcon::SquarePen),
                title: tr(locale, "New thread", "新对话").into(),
                trailing: Some(format!("{mod_key}N").into()),
                trailing_is_shortcut: true,
                action: QuickSearchAction::NewThread,
            },
            "new thread chat conversation 新对话 新聊天",
            true,
        ),
        (
            QuickSearchEntry {
                id: "src-local".to_owned(),
                section: QuickSearchSection::Actions,
                leading: RowLeading::Icon(LucideIcon::FolderOpen),
                title: tr(locale, "Open folder", "打开文件夹").into(),
                trailing: Some(format!("{mod_key}O").into()),
                trailing_is_shortcut: true,
                action: QuickSearchAction::OpenFolder,
            },
            "open folder project add local directory 打开文件夹 添加项目 本地目录",
            true,
        ),
        (
            QuickSearchEntry {
                id: "act-new-standalone-thread".to_owned(),
                section: QuickSearchSection::Actions,
                leading: RowLeading::Icon(LucideIcon::MessageSquare),
                title: tr(locale, "New general chat", "新建普通对话").into(),
                trailing: Some(tr(locale, "Clean dir", "独立目录").into()),
                trailing_is_shortcut: false,
                action: QuickSearchAction::NewStandaloneThread,
            },
            "general standalone scratch no project chat 普通对话 普通会话 独立目录 无项目",
            true,
        ),
        (
            QuickSearchEntry {
                id: "src-new".to_owned(),
                section: QuickSearchSection::Actions,
                leading: RowLeading::Icon(LucideIcon::FolderPlus),
                title: tr(locale, "Create project", "创建项目").into(),
                trailing: None,
                trailing_is_shortcut: false,
                action: QuickSearchAction::OpenNewProjectModal,
            },
            "new create project workspace 新建项目 创建项目",
            false,
        ),
    ];
    if !has_live_git_target {
        action_candidates.push((
            QuickSearchEntry {
                id: "src-git-url".to_owned(),
                section: QuickSearchSection::Actions,
                leading: RowLeading::Icon(LucideIcon::Link),
                title: tr(locale, "Clone Git repo", "克隆 Git 仓库").into(),
                trailing: Some(
                    tr(locale, "Paste URL or owner/repo", "粘贴 URL 或 owner/repo").into(),
                ),
                trailing_is_shortcut: false,
                action: QuickSearchAction::PromptGitCloneUrl,
            },
            "clone git url github repo 克隆仓库",
            false,
        ));
    }
    action_candidates.extend([
        (
            QuickSearchEntry {
                id: "act-models".to_owned(),
                section: QuickSearchSection::Actions,
                leading: RowLeading::Icon(LucideIcon::Layers),
                title: t(locale, UiText::SidebarNavProviders).into(),
                trailing: None,
                trailing_is_shortcut: false,
                action: QuickSearchAction::OpenModels,
            },
            "models providers api key 模型 供应商",
            false,
        ),
        (
            QuickSearchEntry {
                id: "act-skills".to_owned(),
                section: QuickSearchSection::Actions,
                leading: RowLeading::Icon(LucideIcon::Sparkles),
                title: t(locale, UiText::TabSkills).into(),
                trailing: None,
                trailing_is_shortcut: false,
                action: QuickSearchAction::OpenSkills,
            },
            "skill skills skill.md playbook local gateway 技能",
            false,
        ),
        (
            QuickSearchEntry {
                id: "act-mcp".to_owned(),
                section: QuickSearchSection::Actions,
                leading: RowLeading::Icon(LucideIcon::Puzzle),
                title: t(locale, UiText::TabMcp).into(),
                trailing: None,
                trailing_is_shortcut: false,
                action: QuickSearchAction::OpenMcp,
            },
            "mcp server servers model context protocol 服务器",
            false,
        ),
        (
            QuickSearchEntry {
                id: "act-extensions".to_owned(),
                section: QuickSearchSection::Actions,
                leading: RowLeading::Icon(LucideIcon::Blocks),
                title: t(locale, UiText::SidebarNavAgents).into(),
                trailing: None,
                trailing_is_shortcut: false,
                action: QuickSearchAction::OpenExtensions,
            },
            "extensions agents acp browser endpoints 扩展 智能体 浏览器 端点",
            false,
        ),
        (
            QuickSearchEntry {
                id: "act-feedback".to_owned(),
                section: QuickSearchSection::Actions,
                leading: RowLeading::Icon(LucideIcon::MessageSquare),
                title: tr(locale, "Send feedback", "发送反馈").into(),
                trailing: Some("/feedback".into()),
                trailing_is_shortcut: true,
                action: QuickSearchAction::OpenFeedbackModal,
            },
            "feedback bug feature report screenshot 反馈 建议 报错 截图",
            true,
        ),
        (
            QuickSearchEntry {
                id: "act-settings".to_owned(),
                section: QuickSearchSection::Actions,
                leading: RowLeading::Icon(LucideIcon::Settings),
                title: t(locale, UiText::ModeSettings).into(),
                trailing: Some(format!("{mod_key},").into()),
                trailing_is_shortcut: true,
                action: QuickSearchAction::OpenSettings,
            },
            "settings preferences config 设置 偏好",
            false,
        ),
        (
            QuickSearchEntry {
                id: "act-modules-settings".to_owned(),
                section: QuickSearchSection::Actions,
                leading: RowLeading::Icon(LucideIcon::Blocks),
                title: tr(locale, "Hot-Plug Modules (M01–M16)", "热插拔模块配置 (M01–M16)").into(),
                trailing: None,
                trailing_is_shortcut: false,
                action: QuickSearchAction::OpenModulesSettings,
            },
            "modules plugins hot-plug m01 m16 模块 插件 热插拔 开关",
            false,
        ),
        (
            QuickSearchEntry {
                id: "act-diff".to_owned(),
                section: QuickSearchSection::Actions,
                leading: RowLeading::Icon(LucideIcon::Diff),
                title: tr(locale, "Toggle diff panel", "切换变更面板").into(),
                trailing: Some(format!("{mod_key}D").into()),
                trailing_is_shortcut: true,
                action: QuickSearchAction::ToggleDiff,
            },
            "diff git changes review 差异 变更",
            false,
        ),
        (
            QuickSearchEntry {
                id: "act-summary-toggle".to_owned(),
                section: QuickSearchSection::Actions,
                leading: RowLeading::Icon(LucideIcon::ListTodo),
                title: tr(locale, "Toggle summary panel", "显示 / 隐藏摘要面板").into(),
                trailing: Some(format!("{mod_key}⇧S").into()),
                trailing_is_shortcut: true,
                action: QuickSearchAction::ToggleSummaryPanel,
            },
            "summary panel diff task milestone 摘要 面板 任务 里程碑",
            false,
        ),
        (
            QuickSearchEntry {
                id: "act-summary-pill".to_owned(),
                section: QuickSearchSection::Actions,
                leading: RowLeading::Icon(LucideIcon::ChevronsDownUp),
                title: tr(locale, "Collapse summary to pill", "折叠摘要面板为胶囊").into(),
                trailing: None,
                trailing_is_shortcut: false,
                action: QuickSearchAction::FoldSummaryToPill,
            },
            "summary pill collapse capsule 摘要 胶囊 折叠",
            false,
        ),
        (
            QuickSearchEntry {
                id: "act-schedules".to_owned(),
                section: QuickSearchSection::Actions,
                leading: RowLeading::Icon(LucideIcon::CalendarClock),
                title: tr(locale, "Manage schedules", "管理定时任务").into(),
                trailing: None,
                trailing_is_shortcut: false,
                action: QuickSearchAction::ManageSchedules,
            },
            "schedule cron timer interval automation 定时 计划 任务 排程",
            false,
        ),
        (
            QuickSearchEntry {
                id: "act-term".to_owned(),
                section: QuickSearchSection::Actions,
                leading: RowLeading::Icon(LucideIcon::Terminal),
                title: tr(locale, "Toggle terminal", "切换终端").into(),
                trailing: Some(format!("{mod_key}J").into()),
                trailing_is_shortcut: true,
                action: QuickSearchAction::ToggleTerminal,
            },
            "terminal shell pty 终端",
            false,
        ),
        (
            QuickSearchEntry {
                id: "act-blackboard".to_owned(),
                section: QuickSearchSection::Actions,
                leading: RowLeading::Icon(LucideIcon::Database),
                title: tr(locale, "Toggle blackboard", "切换共享黑板").into(),
                trailing: None,
                trailing_is_shortcut: false,
                action: QuickSearchAction::ToggleBlackboard,
            },
            "blackboard m04 ledger frontier dag matrix 黑板 账本 矩阵 因果",
            false,
        ),
        (
            QuickSearchEntry {
                id: "act-fact-cloud-dock".to_owned(),
                section: QuickSearchSection::Actions,
                leading: RowLeading::Icon(LucideIcon::Globe),
                title: tr(locale, "Toggle Fact Cloud panel", "切换右侧事实云面板").into(),
                trailing: None,
                trailing_is_shortcut: false,
                action: QuickSearchAction::ToggleFactCloud,
            },
            "fact cloud m15 dock tab panel 事实云 右侧面板 知识图谱 关系图",
            false,
        ),
        (
            QuickSearchEntry {
                id: "act-fact-cloud".to_owned(),
                section: QuickSearchSection::Actions,
                leading: RowLeading::Icon(LucideIcon::Globe),
                title: tr(locale, "Open Fact Cloud Explorer (M15)", "打开本地事实云工作台 (M15)").into(),
                trailing: None,
                trailing_is_shortcut: false,
                action: QuickSearchAction::OpenFactCloud,
            },
            "fact cloud m15 openfact knowledge graph 事实云 知识图谱 关系图 工作台",
            false,
        ),
        (
            QuickSearchEntry {
                id: "act-assets".to_owned(),
                section: QuickSearchSection::Actions,
                leading: RowLeading::Icon(LucideIcon::Layers),
                title: tr(locale, "Assets", "资产").into(),
                trailing: None,
                trailing_is_shortcut: false,
                action: QuickSearchAction::OpenAssets,
            },
            "assets files images documents blobs secret promote 资产 文件 图片 文档",
            false,
        ),
        (
            QuickSearchEntry {
                id: "act-tree".to_owned(),
                section: QuickSearchSection::Actions,
                leading: RowLeading::Icon(LucideIcon::GitBranch),
                title: tr(locale, "Toggle event tree", "切换事件树").into(),
                trailing: None,
                trailing_is_shortcut: false,
                action: QuickSearchAction::ToggleEventTree,
            },
            "event tree rewind 事件树 回溯",
            false,
        ),
        (
            QuickSearchEntry {
                id: "act-env-check".to_owned(),
                section: QuickSearchSection::Actions,
                leading: RowLeading::Icon(LucideIcon::Activity),
                title: tr(locale, "Environment self-check", "环境自检与修复").into(),
                trailing: None,
                trailing_is_shortcut: false,
                action: QuickSearchAction::EnvSelfCheck,
            },
            "environment doctor check repair 环境 自检 修复",
            false,
        ),
        (
            QuickSearchEntry {
                id: "act-theme".to_owned(),
                section: QuickSearchSection::Actions,
                leading: RowLeading::Icon(LucideIcon::Sun),
                title: tr(locale, "Switch light / dark theme", "切换浅色 / 深色主题").into(),
                trailing: None,
                trailing_is_shortcut: false,
                action: QuickSearchAction::ToggleTheme,
            },
            "theme light dark cream midnight 主题 浅色 深色",
            false,
        ),
        (
            QuickSearchEntry {
                id: "act-lang-zh".to_owned(),
                section: QuickSearchSection::Actions,
                leading: RowLeading::Icon(LucideIcon::Globe),
                title: t(locale, UiText::PaletteSwitchLangZh).into(),
                trailing: None,
                trailing_is_shortcut: false,
                action: QuickSearchAction::SwitchLang(LanguagePreference::ZhCn),
            },
            "chinese zh 中文 语言",
            false,
        ),
        (
            QuickSearchEntry {
                id: "act-lang-en".to_owned(),
                section: QuickSearchSection::Actions,
                leading: RowLeading::Icon(LucideIcon::Globe),
                title: t(locale, UiText::PaletteSwitchLangEn).into(),
                trailing: None,
                trailing_is_shortcut: false,
                action: QuickSearchAction::SwitchLang(LanguagePreference::EnUs),
            },
            "english en 英文 语言",
            false,
        ),
        (
            QuickSearchEntry {
                id: "act-welcome".to_owned(),
                section: QuickSearchSection::Actions,
                leading: RowLeading::Icon(LucideIcon::Sparkles),
                title: tr(locale, "Welcome & setup", "欢迎页与初始配置").into(),
                trailing: None,
                trailing_is_shortcut: false,
                action: QuickSearchAction::OpenWelcome,
            },
            "welcome onboarding setup 欢迎 引导",
            false,
        ),
    ]);

    if DesktopConfig::dev_mock_enabled() || store.is_dev_mode() {
        action_candidates.push((
            QuickSearchEntry {
                id: "act-dev".to_owned(),
                section: QuickSearchSection::Actions,
                leading: RowLeading::Icon(LucideIcon::Bug),
                title: tr(locale, "Toggle developer panel", "切换开发者面板").into(),
                trailing: None,
                trailing_is_shortcut: false,
                action: QuickSearchAction::ToggleDevPanel,
            },
            "dev developer debug panel mock 开发者 调试",
            false,
        ));
    }

    for (entry, keywords, show_by_default) in action_candidates {
        if query.is_empty() {
            if show_by_default {
                entries.push(entry);
            }
        } else {
            let duplicate_clone =
                entry.id == "src-git-url" && entries.iter().any(|e| e.id == "src-git-url");
            if !duplicate_clone
                && (entry.title.to_ascii_lowercase().contains(&query)
                    || keywords.to_ascii_lowercase().contains(&query))
            {
                entries.push(entry);
            }
        }
    }

    // 2. Chats / Threads — recent first, project shown immediately under the title.
    // Empty query lists active (non-archived) chats; typing a query also surfaces archived chats.
    let mut matching_threads: Vec<(&Thread, String)> = store
        .threads
        .iter()
        .filter(|thread| !thread.archived || !query.is_empty())
        .filter_map(|thread| {
            let proj_name = store
                .projects
                .iter()
                .find(|p| p.id == thread.project_id)
                .map(|p| p.name.clone())
                .unwrap_or_default();
            thread_matches_query(store, thread, &proj_name, &query).then_some((thread, proj_name))
        })
        .collect();
    matching_threads.sort_by(|(a, _), (b, _)| {
        a.archived
            .cmp(&b.archived)
            .then_with(|| b.last_activity_ms.cmp(&a.last_activity_ms))
    });

    for (thread, proj_name) in matching_threads.into_iter().take(30) {
        let backend = store.thread_agent_backend(&thread.id).short_label();
        let age = format_sidebar_age(thread.last_activity_ms, &thread.updated_at, locale);
        let trailing = if thread.archived {
            format!("{} · {backend} · {age}", tr(locale, "Archived", "已归档"))
        } else {
            format!("{backend} · {age}")
        };
        entries.push(QuickSearchEntry {
            id: format!("cp-th-{}", thread.id),
            section: QuickSearchSection::Chats,
            leading: RowLeading::ThreadStatus {
                status: thread.status,
                unread: thread.unread,
                project: (!proj_name.is_empty()).then(|| proj_name.into()),
            },
            title: thread.display_title(locale).to_owned().into(),
            trailing: Some(trailing.into()),
            trailing_is_shortcut: false,
            action: QuickSearchAction::SelectThread(thread.id.clone()),
        });
    }

    // 3. Matching Projects (shown when typing a query)
    if !query.is_empty() {
        for proj in store.user_projects() {
            if proj.name.to_ascii_lowercase().contains(&query)
                || proj.root_path.to_ascii_lowercase().contains(&query)
            {
                let count = store
                    .threads
                    .iter()
                    .filter(|t| t.project_id == proj.id)
                    .count();
                entries.push(QuickSearchEntry {
                    id: format!("cp-proj-{}", proj.id),
                    section: QuickSearchSection::Projects,
                    leading: RowLeading::Icon(LucideIcon::Folder),
                    title: proj.name.clone().into(),
                    trailing: Some(
                        match locale {
                            Locale::EnUs => format!("{count} chats"),
                            Locale::ZhCn => format!("{count} 条对话"),
                        }
                        .into(),
                    ),
                    trailing_is_shortcut: false,
                    action: QuickSearchAction::SelectProject(proj.id.clone()),
                });
            }
        }

        if DesktopConfig::dev_mock_enabled() {
            for preset in PresetId::ALL {
                if preset.title().to_ascii_lowercase().contains(&query)
                    || preset
                        .title_for(locale)
                        .to_ascii_lowercase()
                        .contains(&query)
                {
                    entries.push(QuickSearchEntry {
                        id: format!("cp-pre-{preset:?}"),
                        section: QuickSearchSection::Actions,
                        leading: RowLeading::Icon(LucideIcon::SlidersHorizontal),
                        title: preset.title_for(locale).into(),
                        trailing: Some(tr(locale, "Preset", "预设").into()),
                        trailing_is_shortcut: false,
                        action: QuickSearchAction::ApplyPreset(preset),
                    });
                }
            }
        }
    }

    // Keep visual order identical to the order used by Up/Down and Enter,
    // including optional developer actions appended after the project matches.
    entries.sort_by_key(|entry| entry.section);
    entries
}

fn execute_quick_search_action(
    app_state: &Entity<AppState>,
    action: QuickSearchAction,
    timeline_scroll_y: f32,
    cx: &mut App,
) {
    match action {
        QuickSearchAction::NewThread => {
            app_state.update(cx, |s, cx| {
                s.store.close_quick_search();
                s.store.primary_mode = PrimaryMode::Workspace;
                let scope_proj = s.store.sidebar_project_filter.clone();
                s.store.create_thread(scope_proj, None);
                s.probe_acp_models_for_backend(s.store.active_agent_backend, false, cx);
                cx.notify();
            });
        }
        QuickSearchAction::NewStandaloneThread => {
            app_state.update(cx, |s, cx| {
                s.store.close_quick_search();
                s.store.create_standalone_thread();
                s.probe_acp_models_for_backend(s.store.active_agent_backend, false, cx);
                cx.notify();
            });
        }
        QuickSearchAction::OpenFolder => {
            let locale = app_state.read(cx).store.active_locale();
            app_state.update(cx, |s, cx| {
                s.store.close_quick_search();
                cx.notify();
            });
            prompt_open_local_folder(app_state, locale, cx);
        }
        QuickSearchAction::OpenNewProjectModal => {
            app_state.update(cx, |s, cx| {
                s.store.close_quick_search();
                s.store.new_project_modal = crate::state::NewProjectModalState {
                    open: true,
                    source_location: crate::domain::ExecutionLocationKind::Local,
                    source_folder: None,
                    remote_host: None,
                    error: None,
                };
                cx.notify();
            });
        }
        QuickSearchAction::OpenFeedbackModal => {
            app_state.update(cx, |s, cx| {
                s.store.open_feedback_modal(None);
                cx.notify();
            });
        }
        QuickSearchAction::CloneGitRepo(raw) => {
            app_state.update(cx, |s, cx| {
                s.store.close_quick_search();
                s.clone_git_repo_live(raw, cx);
                cx.notify();
            });
        }
        QuickSearchAction::PromptGitCloneUrl => {
            app_state.update(cx, |s, cx| {
                let locale = s.store.active_locale();
                s.store.close_quick_search();
                s.store.push_toast(
                    ToastLevel::Info,
                    tr(locale, "Paste a Git URL to clone", "请粘贴 Git URL 后克隆"),
                    Some(
                        tr(
                            locale,
                            "Paste https://..., git@..., or owner/repo directly into Quick Search to clone it.",
                            "在快捷搜索中直接粘贴 https://...、git@... 或 owner/repo 即可克隆仓库。",
                        )
                        .to_owned(),
                    ),
                );
                cx.notify();
            });
        }
        QuickSearchAction::OpenModels => {
            app_state.update(cx, |s, cx| {
                s.store.close_quick_search();
                s.store
                    .navigate_to_settings_tab(SettingsTab::ModelProviders, timeline_scroll_y, false);
                s.scan_local_credentials(cx);
                if s.store.http_client.gateway_config().is_some() {
                    s.refresh_gateway_providers(cx);
                    s.refresh_gateway_control(cx);
                }
                cx.notify();
            });
        }
        QuickSearchAction::OpenSkills => {
            app_state.update(cx, |s, cx| {
                s.store.close_quick_search();
                s.store
                    .navigate_to_settings_tab(SettingsTab::Skills, timeline_scroll_y, false);
                s.store.refresh_local_skills();
                if s.store.http_client.gateway_config().is_some() {
                    s.refresh_gateway_integrations(cx);
                }
                cx.notify();
            });
        }
        QuickSearchAction::OpenMcp => {
            app_state.update(cx, |s, cx| {
                s.store.close_quick_search();
                s.store
                    .navigate_to_settings_tab(SettingsTab::Mcp, timeline_scroll_y, false);
                if s.store.http_client.gateway_config().is_some() {
                    s.refresh_gateway_integrations(cx);
                }
                cx.notify();
            });
        }
        QuickSearchAction::OpenExtensions => {
            app_state.update(cx, |s, cx| {
                s.store.close_quick_search();
                s.store
                    .navigate_to_settings_tab(SettingsTab::Extensions, timeline_scroll_y, false);
                if s.store.http_client.gateway_config().is_some() {
                    s.refresh_gateway_integrations(cx);
                }
                cx.notify();
            });
        }
        QuickSearchAction::OpenSettings => {
            app_state.update(cx, |s, cx| {
                s.store.close_quick_search();
                s.store
                    .navigate_to_mode(PrimaryMode::Settings, timeline_scroll_y, false);
                cx.notify();
            });
        }
        QuickSearchAction::OpenModulesSettings => {
            app_state.update(cx, |s, cx| {
                s.store.close_quick_search();
                s.store.settings_tab = SettingsTab::Modules;
                s.store.navigate_to_mode(PrimaryMode::Settings, timeline_scroll_y, false);
                cx.notify();
            });
        }
        QuickSearchAction::OpenFactCloud => {
            app_state.update(cx, |s, cx| {
                s.store.close_quick_search();
                s.open_fact_cloud_explorer_live(timeline_scroll_y, cx);
                cx.notify();
            });
        }
        QuickSearchAction::ToggleFactCloud => {
            app_state.update(cx, |s, cx| {
                s.store.close_quick_search();
                s.store.primary_mode = PrimaryMode::Workspace;
                s.store.toggle_right_dock(RightDockTab::FactCloud);
                if s.store.right_dock_open && s.store.right_dock_tab == RightDockTab::FactCloud {
                    s.refresh_fact_cloud_live(cx);
                }
                cx.notify();
            });
        }
        QuickSearchAction::OpenAssets => {
            app_state.update(cx, |s, cx| {
                s.store.close_quick_search();
                s.store.open_assets_explorer(timeline_scroll_y);
                cx.notify();
            });
        }
        QuickSearchAction::EnvSelfCheck => {
            app_state.update(cx, |s, cx| {
                s.store.close_quick_search();
                s.store
                    .navigate_to_settings_tab(SettingsTab::Environment, timeline_scroll_y, false);
                s.refresh_env_self_check(cx);
                cx.notify();
            });
        }
        QuickSearchAction::ToggleDiff => {
            app_state.update(cx, |s, cx| {
                s.store.close_quick_search();
                s.store.primary_mode = PrimaryMode::Workspace;
                s.store.toggle_right_dock(RightDockTab::Diff);
                if s.store.right_dock_open && s.store.right_dock_tab == RightDockTab::Diff {
                    s.refresh_live_git_diff(cx);
                }
                cx.notify();
            });
        }
        QuickSearchAction::ToggleSummaryPanel => {
            app_state.update(cx, |s, cx| {
                s.store.close_quick_search();
                s.store.primary_mode = PrimaryMode::Workspace;
                s.store.toggle_summary_panel_visibility();
                cx.notify();
            });
        }
        QuickSearchAction::FoldSummaryToPill => {
            app_state.update(cx, |s, cx| {
                s.store.close_quick_search();
                s.store.primary_mode = PrimaryMode::Workspace;
                s.store.toggle_summary_pill();
                cx.notify();
            });
        }
        QuickSearchAction::ManageSchedules => {
            app_state.update(cx, |s, cx| {
                s.store.close_quick_search();
                s.store.open_schedules_page();
                s.refresh_schedules_from_daemon(cx);
                cx.notify();
            });
        }
        QuickSearchAction::ToggleTerminal => {
            app_state.update(cx, |s, cx| {
                s.store.close_quick_search();
                s.store.primary_mode = PrimaryMode::Workspace;
                s.store.terminal_open = !s.store.terminal_open;
                if s.store.terminal_open {
                    s.ensure_active_terminal_pty(cx);
                }
                cx.notify();
            });
        }
        QuickSearchAction::ToggleBlackboard => {
            app_state.update(cx, |s, cx| {
                s.store.close_quick_search();
                s.store.primary_mode = PrimaryMode::Workspace;
                s.store.toggle_right_dock(RightDockTab::Blackboard);
                if s.store.right_dock_open && s.store.right_dock_tab == RightDockTab::Blackboard {
                    s.refresh_local_blackboard(cx);
                }
                cx.notify();
            });
        }
        QuickSearchAction::ToggleEventTree => {
            app_state.update(cx, |s, cx| {
                s.store.close_quick_search();
                s.store.primary_mode = PrimaryMode::Workspace;
                s.store.toggle_right_dock(RightDockTab::SessionTree);
                if s.store.right_dock_open && s.store.right_dock_tab == RightDockTab::SessionTree {
                    s.refresh_local_blackboard(cx);
                }
                cx.notify();
            });
        }
        QuickSearchAction::ToggleTheme => {
            let next = app_state.update(cx, |s, cx| {
                s.store.toggle_theme();
                s.store.close_quick_search();
                let m = s.store.config.theme_mode;
                cx.notify();
                m
            });
            apply_desktop_theme(next, cx);
        }
        QuickSearchAction::SwitchLang(pref) => {
            app_state.update(cx, |s, cx| {
                s.store.set_language(pref);
                s.store.close_quick_search();
                cx.notify();
            });
        }
        QuickSearchAction::OpenWelcome => {
            app_state.update(cx, |s, cx| {
                s.store.onboarding_open = true;
                s.store.close_quick_search();
                cx.notify();
            });
        }
        QuickSearchAction::ToggleDevPanel => {
            app_state.update(cx, |s, cx| {
                s.store.close_quick_search();
                s.store.primary_mode = PrimaryMode::Workspace;
                s.store.toggle_right_dock(RightDockTab::DevPanel);
                if s.store.right_dock_open && s.store.right_dock_tab == RightDockTab::DevPanel {
                    s.store.refresh_db_stats();
                }
                cx.notify();
            });
        }
        QuickSearchAction::SelectThread(tid) => {
            app_state.update(cx, |s, cx| {
                s.store.close_quick_search();
                s.store.primary_mode = PrimaryMode::Workspace;
                if let Some((proj_id, is_archived)) = s
                    .store
                    .threads
                    .iter()
                    .find(|t| t.id == tid)
                    .map(|t| (t.project_id.clone(), t.archived))
                {
                    if let Some(ref active_filter) = s.store.sidebar_project_filter
                        && active_filter != &proj_id
                    {
                        s.store.sidebar_project_filter = None;
                    }
                    if is_archived {
                        s.store.archived_group_open = true;
                    } else if let Some(p) = s.store.projects.iter_mut().find(|p| p.id == proj_id) {
                        p.collapsed = false;
                    }
                }
                s.store.select_thread(&tid);
                if s.store.remote_ssh_target_for_thread(&tid).is_some() {
                    s.refresh_live_git_diff(cx);
                }
                cx.notify();
            });
        }
        QuickSearchAction::SelectProject(pid) => {
            app_state.update(cx, |s, cx| {
                s.store.close_quick_search();
                s.store.primary_mode = PrimaryMode::Workspace;
                s.store.sidebar_project_filter = Some(pid);
                cx.notify();
            });
        }
        QuickSearchAction::ApplyPreset(preset) => {
            app_state.update(cx, |s, cx| {
                s.store.apply_preset(preset);
                s.store.close_quick_search();
                cx.notify();
            });
        }
    }
}

/// Moves the keyboard selection inside the open Quick Search modal by `delta` (`-1` or `+1`).
pub fn move_quick_search_selection(
    app_state: &Entity<AppState>,
    scroll: &ScrollHandle,
    delta: isize,
    cx: &mut App,
) {
    let entries = build_quick_search_entries(&app_state.read(cx).store);
    let count = entries.len();
    if count == 0 {
        return;
    }
    app_state.update(cx, |s, cx| {
        let cur = s.store.command_palette_selected.min(count - 1) as isize;
        let next = (cur + delta).rem_euclid(count as isize) as usize;
        s.store.command_palette_selected = next;
        // The results container's direct children are rows and section headers.
        let headers = 1 + entries[..=next]
            .windows(2)
            .filter(|pair| pair[0].section != pair[1].section)
            .count();
        scroll.scroll_to_item(next + headers);
        cx.notify();
    });
}

/// Activates the currently keyboard-highlighted Quick Search row (`Enter`).
pub fn activate_selected_quick_search_item(
    app_state: &Entity<AppState>,
    timeline_scroll_y: f32,
    cx: &mut App,
) -> bool {
    let entries = build_quick_search_entries(&app_state.read(cx).store);
    if entries.is_empty() {
        return false;
    }
    let idx = app_state
        .read(cx)
        .store
        .command_palette_selected
        .min(entries.len() - 1);
    let action = entries[idx].action.clone();
    execute_quick_search_action(app_state, action, timeline_scroll_y, cx);
    true
}

/// ChatGPT / Codex-style centered Quick Search & Command Palette (`Ctrl+K` / `⌘K` / Sidebar `🔍`).
#[allow(clippy::too_many_arguments)]
pub fn render_command_palette(
    app_state: &Entity<AppState>,
    palette_input: &Entity<InputState>,
    focus_scope: &FocusHandle,
    scroll: &ScrollHandle,
    timeline_scroll_y: f32,
    palette: &DesktopPalette,
    window: &mut Window,
    cx: &App,
) -> impl IntoElement {
    let store = &app_state.read(cx).store;
    let locale = store.active_locale();
    let entries = build_quick_search_entries(store);
    let selected_idx = if entries.is_empty() {
        0
    } else {
        store.command_palette_selected.min(entries.len() - 1)
    };

    let query_input = palette_input.clone();
    let query_state = app_state.clone();
    let st_close_bg = app_state.clone();
    let st_close_btn = app_state.clone();

    let mut results = Vec::with_capacity(entries.len() + 3);
    let mut section = None;
    let show_shortcuts = crate::ui::shortcut_hints::ShortcutHints::for_window(window).primary();
    for (idx, entry) in entries.into_iter().enumerate() {
        if section != Some(entry.section) {
            let title = match entry.section {
                QuickSearchSection::Actions => tr(locale, "Quick actions", "快捷操作"),
                QuickSearchSection::Chats => tr(locale, "Chats", "对话"),
                QuickSearchSection::Projects => tr(locale, "Projects", "项目"),
            };
            results.push(render_section_heading(title, section.is_some(), palette).into_any_element());
            section = Some(entry.section);
        }
        results.push(render_quick_search_row(
            app_state, entry, idx, idx == selected_idx, show_shortcuts, timeline_scroll_y, palette,
        ));
    }
    let is_empty = results.is_empty();
    let viewport = window.viewport_size();
    let width = (viewport.width - px(32.0)).min(px(560.0)).max(px(1.0));
    let top = (viewport.height / 8.0).min(px(92.0));
    let bottom = px(16.0);
    let max_height = (viewport.height - top - bottom).min(px(500.0)).max(px(1.0));
    let header_height = (palette.controls.compact_h + window.rem_size() * 1.5)
        .min((max_height - px(1.0)).max(px(1.0)));
    let results_height = (max_height - header_height - px(2.0)).max(px(1.0));

    crate::ui::controls::clip_to_window_corners(
        div()
            .id("cmd-palette-backdrop")
            .absolute()
            .inset_0()
            // Match a native modal: descendants still receive wheel events, but
            // neither a list at its edge nor the scrim scrolls the covered view.
            .occlude()
            .bg(palette.search_scrim()),
        window,
        cx,
    )
        .flex()
        .items_start()
        .justify_center()
        .px_4()
        .pt(top)
        .on_click(move |_, _, cx| {
            st_close_bg.update(cx, |s, cx| {
                s.store.close_quick_search();
                cx.notify();
            });
        })
        .child(motion::animate_modal_card(
            crate::ui::controls::style_floating_panel(
                v_flex()
                    .track_focus(focus_scope)
                    .focus_trap("cmd-palette-card", focus_scope)
                    .w(width)
                    .max_h(max_height)
                    .overflow_hidden()
                    .on_click(|_, _, _| {})
                    // Top borderless search input bar (ChatGPT / Codex style)
                    .child(
                        h_flex()
                            .flex_shrink_0()
                            .h(header_height)
                            .px_4()
                            .gap_2()
                            .items_center()
                            .border_b_1()
                            .border_color(palette.border_subtle)
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    // GPUI Escape normally commits preedit before dismissing overlays.
                                    // Cancel only the composition and keep the search input focused.
                                    .capture_action(move |_: &Escape, window, cx| {
                                        query_input.update(cx, |input, cx| {
                                            if input.marked_text_range(window, cx).is_some() {
                                                let query = query_state.read(cx).store.command_palette_query.clone();
                                                let len = input.value().encode_utf16().count();
                                                input.replace_text_in_range(Some(0..len), &query, window, cx);
                                                cx.stop_propagation();
                                            }
                                        });
                                    })
                                    .child(
                                        crate::ui::context_menu::with_input_edit_context_menu(
                                            Input::new(palette_input)
                                                .appearance(false)
                                                .bordered(false),
                                            palette_input,
                                            app_state,
                                        ),
                                    ),
                            )
                            .child(
                                icon_button(
                                    "cmd-pal-back",
                                    LucideIcon::X,
                                    ControlSize::Compact,
                                    palette,
                                )
                                .accessibility_label(tr(locale, "Close quick search", "关闭快捷搜索"))
                                .tooltip(tr(locale, "Close", "关闭"))
                                .on_click(move |_, _, cx| {
                                    st_close_btn.update(cx, |s, cx| {
                                        s.store.close_quick_search();
                                        cx.notify();
                                    });
                                }),
                            ),
                    )
                    // Scrollable unified results list
                    .child(
                        div()
                            .relative()
                            .max_h(results_height)
                            .w_full()
                            .overflow_hidden()
                            .child(
                                v_flex()
                                    .id("cmd-pal-scroll")
                                    .w_full()
                                    .max_h(results_height)
                                    .p_2()
                                    .gap_0p5()
                                    .overflow_y_scroll()
                                    .track_scroll(scroll)
                                    .when(is_empty, |col| {
                                        col.child(
                                            div()
                                                .w_full()
                                                .py_10()
                                                .text_center()
                                                .text_size(palette.fonts.sm)
                                                .text_color(palette.text_muted)
                                                .child(tr(locale, "No matching results", "没有匹配的结果")),
                                        )
                                    })
                                    .children(results)
                                    .test_support(),
                            )
                            .child(crate::ui::controls::scroll_bottom_fade(
                                scroll,
                                palette.bg_surface_elevated,
                                px(crate::ui::controls::FLOATING_PANEL_RADIUS - 1.0),
                            ))
                            .vertical_scrollbar(scroll),
                    )
                    .test_support(),
                palette,
            ),
            "anim-cmd-palette-card",
        ))
}

fn render_section_heading(
    title: &str,
    has_previous: bool,
    palette: &DesktopPalette,
) -> impl IntoElement {
    div()
        .flex_shrink_0()
        .px_2p5()
        .pt_1()
        .when(has_previous, gpui_kit::Styled::pt_3)
        .pb_1()
        .text_size(palette.fonts.micro)
        .font_weight(gpui_kit::FontWeight::MEDIUM)
        .text_color(palette.text_muted)
        .child(title.to_owned())
}

fn render_quick_search_row(
    app_state: &Entity<AppState>,
    entry: QuickSearchEntry,
    idx: usize,
    selected: bool,
    show_shortcuts: bool,
    timeline_scroll_y: f32,
    palette: &DesktopPalette,
) -> AnyElement {
    let st_click = app_state.clone();
    let st_hover = app_state.clone();
    let action = entry.action;
    let is_chat = matches!(entry.section, QuickSearchSection::Chats);

    let (leading_el, project): (AnyElement, Option<SharedString>) = match entry.leading {
        RowLeading::Icon(icon) => (Icon::new(icon)
            .size(palette.icon(15.0))
            .text_color(if selected {
                palette.text_primary
            } else {
                palette.text_secondary
            })
            .into_any_element(), None),
        RowLeading::ThreadStatus { status, unread, project } => {
            let dot = if let (Some(kind), Some(color)) = (
                SessionDotKind::from_status(status),
                palette.session_dot_color(status),
            ) {
                motion::render_session_status_dot(kind, color).into_any_element()
            } else if unread {
                div()
                    .size(px(7.0))
                    .rounded_full()
                    .bg(palette.accent)
                    .into_any_element()
            } else {
                div()
                    .size(px(11.0))
                    .rounded_full()
                    .border_1()
                    .border_color(palette.text_muted.opacity(0.6))
                    .into_any_element()
            };
            (dot, project)
        }
    };

    h_flex()
        .id(ElementId::Name(entry.id.into()))
        .cursor_pointer()
        .w_full()
        .min_w_0()
        .min_h(px(36.0))
        .flex_shrink_0()
        .when(project.is_some(), gpui_kit::Styled::py_1)
        .px_2p5()
        .gap_2p5()
        .items_center()
        .map(crate::ui::controls::style_menu_row)
        .bg(if selected {
            palette.bg_row_active
        } else {
            gpui_kit::transparent_black()
        })
        // Hover moves the selection, so use the same background in both
        // frames. The generic hover token can equal this panel's surface.
        .hover(|s| s.bg(palette.bg_row_active))
        .on_hover(move |hovered, _, cx| {
            if *hovered && st_hover.read(cx).store.command_palette_selected != idx {
                st_hover.update(cx, |s, cx| {
                    s.store.command_palette_selected = idx;
                    cx.notify();
                });
            }
        })
        .on_click(move |_, _, cx| {
            execute_quick_search_action(&st_click, action.clone(), timeline_scroll_y, cx);
        })
        .child(
            div()
                .w(px(16.0))
                .h(px(16.0))
                .flex_shrink_0()
                .flex()
                .items_center()
                .justify_center()
                .child(leading_el),
        )
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .gap_0p5()
                .child(
                    crate::ui::controls::inline_label(entry.title, palette.fonts.sm, palette)
                        .min_w_0()
                        .truncate()
                        .font_weight(if selected || project.is_some() {
                            gpui_kit::FontWeight::MEDIUM
                        } else {
                            gpui_kit::FontWeight::NORMAL
                        })
                        .text_color(palette.text_primary),
                )
                .when_some(project, |text, project| {
                    text.child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_size(palette.fonts.xs)
                            .text_color(palette.text_secondary)
                            .child(project),
                    )
                }),
        )
        .when_some(entry.trailing.filter(|_| !entry.trailing_is_shortcut || show_shortcuts), |row, meta| {
            row.child(
                div()
                    .flex_shrink_0()
                    .max_w(px(150.0))
                    .id(ElementId::Name(
                        if entry.trailing_is_shortcut {
                            format!("quick-search-shortcut-{idx}")
                        } else {
                            format!("quick-search-meta-{idx}")
                        }
                        .into(),
                    ))
                    .test_support()
                    .truncate()
                    .text_size(if is_chat || entry.trailing_is_shortcut {
                        palette.fonts.micro
                    } else {
                        palette.fonts.xs
                    })
                    .text_color(palette.text_muted)
                    .child(meta),
            )
        })
        .test_support()
        .into_any_element()
}
