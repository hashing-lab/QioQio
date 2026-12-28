use gpui_kit::base::InteractiveElementExt as _;

use super::*;

/// Fixed number of compact model rows visible in the picker list viewport so
/// switching provider filters or typing search queries NEVER causes vertical height jumping.
pub const MODEL_PICKER_VISIBLE_ROWS: usize = 6;

/// 2-column compact fixed-height Model Switcher:
/// - Left compact Provider & Favorites rail (scrollable, height-locked to right pane)
/// - Right search bar + fixed-6-row scrollable single-line model list (zero height jump)
/// - Hides redundant brand icons on rows when a specific provider rail filter is active
/// - Moves verbose ID/account/route metadata into row hover tooltips
/// - Supports Up/Down/Enter/Escape keyboard navigation
#[allow(clippy::too_many_arguments)]
pub(super) fn build_model_popover(
    app_state: &Entity<AppState>,
    model_search_input: &Entity<InputState>,
    active_backend: AgentBackend,
    active_model_id: &str,
    active_model_label: &str,
    active_model_relay_tag: Option<&str>,
    active_model_tooltip: Option<String>,
    is_active_model_mock: bool,
    model_picker_open: bool,
    timeline_scroll_y: f32,
    viewport_w: f32,
    trigger_max_w: gpui_kit::Pixels,
    trigger_locale: Locale,
    palette: DesktopPalette,
) -> FloatingPopover {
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
    let pop_w = 376.0_f32.min((viewport_w - 24.0).max(280.0));

    let st_trigger_probe = app_state.clone();
    let trailing_badge = if is_active_model_mock {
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
        active_model_relay_tag
            .map(str::trim)
            .filter(|tag| !tag.is_empty())
            .map(|tag| {
                div()
                    .id("cmp-model-channel-badge")
                    .flex_shrink_0()
                    .px_1()
                    .py(px(1.0))
                    .rounded_sm()
                    .bg(palette.bg_sidebar)
                    .border_1()
                    .border_color(palette.border_subtle)
                    .text_size(palette.fs(9.5))
                    .text_color(palette.text_muted)
                    .child(tag.to_owned())
                    .test_support()
                    .into_any_element()
            })
    };
    let trigger_btn = toolbar_select_trigger(
        "cmp-model-btn",
        Some(trigger_icon.into_any_element()),
        trigger_label,
        trailing_badge,
        None,
        palette.text_primary,
        Some(trigger_max_w),
        &palette,
    )
    .tooltip(active_model_tooltip.unwrap_or_else(|| active_model_label.to_string()))
    .on_click(move |_, _, cx| {
        st_trigger_probe.update(cx, |s, cx| {
            let b = s.store.active_agent_backend;
            if b != AgentBackend::Native {
                s.probe_acp_models_for_backend(b, false, cx);
            } else {
                s.probe_installed_cross_agent_acp_models(cx);
            }
        });
    });

    FloatingPopover::new("cmp-model-popover")
        .placement(Placement::Top)
        .align(Align::End)
        .offset(px(6.0))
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
                        } else {
                            s.probe_installed_cross_agent_acp_models(cx);
                        }
                    } else {
                        s.store.model_picker_focus_index = None;
                    }
                    cx.notify();
                }
            });
        })
        .trigger(trigger_btn)
        .content(move |_, window, cx| {
            let list_scroll = window
                .use_keyed_state("cmp-model-picker-list-scroll", cx, |_, _| ScrollHandle::new())
                .read(cx)
                .clone();
            let keys_scroll = list_scroll.clone();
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
            let mut usable_vendor_keys: std::collections::HashSet<&'static str> = catalog_all
                .iter()
                .filter(|r| !r.is_disabled() && parse_acp_rail_key(r.provider_key).is_none())
                .map(|r| r.provider_key)
                .collect();
            if catalog_all.iter().any(|r| {
                !r.is_disabled()
                    && r.source_tag
                        .as_deref()
                        .is_some_and(|t| t.eq_ignore_ascii_case("openrouter"))
            }) {
                usable_vendor_keys.insert("openrouter");
            }
            let live_provider_keys: std::collections::HashSet<&'static str> = catalog_all
                .iter()
                .filter(|r| !r.is_disabled() && !r.is_mock)
                .map(|r| r.provider_key)
                .collect();
            let active_acp_rail_agent = if is_acp
                && catalog_all
                    .iter()
                    .any(|r| r.is_live_acp && r.provider_key == acp_rail_key(live_backend))
            {
                Some(live_backend)
            } else {
                None
            };
            let external_rail_agents: Vec<AgentBackend> = [
                AgentBackend::AcpZcode,
                AgentBackend::AcpCodeBuddy,
                AgentBackend::AcpClaudeCode,
                AgentBackend::AcpCodex,
                AgentBackend::AcpPi,
            ]
            .into_iter()
            .filter(|&agent| {
                catalog_all
                    .iter()
                    .any(|r| r.requires_agent_switch == Some(agent))
            })
            .collect();
            let effective_selected_provider =
                resolve_effective_rail_key(selected_provider.as_deref(), &catalog_all)
                    .map(str::to_owned);
            let selected_external_agent = effective_selected_provider
                .as_deref()
                .and_then(parse_acp_rail_key)
                .filter(|b| external_rail_agents.contains(b));
            let is_all_rail = effective_selected_provider.is_none();
            let is_fav_rail =
                effective_selected_provider.as_deref() == Some(FAVORITES_PROVIDER_KEY);
            let is_provider_filtered = effective_selected_provider.is_some() && !is_fav_rail;
            // Under a specific provider/agent filter, the left rail already identifies the brand —
            // omit repetitive brand icons on the right-hand model rows.
            let show_row_brand_icon = !is_provider_filtered;

            let filtered = filter_model_picker_rows_with_catalog(store_snap, catalog_all);

            // Show the concise upstream channel tag on rows whenever disambiguation adds clarity:
            // - Always in `All` / `Favorites`;
            // - Under a vendor filter whenever multiple channels serve that vendor (e.g. BigModel
            //   + OpenRouter under Zhipu) OR when models are routed through a relay/aggregator
            //   channel distinct from the vendor itself (e.g. `z-ai/glm-*` via `OpenRouter`),
            //   preventing users from mistaking relayed models for ZCode ACP.
            let distinct_sources: std::collections::HashSet<&str> = filtered
                .iter()
                .filter_map(|r| r.source_tag.as_deref())
                .collect();
            let has_distinct_relay_channel = effective_selected_provider
                .as_deref()
                .filter(|k| *k != FAVORITES_PROVIDER_KEY && parse_acp_rail_key(k).is_none())
                .is_some_and(|vendor_key| {
                    distinct_sources
                        .iter()
                        .any(|tag| !source_tag_matches_vendor(vendor_key, tag))
                });
            let show_source_tag =
                !is_provider_filtered || distinct_sources.len() > 1 || has_distinct_relay_channel;

            let live_rows: Vec<PickerModelRow> =
                filtered.iter().filter(|r| r.is_live_acp).cloned().collect();
            let live_native_rows: Vec<PickerModelRow> = filtered
                .iter()
                .filter(|r| !r.is_live_acp && !r.is_mock && !r.is_disabled())
                .cloned()
                .collect();
            let mock_rows: Vec<PickerModelRow> = filtered
                .iter()
                .filter(|r| !r.is_live_acp && r.is_mock)
                .cloned()
                .collect();
            let external_rows: Vec<PickerModelRow> =
                filtered.iter().filter(|r| r.is_disabled()).cloned().collect();
            let external_count = external_rows.len();
            let live_count = live_rows.len() + live_native_rows.len();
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
                ("moonshot", "Moonshot / Kimi", BrandIcon::Kimi),
                ("minimax", "MiniMax", BrandIcon::MiniMax),
                ("local", "Local (Ollama / LM Studio)", BrandIcon::Ollama),
            ];
            let visible_rail_providers: Vec<(&'static str, &'static str, BrandIcon)> =
                rail_providers
                    .iter()
                    .copied()
                    .filter(|(key, _, _)| usable_vendor_keys.contains(key))
                    .collect();

            // Compact fixed geometry locked to exactly MODEL_PICKER_VISIBLE_ROWS (6 rows) so
            // switching filters or typing search never causes popover height jumps.
            let row_h = (32.0 * palette.ui_scale).round().clamp(30.0, 40.0);
            let row_gap = 2.0_f32;
            let list_pad_v = 10.0_f32;
            let fixed_list_h = (MODEL_PICKER_VISIBLE_ROWS as f32 * row_h)
                + (MODEL_PICKER_VISIBLE_ROWS.saturating_sub(1) as f32 * row_gap)
                + list_pad_v;
            let search_bar_h = (34.0 * palette.ui_scale).round().clamp(32.0, 40.0);
            let fixed_body_h = fixed_list_h + search_bar_h;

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
            let st_ext_switch = app.clone();
            let pop_ext_switch = pop.clone();
            let st_keys = app.clone();
            let pop_keys = pop.clone();

            let mut running_flat_idx = 0usize;
            let render_model_row = |flat_idx: usize,
                                    local_idx: usize,
                                    prefix: &'static str,
                                    row: PickerModelRow| {
                let is_disabled = row.is_disabled();
                let selected = !is_disabled && row.id == cur_model_id;
                let kbd_focused = !is_disabled && focus_idx == Some(flat_idx);
                let is_fav = favorite_ids.contains(&row.id);
                let mid = row.id.clone();
                let mid_fav = row.id.clone();
                let st = app.clone();
                let st_fav = app.clone();
                let pop_pick = pop.clone();
                let is_mock = row.is_mock;
                let tip_text = row.tooltip_detail.clone();
                let source_tag = show_source_tag.then(|| row.source_tag.clone()).flatten();
                let mock_badge_text = if locale == Locale::ZhCn { "模拟" } else { "MOCK" };

                if let Some(switch_label) = row.agent_switch_label(locale) {
                    let accessible_label = format!("{} — {switch_label}", row.label);
                    return crate::ui::controls::control_button(ElementId::Name(format!("{prefix}-{local_idx}").into()), crate::ui::controls::ControlTone::Ghost, crate::ui::controls::ControlSize::Compact, &palette)
                        .w_full()
                        .h(px(row_h))
                        .flex_shrink_0()
                        .disabled(true)
                        .cursor_not_allowed()
                        .accessibility_label(accessible_label)
                        .px(px(9.0))
                        .rounded(gpui_kit::component::button::ButtonRounded::Size(px(
                            crate::ui::controls::FLOATING_BUBBLE_ROW_RADIUS,
                        )))
                        .tooltip(tip_text)
                        .child(
                            h_flex()
                                .w_full()
                                .min_w_0()
                                .items_center()
                                .justify_between()
                                .gap_1p5()
                                .child(
                                    h_flex()
                                        .items_center()
                                        .gap_2()
                                        .flex_1()
                                        .min_w_0()
                                        .when(show_row_brand_icon, |inner| {
                                            inner.child(
                                                div()
                                                    .id(ElementId::Name(
                                                        format!(
                                                            "mdl-row-icon-{prefix}-{local_idx}"
                                                        )
                                                        .into(),
                                                    ))
                                                    .flex_shrink_0()
                                                    .child(render_brand_icon(
                                                        row.brand,
                                                        palette.icon(13.5),
                                                        &palette,
                                                    ))
                                                    .test_support(),
                                            )
                                        })
                                        .child(
                                            crate::ui::controls::inline_label(
                                                row.label,
                                                palette.fonts.xs,
                                                &palette,
                                            )
                                            .flex_1()
                                            .min_w_0()
                                            .font_weight(gpui_kit::FontWeight::NORMAL)
                                            .text_color(palette.text_muted)
                                            .truncate(),
                                        ),
                                )
                                .child(
                                    h_flex()
                                        .flex_shrink_0()
                                        .items_center()
                                        .gap_1()
                                        .child(
                                            crate::ui::controls::inline_label(
                                                switch_label,
                                                palette.fonts.micro,
                                                &palette,
                                            )
                                            .id(ElementId::Name(
                                                format!("mdl-switch-hint-{local_idx}").into(),
                                            ))
                                            .text_color(palette.text_secondary)
                                            .test_support(),
                                        )
                                        .child(
                                            Icon::new(LucideIcon::Lock)
                                                .size(palette.icon(11.5))
                                                .text_color(palette.text_muted),
                                        ),
                                ),
                        )
                        .into_any_element();
                }

                h_flex()
                    .id(ElementId::Name(format!("{prefix}-{local_idx}").into()))
                    .h(px(row_h))
                    .flex_shrink_0()
                    .cursor_pointer()
                    .px(px(9.0))
                    .rounded(px(crate::ui::controls::FLOATING_BUBBLE_ROW_RADIUS))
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
                            palette.warning_soft.opacity(0.28)
                        })
                        .border_1()
                        .border_color(if selected || kbd_focused {
                            palette.warning
                        } else {
                            palette.warning.opacity(0.42)
                        })
                        .hover(move |s| {
                            s.bg(if selected {
                                palette.warning_soft
                            } else {
                                palette.warning_soft.opacity(0.55)
                            })
                        })
                    })
                    .when(!is_mock, |r| {
                        r.bg(if selected {
                            palette.bg_row_active
                        } else {
                            gpui_kit::transparent_black()
                        })
                        .hover(|s| {
                            // Never paint the floating surface's own color over the model row.
                            let hover_bg = if selected || palette.bg_row_hover == palette.bg_surface_elevated {
                                palette.bg_row_active
                            } else {
                                palette.bg_row_hover
                            };
                            s.bg(hover_bg)
                        })
                    })
                    .tooltip(move |window, cx| Tooltip::new(tip_text.clone()).build(window, cx))
                    .on_click(move |_, window, cx| {
                        let id = mid.clone();
                        st.update(cx, |s, cx| {
                            s.store.set_active_model(&id);
                            if let Some(tid) = s.store.active_thread_id.clone() {
                                s.sync_bound_schedules_from_thread(&tid, cx);
                            }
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
                            .when(show_row_brand_icon, |inner| {
                                inner.child(
                                    div()
                                        .id(ElementId::Name(
                                            format!("mdl-row-icon-{prefix}-{local_idx}").into(),
                                        ))
                                        .flex_shrink_0()
                                        .child(render_brand_icon(
                                            row.brand,
                                            palette.icon(13.5),
                                            &palette,
                                        ))
                                        .test_support(),
                                )
                            })
                            .child(
                                crate::ui::controls::inline_label(
                                    row.label,
                                    palette.fonts.xs,
                                    &palette,
                                )
                                .flex_1()
                                .min_w_0()
                                .font_weight(if selected {
                                    gpui_kit::FontWeight::SEMIBOLD
                                } else {
                                    gpui_kit::FontWeight::NORMAL
                                })
                                .text_color(palette.text_primary)
                                .truncate(),
                            )
                            .when(is_mock, |l| {
                                l.child(
                                    div()
                                        .flex_shrink_0()
                                        .px_1()
                                        .py(px(0.5))
                                        .rounded_sm()
                                        .bg(palette.warning_soft)
                                        .border_1()
                                        .border_color(palette.warning)
                                        .text_size(palette.fs(9.0))
                                        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                        .text_color(palette.warning)
                                        .child(mock_badge_text),
                                )
                            }),
                    )
                    .child(
                        h_flex()
                            .flex_shrink_0()
                            .items_center()
                            .gap_1()
                            .when_some(source_tag, |r, tag| {
                                r.child(
                                    div()
                                        .px_1p5()
                                        .py(px(1.0))
                                        .rounded_md()
                                        .bg(palette.bg_sidebar)
                                        .border_1()
                                        .border_color(palette.border_subtle)
                                        .text_size(palette.fs(10.0))
                                        .text_color(palette.text_muted)
                                        .child(tag),
                                )
                            })
                            .when(selected, |r| {
                                r.child(
                                    Icon::new(LucideIcon::Check)
                                        .size(palette.icon(13.0))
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
                                    .size(px(22.0))
                                    .rounded_md()
                                    .items_center()
                                    .justify_center()
                                    .hover(|s| s.bg(palette.action_hover()))
                                    .on_mouse_down(gpui_kit::MouseButton::Left, |_, _, cx| {
                                        cx.stop_propagation();
                                    })
                                    .on_click(move |_, _, cx| {
                                        cx.stop_propagation();
                                        let id = mid_fav.clone();
                                        st_fav.update(cx, |s, cx| {
                                            let store = &mut s.store;
                                            let in_favorites = store.model_picker_provider.as_deref()
                                                == Some(FAVORITES_PROVIDER_KEY);
                                            // Unstarring can remove a row from this view. A
                                            // numeric focus index must not silently change which
                                            // model Enter would choose.
                                            let focused_model = if in_favorites {
                                                store.model_picker_focus_index.and_then(|index| {
                                                    filtered_model_picker_rows(store)
                                                        .into_iter()
                                                        .nth(index)
                                                        .map(|row| row.id)
                                                })
                                            } else {
                                                None
                                            };
                                            store.toggle_favorite_model(&id);
                                            if in_favorites {
                                                store.model_picker_focus_index = focused_model
                                                    .and_then(|model| {
                                                        filtered_model_picker_rows(store)
                                                            .iter()
                                                            .position(|row| row.id == model)
                                                    });
                                            }
                                            cx.notify();
                                        });
                                    })
                                    .child(
                                        Icon::new(LucideIcon::Star)
                                            .size(palette.icon(12.0))
                                            .text_color(if is_fav {
                                                palette.warning
                                            } else {
                                                palette.text_muted.opacity(0.24)
                                            }),
                                    )
                                    .test_support(),
                            ),
                    )
                    .test_support()
                    .into_any_element()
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

            let external_row_offset = live_native_elements.len();
            let external_elements: Vec<_> = external_rows
                .into_iter()
                .enumerate()
                .map(|(i, r)| {
                    let f = running_flat_idx;
                    running_flat_idx += 1;
                    render_model_row(f, external_row_offset + i, "pop-cat-mdl", r)
                })
                .collect();

            let acp_refresh_tip = if locale == Locale::ZhCn {
                if is_probing_acp {
                    format!("正在从 {} ACP 获取模型…", live_backend.short_label())
                } else {
                    format!("刷新 {} ACP 模型", live_backend.short_label())
                }
            } else if is_probing_acp {
                format!("Probing {} ACP models…", live_backend.short_label())
            } else {
                format!("Refresh {} ACP models", live_backend.short_label())
            };

            let app_search_ctx = app.clone();
            motion::animate_popover_for(
                crate::ui::controls::style_floating_bubble(
                    v_flex()
                        .w(px(pop_w))
                        .overflow_hidden()
                    .capture_key_down(move |ev: &gpui_kit::KeyDownEvent, window, cx| {
                        let key = ev.keystroke.key.as_str();
                        if key == "down" || key == "up" {
                            st_keys.update(cx, |s, cx| {
                                let rows = filtered_model_picker_rows(&s.store);
                                let enabled_indices: Vec<usize> = rows
                                    .iter()
                                    .enumerate()
                                    .filter_map(|(idx, r)| (!r.is_disabled()).then_some(idx))
                                    .collect();
                                if enabled_indices.is_empty() {
                                    s.store.model_picker_focus_index = None;
                                    cx.notify();
                                    return;
                                }
                                let next = match (key, s.store.model_picker_focus_index) {
                                    ("down", None) => enabled_indices[0],
                                    ("down", Some(cur)) => enabled_indices
                                        .iter()
                                        .copied()
                                        .find(|&i| i > cur)
                                        .unwrap_or(*enabled_indices.last().unwrap()),
                                    ("up", None) => *enabled_indices.last().unwrap(),
                                    ("up", Some(cur)) => enabled_indices
                                        .iter()
                                        .copied()
                                        .rev()
                                        .find(|&i| i < cur)
                                        .unwrap_or(enabled_indices[0]),
                                    _ => enabled_indices[0],
                                };
                                s.store.model_picker_focus_index = Some(next);
                                // Mock rows have a section heading above them in the scroll area.
                                keys_scroll.scroll_to_item(next + usize::from(rows[next].is_mock));
                                cx.notify();
                            });
                            cx.stop_propagation();
                        } else if key == "enter" {
                            let committed = st_keys.update(cx, |s, cx| {
                                let rows = filtered_model_picker_rows(&s.store);
                                let chosen = s
                                    .store
                                    .model_picker_focus_index
                                    .and_then(|i| rows.get(i))
                                    .filter(|r| !r.is_disabled())
                                    .or_else(|| rows.iter().find(|r| !r.is_disabled()));
                                let Some(row) = chosen else {
                                    return false;
                                };
                                let chosen_id = row.id.clone();
                                s.store.set_active_model(&chosen_id);
                                if let Some(tid) = s.store.active_thread_id.clone() {
                                    s.sync_bound_schedules_from_thread(&tid, cx);
                                }
                                cx.notify();
                                true
                            });
                            if committed {
                                pop_keys.update(cx, |p, cx| p.dismiss(window, cx));
                            }
                            cx.stop_propagation();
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
                            .h(px(fixed_body_h))
                            .items_stretch()
                            .overflow_hidden()
                            // Left compact rail (`44px`):
                            // - Pinned Top: All + Favorites + hairline divider (never scrolls away)
                            // - Cleanly Wheel-Scrollable Middle: active ACP + usable vendors
                            //   (uses `.overflow_y_scroll()` without a thick permanent scrollbar bar
                            //    crowding the compact icon strip)
                            // - Pinned Bottom: hairline divider + External ACP Agents (`Z🔒`)
                            .child(
                                v_flex()
                                    .w(px(44.0))
                                    .h_full()
                                    .flex_shrink_0()
                                    .border_r_1()
                                    .border_color(palette.border_subtle)
                                    .bg(palette.bg_sidebar)
                                    .overflow_hidden()
                                    .justify_between()
                                    .child(
                                        v_flex()
                                            .id("mdl-rail-pinned-top")
                                            .flex_shrink_0()
                                            .w_full()
                                            .pt_1p5()
                                            .pb_1()
                                            .gap_1()
                                            .items_center()
                                            .child(
                                                h_flex()
                                                    .id("mdl-rail-all")
                                                    .flex_shrink_0()
                                                    .cursor_pointer()
                                                    .size(px(28.0))
                                                    .rounded_md()
                                                    .items_center()
                                                    .justify_center()
                                                    .bg(if is_all_rail {
                                                        palette.bg_row_active
                                                    } else {
                                                        gpui_kit::transparent_black()
                                                    })
                                                    .hover(|s| s.bg(palette.action_hover()))
                                                    .tooltip(move |window, cx| {
                                                        Tooltip::new(tr(
                                                            locale,
                                                            "Available with current agent",
                                                            "当前 Agent 可用模型",
                                                        ))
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
                                                            .size(palette.icon(14.0))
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
                                                    .flex_shrink_0()
                                                    .cursor_pointer()
                                                    .size(px(28.0))
                                                    .rounded_md()
                                                    .items_center()
                                                    .justify_center()
                                                    .bg(if is_fav_rail {
                                                        palette.bg_row_active
                                                    } else {
                                                        gpui_kit::transparent_black()
                                                    })
                                                    .hover(|s| s.bg(palette.action_hover()))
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
                                                                if s.store
                                                                    .model_picker_provider
                                                                    .as_deref()
                                                                    == Some(FAVORITES_PROVIDER_KEY)
                                                                {
                                                                    None
                                                                } else {
                                                                    Some(
                                                                        FAVORITES_PROVIDER_KEY
                                                                            .to_owned(),
                                                                    )
                                                                };
                                                            s.store.model_picker_focus_index = None;
                                                            cx.notify();
                                                        });
                                                    })
                                                    .child(
                                                        Icon::new(LucideIcon::Star)
                                                            .size(palette.icon(14.0))
                                                            .text_color(if is_fav_rail {
                                                                palette.warning
                                                            } else {
                                                                palette.text_muted
                                                            }),
                                                    )
                                                    .test_support(),
                                            )
                                            .when(
                                                active_acp_rail_agent.is_some()
                                                    || !visible_rail_providers.is_empty(),
                                                |top| {
                                                    top.child(
                                                        div()
                                                            .w(px(22.0))
                                                            .h(px(1.0))
                                                            .mt_0p5()
                                                            .bg(palette.border_subtle),
                                                    )
                                                },
                                            ),
                                    )
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_h_0()
                                            .w_full()
                                            .overflow_hidden()
                                            .child(
                                                v_flex()
                                                    .id("mdl-rail-scroll")
                                                    .size_full()
                                                    .overflow_y_scroll()
                                                    .py_1()
                                                    .gap_1()
                                                    .items_center()
                                                    .when_some(
                                                        active_acp_rail_agent,
                                                        |rail, active_agent| {
                                                            let key = acp_rail_key(active_agent);
                                                            let is_active =
                                                                effective_selected_provider
                                                                    .as_deref()
                                                                    == Some(key);
                                                            let tip_text = if locale == Locale::ZhCn
                                                            {
                                                                format!(
                                                                    "{} 原生模型（当前 Agent）",
                                                                    active_agent.short_label()
                                                                )
                                                            } else {
                                                                format!(
                                                                    "{} native models (Active agent)",
                                                                    active_agent.short_label()
                                                                )
                                                            };
                                                            let st_a = app.clone();
                                                            let k = key.to_string();
                                                            rail.child(
                                                                h_flex()
                                                                    .id(ElementId::Name(
                                                                        format!(
                                                                            "mdl-rail-{}",
                                                                            key.replace(':', "-")
                                                                        )
                                                                        .into(),
                                                                    ))
                                                                    .flex_shrink_0()
                                                                    .cursor_pointer()
                                                                    .size(px(28.0))
                                                                    .rounded_md()
                                                                    .items_center()
                                                                    .justify_center()
                                                                    .bg(if is_active {
                                                                        palette.bg_row_active
                                                                    } else {
                                                                        gpui_kit::transparent_black(
                                                                        )
                                                                    })
                                                                    .hover(|s| {
                                                                        s.bg(palette.action_hover())
                                                                    })
                                                                    .tooltip(move |window, cx| {
                                                                        Tooltip::new(
                                                                            tip_text.clone(),
                                                                        )
                                                                        .build(window, cx)
                                                                    })
                                                                    .on_click(move |_, _, cx| {
                                                                        let next = k.clone();
                                                                        st_a.update(cx, |s, cx| {
                                                                            if s.store
                                                                                .model_picker_provider
                                                                                .as_deref()
                                                                                == Some(
                                                                                    next.as_str(),
                                                                                )
                                                                            {
                                                                                s.store.model_picker_provider = None;
                                                                            } else {
                                                                                s.store.model_picker_provider = Some(next);
                                                                            }
                                                                            s.store.model_picker_focus_index = None;
                                                                            cx.notify();
                                                                        });
                                                                    })
                                                                    .child(render_agent_runtime_icon(
                                                                        active_agent,
                                                                        palette.icon(14.0),
                                                                        &palette,
                                                                    ))
                                                                    .test_support(),
                                                            )
                                                        },
                                                    )
                                                    .children(
                                                        visible_rail_providers.into_iter().map(
                                                            |(key, tip, brand)| {
                                                                let is_active =
                                                                    effective_selected_provider
                                                                        .as_deref()
                                                                        == Some(key);
                                                                let is_mock_only = is_dev_mode
                                                                    && !live_provider_keys
                                                                        .contains(key);
                                                                let tip_text = if is_mock_only {
                                                                    match locale {
                                                                        Locale::EnUs => {
                                                                            format!(
                                                                                "{tip} · Static Mock"
                                                                            )
                                                                        }
                                                                        Locale::ZhCn => {
                                                                            format!(
                                                                                "{tip} · 静态 Mock"
                                                                            )
                                                                        }
                                                                    }
                                                                } else {
                                                                    tip.to_string()
                                                                };
                                                                let st_p = app.clone();
                                                                let k = key.to_string();
                                                                h_flex()
                                                                    .id(ElementId::Name(
                                                                        format!("mdl-rail-{key}")
                                                                            .into(),
                                                                    ))
                                                                    .relative()
                                                                    .flex_shrink_0()
                                                                    .cursor_pointer()
                                                                    .size(px(28.0))
                                                                    .rounded_md()
                                                                    .items_center()
                                                                    .justify_center()
                                                                    .bg(if is_active {
                                                                        palette.bg_row_active
                                                                    } else {
                                                                        gpui_kit::transparent_black(
                                                                        )
                                                                    })
                                                                    .hover(|s| {
                                                                        s.bg(palette.action_hover())
                                                                    })
                                                                    .tooltip(move |window, cx| {
                                                                        Tooltip::new(
                                                                            tip_text.clone(),
                                                                        )
                                                                        .build(window, cx)
                                                                    })
                                                                    .on_click(move |_, _, cx| {
                                                                        let next = k.clone();
                                                                        st_p.update(cx, |s, cx| {
                                                                            if s.store
                                                                                .model_picker_provider
                                                                                .as_deref()
                                                                                == Some(
                                                                                    next.as_str(),
                                                                                )
                                                                            {
                                                                                s.store.model_picker_provider = None;
                                                                            } else {
                                                                                s.store.model_picker_provider = Some(next);
                                                                            }
                                                                            s.store.model_picker_focus_index = None;
                                                                            cx.notify();
                                                                        });
                                                                    })
                                                                    .child(render_brand_icon(
                                                                        brand,
                                                                        palette.icon(14.0),
                                                                        &palette,
                                                                    ))
                                                                    .when(is_mock_only, |btn| {
                                                                        btn.child(
                                                                            div()
                                                                                .absolute()
                                                                                .top(px(2.5))
                                                                                .right(px(2.5))
                                                                                .size(px(4.5))
                                                                                .rounded_full()
                                                                                .bg(palette.warning),
                                                                        )
                                                                    })
                                                                    .test_support()
                                                            },
                                                        ),
                                                    ),
                                            ),
                                    )
                                    .when(!external_rail_agents.is_empty(), |rail| {
                                        rail.child(
                                            v_flex()
                                                .id("mdl-rail-external-agents")
                                                .flex_shrink_0()
                                                .w_full()
                                                .pb_1p5()
                                                .pt_1()
                                                .gap_1()
                                                .items_center()
                                                .child(
                                                    div()
                                                        .w(px(22.0))
                                                        .h(px(1.0))
                                                        .bg(palette.border_subtle),
                                                )
                                                .children(external_rail_agents.into_iter().map(
                                                    |ext_agent| {
                                                        let key = acp_rail_key(ext_agent);
                                                        let is_active =
                                                            effective_selected_provider.as_deref()
                                                                == Some(key);
                                                        let tip_text = if locale == Locale::ZhCn {
                                                            format!(
                                                                "{}（外部 Agent · 需切换后使用）",
                                                                ext_agent.short_label()
                                                            )
                                                        } else {
                                                            format!(
                                                                "{} (External agent · switch to use)",
                                                                ext_agent.short_label()
                                                            )
                                                        };
                                                        let st_ext = app.clone();
                                                        let k = key.to_string();
                                                        h_flex()
                                                            .id(ElementId::Name(
                                                                format!(
                                                                    "mdl-rail-{}",
                                                                    key.replace(':', "-")
                                                                )
                                                                .into(),
                                                            ))
                                                            .relative()
                                                            .flex_shrink_0()
                                                            .cursor_pointer()
                                                            .size(px(28.0))
                                                            .rounded_md()
                                                            .items_center()
                                                            .justify_center()
                                                            .opacity(if is_active {
                                                                1.0
                                                            } else {
                                                                0.62
                                                            })
                                                            .bg(if is_active {
                                                                palette.bg_row_active
                                                            } else {
                                                                gpui_kit::transparent_black()
                                                            })
                                                            .hover(|s| {
                                                                s.bg(palette.action_hover())
                                                                    .opacity(0.95)
                                                            })
                                                            .tooltip(move |window, cx| {
                                                                Tooltip::new(tip_text.clone())
                                                                    .build(window, cx)
                                                            })
                                                            .on_click(move |_, _, cx| {
                                                                let next = k.clone();
                                                                st_ext.update(cx, |s, cx| {
                                                                    if s.store
                                                                        .model_picker_provider
                                                                        .as_deref()
                                                                        == Some(next.as_str())
                                                                    {
                                                                        s.store
                                                                            .model_picker_provider =
                                                                            None;
                                                                    } else {
                                                                        s.store
                                                                            .model_picker_provider =
                                                                            Some(next);
                                                                    }
                                                                    s.store
                                                                        .model_picker_focus_index =
                                                                        None;
                                                                    cx.notify();
                                                                });
                                                            })
                                                            .child(render_agent_runtime_icon(
                                                                ext_agent,
                                                                palette.icon(13.5),
                                                                &palette,
                                                            ))
                                                            .child(
                                                                div()
                                                                    .absolute()
                                                                    .bottom(px(0.5))
                                                                    .right(px(0.5))
                                                                    .size(px(11.0))
                                                                    .rounded_full()
                                                                    .bg(palette.bg_surface)
                                                                    .border_1()
                                                                    .border_color(
                                                                        palette.border_subtle,
                                                                    )
                                                                    .flex()
                                                                    .items_center()
                                                                    .justify_center()
                                                                    .child(
                                                                        Icon::new(LucideIcon::Lock)
                                                                            .size(palette.icon(7.0))
                                                                            .text_color(
                                                                                palette.text_muted,
                                                                            ),
                                                                    ),
                                                            )
                                                            .test_support()
                                                    },
                                                ))
                                                .test_support(),
                                        )
                                    }),
                            )
                            // Right: Compact Search Bar + Fixed-Height 6-Row Scrollable List
                            .child(
                                v_flex()
                                    .flex_1()
                                    .h_full()
                                    .min_w_0()
                                    .child(
                                        h_flex()
                                            .id("cmp-model-panel")
                                            .h(px(search_bar_h))
                                            .flex_shrink_0()
                                            .px_2p5()
                                            .gap_1p5()
                                            .items_center()
                                            .border_b_1()
                                            .border_color(palette.border_subtle)
                                            .test_support()
                                            .child(
                                                Icon::new(LucideIcon::Search)
                                                    .size(palette.icon(13.0))
                                                    .text_color(palette.text_muted),
                                            )
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .min_w_0()
                                                    .child(
                                                        crate::ui::context_menu::with_input_edit_context_menu(
                                                            Input::new(&search_in)
                                                                .appearance(false)
                                                                .bordered(false)
                                                                .small(),
                                                            &search_in,
                                                            &app_search_ctx,
                                                        ),
                                                    ),
                                            )
                                            .when(!query.is_empty(), |bar| {
                                                bar.child(
                                                    h_flex()
                                                        .id("mdl-search-clear")
                                                        .test_support()
                                                        .cursor_pointer()
                                                        .size(px(20.0))
                                                        .rounded_md()
                                                        .items_center()
                                                        .justify_center()
                                                        .hover(|s| s.bg(palette.action_hover()))
                                                        .on_click(move |_, window, cx| {
                                                            search_clear.update(cx, |i, cx| {
                                                                i.set_value("", window, cx);
                                                                i.focus_handle(cx).focus(window, cx);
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
                                            })
                                            .when(is_acp, |bar| {
                                                bar.child(
                                                    h_flex()
                                                        .id("mdl-acp-refresh")
                                                        .cursor_pointer()
                                                        .flex_shrink_0()
                                                        .size(px(22.0))
                                                        .rounded_md()
                                                        .items_center()
                                                        .justify_center()
                                                        .hover(|s| s.bg(palette.action_hover()))
                                                        .tooltip(move |window, cx| {
                                                            Tooltip::new(acp_refresh_tip.clone())
                                                                .build(window, cx)
                                                        })
                                                        .on_click(move |_, _, cx| {
                                                            st_acp_refresh.update(cx, |s, cx| {
                                                                s.probe_acp_models_for_backend(
                                                                    live_backend,
                                                                    true,
                                                                    cx,
                                                                );
                                                            });
                                                        })
                                                        .child(
                                                            Icon::new(LucideIcon::RefreshCw)
                                                                .size(palette.icon(11.5))
                                                                .text_color(if is_probing_acp {
                                                                    palette.warning
                                                                } else if acp_probe_err.is_some() {
                                                                    palette.danger
                                                                } else {
                                                                    palette.text_muted
                                                                }),
                                                        )
                                                        .test_support(),
                                                )
                                            }),
                                    )
                                    .child(
                                        v_flex()
                                            .id("mdl-picker-list-viewport")
                                            .w_full()
                                            .h(px(fixed_list_h))
                                            .flex_shrink_0()
                                            .overflow_hidden()
                                            .when_some(
                                                selected_external_agent,
                                                |vp, ext_agent| {
                                                    let st_sw = st_ext_switch.clone();
                                                    let pop_sw = pop_ext_switch.clone();
                                                    let banner_text = if locale == Locale::ZhCn {
                                                        format!(
                                                            "{} 独占模型 · 需切换 Agent",
                                                            ext_agent.short_label()
                                                        )
                                                    } else {
                                                        format!(
                                                            "{} exclusive · switch agent",
                                                            ext_agent.short_label()
                                                        )
                                                    };
                                                    vp.child(
                                                        h_flex()
                                                            .id("mdl-ext-agent-banner")
                                                            .flex_shrink_0()
                                                            .w_full()
                                                            .px_2p5()
                                                            .py_1p5()
                                                            .gap_2()
                                                            .items_center()
                                                            .justify_between()
                                                            .bg(palette.bg_sidebar)
                                                            .border_b_1()
                                                            .border_color(palette.border_subtle)
                                                            .child(
                                                                h_flex()
                                                                    .items_center()
                                                                    .gap_1p5()
                                                                    .flex_1()
                                                                    .min_w_0()
                                                                    .child(
                                                                        Icon::new(LucideIcon::Lock)
                                                                            .size(palette.icon(11.5))
                                                                            .text_color(
                                                                                palette.text_muted,
                                                                            ),
                                                                    )
                                                                    .child(
                                                                        div()
                                                                            .flex_1()
                                                                            .min_w_0()
                                                                            .truncate()
                                                                            .text_size(
                                                                                palette.fs(11.0),
                                                                            )
                                                                            .text_color(
                                                                                palette
                                                                                    .text_secondary,
                                                                            )
                                                                            .child(banner_text),
                                                                    ),
                                                            )
                                                            .child(
                                                                action_button(
                                                                    "mdl-ext-agent-switch",
                                                                    tr(locale, "Switch →", "切换 →"),
                                                                    ControlTone::Primary,
                                                                    ControlSize::Compact,
                                                                    &palette,
                                                                )
                                                                .on_click(
                                                                    move |_, window, cx| {
                                                                        let switched_now = st_sw
                                                                            .update(cx, |s, cx| {
                                                                                let ok = s
                                                                                    .store
                                                                                    .request_agent_backend_switch(
                                                                                        ext_agent,
                                                                                    );
                                                                                if ok {
                                                                                    s.store.model_picker_provider = Some(
                                                                                        acp_rail_key(ext_agent)
                                                                                            .to_owned(),
                                                                                    );
                                                                                    s.store.model_picker_focus_index = None;
                                                                                    s.probe_acp_models_for_backend(
                                                                                        ext_agent,
                                                                                        false,
                                                                                        cx,
                                                                                    );
                                                                                    if let Some(tid) = s.store.active_thread_id.clone() {
                                                                                        s.sync_bound_schedules_from_thread(&tid, cx);
                                                                                    }
                                                                                }
                                                                                cx.notify();
                                                                                ok
                                                                            });
                                                                        if !switched_now {
                                                                            pop_sw.update(
                                                                                cx,
                                                                                |p, cx| {
                                                                                    p.dismiss(
                                                                                        window, cx,
                                                                                    )
                                                                                },
                                                                            );
                                                                        }
                                                                    },
                                                                ),
                                                            )
                                                            .test_support(),
                                                    )
                                                },
                                            )
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .min_h_0()
                                                    .w_full()
                                                    .overflow_hidden()
                                                    .child(
                                                        v_flex()
                                                            .id("mdl-picker-list-scroll")
                                                            .size_full()
                                                            .overflow_y_scroll()
                                                            .lock_scroll_axis()
                                                            .track_scroll(&list_scroll)
                                                            .pl_1p5()
                                                            .pr_2p5()
                                                            .py(px(5.0))
                                                            .gap(px(row_gap))
                                                            .children(live_acp_elements)
                                                            .children(live_native_elements)
                                                    .when(
                                                        !is_acp && is_dev_mode && mock_count > 0,
                                                        |c| {
                                                            c.child(
                                                                h_flex()
                                                                    .id("mdl-mock-section-header")
                                                                    .flex_shrink_0()
                                                                    .when(
                                                                        live_count > 0,
                                                                        gpui_kit::Styled::mt_1,
                                                                    )
                                                                    .px_2()
                                                                    .py_0p5()
                                                                    .rounded_md()
                                                                    .bg(palette
                                                                        .warning_soft
                                                                        .opacity(0.65))
                                                                    .border_1()
                                                                    .border_color(
                                                                        palette
                                                                            .warning
                                                                            .opacity(0.5),
                                                                    )
                                                                    .items_center()
                                                                    .gap_1p5()
                                                                    .child(
                                                                        Icon::new(LucideIcon::Bug)
                                                                            .size(
                                                                                palette.icon(11.0),
                                                                            )
                                                                            .text_color(
                                                                                palette.warning,
                                                                            ),
                                                                    )
                                                                    .child(
                                                                        div()
                                                                            .text_size(
                                                                                palette.fs(10.0),
                                                                            )
                                                                            .font_weight(
                                                                                gpui_kit::FontWeight::SEMIBOLD,
                                                                            )
                                                                            .text_color(
                                                                                palette.warning,
                                                                            )
                                                                            .child(if locale
                                                                                == Locale::ZhCn
                                                                            {
                                                                                "静态 Mock · 仅开发者模式"
                                                                            } else {
                                                                                "Static Mock · Dev Mode"
                                                                            }),
                                                                    )
                                                                    .test_support(),
                                                            )
                                                            .children(mock_elements)
                                                        },
                                                    )
                                                    .children(external_elements)
                                                    .when(total_shown == 0, |col| {
                                                        col.child(
                                                            v_flex()
                                                                .w_full()
                                                                .h_full()
                                                                .px_3()
                                                                .gap_2()
                                                                .items_center()
                                                                .justify_center()
                                                                .child(
                                                                    div()
                                                                        .text_center()
                                                                        .text_size(palette.fonts.xs)
                                                                        .text_color(
                                                                            if acp_probe_err
                                                                                .is_some()
                                                                            {
                                                                                palette.danger
                                                                            } else {
                                                                                palette.text_muted
                                                                            },
                                                                        )
                                                                        .child(if is_probing_acp {
                                                                            if locale
                                                                                == Locale::ZhCn
                                                                            {
                                                                                format!(
                                                                                    "正在从 {} ACP 获取模型…",
                                                                                    live_backend
                                                                                        .short_label()
                                                                                )
                                                                            } else {
                                                                                format!(
                                                                                    "Probing {} ACP models…",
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
                                                                                            s.store.navigate_to_settings_tab(
                                                                                                crate::state::SettingsTab::ModelProviders,
                                                                                                timeline_scroll_y,
                                                                                                true,
                                                                                            );
                                                                                            s.scan_local_credentials(cx);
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
                                                    })
                                                    .map(|rows| {
                                                        gpui_kit::base::ScrollBounce::new(
                                                            "cmp-model-picker-list-bounce",
                                                            &list_scroll,
                                                            rows,
                                                        )
                                                    }),
                                                    )
                                                    .vertical_scrollbar(&list_scroll),
                                            )
                                            .test_support(),
                                    ),
                            ),
                    )
                    // Compact bottom footer: count · Agent + Provider settings link
                    .child(
                        h_flex()
                            .px_3()
                            .py_1p5()
                            .items_center()
                            .justify_between()
                            .bg(palette.bg_sidebar)
                            .border_t_1()
                            .border_color(palette.border_subtle)
                            .child(if let Some(ext_agent) = selected_external_agent {
                                div()
                                    .text_size(palette.fs(10.5))
                                    .text_color(palette.text_muted)
                                    .child(if locale == Locale::ZhCn {
                                        format!(
                                            "{total_shown} 个模型 · 仅 {} 可用",
                                            ext_agent.short_label()
                                        )
                                    } else {
                                        format!(
                                            "{total_shown} models · {} only",
                                            ext_agent.short_label()
                                        )
                                    })
                                    .into_any_element()
                            } else if external_count > 0 {
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(palette.fonts.micro)
                                    .text_color(palette.text_muted)
                                    .child(match locale {
                                        Locale::ZhCn => format!(
                                            "{live_count} 可用 · {external_count} 需切换",
                                        ),
                                        Locale::EnUs => format!(
                                            "{live_count} available · {external_count} locked",
                                        ),
                                    })
                                    .into_any_element()
                            } else if !is_acp && mock_count > 0 {
                                h_flex()
                                    .items_center()
                                    .gap_1()
                                    .child(
                                        div()
                                            .text_size(palette.fs(10.5))
                                            .text_color(palette.text_muted)
                                            .child(if locale == Locale::ZhCn {
                                                format!("{live_count} 实时 ·")
                                            } else {
                                                format!("{live_count} live ·")
                                            }),
                                    )
                                    .child(
                                        div()
                                            .text_size(palette.fs(10.5))
                                            .font_weight(gpui_kit::FontWeight::MEDIUM)
                                            .text_color(palette.warning)
                                            .child(if locale == Locale::ZhCn {
                                                format!("{mock_count} 模拟")
                                            } else {
                                                format!("{mock_count} mock")
                                            }),
                                    )
                                    .into_any_element()
                            } else {
                                div()
                                    .text_size(palette.fs(10.5))
                                    .text_color(palette.text_muted)
                                    .child(if locale == Locale::ZhCn {
                                        format!(
                                            "{live_count} 个可用模型 · {}",
                                            live_backend.short_label()
                                        )
                                    } else {
                                        format!(
                                            "{live_count} available · {}",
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
                                    .hover(|s| s.bg(palette.action_hover()))
                                    .on_click(move |_, window, cx| {
                                        st_settings.update(cx, |s, cx| {
                                            s.store.resources_tab = ResourcesTab::Providers;
                                            s.store.navigate_to_settings_tab(
                                                crate::state::SettingsTab::ModelProviders,
                                                timeline_scroll_y,
                                                true,
                                            );
                                            s.scan_local_credentials(cx);
                                            cx.notify();
                                        });
                                        pop_settings.update(cx, |p, cx| p.dismiss(window, cx));
                                    })
                                    .child(
                                        div()
                                            .text_size(palette.fs(11.0))
                                            .font_weight(gpui_kit::FontWeight::MEDIUM)
                                            .text_color(palette.text_primary)
                                            .child(tr(locale, "Provider settings", "供应商设置")),
                                    )
                                    .child(
                                        Icon::new(LucideIcon::ArrowRight)
                                            .size(palette.icon(11.0))
                                            .text_color(palette.text_muted),
                                    )
                                    .test_support(),
                            ),
                    ),
                    &palette,
                ),
                "anim-pop-model",
                Placement::Top,
            )
        })
}
