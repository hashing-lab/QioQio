use super::*;
use crate::ui::code_view::render_selectable_terminal_text;
use crate::ui::file_icons::{render_file_type_icon, strip_path_line_suffix};

fn is_steer_work_log_entry(entry: &WorkLogEntry) -> bool {
    entry.id.starts_with("steer-")
}

/// Formats a concise human-friendly action summary for a group of tool calls,
/// mirroring lightweight disclosure headers (`Explored, ran command` / `运行了 2 条命令`).
pub(crate) fn summarize_tool_group(
    entries: &[&WorkLogEntry],
    locale: Locale,
) -> (String, bool, bool) {
    let running_entries: Vec<&WorkLogEntry> = entries
        .iter()
        .copied()
        .filter(|e| e.status == ToolStatus::Running)
        .collect();
    let has_error = entries.iter().any(|e| e.status == ToolStatus::Failed);
    let subagents: Vec<_> = entries.iter().filter(|entry| entry.kind == ToolKind::SubAgent).collect();
    if subagents.len() > 1
        && let Some(active) = running_entries.iter().find(|entry| entry.kind == ToolKind::SubAgent)
    {
        let done = subagents.iter().filter(|entry| entry.status != ToolStatus::Running).count();
        let label = tr(locale, "Subagents", "子代理");
        let target = short_tool_target(active, 38);
        let progress = short_str(&active.summary, 24);
        return (format!("{label} {done}/{} · {target} {progress}", subagents.len()), true, has_error);
    }
    if !running_entries.is_empty() {
        let label = if running_entries.len() == 1 {
            let active = running_entries[0];
            let target = short_tool_target(active, 42);
            match (locale, active.kind) {
                (Locale::ZhCn, ToolKind::Bash) if !target.is_empty() => {
                    format!("正在运行 {target}…")
                }
                (Locale::ZhCn, ToolKind::Read) if !target.is_empty() => {
                    format!("正在读取 {target}…")
                }
                (Locale::ZhCn, ToolKind::Search) if !target.is_empty() => {
                    format!("正在搜索 {target}…")
                }
                (Locale::ZhCn, ToolKind::Edit | ToolKind::Write) if !target.is_empty() => {
                    format!("正在编辑 {target}…")
                }
                (Locale::ZhCn, ToolKind::Blackboard) if !target.is_empty() => {
                    format!("正在更新黑板 {target}…")
                }
                (Locale::ZhCn, _) => format!("正在执行 {}…", short_str(&active.title, 36)),
                (Locale::EnUs, ToolKind::Bash) if !target.is_empty() => {
                    format!("Running {target}…")
                }
                (Locale::EnUs, ToolKind::Read) if !target.is_empty() => {
                    format!("Reading {target}…")
                }
                (Locale::EnUs, ToolKind::Search) if !target.is_empty() => {
                    format!("Searching {target}…")
                }
                (Locale::EnUs, ToolKind::Edit | ToolKind::Write) if !target.is_empty() => {
                    format!("Editing {target}…")
                }
                (Locale::EnUs, ToolKind::Blackboard) if !target.is_empty() => {
                    format!("Updating blackboard {target}…")
                }
                (Locale::EnUs, _) => format!("Running {}…", short_str(&active.title, 36)),
            }
        } else {
            match locale {
                Locale::ZhCn => format!("正在执行 {} 项操作…", running_entries.len()),
                Locale::EnUs => format!("Running {} actions…", running_entries.len()),
            }
        };
        return (label, true, has_error);
    }

    if entries.iter().any(|entry| entry.status == ToolStatus::Cancelled) {
        return (tr(locale, "Interrupted", "已中断").to_owned(), false, has_error);
    }
    if entries.iter().any(|entry| entry.status == ToolStatus::Unconfirmed) {
        return (tr(locale, "Unconfirmed", "待确认").to_owned(), false, has_error);
    }

    let mut reads = 0usize;
    let mut searches = 0usize;
    let mut edits = 0usize;
    let mut commands = 0usize;
    let mut subagents = 0usize;
    let mut blackboard_ops = 0usize;
    let mut steer_ops = 0usize;
    let mut tools = 0usize;
    for entry in entries {
        if is_steer_work_log_entry(entry) {
            steer_ops += 1;
            continue;
        }
        match entry.kind {
            ToolKind::Read => reads += 1,
            ToolKind::Search => searches += 1,
            ToolKind::Edit | ToolKind::Write => edits += 1,
            ToolKind::Bash => commands += 1,
            ToolKind::SubAgent => subagents += 1,
            ToolKind::Blackboard => blackboard_ops += 1,
            ToolKind::Mcp => tools += 1,
        }
    }

    let mut parts: Vec<String> = Vec::new();
    match locale {
        Locale::ZhCn => {
            if reads > 0 && searches > 0 {
                parts.push(format!("浏览 {} 处", reads + searches));
            } else if reads > 0 {
                parts.push(format!("读取 {reads} 个文件"));
            } else if searches > 0 {
                parts.push(format!("搜索 {searches} 次"));
            }
            if edits > 0 {
                parts.push(format!("编辑 {edits} 个文件"));
            }
            if commands > 0 {
                parts.push(format!("运行 {commands} 条命令"));
            }
            if subagents > 0 {
                parts.push(format!("委派 {subagents} 个子任务"));
            }
            if blackboard_ops > 0 {
                parts.push(format!("更新 {blackboard_ops} 条黑板"));
            }
            if steer_ops > 0 {
                parts.push(format!("发送 {steer_ops} 条纠偏"));
            }
            if tools > 0 {
                parts.push(format!("调用 {tools} 个工具"));
            }
            let joined = if parts.is_empty() {
                format!("执行 {} 步", entries.len())
            } else if parts.len() >= 3 {
                format!("{}、{}等 {} 步", parts[0], parts[1], entries.len())
            } else {
                parts.join("、")
            };
            (joined, false, has_error)
        }
        Locale::EnUs => {
            if reads > 0 && searches > 0 {
                parts.push("Explored".to_owned());
            } else if reads == 1 {
                parts.push("Read 1 file".to_owned());
            } else if reads > 1 {
                parts.push(format!("Read {reads} files"));
            } else if searches == 1 {
                parts.push("Searched".to_owned());
            } else if searches > 1 {
                parts.push(format!("Searched {searches} times"));
            }
            if edits == 1 {
                parts.push(if parts.is_empty() {
                    "Edited 1 file".to_owned()
                } else {
                    "edited 1 file".to_owned()
                });
            } else if edits > 1 {
                parts.push(if parts.is_empty() {
                    format!("Edited {edits} files")
                } else {
                    format!("edited {edits} files")
                });
            }
            if commands == 1 {
                parts.push(if parts.is_empty() {
                    "Ran command".to_owned()
                } else {
                    "ran command".to_owned()
                });
            } else if commands > 1 {
                parts.push(if parts.is_empty() {
                    format!("Ran {commands} commands")
                } else {
                    format!("ran {commands} commands")
                });
            }
            if subagents > 0 {
                parts.push(if parts.is_empty() {
                    format!("Delegated {subagents}")
                } else {
                    format!("delegated {subagents}")
                });
            }
            if blackboard_ops == 1 {
                parts.push(if parts.is_empty() {
                    "Updated blackboard".to_owned()
                } else {
                    "updated blackboard".to_owned()
                });
            } else if blackboard_ops > 1 {
                parts.push(if parts.is_empty() {
                    format!("Updated blackboard {blackboard_ops}×")
                } else {
                    format!("updated blackboard {blackboard_ops}×")
                });
            }
            if steer_ops == 1 {
                parts.push(if parts.is_empty() {
                    "Sent steer".to_owned()
                } else {
                    "sent steer".to_owned()
                });
            } else if steer_ops > 1 {
                parts.push(if parts.is_empty() {
                    format!("Sent {steer_ops} steers")
                } else {
                    format!("sent {steer_ops} steers")
                });
            }
            if tools == 1 {
                parts.push(if parts.is_empty() {
                    "Used 1 tool".to_owned()
                } else {
                    "used 1 tool".to_owned()
                });
            } else if tools > 1 {
                parts.push(if parts.is_empty() {
                    format!("Used {tools} tools")
                } else {
                    format!("used {tools} tools")
                });
            }
            let joined = if parts.is_empty() {
                format!("{} steps", entries.len())
            } else if parts.len() >= 3 {
                format!("{}, {} ({} steps)", parts[0], parts[1], entries.len())
            } else {
                parts.join(", ")
            };
            (joined, false, has_error)
        }
    }
}

fn short_str(raw: &str, max_chars: usize) -> String {
    let trimmed = raw.trim();
    if trimmed.chars().count() <= max_chars {
        trimmed.to_owned()
    } else {
        let mut s: String = trimmed.chars().take(max_chars.saturating_sub(1)).collect();
        s.push('…');
        s
    }
}

fn short_path_label(path: &str) -> String {
    let trimmed = strip_path_line_suffix(path);
    if trimmed.is_empty() {
        return String::new();
    }
    let clean = trimmed.trim_end_matches('/');
    let mut parts = clean.rsplit('/');
    let file = parts.next().unwrap_or(clean);
    if file.is_empty() {
        clean.to_owned()
    } else {
        file.to_owned()
    }
}

fn short_tool_target(entry: &WorkLogEntry, max_chars: usize) -> String {
    let target = entry.target.trim();
    if target.is_empty() {
        return String::new();
    }
    match entry.kind {
        ToolKind::Read | ToolKind::Write | ToolKind::Edit => {
            short_str(&short_path_label(target), max_chars)
        }
        ToolKind::Bash => {
            let first_line = target.lines().next().unwrap_or(target).trim();
            short_str(first_line, max_chars)
        }
        _ => short_str(target, max_chars),
    }
}

struct StepRowParts {
    verb: &'static str,
    target: String,
    /// Present for file steps (`Read` / `Edit` / `Write`) with a target path so a semantic
    /// file-type icon renders directly before the filename and clicking opens it in the right dock.
    preview_file_path: Option<String>,
}

fn strip_leading_action_prefix<'a>(raw: &'a str, prefixes: &[&str]) -> Option<&'a str> {
    let trimmed = raw.trim();
    let lower = trimmed.to_ascii_lowercase();
    for prefix in prefixes {
        if lower.starts_with(prefix) {
            let rest = trimmed[prefix.len()..].trim();
            if !rest.is_empty() {
                return Some(rest);
            }
        }
    }
    None
}

fn step_row_parts(entry: &WorkLogEntry, locale: Locale) -> StepRowParts {
    let is_running = entry.status == ToolStatus::Running;
    let is_screenshot = entry.title.eq_ignore_ascii_case("screenshot");
    let is_web_fetch = {
        let lower = entry.title.trim().to_ascii_lowercase();
        matches!(lower.as_str(), "webfetch" | "web_fetch" | "fetch")
            || (entry.kind == ToolKind::Mcp
                && (entry.target.trim().starts_with("http://")
                    || entry.target.trim().starts_with("https://")))
    };
    let verb = if matches!(entry.status, ToolStatus::Cancelled | ToolStatus::Unconfirmed | ToolStatus::Failed) {
        entry.status.label_for(locale)
    } else if is_screenshot {
        match (locale, is_running) {
            (Locale::ZhCn, true) => "正在截图",
            (Locale::ZhCn, false) => "已截图",
            (Locale::EnUs, true) => "Capturing",
            (Locale::EnUs, false) => "Captured",
        }
    } else if is_web_fetch {
        match (locale, is_running) {
            (Locale::ZhCn, true) => "正在抓取",
            (Locale::ZhCn, false) => "已抓取",
            (Locale::EnUs, true) => "Fetching",
            (Locale::EnUs, false) => "Fetched",
        }
    } else if is_steer_work_log_entry(entry) {
        match locale {
            Locale::ZhCn => "运行中纠偏",
            Locale::EnUs => "Steer",
        }
    } else { match (locale, entry.kind, is_running) {
        (Locale::ZhCn, ToolKind::Read, true) => "正在读取",
        (Locale::ZhCn, ToolKind::Read, false) => "已读取",
        (Locale::ZhCn, ToolKind::Search, true) => "正在搜索",
        (Locale::ZhCn, ToolKind::Search, false) => "已搜索",
        (Locale::ZhCn, ToolKind::Edit, true) => "正在编辑",
        (Locale::ZhCn, ToolKind::Edit, false) => "已编辑",
        (Locale::ZhCn, ToolKind::Write, true) => "正在写入",
        (Locale::ZhCn, ToolKind::Write, false) => "已写入",
        (Locale::ZhCn, ToolKind::Bash, true) => "正在运行",
        (Locale::ZhCn, ToolKind::Bash, false) => "已运行",
        (Locale::ZhCn, ToolKind::SubAgent, true) => "正在委派",
        (Locale::ZhCn, ToolKind::SubAgent, false) => "已委派",
        (Locale::ZhCn, ToolKind::Blackboard, true) => "正在操作黑板",
        (Locale::ZhCn, ToolKind::Blackboard, false) => "黑板记录",
        (Locale::ZhCn, ToolKind::Mcp, true) => "正在调用",
        (Locale::ZhCn, ToolKind::Mcp, false) => "已调用",
        (Locale::EnUs, ToolKind::Read, true) => "Reading",
        (Locale::EnUs, ToolKind::Read, false) => "Read",
        (Locale::EnUs, ToolKind::Search, true) => "Searching",
        (Locale::EnUs, ToolKind::Search, false) => "Searched",
        (Locale::EnUs, ToolKind::Edit, true) => "Editing",
        (Locale::EnUs, ToolKind::Edit, false) => "Edited",
        (Locale::EnUs, ToolKind::Write, true) => "Writing",
        (Locale::EnUs, ToolKind::Write, false) => "Wrote",
        (Locale::EnUs, ToolKind::Bash, true) => "Running",
        (Locale::EnUs, ToolKind::Bash, false) => "Ran",
        (Locale::EnUs, ToolKind::SubAgent, true) => "Delegating",
        (Locale::EnUs, ToolKind::SubAgent, false) => "Delegated",
        (Locale::EnUs, ToolKind::Blackboard, true) => "Updating board",
        (Locale::EnUs, ToolKind::Blackboard, false) => "Blackboard",
        (Locale::EnUs, ToolKind::Mcp, true) => "Calling",
        (Locale::EnUs, ToolKind::Mcp, false) => "Called",
    }};

    let raw_title = entry.title.trim();
    let lower_title = raw_title.to_ascii_lowercase();
    let is_generic_name = raw_title.is_empty()
        || matches!(
            lower_title.as_str(),
            "read"
                | "write"
                | "edit"
                | "glob"
                | "ls"
                | "apply_patch"
                | "bash"
                | "bash_pty"
                | "shell"
                | "execute"
                | "run_command"
                | "audited_rg"
                | "rg"
                | "grep"
                | "search"
                | "web_search"
                | "websearch"
                | "web_fetch"
                | "webfetch"
                | "toolsearch"
                | "tool_search"
                | "fetch"
                | "screenshot"
                | "acp_tool"
                | "tool"
                | "deferexecutetool"
                | "defer_execute_tool"
                | "execute_deferred_tool"
                | "undefined"
                | "\"undefined\""
                | "null"
        );

    let fallback_target = short_tool_target(
        entry,
        if entry.kind == ToolKind::Bash { 240 } else { 64 },
    );
    let stripped_title = match entry.kind {
        ToolKind::Read => {
            strip_leading_action_prefix(raw_title, &["read ", "reading ", "已读取 ", "读取 "])
        }
        ToolKind::Search => {
            strip_leading_action_prefix(raw_title, &["searched ", "search ", "searching ", "已搜索 ", "搜索 "])
        }
        ToolKind::Edit => {
            strip_leading_action_prefix(raw_title, &["edited ", "edit ", "editing ", "已编辑 ", "编辑 "])
        }
        ToolKind::Write => {
            strip_leading_action_prefix(raw_title, &["wrote ", "write ", "writing ", "已写入 ", "写入 "])
        }
        ToolKind::Bash => {
            strip_leading_action_prefix(raw_title, &["ran ", "run ", "running ", "已运行 ", "运行 ", "已执行 ", "执行 "])
        }
        ToolKind::SubAgent => {
            strip_leading_action_prefix(raw_title, &["delegated ", "delegate ", "已委派 ", "委派 "])
        }
        ToolKind::Blackboard | ToolKind::Mcp => None,
    };

    let raw_title_clean = if entry.kind == ToolKind::Bash {
        raw_title.trim_matches('`').trim()
    } else {
        raw_title
    };
    let bash_title_is_truncated_target = entry.kind == ToolKind::Bash
        && !entry.target.trim().is_empty()
        && !raw_title_clean.is_empty()
        && (raw_title_clean == entry.target.trim()
            || entry.target.trim().starts_with(raw_title_clean));

    let single_line = |s: &str, max_chars: usize| -> String {
        let trimmed = if entry.kind == ToolKind::Bash {
            s.trim().trim_matches('`').trim()
        } else {
            s.trim()
        };
        let mut lines = trimmed.lines().map(str::trim).filter(|l| !l.is_empty());
        let first = lines.next().unwrap_or("");
        let has_more = lines.next().is_some();
        let clipped = short_str(first, max_chars);
        if has_more && !clipped.ends_with('…') {
            format!("{clipped}…")
        } else {
            clipped
        }
    };

    let target = if entry.kind == ToolKind::Bash && entry.target.trim().is_empty() && is_generic_name {
        tr(locale, "Preparing command…", "正在准备命令…").to_owned()
    } else if bash_title_is_truncated_target && !fallback_target.is_empty() {
        single_line(&fallback_target, 160)
    } else if let Some(rest) = stripped_title {
        single_line(rest, 120)
    } else if !is_generic_name {
        let cleaned = if entry.kind == ToolKind::Search || is_web_fetch {
            raw_title_clean.trim_matches('"').trim()
        } else {
            raw_title_clean
        };
        single_line(if cleaned.is_empty() { raw_title_clean } else { cleaned }, 120)
    } else if !fallback_target.is_empty() {
        let cleaned = if entry.kind == ToolKind::Search || is_web_fetch {
            fallback_target.trim().trim_matches('"').trim().to_owned()
        } else {
            fallback_target
        };
        if cleaned.is_empty() {
            tr(locale, "step", "步骤").to_owned()
        } else {
            single_line(&cleaned, 160)
        }
    } else if !raw_title_clean.is_empty()
        && !matches!(
            lower_title.as_str(),
            "undefined"
                | "\"undefined\""
                | "null"
                | "acp_tool"
                | "tool"
                | "deferexecutetool"
                | "defer_execute_tool"
                | "execute_deferred_tool"
        )
    {
        single_line(raw_title_clean, 120)
    } else {
        tr(locale, "step", "步骤").to_owned()
    };

    let preview_file_path =
        matches!(entry.kind, ToolKind::Read | ToolKind::Edit | ToolKind::Write)
            .then(|| {
                if is_screenshot {
                    return None;
                }
                let raw_path = entry.target.trim();
                let candidate = if !raw_path.is_empty() {
                    raw_path
                } else {
                    stripped_title
                        .filter(|s| !s.is_empty() && !s.chars().any(char::is_whitespace))?
                };
                if candidate.contains('\n')
                    || candidate.contains('\r')
                    || candidate.contains("://")
                    || candidate == "."
                {
                    return None;
                }
                Some(candidate.to_owned())
            })
            .flatten();

    StepRowParts {
        verb,
        target,
        preview_file_path,
    }
}

fn tool_icon(kind: ToolKind) -> LucideIcon {
    match kind {
        ToolKind::Bash => LucideIcon::SquareTerminal,
        ToolKind::Read => LucideIcon::BookOpen,
        ToolKind::Search => LucideIcon::Search,
        ToolKind::Edit => LucideIcon::FilePenLine,
        ToolKind::Write => LucideIcon::FilePlus,
        ToolKind::SubAgent => LucideIcon::Layers,
        ToolKind::Blackboard => LucideIcon::Database,
        ToolKind::Mcp => LucideIcon::Wrench,
    }
}

fn group_header_icon(entries: &[&WorkLogEntry]) -> LucideIcon {
    if entries.iter().all(|e| e.kind == ToolKind::Bash) {
        LucideIcon::SquareTerminal
    } else if entries.iter().all(|e| is_steer_work_log_entry(e)) {
        LucideIcon::CornerDownRight
    } else if entries
        .iter()
        .all(|e| e.kind == ToolKind::Blackboard && !is_steer_work_log_entry(e))
    {
        LucideIcon::Database
    } else if entries
        .iter()
        .all(|e| matches!(e.kind, ToolKind::Edit | ToolKind::Write))
    {
        LucideIcon::FilePenLine
    } else if entries
        .iter()
        .any(|e| matches!(e.kind, ToolKind::Read | ToolKind::Search))
    {
        LucideIcon::BookOpen
    } else {
        LucideIcon::Layers
    }
}

fn format_duration_hint(duration_ms: u64) -> Option<String> {
    (duration_ms >= 100).then(|| {
        if duration_ms >= 60_000 {
            let mins = duration_ms / 60_000;
            let secs = (duration_ms % 60_000) / 1_000;
            format!("{mins}m {secs}s")
        } else if duration_ms >= 1_000 {
            format!("{:.1}s", duration_ms as f64 / 1000.0)
        } else {
            format!("{duration_ms}ms")
        }
    })
}

fn render_subtle_copy_button(
    _app_state: &Entity<AppState>,
    copy_id: String,
    copy_label: &'static str,
    payload: String,
    _locale: Locale,
    palette: &DesktopPalette,
) -> impl IntoElement {
    crate::ui::controls::QuietCopyIcon::new(copy_id, payload, copy_label, palette).side(px(22.0))
}

fn truncate_preview_output(raw: &str, max_lines: usize, max_chars: usize) -> String {
    let trimmed = raw.trim_end_matches(['\r', '\n']);
    if trimmed.trim().is_empty() {
        return String::new();
    }
    let lines: Vec<&str> = trimmed.lines().collect();
    let total_lines = lines.len();
    let mut out = lines
        .into_iter()
        .take(max_lines)
        .collect::<Vec<_>>()
        .join("\n");
    if out.chars().count() > max_chars {
        out = out.chars().take(max_chars).collect();
        out.push('…');
    } else if total_lines > max_lines {
        out.push_str(&format!("\n… (+{} lines)", total_lines - max_lines));
    }
    out
}

/// Renders a quiet, borderless semantic tool group (`Explored, ran command` / `浏览了 2 处…`)
/// with a centered 1px vertical rail, compact Codex-style step rows, language-tinted file icons
/// for modified files, and seamless `$ command` + muted output terminal cards.
#[allow(clippy::too_many_arguments)]
pub(super) fn render_tool_group(
    app_state: &Entity<AppState>,
    turn_id: &str,
    group_id: Option<&str>,
    is_primary_group: bool,
    entries: Vec<&WorkLogEntry>,
    collapsed: bool,
    awaiting_action: bool,
    project_root: Option<&str>,
    dedup_image_paths: &std::collections::HashSet<std::path::PathBuf>,
    id_prefix: &str,
    max_image_w: f32,
    max_image_h: f32,
    palette: &DesktopPalette,
    locale: Locale,
) -> impl IntoElement {
    // Keep each delegation visible once, even when the surrounding tool log folds.
    let (delegations, entries): (Vec<_>, Vec<_>) = entries
        .into_iter()
        .partition(|entry| crate::state::app_state::child_threads::is_delegation(entry));
    let column = v_flex()
        .w_full()
        .gap_1()
        .children(delegations.into_iter().map(|entry| {
            let state = app_state.clone();
            let turn = turn_id.to_owned();
            let call = entry.id.clone();
            let task = if entry.target.is_empty() {
                tr(locale, "Delegated task", "委派任务").to_owned()
            } else {
                entry.target.clone()
            };
            let open = tr(locale, "Open child conversation", "打开子会话");
            let status = entry.status.label_for(locale);
            let label = format!("{open} · {task} · {status}");
            let (status_icon, status_color) = match entry.status {
                ToolStatus::Running => (LucideIcon::Clock, palette.status_running),
                ToolStatus::Success => (LucideIcon::CircleCheck, palette.success),
                ToolStatus::Failed => (LucideIcon::CircleAlert, palette.danger),
                ToolStatus::Cancelled => (LucideIcon::CircleX, palette.text_secondary),
                ToolStatus::Unconfirmed => (LucideIcon::Ellipsis, palette.text_secondary),
            };
            crate::ui::controls::control_button(
                ElementId::Name(format!("{id_prefix}child-open-{turn}-{call}").into()),
                ControlTone::Ghost,
                ControlSize::Default,
                palette,
            )
            .w_full()
            .min_w_0()
            .accessibility_label(label)
            .tooltip(open)
            .child(
                h_flex()
                    .w_full()
                    .min_w_0()
                    .gap_2()
                    .items_center()
                    .child(Icon::new(LucideIcon::Workflow).size(palette.controls.icon_sm))
                    .child(div().min_w_0().flex_1().whitespace_nowrap().text_ellipsis().text_size(palette.fonts.sm).child(task))
                    .child(
                        h_flex()
                            .id(ElementId::Name(format!("{id_prefix}child-open-status-{turn}-{call}").into()))
                            .test_support()
                            .gap_1()
                            .items_center()
                            .flex_shrink_0()
                            .child(Icon::new(status_icon).size(palette.controls.icon_sm).text_color(status_color))
                            .child(inline_label(status, palette.fonts.xs, palette).text_color(palette.text_secondary)),
                    )
                    .child(Icon::new(LucideIcon::ChevronRight).size(palette.controls.chevron_sz)),
            )
            .on_click(move |_, _, cx| {
                state.update(cx, |s, cx| {
                    if s.store.open_child(&turn, &call) {
                        cx.notify();
                    }
                });
            })
        }));
    if entries.is_empty() {
        return column;
    }

    let (mut summary_label, mut is_running, has_error) = summarize_tool_group(&entries, locale);
    if is_running && awaiting_action {
        is_running = false;
        summary_label = tr(locale, "Work log", "执行记录").to_owned();
    } else if is_running && !collapsed && entries.len() == 1 {
        // When the single running step is expanded right underneath, avoid repeating
        // the exact same command/target verbatim in both the group header and child row.
        summary_label = match entries[0].kind {
            ToolKind::Bash => tr(locale, "Running command…", "正在运行命令…"),
            ToolKind::Read => tr(locale, "Reading file…", "正在读取文件…"),
            ToolKind::Search => tr(locale, "Searching…", "正在搜索…"),
            ToolKind::Edit | ToolKind::Write => tr(locale, "Editing file…", "正在编辑文件…"),
            ToolKind::Blackboard => tr(locale, "Updating blackboard…", "正在更新黑板…"),
            ToolKind::SubAgent => tr(locale, "Running subagent…", "正在运行子代理…"),
            ToolKind::Mcp => tr(locale, "Running tool…", "正在调用工具…"),
        }
        .to_owned();
    }
    let completed = !entries.is_empty()
        && entries.iter().all(|entry| entry.status == ToolStatus::Success);
    if !is_running && !has_error {
        if entries.iter().any(|entry| entry.status == ToolStatus::Unconfirmed) {
            summary_label = tr(locale, "Unconfirmed steps", "有步骤待确认").to_owned();
        } else if entries.iter().any(|entry| entry.status == ToolStatus::Cancelled) {
            summary_label = tr(locale, "Interrupted", "已中断").to_owned();
        }
    }
    let group_icon = if entries.iter().all(|e| e.title.eq_ignore_ascii_case("screenshot")) {
        LucideIcon::FileImage
    } else {
        group_header_icon(&entries)
    };
    let mut inline_tool_images: Vec<(String, String, String)> = Vec::new();
    let mut seen_in_group = std::collections::HashSet::new();
    for entry in &entries {
        if let Some(img_meta) = inline_image::extract_tool_result_image(entry) {
            let dedup_key = inline_image::resolve_inline_image_path(&img_meta.path, project_root)
                .map(|p| inline_image::canonical_dedup_key(&p))
                .unwrap_or_else(|| std::path::PathBuf::from(&img_meta.path));
            if !dedup_image_paths.contains(&dedup_key) && seen_in_group.insert(dedup_key) {
                let caption = img_meta
                    .caption
                    .filter(|c| !c.trim().is_empty())
                    .unwrap_or_else(|| {
                        if !entry.target.trim().is_empty() {
                            entry.target.trim().to_owned()
                        } else {
                            tr(locale, "Screenshot", "截图").to_owned()
                        }
                    });
                inline_tool_images.push((entry.id.clone(), caption, img_meta.path));
            }
        }
    }
    let hdr_id: SharedString = if is_primary_group {
        format!("{id_prefix}wl-hdr-{turn_id}").into()
    } else {
        format!("{id_prefix}wl-grp-{turn_id}-{}", group_id.unwrap_or("0")).into()
    };
    let turn_id_toggle = turn_id.to_owned();
    let group_id_toggle = group_id.map(str::to_owned);
    let st_toggle = app_state.clone();
    let turn_id_footer_toggle = turn_id.to_owned();
    let group_id_footer_toggle = group_id.map(str::to_owned);
    let st_footer_toggle = app_state.clone();
    let show_group_bottom_collapse = entries.len() > 1;
    let grp_collapse_id: SharedString = format!(
        "{id_prefix}wl-grp-collapse-{turn_id}-{}",
        group_id.unwrap_or("primary")
    )
    .into();
    let body_anim_id: SharedString =
        format!("{id_prefix}anim-wl-body-{turn_id}-{}", group_id.unwrap_or("primary")).into();

    column
        .child(
            h_flex()
                .id(ElementId::Name(hdr_id))
                .cursor_pointer()
                .items_center()
                .gap_1p5()
                .px_1()
                .py_0p5()
                .rounded_md()
                .text_size(palette.fonts.sm)
                .text_color(if is_running {
                    palette.text_secondary
                } else {
                    palette.text_muted
                })
                .hover(|s| s.bg(palette.bg_row_hover.opacity(0.65)).text_color(palette.text_primary))
                .on_click(move |_, _, cx| {
                    let tid = turn_id_toggle.clone();
                    let gid = group_id_toggle.clone();
                    st_toggle.update(cx, |s, cx| {
                        if let Some(ref g) = gid {
                            s.store.toggle_tool_group_collapsed(&tid, g);
                        } else {
                            s.store.toggle_work_log_collapsed(&tid);
                        }
                        cx.notify();
                    });
                })
                .when(is_running, |row| {
                    row.child(motion::animate_pulse(
                        Icon::new(group_icon)
                            .size(palette.icon(13.0))
                            .text_color(palette.accent),
                        ElementId::Name(
                            format!(
                                "{id_prefix}anim-wl-run-{turn_id}-{}",
                                group_id.unwrap_or("primary")
                            )
                            .into(),
                        ),
                        0.3,
                        1100,
                    ))
                })
                .when(!is_running && !completed, |row| {
                    row.child(
                        Icon::new(if has_error {
                            LucideIcon::CircleAlert
                        } else {
                            group_icon
                        })
                        .size(palette.icon(12.5))
                        .text_color(if has_error {
                            palette.danger.opacity(0.85)
                        } else {
                            palette.text_muted.opacity(0.82)
                        }),
                    )
                })
                .child(
                    inline_label(summary_label, palette.fonts.sm, palette)
                        .min_w_0()
                        .truncate(),
                )
                .child(
                    Icon::new(if collapsed {
                        LucideIcon::ChevronRight
                    } else {
                        LucideIcon::ChevronDown
                    })
                    .size(palette.icon(11.0))
                    .text_color(palette.text_muted.opacity(0.7)),
                )
                .test_support(),
        )
        .when(!collapsed, |col| {
            col.child(motion::animate_expand_reveal(
                v_flex()
                    // Align the rail with the expanded process, not the message body.
                    .ml(px(8.0))
                    .pl_3()
                    .py_0p5()
                    .border_l_1()
                    .border_color(palette.border_subtle)
                    .gap(px(2.0))
                    .children(entries.into_iter().map(|entry| {
                        render_tool_step_row(
                            app_state,
                            turn_id,
                            entry.clone(),
                            id_prefix,
                            None,
                            palette,
                            locale,
                        )
                    }))
                    .when(show_group_bottom_collapse, |list| {
                        let tid_f = turn_id_footer_toggle.clone();
                        let gid_f = group_id_footer_toggle.clone();
                        let st_f = st_footer_toggle.clone();
                        list.child(
                            h_flex().pt_0p5().child(
                                h_flex()
                                    .id(ElementId::Name(grp_collapse_id.clone()))
                                    .cursor_pointer()
                                    .items_center()
                                    .gap_1()
                                    .px_1p5()
                                    .py(px(2.0))
                                    .rounded_md()
                                    .text_size(palette.fonts.xs)
                                    .text_color(palette.text_muted)
                                    .hover(|s| {
                                        s.bg(palette.bg_row_hover.opacity(0.65))
                                            .text_color(palette.text_primary)
                                    })
                                    .on_click(move |_, _, cx| {
                                        let tid = tid_f.clone();
                                        let gid = gid_f.clone();
                                        st_f.update(cx, |s, cx| {
                                            if let Some(ref g) = gid {
                                                s.store.toggle_tool_group_collapsed(&tid, g);
                                            } else {
                                                s.store.toggle_work_log_collapsed(&tid);
                                            }
                                            cx.notify();
                                        });
                                    })
                                    .child(
                                        Icon::new(LucideIcon::ChevronUp)
                                            .size(palette.icon(11.5))
                                            .text_color(palette.text_muted.opacity(0.8)),
                                    )
                                    .child(inline_label(
                                        tr(locale, "Collapse steps", "收起执行记录"),
                                        palette.fonts.xs,
                                        palette,
                                    ))
                                    .test_support(),
                            ),
                        )
                    }),
                ElementId::Name(body_anim_id),
            ))
        })
        .when(!inline_tool_images.is_empty(), |col| {
            col.child(
                v_flex()
                    .w_full()
                    .pt_1p5()
                    .gap_2()
                    .children(inline_tool_images.into_iter().map(|(call_id, caption, path)| {
                        inline_image::render_inline_image_card(
                            app_state,
                            format!("{id_prefix}wl-img-{turn_id}-{call_id}"),
                            &caption,
                            &path,
                            project_root,
                            max_image_w,
                            max_image_h,
                            palette,
                            locale,
                        )
                    })),
            )
        })
}

pub(crate) fn render_standalone_tool_step_row(
    app_state: &Entity<AppState>,
    turn_id: &str,
    entry: WorkLogEntry,
    explicit_row_id: String,
    palette: &DesktopPalette,
    locale: Locale,
) -> AnyElement {
    render_tool_step_row(
        app_state,
        turn_id,
        entry,
        "insp-standalone-",
        Some(explicit_row_id),
        palette,
        locale,
    )
    .into_any_element()
}

fn render_tool_step_row(
    app_state: &Entity<AppState>,
    turn_id: &str,
    entry: WorkLogEntry,
    id_prefix: &str,
    explicit_row_id: Option<String>,
    palette: &DesktopPalette,
    locale: Locale,
) -> impl IntoElement {
    let tid = turn_id.to_owned();
    let eid = entry.id.clone();
    let st = app_state.clone();
    let st_diff = app_state.clone();
    let st_bb = app_state.clone();
    let st_open_row = app_state.clone();
    let st_open_card_btn = app_state.clone();
    let st_open_card_icon = app_state.clone();
    let st_collapse_card = app_state.clone();
    let tid_collapse = turn_id.to_owned();
    let eid_collapse = entry.id.clone();
    let is_blackboard = entry.kind == ToolKind::Blackboard && !is_steer_work_log_entry(&entry);
    let bb_target_key = entry.target.trim().to_owned();
    let parts = step_row_parts(&entry, locale);
    let card_preview_path = parts.preview_file_path.clone();
    let is_running = entry.status == ToolStatus::Running;
    let is_failed = entry.status == ToolStatus::Failed;
    let has_detail = !entry.target.trim().is_empty()
        || !entry.detail_output.trim().is_empty()
        || !entry.summary.trim().is_empty();
    let row_tooltip = {
        let mut tip_parts = Vec::new();
        let target_raw = entry.target.trim();
        let tip_cap = if entry.kind == ToolKind::Bash { 400 } else { 120 };
        if !target_raw.is_empty() && target_raw != parts.target {
            tip_parts.push(short_str(target_raw, tip_cap));
        }
        if let Some(dur) = format_duration_hint(entry.duration_ms) {
            tip_parts.push(dur);
        }
        (!tip_parts.is_empty()).then(|| tip_parts.join(" · "))
    };
    let target_color = if entry.expanded {
        palette.text_primary
    } else {
        palette.text_secondary
    };

    let row_id = explicit_row_id
        .unwrap_or_else(|| format!("{id_prefix}wl-row-{turn_id}-{}", entry.id));

    v_flex()
        .w_full()
        .gap_1()
        .child(
            h_flex()
                .id(ElementId::Name(row_id.into()))
                .when(has_detail, gpui_kit::Styled::cursor_pointer)
                .w_full()
                .min_w_0()
                .items_center()
                .gap_1p5()
                .px_1p5()
                .py(px(3.0))
                .rounded_md()
                .text_size(palette.fonts.sm)
                .text_color(if is_failed {
                    palette.danger.opacity(0.88)
                } else {
                    palette.text_muted
                })
                .when(has_detail, |row| {
                    row.hover(|s| {
                        s.bg(palette.bg_row_hover.opacity(0.55))
                            .text_color(palette.text_primary)
                    })
                })
                .when_some(row_tooltip, |row, tip| {
                    row.tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
                })
                .when(has_detail, |el| {
                    el.on_click(move |_, _, cx| {
                        let t = tid.clone();
                        let e = eid.clone();
                        st.update(cx, |s, cx| {
                            s.store.toggle_work_log_entry_expanded(&t, &e);
                            cx.notify();
                        });
                    })
                })
                .when(is_running, |row| {
                    row.child(motion::animate_pulse(
                        div().size(px(5.0)).rounded_full().bg(palette.accent),
                        ElementId::Name(
                            format!("{id_prefix}anim-wl-step-{turn_id}-{}", entry.id).into(),
                        ),
                        0.3,
                        1000,
                    ))
                })
                .when(!is_running && entry.delegated_agent.is_none(), |row| {
                    row.child(
                        Icon::new(if is_failed {
                            LucideIcon::CircleAlert
                        } else if entry.title.eq_ignore_ascii_case("screenshot") {
                            LucideIcon::FileImage
                        } else {
                            if is_steer_work_log_entry(&entry) {
                                LucideIcon::CornerDownRight
                            } else {
                                tool_icon(entry.kind)
                            }
                        })
                        .size(palette.icon(12.5))
                        .text_color(if is_failed {
                            palette.danger
                        } else {
                            palette.text_muted.opacity(0.78)
                        }),
                    )
                })
                .when_some(entry.delegated_agent, |row, sub_agent| {
                    row.child(div().flex_shrink_0().child(render_agent_runtime_icon(
                        sub_agent,
                        palette.icon(12.5),
                        palette,
                    )))
                })
                .child(
                    inline_label(parts.verb, palette.fonts.sm, palette)
                        .flex_shrink_0(),
                )
                .when_some(parts.preview_file_path.clone(), |row, file_path| {
                    let open_path = file_path.clone();
                    let st_open = st_open_row.clone();
                    let icon_path = strip_path_line_suffix(&file_path).to_owned();
                    let link_tip = match locale {
                        Locale::EnUs => format!("{file_path} · Click to preview in right panel"),
                        Locale::ZhCn => format!("{file_path} · 点击在右侧预览"),
                    };
                    row.child(
                        h_flex()
                            .id(ElementId::Name(
                                format!("{id_prefix}wl-open-file-{turn_id}-{}", entry.id).into(),
                            ))
                            .cursor_pointer()
                            .min_w_0()
                            .items_center()
                            .gap_1()
                            .px_1p5()
                            .py(px(1.0))
                            .rounded_sm()
                            .bg(palette.bg_row_hover.opacity(0.6))
                            .text_color(palette.text_primary)
                            .hover(|s| {
                                s.bg(palette.accent_soft)
                                    .text_color(palette.accent)
                            })
                            .tooltip(move |window, cx| {
                                Tooltip::new(link_tip.clone()).build(window, cx)
                            })
                            .on_click(move |_, _, cx| {
                                cx.stop_propagation();
                                let p = open_path.clone();
                                st_open.update(cx, |s, cx| {
                                    s.open_path_in_right_dock_live(&p, cx);
                                });
                            })
                            .child(div().flex_shrink_0().child(render_file_type_icon(
                                &icon_path,
                                palette.icon(13.0),
                                palette,
                            )))
                            .child(
                                inline_label(parts.target.clone(), palette.fonts.sm, palette)
                                    .min_w_0()
                                    .truncate(),
                            )
                            .test_support(),
                    )
                })
                .when(parts.preview_file_path.is_none(), |row| {
                    row.child(
                        inline_label(parts.target.clone(), palette.fonts.sm, palette)
                            .min_w_0()
                            .truncate()
                            .text_color(target_color),
                    )
                })
                .when_some(entry.diff_stats, |row, (add, del)| {
                    row.child(
                        h_flex()
                            .flex_shrink_0()
                            .gap_1()
                            .font_family(palette.mono_font_family)
                            .text_size(palette.fonts.sm)
                            .child(
                                div()
                                    .text_color(palette.diff_add_fg)
                                    .child(format!("+{add}")),
                            )
                            .child(
                                div()
                                    .text_color(palette.diff_del_fg)
                                    .child(format!("-{del}")),
                            ),
                    )
                })
                .when(entry.expanded && has_detail, |row| {
                    row.child(
                        Icon::new(LucideIcon::ChevronDown)
                            .size(palette.icon(11.0))
                            .text_color(palette.text_muted.opacity(0.65)),
                    )
                })
                .test_support(),
        )
        .when(entry.expanded && has_detail, |col| {
            let output = if entry.detail_output.trim().is_empty() {
                &entry.summary
            } else {
                &entry.detail_output
            };
            let preview = truncate_preview_output(output, 14, 1_800);
            let has_target = !entry.target.trim().is_empty();
            let is_bash = entry.kind == ToolKind::Bash;
            let is_file_step = matches!(entry.kind, ToolKind::Read | ToolKind::Edit | ToolKind::Write);
            let key = format!("{id_prefix}{turn_id}-{}", entry.id);
            let card_bg = palette.bg_terminal;
            let output_fg = if is_failed {
                palette.danger.opacity(0.85)
            } else {
                palette.text_secondary
            };
            let total_card_lines = entry.target.lines().count() + preview.lines().count();
            let show_card_footer =
                is_blackboard || entry.diff_stats.is_some() || total_card_lines >= 6;

            col.child(
                v_flex()
                    .id(ElementId::Name(format!("wl-card-{key}").into()))
                    .w_full()
                    .min_w_0()
                    .mt_0p5()
                    .mb_1()
                    .px_3()
                    .py_2p5()
                    .gap_1p5()
                    .rounded(palette.controls.radius_md)
                    .bg(card_bg)
                    .border_1()
                    .border_color(palette.border_subtle)
                    .overflow_hidden()
                    .when(has_target, |card| {
                        card.child(
                            h_flex()
                                .w_full()
                                .min_w_0()
                                .items_start()
                                .justify_between()
                                .gap_2()
                                .child(
                                    h_flex()
                                        .flex_1()
                                        .min_w_0()
                                        .items_start()
                                        .gap_1p5()
                                        .when(is_bash, |row| {
                                            row.child(
                                                div()
                                                    .flex_shrink_0()
                                                    .font_family(palette.mono_font_family)
                                                    .text_size(palette.fonts.code)
                                                    .line_height(gpui_kit::relative(1.5))
                                                    .text_color(palette.text_muted)
                                                    .child("$"),
                                            )
                                        })
                                        .when(is_file_step, |row| {
                                            let open_opt = card_preview_path.clone();
                                            let st_icon = st_open_card_icon.clone();
                                            let icon_path =
                                                strip_path_line_suffix(&entry.target).to_owned();
                                            let icon_tip =
                                                tr(locale, "Preview in right panel", "在右侧预览");
                                            row.child(
                                                div()
                                                    .id(ElementId::Name(
                                                        format!("wl-card-icon-{key}").into(),
                                                    ))
                                                    .pt(px(2.0))
                                                    .when(open_opt.is_some(), |el| {
                                                        let open_path = open_opt.unwrap_or_default();
                                                        el.cursor_pointer()
                                                            .tooltip(move |window, cx| {
                                                                Tooltip::new(icon_tip)
                                                                    .build(window, cx)
                                                            })
                                                            .on_click(move |_, _, cx| {
                                                                cx.stop_propagation();
                                                                let p = open_path.clone();
                                                                st_icon.update(cx, |s, cx| {
                                                                    s.open_path_in_right_dock_live(
                                                                        &p, cx,
                                                                    );
                                                                });
                                                            })
                                                    })
                                                    .child(render_file_type_icon(
                                                        &icon_path,
                                                        palette.icon(12.5),
                                                        palette,
                                                    )),
                                            )
                                        })
                                        .child({
                                            let is_long_target = entry.target.lines().count() > 10
                                                || entry.target.chars().count() > 600;
                                            let text_el = render_selectable_terminal_text(
                                                &format!("wl-input-{key}"),
                                                if is_bash { "bash" } else { "" },
                                                &entry.target,
                                                palette.text_primary,
                                                palette.fonts.code,
                                                false,
                                                palette,
                                            );
                                            if is_long_target {
                                                div()
                                                    .id(ElementId::Name(
                                                        format!("wl-input-scroll-{key}").into(),
                                                    ))
                                                    .flex_1()
                                                    .min_w_0()
                                                    .max_h(px(260.0))
                                                    .overflow_y_scrollbar()
                                                    .child(text_el)
                                                    .into_any_element()
                                            } else {
                                                text_el
                                            }
                                        }),
                                )
                                .when(!is_bash, |row| {
                                    let open_opt = card_preview_path.clone();
                                    let st_btn = st_open_card_btn.clone();
                                    let preview_label =
                                        tr(locale, "Preview in right panel", "在右侧预览");
                                    row.child(
                                        h_flex()
                                            .flex_shrink_0()
                                            .items_center()
                                            .gap_0p5()
                                            .when_some(open_opt, |actions, open_path| {
                                                actions.child(
                                                    crate::ui::controls::icon_button(
                                                        ElementId::Name(
                                                            format!("wl-card-open-file-{key}")
                                                                .into(),
                                                        ),
                                                        LucideIcon::PanelRight,
                                                        crate::ui::controls::ControlSize::Compact,
                                                        palette,
                                                    )
                                                    .size(px(22.0))
                                                    .flex_shrink_0()
                                                    .accessibility_label(preview_label)
                                                    .tooltip(preview_label)
                                                    .on_click(move |_, _, cx| {
                                                        cx.stop_propagation();
                                                        let p = open_path.clone();
                                                        st_btn.update(cx, |s, cx| {
                                                            s.open_path_in_right_dock_live(&p, cx);
                                                        });
                                                    }),
                                                )
                                            })
                                            .child(render_subtle_copy_button(
                                                app_state,
                                                format!("wl-copy-command-{key}"),
                                                tr(locale, "Copy target", "复制目标"),
                                                entry.target.clone(),
                                                locale,
                                                palette,
                                            )),
                                    )
                                }),
                        )
                    })
                    .when(!preview.is_empty(), |card| {
                        card.child(
                            h_flex()
                                .w_full()
                                .min_w_0()
                                .items_start()
                                .justify_between()
                                .gap_2()
                                .child(render_selectable_terminal_text(
                                    &format!("wl-output-{key}"),
                                    "",
                                    &preview,
                                    output_fg,
                                    palette.fonts.code,
                                    false,
                                    palette,
                                ))
                                .when(!is_bash, |row| {
                                    row.child(render_subtle_copy_button(
                                        app_state,
                                        format!("wl-copy-{key}"),
                                        tr(locale, "Copy full output", "复制完整输出"),
                                        output.to_owned(),
                                        locale,
                                        palette,
                                    ))
                                }),
                        )
                    })
                    .when(show_card_footer, |card| {
                        card.child(
                            h_flex()
                                .w_full()
                                .pt_1()
                                .border_t_1()
                                .border_color(palette.border_subtle.opacity(0.6))
                                .items_center()
                                .justify_end()
                                .gap_1()
                                .when(is_blackboard, |bar| {
                                    let key_jump = bb_target_key.clone();
                                    bar.child(
                                        action_button(
                                            ElementId::Name(
                                                format!("{id_prefix}wl-open-bb-{}", entry.id).into(),
                                            ),
                                            tr(locale, "Open in Blackboard", "在黑板中查看"),
                                            ControlTone::Ghost,
                                            ControlSize::Compact,
                                            palette,
                                        )
                                        .icon(Icon::new(LucideIcon::Database))
                                        .on_click(move |_, _, cx| {
                                            let opt_key =
                                                (!key_jump.is_empty()).then_some(key_jump.as_str());
                                            st_bb.update(cx, |s, cx| {
                                                s.store.open_blackboard_at_key(opt_key);
                                                cx.notify();
                                            });
                                        }),
                                    )
                                })
                                .when(entry.diff_stats.is_some(), |bar| {
                                    let diff_target = strip_path_line_suffix(&entry.target).to_owned();
                                    bar.child(
                                        action_button(
                                            ElementId::Name(
                                                format!("{id_prefix}wl-open-diff-{}", entry.id).into(),
                                            ),
                                            tr(locale, "View in Diff", "查看变更"),
                                            ControlTone::Ghost,
                                            ControlSize::Compact,
                                            palette,
                                        )
                                        .icon(Icon::new(LucideIcon::FileDiff))
                                        .on_click(move |_, _, cx| {
                                            let target_hint = diff_target.clone();
                                            st_diff.update(cx, |s, cx| {
                                                s.store.diff_scope = DiffScope::Uncommitted;
                                                if !target_hint.is_empty()
                                                    && let Some(tid) = s.store.active_thread_id.as_deref()
                                                    && let Some(files) = s.store.diffs.get(tid)
                                                    && let Some(matched) = files.iter().find(|f| {
                                                        f.path == target_hint
                                                            || target_hint.ends_with(&f.path)
                                                            || f.path.ends_with(&target_hint)
                                                    })
                                                {
                                                    s.store.selected_diff_file_id =
                                                        Some(matched.id.clone());
                                                }
                                                s.store.activate_dock_item(
                                                    crate::state::app_state::right_tabs::DockItem::Tool(
                                                        RightDockTab::Diff,
                                                    ),
                                                );
                                                s.refresh_live_git_diff(cx);
                                                cx.notify();
                                            });
                                        }),
                                    )
                                })
                                .child(
                                    action_button(
                                        ElementId::Name(format!("wl-card-collapse-{key}").into()),
                                        tr(locale, "Collapse", "收起"),
                                        ControlTone::Ghost,
                                        ControlSize::Compact,
                                        palette,
                                    )
                                    .icon(Icon::new(LucideIcon::ChevronUp))
                                    .tooltip(tr(locale, "Collapse details", "收起详情"))
                                    .on_click(move |_, _, cx| {
                                        cx.stop_propagation();
                                        let t = tid_collapse.clone();
                                        let e = eid_collapse.clone();
                                        st_collapse_card.update(cx, |s, cx| {
                                            s.store.toggle_work_log_entry_expanded(&t, &e);
                                            cx.notify();
                                        });
                                    }),
                                ),
                        )
                    })
                    .test_support(),
            )
        })
}

#[cfg(test)]
mod tests {
    use super::summarize_tool_group;
    use crate::domain::{ToolKind, ToolStatus, WorkLogEntry};
    use crate::i18n::Locale;

    #[test]
    fn work_log_summary_does_not_count_mid_run_steer_as_blackboard() {
        let steer = WorkLogEntry {
            id: "steer-abcd1234".to_owned(),
            kind: ToolKind::Blackboard,
            title: "纠偏".to_owned(),
            target: "document.cookie".to_owned(),
            status: ToolStatus::Success,
            duration_ms: 0,
            summary: "已发送运行中纠偏".to_owned(),
            detail_output: "document.cookie".to_owned(),
            expanded: false,
            diff_stats: None,
            delegated_agent: None,
        };
        let (zh, _, _) = summarize_tool_group(&[&steer], Locale::ZhCn);
        assert!(zh.contains("发送 1 条纠偏"), "got: {zh}");
        assert!(!zh.contains("黑板"), "steer must not say 黑板: {zh}");

        let (en, _, _) = summarize_tool_group(&[&steer], Locale::EnUs);
        assert!(en.contains("Sent steer"), "got: {en}");
        assert!(
            !en.to_ascii_lowercase().contains("blackboard"),
            "steer must not say blackboard: {en}"
        );
    }

    #[test]
    fn work_log_summary_distills_multi_category_lists_and_cancelled_steps() {
        let mk = |id: &str, kind: ToolKind, status: ToolStatus| WorkLogEntry {
            id: id.to_owned(),
            kind,
            status,
            title: String::new(),
            target: String::new(),
            duration_ms: 0,
            summary: String::new(),
            detail_output: String::new(),
            expanded: false,
            diff_stats: None,
            delegated_agent: None,
        };
        let e1 = mk("s1", ToolKind::Search, ToolStatus::Success);
        let e2 = mk("c1", ToolKind::Bash, ToolStatus::Failed);
        let e3 = mk("b1", ToolKind::Blackboard, ToolStatus::Success);
        let e4 = mk("m1", ToolKind::Mcp, ToolStatus::Success);
        let (zh, _, has_err) = summarize_tool_group(&[&e1, &e2, &e3, &e4], Locale::ZhCn);
        assert!(has_err);
        assert_eq!(zh, "搜索 1 次、运行 1 条命令等 4 步");

        let cancelled = mk("x1", ToolKind::Bash, ToolStatus::Cancelled);
        let (zh_c, _, _) = summarize_tool_group(&[&cancelled], Locale::ZhCn);
        assert_eq!(zh_c, "已中断");
        let (en_c, _, _) = summarize_tool_group(&[&cancelled], Locale::EnUs);
        assert_eq!(en_c, "Interrupted");
    }
}
