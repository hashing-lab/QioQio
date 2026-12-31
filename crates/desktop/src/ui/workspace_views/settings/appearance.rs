use super::super::*;

#[allow(clippy::too_many_arguments)]
pub(super) fn render_settings_appearance_tab(
    app_state: &Entity<AppState>,
    font_stepper_focus: Option<&FocusHandle>,
    code_font_stepper_focus: Option<&FocusHandle>,
    ui_font_search: Option<&Entity<InputState>>,
    resolved_ui: Option<&ResolvedUiTypography>,
    web_custom_browser_path: Option<&Entity<InputState>>,
    web_clear_flag: Option<&std::rc::Rc<std::cell::Cell<bool>>>,
    palette: &DesktopPalette,
    system_is_dark: bool,
    cx: &App,
) -> AnyElement {
    let store = &app_state.read(cx).store;
    let locale = store.active_locale();
    let cfg = store.config.clone();
    let mono_fonts = available_mono_fonts(cx);
    let st_light = app_state.clone();
    let st_night = app_state.clone();
    let st_qio = app_state.clone();
    let st_density = app_state.clone();
    let st_cp = app_state.clone();

    let theme_family = cfg.theme_mode.family();
    let next_qio_pref = match cfg.theme_mode {
        ThemePreference::QioQioCream
        | ThemePreference::QioQioMidnight
        | ThemePreference::System => cfg.theme_mode,
        ThemePreference::Light => ThemePreference::QioQioCream,
        ThemePreference::Dark => ThemePreference::QioQioMidnight,
    };
    v_flex()
        .gap_4()
        .child(flat_section_heading(
            tr(locale, "General", "通用"),
            None,
            palette,
        ))
        // 3-Family Theme Grid: Light / Night / QioQio Signature
        .child(
            v_flex()
                .gap_3()
                .child(
                    div()
                        .text_size(palette.fonts.sm)
                        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                        .text_color(palette.text_primary)
                        .child(t(locale, UiText::SettingsThemeSectionTitle)),
                )
                .child(
                    h_flex()
                        .w_full()
                        .min_w_0()
                        .items_stretch()
                        .gap_3()
                        .child(theme_option(
                            "light",
                            t(locale, UiText::SettingsThemeClassicLight),
                            rgb(0xFFFFFF).into(),
                            rgb(0xF5F5F5).into(),
                            rgb(0x202124).into(),
                            rgb(0xDADCE0).into(),
                            theme_family == ThemeFamily::Light,
                            palette,
                            move |cx| {
                                st_light.update(cx, |s, cx| {
                                    s.store.set_theme_mode(ThemePreference::Light);
                                    cx.notify();
                                });
                                apply_desktop_theme_resolved(
                                    ThemePreference::Light.resolve(system_is_dark),
                                    cx,
                                );
                            },
                        ))
                        .child(theme_option(
                            "night",
                            t(locale, UiText::SettingsThemeClassicNight),
                            rgb(0x08090A).into(),
                            rgb(0x101112).into(),
                            rgb(0xE4E5E8).into(),
                            rgb(0x353638).into(),
                            theme_family == ThemeFamily::Night,
                            palette,
                            move |cx| {
                                st_night.update(cx, |s, cx| {
                                    s.store.set_theme_mode(ThemePreference::Dark);
                                    cx.notify();
                                });
                                apply_desktop_theme_resolved(
                                    ThemePreference::Dark.resolve(system_is_dark),
                                    cx,
                                );
                            },
                        ))
                        .child({
                            let preview_midnight = matches!(
                                cfg.theme_mode.resolve(system_is_dark),
                                crate::domain::ResolvedTheme::QioQioMidnight
                            );
                            let (q_canvas, q_side, q_accent, q_border) = if preview_midnight {
                                (
                                    rgb(0x15181D).into(),
                                    rgb(0x191C21).into(),
                                    rgb(0x78B4E5).into(),
                                    rgb(0x3D424B).into(),
                                )
                            } else {
                                (
                                    rgb(0xFAF7F2).into(),
                                    rgb(0xF1ECE5).into(),
                                    rgb(0x326DA0).into(),
                                    rgb(0xDCD3C9).into(),
                                )
                            };
                            theme_option(
                                "qioqio",
                                t(locale, UiText::SettingsThemeQioQio),
                                q_canvas,
                                q_side,
                                q_accent,
                                q_border,
                                theme_family == ThemeFamily::QioQio,
                                palette,
                                move |cx| {
                                    st_qio.update(cx, |s, cx| {
                                        s.store.set_theme_mode(next_qio_pref);
                                        cx.notify();
                                    });
                                    apply_desktop_theme_resolved(
                                        next_qio_pref.resolve(system_is_dark),
                                        cx,
                                    );
                                },
                            )
                        }),
                ),
        )
        // Conditional QioQio Brand Appearance Variant (Cream / Midnight / Follow System)
        .when(theme_family == ThemeFamily::QioQio, |col| {
            col.child(
                h_flex()
                    .w_full()
                    .py_3p5()
                    .gap_4()
                    .justify_between()
                    .items_center()
                    .border_b_1()
                    .border_color(palette.border_subtle)
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap_0p5()
                            .child(
                                div()
                                    .text_size(palette.fs(13.5))
                                    .font_weight(gpui_kit::FontWeight::MEDIUM)
                                    .text_color(palette.text_primary)
                                    .child(t(locale, UiText::SettingsBrandVariantLabel)),
                            )
                            .child(
                                div()
                                    .text_size(palette.fs(12.0))
                                    .text_color(palette.text_muted)
                                    .child(tr(
                                        locale,
                                        "Choose Cream, Midnight, or Follow System.",
                                        "奶油白 (Cream)、暖石墨 (Midnight)，或跟随系统。",
                                    )),
                            ),
                    )
                    .child({
                        let selected_idx = match cfg.theme_mode {
                            ThemePreference::QioQioCream => 0,
                            ThemePreference::QioQioMidnight => 1,
                            _ => 2,
                        };
                        let st_seg = app_state.clone();
                        segmented_control(
                            "set-theme-variant-seg",
                            vec![
                                SegmentedOption {
                                    id: ElementId::Name("set-theme-variant-cream".into()),
                                    label: "Cream".into(),
                                    icon: None,
                                },
                                SegmentedOption {
                                    id: ElementId::Name("set-theme-variant-midnight".into()),
                                    label: "Midnight".into(),
                                    icon: None,
                                },
                                SegmentedOption {
                                    id: ElementId::Name("set-theme-variant-system".into()),
                                    label: t(locale, UiText::SettingsThemeSystem).into(),
                                    icon: None,
                                },
                            ],
                            selected_idx,
                            ControlSize::Default,
                            palette,
                            move |idx, _, cx| {
                                let next_pref = match idx {
                                    0 => ThemePreference::QioQioCream,
                                    1 => ThemePreference::QioQioMidnight,
                                    _ => ThemePreference::System,
                                };
                                st_seg.update(cx, |s, cx| {
                                    s.store.set_theme_mode(next_pref);
                                    cx.notify();
                                });
                                apply_desktop_theme_resolved(
                                    next_pref.resolve(system_is_dark),
                                    cx,
                                );
                            },
                        )
                    }),
            )
        })
        .child(
            settings_group_card(palette)
                    // Language switcher row (System / English / 简体中文 — extensible Select dropdown)
                    .child({
                        let current_lang = cfg.language;
                        let sys_resolved = LanguagePreference::System.resolve();
                        let lang_label = move |pref: LanguagePreference| -> String {
                            match pref {
                                LanguagePreference::System => format!(
                                    "{} ({})",
                                    t(locale, UiText::SettingsLanguageSystem),
                                    sys_resolved.native_name()
                                ),
                                LanguagePreference::EnUs => "English".to_owned(),
                                LanguagePreference::ZhCn => "简体中文".to_owned(),
                            }
                        };
                        let current_lang_label = lang_label(current_lang);
                        let st_lang_pop = app_state.clone();
                        let pal_lang = *palette;

                        h_flex()
                            .id("set-language-row")
                            .w_full()
                            .min_w_0()
                            .py_3p5()
                            .gap_4()
                            .justify_between()
                            .items_center()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_size(palette.fs(13.5))
                                    .font_weight(gpui_kit::FontWeight::MEDIUM)
                                    .text_color(palette.text_primary)
                                    .child(t(locale, UiText::SettingsLanguageLabel)),
                            )
                            .child(
                                FloatingPopover::new("set-lang-popover")
                                    .placement(Placement::Bottom)
                                    .align(Align::End)
                                    .offset(px(6.0))
                                    .trigger(select_trigger(
                                        "set-lang-btn",
                                        Some(
                                            Icon::new(LucideIcon::Globe)
                                                .size(palette.controls.icon_sm)
                                                .text_color(palette.text_secondary)
                                                .into_any_element(),
                                        ),
                                        current_lang_label,
                                        px(228.0),
                                        palette,
                                    ))
                                    .content(move |_, _, cx| {
                                        let pop = cx.entity();
                                        crate::ui::motion::animate_popover(
                                            crate::ui::controls::style_floating_bubble(
                                                v_flex()
                                                    .w(px(228.0))
                                                    .p(px(crate::ui::controls::FLOATING_BUBBLE_PADDING))
                                                    .gap(px(2.0))
                                                    .children(LanguagePreference::ALL.iter().copied().map(|pref| {
                                                        let pop_row = pop.clone();
                                                        let st_l = st_lang_pop.clone();
                                                        let active = current_lang == pref;
                                                        select_menu_row(
                                                            ElementId::Name(
                                                                format!("set-lang-{}", pref.id_slug()).into(),
                                                            ),
                                                            None,
                                                            lang_label(pref),
                                                            None,
                                                            active,
                                                            None,
                                                            &pal_lang,
                                                            move |window, cx| {
                                                                st_l.update(cx, |s, cx| {
                                                                    s.store.set_language(pref);
                                                                    cx.notify();
                                                                });
                                                                pop_row.update(cx, |p, cx| p.dismiss(window, cx));
                                                            },
                                                        )
                                                    })),
                                                &pal_lang,
                                            ),
                                            "anim-set-lang-popover",
                                        )
                                    }),
                            )
                            .test_support()
                    }),
            )
            .child(
                v_flex()
                    .pt_2()
                    .gap_2()
                    .child(
                        div()
                            .text_size(palette.fonts.sm)
                            .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                            .text_color(palette.text_primary)
                            .child(tr(locale, "Browser", "浏览器")),
                    )
                    .child(super::web_viewer::render_web_viewer_settings_section(
                        app_state,
                        web_custom_browser_path,
                        web_clear_flag,
                        palette,
                        cx,
                    )),
            )
            .child(
                v_flex()
                    .pt_2()
                    .gap_2()
                    .child(
                        div()
                            .text_size(palette.fonts.sm)
                            .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                            .text_color(palette.text_primary)
                            .child(tr(locale, "Voice", "语音")),
                    )
                    .child(super::speech::render_speech_settings_section(
                        app_state,
                        palette,
                        cx,
                    )),
            )
            .child(super::render_ui_typography_section(
                app_state,
                font_stepper_focus,
                ui_font_search,
                resolved_ui,
                palette,
                cx,
            ))
            .child(
                div()
                    .pt_2()
                    .text_size(palette.fonts.sm)
                    .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                    .text_color(palette.text_primary)
                    .child(tr(locale, "Code", "代码")),
            )
            .child({
                let code_pref = cfg.code_theme;
                let resolved_code = code_pref.resolve(palette.theme);
                let active_theme_pal = resolved_code.palette();
                let theme_btn_label = if code_pref == CodeThemePreference::Auto {
                    format!(
                        "{} · {}",
                        t(locale, UiText::SettingsCodeThemeAuto),
                        resolved_code.display_name()
                    )
                } else {
                    resolved_code.display_name().to_owned()
                };
                let current_mono = cfg.code_font_family.clone();
                let resolved_mono = resolve_mono_font_family(
                    current_mono.as_deref(),
                    cx,
                );
                let font_btn_label = if current_mono.is_none() {
                    format!(
                        "{} · {}",
                        tr(locale, "Auto", "自动"),
                        resolved_mono
                    )
                } else {
                    resolved_mono.to_owned()
                };
                let current_code_size = cfg.clamped_code_font_size();
                let st_ct = app_state.clone();
                let st_cf = app_state.clone();
                let pal_ct = *palette;
                let pal_cf = *palette;
                let fonts_for_pop = mono_fonts.clone();
                let preview_lang = store.settings_code_preview_lang;

                settings_group_card(palette)
                    .child(
                        h_flex()
                            .w_full()
                            .min_w_0()
                            .py_3p5()
                            .gap_4()
                            .justify_between()
                            .items_center()
                            .border_b_1()
                            .border_color(palette.border_subtle)
                            .child(
                                v_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .gap_0p5()
                                    .child(
                                        div()
                                            .text_size(palette.fs(13.5))
                                            .font_weight(gpui_kit::FontWeight::MEDIUM)
                                            .text_color(palette.text_primary)
                                            .child(t(locale, UiText::SettingsCodeThemeLabel)),
                                    )
                                    .child(
                                        div()
                                            .text_size(palette.fs(12.0))
                                            .text_color(palette.text_muted)
                                            .child(if code_pref == CodeThemePreference::Auto {
                                                tr(
                                                    locale,
                                                    "Switches automatically with the active app appearance.",
                                                    "随应用外观自动切换，预览同步生效。",
                                                )
                                            } else {
                                                tr(
                                                    locale,
                                                    "Uses this code palette regardless of app appearance.",
                                                    "固定使用所选代码配色，不随应用外观切换。",
                                                )
                                            }),
                                    ),
                            )
                            .child(
                                FloatingPopover::new("set-code-theme-popover")
                                    .placement(Placement::Bottom)
                                    .align(Align::End)
                                    .offset(px(6.0))
                                    .trigger(select_trigger(
                                        "set-code-theme-btn",
                                        Some(code_theme_mini_swatch(
                                            active_theme_pal,
                                            palette.border,
                                        )),
                                        theme_btn_label,
                                        px(228.0),
                                        palette,
                                    ))
                                    .content(move |_, _, cx| {
                                        let pop = cx.entity();
                                        crate::ui::motion::animate_popover(
                                            crate::ui::controls::style_floating_bubble(
                                                v_flex()
                                                    .id("set-code-theme-scroll")
                                                    .w(px(276.0))
                                                    .max_h(px(340.0))
                                                    .overflow_y_scrollbar()
                                                    .p(px(crate::ui::controls::FLOATING_BUBBLE_PADDING))
                                                    .gap(px(2.0))
                                                    .children(CodeThemePreference::ALL.iter().copied().enumerate().flat_map(
                                                        |(idx, pref)| {
                                                            let pop_row = pop.clone();
                                                            let st_row = st_ct.clone();
                                                            let selected = code_pref == pref;
                                                            let resolved = pref.resolve(pal_ct.theme);
                                                            let swatch_pal = resolved.palette();
                                                            let title = if pref == CodeThemePreference::Auto {
                                                                format!(
                                                                    "{} ({})",
                                                                    t(locale, UiText::SettingsCodeThemeAuto),
                                                                    resolved.display_name()
                                                                )
                                                            } else {
                                                                pref.label_en().to_owned()
                                                            };
                                                            let row_el = select_menu_row(
                                                                ElementId::Name(
                                                                    format!("set-code-theme-{}", pref.id_slug()).into(),
                                                                ),
                                                                Some(code_theme_mini_swatch(
                                                                    swatch_pal,
                                                                    pal_ct.border,
                                                                )),
                                                                title,
                                                                None,
                                                                selected,
                                                                None,
                                                                &pal_ct,
                                                                move |window, cx| {
                                                                    st_row.update(cx, |s, cx| {
                                                                        s.store.set_code_theme(pref);
                                                                        cx.notify();
                                                                    });
                                                                    pop_row.update(cx, |p, cx| p.dismiss(window, cx));
                                                                },
                                                            );
                                                            let mut items: Vec<AnyElement> =
                                                                vec![row_el.into_any_element()];
                                                            if idx == 0 {
                                                                items.push(
                                                                    crate::ui::controls::bubble_divider(
                                                                        &pal_ct,
                                                                    ),
                                                                );
                                                            }
                                                            items
                                                        },
                                                    )),
                                                &pal_ct,
                                            ),
                                            "anim-set-code-theme-popover",
                                        )
                                    }),
                            ),
                    )
                    .child(
                        h_flex()
                            .w_full()
                            .min_w_0()
                            .py_3p5()
                            .gap_4()
                            .justify_between()
                            .items_center()
                            .border_b_1()
                            .border_color(palette.border_subtle)
                            .child(
                                v_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .gap_0p5()
                                    .child(
                                        div()
                                            .text_size(palette.fs(13.5))
                                            .font_weight(gpui_kit::FontWeight::MEDIUM)
                                            .text_color(palette.text_primary)
                                            .child(t(locale, UiText::SettingsCodeFontLabel)),
                                    )
                                    .child(
                                        div()
                                            .text_size(palette.fs(12.0))
                                            .text_color(palette.text_muted)
                                            .child(tr(
                                                locale,
                                                "Applied to code blocks, diffs, file preview, inline code, and terminal.",
                                                "作用于代码块、代码差异、文件预览、行内代码与内置终端。",
                                            )),
                                    ),
                            )
                            .child(
                                FloatingPopover::new("set-code-font-popover")
                                    .placement(Placement::Bottom)
                                    .align(Align::End)
                                    .offset(px(6.0))
                                    .trigger(select_trigger(
                                        "set-code-font-btn",
                                        None,
                                        font_btn_label,
                                        px(228.0),
                                        palette,
                                    ))
                                    .content(move |_, _, cx| {
                                        let pop = cx.entity();
                                        let is_auto = current_mono.is_none();
                                        let pop_auto = pop.clone();
                                        let st_auto = st_cf.clone();
                                        crate::ui::motion::animate_popover(
                                            crate::ui::controls::style_floating_bubble(
                                                v_flex()
                                                    .id("set-code-font-scroll")
                                                    .w(px(236.0))
                                                    .max_h(px(320.0))
                                                    .overflow_y_scrollbar()
                                                    .p(px(crate::ui::controls::FLOATING_BUBBLE_PADDING))
                                                    .gap(px(2.0))
                                                    .child(select_menu_row(
                                                        "set-code-font-auto",
                                                        None,
                                                        tr(
                                                            locale,
                                                            "Auto (System Mono)",
                                                            "自动（系统等宽字体）",
                                                        ),
                                                        None,
                                                        is_auto,
                                                        None,
                                                        &pal_cf,
                                                        move |window, cx| {
                                                            st_auto.update(cx, |s, cx| {
                                                                s.store.set_code_font_family(None);
                                                                cx.notify();
                                                            });
                                                            pop_auto.update(cx, |p, cx| p.dismiss(window, cx));
                                                        },
                                                    ))
                                                    .children(fonts_for_pop.iter().enumerate().map(|(i, &font_name)| {
                                                        let pop_f = pop.clone();
                                                        let st_f = st_cf.clone();
                                                        let selected = current_mono.as_deref() == Some(font_name);
                                                        select_menu_row(
                                                            ElementId::Name(format!("set-code-font-{i}").into()),
                                                            None,
                                                            font_name,
                                                            None,
                                                            selected,
                                                            Some(font_name),
                                                            &pal_cf,
                                                            move |window, cx| {
                                                                st_f.update(cx, |s, cx| {
                                                                    s.store.set_code_font_family(Some(font_name.to_owned()));
                                                                    cx.notify();
                                                                });
                                                                pop_f.update(cx, |p, cx| p.dismiss(window, cx));
                                                            },
                                                        )
                                                    })),
                                                &pal_cf,
                                            ),
                                            "anim-set-code-font-popover",
                                        )
                                    }),
                            ),
                    )
                    .child({
                        let st_cdec = app_state.clone();
                        let st_cinc = app_state.clone();
                        let st_crst = app_state.clone();
                        let can_dec = current_code_size > CODE_FONT_SIZE_MIN + 0.01;
                        let can_inc = current_code_size < CODE_FONT_SIZE_MAX - 0.01;
                        let can_reset = (current_code_size - CODE_FONT_SIZE_DEFAULT).abs() > 0.05;
                        let code_size_label = if (current_code_size - current_code_size.round()).abs() < 0.05 {
                            format!("{current_code_size:.0} px")
                        } else {
                            format!("{current_code_size:.1} px")
                        };
                        h_flex()
                            .w_full()
                            .min_w_0()
                            .py_3p5()
                            .gap_4()
                            .justify_between()
                            .items_center()
                            .border_b_1()
                            .border_color(palette.border_subtle)
                            .child(
                                v_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .gap_0p5()
                                    .child(
                                        div()
                                            .text_size(palette.fs(13.5))
                                            .font_weight(gpui_kit::FontWeight::MEDIUM)
                                            .text_color(palette.text_primary)
                                            .child(t(locale, UiText::SettingsCodeFontSizeLabel)),
                                    )
                                    .child(
                                        div()
                                            .text_size(palette.fs(12.0))
                                            .text_color(palette.text_muted)
                                            .child(tr(
                                                locale,
                                                "Adjust monospace size for code blocks and diffs.",
                                                "调整代码块与差异视图的等宽字号。",
                                            )),
                                    ),
                            )
                            .child(numeric_stepper_with_reset(
                                "set-code-size",
                                code_size_label,
                                can_dec,
                                can_inc,
                                can_reset,
                                crate::ui::controls::format_font_reset_tooltip(
                                    locale,
                                    CODE_FONT_SIZE_DEFAULT,
                                ),
                                code_font_stepper_focus,
                                palette,
                                move |_, cx| {
                                    st_cdec.update(cx, |s, cx| {
                                        let next = (s.store.config.clamped_code_font_size() - 1.0)
                                            .round()
                                            .clamp(CODE_FONT_SIZE_MIN, CODE_FONT_SIZE_MAX);
                                        s.store.set_code_font_size(next);
                                        cx.notify();
                                    });
                                },
                                move |_, cx| {
                                    st_cinc.update(cx, |s, cx| {
                                        let next = (s.store.config.clamped_code_font_size() + 1.0)
                                            .round()
                                            .clamp(CODE_FONT_SIZE_MIN, CODE_FONT_SIZE_MAX);
                                        s.store.set_code_font_size(next);
                                        cx.notify();
                                    });
                                },
                                move |_, cx| {
                                    st_crst.update(cx, |s, cx| {
                                        s.store.set_code_font_size(CODE_FONT_SIZE_DEFAULT);
                                        cx.notify();
                                    });
                                },
                            ))
                    })
                    .child(
                        v_flex()
                            .pt_3p5()
                            .pb_1()
                            .gap_2()
                            .child(
                                h_flex()
                                    .items_center()
                                    .justify_between()
                                    .child(
                                        div()
                                            .text_size(palette.fs(13.0))
                                            .font_weight(gpui_kit::FontWeight::MEDIUM)
                                            .text_color(palette.text_primary)
                                            .child(t(locale, UiText::SettingsCodePreviewLabel)),
                                    )
                                    .child(
                                        h_flex()
                                            .items_center()
                                            .gap_2()
                                            .child(
                                                h_flex()
                                                    .p(px(2.0))
                                                    .gap(px(2.0))
                                                    .rounded_md()
                                                    .bg(palette.bg_surface)
                                                    .border_1()
                                                    .border_color(palette.border_subtle)
                                                    .children(
                                                        [
                                                            ("rust", "Rust"),
                                                            ("json", "JSON"),
                                                            ("toml", "TOML"),
                                                        ]
                                                        .into_iter()
                                                        .map(|(lang_id, label)| {
                                                            let active = preview_lang == lang_id;
                                                            let st_lang = app_state.clone();
                                                            div()
                                                                .id(ElementId::Name(
                                                                    format!(
                                                                        "settings-code-preview-lang-{lang_id}"
                                                                    )
                                                                    .into(),
                                                                ))
                                                                .cursor_pointer()
                                                                .px_2()
                                                                .py(px(1.5))
                                                                .rounded_sm()
                                                                .bg(if active {
                                                                    palette.accent_soft
                                                                } else {
                                                                    gpui_kit::transparent_black()
                                                                })
                                                                .text_size(palette.fonts.micro)
                                                                .font_weight(if active {
                                                                    gpui_kit::FontWeight::SEMIBOLD
                                                                } else {
                                                                    gpui_kit::FontWeight::NORMAL
                                                                })
                                                                .text_color(if active {
                                                                    palette.accent
                                                                } else {
                                                                    palette.text_muted
                                                                })
                                                                .on_click(move |_, _, cx| {
                                                                    st_lang.update(cx, |s, cx| {
                                                                        s.store
                                                                            .settings_code_preview_lang =
                                                                            lang_id;
                                                                        cx.notify();
                                                                    });
                                                                })
                                                                .child(label)
                                                                .test_support()
                                                        }),
                                                    ),
                                            )
                                            .child(
                                                div()
                                                    .text_size(palette.fonts.micro)
                                                    .text_color(palette.text_muted)
                                                    .child(palette.code_theme.id.display_name()),
                                            ),
                                    ),
                            )
                            .child({
                                let snippet = match preview_lang {
                                    "json" => SETTINGS_JSON_PREVIEW_SNIPPET,
                                    "toml" => SETTINGS_TOML_PREVIEW_SNIPPET,
                                    _ => SETTINGS_CODE_PREVIEW_SNIPPET,
                                };
                                crate::ui::code_view::render_treesitter_code_preview(
                                    &format!("settings-code-preview-{preview_lang}"),
                                    preview_lang,
                                    snippet,
                                    palette,
                                )
                            }),
                    )
            })
            .child(
                div()
                    .pt_2()
                    .text_size(palette.fonts.sm)
                    .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                    .text_color(palette.text_primary)
                    .child(tr(locale, "Behavior", "行为")),
            )
            .child(
                settings_group_card(palette)
                    .child(setting_toggle_row(
                        t(locale, UiText::SettingsCompactRowsLabel),
                        t(locale, UiText::SettingsCompactRowsDesc),
                        "set-view-compact",
                        cfg.density == UiDensity::Compact,
                        palette,
                        move |_, cx| {
                            st_density.update(cx, |s, cx| {
                                s.store.toggle_density();
                                cx.notify();
                            });
                        },
                    ))
                    .child(setting_toggle_row(
                        t(locale, UiText::SettingsAutoCheckpointLabel),
                        t(locale, UiText::SettingsAutoCheckpointDesc),
                        "set-view-autocheckpoint",
                        cfg.auto_checkpoint,
                        palette,
                        move |v, cx| {
                            st_cp.update(cx, |s, cx| {
                                s.store.set_auto_checkpoint(v);
                                cx.notify();
                            });
                        },
                    ))
                    .child(setting_toggle_row(
                        tr(locale, "Next-step prompt suggestions", "自动下一步提示"),
                        tr(
                            locale,
                            "Predict an actionable follow-up prompt in the empty input box after each turn (press Tab to accept).",
                            "每轮回复结束后在空输入框中预测下一条可执行指令（按 Tab 键接受）。",
                        ),
                        "set-view-auto-next-step",
                        cfg.auto_next_step_suggestion,
                        palette,
                        {
                            let st_sugg = app_state.clone();
                            move |v, cx| {
                                st_sugg.update(cx, |s, cx| {
                                    s.store.set_auto_next_step_suggestion(v);
                                    cx.notify();
                                });
                            }
                        },
                    ))
                    .child(setting_toggle_row(
                        tr(
                            locale,
                            "Hide window to background on close",
                            "关闭窗口时隐藏到后台",
                        ),
                        tr(
                            locale,
                            "When off, closing the window quits Desktop; the background qioqiod service keeps running.",
                            "关闭此选项时退出桌面端，后台 qioqiod 服务不受影响。",
                        ),
                        "set-view-close-behavior",
                        cfg.close_behavior == WindowCloseBehavior::HideToBackground,
                        palette,
                        {
                            let st_close = app_state.clone();
                            move |v, cx| {
                                st_close.update(cx, |s, cx| {
                                    s.store.set_close_behavior(if v {
                                        WindowCloseBehavior::HideToBackground
                                    } else {
                                        WindowCloseBehavior::Quit
                                    });
                                    cx.notify();
                                });
                            }
                        },
                    ))
                    .child(setting_toggle_row(
                        t(locale, UiText::SettingsAutoStartLabel),
                        t(locale, UiText::SettingsAutoStartDesc),
                        "set-view-auto-daemon",
                        cfg.auto_start_daemon,
                        palette,
                        {
                            let st_auto = app_state.clone();
                            move |v, cx| {
                                st_auto.update(cx, |s, cx| {
                                    s.store.set_auto_start_daemon(v);
                                    cx.notify();
                                });
                            }
                        },
                    ))
                    .child(setting_toggle_row(
                        tr(
                            locale,
                            "Auto-resume interrupted tasks on restart",
                            "重启后自动续跑中断任务",
                        ),
                        tr(
                            locale,
                            "Automatically continue threads that were actively executing when Desktop closed or restarted.",
                            "桌面端重启后，自动从断点继续执行上次尚未结束的任务。",
                        ),
                        "set-view-auto-resume",
                        cfg.auto_resume_interrupted_tasks,
                        palette,
                        {
                            let st_resume = app_state.clone();
                            move |v, cx| {
                                st_resume.update(cx, |s, cx| {
                                    s.store.set_auto_resume_interrupted_tasks(v);
                                    cx.notify();
                                });
                            }
                        },
                    )),
            )
            .into_any_element()

}
