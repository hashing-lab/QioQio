//! Compact composer microphone button that expands in-place into a sleek
//! translucent-blue waveform pill (`[ |·|···  ■ ]`) while recording, leaving
//! the rest of the composer footer completely intact.

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::{Align, Placement, TestSupportExt as _};
use gpui_kit::component::button::{Button, ButtonRounded, ButtonVariants as _};
use gpui_kit::component::input::TextareaState;
use gpui_kit::component::progress::ProgressCircle;
use gpui_kit::component::speech::{SpeechState, SpeechStatus};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{Disableable as _, Icon, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, ElementId, Entity, Focusable as _, Hsla, InteractiveElement as _, IntoElement,
    MouseButton, ParentElement as _, StatefulInteractiveElement as _, Styled as _, Window, div, px,
};

use crate::domain::{
    LocalSttModelId, SpeechBackendKind, SpeechDownloadPhase, SpeechDownloadProgress,
};
use crate::i18n::{Locale, tr};
use crate::infra::speech::{EffectiveSpeechEngine, is_model_installed};
use crate::state::{AppState, SettingsTab};
use crate::theme::DesktopPalette;
use crate::ui::controls::{
    ControlSize, ControlTone, FLOATING_BUBBLE_PADDING, action_button, bubble_divider,
    control_button, icon_button, inline_label, style_floating_bubble,
};
use crate::ui::motion;
use crate::ui::popover::FloatingPopover;

/// Number of compact vertical dot/bar capsules inside the recording pill.
const PILL_BAR_COUNT: usize = 10;

/// Idle microphone, including download progress, setup and quick model switching.
#[allow(clippy::too_many_arguments)]
pub(super) fn build_speech_popover(
    app_state: &Entity<AppState>,
    composer_input: &Entity<TextareaState>,
    speech_state: &Entity<SpeechState>,
    storage_blocked: bool,
    timeline_scroll_y: f32,
    palette: &DesktopPalette,
    cx: &App,
) -> FloatingPopover {
    let store = &app_state.read(cx).store;
    let locale = store.active_locale();
    let popover_open = store.speech_popover_open;
    let download = store.speech_download.clone();
    let is_downloading = store.is_speech_download_active();
    let engine = store.speech_recognizer.resolve_engine(cx);

    let tooltip_text = if let Some(ref dl) = download
        && is_downloading
    {
        match dl.phase {
            SpeechDownloadPhase::Extracting => tr(
                locale,
                "Extracting local speech model…",
                "正在解压本地语音模型…",
            )
            .to_owned(),
            _ => match locale {
                Locale::EnUs => format!(
                    "Downloading {} ({})",
                    dl.model.short_badge(),
                    dl.formatted_size()
                ),
                Locale::ZhCn => format!(
                    "正在下载 {}（{}）",
                    dl.model.short_badge(),
                    dl.formatted_size()
                ),
            },
        }
    } else {
        match engine {
            EffectiveSpeechEngine::Local(model) => match locale {
                Locale::EnUs => format!(
                    "Voice input · {} (right-click to switch model)",
                    model.short_badge()
                ),
                Locale::ZhCn => format!("语音输入 · {}（右键切换模型）", model.short_badge()),
            },
            EffectiveSpeechEngine::System => tr(
                locale,
                "Voice input · System speech (right-click for local models)",
                "语音输入 · 系统听写（右键切换本地模型）",
            )
            .to_owned(),
            EffectiveSpeechEngine::NeedsLocalModel(model) => match locale {
                Locale::EnUs => format!(
                    "Voice input · Click to download {} ({})",
                    model.short_badge(),
                    model.approx_size_label()
                ),
                Locale::ZhCn => format!(
                    "语音输入 · 点击下载 {}（{}）",
                    model.short_badge(),
                    model.approx_size_label()
                ),
            },
            EffectiveSpeechEngine::SystemUnavailable => tr(
                locale,
                "Voice input · Click to configure local offline model",
                "语音输入 · 点击配置本地离线语音模型",
            )
            .to_owned(),
        }
    };

    let side = palette.controls.default_h;
    let st_right = app_state.clone();
    let trigger = if let Some(ref dl) = download
        && is_downloading
    {
        let pct = dl.fraction().unwrap_or(0.15) * 100.0;
        control_button(
            "cmp-speech-btn",
            ControlTone::Ghost,
            ControlSize::Default,
            palette,
        )
        .rounded(ButtonRounded::Size(side))
        .size(side)
        .p_0()
        .tooltip(tooltip_text.clone())
        .accessibility_label(tooltip_text)
        .child(
            div()
                .relative()
                .flex()
                .items_center()
                .justify_center()
                .size_full()
                .child(
                    ProgressCircle::new("cmp-speech-dl-ring")
                        .value(pct.clamp(8.0, 100.0))
                        .size(palette.icon(20.0))
                        .color(palette.accent),
                )
                .child(
                    div()
                        .absolute()
                        .inset_0()
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(
                            Icon::new(LucideIcon::Mic)
                                .size(palette.icon(10.5))
                                .text_color(palette.accent),
                        ),
                ),
        )
    } else {
        icon_button("cmp-speech-btn", LucideIcon::Mic, ControlSize::Default, palette)
            .rounded(ButtonRounded::Size(side))
            .disabled(storage_blocked)
            .tooltip(tooltip_text.clone())
            .accessibility_label(tooltip_text)
            .on_mouse_down(MouseButton::Right, move |_, _, cx| {
                cx.stop_propagation();
                st_right.update(cx, |s, cx| {
                    s.store.speech_popover_open = !s.store.speech_popover_open;
                    cx.notify();
                });
            })
    };

    let app_toggle = app_state.clone();
    let speech_toggle = speech_state.clone();
    let composer_on_close = composer_input.clone();
    let app_content = app_state.clone();
    let speech_content = speech_state.clone();
    let pal = *palette;

    FloatingPopover::new("cmp-speech-popover")
        .placement(Placement::Top)
        .align(Align::End)
        .offset(px(6.0))
        .open(popover_open)
        .on_open_change(move |open, window, cx| {
            if !*open {
                app_toggle.update(cx, |s, cx| {
                    s.store.speech_popover_open = false;
                    cx.notify();
                });
                composer_on_close.update(cx, |ta, cx| {
                    ta.focus_handle(cx).focus(window, cx);
                });
                return;
            }
            if speech_toggle.read(cx).status().is_active() {
                return;
            }
            let (ready, downloading) = {
                let store = &app_toggle.read(cx).store;
                (
                    store.speech_recognizer.resolve_engine(cx).is_ready(),
                    store.is_speech_download_active(),
                )
            };
            if ready && !downloading {
                app_toggle.update(cx, |s, cx| {
                    s.store.speech_popover_open = false;
                    cx.notify();
                });
                speech_toggle.update(cx, SpeechState::start);
            } else {
                app_toggle.update(cx, |s, cx| {
                    s.store.speech_popover_open = true;
                    cx.notify();
                });
            }
        })
        .trigger(trigger)
        .content(move |_, window, cx| {
            let pop = cx.entity();
            motion::animate_popover_for(
                build_speech_setup_popover(
                    &app_content,
                    &speech_content,
                    pop,
                    timeline_scroll_y,
                    true,
                    &pal,
                    window,
                    cx,
                ),
                "anim-pop-speech",
                Placement::Top,
            )
        })
}

/// Direct model-picker popover surfaced in the narrow-width `More` overflow menu so users can
/// switch local/system speech models without needing to right-click a hidden microphone button.
#[allow(clippy::too_many_arguments)]
pub(super) fn build_speech_model_picker_popover(
    app_state: &Entity<AppState>,
    composer_input: &Entity<TextareaState>,
    speech_state: &Entity<SpeechState>,
    timeline_scroll_y: f32,
    palette: &DesktopPalette,
) -> FloatingPopover {
    let app_toggle = app_state.clone();
    let composer_on_close = composer_input.clone();
    let app_content = app_state.clone();
    let speech_content = speech_state.clone();
    let pal = *palette;

    FloatingPopover::new("cmp-speech-model-popover")
        .placement(Placement::Top)
        .align(Align::End)
        .offset(px(6.0))
        .on_open_change(move |open, window, cx| {
            app_toggle.update(cx, |s, cx| {
                s.store.speech_popover_open = *open;
                cx.notify();
            });
            if !*open {
                composer_on_close.update(cx, |ta, cx| {
                    ta.focus_handle(cx).focus(window, cx);
                });
            }
        })
        .trigger(
            Button::new("cmp-speech-model-anchor")
                .ghost()
                .p_0()
                .w(px(1.0))
                .h(px(1.0)),
        )
        .content(move |_, window, cx| {
            let pop = cx.entity();
            motion::animate_popover_for(
                build_speech_setup_popover(
                    &app_content,
                    &speech_content,
                    pop,
                    timeline_scroll_y,
                    false,
                    &pal,
                    window,
                    cx,
                ),
                "anim-pop-speech-model",
                Placement::Top,
            )
        })
}

/// Theme-harmonized pill fill, hover fill, and crisp foreground ink derived strictly from
/// `DesktopPalette` semantic tokens across Light, Night, Cream, and Midnight.
fn speech_pill_colors(palette: &DesktopPalette) -> (Hsla, Hsla, Hsla) {
    let ink = palette.status_running;
    if palette.is_dark {
        (ink.opacity(0.16), ink.opacity(0.24), ink)
    } else {
        (ink.opacity(0.14), ink.opacity(0.22), ink)
    }
}

/// Compact rounded pill rendered in-place of the circular mic icon while recording
/// or transcribing: `[ | · | · · · | · · ·   ■ ]`.
pub(super) fn render_active_waveform_pill(
    app_state: &Entity<AppState>,
    speech_state: &Entity<SpeechState>,
    status: SpeechStatus,
    palette: &DesktopPalette,
    window: &mut Window,
    cx: &App,
) -> AnyElement {
    let store = &app_state.read(cx).store;
    let locale = store.active_locale();
    let engine = store.speech_recognizer.resolve_engine(cx);
    let started_at = store.speech_recording_started_at;
    let capturing = status.is_capturing();
    let stopping = status == SpeechStatus::Stopping;

    let reduce_motion = cx.reduce_motion();
    let elapsed_secs = started_at.map_or(0.0, |t| t.elapsed().as_secs_f32());
    if status.is_active() && !reduce_motion {
        window.request_animation_frame();
    }

    let levels: Vec<f32> = speech_state.read(cx).levels().collect();
    let bar_heights = compute_pill_bar_heights(&levels, elapsed_secs, capturing, reduce_motion);

    let (pill_bg, pill_bg_hover, pill_fg) = speech_pill_colors(palette);
    let side = palette.controls.default_h;
    let total_sec = elapsed_secs as u64;
    let timer_label = format!("{}:{:02}", total_sec / 60, total_sec % 60);
    let tip = if stopping {
        tr(locale, "Transcribing speech…", "正在识别语音…").to_owned()
    } else {
        match locale {
            Locale::EnUs => format!(
                "Listening ({timer_label} · {}) · click to stop, Esc to cancel",
                engine.short_badge()
            ),
            Locale::ZhCn => format!(
                "正在聆听（{timer_label} · {}）· 点击停止，Esc 取消",
                engine.short_badge()
            ),
        }
    };

    let speech_stop = speech_state.clone();
    let speech_cancel = speech_state.clone();

    let bars = h_flex()
        .id("cmp-speech-bars")
        .h(px(16.0))
        .items_center()
        .gap(px(4.0))
        .children(bar_heights.into_iter().enumerate().map(|(ix, height_px)| {
            let opacity = if stopping && !reduce_motion {
                0.35 + 0.55 * (0.5 + 0.5 * (elapsed_secs * 6.0 - ix as f32 * 0.45).sin())
            } else if stopping {
                0.55
            } else {
                1.0
            };
            div()
                .w(px(2.8))
                .h(px(height_px))
                .rounded_full()
                .bg(pill_fg.opacity(opacity))
        }));

    let stop_glyph = if stopping {
        ProgressCircle::new("cmp-speech-stopping-ring")
            .value(70.0)
            .size(px(12.0))
            .color(pill_fg)
            .into_any_element()
    } else {
        div()
            .id("cmp-speech-stop-glyph")
            .w(px(11.0))
            .h(px(11.0))
            .rounded(px(3.0))
            .bg(pill_fg)
            .into_any_element()
    };

    h_flex()
        .id("cmp-speech-pill")
        .test_support()
        .flex_shrink_0()
        .h(side)
        .pl(px(11.0))
        .pr(px(10.0))
        .gap(px(10.0))
        .rounded_full()
        .bg(pill_bg)
        .when(capturing, |el| {
            el.cursor_pointer()
                .hover(move |s| s.bg(pill_bg_hover))
                .on_click(move |_, _, cx| {
                    speech_stop.update(cx, SpeechState::stop);
                })
                .on_mouse_down(MouseButton::Right, move |_, _, cx| {
                    cx.stop_propagation();
                    speech_cancel.update(cx, SpeechState::cancel);
                })
        })
        .items_center()
        .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
        .child(bars)
        .child(stop_glyph)
        .into_any_element()
}

/// Computes the 10 compact vertical bar heights (`2.8px` dot in silence up to `14.5px` peak)
/// from the recent audio level history, newest samples entering smoothly from the left.
fn compute_pill_bar_heights(
    levels: &[f32],
    elapsed_secs: f32,
    capturing: bool,
    reduce_motion: bool,
) -> [f32; PILL_BAR_COUNT] {
    const MIN_DOT: f32 = 2.8;
    const MAX_BAR: f32 = 14.5;

    if !capturing {
        return [MIN_DOT; PILL_BAR_COUNT];
    }
    if reduce_motion {
        let static_shape: [f32; PILL_BAR_COUNT] =
            [0.65, 0.25, 0.45, 0.2, 0.35, 0.2, 0.5, 0.3, 0.15, 0.1];
        return std::array::from_fn(|i| MIN_DOT + (MAX_BAR - MIN_DOT) * static_shape[i]);
    }

    std::array::from_fn(|ix| {
        // Newest samples appear on the left and trail off toward the right (matching reference).
        let raw_level = levels
            .len()
            .checked_sub(1 + ix)
            .and_then(|pos| levels.get(pos))
            .copied()
            .unwrap_or(0.0);
        // Gentle boost so normal conversational voice clearly animates bars while silence rests as dots.
        let shaped = (raw_level * 1.45).clamp(0.0, 1.0).powf(0.75);
        // Subtle organic idle micro-breath only when silent so the pill still feels alive.
        let idle = if raw_level < 0.02 {
            let phase = elapsed_secs * 3.2 - ix as f32 * 0.45;
            let wave = (0.5 + 0.5 * phase.sin()).powf(2.0);
            0.08 * wave
        } else {
            0.0
        };
        let norm = shaped.max(idle).clamp(0.0, 1.0);
        MIN_DOT + (MAX_BAR - MIN_DOT) * norm
    })
}

#[allow(clippy::too_many_arguments)]
fn build_speech_setup_popover(
    app_state: &Entity<AppState>,
    speech_state: &Entity<SpeechState>,
    popover: Entity<gpui_kit::base::PopoverState>,
    timeline_scroll_y: f32,
    auto_start_on_select: bool,
    palette: &DesktopPalette,
    window: &Window,
    cx: &App,
) -> AnyElement {
    let store = &app_state.read(cx).store;
    let locale = store.active_locale();
    let cfg = store.config.speech.clone();
    let models_root = cfg.models_root_dir();
    let download = store.speech_download.clone();
    let is_downloading = store.is_speech_download_active();

    let st_settings = app_state.clone();
    let pop_settings = popover.clone();
    let scale_f = (palette.ui_scale / (16.0 / 14.0)).clamp(0.95, 1.35);
    let card_w =
        (336.0 * scale_f).min((f32::from(window.viewport_size().width) - 24.0).max(240.0));

    let mut body = style_floating_bubble(
        v_flex()
            .id("cmp-speech-setup-card")
            .test_support()
            .w(px(card_w))
            .p(px(FLOATING_BUBBLE_PADDING))
            .gap_1p5(),
        palette,
    )
    .child(
        h_flex()
            .w_full()
            .px_2()
            .py_1()
            .items_center()
            .justify_between()
            .gap_2()
            .child(
                h_flex()
                    .items_center()
                    .gap_1p5()
                    .child(
                        Icon::new(LucideIcon::Mic)
                            .size(palette.controls.icon_sm)
                            .text_color(palette.accent),
                    )
                    .child(
                        inline_label(
                            tr(locale, "Local voice input", "本地离线语音输入"),
                            palette.fonts.sm,
                            palette,
                        )
                        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                        .text_color(palette.text_primary),
                    ),
            )
            .child(
                action_button(
                    "cmp-speech-open-settings",
                    tr(locale, "Settings", "设置"),
                    ControlTone::Ghost,
                    ControlSize::Compact,
                    palette,
                )
                .on_click(move |_, window, cx| {
                    pop_settings.update(cx, |p, cx| p.dismiss(window, cx));
                    st_settings.update(cx, |s, cx| {
                        s.store.speech_popover_open = false;
                        s.store.navigate_to_settings_tab(
                            SettingsTab::General,
                            timeline_scroll_y,
                            false,
                        );
                        cx.notify();
                    });
                }),
            ),
    )
    .child(
        div()
            .px_2()
            .pb_1()
            .text_size(palette.fonts.micro)
            .text_color(palette.text_muted)
            .child(tr(
                locale,
                "Powered by sherpa-onnx. Models download once to ~/.qioqio/models/stt and run 100% offline.",
                "基于 sherpa-onnx，模型仅需下载一次至 ~/.qioqio/models/stt，全程纯本地离线识别。",
            )),
    )
    .child(bubble_divider(palette));

    if let Some(ref dl) = download
        && is_downloading
    {
        body = body.child(render_download_progress_banner(app_state, dl, palette, locale));
    }

    for model in LocalSttModelId::ALL {
        let installed = is_model_installed(&models_root, model);
        let selected = cfg.model == model && cfg.backend != SpeechBackendKind::System;
        let downloading_this =
            is_downloading && download.as_ref().is_some_and(|d| d.model == model);
        let st_row = app_state.clone();
        let speech_row = speech_state.clone();
        let pop_row = popover.clone();
        let st_dl = app_state.clone();

        body = body.child(
            h_flex()
                .id(ElementId::Name(
                    format!("cmp-speech-model-{}", model.slug()).into(),
                ))
                .test_support()
                .w_full()
                .px_2()
                .py_1p5()
                .gap_2()
                .rounded(palette.controls.radius_md)
                .bg(if selected {
                    palette.bg_row_active
                } else {
                    gpui_kit::transparent_black()
                })
                .hover(|s| s.bg(palette.bg_row_hover))
                .items_center()
                .justify_between()
                .cursor_pointer()
                .on_click(move |_, window, cx| {
                    if installed {
                        st_row.update(cx, |s, cx| {
                            if s.store.config.speech.backend == SpeechBackendKind::System {
                                s.store.config.speech.backend = SpeechBackendKind::Auto;
                            }
                            s.store.set_speech_model(model);
                            s.store.speech_popover_open = false;
                            cx.notify();
                        });
                        pop_row.update(cx, |p, cx| p.dismiss(window, cx));
                        if auto_start_on_select {
                            speech_row.update(cx, SpeechState::start);
                        }
                    } else if !is_downloading {
                        st_row.update(cx, |s, cx| {
                            s.start_speech_model_download(model, cx);
                        });
                    }
                })
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .gap_0p5()
                        .child(
                            h_flex()
                                .items_center()
                                .gap_1p5()
                                .child(
                                    div()
                                        .text_size(palette.fonts.xs)
                                        .font_weight(gpui_kit::FontWeight::MEDIUM)
                                        .text_color(palette.text_primary)
                                        .truncate()
                                        .child(model.display_name(locale)),
                                )
                                .child(
                                    div()
                                        .flex_shrink_0()
                                        .text_size(palette.fonts.micro)
                                        .text_color(palette.text_muted)
                                        .child(model.approx_size_label()),
                                ),
                        )
                        .child(
                            div()
                                .text_size(palette.fonts.micro)
                                .text_color(palette.text_muted)
                                .truncate()
                                .child(model.description(locale)),
                        ),
                )
                .child(if installed {
                    h_flex()
                        .flex_shrink_0()
                        .items_center()
                        .gap_1()
                        .child(
                            Icon::new(LucideIcon::Check)
                                .size(palette.icon(13.0))
                                .text_color(palette.accent),
                        )
                        .child(
                            inline_label(tr(locale, "Ready", "已就绪"), palette.fonts.micro, palette)
                                .font_weight(gpui_kit::FontWeight::MEDIUM)
                                .text_color(palette.accent),
                        )
                        .into_any_element()
                } else {
                    action_button(
                        ElementId::Name(format!("cmp-speech-dl-{}", model.slug()).into()),
                        if downloading_this {
                            tr(locale, "Downloading…", "下载中…")
                        } else {
                            tr(locale, "Download", "下载")
                        },
                        if model == LocalSttModelId::SenseVoiceSmall {
                            ControlTone::Primary
                        } else {
                            ControlTone::Secondary
                        },
                        ControlSize::Compact,
                        palette,
                    )
                    .disabled(is_downloading)
                    .on_click(move |_, _, cx| {
                        cx.stop_propagation();
                        st_dl.update(cx, |s, cx| {
                            s.start_speech_model_download(model, cx);
                        });
                    })
                    .into_any_element()
                }),
        );
    }

    if SpeechBackendKind::supports_system_on_this_platform() {
        let st_sys = app_state.clone();
        let speech_sys = speech_state.clone();
        let pop_sys = popover.clone();
        body = body.child(bubble_divider(palette)).child(
            h_flex()
                .w_full()
                .px_2()
                .py_1()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .text_size(palette.fonts.xs)
                        .text_color(palette.text_secondary)
                        .child(tr(locale, "OS built-in speech", "系统自带听写")),
                )
                .child(
                    action_button(
                        "cmp-speech-use-system",
                        tr(locale, "Use system", "使用系统听写"),
                        ControlTone::Ghost,
                        ControlSize::Compact,
                        palette,
                    )
                    .on_click(move |_, window, cx| {
                        st_sys.update(cx, |s, cx| {
                            s.store.set_speech_backend(SpeechBackendKind::System);
                            s.store.speech_popover_open = false;
                            cx.notify();
                        });
                        pop_sys.update(cx, |p, cx| p.dismiss(window, cx));
                        if auto_start_on_select {
                            speech_sys.update(cx, SpeechState::start);
                        }
                    }),
                ),
        );
    }

    body.into_any_element()
}

fn render_download_progress_banner(
    app_state: &Entity<AppState>,
    dl: &SpeechDownloadProgress,
    palette: &DesktopPalette,
    locale: Locale,
) -> AnyElement {
    let frac = dl.fraction().unwrap_or(0.0);
    let pct = (frac * 100.0).round() as u32;
    let label = match dl.phase {
        SpeechDownloadPhase::Extracting => {
            tr(locale, "Extracting archive…", "正在解压模型包…").to_owned()
        }
        _ => format!("{} · {}% ({})", dl.model.short_badge(), pct, dl.formatted_size()),
    };
    let st_cancel = app_state.clone();
    v_flex()
        .id("cmp-speech-dl-progress")
        .w_full()
        .px_2()
        .py_1p5()
        .gap_1()
        .rounded(palette.controls.radius_md)
        .bg(palette.bg_sidebar)
        .child(
            h_flex()
                .w_full()
                .items_center()
                .justify_between()
                .gap_2()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_size(palette.fonts.micro)
                        .text_color(palette.text_primary)
                        .child(label),
                )
                .child(
                    action_button(
                        "cmp-speech-dl-cancel",
                        tr(locale, "Cancel", "取消"),
                        ControlTone::Ghost,
                        ControlSize::Compact,
                        palette,
                    )
                    .on_click(move |_, _, cx| {
                        st_cancel.update(cx, |s, cx| {
                            s.store.cancel_speech_model_download();
                            cx.notify();
                        });
                    }),
                ),
        )
        .child(
            div()
                .w_full()
                .h(px(4.0))
                .rounded_full()
                .bg(palette.border_subtle)
                .overflow_hidden()
                .child(
                    div()
                        .h_full()
                        .w(gpui_kit::relative(
                            if dl.phase == SpeechDownloadPhase::Extracting {
                                1.0
                            } else {
                                frac.max(0.03)
                            },
                        ))
                        .rounded_full()
                        .bg(palette.accent),
                ),
        )
        .into_any_element()
}
