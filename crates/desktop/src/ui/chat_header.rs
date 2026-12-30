use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{Icon, Selectable as _, TitleBar, h_flex, window_paddings};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    App, AppContext as _, ElementId, Entity, FocusHandle, InteractiveElement as _, IntoElement,
    MouseButton, ParentElement as _, SharedString, StatefulInteractiveElement as _, Styled as _,
    Subscription, Window, div, px,
};

use crate::domain::{RightDockTab, ThreadTitleSource};
use crate::i18n::{Locale, UiText, t, tr};
use crate::state::{AppState, PrimaryMode, ThreadRenameSurface};
use crate::theme::DesktopPalette;
use crate::ui::brand_icons::render_brand_wordmark;
use crate::ui::context_menu::open_context_menu;
use crate::ui::controls::{ControlSize, ControlTone, action_button, icon_button, inline_label};
use crate::ui::sidebar::project_folder_icon;
use crate::ui::summary_panel::build_summary_context_menu;
use crate::ui::window_drag::use_unified_top_titlebar;

struct InlineRenameKeyedState {
    input: Entity<InputState>,
    synced_generation: u64,
    _sub: Subscription,
}

/// Reusable native GPUI inline thread rename input shared by the top chat header and sidebar rows.
/// Submitting (`Enter` or blur when edited) locks the thread title (`ThreadTitleSource::UserLocked`)
/// so background AI title generation never overwrites it again.
#[derive(gpui_kit::IntoElement)]
pub(crate) struct InlineThreadRenameInput {
    pub app_state: Entity<AppState>,
    pub seed: String,
    pub generation: u64,
    pub element_key: SharedString,
    pub palette: DesktopPalette,
    pub locale: Locale,
}

impl gpui_kit::RenderOnce for InlineThreadRenameInput {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let Self {
            app_state,
            seed,
            generation,
            element_key,
            palette,
            locale,
        } = self;

        let st_sub = app_state.clone();
        let placeholder = tr(locale, "Conversation title…", "输入会话标题…");
        let keyed = window.use_keyed_state(
            ElementId::Name(format!("{element_key}-state").into()),
            cx,
            move |window, cx| {
                let input = cx.new(|cx| InputState::new(window, cx).placeholder(placeholder));
                let st_ev = st_sub.clone();
                let sub = cx.subscribe_in(&input, window, move |_this, inp, event, _window, cx| {
                    match event {
                        InputEvent::PressEnter { .. } => {
                            let val = inp.read(cx).value().to_string();
                            st_ev.update(cx, |s, cx| {
                                if let Some(tid) = s
                                    .store
                                    .thread_rename
                                    .as_ref()
                                    .map(|r| r.thread_id.clone())
                                {
                                    if val.trim().is_empty() {
                                        s.store.cancel_renaming_thread();
                                    } else {
                                        s.store.rename_thread_manually(&tid, &val);
                                    }
                                    cx.notify();
                                }
                            });
                        }
                        InputEvent::Blur => {
                            let val = inp.read(cx).value().to_string();
                            st_ev.update(cx, |s, cx| {
                                if let Some(rename) = s.store.thread_rename.clone() {
                                    let trimmed = val.trim();
                                    if !trimmed.is_empty() && trimmed != rename.seed.trim() {
                                        s.store.rename_thread_manually(&rename.thread_id, trimmed);
                                    } else {
                                        s.store.cancel_renaming_thread();
                                    }
                                    cx.notify();
                                }
                            });
                        }
                        _ => {}
                    }
                });
                InlineRenameKeyedState {
                    input,
                    synced_generation: 0,
                    _sub: sub,
                }
            },
        );

        let input_entity = keyed.update(cx, |state, cx| {
            if state.synced_generation != generation {
                state.synced_generation = generation;
                state.input.update(cx, |inp, cx| {
                    inp.set_value(seed.clone(), window, cx);
                    inp.focus(window, cx);
                });
            }
            state.input.clone()
        });

        let st_esc = app_state;
        div()
            .id(ElementId::Name(element_key))
            .flex_1()
            .min_w(px(96.0))
            .max_w(px(360.0))
            .h(px(24.0))
            .flex()
            .items_center()
            .px_1p5()
            .rounded_md()
            .bg(palette.bg_surface)
            .border_1()
            .border_color(palette.accent)
            .on_mouse_down(MouseButton::Left, |_, window, cx| {
                window.prevent_default();
                cx.stop_propagation();
            })
            .on_click(|_, _, cx| {
                cx.stop_propagation();
            })
            .on_key_down(move |ev, _, cx| {
                if ev.keystroke.key == "escape" {
                    cx.stop_propagation();
                    st_esc.update(cx, |s, cx| {
                        s.store.cancel_renaming_thread();
                        cx.notify();
                    });
                }
            })
            .child(
                Input::new(&input_entity)
                    .appearance(false)
                    .w_full()
                    .text_size(palette.fonts.sm)
                    .text_color(palette.text_primary),
            )
            .test_support()
    }
}

/// Workspace location on the left; explicit actions and panel toggles on the right.
pub fn render_chat_header(
    app_state: &Entity<AppState>,
    right_dock_toggle_focus: &FocusHandle,
    palette: &DesktopPalette,
    window: &mut Window,
    cx: &App,
) -> impl IntoElement {
    let store = &app_state.read(cx).store;
    let locale = store.active_locale();
    let primary_mode = store.primary_mode;
    let runtime_updating = store.runtime_consistency_silent_upgrading;
    let scenario = store.active_thread()
        .and_then(|thread| thread.scenario_id.as_deref())
        .filter(|id| *id != crate::domain::DEFAULT_DESKTOP_SCENARIO_ID)
        .map(|id| crate::domain::scenario_short_badge(id, store.active_locale()));
    let sidebar_open = store.sidebar_open;
    let has_page_back = !store.page_nav_stack.is_empty();
    // The schedule editor already has a labeled parent-page action in its content.
    let schedule_editor_has_parent_action = primary_mode == PrimaryMode::Schedules
        && store.schedule_page == crate::state::app_state::SchedulePage::Editor;
    let can_back = store.can_navigate_back() || has_page_back;
    let can_fwd = store.can_navigate_forward();
    let unified_top = use_unified_top_titlebar();
    let viewport_w = f32::from(window.viewport_size().width);
    let win_insets = window_paddings(window);
    let content_w = viewport_w - f32::from(win_insets.left) - f32::from(win_insets.right);
    let left_chrome_w = if unified_top {
        0.0
    } else if sidebar_open {
        264.0
    } else {
        0.0
    };
    let window_controls_reserve = if cfg!(target_os = "macos") {
        if window.is_fullscreen() { 24.0 } else { 88.0 }
    } else {
        // 12px left TitleBar inset + up to 3 * 34px Linux/Windows caption buttons
        114.0
    };
    let approx_bar_w = (content_w - left_chrome_w - window_controls_reserve).max(260.0);
    let sb_toggle_tip = if sidebar_open {
        tr(locale, "Hide sidebar", "隐藏侧边栏")
    } else {
        tr(locale, "Show sidebar", "显示侧边栏")
    };
    let term_tip = t(locale, UiText::HeaderTerminal);

    let right_dock_open = store.right_dock_open;
    let right_dock_tip = if right_dock_open {
        tr(locale, "Hide Right Sidebar", "隐藏右侧栏")
    } else {
        tr(locale, "Show Right Sidebar", "显示右侧栏")
    };
    let terminal_open = store.terminal_open;
    let summary_mode = store.config.summary_panel_mode;
    let summary_sections = store.config.summary_sections;
    let summary_visible = summary_mode.is_visible();
    let summary_has_badge = store
        .active_thread()
        .is_some_and(|t| t.status.is_active_work())
        || store.scheduled_tasks.iter().any(|s| s.enabled);
    let summary_tip = tr(locale, "Summary Panel · right-click for modes", "摘要面板 · 右键切换模式");
    let offscreen_approvals = store.offscreen_pending_approvals_count();
    let active_thread_id = store.active_thread_id.clone();
    let active_room_member_count = store
        .active_thread()
        .map_or(0, |t| t.room_participants().len());
    let show_header_add_collaborator =
        primary_mode == PrimaryMode::Workspace && active_room_member_count <= 1;
    let remote_hub_badge = store.desktop_remote_hub.as_ref().map(|hub| {
        let pending_pairings = hub
            .pending_pairings()
            .into_iter()
            .filter(|c| c.status == qioqio_daemon::PairChallengeStatus::PendingApproval)
            .count();
        let relay_online = matches!(
            hub.relay_status,
            qioqio_daemon::RelayConnectionStatus::Connected { .. }
        );
        let label = if pending_pairings > 0 {
            match locale {
                crate::i18n::Locale::ZhCn => format!("新设备请求 ({pending_pairings})"),
                crate::i18n::Locale::EnUs => format!("Pending ({pending_pairings})"),
            }
        } else {
            match &hub.relay_status {
                qioqio_daemon::RelayConnectionStatus::Connected { online_peers, .. }
                    if *online_peers > 0 =>
                {
                    match locale {
                        crate::i18n::Locale::ZhCn => format!("远程 · {online_peers} 台"),
                        crate::i18n::Locale::EnUs => format!("Remote · {online_peers}"),
                    }
                }
                qioqio_daemon::RelayConnectionStatus::Connected { .. } => {
                    tr(locale, "Remote On", "远程已开启").to_owned()
                }
                qioqio_daemon::RelayConnectionStatus::Error { .. } => {
                    tr(locale, "Remote Offline", "远程异常").to_owned()
                }
                _ => tr(locale, "Connecting…", "远程连接中…").to_owned(),
            }
        };
        (label, pending_pairings > 0, relay_online)
    });
    let in_settings_shell = matches!(
        primary_mode,
        PrimaryMode::Settings | PrimaryMode::Resources | PrimaryMode::Integrations
    );
    let root_crumb_label = if in_settings_shell {
        t(locale, UiText::ModeSettings)
    } else {
        primary_mode.label_for(locale)
    };
    let sub_title: Option<String> = match primary_mode {
        PrimaryMode::Workspace | PrimaryMode::Schedules | PrimaryMode::RemoteAccess => None,
        PrimaryMode::Resources => Some(format!(
            "{} / {}",
            t(locale, UiText::SidebarNavProviders),
            store.resources_tab.label_for(locale)
        )),
        PrimaryMode::Integrations => Some(format!(
            "{} / {}",
            t(locale, UiText::SidebarNavAgents),
            store.integrations_tab.label_for(locale)
        )),
        PrimaryMode::Settings => Some(match store.settings_tab {
            crate::state::SettingsTab::ModelProviders => format!(
                "{} / {}",
                t(locale, UiText::SidebarNavProviders),
                store.resources_tab.label_for(locale)
            ),
            crate::state::SettingsTab::Extensions => format!(
                "{} / {}",
                t(locale, UiText::SidebarNavAgents),
                store.integrations_tab.label_for(locale)
            ),
            other => other.label_for(locale).to_owned(),
        }),
        PrimaryMode::CallTrace => store.trace_inspector.as_ref().map(|tr_state| {
            store
                .threads
                .iter()
                .find(|th| th.id == tr_state.thread_id)
                .map(|th| th.display_title(locale).to_owned())
                .unwrap_or_else(|| tr_state.thread_id.clone())
        }),
        PrimaryMode::FactCloud => Some(
            tr(locale, "OpenFact Local Fact Cloud (M15)", "OpenFact 本地事实云 (M15)").to_owned(),
        ),
        PrimaryMode::Assets => None,
    };

    let project_is_remote = store.active_project().is_some_and(crate::domain::Project::is_remote);
    let project_name = store
        .active_project()
        .map(|p| p.name.clone())
        .unwrap_or_else(|| tr(locale, "General", "普通会话").to_owned());
    let thread_title = store
        .active_thread()
        .map(|th| th.display_title(locale).to_owned())
        .unwrap_or_else(|| t(locale, UiText::HeaderNewThread).to_owned());
    let thread_title_locked = store
        .active_thread()
        .is_some_and(|th| th.title_source == ThreadTitleSource::UserLocked);
    let header_rename = store.thread_rename.as_ref().and_then(|r| {
        (active_thread_id.as_deref() == Some(r.thread_id.as_str())
            && matches!(r.surface, ThreadRenameSurface::Header))
        .then(|| (r.seed.clone(), r.generation))
    });

    let st_sb = app_state.clone();
    let st_page_back = app_state.clone();
    let st_back = app_state.clone();
    let st_fwd = app_state.clone();
    let st_new_in_proj = app_state.clone();
    let new_thread_tip = t(locale, UiText::HeaderNewThread);
    let st_appr = app_state.clone();
    let st_add_collab = app_state.clone();
    let st_remote_hub = app_state.clone();
    let st_summary = app_state.clone();
    let st_summary_ctx = app_state.clone();
    let st_term = app_state.clone();
    let st_right_dock = app_state.clone();
    let st_brand_ws = app_state.clone();

    TitleBar::new()
        .h(px(48.0))
        .w_full()
        .min_w_0()
        .overflow_hidden()
        .bg(palette.bg_titlebar)
        .when(
            !unified_top && sidebar_open,
            |this| this.rounded_tl(px(0.0)),
        )
        .border_b_1()
        .border_color(palette.border_subtle)
        .child(
            // `gpui-component`'s inner `#bar` lacks `min_w_0()`, so placing the header row
            // inside an `absolute().inset_0()` child of a `flex_1().min_w_0().relative()` slot
            // prevents long breadcrumbs/titles from expanding `#bar` and clipping `WindowControls`
            // (minimize / maximize / close) on Linux CSD or narrow/resized-sidebar layouts.
            div()
                .flex_1()
                .min_w_0()
                .h_full()
                .relative()
                .child(
                    h_flex()
                        .absolute()
                        .inset_0()
                        .min_w_0()
                        .overflow_hidden()
                        .px_3()
                        .pr_2()
                        .items_center()
                        .justify_between()
                        .gap_2()
                // Left: Sidebar open toggle (when collapsed) + `[Folder] Project / Thread`
                .child(
                    h_flex()
                        .items_center()
                        .gap_2()
                        .flex_1()
                        .min_w_0()
                        .overflow_hidden()
                        .when(unified_top, |this| {
                            this.child(
                                h_flex()
                                    .id("hdr-brand-wordmark")
                                    .flex_shrink_0()
                                    .cursor_pointer()
                                    .items_center()
                                    .px_1()
                                    .py_0p5()
                                    .rounded_md()
                                    .hover(|s| s.bg(palette.bg_row_hover))
                                    .on_mouse_down(MouseButton::Left, |_, window, _| {
                                        window.prevent_default();
                                    })
                                    .on_click(move |_, _, cx| {
                                        st_brand_ws.update(cx, |s, cx| {
                                            s.store.primary_mode = PrimaryMode::Workspace;
                                            cx.notify();
                                        });
                                    })
                                    .child(render_brand_wordmark(px(19.0), palette))
                                    .test_support(),
                            )
                            .when(primary_mode == PrimaryMode::Workspace, |row| {
                                row.child(
                                    h_flex()
                                        .id("hdr-toggle-sb")
                                        .cursor_pointer()
                                        .size(px(26.0))
                                        .rounded_md()
                                        .items_center()
                                        .justify_center()
                                        .hover(|s| s.bg(palette.bg_row_hover))
                                        .on_mouse_down(MouseButton::Left, |_, window, _| {
                                            window.prevent_default();
                                        })
                                        .on_click(move |_, _, cx| {
                                            st_sb.update(cx, |s, cx| {
                                                s.store.sidebar_open = !s.store.sidebar_open;
                                                cx.notify();
                                            });
                                        })
                                        .child(
                                            Icon::new(LucideIcon::PanelLeft)
                                                .size(palette.icon(15.0))
                                                .text_color(palette.text_secondary),
                                        )
                                        .test_support(),
                                )
                                .child(
                                    h_flex()
                                        .id("hdr-nav-back")
                                        .cursor_pointer()
                                        .size(px(24.0))
                                        .rounded_md()
                                        .items_center()
                                        .justify_center()
                                        .when(can_back, |s| s.hover(|h| h.bg(palette.bg_row_hover)))
                                        .on_mouse_down(MouseButton::Left, |_, window, _| {
                                            window.prevent_default();
                                        })
                                        .on_click(move |_, _, cx| {
                                            st_back.update(cx, |s, cx| {
                                                s.store.navigate_back();
                                                cx.notify();
                                            });
                                        })
                                        .child(
                                            Icon::new(LucideIcon::ArrowLeft)
                                                .size(palette.icon(14.0))
                                                .text_color(if can_back {
                                                    palette.text_secondary
                                                } else {
                                                    palette.text_muted.opacity(0.4)
                                                }),
                                        ),
                                )
                                .child(
                                    h_flex()
                                        .id("hdr-nav-fwd")
                                        .test_support()
                                        .cursor_pointer()
                                        .size(px(24.0))
                                        .rounded_md()
                                        .items_center()
                                        .justify_center()
                                        .when(can_fwd, |s| s.hover(|h| h.bg(palette.bg_row_hover)))
                                        .on_mouse_down(MouseButton::Left, |_, window, _| {
                                            window.prevent_default();
                                        })
                                        .on_click(move |_, _, cx| {
                                            st_fwd.update(cx, |s, cx| {
                                                s.store.navigate_forward();
                                                cx.notify();
                                            });
                                        })
                                        .child(
                                            Icon::new(LucideIcon::ArrowRight)
                                                .size(palette.icon(14.0))
                                                .text_color(if can_fwd {
                                                    palette.text_secondary
                                                } else {
                                                    palette.text_muted.opacity(0.4)
                                                }),
                                        ),
                                )
                            })
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .w(px(1.0))
                                    .h(px(14.0))
                                    .bg(palette.border_subtle),
                            )
                        })
                        .when(
                            !sidebar_open
                                && (!unified_top || primary_mode != PrimaryMode::Workspace),
                            |this| {
                                let st_sb_open = app_state.clone();
                                this.child(
                                    icon_button(
                                        "hdr-open-sb",
                                        LucideIcon::PanelLeft,
                                        ControlSize::Compact,
                                        palette,
                                    )
                                    .accessibility_label(sb_toggle_tip)
                                    .tooltip(sb_toggle_tip)
                                    .on_click(move |_, _, cx| {
                                        st_sb_open.update(cx, |s, cx| {
                                            s.store.sidebar_open = true;
                                            cx.notify();
                                        });
                                    }),
                                )
                            },
                        )
                        .when(
                            (has_page_back
                                || matches!(
                                    primary_mode,
                                    PrimaryMode::CallTrace | PrimaryMode::FactCloud | PrimaryMode::Assets
                                ))
                                && !schedule_editor_has_parent_action
                                && !(in_settings_shell && sidebar_open),
                            |this| {
                            let st_pb = st_page_back.clone();
                            let back_tip = t(locale, UiText::ActionBack);
                            this.child(
                                action_button(
                                    "hdr-page-back",
                                    back_tip,
                                    ControlTone::Ghost,
                                    ControlSize::Compact,
                                    palette,
                                )
                                .icon(Icon::new(LucideIcon::ArrowLeft))
                                .tooltip(back_tip)
                                .on_click(move |_, _, cx| {
                                    st_pb.update(cx, |s, cx| {
                                        let leaving_resources = s.store.primary_mode
                                            == PrimaryMode::Resources
                                            || (s.store.primary_mode == PrimaryMode::Settings
                                                && s.store.settings_tab
                                                    == crate::state::SettingsTab::ModelProviders);
                                        if s.store.primary_mode == PrimaryMode::CallTrace {
                                            s.store.close_call_trace();
                                        } else if s.store.primary_mode == PrimaryMode::FactCloud {
                                            s.store.close_fact_cloud_explorer();
                                        } else if s.store.primary_mode == PrimaryMode::Assets {
                                            s.store.close_assets_explorer();
                                        } else {
                                            s.store.navigate_page_back();
                                        }
                                        if leaving_resources
                                            && s.store.http_client.gateway_config().is_some()
                                        {
                                            s.refresh_gateway_providers(cx);
                                        }
                                        cx.notify();
                                    });
                                }),
                            )
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .w(px(1.0))
                                    .h(px(14.0))
                                    .bg(palette.border_subtle),
                            )
                        })
                        .when(primary_mode == PrimaryMode::Workspace, |this| {
                            this.child(
                                h_flex()
                                    .id("hdr-project-crumb")
                                    .min_w_0()
                                    .items_center()
                                    .gap_1p5()
                                    .px_1()
                                    .py_0p5()
                                    .test_support()
                                    .child(project_folder_icon(false, project_is_remote, palette))
                                    .child(
                                        inline_label(project_name.clone(), palette.fonts.sm, palette)
                                            .min_w_0()
                                            .max_w(px(if approx_bar_w < 680.0 { 110.0 } else { 176.0 }))
                                            .truncate()
                                            .text_color(palette.text_muted),
                                    ),
                            )
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .text_size(palette.fonts.sm)
                                    .text_color(palette.text_muted)
                                    .child("/"),
                            )
                            .child(if let Some((seed, generation)) = header_rename.clone() {
                                InlineThreadRenameInput {
                                    app_state: app_state.clone(),
                                    seed,
                                    generation,
                                    element_key: "hdr-thread-rename-input".into(),
                                    palette: *palette,
                                    locale,
                                }
                                .into_any_element()
                            } else {
                                let st_rename = app_state.clone();
                                let rename_tid = active_thread_id.clone();
                                let title_tip = if thread_title_locked {
                                    tr(
                                        locale,
                                        "Custom title (locked from AI updates) · Click to rename",
                                        "已手动命名（AI 不再修改）· 点击重命名",
                                    )
                                } else {
                                    tr(
                                        locale,
                                        "Click to rename (locks title from AI updates)",
                                        "点击重命名（手动设置后 AI 不再自动修改）",
                                    )
                                };
                                h_flex()
                                    .id("hdr-thread-title")
                                    .min_w_0()
                                    .items_center()
                                    .overflow_hidden()
                                    .px_1()
                                    .py_0p5()
                                    .rounded_md()
                                    .when(rename_tid.is_some(), |el| {
                                        el.cursor_pointer()
                                            .hover(|s| s.bg(palette.bg_row_hover))
                                            .tooltip(move |window, cx| {
                                                Tooltip::new(title_tip).build(window, cx)
                                            })
                                            .on_mouse_down(MouseButton::Left, |_, window, _| {
                                                window.prevent_default();
                                            })
                                            .on_click(move |_, _, cx| {
                                                if let Some(ref tid) = rename_tid {
                                                    st_rename.update(cx, |s, cx| {
                                                        s.store.start_renaming_thread(
                                                            tid,
                                                            ThreadRenameSurface::Header,
                                                        );
                                                        cx.notify();
                                                    });
                                                }
                                            })
                                    })
                                    .child(
                                        inline_label(
                                            crate::domain::normalize_single_line_title(&thread_title, 96),
                                            palette.fonts.sm,
                                            palette,
                                        )
                                        .min_w_0()
                                        .whitespace_nowrap()
                                        .font_weight(gpui_kit::FontWeight::MEDIUM)
                                        .text_color(palette.text_primary)
                                        .truncate(),
                                    )
                                    .test_support()
                                    .into_any_element()
                            })
                            .when_some(scenario, |crumb, label| {
                                crumb.child(div().id("hdr-session-scenario").flex_shrink_0().test_support()
                                    .child(inline_label(label, palette.fonts.xs, palette)
                                        .text_color(palette.text_secondary)))
                            })
                        })
                        .when(primary_mode == PrimaryMode::Assets, |this| {
                            this.child(
                                div().id("hdr-assets-title").test_support().child(
                                    inline_label(root_crumb_label, palette.fonts.sm, palette)
                                        .font_weight(gpui_kit::FontWeight::MEDIUM)
                                        .text_color(palette.text_primary),
                                ),
                            )
                        })
                        .when_some(sub_title, |this, sub| {
                            this.child(
                                inline_label(root_crumb_label, palette.fonts.sm, palette)
                                    .flex_shrink_0()
                                    .text_color(palette.text_muted),
                            )
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .text_size(palette.fonts.sm)
                                    .text_color(palette.text_muted)
                                    .child("/"),
                            )
                            .child(
                                inline_label(sub, palette.fonts.sm, palette)
                                    .min_w_0()
                                    .truncate()
                                    .font_weight(gpui_kit::FontWeight::MEDIUM)
                                    .text_color(palette.text_primary),
                            )
                        }),
                )
                // Actions stay distinct from the breadcrumb even when the sidebar is closed.
                .child(
                    h_flex()
                        .items_center()
                        .gap_1()
                        .flex_shrink_0()
                        .when(runtime_updating, |actions| {
                            let description = tr(locale, "Updating components…", "正在更新组件…");
                            actions.child(
                                h_flex().id("hdr-runtime-updating").items_center().gap_1().px_1()
                                    .text_color(palette.text_secondary)
                                    .tooltip(move |window, cx| Tooltip::new(description).build(window, cx))
                                    .child(Icon::new(LucideIcon::RefreshCw).size(palette.controls.icon_sm))
                                    .when(approx_bar_w >= 780.0, |this| {
                                        this.child(inline_label(description, palette.fonts.xs, palette))
                                    })
                                    .test_support(),
                            )
                        })
                        .when_some(remote_hub_badge, |actions, (label, has_pending, relay_online)| {
                            let (bg, fg) = if has_pending {
                                (palette.warning_soft, palette.warning)
                            } else if relay_online {
                                (palette.success_soft, palette.success)
                            } else {
                                (palette.accent_soft, palette.accent)
                            };
                            let tip = tr(
                                locale,
                                "Remote Access · Click to connect or manage devices",
                                "远程访问 · 点击扫码连接或管理设备",
                            );
                            actions.child(
                                h_flex()
                                    .id("hdr-remote-hub-status")
                                    .cursor_pointer()
                                    .flex_shrink_0()
                                    .items_center()
                                    .gap_1()
                                    .px_2()
                                    .py_0p5()
                                    .rounded_full()
                                    .bg(bg)
                                    .border_1()
                                    .border_color(fg.opacity(0.28))
                                    .hover(|s| s.opacity(0.88))
                                    .tooltip(move |window, cx| Tooltip::new(tip).build(window, cx))
                                    .on_mouse_down(MouseButton::Left, |_, window, _| {
                                        window.prevent_default();
                                    })
                                    .on_click(move |_, _, cx| {
                                        st_remote_hub.update(cx, |s, cx| {
                                            s.store.remote_access_modal_open = true;
                                            cx.notify();
                                        });
                                    })
                                    .child(div().size(px(6.0)).rounded_full().bg(fg))
                                    .child(
                                        inline_label(label, palette.fonts.xs, palette)
                                            .font_weight(gpui_kit::FontWeight::MEDIUM)
                                            .text_color(fg),
                                    )
                                    .test_support(),
                            )
                        })
                        .when(offscreen_approvals > 0, |row| {
                            row.child(
                                icon_button("hdr-approvals-btn", LucideIcon::Bell, ControlSize::Compact, palette)
                                    .w_auto()
                                    .px_2()
                                    .accessibility_label(tr(
                                        locale,
                                        "Jump to pending approval",
                                        "跳转到待处理审批",
                                    ))
                                    .tooltip(tr(
                                        locale,
                                        "Jump to pending approval in another thread or Gateway",
                                        "跳转到其他对话或网关的待处理审批",
                                    ))
                                    .on_click(move |_, _, cx| {
                                        st_appr.update(cx, |s, cx| {
                                            s.store.jump_to_next_offscreen_approval();
                                            cx.notify();
                                        });
                                    })
                                    .child(
                                        div()
                                            .text_size(palette.fonts.micro)
                                            .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                            .text_color(palette.warning)
                                            .child(offscreen_approvals.to_string()),
                                    ),
                            )
                        })
                        .child({
                            let st_feedback = app_state.clone();
                            let fb_tip = tr(
                                locale,
                                "Send feedback or report a bug (/feedback)",
                                "问题与建议反馈（/feedback）",
                            );
                            h_flex()
                                .id("hdr-feedback-btn")
                                .cursor_pointer()
                                .flex_shrink_0()
                                .h(palette.controls.compact_h)
                                .px_2()
                                .gap_1p5()
                                .items_center()
                                .rounded(palette.controls.radius_sm)
                                .hover(|s| s.bg(palette.bg_row_hover))
                                .active(|s| s.bg(palette.bg_row_active))
                                .tooltip(move |window, cx| Tooltip::new(fb_tip).build(window, cx))
                                .on_mouse_down(MouseButton::Left, |_, window, _| {
                                    window.prevent_default();
                                })
                                .on_click(move |_, _, cx| {
                                    st_feedback.update(cx, |s, cx| {
                                        s.store.open_feedback_modal(None);
                                        cx.notify();
                                    });
                                })
                                .child(
                                    Icon::new(LucideIcon::MessageSquare)
                                        .size(palette.icon(12.5))
                                        .text_color(palette.text_secondary),
                                )
                                .when(approx_bar_w >= 660.0, |btn| {
                                    btn.child(
                                        inline_label(
                                            tr(locale, "Feedback", "反馈"),
                                            palette.fonts.xs,
                                            palette,
                                        )
                                        .font_weight(gpui_kit::FontWeight::MEDIUM)
                                        .text_color(palette.text_secondary),
                                    )
                                })
                                .test_support()
                        })
                        .when(primary_mode == PrimaryMode::Workspace && !sidebar_open, |row| {
                            row.child(
                                icon_button(
                                    "hdr-new-thread",
                                    LucideIcon::SquarePen,
                                    ControlSize::Compact,
                                    palette,
                                )
                                    .accessibility_label(t(locale, UiText::HeaderNewThread))
                                    .tooltip(new_thread_tip)
                                    .on_click(move |_, _, cx| {
                                        st_new_in_proj.update(cx, |s, cx| {
                                            s.store.create_thread(None, None);
                                            cx.notify();
                                        });
                                    }),
                            )
                        })
                        .when(show_header_add_collaborator, |row| {
                            let collab_tip = tr(locale, "Add Collaborator", "添加协作成员");
                            let tid_opt = active_thread_id.clone();
                            row.child(
                                icon_button(
                                    "hdr-add-collaborator",
                                    LucideIcon::UserPlus,
                                    ControlSize::Compact,
                                    palette,
                                )
                                .accessibility_label(collab_tip)
                                .tooltip(collab_tip)
                                .on_click(move |_, _, cx| {
                                    let existing_tid = tid_opt.clone();
                                    st_add_collab.update(cx, |s, cx| {
                                        let tid = existing_tid.unwrap_or_else(|| {
                                            s.store.create_thread(None, None)
                                        });
                                        s.store.open_add_room_member_modal(&tid);
                                        cx.notify();
                                    });
                                }),
                            )
                        })
                        .when(primary_mode == PrimaryMode::Workspace, |this| {
                            this.child(
                                div()
                                    .id("hdr-summary-context")
                                    .relative()
                                    .on_mouse_down(MouseButton::Right, move |ev, window, cx| {
                                        let menu = build_summary_context_menu(
                                            &st_summary_ctx,
                                            summary_mode,
                                            summary_sections,
                                            locale,
                                        );
                                        open_context_menu(
                                            &st_summary_ctx,
                                            ev.position,
                                            menu,
                                            window,
                                            cx,
                                        );
                                        cx.stop_propagation();
                                    })
                                    .child(
                                        icon_button("hdr-toggle-summary", LucideIcon::ListTodo, ControlSize::Compact, palette)
                                            .selected(summary_visible)
                                            .toggled(summary_visible)
                                            .accessibility_label(tr(locale, "Toggle summary", "切换摘要"))
                                            .tooltip(summary_tip)
                                            .on_click(move |_, _, cx| {
                                                st_summary.update(cx, |s, cx| {
                                                    s.store.toggle_summary_panel_visibility();
                                                    cx.notify();
                                                });
                                            })
                                    )
                                    .when(summary_has_badge, |btn| {
                                        btn.child(
                                            div()
                                                .absolute()
                                                .top(px(4.0))
                                                .right(px(4.0))
                                                .size(px(5.0))
                                                .rounded_full()
                                                .bg(palette.accent),
                                        )
                                    })
                                    .test_support(),
                            )
                            .child(
                                icon_button("hdr-term", LucideIcon::PanelBottom, ControlSize::Compact, palette)
                                    .selected(terminal_open)
                                    .toggled(terminal_open)
                                    .aria_expanded(terminal_open)
                                    .accessibility_label(tr(locale, "Toggle terminal", "切换终端"))
                                    .tooltip(term_tip)
                                    .on_click(move |_, _, cx| {
                                        st_term.update(cx, |s, cx| {
                                            s.store.toggle_terminal_drawer();
                                            if s.store.terminal_open {
                                                s.ensure_active_terminal_pty(cx);
                                            }
                                            cx.notify();
                                        });
                                    }),
                            )
                            .child(
                                icon_button("hdr-toggle-right-dock", LucideIcon::PanelRight, ControlSize::Compact, palette)
                                    .track_focus(right_dock_toggle_focus)
                                    .selected(right_dock_open)
                                    .toggled(right_dock_open)
                                    .aria_expanded(right_dock_open)
                                    .accessibility_label(right_dock_tip)
                                    .tooltip(right_dock_tip)
                                    .on_click(move |_, _, cx| {
                                        st_right_dock.update(cx, |s, cx| {
                                            s.store.right_dock_open = !s.store.right_dock_open;
                                            s.store.set_file_preview_expanded(false);
                                            s.store.diff_review_expanded = false;
                                            s.store.blackboard_expanded = false;
                                            s.store.fact_cloud_expanded = false;
                                            s.store.child_review_expanded = false;
                                            s.store.research_expanded = false;
                                            s.store.web_expanded = false;
                                            if s.store.right_dock_open {
                                                if s.store.right_dock_tab == RightDockTab::DevPanel
                                                    && !s.store.is_dev_mode()
                                                {
                                                    s.store.right_dock_tab = RightDockTab::Files;
                                                }
                                                if s.store.right_dock_tab
                                                    == RightDockTab::Blackboard
                                                {
                                                    s.store.blackboard_ui.clear_unread();
                                                    s.store.blackboard_ui.invalidate();
                                                } else if s.store.right_dock_tab
                                                    == RightDockTab::FactCloud
                                                {
                                                    s.store.refresh_fact_cloud_snapshot();
                                                } else if s.store.right_dock_tab
                                                    == RightDockTab::Research
                                                {
                                                    s.store.research_ui.invalidate();
                                                }
                                                if matches!(
                                                    s.store.right_dock_tab,
                                                    RightDockTab::Files | RightDockTab::Diff
                                                ) {
                                                    s.refresh_live_git_diff(cx);
                                                }
                                            }
                                            cx.notify();
                                        });
                                    }),
                            )
                        }),
                        ),
                ),
        )
}
