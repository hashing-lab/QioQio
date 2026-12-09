use super::*;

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

    let mut reads = 0usize;
    let mut searches = 0usize;
    let mut edits = 0usize;
    let mut commands = 0usize;
    let mut subagents = 0usize;
    let mut tools = 0usize;
    for entry in entries {
        match entry.kind {
            ToolKind::Read => reads += 1,
            ToolKind::Search => searches += 1,
            ToolKind::Edit | ToolKind::Write => edits += 1,
            ToolKind::Bash => commands += 1,
            ToolKind::SubAgent => subagents += 1,
            ToolKind::Mcp => tools += 1,
        }
    }

    let mut parts: Vec<String> = Vec::new();
    match locale {
        Locale::ZhCn => {
            if reads > 0 && searches > 0 {
                parts.push(format!("浏览了 {} 处", reads + searches));
            } else if reads > 0 {
                parts.push(format!("读取了 {reads} 个文件"));
            } else if searches > 0 {
                parts.push(format!("搜索了 {searches} 次"));
            }
            if edits > 0 {
                parts.push(format!("编辑了 {edits} 个文件"));
            }
            if commands > 0 {
                parts.push(format!("运行了 {commands} 条命令"));
            }
            if subagents > 0 {
                parts.push(format!("委派了 {subagents} 个子任务"));
            }
            if tools > 0 {
                parts.push(format!("调用了 {tools} 个工具"));
            }
            let joined = if parts.is_empty() {
                format!("执行了 {} 步", entries.len())
            } else {
                parts.join("，")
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
    let trimmed = path.trim();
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

fn format_step_row_label(entry: &WorkLogEntry, locale: Locale) -> String {
    let raw_title = entry.title.trim();
    let lower_title = raw_title.to_ascii_lowercase();
    let is_generic_name = raw_title.is_empty()
        || matches!(
            lower_title.as_str(),
            "read"
                | "write"
                | "edit"
                | "hashline_edit"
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
                | "acp_tool"
                | "tool"
        );
    let target = short_tool_target(entry, 58);

    if !is_generic_name {
        if entry.kind == ToolKind::Bash && raw_title == entry.target.trim() {
            return match locale {
                Locale::ZhCn => format!("运行 {target}"),
                Locale::EnUs => format!("Ran {target}"),
            };
        }
        return short_str(raw_title, 72);
    }

    if target.is_empty() {
        return if raw_title.is_empty() {
            tr(locale, "Tool step", "工具调用").to_owned()
        } else {
            raw_title.to_owned()
        };
    }

    match (locale, entry.kind) {
        (Locale::ZhCn, ToolKind::Bash) => format!("运行 {target}"),
        (Locale::ZhCn, ToolKind::Read) => format!("读取 {target}"),
        (Locale::ZhCn, ToolKind::Search) => format!("搜索 {target}"),
        (Locale::ZhCn, ToolKind::Edit) => format!("编辑 {target}"),
        (Locale::ZhCn, ToolKind::Write) => format!("写入 {target}"),
        (Locale::ZhCn, ToolKind::SubAgent) => format!("委派 {target}"),
        (Locale::ZhCn, ToolKind::Mcp) => format!("调用 {raw_title} {target}"),
        (Locale::EnUs, ToolKind::Bash) => format!("Ran {target}"),
        (Locale::EnUs, ToolKind::Read) => format!("Read {target}"),
        (Locale::EnUs, ToolKind::Search) => format!("Searched {target}"),
        (Locale::EnUs, ToolKind::Edit) => format!("Edited {target}"),
        (Locale::EnUs, ToolKind::Write) => format!("Wrote {target}"),
        (Locale::EnUs, ToolKind::SubAgent) => format!("Delegated {target}"),
        (Locale::EnUs, ToolKind::Mcp) => format!("{raw_title} {target}"),
    }
}

fn tool_icon(kind: ToolKind) -> LucideIcon {
    match kind {
        ToolKind::Bash => LucideIcon::Terminal,
        ToolKind::Read => LucideIcon::FileText,
        ToolKind::Search => LucideIcon::Search,
        ToolKind::Edit | ToolKind::Write => LucideIcon::Diff,
        ToolKind::SubAgent | ToolKind::Mcp => LucideIcon::Wrench,
    }
}

#[allow(clippy::too_many_arguments)]
fn render_tool_detail_section(
    app_state: &Entity<AppState>,
    key: &str,
    label: &'static str,
    copy_id: String,
    copy_label: &'static str,
    payload: &str,
    language: &str,
    preview: &str,
    is_input: bool,
    locale: Locale,
    palette: &T3Palette,
) -> impl IntoElement {
    let state = app_state.clone();
    let payload = payload.to_owned();
    let ct = palette.code_theme;
    v_flex()
        .w_full()
        .min_w_0()
        .when(is_input, |section| section.bg(ct.header_bg))
        .child(
            h_flex()
                .w_full()
                .h(px(30.0))
                .pl_3()
                .pr_2()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .text_size(palette.fonts.micro)
                        .text_color(ct.fg.opacity(0.8))
                        .child(label),
                )
                .child(
                    h_flex()
                        .id(ElementId::Name(copy_id.into()))
                        .size(px(24.0))
                        .cursor_pointer()
                        .items_center()
                        .justify_center()
                        .rounded_md()
                        .hover(|s| s.bg(ct.fg.opacity(0.1)))
                        .tooltip(move |window, cx| Tooltip::new(copy_label).build(window, cx))
                        .on_click(move |_, _, cx| {
                            cx.stop_propagation();
                            cx.write_to_clipboard(ClipboardItem::new_string(payload.clone()));
                            state.update(cx, |s, cx| {
                                s.store.push_toast(
                                    ToastLevel::Info,
                                    tr(locale, "Copied", "已复制"),
                                    None,
                                );
                                cx.notify();
                            });
                        })
                        .child(
                            Icon::new(LucideIcon::Copy)
                                .size(palette.icon(12.0))
                                .text_color(ct.fg.opacity(0.8)),
                        )
                        .test_support(),
                ),
        )
        .child(div().w_full().min_w_0().px_3().pb_2p5().child(
            crate::ui::code_view::render_selectable_code_body_compact(
                key, language, preview, palette,
            ),
        ))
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

/// Renders a borderless, collapsible semantic tool group (`Explored, ran command >` / `运行了 2 条命令 v`)
/// matching the quiet typography of the thinking disclosure, with clean indented steps and
/// terminal-style command detail cards.
#[allow(clippy::too_many_arguments)]
pub(super) fn render_tool_group(
    app_state: &Entity<AppState>,
    turn_id: &str,
    group_id: Option<&str>,
    is_primary_group: bool,
    entries: Vec<&WorkLogEntry>,
    collapsed: bool,
    awaiting_action: bool,
    palette: &T3Palette,
    locale: Locale,
) -> impl IntoElement {
    let (mut summary_label, mut is_running, has_error) = summarize_tool_group(&entries, locale);
    if is_running && awaiting_action {
        is_running = false;
        summary_label = tr(locale, "Work log", "执行记录").to_owned();
    }
    let group_icon = if entries.iter().all(|entry| entry.kind == ToolKind::Bash) {
        LucideIcon::Terminal
    } else {
        LucideIcon::Wrench
    };
    let hdr_id: SharedString = if is_primary_group {
        format!("wl-hdr-{turn_id}").into()
    } else {
        format!("wl-grp-{turn_id}-{}", group_id.unwrap_or("0")).into()
    };
    let turn_id_toggle = turn_id.to_owned();
    let group_id_toggle = group_id.map(str::to_owned);
    let st_toggle = app_state.clone();
    let body_anim_id: SharedString =
        format!("anim-wl-body-{turn_id}-{}", group_id.unwrap_or("primary")).into();

    v_flex()
        .w_full()
        .gap_1p5()
        .child(
            h_flex()
                .id(ElementId::Name(hdr_id))
                .cursor_pointer()
                .items_center()
                .gap_1p5()
                .px_2()
                .py_1()
                .rounded_md()
                .text_size(palette.fonts.xs)
                .text_color(if is_running {
                    palette.text_secondary
                } else {
                    palette.text_muted
                })
                .hover(|s| s.bg(palette.bg_row_hover).text_color(palette.text_primary))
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
                            format!("anim-wl-run-{turn_id}-{}", group_id.unwrap_or("primary"))
                                .into(),
                        ),
                        0.3,
                        1100,
                    ))
                })
                .when(!is_running, |row| {
                    row.child(
                        Icon::new(if has_error {
                            LucideIcon::CircleAlert
                        } else {
                            group_icon
                        })
                        .size(palette.icon(13.0))
                        .text_color(if has_error {
                            palette.danger
                        } else {
                            palette.text_muted
                        }),
                    )
                })
                .child(div().truncate().child(summary_label))
                .child(
                    Icon::new(if collapsed {
                        LucideIcon::ChevronRight
                    } else {
                        LucideIcon::ChevronDown
                    })
                    .size(palette.icon(12.5))
                    .text_color(palette.text_muted),
                )
                .test_support(),
        )
        .when(!collapsed, |col| {
            col.child(motion::animate_expand_reveal(
                v_flex()
                    .ml_2()
                    .pl_2p5()
                    .border_l_1()
                    .border_color(palette.border_subtle)
                    .gap_1p5()
                    .children(entries.into_iter().map(|entry| {
                        render_tool_step_row(app_state, turn_id, entry.clone(), palette, locale)
                    })),
                ElementId::Name(body_anim_id),
            ))
        })
}

fn render_tool_step_row(
    app_state: &Entity<AppState>,
    turn_id: &str,
    entry: WorkLogEntry,
    palette: &T3Palette,
    locale: Locale,
) -> impl IntoElement {
    let tid = turn_id.to_owned();
    let eid = entry.id.clone();
    let st = app_state.clone();
    let st_diff = app_state.clone();
    let row_label = format_step_row_label(&entry, locale);
    let is_running = entry.status == ToolStatus::Running;
    let is_failed = entry.status == ToolStatus::Failed;
    let has_detail = !entry.target.trim().is_empty()
        || !entry.detail_output.trim().is_empty()
        || !entry.summary.trim().is_empty();
    let duration_label = (entry.duration_ms >= 100).then(|| {
        if entry.duration_ms >= 1_000 {
            format!("{:.1}s", entry.duration_ms as f64 / 1000.0)
        } else {
            format!("{}ms", entry.duration_ms)
        }
    });

    v_flex()
        .w_full()
        .gap_1p5()
        .child(
            h_flex()
                .id(ElementId::Name(
                    format!("wl-row-{turn_id}-{}", entry.id).into(),
                ))
                .when(has_detail, gpui_kit::Styled::cursor_pointer)
                .w_full()
                .min_w_0()
                .items_center()
                .justify_between()
                .gap_2()
                .px_1p5()
                .py_1()
                .rounded_md()
                .text_size(palette.fonts.xs)
                .text_color(if is_failed {
                    palette.danger
                } else {
                    palette.text_muted
                })
                .when(has_detail, |row| {
                    row.hover(|s| s.bg(palette.bg_row_hover).text_color(palette.text_primary))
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
                .child(
                    h_flex()
                        .flex_1()
                        .min_w_0()
                        .items_center()
                        .gap_1p5()
                        .when(is_running, |row| {
                            row.child(motion::animate_pulse(
                                div().size(px(5.0)).rounded_full().bg(palette.accent),
                                ElementId::Name(
                                    format!("anim-wl-step-{turn_id}-{}", entry.id).into(),
                                ),
                                0.3,
                                1000,
                            ))
                        })
                        .when(!is_running && entry.delegated_agent.is_none(), |row| {
                            row.child(
                                Icon::new(if is_failed {
                                    LucideIcon::CircleAlert
                                } else {
                                    tool_icon(entry.kind)
                                })
                                .size(palette.icon(12.0))
                                .text_color(if is_failed {
                                    palette.danger
                                } else {
                                    palette.text_muted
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
                        .child(div().min_w_0().truncate().child(row_label))
                        .when_some(entry.diff_stats, |row, (add, del)| {
                            row.child(
                                h_flex()
                                    .flex_shrink_0()
                                    .gap_1()
                                    .text_size(palette.fonts.micro)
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
                        .when(has_detail, |row| {
                            row.child(
                                Icon::new(if entry.expanded {
                                    LucideIcon::ChevronDown
                                } else {
                                    LucideIcon::ChevronRight
                                })
                                .size(palette.icon(12.0))
                                .text_color(palette.text_muted),
                            )
                        }),
                )
                .when_some(duration_label, |row, dur| {
                    row.child(
                        div()
                            .flex_shrink_0()
                            .text_size(palette.fonts.micro)
                            .text_color(palette.text_muted)
                            .child(dur),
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
            let key = format!("{turn_id}-{}", entry.id);
            let ct = palette.code_theme;
            col.child(
                v_flex()
                    .id(ElementId::Name(format!("wl-card-{key}").into()))
                    .w_full()
                    .min_w_0()
                    .rounded_lg()
                    .bg(ct.bg)
                    .border_1()
                    .border_color(if is_failed {
                        palette.danger.opacity(0.45)
                    } else {
                        ct.border
                    })
                    .overflow_hidden()
                    .when(has_target, |card| {
                        card.child(render_tool_detail_section(
                            app_state,
                            &format!("wl-input-{key}"),
                            if is_bash {
                                tr(locale, "Command", "命令")
                            } else {
                                tr(locale, "Target", "目标")
                            },
                            format!("wl-copy-command-{key}"),
                            if is_bash {
                                tr(locale, "Copy command", "复制命令")
                            } else {
                                tr(locale, "Copy target", "复制目标")
                            },
                            &entry.target,
                            if is_bash { "bash" } else { "" },
                            &entry.target,
                            true,
                            locale,
                            palette,
                        ))
                    })
                    .when(!preview.is_empty(), |card| {
                        card.when(has_target, |card| {
                            card.child(div().h(px(1.0)).w_full().bg(ct.border))
                        })
                        .child(render_tool_detail_section(
                            app_state,
                            &format!("wl-output-{key}"),
                            if is_failed {
                                tr(locale, "Error output", "错误输出")
                            } else {
                                tr(locale, "Output", "输出")
                            },
                            format!("wl-copy-{key}"),
                            tr(locale, "Copy full output", "复制完整输出"),
                            output,
                            "",
                            &preview,
                            false,
                            locale,
                            palette,
                        ))
                    })
                    .when(entry.diff_stats.is_some(), |card| {
                        card.child(
                            h_flex().px_2p5().pb_2().justify_end().child(
                                action_button(
                                    ElementId::Name(format!("wl-open-diff-{}", entry.id).into()),
                                    tr(locale, "View in Diff", "查看变更"),
                                    ControlTone::Ghost,
                                    ControlSize::Compact,
                                    palette,
                                )
                                .icon(Icon::new(LucideIcon::Diff))
                                .on_click(move |_, _, cx| {
                                    st_diff.update(cx, |s, cx| {
                                        s.store.right_dock_open = true;
                                        s.store.right_dock_tab = RightDockTab::Diff;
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
