use super::*;

pub(super) fn more_menu(
    app_state: &Entity<AppState>,
    palette: &DesktopPalette,
    cx: &App,
) -> impl IntoElement {
    let store = &app_state.read(cx).store;
    let locale = store.active_locale();
    let remote_hub_live = store.desktop_remote_hub.is_some();
    let remote_hub_pending = store.desktop_remote_hub.as_ref().map_or(0, |hub| {
        hub.pending_pairings()
            .into_iter()
            .filter(|c| c.status == qioqio_daemon::PairChallengeStatus::PendingApproval)
            .count()
    });
    let pal_pop = *palette;
    let st_more_remote = app_state.clone();
    let remote_modal_open = store.remote_access_modal_open;
    let remote_trailing: Option<SharedString> = if remote_hub_pending > 0 {
        Some(
            match locale {
                Locale::ZhCn => format!("新设备 {remote_hub_pending}"),
                Locale::EnUs => format!("Pending {remote_hub_pending}"),
            }
            .into(),
        )
    } else {
        None
    };
    FloatingPopover::new("sb-more-popover")
        .placement(Placement::Right)
        .align(Align::Center)
        .offset(px(16.0))
        .trigger(
            super::rail::rail_button(
                "sb-more",
                LucideIcon::Ellipsis,
                tr(locale, "More", "更多"),
                remote_modal_open,
                palette,
            )
            .when(remote_hub_pending > 0 || remote_hub_live, |b| {
                b.relative().child(
                    div()
                        .absolute()
                        .right_1()
                        .top_1()
                        .size(px(6.0))
                        .rounded_full()
                        .bg(if remote_hub_pending > 0 {
                            palette.warning
                        } else {
                            palette.success
                        }),
                )
            }),
        )
        .content(move |_, _, cx| {
            let pop = cx.entity();
            let st_remote = st_more_remote.clone();
            let trailing = remote_trailing.clone();
            motion::animate_popover_for(
                style_floating_bubble(
                    v_flex()
                        .id("sb-more-menu")
                        .w(px(168.0))
                        .p(px(FLOATING_BUBBLE_PADDING))
                        .gap(px(2.0))
                        .child(bubble_menu_row(
                            "sb-more-remote-access",
                            Some(
                                Icon::new(LucideIcon::Smartphone)
                                    .size(pal_pop.controls.icon_sm)
                                    .text_color(pal_pop.text_secondary)
                                    .into_any_element(),
                            ),
                            tr(locale, "Remote Access", "远程访问"),
                            trailing,
                            None,
                            false,
                            None,
                            &pal_pop,
                            move |window, cx| {
                                st_remote.update(cx, |s, cx| {
                                    s.store.remote_access_modal_open = true;
                                    cx.notify();
                                });
                                pop.update(cx, |p, cx| p.dismiss(window, cx));
                            },
                        ))
                        .test_support(),
                    &pal_pop,
                ),
                "anim-pop-sb-more",
                Placement::Right,
            )
        })
}
