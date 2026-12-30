//! Headless GPUI UI tests for Composer microphone button, live waveform strip,
//! setup popover, transcript insertion, and Settings -> General Voice Input controls.

mod ui_harness;

use std::sync::{Arc, Mutex};

use gpui_kit::component::speech::{
    AudioFormat, AudioInput, AudioSink, RecognitionSession, SpeechError, SpeechEvent,
    SpeechIndicator, SpeechRecognizer, SpeechSink, SpeechState, SpeechStatus, SpeechWaveform,
};
use gpui_kit::component::{Sizable as _, Size, v_flex};
use gpui_kit::{
    App, AppContext as _, Context, IntoElement, ParentElement as _, Render, Styled as _,
    Subscription, TestAppContext, Window, px,
};
use qioqio_desktop::domain::{LocalSttModelId, SpeechBackendKind, SpeechLanguage};
use qioqio_desktop::i18n::LanguagePreference;
use qioqio_desktop::state::{PrimaryMode, SettingsTab};
use ui_harness::UiDriver;

fn launch_en(cx: &mut TestAppContext) -> UiDriver {
    let ui = UiDriver::launch(cx);
    ui.store_update(cx, |s| s.set_language(LanguagePreference::EnUs));
    ui
}

#[gpui_kit::test]
fn composer_mic_button_opens_setup_popover_when_no_local_model(cx: &mut TestAppContext) {
    let ui = launch_en(cx);
    let tmp = tempfile::tempdir().expect("tempdir");
    let empty_dir = tmp.path().to_string_lossy().into_owned();
    ui.store_update(cx, |s| {
        s.set_speech_backend(SpeechBackendKind::LocalSherpa);
        s.set_speech_custom_model_dir(Some(empty_dir));
    });
    ui.render(cx);

    assert!(ui.exists(cx, "cmp-speech-btn"), "mic button must render in composer");
    assert!(
        !ui.exists(cx, "cmp-speech-setup-card"),
        "setup popover should be closed initially"
    );

    ui.click(cx, "cmp-speech-btn");
    assert!(
        ui.exists(cx, "cmp-speech-setup-card"),
        "clicking mic without local model should open setup popover"
    );
    assert!(ui.exists(cx, "cmp-speech-model-sense-voice-small-int8"));
    assert!(ui.exists(cx, "cmp-speech-model-streaming-zipformer-zh-en"));
    assert!(ui.exists(cx, "cmp-speech-model-firered-asr2-ctc-int8"));
    assert!(ui.exists(cx, "cmp-speech-model-qwen3-asr-0.6b-int8"));
}

#[gpui_kit::test]
fn speech_events_stream_inline_into_composer_and_revert_on_cancel(cx: &mut TestAppContext) {
    let ui = launch_en(cx);
    ui.set_composer_text(cx, "HELLO你好");
    ui.render(cx);

    let speech = ui.shell.read_with(cx, |shell, _| shell.speech_state());
    cx.update(|cx| {
        speech.update(cx, |_, cx| {
            cx.emit(SpeechEvent::Started);
            cx.emit(SpeechEvent::Partial("帮我检查 Cargo.toml".into()));
        });
    });
    ui.render(cx);

    // Live partial transcript streams directly into the main composer textarea (no split box).
    let live_text = ui
        .shell
        .read_with(cx, qioqio_desktop::ui::DesktopShell::composer_value);
    assert_eq!(live_text, "HELLO你好帮我检查 Cargo.toml");

    // Cancelling cleanly reverts the composer back to the exact pre-recording draft.
    cx.update(|cx| {
        speech.update(cx, |_, cx| {
            cx.emit(SpeechEvent::Cancelled);
        });
    });
    ui.render(cx);
    let reverted = ui
        .shell
        .read_with(cx, qioqio_desktop::ui::DesktopShell::composer_value);
    assert_eq!(reverted, "HELLO你好");

    // A full Started -> Final session commits cleanly at the end of the existing draft.
    cx.update(|cx| {
        speech.update(cx, |_, cx| {
            cx.emit(SpeechEvent::Started);
            cx.emit(SpeechEvent::Final("<|zh|>今天天气真好".into()));
        });
    });
    ui.render(cx);

    let text = ui
        .shell
        .read_with(cx, qioqio_desktop::ui::DesktopShell::composer_value);
    assert_eq!(text, "HELLO你好今天天气真好");
    assert!(ui.store_read(cx, |s| s.speech_partial_preview.is_empty()));
}

#[gpui_kit::test]
fn settings_general_renders_voice_input_controls_and_persists_choices(cx: &mut TestAppContext) {
    let ui = launch_en(cx);
    let tmp = tempfile::tempdir().expect("tempdir");
    let empty_dir = tmp.path().to_string_lossy().into_owned();
    ui.store_update(cx, |s| {
        s.set_speech_custom_model_dir(Some(empty_dir));
        s.navigate_to_settings_tab(SettingsTab::General, 0.0, false);
    });
    ui.render(cx);

    assert_eq!(ui.store_read(cx, |s| s.primary_mode), PrimaryMode::Settings);
    assert!(
        ui.exists(cx, "speech-settings-section"),
        "Settings -> General must render Voice Input section"
    );
    assert!(ui.exists(cx, "speech-settings-model-sense-voice-small-int8"));
    assert!(ui.exists(cx, "speech-settings-dl-sense-voice-small-int8"));

    ui.scroll_settings_into_view(cx, "speech-settings-backend-local", 80.0, 760.0);
    ui.click(cx, "speech-settings-backend-local");
    ui.scroll_settings_into_view(cx, "speech-settings-lang-zh", 80.0, 760.0);
    ui.click(cx, "speech-settings-lang-zh");
    assert_eq!(
        ui.store_read(cx, |s| s.config.speech.backend),
        SpeechBackendKind::LocalSherpa
    );
    assert_eq!(
        ui.store_read(cx, |s| s.config.speech.language),
        SpeechLanguage::Zh
    );
    assert_eq!(
        ui.store_read(cx, |s| s.config.speech.model),
        LocalSttModelId::SenseVoiceSmall
    );
}

#[derive(Clone, Default)]
struct FakeAudioInput {
    sink: Arc<Mutex<Option<AudioSink>>>,
}

impl AudioInput for FakeAudioInput {
    fn start(
        &self,
        _format: AudioFormat,
        sink: AudioSink,
        _cx: &mut App,
    ) -> Result<Subscription, SpeechError> {
        *self.sink.lock().unwrap() = Some(sink);
        let holder = self.sink.clone();
        Ok(Subscription::new(move || {
            *holder.lock().unwrap() = None;
        }))
    }
}

struct FakeRecognizer;

struct FakeSession {
    sink: SpeechSink,
    saw_samples: usize,
}

impl SpeechRecognizer for FakeRecognizer {
    fn start(
        &self,
        sink: SpeechSink,
        cx: &mut App,
    ) -> Result<Box<dyn RecognitionSession>, SpeechError> {
        sink.ready(cx);
        Ok(Box::new(FakeSession {
            sink,
            saw_samples: 0,
        }))
    }
}

impl RecognitionSession for FakeSession {
    fn push_audio(&mut self, samples: &[i16], cx: &mut App) {
        self.saw_samples += samples.len();
        self.sink.hypothesis("hello ", cx);
    }

    fn finish(&mut self, cx: &mut App) {
        if self.saw_samples > 0 {
            self.sink.phrase("hello world", cx);
        }
        self.sink.finish(cx);
    }
}

struct SpeechWidgetProbe {
    speech: gpui_kit::Entity<SpeechState>,
}

impl Render for SpeechWidgetProbe {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .w(px(320.0))
            .h(px(80.0))
            .child(SpeechIndicator::new(&self.speech).with_size(Size::Small))
            .child(
                SpeechWaveform::new(&self.speech)
                    .liquid()
                    .with_size(Size::Large)
                    .w_full(),
            )
    }
}

#[gpui_kit::test]
fn speech_indicator_and_liquid_waveform_animate_through_full_lifecycle(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let input = FakeAudioInput::default();
    let input_push = input.clone();
    let (probe, visual_cx) = cx.add_window_view(|_window, cx| {
        let speech = cx.new(|cx| {
            SpeechState::new(cx)
                .input(input)
                .recognizer(FakeRecognizer)
                .system_fallback(false)
        });
        SpeechWidgetProbe { speech }
    });
    let speech = probe.read_with(visual_cx, |p, _| p.speech.clone());
    assert_eq!(speech.read_with(visual_cx, |s, _| s.status()), SpeechStatus::Idle);

    visual_cx.update(|_window, cx| speech.update(cx, SpeechState::start));
    visual_cx.run_until_parked();
    assert_eq!(
        speech.read_with(visual_cx, |s, _| s.status()),
        SpeechStatus::Recording
    );

    // Feed 160ms of non-silent 16kHz PCM so level meter + liquid wave animate cleanly.
    let pcm: Vec<i16> = (0..2560)
        .map(|i| ((i as f32 * 0.15).sin() * 12000.0) as i16)
        .collect();
    visual_cx.update(|window, cx| {
        if let Some(sink) = input_push.sink.lock().unwrap().as_ref() {
            sink.push(pcm, cx);
        }
        window.refresh();
    });
    visual_cx.run_until_parked();

    visual_cx.update(|_window, cx| speech.update(cx, SpeechState::stop));
    visual_cx.run_until_parked();
    assert_eq!(speech.read_with(visual_cx, |s, _| s.status()), SpeechStatus::Idle);
    assert_eq!(
        speech.read_with(visual_cx, |s, _| s.transcript().to_string()),
        "hello world"
    );
}
