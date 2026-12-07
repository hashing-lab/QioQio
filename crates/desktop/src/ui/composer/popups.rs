use super::*;

pub(super) fn render_composer_popup(
    app_state: &Entity<AppState>,
    composer_input: &Entity<TextareaState>,
    kind: ComposerPopupKind,
    palette: &T3Palette,
    cx: &App,
) -> impl IntoElement {
    let store = &app_state.read(cx).store;
    let locale = store.active_locale();
    let query = store.composer_popup_query.trim().to_ascii_lowercase();
    let real_files = store.workspace_files.clone();
    let local_skills = store.local_skills.clone();
    let recent_commits = store.recent_git_commits.clone();
    let header = match kind {
        ComposerPopupKind::MentionFile => {
            if real_files.is_empty() {
                tr(locale, "Files (@)", "文件 (@)")
            } else {
                tr(locale, "Workspace Files (@)", "工作区文件 (@)")
            }
        }
        ComposerPopupKind::Skill => tr(locale, "Local Skills ($)", "本地技能 ($)"),
        ComposerPopupKind::SlashCommand => tr(locale, "Commands (/)", "斜杠命令 (/)"),
        ComposerPopupKind::PullRequest => {
            if !recent_commits.is_empty() {
                tr(locale, "Recent Commits (#)", "近期提交 (#)")
            } else {
                tr(locale, "Git Refs / PRs (#)", "Git 引用 / PR (#)")
            }
        }
    };

    let mut container = v_flex()
        .w_full()
        .p_1p5()
        .gap_0p5()
        .rounded_xl()
        .bg(palette.bg_surface_elevated)
        .border_1()
        .border_color(palette.border_focus)
        .child(
            div()
                .px_2p5()
                .py_1()
                .text_size(palette.fs(10.5))
                .font_weight(gpui_kit::FontWeight::MEDIUM)
                .text_color(palette.text_muted)
                .child(header),
        );

    match kind {
        ComposerPopupKind::MentionFile => {
            let candidates: Vec<(String, String)> = if !real_files.is_empty() {
                let ws_file_desc = tr(locale, "Workspace file", "工作区文件").to_owned();
                real_files
                    .into_iter()
                    .filter(|p| query.is_empty() || p.to_ascii_lowercase().contains(&query))
                    .take(10)
                    .map(|p| (p, ws_file_desc.clone()))
                    .collect()
            } else {
                mention_files_for(locale)
                    .into_iter()
                    .filter(|(p, d)| {
                        query.is_empty()
                            || p.to_ascii_lowercase().contains(&query)
                            || d.to_ascii_lowercase().contains(&query)
                    })
                    .map(|(p, d)| (p.to_string(), d.to_string()))
                    .collect()
            };

            if candidates.is_empty() {
                container = container.child(
                    div()
                        .px_2p5()
                        .py_1p5()
                        .text_size(palette.fonts.xs)
                        .text_color(palette.text_muted)
                        .child(tr(locale, "No matching files", "未找到匹配的文件")),
                );
            }
            for (path, desc) in candidates {
                let st = app_state.clone();
                let inp = composer_input.clone();
                let p_chip = path.clone();
                let d_chip = desc.clone();
                container = container.child(
                    h_flex()
                        .id(ElementId::Name(format!("mf-{path}").into()))
                        .cursor_pointer()
                        .px_2p5()
                        .py_1p5()
                        .rounded_lg()
                        .justify_between()
                        .gap_2()
                        .hover(|s| s.bg(palette.bg_row_hover))
                        .on_click(move |_, window, cx| {
                            inp.update(cx, |i, cx| {
                                let cur = i.value().to_string();
                                let trimmed = cur
                                    .rsplit_once('@')
                                    .map(|(prefix, _)| prefix.to_string())
                                    .unwrap_or(cur);
                                i.set_value(trimmed, window, cx);
                            });
                            let p = p_chip.clone();
                            let d = d_chip.clone();
                            st.update(cx, |s, cx| {
                                s.store.add_composer_chip(
                                    ContextChipKind::File,
                                    &format!("@{p}"),
                                    &d,
                                );
                                s.store.composer_popup = None;
                                s.store.composer_popup_query.clear();
                                cx.notify();
                            });
                        })
                        .child(
                            div()
                                .text_size(palette.fonts.xs)
                                .text_color(palette.text_primary)
                                .truncate()
                                .child(format!("@{path}")),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .text_size(palette.fs(11.0))
                                .text_color(palette.text_muted)
                                .child(desc),
                        ),
                );
            }
        }
        ComposerPopupKind::Skill => {
            let candidates: Vec<_> = local_skills
                .into_iter()
                .filter(|sk| {
                    query.is_empty()
                        || sk.name.to_ascii_lowercase().contains(&query)
                        || sk.description.to_ascii_lowercase().contains(&query)
                })
                .take(10)
                .collect();

            if candidates.is_empty() {
                container = container.child(
                    div()
                        .px_2p5()
                        .py_1p5()
                        .text_size(palette.fonts.xs)
                        .text_color(palette.text_muted)
                        .child(tr(
                            locale,
                            "No local SKILL.md files found under workspace or $QIOQIO_HOME/skills",
                            "工作区或 $QIOQIO_HOME/skills 下未发现本地 SKILL.md 技能文件",
                        )),
                );
            }
            for sk in candidates {
                let st = app_state.clone();
                let inp = composer_input.clone();
                let sk_name = sk.name.clone();
                let sk_path = sk.path.display().to_string();
                let sk_desc = if sk.description.is_empty() {
                    sk.source_label.clone()
                } else {
                    sk.description.clone()
                };
                container = container.child(
                    h_flex()
                        .id(ElementId::Name(format!("sk-{}", sk.name).into()))
                        .cursor_pointer()
                        .px_2p5()
                        .py_1p5()
                        .rounded_lg()
                        .justify_between()
                        .items_center()
                        .gap_2()
                        .hover(|s| s.bg(palette.bg_row_hover))
                        .on_click(move |_, window, cx| {
                            inp.update(cx, |i, cx| {
                                let cur = i.value().to_string();
                                let trimmed = cur
                                    .rsplit_once('$')
                                    .map(|(prefix, _)| prefix.to_string())
                                    .unwrap_or(cur);
                                i.set_value(trimmed, window, cx);
                            });
                            let name = sk_name.clone();
                            let path = sk_path.clone();
                            st.update(cx, |s, cx| {
                                s.store.add_composer_chip(
                                    ContextChipKind::Skill,
                                    &format!("${name}"),
                                    &path,
                                );
                                s.store.composer_popup = None;
                                s.store.composer_popup_query.clear();
                                cx.notify();
                            });
                        })
                        .child(
                            h_flex()
                                .items_center()
                                .gap_1p5()
                                .min_w_0()
                                .child(
                                    Icon::new(LucideIcon::Sparkles)
                                        .size(palette.icon(12.0))
                                        .text_color(palette.accent),
                                )
                                .child(
                                    div()
                                        .text_size(palette.fonts.xs)
                                        .font_weight(gpui_kit::FontWeight::MEDIUM)
                                        .text_color(palette.text_primary)
                                        .child(format!("${}", sk.name)),
                                ),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_right()
                                .text_size(palette.fs(11.0))
                                .text_color(palette.text_muted)
                                .truncate()
                                .child(sk_desc),
                        ),
                );
            }
        }
        ComposerPopupKind::SlashCommand => {
            let mut cmds: Vec<(&'static str, &'static str, Option<&'static str>)> =
                slash_commands_for(locale)
                    .into_iter()
                    .map(|sc| (sc.command, sc.description, sc.shortcut))
                    .collect();
            cmds.push((
                "/compare",
                tr(
                    locale,
                    "Run prompt in parallel across 2 isolated Git worktree agents (`/compare <prompt>`)",
                    "在 2 个隔离 Git Worktree 智能体中并行对比执行 (`/compare <prompt>`)",
                ),
                None,
            ));
            cmds.push((
                "/distill",
                tr(
                    locale,
                    "Save active thread as a reusable local `$skill` (`/distill <name>`)",
                    "将当前对话提炼保存为可复用 `$skill` (`/distill <name>`)",
                ),
                None,
            ));
            cmds.push((
                "/tree",
                tr(
                    locale,
                    "Toggle Event Tree & Blackboard inspector in right dock",
                    "打开或关闭右侧事件树与共享黑板面板",
                ),
                None,
            ));
            cmds.push((
                "/agent",
                tr(
                    locale,
                    "Switch backend (`/agent native|claude|codex|antigravity|zcode|pi`)",
                    "切换执行智能体 (`/agent native|claude|codex|antigravity|zcode|pi`)",
                ),
                None,
            ));
            cmds.push((
                "/commit",
                tr(
                    locale,
                    "Open Git modal or commit staged changes (`/commit <msg>`)",
                    "打开 Git 操作弹窗或直接提交已暂存更改 (`/commit <msg>`)",
                ),
                None,
            ));
            cmds.push((
                "/doctor",
                tr(
                    locale,
                    "Open Environment & Self-Check to audit missing tools/keys and one-click repair",
                    "打开环境自检页面，检测缺失工具或凭据并一键修复",
                ),
                None,
            ));
            cmds.push((
                "/daemon",
                tr(
                    locale,
                    "Start or connect local unified `qioqiod` daemon",
                    "启动或连接本地统一网关服务 `qioqiod`",
                ),
                None,
            ));
            cmds.push((
                "/status",
                tr(
                    locale,
                    "Refresh Git diff, Gateway health, and hosted sessions",
                    "刷新 Git 变更、网关健康状态与托管会话",
                ),
                None,
            ));

            for (command, description, shortcut) in cmds.into_iter().filter(|(c, d, _)| {
                query.is_empty()
                    || c.to_ascii_lowercase().contains(&query)
                    || d.to_ascii_lowercase().contains(&query)
            }) {
                let st = app_state.clone();
                let inp = composer_input.clone();
                container = container.child(
                    h_flex()
                        .id(ElementId::Name(format!("sc-{command}").into()))
                        .cursor_pointer()
                        .px_2p5()
                        .py_1p5()
                        .rounded_lg()
                        .justify_between()
                        .hover(|s| s.bg(palette.bg_row_hover))
                        .on_click(move |_, window, cx| {
                            inp.update(cx, |i, cx| {
                                i.set_value("", window, cx);
                            });
                            st.update(cx, |s, cx| {
                                s.store.composer_popup = None;
                                s.store.composer_popup_query.clear();
                                s.submit_prompt_and_stream(command.to_string(), cx);
                            });
                        })
                        .child(
                            h_flex()
                                .gap_2()
                                .child(
                                    div()
                                        .text_size(palette.fonts.xs)
                                        .font_weight(gpui_kit::FontWeight::MEDIUM)
                                        .text_color(palette.accent)
                                        .child(command),
                                )
                                .child(
                                    div()
                                        .text_size(palette.fonts.xs)
                                        .text_color(palette.text_secondary)
                                        .child(description),
                                ),
                        )
                        .when_some(shortcut, |row, key| {
                            row.child(
                                div()
                                    .text_size(palette.fs(10.5))
                                    .text_color(palette.text_muted)
                                    .child(key),
                            )
                        }),
                );
            }
        }
        ComposerPopupKind::PullRequest => {
            let candidates: Vec<(String, String)> = if !recent_commits.is_empty() {
                recent_commits
                    .into_iter()
                    .filter(|(sha, subj)| {
                        query.is_empty()
                            || sha.to_ascii_lowercase().contains(&query)
                            || subj.to_ascii_lowercase().contains(&query)
                    })
                    .take(8)
                    .map(|(sha, subj)| (format!("#{sha}"), subj))
                    .collect()
            } else if DesktopConfig::dev_mock_enabled() {
                sample_prs()
                    .into_iter()
                    .map(|(pr, title)| (pr.to_owned(), title.to_owned()))
                    .collect()
            } else {
                Vec::new()
            };

            if candidates.is_empty() {
                container = container.child(
                    div()
                        .px_2p5()
                        .py_1p5()
                        .text_size(palette.fonts.xs)
                        .text_color(palette.text_muted)
                        .child(tr(
                            locale,
                            "No recent Git commits in active workspace",
                            "当前工作区暂无近期 Git 提交记录",
                        )),
                );
            }
            for (ref_label, title) in candidates {
                let st = app_state.clone();
                let inp = composer_input.clone();
                let rl = ref_label.clone();
                let tl = title.clone();
                container = container.child(
                    h_flex()
                        .id(ElementId::Name(format!("pr-{ref_label}").into()))
                        .cursor_pointer()
                        .px_2p5()
                        .py_1p5()
                        .rounded_lg()
                        .justify_between()
                        .gap_2()
                        .hover(|s| s.bg(palette.bg_row_hover))
                        .on_click(move |_, window, cx| {
                            inp.update(cx, |i, cx| {
                                let cur = i.value().to_string();
                                let trimmed = cur
                                    .rsplit_once('#')
                                    .map(|(prefix, _)| prefix.to_string())
                                    .unwrap_or(cur);
                                i.set_value(trimmed, window, cx);
                            });
                            let r = rl.clone();
                            let t = tl.clone();
                            st.update(cx, |s, cx| {
                                s.store.add_composer_chip(
                                    ContextChipKind::PullRequest,
                                    &r,
                                    &t,
                                );
                                s.store.composer_popup = None;
                                s.store.composer_popup_query.clear();
                                cx.notify();
                            });
                        })
                        .child(
                            div()
                                .text_size(palette.fonts.xs)
                                .font_weight(gpui_kit::FontWeight::MEDIUM)
                                .text_color(palette.text_primary)
                                .child(ref_label),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_right()
                                .text_size(palette.fs(11.0))
                                .text_color(palette.text_muted)
                                .truncate()
                                .child(title),
                        ),
                );
            }
        }
    }

    motion::animate_popover(container, "anim-pop-composer-autocomplete")
}
