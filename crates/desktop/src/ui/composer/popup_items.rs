use std::ops::Range;
use std::path::{Path, PathBuf};

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::input::Position;
use gpui_kit::component::input::TextareaState;
use gpui_kit::{App, Entity, EntityInputHandler as _, Focusable as _, Keystroke, ScrollHandle, Window};
use qioqio_assets::{AssetKind, AssetRecord, AssetScope};

use crate::domain::{ContextChipKind, mention_files_for, sample_prs, slash_commands_for};
use crate::i18n::{Locale, tr};
use crate::infra::config::DesktopConfig;
use crate::state::{AppState, ComposerPopupKind, DesktopStore};

pub(crate) use super::popup_fuzzy::{
    byte_offset_to_position, detect_composer_popup_trigger_at, fuzzy_match_scored,
    position_to_byte_offset, shift_ranges, split_path_highlights,
};
#[cfg(test)]
pub(crate) use super::popup_fuzzy::{DetectedPopupTrigger, detect_composer_popup_trigger};

/// Maximum number of ranked workspace files shown in the scrollable `@` popup.
pub(crate) const MAX_MENTION_ITEMS: usize = 50;
/// Maximum number of local skills shown in the `$` popup.
pub(crate) const MAX_SKILL_ITEMS: usize = 40;
/// Maximum number of recent commits / PRs shown in the `#` popup.
pub(crate) const MAX_REF_ITEMS: usize = 30;
/// Number of items jumped on `PageUp` / `PageDown` (matches visible window height).
pub(crate) const POPUP_PAGE_STEP: usize = 6;

/// Action executed when a popup candidate is accepted via click, `Enter`, or `Tab`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ComposerPopupCommit {
    AttachChip {
        kind: ContextChipKind,
        label: String,
        detail: String,
    },
    AttachAsset {
        asset: Box<AssetRecord>,
        local_path: Option<PathBuf>,
    },
    SlashCommand {
        command: String,
        needs_arg: bool,
    },
    InsertRoomMention {
        mention: String,
    },
}

/// Single source of truth for a rendered and keyboard-selectable composer autocomplete row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ComposerPopupItem {
    /// Stable ElementId preserving existing UI test hooks (`mf-*`, `sk-*`, `sc-*`, `pr-*`).
    pub id: String,
    pub icon: LucideIcon,
    /// Primary column label (e.g. `shell.rs`, `/compare`, `$smart-contract-audit`, `#a1b2c3d`).
    pub primary: String,
    pub primary_highlights: Vec<Range<usize>>,
    /// Optional muted prefix/arg hint next to `primary` (e.g. `crates/desktop/src/ui/` or `<prompt>`).
    pub secondary: Option<String>,
    pub secondary_highlights: Vec<Range<usize>>,
    /// Trailing single-line description.
    pub description: String,
    pub description_highlights: Vec<Range<usize>>,
    /// Optional right-aligned shortcut or skill source badge (`Shift+Tab`, `workspace`).
    pub badge: Option<String>,
    /// True when this `@` item represents a Room member (`@all` or `@handle`) grouped above files.
    pub is_room_member: bool,
    pub commit: ComposerPopupCommit,
}

/// Built popup candidate list plus total unfiltered catalog size (for `selected / total` counter).
#[derive(Clone, Debug)]
pub(crate) struct BuiltPopupCatalog {
    pub items: Vec<ComposerPopupItem>,
    pub total_available: usize,
}

/// Semantic file icon matching `attachments.rs` for consistent visual cues.
pub(crate) fn file_icon_for_path(path: &str) -> LucideIcon {
    let ext = Path::new(path)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    match ext.as_str() {
        "rs" | "ts" | "tsx" | "js" | "jsx" | "py" | "go" | "c" | "cc" | "cpp" | "h" | "hpp"
        | "java" | "kt" | "swift" | "sh" | "bash" | "zsh" | "sql" | "html" | "css" | "scss"
        | "json" | "toml" | "yaml" | "yml" | "xml" | "sol" => LucideIcon::FileCode,
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "svg" | "bmp" | "ico" => LucideIcon::FileImage,
        "zip" | "tar" | "gz" | "tgz" | "xz" | "bz2" | "7z" | "rar" => LucideIcon::FileArchive,
        "md" | "txt" | "log" | "csv" | "pdf" | "doc" | "docx" => LucideIcon::FileText,
        _ => LucideIcon::File,
    }
}

fn slash_command_meta(command: &str) -> (LucideIcon, Option<&'static str>) {
    match command {
        "/quick-research" => (LucideIcon::Search, None),
        "/deep-research" => (LucideIcon::BookOpen, None),
        "/research-off" => (LucideIcon::MessageCircle, None),
        "/plan" => (LucideIcon::Eye, None),
        "/act" => (LucideIcon::Shield, None),
        "/auto" => (LucideIcon::Sparkles, None),
        "/diff" => (LucideIcon::Diff, None),
        "/terminal" => (LucideIcon::Terminal, None),
        "/checkpoint" => (LucideIcon::Archive, None),
        "/compact" => (LucideIcon::Minimize2, None),
        "/schedule" => (LucideIcon::CalendarClock, Some("[add ...]")),
        "/todo" => (LucideIcon::ListTodo, Some("[add <text>]")),
        "/task" => (LucideIcon::ListTodo, Some("[add <text>]")),
        "/milestone" => (LucideIcon::Milestone, Some("[add <text>]")),
        "/clear" => (LucideIcon::Trash, None),
        "/compare" => (LucideIcon::GitFork, Some("<prompt>")),
        "/distill" => (LucideIcon::Sparkles, Some("<name>")),
        "/tree" => (LucideIcon::Layers, None),
        "/agent" => (LucideIcon::Cpu, Some("<backend>")),
        "/commit" => (LucideIcon::GitBranch, Some("<msg>")),
        "/doctor" => (LucideIcon::Wrench, None),
        "/daemon" => (LucideIcon::Link, None),
        "/status" => (LucideIcon::RefreshCw, None),
        "/feedback" => (LucideIcon::MessageSquare, None),
        _ => (LucideIcon::Terminal, None),
    }
}

/// Builds the ordered, fuzzy-ranked popup catalog shared by both rendering and keyboard commit.
pub(crate) fn build_popup_items(
    store: &DesktopStore,
    kind: ComposerPopupKind,
    query: &str,
    locale: Locale,
) -> BuiltPopupCatalog {
    let q = query.trim();
    match kind {
        ComposerPopupKind::MentionFile => build_mention_items(store, q, locale),
        ComposerPopupKind::SlashCommand => build_slash_items(store, q, locale),
        ComposerPopupKind::Skill => build_skill_items(store, q),
        ComposerPopupKind::PullRequest => build_ref_items(store, q),
    }
}

fn parse_asset_mention_query(query: &str) -> (bool, &str) {
    if let Some(prefix) = query.get(..6)
        && (prefix.eq_ignore_ascii_case("asset:") || prefix.eq_ignore_ascii_case("asset "))
    {
        return (true, query[6..].trim());
    }
    if query.eq_ignore_ascii_case("asset") || query.eq_ignore_ascii_case("assets") {
        return (true, "");
    }
    if query
        .get(..5)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("asset"))
    {
        return (true, query);
    }
    (false, query)
}

fn asset_mention_icon(asset: &AssetRecord) -> LucideIcon {
    let is_img = asset.kind == AssetKind::Image
        || asset
            .mime_type
            .as_deref()
            .is_some_and(|m| m.trim().to_ascii_lowercase().starts_with("image/"));
    if is_img {
        LucideIcon::FileImage
    } else {
        LucideIcon::Layers
    }
}

fn score_asset_mention_item(
    scope: AssetScope,
    asset: AssetRecord,
    local_path: Option<PathBuf>,
    prioritize_assets: bool,
    asset_query: &str,
    locale: Locale,
) -> Option<(i32, ComposerPopupItem)> {
    let boost = if prioritize_assets { 200 } else { 0 };
    let tags_text = asset.tags.join(" ");
    let desc = if !asset.summary.trim().is_empty() {
        asset.summary.clone()
    } else if !tags_text.is_empty() {
        asset
            .tags
            .iter()
            .map(|t| format!("#{t}"))
            .collect::<Vec<_>>()
            .join(" ")
    } else {
        local_path
            .as_ref()
            .map(|p| p.display().to_string())
            .unwrap_or_default()
    };

    let (score, pri_hl, sec_hl, desc_hl) = if asset_query.is_empty() {
        (boost, Vec::new(), Vec::new(), Vec::new())
    } else if let Some(tm) = fuzzy_match_scored(&asset.title, asset_query) {
        (boost + tm.score + 48, tm.ranges, Vec::new(), Vec::new())
    } else if !tags_text.is_empty()
        && let Some(tag_m) = fuzzy_match_scored(&tags_text, asset_query)
    {
        let d_hl = if asset.summary.trim().is_empty() {
            fuzzy_match_scored(&desc, asset_query)
                .map(|m| m.ranges)
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        (boost + tag_m.score + 16, Vec::new(), Vec::new(), d_hl)
    } else if !desc.is_empty()
        && let Some(dm) = fuzzy_match_scored(&desc, asset_query)
    {
        (boost + dm.score - 10, Vec::new(), Vec::new(), dm.ranges)
    } else if let Some(km) = fuzzy_match_scored(asset.kind.as_str(), asset_query) {
        (boost + km.score - 20, Vec::new(), km.ranges, Vec::new())
    } else if fuzzy_match_scored(scope.as_str(), asset_query).is_some() {
        (boost + 10, Vec::new(), Vec::new(), Vec::new())
    } else {
        return None;
    };

    let kind_display = match asset.kind {
        AssetKind::File => tr(locale, "File", "文件"),
        AssetKind::Image => tr(locale, "Image", "图片"),
        AssetKind::Document => tr(locale, "Document", "文档"),
        AssetKind::Snippet => tr(locale, "Snippet", "片段"),
        AssetKind::Note => tr(locale, "Note", "笔记"),
        AssetKind::Entity => tr(locale, "Entity", "实体"),
    };
    let scope_display = match scope {
        AssetScope::Global => tr(locale, "Global", "全局"),
        AssetScope::Project => tr(locale, "Project", "项目"),
        AssetScope::Session => tr(locale, "Session", "会话"),
    };
    let item = ComposerPopupItem {
        id: format!("ma-{}", asset.id),
        icon: asset_mention_icon(&asset),
        primary: asset.title.clone(),
        primary_highlights: pri_hl,
        secondary: Some(kind_display.to_owned()),
        secondary_highlights: sec_hl,
        description: desc,
        description_highlights: desc_hl,
        badge: Some(format!("{} · {scope_display}", tr(locale, "Asset", "资产"))),
        is_room_member: false,
        commit: ComposerPopupCommit::AttachAsset {
            asset: Box::new(asset),
            local_path,
        },
    };
    Some((score, item))
}

fn build_room_member_mention_items(
    participants: &[crate::domain::RoomParticipant],
    query: &str,
    locale: Locale,
) -> (usize, Vec<ComposerPopupItem>) {
    if participants.is_empty() {
        return (0, Vec::new());
    }
    let show_all = participants.len() > 1;
    let member_total = if show_all {
        1 + participants.len()
    } else {
        participants.len()
    };
    let mut scored: Vec<(i32, usize, ComposerPopupItem)> = Vec::new();

    // 1. Mention `@all` (only meaningful when 2+ members participate)
    if show_all {
        let all_desc = tr(
            locale,
            "Mention all room members",
            "在消息中提及全体成员",
        )
        .to_owned();
        let all_sec = tr(locale, "Everyone", "全体成员").to_owned();
        let all_match = if query.is_empty() {
            Some((0, Vec::new(), Vec::new()))
        } else if let Some(hm) = fuzzy_match_scored("all", query) {
            Some((hm.score + 90, shift_ranges(hm.ranges, 1), Vec::new()))
        } else if let Some(em) = fuzzy_match_scored("everyone", query) {
            Some((em.score + 55, Vec::new(), Vec::new()))
        } else if let Some(dm) = fuzzy_match_scored(&all_desc, query) {
            Some((dm.score - 15, Vec::new(), dm.ranges))
        } else {
            None
        };
        if let Some((score, pri_hl, desc_hl)) = all_match {
            let count_badge = match locale {
                Locale::EnUs => format!("{} members", participants.len()),
                Locale::ZhCn => format!("{} 位成员", participants.len()),
            };
            scored.push((
                score,
                0,
                ComposerPopupItem {
                    id: "rm-all".to_owned(),
                    icon: LucideIcon::Users,
                    primary: "@all".to_owned(),
                    primary_highlights: pri_hl,
                    secondary: Some(all_sec),
                    secondary_highlights: Vec::new(),
                    description: all_desc,
                    description_highlights: desc_hl,
                    badge: Some(count_badge),
                    is_room_member: true,
                    commit: ComposerPopupCommit::InsertRoomMention {
                        mention: "@all".to_owned(),
                    },
                },
            ));
        }
    }

    // 2. Each configured room member `@handle`
    for (idx, member) in participants.iter().enumerate() {
        let backend_name = member.backend.display_name().to_owned();
        let desc = member
            .role_prompt
            .as_deref()
            .and_then(|r| r.lines().find(|l| !l.trim().is_empty()))
            .map(|l| l.trim().to_owned())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| {
                if !member.display_name.trim().is_empty()
                    && !member.display_name.eq_ignore_ascii_case(&member.handle)
                {
                    member.display_name.clone()
                } else {
                    member.model_id.clone().unwrap_or_default()
                }
            });

        let (score, pri_hl, sec_hl, desc_hl) = if query.is_empty() {
            (0, Vec::new(), Vec::new(), Vec::new())
        } else if let Some(hm) = fuzzy_match_scored(&member.handle, query) {
            (hm.score + 85, shift_ranges(hm.ranges, 1), Vec::new(), Vec::new())
        } else if let Some(nm) = fuzzy_match_scored(&member.display_name, query) {
            let d_hl = if desc == member.display_name {
                nm.ranges
            } else {
                Vec::new()
            };
            (nm.score + 40, Vec::new(), Vec::new(), d_hl)
        } else if let Some(bm) = fuzzy_match_scored(&backend_name, query) {
            (bm.score + 20, Vec::new(), bm.ranges, Vec::new())
        } else if !desc.is_empty()
            && let Some(dm) = fuzzy_match_scored(&desc, query)
        {
            (dm.score - 10, Vec::new(), Vec::new(), dm.ranges)
        } else {
            continue;
        };

        let badge = if member.is_lead {
            Some("Lead".to_owned())
        } else if member.effective_read_only() {
            Some(tr(locale, "Read-only", "只读").to_owned())
        } else {
            None
        };

        scored.push((
            score,
            idx + 1,
            ComposerPopupItem {
                id: format!("rm-{}", member.id),
                icon: if member.is_lead {
                    LucideIcon::Crown
                } else {
                    LucideIcon::AtSign
                },
                primary: format!("@{}", member.handle),
                primary_highlights: pri_hl,
                secondary: Some(backend_name),
                secondary_highlights: sec_hl,
                description: desc,
                description_highlights: desc_hl,
                badge,
                is_room_member: true,
                commit: ComposerPopupCommit::InsertRoomMention {
                    mention: format!("@{}", member.handle),
                },
            },
        ));
    }

    if !query.is_empty() {
        scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    }
    (
        member_total,
        scored.into_iter().map(|(_, _, item)| item).collect(),
    )
}

fn build_mention_items(store: &DesktopStore, query: &str, locale: Locale) -> BuiltPopupCatalog {
    let room_participants: Vec<crate::domain::RoomParticipant> = store
        .active_thread()
        .filter(|t| t.is_multi_agent_room())
        .map(|t| t.room_participants().to_vec())
        .unwrap_or_default();
    let (member_total, mut member_items) =
        build_room_member_mention_items(&room_participants, query, locale);

    let raw_entries: Vec<(String, String, bool)> = if !store.workspace_files.is_empty() {
        store
            .workspace_files
            .iter()
            .map(|p| (p.clone(), String::new(), true))
            .collect()
    } else if store.dev_mock_mode {
        mention_files_for(locale)
            .into_iter()
            .map(|(p, d)| (p.to_owned(), d.to_owned(), false))
            .collect()
    } else {
        Vec::new()
    };
    let asset_candidates = store.active_composer_asset_candidates();
    let file_count = raw_entries.len();
    let total_available = member_total + file_count + asset_candidates.len();
    let (prioritize_assets, asset_query) = parse_asset_mention_query(query);

    let mut scored: Vec<(i32, usize, ComposerPopupItem)> = Vec::new();
    for (orig_idx, (path, desc, is_real_workspace)) in raw_entries.into_iter().enumerate() {
        let (dir_prefix, basename) = match path.rfind('/') {
            Some(slash) => (Some(path[..=slash].to_owned()), path[slash + 1..].to_owned()),
            None => (None, path.clone()),
        };

        let (score, base_hl, dir_hl, desc_hl) = if query.is_empty() {
            (0, Vec::new(), Vec::new(), Vec::new())
        } else if let Some(bm) = fuzzy_match_scored(&basename, query) {
            (
                bm.score + 48 - (path.len() as i32) / 8,
                bm.ranges,
                Vec::new(),
                Vec::new(),
            )
        } else if let Some(pm) = fuzzy_match_scored(&path, query) {
            let split_at = dir_prefix.as_ref().map_or(0, String::len);
            let (d_hl, b_hl) = split_path_highlights(&pm.ranges, split_at);
            (pm.score, b_hl, d_hl, Vec::new())
        } else if !desc.is_empty()
            && let Some(dm) = fuzzy_match_scored(&desc, query)
        {
            (dm.score - 25, Vec::new(), Vec::new(), dm.ranges)
        } else {
            continue;
        };

        let chip_detail = if is_real_workspace || !path.is_empty() {
            path.clone()
        } else {
            desc.clone()
        };

        scored.push((
            score,
            orig_idx,
            ComposerPopupItem {
                id: format!("mf-{path}"),
                icon: file_icon_for_path(&path),
                primary: basename,
                primary_highlights: base_hl,
                secondary: dir_prefix,
                secondary_highlights: dir_hl,
                description: desc,
                description_highlights: desc_hl,
                badge: None,
                is_room_member: false,
                commit: ComposerPopupCommit::AttachChip {
                    kind: ContextChipKind::File,
                    label: format!("@{path}"),
                    detail: chip_detail,
                },
            },
        ));
    }

    let mut asset_scored: Vec<(i32, usize, ComposerPopupItem)> = Vec::new();
    for (asset_idx, (scope, asset)) in asset_candidates.into_iter().enumerate() {
        let local_path = store
            .resolved_asset_dir(scope)
            .and_then(|root| asset.resolved_local_path(&root));
        if let Some((score, item)) =
            score_asset_mention_item(scope, asset, local_path, prioritize_assets, asset_query, locale)
        {
            asset_scored.push((score, file_count + asset_idx, item));
        }
    }

    let file_budget = MAX_MENTION_ITEMS.saturating_sub(member_items.len());
    if query.is_empty() {
        // Reserve up to 8 visible slots for Assets on bare `@` so large repos (>= 50 files)
        // never hide Session/Project/Global assets from quick discovery.
        let asset_take = asset_scored.len().min(8).min(file_budget);
        let file_take = file_budget.saturating_sub(asset_take);
        scored.truncate(file_take);
        scored.extend(asset_scored.into_iter().take(asset_take));
    } else {
        scored.extend(asset_scored);
        scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
        scored.truncate(file_budget);
    }
    member_items.extend(scored.into_iter().map(|(_, _, item)| item));
    member_items.truncate(MAX_MENTION_ITEMS);

    BuiltPopupCatalog {
        items: member_items,
        total_available,
    }
}

fn build_slash_items(store: &DesktopStore, query: &str, locale: Locale) -> BuiltPopupCatalog {
    let mut cmds: Vec<(&'static str, &'static str, Option<&'static str>)> =
        slash_commands_for(locale)
            .into_iter()
            .map(|sc| (sc.command, sc.description, sc.shortcut))
            .collect();
    cmds.extend([
        ("/context", tr(locale, "Inspect context usage", "查看上下文占用"), None),
        ("/mode", tr(locale, "Show or change work mode", "查看或切换工作模式"), None),
        ("/scenario", tr(locale, "Show or change session scenario", "查看或切换会话场景"), None),
        (
            "/compare",
            tr(
                locale,
                "Run prompt in parallel across 2 isolated Git worktrees",
                "在 2 个隔离 Git Worktree 智能体中并行对比执行",
            ),
            None,
        ),
        (
            "/distill",
            tr(
                locale,
                "Save active thread as a reusable local `$skill`",
                "将当前对话提炼保存为可复用 `$skill`",
            ),
            None,
        ),
        (
            "/bb",
            tr(
                locale,
                "Toggle Shared Blackboard visualization panel in right dock",
                "打开或关闭右侧共享黑板可视化面板",
            ),
            None,
        ),
        (
            "/tree",
            tr(
                locale,
                "Toggle Event Tree inspector in right dock",
                "打开或关闭右侧事件树回溯面板",
            ),
            None,
        ),
        (
            "/agent",
            tr(
                locale,
                "Switch execution agent (native | claude | codex | antigravity | zcode | codebuddy | pi)",
                "切换执行智能体（native | claude | codex | antigravity | zcode | codebuddy | pi）",
            ),
            None,
        ),
        (
            "/commit",
            tr(
                locale,
                "Open Git modal or commit staged changes directly",
                "打开 Git 操作弹窗或直接提交已暂存更改",
            ),
            None,
        ),
        (
            "/doctor",
            tr(
                locale,
                "Audit missing tools or credentials and repair them",
                "打开环境自检页面，检测并修复缺失的工具或凭据",
            ),
            None,
        ),
        (
            "/feedback",
            tr(
                locale,
                "Open feedback dialog with screenshots or files (up to 10)",
                "打开反馈弹窗，支持截图或上传本地文件（最多 10 张）",
            ),
            None,
        ),
        (
            "/daemon",
            tr(
                locale,
                "Start or connect local unified `qioqiod` daemon",
                "启动或连接本地统一网关服务 `qioqiod`",
            ),
            None,
        ),
        (
            "/status",
            tr(
                locale,
                "Refresh Git diff, Gateway health, and hosted sessions",
                "刷新 Git 变更、网关健康状态与托管会话",
            ),
            None,
        ),
    ]);
    let mut reserved: std::collections::HashSet<String> = cmds.iter().map(|(cmd, _, _)| cmd.to_ascii_lowercase()).collect();
    reserved.insert("/qucik-research".into());
    let builtin_count = cmds.len();
    let normalized_q = query.trim_start_matches('/');

    let mut scored: Vec<(i32, usize, ComposerPopupItem)> = Vec::new();
    for (orig_idx, (command, description, shortcut)) in cmds.into_iter().enumerate() {
        let (icon, arg_hint) = slash_command_meta(command);
        let cmd_body = command.trim_start_matches('/');

        let (score, pri_hl, desc_hl) = if normalized_q.is_empty() {
            (0, Vec::new(), Vec::new())
        } else if let Some(cm) = fuzzy_match_scored(cmd_body, normalized_q) {
            (cm.score + 55, shift_ranges(cm.ranges, 1), Vec::new())
        } else if let Some(dm) = fuzzy_match_scored(description, normalized_q) {
            (dm.score - 20, Vec::new(), dm.ranges)
        } else {
            continue;
        };

        scored.push((
            score,
            orig_idx,
            ComposerPopupItem {
                id: format!("sc-{command}"),
                icon,
                primary: command.to_owned(),
                primary_highlights: pri_hl,
                secondary: arg_hint.map(str::to_owned),
                secondary_highlights: Vec::new(),
                description: description.to_owned(),
                description_highlights: desc_hl,
                badge: shortcut.map(str::to_owned),
                is_room_member: false,
                commit: ComposerPopupCommit::SlashCommand {
                    command: command.to_owned(),
                    needs_arg: arg_hint.is_some(),
                },
            },
        ));
    }

    let mut total_available = builtin_count;
    for (index, skill) in store.local_skills.iter().enumerate() {
        if skill.name.is_empty() || !skill.name.chars().all(|c| c.is_alphanumeric() || matches!(c, '-' | '_')) {
            continue;
        }
        let command = format!("/{}", skill.name);
        if !reserved.insert(command.to_ascii_lowercase()) {
            continue;
        }
        total_available += 1;
        let (score, highlights) = if normalized_q.is_empty() {
            (0, Vec::new())
        } else if let Some(hit) = fuzzy_match_scored(&skill.name, normalized_q) {
            (hit.score + 50, shift_ranges(hit.ranges, 1))
        } else {
            continue;
        };
        scored.push((score, builtin_count + index, ComposerPopupItem {
            id: format!("sc-{command}"),
            icon: LucideIcon::Sparkles,
            primary: command,
            primary_highlights: highlights,
            secondary: None,
            secondary_highlights: Vec::new(),
            description: skill.description.clone(),
            description_highlights: Vec::new(),
            badge: Some(tr(locale, "Skill", "技能").to_owned()),
            is_room_member: false,
            commit: ComposerPopupCommit::AttachChip {
                kind: ContextChipKind::Skill,
                label: format!("${}", skill.name),
                detail: skill.path.display().to_string(),
            },
        }));
    }

    if !normalized_q.is_empty() {
        scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    }

    BuiltPopupCatalog {
        items: scored.into_iter().map(|(_, _, item)| item).collect(),
        total_available,
    }
}

fn build_skill_items(store: &DesktopStore, query: &str) -> BuiltPopupCatalog {
    let total_available = store.local_skills.len();
    let normalized_q = query.trim_start_matches('$');
    let mut scored: Vec<(i32, usize, ComposerPopupItem)> = Vec::new();

    for (orig_idx, sk) in store.local_skills.iter().enumerate() {
        let desc = if sk.description.is_empty() {
            sk.path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("")
                .to_owned()
        } else {
            sk.description.clone()
        };

        let (score, pri_hl, desc_hl) = if normalized_q.is_empty() {
            (0, Vec::new(), Vec::new())
        } else if let Some(nm) = fuzzy_match_scored(&sk.name, normalized_q) {
            (nm.score + 50, shift_ranges(nm.ranges, 1), Vec::new())
        } else if let Some(dm) = fuzzy_match_scored(&desc, normalized_q) {
            (dm.score - 20, Vec::new(), dm.ranges)
        } else if let Some(sm) = fuzzy_match_scored(&sk.source_label, normalized_q) {
            (sm.score - 30, Vec::new(), Vec::new())
        } else {
            continue;
        };

        scored.push((
            score,
            orig_idx,
            ComposerPopupItem {
                id: format!("sk-{}", sk.name),
                icon: LucideIcon::Sparkles,
                primary: format!("${}", sk.name),
                primary_highlights: pri_hl,
                secondary: None,
                secondary_highlights: Vec::new(),
                description: desc,
                description_highlights: desc_hl,
                badge: (!sk.source_label.trim().is_empty()).then(|| sk.source_label.clone()),
                is_room_member: false,
                commit: ComposerPopupCommit::AttachChip {
                    kind: ContextChipKind::Skill,
                    label: format!("${}", sk.name),
                    detail: sk.path.display().to_string(),
                },
            },
        ));
    }

    if !normalized_q.is_empty() {
        scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    }
    scored.truncate(MAX_SKILL_ITEMS);

    BuiltPopupCatalog {
        items: scored.into_iter().map(|(_, _, item)| item).collect(),
        total_available,
    }
}

fn build_ref_items(store: &DesktopStore, query: &str) -> BuiltPopupCatalog {
    let raw_entries: Vec<(String, String, bool)> = if !store.recent_git_commits.is_empty() {
        store
            .recent_git_commits
            .iter()
            .map(|(sha, subj)| (format!("#{sha}"), subj.clone(), true))
            .collect()
    } else if DesktopConfig::dev_mock_enabled() {
        sample_prs()
            .into_iter()
            .map(|(pr, title)| (pr.to_owned(), title.to_owned(), false))
            .collect()
    } else {
        Vec::new()
    };
    let total_available = raw_entries.len();
    let normalized_q = query.trim_start_matches('#');

    let mut scored: Vec<(i32, usize, ComposerPopupItem)> = Vec::new();
    for (orig_idx, (ref_label, title, is_commit)) in raw_entries.into_iter().enumerate() {
        let ref_body = ref_label.trim_start_matches('#');
        let (score, pri_hl, desc_hl) = if normalized_q.is_empty() {
            (0, Vec::new(), Vec::new())
        } else if let Some(rm) = fuzzy_match_scored(ref_body, normalized_q) {
            (rm.score + 45, shift_ranges(rm.ranges, 1), Vec::new())
        } else if let Some(tm) = fuzzy_match_scored(&title, normalized_q) {
            (tm.score, Vec::new(), tm.ranges)
        } else {
            continue;
        };

        scored.push((
            score,
            orig_idx,
            ComposerPopupItem {
                id: format!("pr-{ref_label}"),
                icon: if is_commit {
                    LucideIcon::GitBranch
                } else {
                    LucideIcon::GitPullRequest
                },
                primary: ref_label.clone(),
                primary_highlights: pri_hl,
                secondary: None,
                secondary_highlights: Vec::new(),
                description: title.clone(),
                description_highlights: desc_hl,
                badge: None,
                is_room_member: false,
                commit: ComposerPopupCommit::AttachChip {
                    kind: ContextChipKind::PullRequest,
                    label: ref_label,
                    detail: title,
                },
            },
        ));
    }

    if !normalized_q.is_empty() {
        scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    }
    scored.truncate(MAX_REF_ITEMS);

    BuiltPopupCatalog {
        items: scored.into_iter().map(|(_, _, item)| item).collect(),
        total_available,
    }
}

/// Replaces the active trigger token in `cur` using `token_range` (falling back to the last trigger char).
pub(crate) fn replace_active_trigger_token(
    cur: &str,
    token_range: Option<&Range<usize>>,
    fallback_trigger: char,
    replacement: &str,
) -> String {
    if let Some(range) = token_range
        && range.start <= range.end
        && range.end <= cur.len()
        && cur.is_char_boundary(range.start)
        && cur.is_char_boundary(range.end)
    {
        return format!("{}{replacement}{}", &cur[..range.start], &cur[range.end..]);
    }
    cur.rsplit_once(fallback_trigger)
        .map(|(prefix, _)| format!("{prefix}{replacement}"))
        .unwrap_or_else(|| format!("{cur}{replacement}"))
}

/// Strips the active trigger token in `cur` using `token_range` (falling back to the last trigger char).
#[cfg(test)]
pub(crate) fn strip_active_trigger_token(
    cur: &str,
    token_range: Option<&Range<usize>>,
    fallback_trigger: char,
) -> String {
    replace_active_trigger_token(cur, token_range, fallback_trigger, "")
}

fn set_textarea_value_and_focus_end(
    inp: &mut TextareaState,
    text: String,
    window: &mut Window,
    cx: &mut gpui_kit::Context<TextareaState>,
) {
    let last_line = text.bytes().filter(|&b| b == b'\n').count() as u32;
    let last_col = text
        .rsplit('\n')
        .next()
        .unwrap_or("")
        .encode_utf16()
        .count() as u32;
    inp.set_value(text, window, cx);
    inp.set_cursor_position(Position::new(last_line, last_col), window, cx);
    inp.focus_handle(cx).focus(window, cx);
}

fn replace_trigger_in_composer_input(
    composer_input: &Entity<TextareaState>,
    token_range: Option<&Range<usize>>,
    fallback_ch: char,
    replacement: &str,
    window: &mut Window,
    cx: &mut App,
) {
    composer_input.update(cx, |i, cx| {
        let cur = i.value().to_string();
        if let Some(range) = token_range.filter(|range| cur.get((*range).clone()).is_some()) {
            i.set_selected_range(range.clone(), cx);
            i.replace(replacement, window, cx);
            i.focus_handle(cx).focus(window, cx);
        } else {
            let expanded = super::expanded_paste_text(&i.content());
            let replaced = replace_active_trigger_token(&expanded, None, fallback_ch, replacement);
            set_textarea_value_and_focus_end(i, replaced, window, cx);
        }
    });
}

fn strip_trigger_from_composer_input(
    composer_input: &Entity<TextareaState>,
    token_range: Option<&Range<usize>>,
    fallback_ch: char,
    window: &mut Window,
    cx: &mut App,
) {
    replace_trigger_in_composer_input(composer_input, token_range, fallback_ch, "", window, cx);
}

fn apply_chip_commit_to_store(store: &mut DesktopStore, commit: &ComposerPopupCommit) {
    match commit {
        ComposerPopupCommit::AttachChip {
            kind,
            label,
            detail,
        } => {
            store.add_composer_chip(kind.clone(), label, detail);
            store.dismiss_composer_popup();
        }
        ComposerPopupCommit::AttachAsset { asset, local_path } => {
            store.add_composer_asset_chip(asset, local_path.as_deref());
            store.dismiss_composer_popup();
        }
        ComposerPopupCommit::SlashCommand { .. }
        | ComposerPopupCommit::InsertRoomMention { .. } => {}
    }
}

/// Unified commit path for mouse click, `Enter`, and `Tab` on a composer popup item.
pub(crate) fn commit_composer_popup_item(
    app_state: &Entity<AppState>,
    composer_input: &Entity<TextareaState>,
    item: &ComposerPopupItem,
    prefer_insert_only: bool,
    window: &mut Window,
    cx: &mut App,
) {
    let token_range = app_state.read(cx).store.composer_popup_token_range.clone();
    match &item.commit {
        ComposerPopupCommit::AttachChip { kind, .. } => {
            let fallback_ch = match kind {
                ContextChipKind::Skill if item.primary.starts_with('/') => '/',
                ContextChipKind::Skill => '$',
                ContextChipKind::PullRequest => '#',
                _ => '@',
            };
            strip_trigger_from_composer_input(
                composer_input,
                token_range.as_ref(),
                fallback_ch,
                window,
                cx,
            );
            let commit = item.commit.clone();
            app_state.update(cx, |s, cx| {
                apply_chip_commit_to_store(&mut s.store, &commit);
                cx.notify();
            });
        }
        ComposerPopupCommit::AttachAsset { .. } => {
            strip_trigger_from_composer_input(
                composer_input,
                token_range.as_ref(),
                '@',
                window,
                cx,
            );
            let commit = item.commit.clone();
            app_state.update(cx, |s, cx| {
                apply_chip_commit_to_store(&mut s.store, &commit);
                cx.notify();
            });
        }
        ComposerPopupCommit::InsertRoomMention { mention } => {
            let inserted = format!("{mention} ");
            let adjusted_range = token_range.as_ref().map(|range| {
                let cur = composer_input.read(cx).value();
                if cur.get(range.end..).is_some_and(|rest| rest.starts_with(' ')) {
                    range.start..(range.end + 1)
                } else {
                    range.clone()
                }
            });
            replace_trigger_in_composer_input(
                composer_input,
                adjusted_range.as_ref(),
                '@',
                &inserted,
                window,
                cx,
            );
            app_state.update(cx, |s, cx| {
                s.store.dismiss_composer_popup();
                cx.notify();
            });
        }
        ComposerPopupCommit::SlashCommand { command, needs_arg } => {
            if !prefer_insert_only && select_research_slash(app_state, composer_input, command, window, cx) {
                return;
            }
            if prefer_insert_only || *needs_arg {
                let inserted = format!("{command} ");
                composer_input.update(cx, |i, cx| {
                    set_textarea_value_and_focus_end(i, inserted, window, cx);
                });
                app_state.update(cx, |s, cx| {
                    s.store.dismiss_composer_popup();
                    cx.notify();
                });
            } else {
                let cmd_text = command.clone();
                composer_input.update(cx, |i, cx| {
                    i.set_value("", window, cx);
                });
                app_state.update(cx, |s, cx| {
                    s.store.clear_active_composer_draft_text();
                    s.store.dismiss_composer_popup();
                    s.submit_prompt_and_stream(cmd_text, cx);
                });
            }
        }
    }
}

fn research_slash_tier(command: &str) -> Option<crate::domain::ResearchTier> {
    use crate::domain::ResearchTier;
    match command {
        "/quick-research" | "/qucik-research" => Some(ResearchTier::Fast),
        "/deep-research" => Some(ResearchTier::Deep),
        "/research-off" => Some(ResearchTier::Off),
        _ => None,
    }
}

pub(crate) fn is_research_slash_item(item: &ComposerPopupItem) -> bool {
    matches!(&item.commit, ComposerPopupCommit::SlashCommand { command, .. }
        if research_slash_tier(command).is_some())
}

/// Zero-argument UI/action slash commands that execute immediately when accepted via
/// `Tab` or `Enter` in the autocomplete popup, without requiring a follow-up send.
pub(crate) fn is_instant_action_slash_item(item: &ComposerPopupItem) -> bool {
    matches!(
        &item.commit,
        ComposerPopupCommit::SlashCommand { command, needs_arg: false }
            if matches!(
                command.as_str(),
                "/feedback"
                    | "/diff"
                    | "/terminal"
                    | "/bb"
                    | "/tree"
                    | "/context"
                    | "/doctor"
                    | "/status"
                    | "/daemon"
                    | "/plan"
                    | "/act"
                    | "/auto"
                    | "/checkpoint"
                    | "/clear"
            )
    )
}

/// Optional-arg zero-default slash commands that execute immediately on `Enter`
/// while `Tab` completes with a trailing space so optional arguments can be typed.
pub(crate) fn is_enter_exec_slash_item(item: &ComposerPopupItem) -> bool {
    is_instant_action_slash_item(item)
        || is_research_slash_item(item)
        || matches!(
            &item.commit,
            ComposerPopupCommit::SlashCommand { command, needs_arg: false }
                if command == "/compact"
        )
}

/// Remove only the leading capability token, retaining rich draft content and selection.
fn strip_leading_capability_slash(
    input: &mut TextareaState,
    window: &mut Window,
    cx: &mut gpui_kit::Context<TextareaState>,
) {
    let text = input.value().to_string();
    let full = text.trim_start();
    if !full.starts_with('/') {
        return;
    }
    let end = full.find(char::is_whitespace).unwrap_or(full.len());
    let remove = text.len() - full[end..].trim_start().len();
    let old = input.selected_range();
    let reversed = input.is_selection_reversed();
    input.set_selected_range(0..remove, cx);
    input.replace("", window, cx);
    input.set_selected_range_with_direction(
        old.start.saturating_sub(remove)..old.end.saturating_sub(remove), reversed, cx,
    );
    input.focus_handle(cx).focus(window, cx);
}

pub(crate) fn select_typed_skill_slash(
    app: &Entity<AppState>,
    input: &Entity<TextareaState>,
    raw: &str,
    window: &mut Window,
    cx: &mut App,
) -> bool {
    let Some(command) = raw
        .split_whitespace()
        .next()
        .filter(|word| word.starts_with('/'))
    else {
        return false;
    };
    let skill = {
        let store = &app.read(cx).store;
        build_slash_items(store, command, store.active_locale())
            .items
            .into_iter()
            .find(|item| item.primary == command)
            .and_then(|item| match item.commit {
                ComposerPopupCommit::AttachChip {
                    kind: ContextChipKind::Skill,
                    label,
                    detail,
                } => Some((label, detail)),
                _ => None,
            })
    };
    let Some((label, detail)) = skill else {
        return false;
    };
    input.update(cx, |input, cx| strip_leading_capability_slash(input, window, cx));
    let content = input.read(cx).content();
    app.update(cx, |state, cx| {
        state.store.set_composer_draft_content(state.store.active_thread_id.clone(), content);
        state.store.add_composer_chip(ContextChipKind::Skill, &label, &detail);
        state.store.dismiss_composer_popup();
        cx.notify();
    });
    true
}

pub(crate) fn select_research_slash(
    app_state: &Entity<AppState>,
    input: &Entity<TextareaState>,
    raw: &str,
    window: &mut Window,
    cx: &mut App,
) -> bool {
    let raw = raw.trim_start();
    let end = raw.find(char::is_whitespace).unwrap_or(raw.len());
    let Some(tier) = research_slash_tier(&raw[..end]) else {
        return false;
    };
    input.update(cx, |input, cx| strip_leading_capability_slash(input, window, cx));
    let content = input.read(cx).content();
    app_state.update(cx, |state, cx| {
        state.store.set_composer_draft_content(state.store.active_thread_id.clone(), content);
        state.store.dismiss_composer_popup();
        state.select_research_tier(tier, cx);
    });
    true
}

/// Handles Codex-style keyboard navigation (`Up`/`Down`/`Ctrl+P`/`Ctrl+N`/`PageUp`/`PageDown`/
/// `Tab`/`Enter`/`Esc`) when the composer autocomplete popup is open. Returns `true` if handled.
pub(crate) fn handle_composer_popup_keystroke(
    keystroke: &Keystroke,
    app_state: &Entity<AppState>,
    composer_input: &Entity<TextareaState>,
    popup_scroll: &ScrollHandle,
    window: &mut Window,
    cx: &mut App,
) -> bool {
    let Some(kind) = app_state.read(cx).store.composer_popup else {
        return false;
    };
    // The OS input method owns candidate navigation and acceptance during preedit.
    if composer_input.update(cx, |input, cx| input.marked_text_range(window, cx).is_some()) {
        return false;
    }
    let key = keystroke.key.as_str();
    let mods = &keystroke.modifiers;
    let ctrl_only = mods.control && !mods.platform && !mods.alt && !mods.shift;
    let no_mod = !mods.control && !mods.platform && !mods.alt && !mods.shift;

    let step: Option<isize> = if (key == "up" && no_mod) || (ctrl_only && key == "p") {
        Some(-1)
    } else if (key == "down" && no_mod) || (ctrl_only && key == "n") {
        Some(1)
    } else if key == "pageup" && no_mod {
        Some(-(POPUP_PAGE_STEP as isize))
    } else if key == "pagedown" && no_mod {
        Some(POPUP_PAGE_STEP as isize)
    } else {
        None
    };

    if let Some(delta) = step {
        let wrap = delta.abs() == 1;
        app_state.update(cx, |s, cx| {
            let locale = s.store.active_locale();
            let q = s.store.composer_popup_query.clone();
            let count = build_popup_items(&s.store, kind, &q, locale).items.len();
            if count > 0 {
                let cur = s.store.composer_popup_selected.min(count - 1);
                let next = if wrap {
                    if delta < 0 {
                        if cur == 0 { count - 1 } else { cur - 1 }
                    } else {
                        (cur + 1) % count
                    }
                } else if delta < 0 {
                    cur.saturating_sub((-delta) as usize)
                } else {
                    (cur + (delta as usize)).min(count - 1)
                };
                s.store.composer_popup_selected = next;
                popup_scroll.scroll_to_item(next);
                cx.notify();
            }
        });
        return true;
    }

    if (key == "tab" || key == "enter") && no_mod {
        let chosen = {
            let store = &app_state.read(cx).store;
            let cat = build_popup_items(
                store,
                kind,
                &store.composer_popup_query,
                store.active_locale(),
            );
            if cat.items.is_empty() {
                None
            } else {
                let idx = store.composer_popup_selected.min(cat.items.len() - 1);
                Some(cat.items[idx].clone())
            }
        };
        if let Some(item) = chosen {
            let prefer_insert_only = if is_instant_action_slash_item(&item) {
                false
            } else {
                key == "tab" || !is_enter_exec_slash_item(&item)
            };
            commit_composer_popup_item(
                app_state,
                composer_input,
                &item,
                prefer_insert_only,
                window,
                cx,
            );
            return true;
        }
        return false;
    }

    if key == "escape" {
        app_state.update(cx, |s, cx| {
            s.store.dismiss_composer_popup();
            cx.notify();
        });
        return true;
    }

    false
}

#[cfg(test)]
#[path = "popup_items_tests.rs"]
mod tests;

#[cfg(test)]
mod asset_mention_tests {
    use std::sync::Arc;

    use qioqio_assets::{AssetKind, AssetScope, AssetStore, NewAssetInput};

    use super::*;
    use crate::infra::logging::TracingRingBuffer;

    fn test_store_with_assets(tmp: &tempfile::TempDir) -> DesktopStore {
        let rt = Arc::new(tokio::runtime::Runtime::new().expect("tokio"));
        let mut store = DesktopStore::bootstrap(
            rt,
            tmp.path().join("desktop.toml"),
            tmp.path().join("desktop.db"),
            true,
            TracingRingBuffer::new(),
        );
        store.assets.global_dir_override = Some(tmp.path().join("assets-global"));
        store.assets.project_dir_override = Some(tmp.path().join("assets-project"));
        store.assets.session_dir_override = Some(tmp.path().join("assets-session"));
        store.workspace_files = vec!["src/assets_helper.rs".to_owned(), "src/main.rs".to_owned()];
        store
    }

    #[test]
    fn at_asset_filtering_prioritization_and_chip_creation() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let mut store = test_store_with_assets(&tmp);

        let img_src = tmp.path().join("arch.png");
        std::fs::write(&img_src, b"\x89PNG\r\n\x1a\nfake").unwrap();
        let sess_dir = store.resolved_asset_dir(AssetScope::Session).unwrap();
        let sess_store = AssetStore::open(&sess_dir, AssetScope::Session).unwrap();
        let img_rec = sess_store
            .put(NewAssetInput::managed_blob_file(AssetKind::Image, "Architecture Diagram", &img_src))
            .unwrap();

        let proj_dir = store.resolved_asset_dir(AssetScope::Project).unwrap();
        let proj_store = AssetStore::open(&proj_dir, AssetScope::Project).unwrap();
        let mut doc_in = NewAssetInput::inline(AssetKind::Document, "API Contract", "GET /v1/health");
        doc_in.tags = vec!["openapi".to_owned()];
        let doc_rec = proj_store.put(doc_in).unwrap();

        // `@asset` prioritizes assets ahead of matching workspace files (`assets_helper.rs`).
        let prioritized = build_popup_items(&store, ComposerPopupKind::MentionFile, "asset", Locale::EnUs);
        assert_eq!(prioritized.total_available, 4);
        assert!(prioritized.items[0].id.starts_with("ma-"));
        assert!(prioritized.items[1].id.starts_with("ma-"));
        assert_eq!(prioritized.items[0].badge.as_deref(), Some("Asset · Session"));
        assert_eq!(prioritized.items[1].badge.as_deref(), Some("Asset · Project"));
        let prioritized_zh = build_popup_items(&store, ComposerPopupKind::MentionFile, "asset", Locale::ZhCn);
        assert_eq!(prioritized_zh.items[0].badge.as_deref(), Some("资产 · 会话"));
        assert_eq!(prioritized_zh.items[1].badge.as_deref(), Some("资产 · 项目"));

        // `@asset:openapi` matches by tag and excludes non-matching assets/files.
        let tagged = build_popup_items(&store, ComposerPopupKind::MentionFile, "asset:openapi", Locale::EnUs);
        assert_eq!(tagged.items.len(), 1);
        assert_eq!(tagged.items[0].id, format!("ma-{}", doc_rec.id));

        // Selecting image asset with local path creates `ContextChipKind::Image`; document creates `ContextChipKind::Asset`.
        let img_item = prioritized
            .items
            .iter()
            .find(|i| i.id == format!("ma-{}", img_rec.id))
            .expect("image asset item");
        apply_chip_commit_to_store(&mut store, &img_item.commit);
        apply_chip_commit_to_store(&mut store, &tagged.items[0].commit);

        assert_eq!(store.composer_chips.len(), 2);
        assert_eq!(store.composer_chips[0].kind, ContextChipKind::Image);
        assert_eq!(store.composer_chips[0].label, "Architecture Diagram");
        assert!(store.composer_chips[0].detail.contains("blobs"));
        assert_eq!(store.composer_chips[1].kind, ContextChipKind::Asset);
        assert_eq!(store.composer_chips[1].label, "API Contract");
        assert!(store.composer_chips[1].detail.contains(&format!("project | document | {}", doc_rec.id)));
    }

    #[test]
    fn cursor_position_mention_trigger_and_single_member_room_hides_all() {
        let text = "请帮我 @cod 检查一下\n第二行 @rev 复核";
        let mid_byte = text.find(" 检查").expect("mid offset");
        let mid_pos = byte_offset_to_position(text, mid_byte);
        assert_eq!(position_to_byte_offset(text, mid_pos), mid_byte);

        let mid = detect_composer_popup_trigger_at(text, mid_byte).expect("mid-sentence @cod");
        assert_eq!(mid.kind, ComposerPopupKind::MentionFile);
        assert_eq!(mid.query, "cod");
        assert_eq!(&text[mid.token_range], "@cod");

        let line2_byte = text.find(" 复核").expect("line2 offset");
        let line2_pos = byte_offset_to_position(text, line2_byte);
        assert_eq!(line2_pos.line, 1);
        assert_eq!(position_to_byte_offset(text, line2_pos), line2_byte);
        let line2 = detect_composer_popup_trigger_at(text, line2_byte).expect("line2 @rev");
        assert_eq!(line2.query, "rev");
        assert_eq!(&text[line2.token_range], "@rev");

        // 1-member room hides redundant `@all`; 2-member room shows `@all`.
        let solo = vec![crate::domain::RoomParticipant {
            id: "m1".into(),
            handle: "coder".into(),
            display_name: "Coder".into(),
            backend: crate::infra::service::AgentBackend::Native,
            model_id: None,
            reasoning_effort: None,
            role_prompt: None,
            read_only: false,
            is_lead: true,
        }];
        let (_, solo_items) = build_room_member_mention_items(&solo, "", Locale::EnUs);
        assert!(solo_items.iter().all(|i| i.id != "rm-all"));
        assert!(solo_items.iter().any(|i| i.id == "rm-m1"));

        let mut pair = solo;
        pair.push(crate::domain::RoomParticipant {
            id: "m2".into(),
            handle: "reviewer".into(),
            display_name: "Reviewer".into(),
            backend: crate::infra::service::AgentBackend::Native,
            model_id: None,
            reasoning_effort: None,
            role_prompt: None,
            read_only: true,
            is_lead: false,
        });
        let (_, pair_items) = build_room_member_mention_items(&pair, "", Locale::EnUs);
        assert!(pair_items.iter().any(|i| i.id == "rm-all"));
    }
}
