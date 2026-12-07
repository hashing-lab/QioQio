use super::*;

/// 2-column controlled Model Switcher:
/// - Left compact Provider + Favorites rail (browsing/filtering does NOT switch active model)
/// - Right searchable model list with crisp 2-line rows, Checkmark, and star favorites
/// - Clicking commits immediately & closes (no Done button); supports Up/Down/Enter/Escape keyboard nav.
#[allow(clippy::too_many_arguments)]
pub(super) fn build_model_popover(
    app_state: &Entity<AppState>,
    model_search_input: &Entity<InputState>,
    active_backend: AgentBackend,
    active_model_id: &str,
    active_model_label: &str,
    is_active_model_mock: bool,
    model_picker_open: bool,
    timeline_scroll_y: f32,
    viewport_w: f32,
    trigger_max_w: gpui_kit::Pixels,
    trigger_locale: Locale,
    palette: T3Palette,
) -> Popover {
    let active_id = active_model_id.to_string();
    let app = app_state.clone();
    let st_open_sync = app_state.clone();
    let search_in = model_search_input.clone();
    let model_brand = BrandIcon::for_provider_or_model(active_model_id);
    let trigger_icon = if active_backend != AgentBackend::Native
        && (active_model_id.trim().is_empty() || model_brand == BrandIcon::QioQio)
    {
        render_agent_runtime_icon(active_backend, palette.icon(14.5), &palette)
    } else {
        render_brand_icon(model_brand, palette.icon(14.5), &palette)
    };
    let trigger_label = active_model_label.to_string();
    let pop_w = 460.0_f32.min((viewport_w - 24.0).max(300.0));

    let st_trigger_probe = app_state.clone();
    let mock_badge = if is_active_model_mock {
        Some(
            div()
                .id("cmp-model-mock-badge")
                .px_1()
                .py(px(1.0))
                .rounded_sm()
                .bg(palette.warning_soft)
                .border_1()
                .border_color(palette.warning)
                .text_size(palette.fs(9.5))
                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                .text_color(palette.warning)
                .child(tr(trigger_locale, "MOCK", "模拟"))
                .test_support()
                .into_any_element(),
        )
    } else {
        None
    };
    let trigger_btn = toolbar_select_trigger(
        "cmp-model-btn",
        Some(trigger_icon.into_any_element()),
        trigger_label,
        mock_badge,
        None,
        palette.text_primary,
        Some(trigger_max_w),
        &palette,
    )
    .on_click(move |_, _, cx| {
        st_trigger_probe.update(cx, |s, cx| {
            let b = s.store.active_agent_backend;
            if b != AgentBackend::Native {
                s.probe_acp_models_for_backend(b, false, cx);
            }
        });
    });

    Popover::new("cmp-model-popover")
        .anchor(Anchor::BottomRight)
        .offset(px(6.0))
        .p_0()
        .overflow_hidden()
        .open(model_picker_open)
        .on_open_change(move |open, _, cx| {
            st_open_sync.update(cx, |s, cx| {
                if s.store.model_picker_open != *open {
                    s.store.model_picker_open = *open;
                    if *open {
                        s.store.model_picker_focus_index = None;
                        let b = s.store.active_agent_backend;
                        if b != AgentBackend::Native {
                            s.probe_acp_models_for_backend(b, false, cx);
                        }
                    } else {
                        s.store.model_picker_focus_index = None;
                    }
                    cx.notify();
                }
            });
        })
        .trigger(trigger_btn)
        .content(move |_, _, cx| {
            let pop = cx.entity();
            let store_snap = &app.read(cx).store;
            let locale = store_snap.active_locale();
            let live_backend = store_snap.active_agent_backend;
            let is_acp = live_backend != AgentBackend::Native;
            let is_probing_acp = is_acp && store_snap.acp_probe_in_flight.contains(&live_backend);
            let acp_probe_err = if is_acp {
                store_snap.acp_probe_errors.get(&live_backend).cloned()
            } else {
                None
            };
            let query = store_snap.model_picker_query.trim().to_ascii_lowercase();
            let selected_provider = store_snap.model_picker_provider.clone();
            let cur_model_id = store_snap
                .active_thread()
                .map(|t| t.model_id.clone())
                .unwrap_or_else(|| active_id.clone());
            let is_dev_mode = store_snap.is_dev_mode();

            let catalog_all = assemble_model_picker_catalog(store_snap);
            let available_provider_keys: std::collections::HashSet<&'static str> =
                catalog_all.iter().map(|r| r.provider_key).collect();
            let live_provider_keys: std::collections::HashSet<&'static str> = catalog_all
                .iter()
                .filter(|r| !r.is_mock)
                .map(|r| r.provider_key)
                .collect();
            let effective_selected_provider = selected_provider.filter(|k| {
                k == FAVORITES_PROVIDER_KEY || available_provider_keys.contains(k.as_str())
            });

            let filtered: Vec<PickerModelRow> = catalog_all
                .into_iter()
                .filter(|r| {
                    let prov_ok = match effective_selected_provider.as_deref() {
                        None => true,
                        Some(FAVORITES_PROVIDER_KEY) => store_snap.is_favorite_model(&r.id),
                        Some(p) => r.provider_key == p,
                    };
                    let q_ok = query.is_empty()
                        || r.label.to_ascii_lowercase().contains(&query)
                        || r.id.to_ascii_lowercase().contains(&query)
                        || r.subtitle.to_ascii_lowercase().contains(&query);
                    prov_ok && q_ok
                })
                .collect();

            let live_rows: Vec<PickerModelRow> =
                filtered.iter().filter(|r| r.is_live_acp).cloned().collect();
            let live_native_rows: Vec<PickerModelRow> = filtered
                .iter()
                .filter(|r| !r.is_live_acp && !r.is_mock)
                .cloned()
                .collect();
            let mock_rows: Vec<PickerModelRow> = filtered
                .iter()
                .filter(|r| !r.is_live_acp && r.is_mock)
                .cloned()
                .collect();
            let live_native_count = live_native_rows.len();
            let mock_count = mock_rows.len();
            let total_shown = filtered.len();
            let focus_idx = store_snap
                .model_picker_focus_index
                .filter(|&i| i < total_shown);
            let favorite_ids: std::collections::HashSet<String> =
                store_snap.config.favorite_model_ids.iter().cloned().collect();

            let rail_providers: &[(&str, &str, BrandIcon)] = &[
                ("claude", "Anthropic / Claude", BrandIcon::Claude),
                ("openai", "OpenAI / Codex", BrandIcon::OpenAi),
                ("zhipu", "Zhipu GLM", BrandIcon::Zhipu),
                ("deepseek", "DeepSeek", BrandIcon::DeepSeek),
                ("gemini", "Google Gemini", BrandIcon::Gemini),
                ("openrouter", "OpenRouter", BrandIcon::OpenRouter),
            ];
            let visible_rail_providers: Vec<(&'static str, &'static str, BrandIcon)> =
                rail_providers
                    .iter()
                    .copied()
                    .filter(|(key, _, _)| available_provider_keys.contains(key))
                    .collect();

            let st_all = app.clone();
            let st_fav_rail = app.clone();
            let st_clear = app.clone();
            let search_clear = search_in.clone();
            let st_settings = app.clone();
            let pop_settings = pop.clone();
            let st_empty_providers = app.clone();
            let pop_empty_providers = pop.clone();
            let st_acp_refresh = app.clone();
            let st_acp_retry = app.clone();
            let st_keys = app.clone();
            let pop_keys = pop.clone();

            let mut running_flat_idx = 0usize;
            let render_model_row = |flat_idx: usize,
                                    local_idx: usize,
                                    prefix: &'static str,
                                    row: PickerModelRow| {
                let selected = row.id == cur_model_id;
                let kbd_focused = focus_idx == Some(flat_idx);
                let is_fav = favorite_ids.contains(&row.id);
                let mid = row.id.clone();
                let mid_fav = row.id.clone();
                let st = app.clone();
                let st_fav = app.clone();
                let pop_pick = pop.clone();
                let is_mock = row.is_mock;
                let mock_badge_text = if locale == Locale::ZhCn {
                    "静态 MOCK"
                } else {
                    "STATIC MOCK"
                };
                let mock_tip = if locale == Locale::ZhCn {
                    "内置静态 Mock 模型（仅开发者模式展示，未配置真实凭据）"
                } else {
                    "Built-in static mock model (Developer Mode only — no real credentials configured)"
                };

                h_flex()
                    .id(ElementId::Name(format!("{prefix}-{local_idx}").into()))
                    .cursor_pointer()
                    .px_2()
                    .py_1p5()
                    .rounded_lg()
                    .items_center()
                    .justify_between()
                    .gap_1p5()
                    .when(kbd_focused && !is_mock, |r| {
                        r.border_1().border_color(palette.accent)
                    })
                    .when(is_mock, |r| {
                        r.bg(if selected {
                            palette.warning_soft
                        } else {
                            palette.warning_soft.opacity(0.32)
                        })
                        .border_1()
                        .border_color(if selected || kbd_focused {
                            palette.warning
                        } else {
                            palette.warning.opacity(0.45)
                        })
                        .hover(move |s| {
                            s.bg(if selected {
                                palette.warning_soft
                            } else {
                                palette.warning_soft.opacity(0.62)
                            })
                        })
                        .tooltip(move |window, cx| Tooltip::new(mock_tip).build(window, cx))
                    })
                    .when(!is_mock, |r| {
                        r.bg(if selected {
                            palette.bg_row_active
                        } else {
                            gpui_kit::transparent_black()
                        })
                        .hover(|s| s.bg(palette.bg_row_hover))
                    })
                    .on_click(move |_, window, cx| {
                        let id = mid.clone();
                        st.update(cx, |s, cx| {
                            s.store.set_active_model(&id);
                            cx.notify();
                        });
                        pop_pick.update(cx, |p, cx| p.dismiss(window, cx));
                    })
                    .child(
                        h_flex()
                            .items_center()
                            .gap_2()
                            .flex_1()
                            .min_w_0()
                            .child(render_brand_icon(row.brand, palette.icon(15.5), &palette))
                            .child(
                                v_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .gap(px(1.0))
                                    .child(
                                        h_flex()
                                            .items_center()
                                            .gap_1p5()
                                            .min_w_0()
                                            .child(
                                                div()
                                                    .text_size(palette.fonts.sm)
                                                    .font_weight(if selected {
                                                        gpui_kit::FontWeight::SEMIBOLD
                                                    } else {
                                                        gpui_kit::FontWeight::MEDIUM
                                                    })
                                                    .text_color(palette.text_primary)
                                                    .truncate()
                                                    .child(row.label),
                                            )
                                            .when(is_mock, |l| {
                                                l.child(
                                                    div()
                                                        .flex_shrink_0()
                                                        .px_1()
                                                        .py(px(1.0))
                                                        .rounded_sm()
                                                        .bg(palette.warning_soft)
                                                        .border_1()
                                                        .border_color(palette.warning)
                                                        .text_size(palette.fs(9.5))
                                                        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                                        .text_color(palette.warning)
                                                        .child(mock_badge_text),
                                                )
                                            }),
                                    )
                                    .child(
                                        div()
                                            .text_size(palette.fs(11.0))
                                            .text_color(palette.text_muted)
                                            .truncate()
                                            .child(row.subtitle),
                                    ),
                            ),
                    )
                    .child(
                        h_flex()
                            .flex_shrink_0()
                            .items_center()
                            .gap_1()
                            .when(selected, |r| {
                                r.child(
                                    Icon::new(LucideIcon::Check)
                                        .size(palette.icon(13.5))
                                        .text_color(if is_mock {
                                            palette.warning
                                        } else {
                                            palette.accent
                                        }),
                                )
                            })
                            .child(
                                h_flex()
                                    .id(ElementId::Name(
                                        format!("mdl-fav-{prefix}-{local_idx}").into(),
                                    ))
                                    .cursor_pointer()
                                    .size(px(24.0))
                                    .rounded_md()
                                    .items_center()
                                    .justify_center()
                                    .hover(|s| s.bg(palette.bg_surface_elevated))
                                    .on_mouse_down(gpui_kit::MouseButton::Left, |_, _, cx| {
                                        cx.stop_propagation();
                                    })
                                    .on_click(move |_, _, cx| {
                                        cx.stop_propagation();
                                        let id = mid_fav.clone();
                                        st_fav.update(cx, |s, cx| {
                                            s.store.toggle_favorite_model(&id);
                                            cx.notify();
                                        });
                                    })
                                    .child(
                                        Icon::new(LucideIcon::Star)
                                            .size(palette.icon(12.5))
                                            .text_color(if is_fav {
                                                palette.warning
                                            } else {
                                                palette.text_muted.opacity(0.45)
                                            }),
                                    )
                                    .test_support(),
                            ),
                    )
                    .test_support()
            };

            let live_acp_elements: Vec<_> = live_rows
                .into_iter()
                .enumerate()
                .map(|(i, r)| {
                    let f = running_flat_idx;
                    running_flat_idx += 1;
                    render_model_row(f, i, "pop-acp-mdl", r)
                })
                .collect();
            let live_native_elements: Vec<_> = live_native_rows
                .into_iter()
                .enumerate()
                .map(|(i, r)| {
                    let f = running_flat_idx;
                    running_flat_idx += 1;
                    render_model_row(f, i, "pop-cat-mdl", r)
                })
                .collect();
            let mock_elements: Vec<_> = mock_rows
                .into_iter()
                .enumerate()
                .map(|(i, r)| {
                    let f = running_flat_idx;
                    running_flat_idx += 1;
                    render_model_row(f, i, "pop-mock-mdl", r)
                })
                .collect();

            let is_all_rail = effective_selected_provider.is_none();
            let is_fav_rail =
                effective_selected_provider.as_deref() == Some(FAVORITES_PROVIDER_KEY);

            motion::animate_popover(
                v_flex()
                    .w(px(pop_w))
                    .capture_key_down(move |ev: &gpui_kit::KeyDownEvent, window, cx| {
                        let key = ev.keystroke.key.as_str();
                        if key == "down" || key == "up" {
                            st_keys.update(cx, |s, cx| {
                                let rows = filtered_model_picker_rows(&s.store);
                                if rows.is_empty() {
                                    s.store.model_picker_focus_index = None;
                                    return;
                                }
                                let next = match (key, s.store.model_picker_focus_index) {
                                    ("down", None) => 0,
                                    ("down", Some(i)) => (i + 1).min(rows.len() - 1),
                                    ("up", None) => rows.len() - 1,
                                    ("up", Some(i)) => i.saturating_sub(1),
                                    _ => 0,
                                };
                                s.store.model_picker_focus_index = Some(next);
                                cx.notify();
                            });
                            cx.stop_propagation();
                        } else if key == "enter" {
                            let committed = st_keys.update(cx, |s, cx| {
                                let rows = filtered_model_picker_rows(&s.store);
                                if rows.is_empty() {
                                    return false;
                                }
                                let idx = s
                                    .store
                                    .model_picker_focus_index
                                    .filter(|&i| i < rows.len())
                                    .unwrap_or(0);
                                let chosen = rows[idx].id.clone();
                                s.store.set_active_model(&chosen);
                                cx.notify();
                                true
                            });
                            if committed {
                                pop_keys.update(cx, |p, cx| p.dismiss(window, cx));
                                cx.stop_propagation();
                            }
                        } else if key == "escape" {
                            st_keys.update(cx, |s, cx| {
                                s.store.model_picker_open = false;
                                s.store.model_picker_focus_index = None;
                                cx.notify();
                            });
                            pop_keys.update(cx, |p, cx| p.dismiss(window, cx));
                            cx.stop_propagation();
                        }
                    })
                    .child(
                        h_flex()
                            .w_full()
                            .items_stretch()
                            .overflow_hidden()
                            // Left compact Provider & Favorites Rail
                            .child(
                                v_flex()
                                    .w(px(44.0))
                                    .flex_shrink_0()
                                    .py_2()
                                    .gap_1()
                                    .items_center()
                                    .border_r_1()
                                    .border_color(palette.border_subtle)
                                    .bg(palette.bg_sidebar)
                                    .child(
                                        h_flex()
                                            .id("mdl-rail-all")
                                            .cursor_pointer()
                                            .size(px(32.0))
                                            .rounded_lg()
                                            .items_center()
                                            .justify_center()
                                            .bg(if is_all_rail {
                                                palette.bg_row_active
                                            } else {
                                                gpui_kit::transparent_black()
                                            })
                                            .hover(|s| s.bg(palette.bg_row_hover))
                                            .tooltip(move |window, cx| {
                                                Tooltip::new(t(locale, UiText::ModelPickerAll))
                                                    .build(window, cx)
                                            })
                                            .on_click(move |_, _, cx| {
                                                st_all.update(cx, |s, cx| {
                                                    s.store.model_picker_provider = None;
                                                    s.store.model_picker_focus_index = None;
                                                    cx.notify();
                                                });
                                            })
                                            .child(
                                                Icon::new(LucideIcon::Layers)
                                                    .size(palette.icon(15.0))
                                                    .text_color(if is_all_rail {
                                                        palette.accent
                                                    } else {
                                                        palette.text_muted
                                                    }),
                                            )
                                            .test_support(),
                                    )
                                    .child(
                                        h_flex()
                                            .id("mdl-rail-favorites")
                                            .cursor_pointer()
                                            .size(px(32.0))
                                            .rounded_lg()
                                            .items_center()
                                            .justify_center()
                                            .bg(if is_fav_rail {
                                                palette.bg_row_active
                                            } else {
                                                gpui_kit::transparent_black()
                                            })
                                            .hover(|s| s.bg(palette.bg_row_hover))
                                            .tooltip(move |window, cx| {
                                                Tooltip::new(t(
                                                    locale,
                                                    UiText::ModelPickerFavorites,
                                                ))
                                                .build(window, cx)
                                            })
                                            .on_click(move |_, _, cx| {
                                                st_fav_rail.update(cx, |s, cx| {
                                                    s.store.model_picker_provider =
                                                        if s.store.model_picker_provider.as_deref()
                                                            == Some(FAVORITES_PROVIDER_KEY)
                                                        {
                                                            None
                                                        } else {
                                                            Some(FAVORITES_PROVIDER_KEY.to_owned())
                                                        };
                                                    s.store.model_picker_focus_index = None;
                                                    cx.notify();
                                                });
                                            })
                                            .child(
                                                Icon::new(LucideIcon::Star)
                                                    .size(palette.icon(15.0))
                                                    .text_color(if is_fav_rail {
                                                        palette.warning
                                                    } else {
                                                        palette.text_muted
                                                    }),
                                            )
                                            .test_support(),
                                    )
                                    .children(visible_rail_providers.into_iter().map(
                                        |(key, tip, brand)| {
                                            let is_active =
                                                effective_selected_provider.as_deref() == Some(key);
                                            let is_mock_only =
                                                is_dev_mode && !live_provider_keys.contains(key);
                                            let tip_text = if is_mock_only {
                                                match locale {
                                                    Locale::EnUs => format!("{tip} · Static Mock"),
                                                    Locale::ZhCn => format!("{tip} · 静态 Mock"),
                                                }
                                            } else {
                                                tip.to_string()
                                            };
                                            let st_p = app.clone();
                                            let k = key.to_string();
                                            h_flex()
                                                .id(ElementId::Name(
                                                    format!("mdl-rail-{key}").into(),
                                                ))
                                                .relative()
                                                .cursor_pointer()
                                                .size(px(32.0))
                                                .rounded_lg()
                                                .items_center()
                                                .justify_center()
                                                .bg(if is_active {
                                                    palette.bg_row_active
                                                } else {
                                                    gpui_kit::transparent_black()
                                                })
                                                .hover(|s| s.bg(palette.bg_row_hover))
                                                .tooltip(move |window, cx| {
                                                    Tooltip::new(tip_text.clone()).build(window, cx)
                                                })
                                                .on_click(move |_, _, cx| {
                                                    let next = k.clone();
                                                    st_p.update(cx, |s, cx| {
                                                        if s.store.model_picker_provider.as_deref()
                                                            == Some(next.as_str())
                                                        {
                                                            s.store.model_picker_provider = None;
                                                        } else {
                                                            s.store.model_picker_provider =
                                                                Some(next);
                                                        }
                                                        s.store.model_picker_focus_index = None;
                                                        cx.notify();
                                                    });
                                                })
                                                .child(render_brand_icon(
                                                    brand,
                                                    palette.icon(15.5),
                                                    &palette,
                                                ))
                                                .when(is_mock_only, |btn| {
                                                    btn.child(
                                                        div()
                                                            .absolute()
                                                            .top(px(3.0))
                                                            .right(px(3.0))
                                                            .size(px(5.0))
                                                            .rounded_full()
                                                            .bg(palette.warning),
                                                    )
                                                })
                                                .test_support()
                                        },
                                    )),
                            )
                            // Right: Search + Scrollable Model Rows
                            .child(
                                v_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .child(
                                        h_flex()
                                            .id("cmp-model-panel")
                                            .px_2p5()
                                            .py_1p5()
                                            .gap_1p5()
                                            .items_center()
                                            .border_b_1()
                                            .border_color(palette.border_subtle)
                                            .test_support()
                                            .child(
                                                Icon::new(LucideIcon::Search)
                                                    .size(palette.icon(13.5))
                                                    .text_color(palette.text_muted),
                                            )
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .min_w_0()
                                                    .child(
                                                        Input::new(&search_in)
                                                            .appearance(false)
                                                            .bordered(false)
                                                            .small(),
                                                    ),
                                            )
                                            .when(!query.is_empty(), |bar| {
                                                bar.child(
                                                    h_flex()
                                                        .id("mdl-search-clear")
                                                        .cursor_pointer()
                                                        .size(px(20.0))
                                                        .rounded_md()
                                                        .items_center()
                                                        .justify_center()
                                                        .hover(|s| s.bg(palette.bg_row_hover))
                                                        .on_click(move |_, window, cx| {
                                                            search_clear.update(cx, |i, cx| {
                                                                i.set_value("", window, cx);
                                                            });
                                                            st_clear.update(cx, |s, cx| {
                                                                s.store.model_picker_query.clear();
                                                                s.store.model_picker_focus_index =
                                                                    None;
                                                                cx.notify();
                                                            });
                                                        })
                                                        .child(
                                                            Icon::new(LucideIcon::X)
                                                                .size(palette.icon(11.5))
                                                                .text_color(palette.text_muted),
                                                        ),
                                                )
                                            }),
                                    )
                                    .child(
                                        v_flex()
                                            .id("mdl-picker-list-scroll")
                                            .max_h(px(310.0))
                                            .min_h(px(88.0))
                                            .overflow_y_scrollbar()
                                            .p_1p5()
                                            .gap_0p5()
                                            .when(is_acp, |col| {
                                                col.child(
                                                    h_flex()
                                                        .px_2()
                                                        .py_1()
                                                        .items_center()
                                                        .justify_between()
                                                        .gap_2()
                                                        .child(
                                                            h_flex()
                                                                .items_center()
                                                                .gap_1p5()
                                                                .min_w_0()
                                                                .child(
                                                                    div()
                                                                        .size(px(6.0))
                                                                        .rounded_full()
                                                                        .bg(if is_probing_acp {
                                                                            palette.warning
                                                                        } else if acp_probe_err
                                                                            .is_some()
                                                                        {
                                                                            palette.danger
                                                                        } else {
                                                                            palette.success
                                                                        }),
                                                                )
                                                                .child(
                                                                    div()
                                                                        .text_size(palette.fs(10.5))
                                                                        .font_weight(
                                                                            gpui_kit::FontWeight::SEMIBOLD,
                                                                        )
                                                                        .text_color(palette.text_muted)
                                                                        .truncate()
                                                                        .child(if locale
                                                                            == Locale::ZhCn
                                                                        {
                                                                            format!(
                                                                                "{} ACP 实时模型",
                                                                                live_backend
                                                                                    .short_label()
                                                                            )
                                                                        } else {
                                                                            format!(
                                                                                "Live {} ACP Models",
                                                                                live_backend
                                                                                    .short_label()
                                                                            )
                                                                        }),
                                                                ),
                                                        )
                                                        .child(
                                                            h_flex()
                                                                .id("mdl-acp-refresh")
                                                                .cursor_pointer()
                                                                .flex_shrink_0()
                                                                .items_center()
                                                                .gap_1()
                                                                .px_1p5()
                                                                .py_0p5()
                                                                .rounded_md()
                                                                .hover(|s| {
                                                                    s.bg(palette.bg_row_hover)
                                                                })
                                                                .on_click(move |_, _, cx| {
                                                                    st_acp_refresh.update(
                                                                        cx,
                                                                        |s, cx| {
                                                                            s.probe_acp_models_for_backend(
                                                                                live_backend,
                                                                                true,
                                                                                cx,
                                                                            );
                                                                        },
                                                                    );
                                                                })
                                                                .child(
                                                                    Icon::new(LucideIcon::RefreshCw)
                                                                        .size(palette.icon(11.0))
                                                                        .text_color(
                                                                            palette.text_muted,
                                                                        ),
                                                                )
                                                                .child(
                                                                    div()
                                                                        .text_size(palette.fs(10.5))
                                                                        .text_color(
                                                                            palette.text_muted,
                                                                        )
                                                                        .child(if is_probing_acp {
                                                                            tr(
                                                                                locale,
                                                                                "Probing…",
                                                                                "查询中…",
                                                                            )
                                                                        } else {
                                                                            tr(
                                                                                locale, "Refresh",
                                                                                "刷新",
                                                                            )
                                                                        }),
                                                                )
                                                                .test_support(),
                                                        ),
                                                )
                                                .children(live_acp_elements)
                                            })
                                            .when(!is_acp, |col| {
                                                col.children(live_native_elements).when(
                                                    is_dev_mode && mock_count > 0,
                                                    |c| {
                                                        c.child(
                                                            h_flex()
                                                                .id("mdl-mock-section-header")
                                                                .when(
                                                                    live_native_count > 0,
                                                                    gpui_kit::Styled::mt_1p5,
                                                                )
                                                                .px_2()
                                                                .py_1()
                                                                .rounded_md()
                                                                .bg(palette
                                                                    .warning_soft
                                                                    .opacity(0.65))
                                                                .border_1()
                                                                .border_color(
                                                                    palette.warning.opacity(0.5),
                                                                )
                                                                .items_center()
                                                                .gap_1p5()
                                                                .child(
                                                                    Icon::new(LucideIcon::Bug)
                                                                        .size(palette.icon(11.5))
                                                                        .text_color(palette.warning),
                                                                )
                                                                .child(
                                                                    div()
                                                                        .text_size(palette.fs(10.5))
                                                                        .font_weight(
                                                                            gpui_kit::FontWeight::SEMIBOLD,
                                                                        )
                                                                        .text_color(palette.warning)
                                                                        .child(if locale
                                                                            == Locale::ZhCn
                                                                        {
                                                                            "静态 Mock 数据 · 仅开发者模式"
                                                                        } else {
                                                                            "Static Mock Data · Dev Mode Only"
                                                                        }),
                                                                )
                                                                .test_support(),
                                                        )
                                                        .children(mock_elements)
                                                    },
                                                )
                                            })
                                            .when(total_shown == 0, |col| {
                                                col.child(
                                                    v_flex()
                                                        .px_3()
                                                        .py_5()
                                                        .gap_2()
                                                        .items_center()
                                                        .child(
                                                            div()
                                                                .text_center()
                                                                .text_size(palette.fonts.xs)
                                                                .text_color(if acp_probe_err.is_some()
                                                                {
                                                                    palette.danger
                                                                } else {
                                                                    palette.text_muted
                                                                })
                                                                .child(if is_probing_acp {
                                                                    if locale == Locale::ZhCn {
                                                                        format!(
                                                                            "正在从 {} ACP 获取模型…",
                                                                            live_backend
                                                                                .short_label()
                                                                        )
                                                                    } else {
                                                                        format!(
                                                                            "Probing live models from {} ACP…",
                                                                            live_backend
                                                                                .short_label()
                                                                        )
                                                                    }
                                                                } else if let Some(ref err) =
                                                                    acp_probe_err
                                                                {
                                                                    err.clone()
                                                                } else if !is_acp
                                                                    && query.is_empty()
                                                                    && !is_fav_rail
                                                                {
                                                                    tr(
                                                                        locale,
                                                                        "No configured models available",
                                                                        "暂无已配置的可用模型",
                                                                    )
                                                                    .to_owned()
                                                                } else {
                                                                    t(
                                                                        locale,
                                                                        UiText::ModelPickerEmpty,
                                                                    )
                                                                    .to_owned()
                                                                }),
                                                        )
                                                        .when(
                                                            !is_acp
                                                                && query.is_empty()
                                                                && !is_fav_rail,
                                                            |box_el| {
                                                                box_el.child(
                                                                    action_button(
                                                                        "mdl-empty-open-providers",
                                                                        tr(
                                                                            locale,
                                                                            "Configure Providers",
                                                                            "配置 Providers",
                                                                        ),
                                                                        ControlTone::Secondary,
                                                                        ControlSize::Compact,
                                                                        &palette,
                                                                    )
                                                                    .icon(Icon::new(
                                                                        LucideIcon::Settings,
                                                                    ))
                                                                    .on_click(
                                                                        move |_, window, cx| {
                                                                            st_empty_providers
                                                                                .update(cx, |s, cx| {
                                                                                    s.store.resources_tab = ResourcesTab::Providers;
                                                                                    s.store.navigate_to_mode(PrimaryMode::Resources, timeline_scroll_y, true);
                                                                                    cx.notify();
                                                                                });
                                                                            pop_empty_providers
                                                                                .update(cx, |p, cx| {
                                                                                    p.dismiss(
                                                                                        window, cx,
                                                                                    )
                                                                                });
                                                                        },
                                                                    ),
                                                                )
                                                            },
                                                        )
                                                        .when(
                                                            is_acp
                                                                && !is_probing_acp
                                                                && query.is_empty(),
                                                            |box_el| {
                                                                box_el.child(
                                                                    action_button(
                                                                        "mdl-acp-empty-retry",
                                                                        tr(
                                                                            locale,
                                                                            "Fetch Live ACP Models",
                                                                            "重新获取 ACP 模型",
                                                                        ),
                                                                        ControlTone::Secondary,
                                                                        ControlSize::Compact,
                                                                        &palette,
                                                                    )
                                                                    .icon(Icon::new(
                                                                        LucideIcon::RefreshCw,
                                                                    ))
                                                                    .on_click(move |_, _, cx| {
                                                                        st_acp_retry.update(
                                                                            cx,
                                                                            |s, cx| {
                                                                                s.probe_acp_models_for_backend(
                                                                                    live_backend,
                                                                                    true,
                                                                                    cx,
                                                                                );
                                                                            },
                                                                        );
                                                                    }),
                                                                )
                                                            },
                                                        ),
                                                )
                                            }),
                                    ),
                            ),
                    )
                    // Full-width bottom footer: count · Agent + Provider settings link
                    .child(
                        h_flex()
                            .px_3()
                            .py_1p5()
                            .items_center()
                            .justify_between()
                            .border_t_1()
                            .border_color(palette.border_subtle)
                            .child(if !is_acp && mock_count > 0 {
                                h_flex()
                                    .items_center()
                                    .gap_1()
                                    .child(
                                        div()
                                            .text_size(palette.fs(11.0))
                                            .text_color(palette.text_muted)
                                            .child(if locale == Locale::ZhCn {
                                                format!("{live_native_count} 实时 ·")
                                            } else {
                                                format!("{live_native_count} live ·")
                                            }),
                                    )
                                    .child(
                                        div()
                                            .text_size(palette.fs(11.0))
                                            .font_weight(gpui_kit::FontWeight::MEDIUM)
                                            .text_color(palette.warning)
                                            .child(if locale == Locale::ZhCn {
                                                format!("{mock_count} 静态 Mock")
                                            } else {
                                                format!("{mock_count} static mock")
                                            }),
                                    )
                                    .into_any_element()
                            } else {
                                div()
                                    .text_size(palette.fs(11.0))
                                    .text_color(palette.text_muted)
                                    .child(if locale == Locale::ZhCn {
                                        format!(
                                            "{total_shown} 个模型 · {}",
                                            live_backend.short_label()
                                        )
                                    } else {
                                        format!(
                                            "{total_shown} models · {}",
                                            live_backend.short_label()
                                        )
                                    })
                                    .into_any_element()
                            })
                            .child(
                                h_flex()
                                    .id("mdl-provider-settings")
                                    .cursor_pointer()
                                    .items_center()
                                    .gap_1()
                                    .px_1p5()
                                    .py_0p5()
                                    .rounded_md()
                                    .hover(|s| s.bg(palette.bg_row_hover))
                                    .on_click(move |_, window, cx| {
                                        st_settings.update(cx, |s, cx| {
                                            s.store.resources_tab = ResourcesTab::Providers;
                                            s.store.navigate_to_mode(
                                                PrimaryMode::Resources,
                                                timeline_scroll_y,
                                                true,
                                            );
                                            cx.notify();
                                        });
                                        pop_settings.update(cx, |p, cx| p.dismiss(window, cx));
                                    })
                                    .child(
                                        div()
                                            .text_size(palette.fs(11.5))
                                            .font_weight(gpui_kit::FontWeight::MEDIUM)
                                            .text_color(palette.text_primary)
                                            .child(tr(locale, "Provider settings", "供应商设置")),
                                    )
                                    .child(
                                        Icon::new(LucideIcon::ArrowRight)
                                            .size(palette.icon(11.5))
                                            .text_color(palette.text_muted),
                                    )
                                    .test_support(),
                            ),
                    ),
                "anim-pop-model",
            )
        })
}
