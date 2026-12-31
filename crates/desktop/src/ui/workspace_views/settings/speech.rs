//! Local & system speech-to-text settings section mounted inside `Settings -> General`.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use super::super::*;
use crate::domain::{
    LocalSttModelId, SpeechBackendKind, SpeechDownloadPhase, SpeechLanguage,
};
use crate::infra::speech::{installed_model_bytes, is_model_installed, silero_vad_path};

#[derive(Clone)]
struct SpeechDiskSnapshot {
    models_root: PathBuf,
    downloading_key: (bool, u8),
    manual_gen: u64,
    expires_at: Instant,
    has_vad: bool,
    model_states: Vec<(LocalSttModelId, bool, u64)>,
}

static SPEECH_DISK_CACHE: OnceLock<Mutex<Option<SpeechDiskSnapshot>>> = OnceLock::new();
static SPEECH_DISK_GEN: AtomicU64 = AtomicU64::new(0);

fn load_speech_disk_snapshot(
    models_root: &Path,
    is_downloading: bool,
    phase: Option<SpeechDownloadPhase>,
) -> (bool, Vec<(LocalSttModelId, bool, u64)>) {
    let phase_code = match phase {
        None => 0,
        Some(SpeechDownloadPhase::Downloading) => 1,
        Some(SpeechDownloadPhase::Extracting) => 2,
        Some(SpeechDownloadPhase::Ready) => 3,
        Some(SpeechDownloadPhase::Failed) => 4,
    };
    let downloading_key = (is_downloading, phase_code);
    let manual_gen = SPEECH_DISK_GEN.load(Ordering::Relaxed);
    let now = Instant::now();
    let cache = SPEECH_DISK_CACHE.get_or_init(|| Mutex::new(None));
    if let Ok(guard) = cache.lock()
        && let Some(snap) = guard.as_ref()
        && snap.models_root == models_root
        && snap.downloading_key == downloading_key
        && snap.manual_gen == manual_gen
        && now < snap.expires_at
    {
        return (snap.has_vad, snap.model_states.clone());
    }

    let has_vad = silero_vad_path(models_root).is_some();
    let model_states: Vec<(LocalSttModelId, bool, u64)> = LocalSttModelId::ALL
        .into_iter()
        .map(|m| {
            let installed = is_model_installed(models_root, m);
            let bytes = if installed {
                installed_model_bytes(models_root, m)
            } else {
                0
            };
            (m, installed, bytes)
        })
        .collect();

    if let Ok(mut guard) = cache.lock() {
        *guard = Some(SpeechDiskSnapshot {
            models_root: models_root.to_path_buf(),
            downloading_key,
            manual_gen,
            expires_at: now + Duration::from_secs(3),
            has_vad,
            model_states: model_states.clone(),
        });
    }
    (has_vad, model_states)
}

pub(super) fn render_speech_settings_section(
    app_state: &Entity<AppState>,
    palette: &DesktopPalette,
    cx: &App,
) -> AnyElement {
    let store = &app_state.read(cx).store;
    let locale = store.active_locale();
    let cfg = store.config.speech.clone();
    let models_root = cfg.models_root_dir();
    let download = store.speech_download.clone();
    let is_downloading = store.is_speech_download_active();
    let (has_vad, model_states) = load_speech_disk_snapshot(
        &models_root,
        is_downloading,
        download.as_ref().map(|d| d.phase),
    );
    let system_supported = SpeechBackendKind::supports_system_on_this_platform();

    let backend_idx = match cfg.backend {
        SpeechBackendKind::Auto => 0,
        SpeechBackendKind::LocalSherpa => 1,
        SpeechBackendKind::System => 2,
    };
    let lang_idx = match cfg.language {
        SpeechLanguage::Auto => 0,
        SpeechLanguage::Zh => 1,
        SpeechLanguage::En => 2,
    };

    let st_backend = app_state.clone();
    let st_lang = app_state.clone();

    let dir_hint = format!(
        "{} · {}",
        models_root.display(),
        if has_vad {
            tr(locale, "Silero VAD ready", "Silero VAD 已就绪")
        } else {
            tr(
                locale,
                "Auto-downloads Silero VAD with offline models",
                "下载离线模型时自动配置 Silero VAD",
            )
        }
    );

    let mut card = settings_group_card(palette)
        // Row 1: Engine selector
        .child(
            h_flex()
                .w_full()
                .min_w_0()
                .py_2p5()
                .gap_3()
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
                                .child(tr(locale, "Voice Input (STT)", "语音输入（STT）")),
                        )
                        .child(
                            div()
                                .text_size(palette.fonts.micro)
                                .text_color(palette.text_muted)
                                .child(if SpeechBackendKind::supports_system_on_this_platform() {
                                    tr(
                                        locale,
                                        "Auto prefers installed local sherpa-onnx models, else falls back to OS dictation.",
                                        "自动模式优先使用已下载的本地 sherpa-onnx 模型，未下载时回退系统听写。",
                                    )
                                } else {
                                    tr(
                                        locale,
                                        "Linux uses local offline sherpa-onnx models directly in-process.",
                                        "Linux 下直接使用内置 sherpa-onnx 本地离线模型进行识别。",
                                    )
                                }),
                        ),
                )
                .child(segmented_control_with_disabled(
                    "speech-settings-backend-seg",
                    vec![
                        DisabledSegmentedOption {
                            id: ElementId::Name("speech-settings-backend-auto".into()),
                            label: SpeechBackendKind::Auto.label(locale).into(),
                            disabled: false,
                            tooltip: None,
                        },
                        DisabledSegmentedOption {
                            id: ElementId::Name("speech-settings-backend-local".into()),
                            label: SpeechBackendKind::LocalSherpa.label(locale).into(),
                            disabled: false,
                            tooltip: None,
                        },
                        DisabledSegmentedOption {
                            id: ElementId::Name("speech-settings-backend-system".into()),
                            label: SpeechBackendKind::System.label(locale).into(),
                            disabled: !system_supported,
                            tooltip: (!system_supported).then(|| {
                                tr(
                                    locale,
                                    "System dictation is unavailable on Linux; use Auto or Local offline models.",
                                    "Linux 平台暂不支持系统听写，请使用「自动」或本地离线模型。",
                                )
                                .into()
                            }),
                        },
                    ],
                    backend_idx,
                    ControlSize::Compact,
                    palette,
                    move |idx, _, cx| {
                        let next = match idx {
                            1 => SpeechBackendKind::LocalSherpa,
                            2 if system_supported => SpeechBackendKind::System,
                            2 => return,
                            _ => SpeechBackendKind::Auto,
                        };
                        st_backend.update(cx, |s, cx| {
                            s.store.set_speech_backend(next);
                            cx.notify();
                        });
                    },
                )),
        )
        // Row 2: Recognition language
        .child(
            h_flex()
                .w_full()
                .min_w_0()
                .py_2p5()
                .gap_3()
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
                                .child(tr(locale, "Recognition language", "识别语言")),
                        )
                        .child(
                            div()
                                .text_size(palette.fonts.micro)
                                .text_color(palette.text_muted)
                                .child(tr(
                                    locale,
                                    "Auto detects Chinese and English in the same sentence.",
                                    "「自动」适合中英文混说与技术术语听写。",
                                )),
                        ),
                )
                .child(segmented_control(
                    "speech-settings-lang-seg",
                    vec![
                        SegmentedOption {
                            id: ElementId::Name("speech-settings-lang-auto".into()),
                            label: SpeechLanguage::Auto.label(locale).into(),
                            icon: None,
                        },
                        SegmentedOption {
                            id: ElementId::Name("speech-settings-lang-zh".into()),
                            label: SpeechLanguage::Zh.label(locale).into(),
                            icon: None,
                        },
                        SegmentedOption {
                            id: ElementId::Name("speech-settings-lang-en".into()),
                            label: SpeechLanguage::En.label(locale).into(),
                            icon: None,
                        },
                    ],
                    lang_idx,
                    ControlSize::Compact,
                    palette,
                    move |idx, _, cx| {
                        let next = match idx {
                            1 => SpeechLanguage::Zh,
                            2 => SpeechLanguage::En,
                            _ => SpeechLanguage::Auto,
                        };
                        st_lang.update(cx, |s, cx| {
                            s.store.set_speech_language(next);
                            cx.notify();
                        });
                    },
                )),
        )
        // Row 3: Local models header + custom model directory picker
        .child({
            let has_custom_dir = cfg.custom_model_dir.is_some();
            let st_pick_dir = app_state.clone();
            let st_reset_dir = app_state.clone();
            h_flex()
                .w_full()
                .min_w_0()
                .pt_2p5()
                .pb_1p5()
                .gap_3()
                .justify_between()
                .items_center()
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
                                .child(tr(locale, "Local offline models", "本地离线模型")),
                        )
                        .child(
                            div()
                                .text_size(palette.fonts.micro)
                                .text_color(palette.text_muted)
                                .truncate()
                                .child(dir_hint),
                        ),
                )
                .child(
                    h_flex()
                        .flex_shrink_0()
                        .items_center()
                        .gap_1p5()
                        .child(
                            action_button(
                                "speech-settings-pick-dir",
                                tr(locale, "Folder…", "更改目录…"),
                                ControlTone::Ghost,
                                ControlSize::Compact,
                                palette,
                            )
                            .disabled(is_downloading)
                            .on_click(move |_, _, cx| {
                                let rx = cx.prompt_for_paths(gpui_kit::PathPromptOptions {
                                    files: false,
                                    directories: true,
                                    multiple: false,
                                    prompt: Some(
                                        tr(
                                            locale,
                                            "Select speech models directory",
                                            "选择语音模型存放目录",
                                        )
                                        .into(),
                                    ),
                                });
                                let weak = st_pick_dir.downgrade();
                                cx.spawn(async move |cx| {
                                    if let Ok(Ok(Some(paths))) = rx.await
                                        && let Some(dir) = paths.into_iter().next()
                                    {
                                        SPEECH_DISK_GEN.fetch_add(1, Ordering::Relaxed);
                                        let dir_str = dir.display().to_string();
                                        let _ = weak.update(cx, |s, cx| {
                                            s.store.set_speech_custom_model_dir(Some(dir_str));
                                            cx.notify();
                                        });
                                    }
                                })
                                .detach();
                            }),
                        )
                        .when(has_custom_dir, |row| {
                            row.child(
                                action_button(
                                    "speech-settings-reset-dir",
                                    tr(locale, "Reset", "恢复默认"),
                                    ControlTone::Ghost,
                                    ControlSize::Compact,
                                    palette,
                                )
                                .disabled(is_downloading)
                                .on_click(move |_, _, cx| {
                                    SPEECH_DISK_GEN.fetch_add(1, Ordering::Relaxed);
                                    st_reset_dir.update(cx, |s, cx| {
                                        s.store.set_speech_custom_model_dir(None);
                                        cx.notify();
                                    });
                                }),
                            )
                        }),
                )
        });

    if let Some(ref dl) = download
        && is_downloading
    {
        let frac = dl.fraction().unwrap_or(0.0);
        let pct = (frac * 100.0).round() as u32;
        let st_cancel = app_state.clone();
        card = card.child(
            v_flex()
                .id("speech-settings-dl-banner")
                .w_full()
                .mb_2()
                .p_2p5()
                .gap_1p5()
                .rounded(palette.controls.radius_md)
                .bg(palette.bg_sidebar)
                .border_1()
                .border_color(palette.border_subtle)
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
                                .text_size(palette.fonts.xs)
                                .text_color(palette.text_primary)
                                .child(match dl.phase {
                                    SpeechDownloadPhase::Extracting => format!(
                                        "{} · {}",
                                        dl.model.short_badge(),
                                        tr(locale, "Extracting archive…", "正在解压模型包…")
                                    ),
                                    _ => format!(
                                        "{} · {}% ({})",
                                        dl.model.short_badge(),
                                        pct,
                                        dl.formatted_size()
                                    ),
                                }),
                        )
                        .child(
                            action_button(
                                "speech-settings-dl-cancel",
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
                ),
        );
    }

    let total_models = model_states.len();
    for (idx, (model, installed, bytes)) in model_states.into_iter().enumerate() {
        let selected = cfg.model == model;
        let size_badge = if installed && bytes > 0 {
            format!("{:.0} MB", bytes as f64 / (1024.0 * 1024.0))
        } else {
            model.approx_size_label().to_owned()
        };
        let is_last = idx + 1 == total_models;
        let st_use = app_state.clone();
        let st_dl = app_state.clone();
        let st_del = app_state.clone();

        card = card.child(
            h_flex()
                .id(ElementId::Name(
                    format!("speech-settings-model-{}", model.slug()).into(),
                ))
                .test_support()
                .w_full()
                .min_w_0()
                .py_2()
                .gap_3()
                .items_center()
                .justify_between()
                .when(!is_last, |row| {
                    row.border_b_1().border_color(palette.border_subtle)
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
                                        .text_size(palette.fonts.sm)
                                        .font_weight(if selected {
                                            gpui_kit::FontWeight::SEMIBOLD
                                        } else {
                                            gpui_kit::FontWeight::MEDIUM
                                        })
                                        .text_color(if selected {
                                            palette.accent
                                        } else {
                                            palette.text_primary
                                        })
                                        .child(model.display_name(locale)),
                                )
                                .child(
                                    div()
                                        .text_size(palette.fonts.micro)
                                        .text_color(palette.text_muted)
                                        .child(size_badge),
                                ),
                        )
                        .child(
                            div()
                                .text_size(palette.fonts.micro)
                                .text_color(palette.text_muted)
                                .child(model.description(locale)),
                        ),
                )
                .child(if installed {
                    h_flex()
                        .flex_shrink_0()
                        .items_center()
                        .gap_2()
                        .child(if selected {
                            h_flex()
                                .id(ElementId::Name(
                                    format!("speech-settings-use-{}", model.slug()).into(),
                                ))
                                .items_center()
                                .gap_1()
                                .px_1p5()
                                .child(
                                    Icon::new(LucideIcon::Check)
                                        .size(palette.icon(13.0))
                                        .text_color(palette.accent),
                                )
                                .child(
                                    div()
                                        .text_size(palette.fonts.xs)
                                        .font_weight(gpui_kit::FontWeight::MEDIUM)
                                        .text_color(palette.accent)
                                        .child(tr(locale, "Active", "当前使用")),
                                )
                                .test_support()
                                .into_any_element()
                        } else {
                            action_button(
                                ElementId::Name(
                                    format!("speech-settings-use-{}", model.slug()).into(),
                                ),
                                tr(locale, "Use", "切换使用"),
                                ControlTone::Secondary,
                                ControlSize::Compact,
                                palette,
                            )
                            .on_click(move |_, _, cx| {
                                st_use.update(cx, |s, cx| {
                                    s.store.set_speech_model(model);
                                    cx.notify();
                                });
                            })
                            .into_any_element()
                        })
                        .child(
                            icon_button(
                                ElementId::Name(
                                    format!("speech-settings-del-{}", model.slug()).into(),
                                ),
                                LucideIcon::Trash,
                                ControlSize::Compact,
                                palette,
                            )
                            .tooltip(tr(
                                locale,
                                "Delete downloaded model files (re-download anytime)",
                                "删除已下载的模型文件（可随时重新下载）",
                            ))
                            .accessibility_label(tr(
                                locale,
                                "Delete downloaded model files",
                                "删除已下载的模型文件",
                            ))
                            .on_click(move |_, _, cx| {
                                SPEECH_DISK_GEN.fetch_add(1, Ordering::Relaxed);
                                st_del.update(cx, |s, cx| {
                                    s.store.delete_speech_model(model);
                                    cx.notify();
                                });
                            }),
                        )
                        .into_any_element()
                } else {
                    action_button(
                        ElementId::Name(format!("speech-settings-dl-{}", model.slug()).into()),
                        tr(locale, "Download", "下载"),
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
                        st_dl.update(cx, |s, cx| {
                            s.start_speech_model_download(model, cx);
                        });
                    })
                    .into_any_element()
                }),
        );
    }

    div()
        .id("speech-settings-section")
        .w_full()
        .child(card)
        .test_support()
        .into_any_element()
}
