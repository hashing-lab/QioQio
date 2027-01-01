//! Native pinned right-hand Fact Detail Drawer with curation mutations and one-click
//! "Insert into Chat" handoff directly into the active thread's GPUI composer.

use gpui_kit::component::dialog::DialogEntrance;
use gpui_kit::component::input::TextareaState;
use gpui_kit::component::WindowExt as _;
use qioqio_facts::{LifecycleState, ReviseAction};

use super::super::*;

fn section_block(title: &str, body: String, mono: bool, pal: &DesktopPalette) -> AnyElement {
    v_flex()
        .w_full()
        .gap_1()
        .child(
            div()
                .text_size(pal.fonts.micro)
                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                .text_color(pal.text_muted)
                .child(title.to_owned()),
        )
        .child(
            div()
                .w_full()
                .p_2p5()
                .rounded_lg()
                .bg(pal.bg_canvas)
                .border_1()
                .border_color(pal.border_subtle)
                .when(mono, |d| d.font_family(pal.mono_font_family))
                .text_size(pal.fonts.micro)
                .line_height(gpui_kit::relative(1.45))
                .text_color(pal.text_primary)
                .child(body),
        )
        .into_any_element()
}

pub(super) fn render_fact_detail_drawer(
    app_state: &Entity<AppState>,
    composer_input: &Entity<TextareaState>,
    compact: bool,
    palette: &DesktopPalette,
    cx: &App,
) -> AnyElement {
    let pal = *palette;
    let store = &app_state.read(cx).store;
    let locale = store.config.language.resolve();
    let Some(detail) = store.fact_cloud.selected_detail.clone() else {
        return div().into_any_element();
    };
    let f = detail.fact.clone();
    let is_staged = f.lifecycle == LifecycleState::Staged;

    let scope_text = format!(
        "surface: {}\naspect: {}\nsubject: {}  component: {}\nversion_range: {}  env: {}",
        f.surface,
        f.dimension.as_str(),
        f.scope.subject,
        f.scope.component,
        f.scope.version_range,
        f.scope.environment
    );

    let epistemic_text = if f.closure_proof.is_some()
        || f.tested_scope.is_some()
        || f.untested_gap.is_some()
    {
        Some(format!(
            "closure_proof: {}\ntested_scope: {}\nuntested_gap: {}",
            f.closure_proof
                .map(|c| c.as_str().to_owned())
                .unwrap_or_else(|| "—".to_owned()),
            f.tested_scope.as_deref().unwrap_or("—"),
            f.untested_gap.as_deref().unwrap_or("—"),
        ))
    } else {
        None
    };

    let evidence_text = if detail.evidence.is_empty() {
        tr(locale, "No evidence references yet.", "暂无证据指针。").to_owned()
    } else {
        detail
            .evidence
            .iter()
            .map(|e| {
                format!(
                    "[{} / {}] {}\n  {}",
                    e.relation.as_str(),
                    e.evidence_kind.as_str(),
                    e.locator,
                    e.summary
                )
            })
            .collect::<Vec<_>>()
            .join("\n\n")
    };

    let edges_text = if detail.edges.is_empty() {
        tr(locale, "No relation edges linked.", "暂无关联边。").to_owned()
    } else {
        detail
            .edges
            .iter()
            .map(|e| {
                let grp = e
                    .group_key
                    .as_deref()
                    .map(|g| format!(" [AND:{g}]"))
                    .unwrap_or_default();
                format!(
                    "{} --({}{grp})--> {}\n  {}",
                    &e.from_id[..e.from_id.len().min(12)],
                    e.relation_kind.as_str(),
                    &e.to_id[..e.to_id.len().min(12)],
                    e.note
                )
            })
            .collect::<Vec<_>>()
            .join("\n")
    };

    let st_close_compact = app_state.clone();
    let st_close_wide = app_state.clone();
    let st_approve = app_state.clone();
    let st_verify = app_state.clone();
    let st_promote = app_state.clone();
    let st_retract = app_state.clone();
    let st_insert = app_state.clone();
    let composer_for_insert = composer_input.clone();

    let id_approve = f.id.clone();
    let id_verify = f.id.clone();
    let id_promote = f.id.clone();
    let id_retract = f.id.clone();
    let title_retract = f.title.clone();
    let citation_block = format!(
        "[Fact {} | {} | {}] {}\nClaim: {}{}",
        &f.id[..f.id.len().min(8)],
        f.vault,
        f.verification_status.as_str(),
        f.title,
        f.claim,
        f.untested_gap
            .as_deref()
            .map(|g| format!("\nUntested Gap: {g}"))
            .unwrap_or_default()
    );

    let drawer_root = if compact {
        v_flex()
            .id("fc-detail-drawer")
            .flex_1()
            .w_full()
            .min_w_0()
            .h_full()
    } else {
        v_flex()
            .id("fc-detail-drawer")
            .w(px(420.0))
            .flex_shrink_0()
            .h_full()
            .bg(pal.bg_surface)
            .border_l_1()
            .border_color(pal.border_subtle)
    };

    let drawer = drawer_root
        // Drawer header
        .child(
            h_flex()
                .w_full()
                .px_3p5()
                .py_2p5()
                .gap_2()
                .items_center()
                .justify_between()
                .border_b_1()
                .border_color(pal.border_subtle)
                .child(if compact {
                    action_button(
                        "fc-drawer-close",
                        tr(locale, "Back to list", "返回列表"),
                        ControlTone::Ghost,
                        ControlSize::Compact,
                        palette,
                    )
                    .icon(Icon::new(LucideIcon::ArrowLeft))
                    .on_click(move |_, _, cx| {
                        st_close_compact.update(cx, |s, cx| {
                            s.store.select_fact_cloud_fact(None);
                            cx.notify();
                        });
                    })
                    .into_any_element()
                } else {
                    div()
                        .min_w_0()
                        .truncate()
                        .font_family(pal.mono_font_family)
                        .text_size(pal.fonts.micro)
                        .text_color(pal.text_muted)
                        .child(f.id.clone())
                        .into_any_element()
                })
                .child(if compact {
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .font_family(pal.mono_font_family)
                        .text_size(pal.fonts.micro)
                        .text_color(pal.text_muted)
                        .child(f.id.clone())
                        .into_any_element()
                } else {
                    icon_button(
                        "fc-drawer-close",
                        LucideIcon::X,
                        ControlSize::Compact,
                        palette,
                    )
                    .on_click(move |_, _, cx| {
                        st_close_wide.update(cx, |s, cx| {
                            s.store.select_fact_cloud_fact(None);
                            cx.notify();
                        });
                    })
                    .into_any_element()
                }),
        )
        // Scrollable detail content
        .child(
            div()
                .id("fc-drawer-scroll")
                .flex_1()
                .min_h_0()
                .overflow_y_scrollbar()
                .p_4()
                .child(
                    v_flex()
                        .w_full()
                        .gap_3()
                        .child(
                            div()
                                .text_size(pal.fonts.sm)
                                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                .text_color(pal.text_primary)
                                .line_height(gpui_kit::relative(1.35))
                                .child(f.title.clone()),
                        )
                        .child(
                            div()
                                .font_family(pal.mono_font_family)
                                .text_size(pal.fonts.micro)
                                .text_color(pal.accent)
                                .child(format!(
                                    "{} · {} · {} · {} · {} {}",
                                    f.vault,
                                    f.visibility.as_str(),
                                    f.verification_status.as_str(),
                                    f.lifecycle.as_str(),
                                    detail.independent_lineages,
                                    tr(locale, "lineage(s)", "条独立谱系")
                                )),
                        )
                        .child(section_block(
                            tr(locale, "Claim", "核心声明"),
                            f.claim.clone(),
                            false,
                            &pal,
                        ))
                        .when_some(f.excerpt.clone(), |col, ex| {
                            col.child(section_block(
                                tr(locale, "Excerpt", "关键片段"),
                                ex,
                                true,
                                &pal,
                            ))
                        })
                        .when_some(epistemic_text, |col, ep| {
                            col.child(section_block(
                                tr(locale, "Epistemic Gate (Anti-False-Disproof)", "防误证伪门禁"),
                                ep,
                                true,
                                &pal,
                            ))
                        })
                        .child(section_block(
                            tr(locale, "Scope", "作用域"),
                            scope_text,
                            true,
                            &pal,
                        ))
                        .child(section_block(
                            &format!(
                                "{} ({})",
                                tr(locale, "Evidence", "证据指针"),
                                detail.evidence.len()
                            ),
                            evidence_text,
                            true,
                            &pal,
                        ))
                        .child(section_block(
                            &format!(
                                "{} ({})",
                                tr(locale, "Relation edges", "关系边"),
                                detail.edges.len()
                            ),
                            edges_text,
                            true,
                            &pal,
                        )),
                ),
        )
        // Action footer (Curation + Insert into Chat)
        .child(
            v_flex()
                .w_full()
                .px_4()
                .py_3()
                .gap_2()
                .border_t_1()
                .border_color(pal.border_subtle)
                .child(
                    action_button(
                        "fc-drawer-insert-chat",
                        tr(locale, "Insert citation into chat", "插入当前对话输入框"),
                        ControlTone::Primary,
                        ControlSize::Compact,
                        palette,
                    )
                    .icon(Icon::new(LucideIcon::MessageSquare))
                    .on_click(move |_, window, cx| {
                        let cite = citation_block.clone();
                        composer_for_insert.update(cx, |inp, cx| {
                            let existing = inp.value().to_string();
                            let next = if existing.trim().is_empty() {
                                format!("{cite}\n\n")
                            } else {
                                format!("{existing}\n\n{cite}\n")
                            };
                            inp.set_value(next, window, cx);
                        });
                        st_insert.update(cx, |s, cx| {
                            s.store.primary_mode = PrimaryMode::Workspace;
                            s.store.fact_cloud_expanded = false;
                            cx.notify();
                        });
                    }),
                )
                .child(
                    h_flex()
                        .w_full()
                        .gap_1p5()
                        .flex_wrap()
                        .when(is_staged, |row| {
                            row.child(
                                action_button(
                                    "fc-drawer-approve",
                                    tr(locale, "Approve & verify", "入库确认"),
                                    ControlTone::Secondary,
                                    ControlSize::Compact,
                                    palette,
                                )
                                .on_click(move |_, _, cx| {
                                    let id = id_approve.clone();
                                    st_approve.update(cx, |s, cx| {
                                        s.curate_fact_cloud_live(
                                            &id,
                                            ReviseAction::ApproveStaged {
                                                mark_verified: true,
                                            },
                                            "Approved from Desktop Fact Cloud Explorer",
                                            cx,
                                        );
                                    });
                                }),
                            )
                        })
                        .child(
                            action_button(
                                "fc-drawer-verify",
                                tr(locale, "Verify", "标为已验证"),
                                ControlTone::Secondary,
                                ControlSize::Compact,
                                palette,
                            )
                            .on_click(move |_, _, cx| {
                                let id = id_verify.clone();
                                st_verify.update(cx, |s, cx| {
                                    s.curate_fact_cloud_live(
                                        &id,
                                        ReviseAction::Verify { evidence: None },
                                        "Verified from Desktop Fact Cloud Explorer",
                                        cx,
                                    );
                                });
                            }),
                        )
                        .child(
                            action_button(
                                "fc-drawer-promote",
                                tr(locale, "Promote -> global", "晋升至 global"),
                                ControlTone::Ghost,
                                ControlSize::Compact,
                                palette,
                            )
                            .on_click(move |_, _, cx| {
                                let id = id_promote.clone();
                                st_promote.update(cx, |s, cx| {
                                    s.curate_fact_cloud_live(
                                        &id,
                                        ReviseAction::Promote {
                                            target_vault: "global".to_owned(),
                                            visibility: None,
                                        },
                                        "Promoted to global from Desktop Fact Cloud Explorer",
                                        cx,
                                    );
                                });
                            }),
                        )
                        .child(
                            action_button(
                                "fc-drawer-retract",
                                tr(locale, "Retract", "撤回"),
                                ControlTone::Ghost,
                                ControlSize::Compact,
                                palette,
                            )
                            .on_click(move |_, window, cx| {
                                if window.has_active_dialog(cx) {
                                    return;
                                }
                                let id = id_retract.clone();
                                let fact_title = title_retract.clone();
                                let st_confirm = st_retract.clone();
                                window.open_alert_dialog(cx, move |dialog, _, cx| {
                                    let loc = st_confirm.read(cx).store.active_locale();
                                    let st_do = st_confirm.clone();
                                    let id_do = id.clone();
                                    let title = match loc {
                                        Locale::EnUs => format!("Retract \"{fact_title}\"?"),
                                        Locale::ZhCn => format!("撤回事实「{fact_title}」？"),
                                    };
                                    let detail = tr(
                                        loc,
                                        "The fact will be marked retracted and archived from active queries.",
                                        "该事实将被标记为已撤回并移出活跃查询结果。",
                                    );
                                    dialog
                                        .title(title)
                                        .entrance(DialogEntrance::None)
                                        .centered()
                                        .on_ok(|_, _, _| false)
                                        .child(
                                            div()
                                                .text_size(pal.fonts.sm)
                                                .text_color(pal.text_secondary)
                                                .child(detail),
                                        )
                                        .footer(
                                            h_flex()
                                                .w_full()
                                                .justify_end()
                                                .gap_2()
                                                .child(
                                                    action_button(
                                                        "fc-retract-cancel",
                                                        tr(loc, "Cancel", "取消"),
                                                        ControlTone::Ghost,
                                                        ControlSize::Default,
                                                        &pal,
                                                    )
                                                    .on_click(|_, window, cx| {
                                                        window.close_dialog(cx);
                                                    }),
                                                )
                                                .child(
                                                    action_button(
                                                        "fc-retract-confirm",
                                                        tr(loc, "Retract fact", "撤回事实"),
                                                        ControlTone::Danger,
                                                        ControlSize::Default,
                                                        &pal,
                                                    )
                                                    .on_click(move |_, window, cx| {
                                                        let id_run = id_do.clone();
                                                        st_do.update(cx, |s, cx| {
                                                            s.curate_fact_cloud_live(
                                                                &id_run,
                                                                ReviseAction::Retract,
                                                                "Retracted from Desktop Fact Cloud Explorer",
                                                                cx,
                                                            );
                                                        });
                                                        window.close_dialog(cx);
                                                    }),
                                                ),
                                        )
                                });
                            }),
                        ),
                ),
        );
    if compact {
        return drawer.test_support().into_any_element();
    }
    #[derive(gpui_kit::IntoElement)]
    struct BottomRightRoundedDrawer(gpui_kit::Stateful<gpui_kit::Div>);
    impl gpui_kit::RenderOnce for BottomRightRoundedDrawer {
        fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
            crate::ui::controls::round_window_bottom_corners(self.0, false, true, window, cx)
                .test_support()
        }
    }
    BottomRightRoundedDrawer(drawer).into_any_element()
}
