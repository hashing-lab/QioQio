use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::{Icon, Sizable as _, h_flex, v_flex};
use gpui_kit::{
    App, Entity, InteractiveElement as _, IntoElement, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, Window, div, px, rgba,
};

use crate::domain::ToastLevel;
use crate::state::AppState;
use crate::theme::T3Palette;

pub fn render_git_modal(
    app_state: &Entity<AppState>,
    commit_input: &Entity<InputState>,
    palette: &T3Palette,
    _window: &mut Window,
    cx: &App,
) -> impl IntoElement {
    let store = &app_state.read(cx).store;
    let branch = store
        .active_thread()
        .map(|t| t.workspace_strategy.short_badge())
        .unwrap_or_else(|| "main".to_string());
    let files = store.active_diffs().to_vec();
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
        .child(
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
                                        .size(px(15.0))
                                        .text_color(palette.accent),
                                )
                                .child(
                                    div()
                                        .text_sm()
                                        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                        .text_color(palette.text_primary)
                                        .child(format!("Git Actions · {branch}")),
                                ),
                        )
                        .child(
                            Button::new("git-modal-close")
                                .ghost()
                                .small()
                                .icon(Icon::new(LucideIcon::X))
                                .on_click(move |_, _, cx| {
                                    st_close.update(cx, |s, cx| {
                                        s.store.git_modal_open = false;
                                        cx.notify();
                                    });
                                }),
                        ),
                )
                .child(
                    v_flex()
                        .gap_1()
                        .child(
                            div()
                                .text_xs()
                                .text_color(palette.text_muted)
                                .child(format!(
                                    "Changed files ({staged_count}/{} staged)",
                                    files.len()
                                )),
                        )
                        .children(files.into_iter().map(|f| {
                            h_flex()
                                .justify_between()
                                .px_2()
                                .py_1()
                                .rounded_md()
                                .bg(palette.bg_surface)
                                .text_xs()
                                .child(div().text_color(palette.text_primary).child(f.path))
                                .child(
                                    div()
                                        .text_color(if f.staged {
                                            palette.success
                                        } else {
                                            palette.text_muted
                                        })
                                        .child(if f.staged { "Staged" } else { "Unstaged" }),
                                )
                        })),
                )
                .child(
                    v_flex()
                        .gap_1()
                        .child(
                            div()
                                .text_xs()
                                .text_color(palette.text_secondary)
                                .child("Commit / PR Title"),
                        )
                        .child(Input::new(commit_input).small()),
                )
                .child(
                    h_flex()
                        .justify_end()
                        .gap_2()
                        .child(
                            Button::new("git-commit-go")
                                .outline()
                                .small()
                                .label("Mock Commit & Push")
                                .on_click(move |_, _, cx| {
                                    let msg = inp_commit.read(cx).value().to_string();
                                    let title = if msg.trim().is_empty() {
                                        "feat(desktop): checkpoint update".to_string()
                                    } else {
                                        msg
                                    };
                                    st_commit.update(cx, |s, cx| {
                                        s.store.git_modal_open = false;
                                        s.store.push_toast(
                                            ToastLevel::Success,
                                            "Committed & pushed (mock)",
                                            Some(title),
                                        );
                                        cx.notify();
                                    });
                                }),
                        )
                        .child(
                            Button::new("git-pr-go")
                                .primary()
                                .small()
                                .icon(Icon::new(LucideIcon::GitPullRequest))
                                .label("Create Mock PR")
                                .on_click(move |_, _, cx| {
                                    let msg = inp_pr.read(cx).value().to_string();
                                    let title = if msg.trim().is_empty() {
                                        "feat(desktop): T3 Code GPUI workspace".to_string()
                                    } else {
                                        msg
                                    };
                                    let br = branch_pr.clone();
                                    let (rt, client) = {
                                        let s = &st_pr.read(cx).store;
                                        (s.runtime.clone(), s.http_client.clone())
                                    };
                                    let (tx, rx) = tokio::sync::oneshot::channel();
                                    rt.spawn(async move {
                                        let _ = tx
                                            .send(client.create_mock_pull_request(&br, &title).await);
                                    });
                                    let weak = st_pr.downgrade();
                                    st_pr.update(cx, |s, cx| {
                                        s.store.git_modal_open = false;
                                        cx.spawn(async move |_, cx| {
                                            if let Ok(res) = rx.await {
                                                let _ = weak.update(cx, |s, cx| {
                                                    match res {
                                                        Ok(url) => s.store.push_toast(
                                                            ToastLevel::Success,
                                                            "Pull Request Created (Mock)",
                                                            Some(url),
                                                        ),
                                                        Err(e) => s.store.push_toast(
                                                            ToastLevel::Error,
                                                            "PR Creation Failed",
                                                            Some(e.to_string()),
                                                        ),
                                                    }
                                                    cx.notify();
                                                });
                                            }
                                        })
                                        .detach();
                                        cx.notify();
                                    });
                                }),
                        ),
                ),
        )
}
