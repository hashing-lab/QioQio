//! Antigravity / Codex-inspired `+` ("Add Context & Capabilities") popover in the Composer.
//!
//! Replaces the single-action OS file picker click on `+` (`cmp-attach-btn`) with a structured
//! floating menu covering files/images, folders, `@` mentions, `$` skills, `/` commands, `#` git
//! commits/PRs, plus live session capabilities (Deep Research, Collaborators, Modules, Extensions).

use gpui_kit::SharedString;

use super::*;
use crate::domain::ResearchTier;
use crate::ui::controls::{
    FLOATING_BUBBLE_PADDING, bubble_divider, bubble_menu_row, bubble_section_heading,
    style_floating_bubble,
};

fn spawn_path_picker(
    app_state: Entity<AppState>,
    files: bool,
    directories: bool,
    prompt_text: &'static str,
    locale: Locale,
    cx: &mut App,
) {
    let draft_thread = app_state.read(cx).store.active_thread_id.clone();
    let rx = cx.prompt_for_paths(PathPromptOptions {
        files,
        directories,
        multiple: true,
        prompt: Some(prompt_text.into()),
    });
    let weak = app_state.downgrade();
    cx.spawn(async move |cx| match rx.await {
        Ok(Ok(Some(paths))) => {
            let _ = weak.update(cx, |s, cx| {
                let added = s.store.add_composer_files_for_draft(draft_thread, &paths);
                if added > 0 {
                    s.store.push_toast(
                        ToastLevel::Success,
                        match locale {
                            Locale::EnUs => format!("Attached {added} item(s)"),
                            Locale::ZhCn => format!("已添加 {added} 个附件"),
                        },
                        None,
                    );
                }
                cx.notify();
            });
        }
        Ok(Err(err)) => {
            let _ = weak.update(cx, |s, cx| {
                s.store.push_toast(
                    ToastLevel::Error,
                    tr(locale, "File picker unavailable", "文件选择器不可用"),
                    Some(err.to_string()),
                );
                cx.notify();
            });
        }
        _ => {}
    })
    .detach();
}

fn insert_trigger_and_open_popup(
    app_state: &Entity<AppState>,
    composer_input: &Entity<TextareaState>,
    trigger: char,
    kind: ComposerPopupKind,
    window: &mut Window,
    cx: &mut App,
) {
    let current = composer_input.read(cx).value().to_string();
    let mut next = current;
    if trigger == '/' && !next.trim().is_empty() {
        // Slash commands only activate at the start of the composer input.
        next = format!("/{next}");
    } else if next.is_empty() {
        next.push(trigger);
    } else if next.ends_with(char::is_whitespace) {
        next.push(trigger);
    } else {
        next.push(' ');
        next.push(trigger);
    }
    let token_start = if trigger == '/' {
        0
    } else {
        next.len().saturating_sub(trigger.len_utf8())
    };
    let token_end = if trigger == '/' { 1 } else { next.len() };

    composer_input.update(cx, |inp, cx| {
        inp.set_value(next.clone(), window, cx);
        let end_line = next.lines().count().saturating_sub(1);
        let end_col = next
            .rsplit('\n')
            .next()
            .map_or(0, |last| last.chars().count());
        inp.set_cursor_position(
            Position {
                line: end_line as u32,
                character: end_col as u32,
            },
            window,
            cx,
        );
        inp.focus(window, cx);
    });

    app_state.update(cx, |s, cx| {
        s.store.reset_prompt_history_navigation();
        s.store.composer_popup = Some(kind);
        s.store.composer_popup_query.clear();
        s.store.composer_popup_selected = 0;
        s.store.composer_popup_token_range = Some(token_start..token_end);
        cx.notify();
    });
}

fn menu_icon(icon: LucideIcon, active: bool, palette: &DesktopPalette) -> gpui_kit::AnyElement {
    Icon::new(icon)
        .size(palette.icon(14.0))
        .text_color(if active {
            palette.accent
        } else {
            palette.text_secondary
        })
        .into_any_element()
}

/// Builds the `+` Composer FloatingPopover (`cmp-attach-btn`) with grouped context sources
/// and live session capabilities.
#[allow(clippy::too_many_arguments)]
pub(super) fn build_add_context_popover(
    app_state: &Entity<AppState>,
    composer_input: &Entity<TextareaState>,
    is_room_thread: bool,
    room_member_count: usize,
    skills_count: usize,
    research_tier: ResearchTier,
    session_mod_overrides: usize,
    locale: Locale,
    palette: DesktopPalette,
) -> FloatingPopover {
    let st = app_state.clone();
    let input = composer_input.clone();

    let trigger_btn = icon_button(
        "cmp-attach-btn",
        LucideIcon::Plus,
        ControlSize::Compact,
        &palette,
    )
    .accessibility_label(tr(locale, "Add context and capabilities", "添加上下文与能力"))
    .tooltip(tr(
        locale,
        "Add context, mentions, skills, or capabilities",
        "添加文件、提及、技能或能力",
    ));

    FloatingPopover::new("cmp-add-context-popover")
        .placement(Placement::Top)
        .align(Align::Start)
        .offset(px(6.0))
        .trigger(trigger_btn)
        .content(move |_, _, cx| {
            let pop = cx.entity();
            let deep_active = research_tier != ResearchTier::Off;
            let research_meta: Option<SharedString> = match research_tier {
                ResearchTier::Off => None,
                ResearchTier::Fast => Some(tr(locale, "Quick", "快速").into()),
                ResearchTier::Deep => Some(tr(locale, "On", "已开启").into()),
            };
            let skills_meta: SharedString = if skills_count > 0 {
                format!("$ · {skills_count}").into()
            } else {
                "$".into()
            };
            let room_meta: Option<SharedString> = if is_room_thread && room_member_count > 0 {
                Some(room_member_count.to_string().into())
            } else {
                None
            };
            let mods_meta: Option<SharedString> =
                (session_mod_overrides > 0).then(|| session_mod_overrides.to_string().into());

            let st_files = st.clone();
            let pop_files = pop.clone();
            let st_folder = st.clone();
            let pop_folder = pop.clone();
            let st_mention = st.clone();
            let inp_mention = input.clone();
            let pop_mention = pop.clone();
            let st_skill = st.clone();
            let inp_skill = input.clone();
            let pop_skill = pop.clone();
            let st_cmd = st.clone();
            let inp_cmd = input.clone();
            let pop_cmd = pop.clone();
            let st_pr = st.clone();
            let inp_pr = input.clone();
            let pop_pr = pop.clone();
            let st_research = st.clone();
            let pop_research = pop.clone();
            let st_room = st.clone();
            let pop_room = pop.clone();
            let st_mods = st.clone();
            let pop_mods = pop.clone();
            let st_ext = st.clone();
            let pop_ext = pop.clone();

            motion::animate_popover_for(
                style_floating_bubble(
                    v_flex()
                        .id("cmp-add-context-menu")
                        .w(px(244.0))
                        .p(px(FLOATING_BUBBLE_PADDING))
                        .gap(px(2.0))
                        .child(bubble_section_heading(
                            tr(locale, "Add Context", "添加上下文"),
                            &palette,
                        ))
                        .child(bubble_menu_row(
                            "cmp-add-files",
                            Some(menu_icon(LucideIcon::Paperclip, false, &palette)),
                            tr(locale, "Files & images", "添加照片和文件"),
                            None,
                            None,
                            false,
                            None,
                            &palette,
                            move |window, cx| {
                                pop_files.update(cx, |p, cx| p.dismiss(window, cx));
                                spawn_path_picker(
                                    st_files.clone(),
                                    true,
                                    false,
                                    tr(locale, "Select files to attach", "选择要附加的文件"),
                                    locale,
                                    cx,
                                );
                            },
                        ))
                        .child(bubble_menu_row(
                            "cmp-add-folder",
                            Some(menu_icon(LucideIcon::Folder, false, &palette)),
                            tr(locale, "Folder", "添加文件夹"),
                            None,
                            None,
                            false,
                            None,
                            &palette,
                            move |window, cx| {
                                pop_folder.update(cx, |p, cx| p.dismiss(window, cx));
                                spawn_path_picker(
                                    st_folder.clone(),
                                    false,
                                    true,
                                    tr(locale, "Select folder to attach", "选择要附加的文件夹"),
                                    locale,
                                    cx,
                                );
                            },
                        ))
                        .child(bubble_menu_row(
                            "cmp-add-mention",
                            Some(menu_icon(LucideIcon::AtSign, false, &palette)),
                            if is_room_thread {
                                tr(locale, "Mentions (members & files)", "提及成员与文件")
                            } else {
                                tr(locale, "Mentions (files & assets)", "引用文件与资产")
                            },
                            Some("@".into()),
                            None,
                            false,
                            None,
                            &palette,
                            move |window, cx| {
                                pop_mention.update(cx, |p, cx| p.dismiss(window, cx));
                                insert_trigger_and_open_popup(
                                    &st_mention,
                                    &inp_mention,
                                    '@',
                                    ComposerPopupKind::MentionFile,
                                    window,
                                    cx,
                                );
                            },
                        ))
                        .child(bubble_menu_row(
                            "cmp-add-skill",
                            Some(menu_icon(LucideIcon::Sparkles, false, &palette)),
                            tr(locale, "Skills", "调用技能"),
                            Some(skills_meta),
                            None,
                            false,
                            None,
                            &palette,
                            move |window, cx| {
                                pop_skill.update(cx, |p, cx| p.dismiss(window, cx));
                                insert_trigger_and_open_popup(
                                    &st_skill,
                                    &inp_skill,
                                    '$',
                                    ComposerPopupKind::Skill,
                                    window,
                                    cx,
                                );
                            },
                        ))
                        .child(bubble_menu_row(
                            "cmp-add-command",
                            Some(menu_icon(LucideIcon::SquareTerminal, false, &palette)),
                            tr(locale, "Actions & commands", "快捷命令"),
                            Some("/".into()),
                            None,
                            false,
                            None,
                            &palette,
                            move |window, cx| {
                                pop_cmd.update(cx, |p, cx| p.dismiss(window, cx));
                                insert_trigger_and_open_popup(
                                    &st_cmd,
                                    &inp_cmd,
                                    '/',
                                    ComposerPopupKind::SlashCommand,
                                    window,
                                    cx,
                                );
                            },
                        ))
                        .child(bubble_menu_row(
                            "cmp-add-pr",
                            Some(menu_icon(LucideIcon::GitPullRequest, false, &palette)),
                            tr(locale, "Commits & diffs", "引用提交记录"),
                            Some("#".into()),
                            None,
                            false,
                            None,
                            &palette,
                            move |window, cx| {
                                pop_pr.update(cx, |p, cx| p.dismiss(window, cx));
                                insert_trigger_and_open_popup(
                                    &st_pr,
                                    &inp_pr,
                                    '#',
                                    ComposerPopupKind::PullRequest,
                                    window,
                                    cx,
                                );
                            },
                        ))
                        .child(bubble_divider(&palette))
                        .child(bubble_section_heading(
                            tr(locale, "Capabilities", "能力与扩展"),
                            &palette,
                        ))
                        .child(bubble_menu_row(
                            "cmp-add-research",
                            Some(menu_icon(LucideIcon::Globe, deep_active, &palette)),
                            tr(locale, "Deep Research", "深度研究"),
                            research_meta,
                            None,
                            deep_active,
                            None,
                            &palette,
                            move |window, cx| {
                                let next = if deep_active {
                                    ResearchTier::Off
                                } else {
                                    ResearchTier::Deep
                                };
                                st_research.update(cx, |s, cx| {
                                    s.select_research_tier(next, cx);
                                });
                                pop_research.update(cx, |p, cx| p.dismiss(window, cx));
                            },
                        ))
                        .child(bubble_menu_row(
                            "cmp-add-room",
                            Some(menu_icon(LucideIcon::Users, is_room_thread, &palette)),
                            if is_room_thread {
                                tr(locale, "Add collaborator…", "添加协作成员…")
                            } else {
                                tr(locale, "Collaborate with agents…", "添加多 Agent 协作…")
                            },
                            room_meta,
                            None,
                            false,
                            None,
                            &palette,
                            move |window, cx| {
                                st_room.update(cx, |s, cx| {
                                    let tid = s
                                        .store
                                        .active_thread_id
                                        .clone()
                                        .unwrap_or_else(|| s.store.create_thread(None, None));
                                    s.store.open_add_room_member_modal(&tid);
                                    cx.notify();
                                });
                                pop_room.update(cx, |p, cx| p.dismiss(window, cx));
                            },
                        ))
                        .child(bubble_menu_row(
                            "cmp-add-modules",
                            Some(menu_icon(
                                LucideIcon::Blocks,
                                session_mod_overrides > 0,
                                &palette,
                            )),
                            tr(locale, "Session modules…", "会话模块配置…"),
                            mods_meta,
                            None,
                            false,
                            None,
                            &palette,
                            move |window, cx| {
                                st_mods.update(cx, |s, cx| {
                                    if let Some(tid) = s.store.active_thread_id.clone() {
                                        s.store.open_modules_popup_for_session(tid);
                                    } else {
                                        s.store.navigate_to_settings_tab(
                                            crate::state::SettingsTab::Modules,
                                            0.0,
                                            false,
                                        );
                                    }
                                    cx.notify();
                                });
                                pop_mods.update(cx, |p, cx| p.dismiss(window, cx));
                            },
                        ))
                        .child(bubble_menu_row(
                            "cmp-add-extensions",
                            Some(menu_icon(LucideIcon::SlidersHorizontal, false, &palette)),
                            tr(locale, "Manage extensions…", "管理扩展与插件…"),
                            None,
                            None,
                            false,
                            None,
                            &palette,
                            move |window, cx| {
                                st_ext.update(cx, |s, cx| {
                                    s.store.integrations_tab = IntegrationsTab::Capabilities;
                                    s.store.navigate_to_settings_tab(
                                        crate::state::SettingsTab::Extensions,
                                        0.0,
                                        false,
                                    );
                                    cx.notify();
                                });
                                pop_ext.update(cx, |p, cx| p.dismiss(window, cx));
                            },
                        ))
                        .test_support(),
                    &palette,
                ),
                "anim-pop-add-context",
                Placement::Top,
            )
        })
}
