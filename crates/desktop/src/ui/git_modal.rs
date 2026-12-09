use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::{Icon, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    App, ElementId, Entity, InteractiveElement as _, IntoElement, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, Window, div, px, rgba,
};

use crate::i18n::{Locale, tr};
use crate::state::AppState;
use crate::theme::DesktopPalette;
use crate::ui::controls::{ControlSize, ControlTone, action_button, icon_button};

pub fn render_git_modal(
    app_state: &Entity<AppState>,
    commit_input: &Entity<InputState>,
    palette: &DesktopPalette,
    _window: &mut Window,
    cx: &App,
) -> impl IntoElement {
    let store = &app_state.read(cx).store;
    let locale = store.active_locale();
    let is_real_repo = store.active_workdir().is_some();
    let workspace_locked = store.is_active_thread_workspace_locked();
    let active_worktree = store.active_thread().and_then(|t| match &t.workspace_strategy {
        crate::domain::WorkspaceStrategy::Worktree { branch, path } => {
            Some((branch.clone(), path.clone()))
        }
        crate::domain::WorkspaceStrategy::Local => None,
    });
    let branch = active_worktree
        .as_ref()
        .map(|(b, _)| b.clone())
        .filter(|b| !b.trim().is_empty())
        .or_else(|| store.active_project().map(|p| p.default_branch.clone()))
        .or_else(|| {
            store
                .active_thread()
                .map(|t| t.workspace_strategy.short_badge_for(locale))
        })
        .unwrap_or_else(|| "main".to_string());
    let files = store.active_diffs().to_vec();
    let branches = store.git_branches.clone();
    let staged_count = files.iter().filter(|f| f.staged).count();

    let st_bg = app_state.clone();
    let st_close = app_state.clone();
    let st_commit = app_state.clone();
    let st_pr = app_state.clone();
    let inp_commit = commit_input.clone();
    let inp_pr = commit_input.clone();
    let branch_pr = branch.clone();

    div()
        .id("git-modal-backdrop")
        .absolute()
        .inset_0()
        .bg(rgba(0x00000088))
        .flex()
        .items_center()
        .justify_center()
        .on_click(move |_, _, cx| {
            st_bg.update(cx, |s, cx| {
                s.store.git_modal_open = false;
                cx.notify();
            });
        })
        .child(crate::ui::motion::animate_modal_card(
            v_flex()
                .id("git-modal-card")
                .w(px(520.0))
                .p_4()
                .gap_3()
                .rounded_xl()
                .bg(palette.bg_surface_elevated)
                .border_1()
                .border_color(palette.border)
                .on_click(|_, _, _| {})
                .child(
                    h_flex()
                        .items_center()
                        .justify_between()
                        .child(
                            h_flex()
                                .items_center()
                                .gap_2()
                                .child(
                                    Icon::new(LucideIcon::GitPullRequest)
                                        .size(palette.icon(15.0))
                                        .text_color(palette.accent),
                                )
                                .child(
                                    div()
                                        .text_size(palette.fonts.sm)
                                        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                        .text_color(palette.text_primary)
                                        .child(match locale {
                                            Locale::ZhCn => format!("Git 操作 · {branch}"),
                                            Locale::EnUs => format!("Git Actions · {branch}"),
                                        }),
                                ),
                        )
                        .child(
                            icon_button(
                                "git-modal-close",
                                LucideIcon::X,
                                ControlSize::Compact,
                                palette,
                            )
                            .on_click(move |_, _, cx| {
                                st_close.update(cx, |s, cx| {
                                    s.store.git_modal_open = false;
                                    cx.notify();
                                });
                            }),
                        ),
                )
                .when_some(active_worktree, |card, (wt_branch, wt_path)| {
                    let st_merge = app_state.clone();
                    let st_rm = app_state.clone();
                    card.child(
                        h_flex()
                            .p_2p5()
                            .rounded_md()
                            .bg(palette.bg_surface)
                            .border_1()
                            .border_color(palette.border_subtle)
                            .justify_between()
                            .items_center()
                            .gap_2()
                            .child(
                                v_flex()
                                    .min_w_0()
                                    .flex_1()
                                    .gap_0p5()
                                    .child(
                                        div()
                                            .text_size(palette.fonts.xs)
                                            .font_weight(gpui_kit::FontWeight::MEDIUM)
                                            .text_color(palette.text_primary)
                                            .child(match locale {
                                                Locale::ZhCn => {
                                                    format!("隔离 Worktree · {wt_branch}")
                                                }
                                                Locale::EnUs => {
                                                    format!("Isolated Worktree · {wt_branch}")
                                                }
                                            }),
                                    )
                                    .child(
                                        div()
                                            .text_size(palette.fs(11.0))
                                            .text_color(palette.text_muted)
                                            .truncate()
                                            .child(wt_path),
                                    ),
                            )
                            .child(
                                h_flex()
                                    .gap_1p5()
                                    .flex_shrink_0()
                                    .child(
                                        action_button(
                                            "git-wt-merge",
                                            tr(locale, "Merge to Base", "合并到主分支"),
                                            ControlTone::Secondary,
                                            ControlSize::Compact,
                                            palette,
                                        )
                                        .on_click(move |_, _, cx| {
                                            st_merge.update(cx, |s, cx| {
                                                s.merge_active_worktree_live(cx);
                                            });
                                        }),
                                    )
                                    .child(
                                        action_button(
                                            "git-wt-remove",
                                            tr(locale, "Remove", "移除"),
                                            ControlTone::Ghost,
                                            ControlSize::Compact,
                                            palette,
                                        )
                                        .on_click(move |_, _, cx| {
                                            st_rm.update(cx, |s, cx| {
                                                s.remove_active_worktree_live(cx);
                                            });
                                        }),
                                    ),
                            ),
                    )
                })
                .when(!workspace_locked && is_real_repo && !branches.is_empty(), |card| {
                    let cur_branch = branch.clone();
                    card.child(
                        v_flex()
                            .gap_1()
                            .child(
                                div()
                                    .text_size(palette.fonts.xs)
                                    .text_color(palette.text_muted)
                                    .child(match locale {
                                        Locale::ZhCn => format!("本地分支 ({})", branches.len()),
                                        Locale::EnUs => {
                                            format!("Local branches ({})", branches.len())
                                        }
                                    }),
                            )
                            .child(
                                h_flex()
                                    .flex_wrap()
                                    .gap_1p5()
                                    .children(branches.into_iter().take(12).map(|b| {
                                        let is_cur = b == cur_branch;
                                        let st_br = app_state.clone();
                                        let br_name = b.clone();
                                        div()
                                            .id(ElementId::Name(format!("git-br-{b}").into()))
                                            .cursor_pointer()
                                            .px_2()
                                            .py_0p5()
                                            .rounded_md()
                                            .text_size(palette.fs(11.0))
                                            .border_1()
                                            .border_color(if is_cur {
                                                palette.accent
                                            } else {
                                                palette.border_subtle
                                            })
                                            .bg(if is_cur {
                                                palette.bg_row_active
                                            } else {
                                                palette.bg_surface
                                            })
                                            .text_color(if is_cur {
                                                palette.text_primary
                                            } else {
                                                palette.text_secondary
                                            })
                                            .hover(|s| s.bg(palette.bg_row_hover))
                                            .on_click(move |_, _, cx| {
                                                if !is_cur {
                                                    let target = br_name.clone();
                                                    st_br.update(cx, |s, cx| {
                                                        s.checkout_branch_live(target, cx);
                                                    });
                                                }
                                            })
                                            .child(b)
                                    })),
                            ),
                    )
                })
                .child(
                    v_flex()
                        .gap_1()
                        .child(
                            div()
                                .text_size(palette.fonts.xs)
                                .text_color(palette.text_muted)
                                .child(match locale {
                                    Locale::ZhCn => format!(
                                        "变更文件（已暂存 {staged_count}/{}）",
                                        files.len()
                                    ),
                                    Locale::EnUs => format!(
                                        "Changed files ({staged_count}/{} staged)",
                                        files.len()
                                    ),
                                }),
                        )
                        .children(files.into_iter().map(|f| {
                            let fid = f.id.clone();
                            let st_tog = app_state.clone();
                            h_flex()
                                .id(ElementId::Name(format!("git-modal-file-{}", f.id).into()))
                                .cursor_pointer()
                                .justify_between()
                                .px_2()
                                .py_1()
                                .rounded_md()
                                .bg(palette.bg_surface)
                                .hover(|s| s.bg(palette.bg_row_hover))
                                .text_size(palette.fonts.xs)
                                .on_click(move |_, _, cx| {
                                    let id = fid.clone();
                                    st_tog.update(cx, |s, cx| {
                                        s.toggle_diff_file_staged_live(id, cx);
                                    });
                                })
                                .child(div().text_color(palette.text_primary).child(f.path))
                                .child(
                                    div()
                                        .text_color(if f.staged {
                                            palette.success
                                        } else {
                                            palette.text_muted
                                        })
                                        .child(if f.staged {
                                            tr(locale, "Staged", "已暂存")
                                        } else {
                                            tr(locale, "Unstaged", "未暂存")
                                        }),
                                )
                        })),
                )
                .child(
                    v_flex()
                        .gap_1()
                        .child(
                            div()
                                .text_size(palette.fonts.xs)
                                .text_color(palette.text_secondary)
                                .child(tr(locale, "Commit / PR Title", "提交信息 / PR 标题")),
                        )
                        .child(crate::ui::context_menu::with_input_edit_context_menu(
                            Input::new(commit_input).small(),
                            commit_input,
                            app_state,
                        )),
                )
                .child(
                    h_flex()
                        .justify_end()
                        .gap_2()
                        .child(
                            action_button(
                                "git-commit-go",
                                tr(locale, "Commit", "提交"),
                                ControlTone::Secondary,
                                ControlSize::Default,
                                palette,
                            )
                            .on_click(move |_, window, cx| {
                                let msg = inp_commit.read(cx).value().to_string();
                                inp_commit.update(cx, |i, cx| i.set_value("", window, cx));
                                st_commit.update(cx, |s, cx| {
                                    s.commit_active_project_live(msg, cx);
                                });
                            }),
                        )
                        .child(
                            action_button(
                                "git-pr-go",
                                tr(locale, "Push & Create PR", "推送并创建 PR"),
                                ControlTone::Primary,
                                ControlSize::Default,
                                palette,
                            )
                            .icon(Icon::new(LucideIcon::GitPullRequest))
                            .on_click(move |_, _, cx| {
                                let msg = inp_pr.read(cx).value().to_string();
                                let title = if msg.trim().is_empty() {
                                    format!("feat: {branch_pr}")
                                } else {
                                    msg
                                };
                                st_pr.update(cx, |s, cx| {
                                    s.store.git_modal_open = false;
                                    s.push_and_create_pr_live(title, cx);
                                    cx.notify();
                                });
                            }),
                        ),
                ),
            "anim-git-modal-card",
        ))
}
