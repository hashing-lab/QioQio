//! Native GPUI `"Create Project"` (`创建项目`) modal supporting local folders, remote SSH
//! folders, and pure non-Git workspace projects without forcing `git init`.

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::{Disableable as _, Icon, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    App, ClickEvent, Entity, InteractiveElement as _, IntoElement, MouseButton, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, Window, div, px,
};

use crate::domain::ExecutionLocationKind;
use crate::i18n::tr;
use crate::infra::git::shorten_display_path;
use crate::state::AppState;
use crate::theme::DesktopPalette;
use crate::ui::context_menu::with_input_edit_context_menu;
use crate::ui::controls::{
    ControlSize, ControlTone, action_button, icon_button, style_dialog_panel,
};
use crate::ui::motion;

/// Renders the Codex-inspired native GPUI `"Create Project"` (`创建项目`) modal dialog.
pub fn render_new_project_modal(
    app_state: &Entity<AppState>,
    palette: &DesktopPalette,
    window: &mut Window,
    cx: &mut App,
) -> impl IntoElement {
    let (locale, modal) = {
        let store = &app_state.read(cx).store;
        (store.active_locale(), store.new_project_modal.clone())
    };

    let name_input = window.use_keyed_state("new-proj-name-in", cx, |window, cx| {
        InputState::new(window, cx).placeholder(tr(
            locale,
            "e.g. qioqio-harness or billing-service",
            "例如：qioqio-harness 或 billing-service",
        ))
    });
    let was_open = window.use_keyed_state("new-proj-was-open", cx, |_, _| false);
    let was_open_obs = was_open.clone();
    let _close_obs = window.use_keyed_state("new-proj-close-observer", cx, move |_, cx| {
        cx.observe(app_state, move |_obs: &mut (), state, cx| {
            if !state.read(cx).store.new_project_modal.open && *was_open_obs.read(cx) {
                was_open_obs.update(cx, |v, _| *v = false);
            }
        })
        .detach();
    });
    let name_for_enter = name_input.clone();
    let st_enter = app_state.clone();
    let was_open_enter = was_open.clone();
    let _enter_sub = window.use_keyed_state("new-proj-name-enter-sub", cx, move |window, cx| {
        window.subscribe(
            &name_for_enter,
            cx,
            move |inp, ev: &gpui_kit::component::input::InputEvent, _, cx| {
                match ev {
                    gpui_kit::component::input::InputEvent::Change => {
                        st_enter.update(cx, |_, cx| cx.notify());
                    }
                    gpui_kit::component::input::InputEvent::PressEnter { .. } => {
                        let typed_name = inp.read(cx).value().to_string();
                        let (folder, rhost) = {
                            let m = &st_enter.read(cx).store.new_project_modal;
                            (m.source_folder.clone(), m.remote_host.clone())
                        };
                        if typed_name.trim().is_empty() && folder.is_none() {
                            return;
                        }
                        let mut created = false;
                        st_enter.update(cx, |s, cx| {
                            match s.store.create_project_from_modal(
                                &typed_name,
                                folder.as_deref(),
                                rhost.as_deref(),
                            ) {
                                Ok(_) => {
                                    created = true;
                                    s.refresh_live_git_diff(cx);
                                }
                                Err(err) => {
                                    s.store.new_project_modal.error = Some(err);
                                }
                            }
                            cx.notify();
                        });
                        if created {
                            was_open_enter.update(cx, |v, _| *v = false);
                        }
                    }
                    _ => {}
                }
            },
        )
    });
    if !*was_open.read(cx) {
        name_input.update(cx, |i, cx| {
            i.set_value("", window, cx);
            i.focus(window, cx);
        });
        was_open.update(cx, |v, _| *v = true);
    }

    let current_name = name_input.read(cx).value().trim().to_owned();
    let can_submit = !current_name.is_empty() || modal.source_folder.is_some();
    let is_remote = modal.source_location == ExecutionLocationKind::RemoteSsh;

    let st_backdrop = app_state.clone();
    let st_close = app_state.clone();
    let st_loc = app_state.clone();
    let st_pick = app_state.clone();
    let st_clear_folder = app_state.clone();
    let st_submit = app_state.clone();

    let st_cancel = app_state.clone();
    let was_open_bg = was_open.clone();
    let was_open_close = was_open.clone();
    let was_open_cancel = was_open.clone();
    let was_open_submit = was_open.clone();
    let was_open_remote = was_open.clone();
    let name_for_pick = name_input.clone();
    let name_for_submit = name_input.clone();
    let source_folder_submit = modal.source_folder.clone();
    let remote_host_submit = modal.remote_host.clone();

    let vp = window.viewport_size();
    let card_w = (vp.width - px(32.0)).min(px(500.0)).max(px(300.0));
    let card_max_h = (vp.height - px(32.0)).max(px(280.0));

    let card = style_dialog_panel(
        v_flex()
            .id("new-proj-modal-card")
            .w(card_w)
            .max_h(card_max_h)
            .p_5()
            .gap_4()
            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                cx.stop_propagation();
            }),
        palette,
    )
    // 1. Header
    .child(
        h_flex()
            .w_full()
            .items_center()
            .justify_between()
            .child(
                div()
                    .text_size(palette.fonts.lg)
                    .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                    .text_color(palette.text_primary)
                    .child(tr(locale, "Create project", "创建项目")),
            )
            .child(
                icon_button(
                    "new-proj-modal-close",
                    LucideIcon::X,
                    ControlSize::Compact,
                    palette,
                )
                .on_click(move |_: &ClickEvent, _, cx| {
                    was_open_close.update(cx, |v, _| *v = false);
                    st_close.update(cx, |s, cx| {
                        s.store.new_project_modal.open = false;
                        s.store.new_project_modal.error = None;
                        cx.notify();
                    });
                }),
            ),
    )
    // 2. Project Name input with leading folder badge
    .child(
        v_flex()
            .w_full()
            .min_w_0()
            .gap_1p5()
            .child(
                div()
                    .text_size(palette.fonts.xs)
                    .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                    .text_color(palette.text_primary)
                    .child(tr(locale, "Project name", "项目名称")),
            )
            .child(
                h_flex()
                    .w_full()
                    .min_w_0()
                    .px_2p5()
                    .py_1()
                    .gap_2()
                    .items_center()
                    .rounded_xl()
                    .bg(palette.bg_surface)
                    .border_1()
                    .border_color(palette.border)
                    .child(
                        Icon::new(LucideIcon::Folder)
                            .size(palette.icon(15.0))
                            .text_color(palette.text_secondary),
                    )
                    .child(
                        div()
                            .w(px(1.0))
                            .h(px(16.0))
                            .flex_shrink_0()
                            .bg(palette.border_subtle),
                    )
                    .child(
                        div()
                            .id("new-proj-name-wrap")
                            .flex_1()
                            .min_w_0()
                            .test_support()
                            .child(with_input_edit_context_menu(
                                Input::new(&name_input).small(),
                                &name_input,
                                app_state,
                            )),
                    ),
            ),
    )
    // 3. Optional Source Folder drop / picker card (Local or Remote SSH, non-Git friendly)
    .child(
        v_flex()
            .w_full()
            .min_w_0()
            .gap_1p5()
            .child(
                div()
                    .text_size(palette.fonts.xs)
                    .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                    .text_color(palette.text_primary)
                    .child(tr(locale, "Source folder", "源文件夹")),
            )
            .child(
                v_flex()
                    .w_full()
                    .min_w_0()
                    .p_3p5()
                    .gap_3()
                    .items_center()
                    .rounded_xl()
                    .bg(palette.bg_canvas)
                    .border_1()
                    .border_color(palette.border_subtle)
                    .when_some(modal.source_folder.clone(), |box_c, folder| {
                        let short = shorten_display_path(std::path::Path::new(&folder));
                        let base = std::path::Path::new(&folder)
                            .file_name()
                            .and_then(|n| n.to_str())
                            .unwrap_or(&folder)
                            .to_owned();
                        box_c.child(
                            h_flex()
                                .w_full()
                                .min_w_0()
                                .gap_2p5()
                                .items_center()
                                .justify_between()
                                .child(
                                    h_flex()
                                        .flex_1()
                                        .min_w_0()
                                        .items_center()
                                        .gap_2()
                                        .child(
                                            Icon::new(LucideIcon::FolderOpen)
                                                .size(palette.icon(15.0))
                                                .text_color(palette.accent),
                                        )
                                        .child(
                                            v_flex()
                                                .flex_1()
                                                .min_w_0()
                                                .gap(px(1.0))
                                                .child(
                                                    div()
                                                        .truncate()
                                                        .text_size(palette.fonts.xs)
                                                        .font_weight(gpui_kit::FontWeight::MEDIUM)
                                                        .text_color(palette.text_primary)
                                                        .child(base),
                                                )
                                                .child(
                                                    div()
                                                        .truncate()
                                                        .text_size(palette.fonts.micro)
                                                        .text_color(palette.text_muted)
                                                        .child(short),
                                                ),
                                        ),
                                )
                                .child(
                                    icon_button(
                                        "new-proj-clear-folder",
                                        LucideIcon::X,
                                        ControlSize::Compact,
                                        palette,
                                    )
                                    .tooltip(tr(locale, "Remove folder", "移除文件夹"))
                                    .on_click(move |_, _, cx| {
                                        st_clear_folder.update(cx, |s, cx| {
                                            s.store.new_project_modal.source_folder = None;
                                            s.store.new_project_modal.remote_host = None;
                                            cx.notify();
                                        });
                                    }),
                                ),
                        )
                    })
                    .when(modal.source_folder.is_none(), |box_c| {
                        let next_loc = if is_remote {
                            ExecutionLocationKind::Local
                        } else {
                            ExecutionLocationKind::RemoteSsh
                        };
                        let loc_label = modal.source_location.label_for(locale);
                        box_c
                            .child(
                                h_flex()
                                    .items_center()
                                    .justify_center()
                                    .gap_1()
                                    .child(
                                        div()
                                            .text_size(palette.fonts.xs)
                                            .text_color(palette.text_secondary)
                                            .child(tr(locale, "Add folder on", "在")),
                                    )
                                    .child(
                                        h_flex()
                                            .id("new-proj-location-toggle")
                                            .cursor_pointer()
                                            .px_1p5()
                                            .py_0p5()
                                            .gap_1()
                                            .items_center()
                                            .rounded_md()
                                            .hover(|s| s.bg(palette.bg_row_hover))
                                            .on_click(move |_, _, cx| {
                                                st_loc.update(cx, |s, cx| {
                                                    s.store.new_project_modal.source_location =
                                                        next_loc;
                                                    cx.notify();
                                                });
                                            })
                                            .child(
                                                div()
                                                    .text_size(palette.fonts.xs)
                                                    .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                                    .text_color(palette.text_primary)
                                                    .child(loc_label),
                                            )
                                            .child(
                                                Icon::new(LucideIcon::ChevronDown)
                                                    .size(palette.icon(12.0))
                                                    .text_color(palette.text_muted),
                                            )
                                            .test_support(),
                                    )
                                    .when(locale == crate::i18n::Locale::ZhCn, |row| {
                                        row.child(
                                            div()
                                                .text_size(palette.fonts.xs)
                                                .text_color(palette.text_secondary)
                                                .child("上添加文件夹"),
                                        )
                                    }),
                            )
                            .child(
                                action_button(
                                    "new-proj-add-folder",
                                    tr(locale, "Add", "添加"),
                                    ControlTone::Secondary,
                                    ControlSize::Compact,
                                    palette,
                                )
                                .icon(Icon::new(LucideIcon::FolderPlus))
                                .on_click(move |_, window, cx| {
                                    if is_remote {
                                        was_open_remote.update(cx, |v, _| *v = false);
                                        st_pick.update(cx, |s, cx| {
                                            s.store.new_project_modal.open = false;
                                            s.open_remote_ssh_modal(cx);
                                        });
                                        return;
                                    }
                                    let rx = cx.prompt_for_paths(gpui_kit::PathPromptOptions {
                                        files: false,
                                        directories: true,
                                        multiple: false,
                                        prompt: Some(
                                            tr(
                                                locale,
                                                "Select source folder for project",
                                                "选择项目源文件夹",
                                            )
                                            .into(),
                                        ),
                                    });
                                    let weak = st_pick.downgrade();
                                    let name_in_async = name_for_pick.clone();
                                    window
                                        .spawn(cx, async move |cx| {
                                            if let Ok(Ok(Some(paths))) = rx.await
                                                && let Some(dir) = paths.into_iter().next()
                                            {
                                                let dir_str = dir.display().to_string();
                                                let basename = dir
                                                    .file_name()
                                                    .and_then(|n| n.to_str())
                                                    .unwrap_or("")
                                                    .to_owned();
                                                let _ = cx.update(|win, cx| {
                                                    if name_in_async
                                                        .read(cx)
                                                        .value()
                                                        .trim()
                                                        .is_empty()
                                                        && !basename.is_empty()
                                                    {
                                                        name_in_async.update(cx, |i, cx| {
                                                            i.set_value(basename.clone(), win, cx);
                                                        });
                                                    }
                                                });
                                                let _ = weak.update(cx, |s, cx| {
                                                    s.store.new_project_modal.source_folder =
                                                        Some(dir_str);
                                                    s.store.new_project_modal.error = None;
                                                    cx.notify();
                                                });
                                            }
                                        })
                                        .detach();
                                }),
                            )
                    }),
            ),
    )
    // 4. Concise non-Git folder helper (flat text, no nested banner box)
    .child(
        div()
            .w_full()
            .text_size(palette.fonts.micro)
            .text_color(palette.text_muted)
            .child(tr(
                locale,
                "Attach a local or SSH folder (Git repository optional) to group threads and files.",
                "可绑定本地或远程 SSH 目录（不强制 Git 仓库），用于归类对话与工作区文件。",
            )),
    )
    // Validation error (if any)
    .when_some(modal.error.clone(), |col, err| {
        col.child(
            div()
                .w_full()
                .px_3()
                .py_2()
                .rounded_lg()
                .bg(palette.danger.opacity(0.08))
                .border_1()
                .border_color(palette.danger.opacity(0.24))
                .text_size(palette.fonts.xs)
                .text_color(palette.danger)
                .child(err),
        )
    })
    // 5. Footer CTA
    .child(
        h_flex()
            .w_full()
            .pt_1()
            .justify_end()
            .items_center()
            .gap_2()
            .child(
                action_button(
                    "new-proj-cancel",
                    tr(locale, "Cancel", "取消"),
                    ControlTone::Ghost,
                    ControlSize::Default,
                    palette,
                )
                .on_click(move |_: &ClickEvent, _, cx| {
                    was_open_cancel.update(cx, |v, _| *v = false);
                    st_cancel.update(cx, |s, cx| {
                        s.store.new_project_modal.open = false;
                        s.store.new_project_modal.error = None;
                        cx.notify();
                    });
                }),
            )
            .child(
                action_button(
                    "new-proj-submit",
                    tr(locale, "Create project", "创建项目"),
                    ControlTone::Primary,
                    ControlSize::Default,
                    palette,
                )
                .disabled(!can_submit)
                .on_click(move |_, _, cx| {
                    let typed_name = name_for_submit.read(cx).value().to_string();
                    let folder = source_folder_submit.clone();
                    let rhost = remote_host_submit.clone();
                    let mut created = false;
                    st_submit.update(cx, |s, cx| {
                        match s.store.create_project_from_modal(
                            &typed_name,
                            folder.as_deref(),
                            rhost.as_deref(),
                        ) {
                            Ok(_) => {
                                created = true;
                                s.refresh_live_git_diff(cx);
                            }
                            Err(err) => {
                                s.store.new_project_modal.error = Some(err);
                            }
                        }
                        cx.notify();
                    });
                    if created {
                        was_open_submit.update(cx, |v, _| *v = false);
                    }
                }),
            ),
    );

    crate::ui::controls::clip_to_window_corners(
        div()
            .id("new-proj-modal-backdrop")
            .absolute()
            .inset_0()
            .occlude()
            .bg(palette.modal_scrim()),
        window,
        cx,
    )
        .flex()
        .items_center()
        .justify_center()
        .on_mouse_down(MouseButton::Left, move |_, _, cx| {
            was_open_bg.update(cx, |v, _| *v = false);
            st_backdrop.update(cx, |s, cx| {
                s.store.new_project_modal.open = false;
                s.store.new_project_modal.error = None;
                cx.notify();
            });
        })
        .child(motion::animate_modal_card(card, "anim-new-proj-modal"))
}
