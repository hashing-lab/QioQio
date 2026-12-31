//! Pluggable `gpui-kit` `SpeechRecognizer` dispatching between local `sherpa-onnx`
//! models (SenseVoice-Small, Streaming Zipformer, FireRedASR2 CTC, Qwen3-ASR) and
//! the OS `SystemRecognizer` (macOS `SFSpeechRecognizer` / Windows WinRT).

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock, mpsc};
use std::thread;

use anyhow::{Result, anyhow};
use gpui_kit::component::speech::{
    AudioFormat, RecognitionSession, SpeechError, SpeechRecognizer, SpeechSink, SystemRecognizer,
};
use gpui_kit::{App, Task};
use sherpa_onnx::{
    OfflineFireRedAsrCtcModelConfig, OfflineQwen3ASRModelConfig, OfflineRecognizer,
    OfflineRecognizerConfig, OfflineSenseVoiceModelConfig, OnlineRecognizer,
    OnlineRecognizerConfig, SileroVadModelConfig, VadModelConfig, VoiceActivityDetector,
};

use crate::domain::{LocalSttModelId, SpeechBackendKind, SpeechLanguage};
use crate::infra::config::SpeechDesktopSettings;

use super::catalog::{ResolvedModelFiles, is_model_installed, resolve_model_files, silero_vad_path};

const SAMPLE_RATE: i32 = 16_000;
const VAD_WINDOW_SIZE: usize = 512;
const MAX_OFFLINE_BUFFER_SAMPLES: usize = (SAMPLE_RATE as usize) * 180;

/// Shared reactive settings handle read by [`DispatchSpeechRecognizer`] and updated by `AppState`.
pub type SpeechSettingsHandle = Arc<RwLock<SpeechDesktopSettings>>;

/// Resolved speech engine availability for the current platform and settings.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EffectiveSpeechEngine {
    Local(LocalSttModelId),
    System,
    NeedsLocalModel(LocalSttModelId),
    SystemUnavailable,
}

impl EffectiveSpeechEngine {
    #[must_use]
    pub const fn is_ready(self) -> bool {
        matches!(self, Self::Local(_) | Self::System)
    }

    #[must_use]
    pub const fn short_badge(self) -> &'static str {
        match self {
            Self::Local(model) | Self::NeedsLocalModel(model) => model.short_badge(),
            Self::System | Self::SystemUnavailable => "System",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct CachedEngineKey {
    model_id: LocalSttModelId,
    models_root: PathBuf,
    language: SpeechLanguage,
}

enum LoadedSherpaEngine {
    Offline(OfflineRecognizer),
    Online(OnlineRecognizer),
}

struct CachedSherpaEngine {
    key: CachedEngineKey,
    engine: Arc<LoadedSherpaEngine>,
}

/// Unified `SpeechRecognizer` owned by `SpeechState` in `DesktopShell`.
#[derive(Clone)]
pub struct DispatchSpeechRecognizer {
    settings: SpeechSettingsHandle,
    cache: Arc<Mutex<Option<CachedSherpaEngine>>>,
}

impl DispatchSpeechRecognizer {
    #[must_use]
    pub fn new(settings: SpeechSettingsHandle) -> Self {
        Self {
            settings,
            cache: Arc::new(Mutex::new(None)),
        }
    }

    /// Drops any loaded ONNX recognizer from RAM (e.g. after deleting a model).
    pub fn invalidate_cache(&self) {
        if let Ok(mut guard) = self.cache.lock() {
            *guard = None;
        }
    }

    #[must_use]
    pub fn current_settings(&self) -> SpeechDesktopSettings {
        self.settings
            .read()
            .map(|g| g.clone())
            .unwrap_or_default()
    }

    /// Resolves which engine would run right now based on settings, installed models, and OS support.
    #[must_use]
    pub fn resolve_engine(&self, cx: &App) -> EffectiveSpeechEngine {
        let cfg = self.current_settings();
        let root = cfg.models_root_dir();
        let local_ready = is_model_installed(&root, cfg.model);
        let system_ready = system_recognizer_for(cfg.language).is_available(cx);
        resolve_engine_pure(cfg.backend, cfg.model, local_ready, system_ready)
    }
}

#[must_use]
pub(crate) fn resolve_engine_pure(
    backend: SpeechBackendKind,
    model: LocalSttModelId,
    local_ready: bool,
    system_ready: bool,
) -> EffectiveSpeechEngine {
    match backend {
        SpeechBackendKind::LocalSherpa => {
            if local_ready {
                EffectiveSpeechEngine::Local(model)
            } else {
                EffectiveSpeechEngine::NeedsLocalModel(model)
            }
        }
        SpeechBackendKind::System => {
            if system_ready {
                EffectiveSpeechEngine::System
            } else {
                EffectiveSpeechEngine::SystemUnavailable
            }
        }
        SpeechBackendKind::Auto => {
            if local_ready {
                EffectiveSpeechEngine::Local(model)
            } else if system_ready {
                EffectiveSpeechEngine::System
            } else {
                EffectiveSpeechEngine::NeedsLocalModel(model)
            }
        }
    }
}

fn system_recognizer_for(language: SpeechLanguage) -> SystemRecognizer {
    match language.system_locale_tag() {
        Some(tag) => SystemRecognizer::new().locale(tag),
        None => SystemRecognizer::new(),
    }
}

impl SpeechRecognizer for DispatchSpeechRecognizer {
    fn audio_format(&self) -> AudioFormat {
        AudioFormat::new(SAMPLE_RATE as u32, 1)
    }

    fn is_available(&self, cx: &App) -> bool {
        self.resolve_engine(cx).is_ready()
    }

    fn start(
        &self,
        sink: SpeechSink,
        cx: &mut App,
    ) -> Result<Box<dyn RecognitionSession>, SpeechError> {
        let cfg = self.current_settings();
        match self.resolve_engine(cx) {
            EffectiveSpeechEngine::System => system_recognizer_for(cfg.language).start(sink, cx),
            EffectiveSpeechEngine::Local(model_id) => {
                let models_root = cfg.models_root_dir();
                let resolved = resolve_model_files(&models_root, model_id).ok_or_else(|| {
                    SpeechError::recognizer(anyhow!(
                        "local speech model '{}' is not installed",
                        model_id.slug()
                    ))
                })?;
                let vad_path = silero_vad_path(&models_root);
                Ok(Box::new(SherpaSession::spawn(
                    model_id,
                    models_root,
                    cfg.language,
                    resolved,
                    vad_path,
                    self.cache.clone(),
                    sink,
                    cx,
                )))
            }
            EffectiveSpeechEngine::NeedsLocalModel(model_id) => Err(SpeechError::recognizer(
                anyhow!(
                    "local speech model '{}' is not downloaded yet",
                    model_id.slug()
                ),
            )),
            EffectiveSpeechEngine::SystemUnavailable => Err(SpeechError::Unsupported),
        }
    }
}

enum WorkerCmd {
    Audio(Vec<f32>),
    Finish,
}

enum WorkerEvent {
    Ready,
    Hypothesis(String),
    Phrase(String),
    Finished,
    Error(String),
}

struct SherpaSession {
    cmd_tx: Option<mpsc::Sender<WorkerCmd>>,
    cancelled: Arc<AtomicBool>,
    _relay_task: Task<()>,
}

impl SherpaSession {
    #[allow(clippy::too_many_arguments)]
    fn spawn(
        model_id: LocalSttModelId,
        models_root: PathBuf,
        language: SpeechLanguage,
        resolved: ResolvedModelFiles,
        vad_path: Option<PathBuf>,
        cache: Arc<Mutex<Option<CachedSherpaEngine>>>,
        sink: SpeechSink,
        cx: &mut App,
    ) -> Self {
        let (cmd_tx, cmd_rx) = mpsc::channel::<WorkerCmd>();
        let (evt_tx, mut evt_rx) = tokio::sync::mpsc::unbounded_channel::<WorkerEvent>();
        let cancelled = Arc::new(AtomicBool::new(false));
        let worker_cancelled = cancelled.clone();

        let _ = thread::Builder::new()
            .name(format!("qioqio-stt-{}", model_id.slug()))
            .spawn(move || {
                run_sherpa_worker(
                    model_id,
                    models_root,
                    language,
                    resolved,
                    vad_path,
                    cache,
                    cmd_rx,
                    evt_tx,
                    worker_cancelled,
                );
            });

        let relay_task = cx.spawn(async move |cx| {
            while let Some(evt) = evt_rx.recv().await {
                cx.update(|cx| match evt {
                    WorkerEvent::Ready => sink.ready(cx),
                    WorkerEvent::Hypothesis(text) => sink.hypothesis(text, cx),
                    WorkerEvent::Phrase(text) => sink.phrase(text, cx),
                    WorkerEvent::Finished => sink.finish(cx),
                    WorkerEvent::Error(msg) => sink.error(SpeechError::recognizer(anyhow!(msg)), cx),
                });
            }
        });

        Self {
            cmd_tx: Some(cmd_tx),
            cancelled,
            _relay_task: relay_task,
        }
    }
}

impl RecognitionSession for SherpaSession {
    fn push_audio(&mut self, samples: &[i16], _cx: &mut App) {
        if let Some(tx) = &self.cmd_tx
            && !samples.is_empty()
        {
            let floats: Vec<f32> = samples.iter().map(|&s| f32::from(s) / 32768.0).collect();
            let _ = tx.send(WorkerCmd::Audio(floats));
        }
    }

    fn finish(&mut self, _cx: &mut App) {
        if let Some(tx) = self.cmd_tx.take() {
            let _ = tx.send(WorkerCmd::Finish);
        }
    }
}

impl Drop for SherpaSession {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Relaxed);
        self.cmd_tx.take();
    }
}

#[allow(clippy::too_many_arguments)]
fn run_sherpa_worker(
    model_id: LocalSttModelId,
    models_root: PathBuf,
    language: SpeechLanguage,
    resolved: ResolvedModelFiles,
    vad_path: Option<PathBuf>,
    cache: Arc<Mutex<Option<CachedSherpaEngine>>>,
    cmd_rx: mpsc::Receiver<WorkerCmd>,
    evt_tx: tokio::sync::mpsc::UnboundedSender<WorkerEvent>,
    cancelled: Arc<AtomicBool>,
) {
    let key = CachedEngineKey {
        model_id,
        models_root,
        language,
    };

    let engine: Arc<LoadedSherpaEngine> = {
        let mut guard = match cache.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };

        let needs_load = guard.as_ref().is_none_or(|cached| cached.key != key);
        if needs_load {
            match build_sherpa_engine(&resolved, language) {
                Ok(built) => {
                    *guard = Some(CachedSherpaEngine {
                        key,
                        engine: Arc::new(built),
                    });
                }
                Err(err) => {
                    let _ = evt_tx.send(WorkerEvent::Error(format!("{err:#}")));
                    return;
                }
            }
        }

        let Some(cached) = guard.as_ref() else {
            let _ = evt_tx.send(WorkerEvent::Error("speech recognizer cache empty".to_owned()));
            return;
        };
        Arc::clone(&cached.engine)
    };

    if cancelled.load(Ordering::Relaxed) {
        return;
    }

    let _ = evt_tx.send(WorkerEvent::Ready);

    match engine.as_ref() {
        LoadedSherpaEngine::Online(recognizer) => {
            run_online_loop(recognizer, &cmd_rx, &evt_tx, &cancelled);
        }
        LoadedSherpaEngine::Offline(recognizer) => {
            let vad = vad_path.as_deref().and_then(build_silero_vad);
            run_offline_loop(recognizer, vad.as_ref(), &cmd_rx, &evt_tx, &cancelled);
        }
    }
}

fn run_online_loop(
    recognizer: &OnlineRecognizer,
    cmd_rx: &mpsc::Receiver<WorkerCmd>,
    evt_tx: &tokio::sync::mpsc::UnboundedSender<WorkerEvent>,
    cancelled: &AtomicBool,
) {
    let stream = recognizer.create_stream();
    let mut last_hypothesis = String::new();
    let mut emitted_any_phrase = false;

    while let Ok(cmd) = cmd_rx.recv() {
        if cancelled.load(Ordering::Relaxed) {
            return;
        }
        match cmd {
            WorkerCmd::Audio(samples) => {
                stream.accept_waveform(SAMPLE_RATE, &samples);
                while recognizer.is_ready(&stream) {
                    recognizer.decode(&stream);
                }
                if let Some(res) = recognizer.get_result(&stream) {
                    let text = clean_transcript_text(&res.text);
                    if text != last_hypothesis {
                        last_hypothesis = text.clone();
                        let _ = evt_tx.send(WorkerEvent::Hypothesis(text));
                    }
                    if recognizer.is_endpoint(&stream) {
                        if !last_hypothesis.is_empty() {
                            let phrase = format_phrase_piece(&last_hypothesis, emitted_any_phrase);
                            emitted_any_phrase = true;
                            let _ = evt_tx.send(WorkerEvent::Phrase(phrase));
                            last_hypothesis.clear();
                        }
                        recognizer.reset(&stream);
                    }
                }
            }
            WorkerCmd::Finish => {
                let tail = vec![0.0f32; (SAMPLE_RATE as usize) / 3];
                stream.accept_waveform(SAMPLE_RATE, &tail);
                stream.input_finished();
                while recognizer.is_ready(&stream) {
                    recognizer.decode(&stream);
                }
                if let Some(res) = recognizer.get_result(&stream) {
                    let text = clean_transcript_text(&res.text);
                    if !text.is_empty() {
                        let phrase = format_phrase_piece(&text, emitted_any_phrase);
                        let _ = evt_tx.send(WorkerEvent::Phrase(phrase));
                    }
                }
                let _ = evt_tx.send(WorkerEvent::Finished);
                return;
            }
        }
    }
}

fn run_offline_loop(
    recognizer: &OfflineRecognizer,
    vad: Option<&VoiceActivityDetector>,
    cmd_rx: &mpsc::Receiver<WorkerCmd>,
    evt_tx: &tokio::sync::mpsc::UnboundedSender<WorkerEvent>,
    cancelled: &AtomicBool,
) {
    let mut all_samples: Vec<f32> = Vec::new();
    let mut vad_pending: Vec<f32> = Vec::new();
    let mut emitted_any_phrase = false;

    while let Ok(cmd) = cmd_rx.recv() {
        if cancelled.load(Ordering::Relaxed) {
            return;
        }
        match cmd {
            WorkerCmd::Audio(samples) => {
                let remaining_cap = MAX_OFFLINE_BUFFER_SAMPLES.saturating_sub(all_samples.len());
                if remaining_cap > 0 {
                    let take = remaining_cap.min(samples.len());
                    all_samples.extend_from_slice(&samples[..take]);
                }
                if let Some(vad) = vad {
                    vad_pending.extend_from_slice(&samples);
                    while vad_pending.len() >= VAD_WINDOW_SIZE {
                        let window: Vec<f32> = vad_pending.drain(..VAD_WINDOW_SIZE).collect();
                        vad.accept_waveform(&window);
                    }
                    while let Some(seg) = vad.front() {
                        let seg_samples = seg.samples().to_vec();
                        vad.pop();
                        if cancelled.load(Ordering::Relaxed) {
                            return;
                        }
                        if let Some(text) = decode_offline_chunk(recognizer, &seg_samples) {
                            let phrase = format_phrase_piece(&text, emitted_any_phrase);
                            emitted_any_phrase = true;
                            let _ = evt_tx.send(WorkerEvent::Phrase(phrase));
                        }
                    }
                }
            }
            WorkerCmd::Finish => {
                if let Some(vad) = vad {
                    if !vad_pending.is_empty() {
                        vad_pending.resize(VAD_WINDOW_SIZE, 0.0);
                        vad.accept_waveform(&vad_pending);
                        vad_pending.clear();
                    }
                    vad.flush();
                    while let Some(seg) = vad.front() {
                        let seg_samples = seg.samples().to_vec();
                        vad.pop();
                        if cancelled.load(Ordering::Relaxed) {
                            return;
                        }
                        if let Some(text) = decode_offline_chunk(recognizer, &seg_samples) {
                            let phrase = format_phrase_piece(&text, emitted_any_phrase);
                            emitted_any_phrase = true;
                            let _ = evt_tx.send(WorkerEvent::Phrase(phrase));
                        }
                    }
                    // Fallback for very brief utterances that VAD did not trigger on.
                    if !emitted_any_phrase
                        && all_samples.len() >= (SAMPLE_RATE as usize) / 5
                        && let Some(text) = decode_offline_chunk(recognizer, &all_samples)
                    {
                        let _ = evt_tx.send(WorkerEvent::Phrase(text));
                    }
                } else if all_samples.len() >= (SAMPLE_RATE as usize) / 10
                    && let Some(text) = decode_offline_chunk(recognizer, &all_samples)
                {
                    let _ = evt_tx.send(WorkerEvent::Phrase(text));
                }
                let _ = evt_tx.send(WorkerEvent::Finished);
                return;
            }
        }
    }
}

fn decode_offline_chunk(recognizer: &OfflineRecognizer, samples: &[f32]) -> Option<String> {
    if samples.is_empty() {
        return None;
    }
    let stream = recognizer.create_stream();
    stream.accept_waveform(SAMPLE_RATE, samples);
    recognizer.decode(&stream);
    let raw = stream.get_result()?.text;
    let cleaned = clean_transcript_text(&raw);
    (!cleaned.is_empty()).then_some(cleaned)
}

fn build_silero_vad(vad_path: &Path) -> Option<VoiceActivityDetector> {
    let mut cfg = VadModelConfig {
        sample_rate: SAMPLE_RATE,
        num_threads: 1,
        provider: Some("cpu".to_owned()),
        debug: false,
        ..Default::default()
    };
    cfg.silero_vad = SileroVadModelConfig {
        model: Some(vad_path.to_string_lossy().into_owned()),
        threshold: 0.5,
        min_silence_duration: 0.65,
        min_speech_duration: 0.25,
        window_size: VAD_WINDOW_SIZE as i32,
        max_speech_duration: 15.0,
    };
    VoiceActivityDetector::create(&cfg, 30.0)
}

fn build_sherpa_engine(
    resolved: &ResolvedModelFiles,
    language: SpeechLanguage,
) -> Result<LoadedSherpaEngine> {
    let num_threads = thread::available_parallelism()
        .map(|n| (n.get() / 2).clamp(2, 4) as i32)
        .unwrap_or(2);

    match resolved {
        ResolvedModelFiles::SenseVoice { model, tokens } => {
            let mut cfg = OfflineRecognizerConfig::default();
            cfg.model_config.sense_voice = OfflineSenseVoiceModelConfig {
                model: Some(model.to_string_lossy().into_owned()),
                language: Some(language.sense_voice_code().to_owned()),
                use_itn: true,
            };
            cfg.model_config.tokens = Some(tokens.to_string_lossy().into_owned());
            cfg.model_config.num_threads = num_threads;
            cfg.model_config.provider = Some("cpu".to_owned());
            OfflineRecognizer::create(&cfg)
                .map(LoadedSherpaEngine::Offline)
                .ok_or_else(|| anyhow!("failed to initialize SenseVoice ONNX recognizer"))
        }
        ResolvedModelFiles::FireRedAsrCtc { model, tokens } => {
            let mut cfg = OfflineRecognizerConfig::default();
            cfg.model_config.fire_red_asr_ctc = OfflineFireRedAsrCtcModelConfig {
                model: Some(model.to_string_lossy().into_owned()),
            };
            cfg.model_config.tokens = Some(tokens.to_string_lossy().into_owned());
            cfg.model_config.num_threads = num_threads;
            cfg.model_config.provider = Some("cpu".to_owned());
            OfflineRecognizer::create(&cfg)
                .map(LoadedSherpaEngine::Offline)
                .ok_or_else(|| anyhow!("failed to initialize FireRedASR2 CTC ONNX recognizer"))
        }
        ResolvedModelFiles::Qwen3Asr {
            conv_frontend,
            encoder,
            decoder,
            tokenizer,
        } => {
            let mut cfg = OfflineRecognizerConfig::default();
            cfg.model_config.qwen3_asr = OfflineQwen3ASRModelConfig {
                conv_frontend: Some(conv_frontend.to_string_lossy().into_owned()),
                encoder: Some(encoder.to_string_lossy().into_owned()),
                decoder: Some(decoder.to_string_lossy().into_owned()),
                tokenizer: Some(tokenizer.to_string_lossy().into_owned()),
                ..Default::default()
            };
            cfg.model_config.num_threads = num_threads;
            cfg.model_config.provider = Some("cpu".to_owned());
            OfflineRecognizer::create(&cfg)
                .map(LoadedSherpaEngine::Offline)
                .ok_or_else(|| anyhow!("failed to initialize Qwen3-ASR ONNX recognizer"))
        }
        ResolvedModelFiles::StreamingTransducer {
            encoder,
            decoder,
            joiner,
            tokens,
        } => {
            let mut cfg = OnlineRecognizerConfig::default();
            cfg.model_config.transducer.encoder = Some(encoder.to_string_lossy().into_owned());
            cfg.model_config.transducer.decoder = Some(decoder.to_string_lossy().into_owned());
            cfg.model_config.transducer.joiner = Some(joiner.to_string_lossy().into_owned());
            cfg.model_config.tokens = Some(tokens.to_string_lossy().into_owned());
            cfg.model_config.num_threads = num_threads;
            cfg.model_config.provider = Some("cpu".to_owned());
            cfg.decoding_method = Some("greedy_search".to_owned());
            cfg.enable_endpoint = true;
            OnlineRecognizer::create(&cfg)
                .map(LoadedSherpaEngine::Online)
                .ok_or_else(|| anyhow!("failed to initialize Streaming Zipformer ONNX recognizer"))
        }
    }
}

/// Strips model control tags (e.g. `<|zh|>`, `<|NEUTRAL|>`) and normalizes whitespace.
#[must_use]
pub fn clean_transcript_text(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(start) = rest.find("<|") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        if let Some(end) = after.find("|>") {
            rest = &after[end + 2..];
        } else {
            out.push_str(&rest[start..]);
            rest = "";
            break;
        }
    }
    out.push_str(rest);
    out.trim().to_owned()
}

fn format_phrase_piece(text: &str, has_previous: bool) -> String {
    if !has_previous {
        return text.to_owned();
    }
    if text
        .chars()
        .next()
        .is_some_and(|c| c.is_ascii_alphanumeric())
    {
        format!(" {text}")
    } else {
        text.to_owned()
    }
}

/// Formats a [`SpeechError`] into a localized `(title, detail)` pair, translating
/// cryptic Linux PipeWire/ALSA `ENOENT` (`snd_pcm_hw_params` / `No such entity`) errors
/// into clear guidance when no active microphone source exists.
#[must_use]
pub fn describe_speech_error(
    err: &SpeechError,
    locale: crate::i18n::Locale,
) -> (&'static str, Option<String>) {
    use crate::i18n::tr;
    match err {
        SpeechError::PermissionDenied => (
            tr(
                locale,
                "Microphone permission denied",
                "未授予麦克风权限",
            ),
            Some(
                tr(
                    locale,
                    "Allow microphone & speech recognition access in System Settings.",
                    "请在系统设置中允许 QioQio 访问麦克风和语音识别。",
                )
                .to_owned(),
            ),
        ),
        SpeechError::NoInputDevice => (
            tr(locale, "No microphone detected", "未检测到可用的麦克风设备"),
            Some(
                tr(
                    locale,
                    "Connect or enable a microphone in system audio settings (over RDP, enable client mic redirection).",
                    "请检查系统音频设置中是否已接入并启用麦克风（远程桌面 RDP 需开启麦克风重定向）。",
                )
                .to_owned(),
            ),
        ),
        SpeechError::Unsupported => (
            tr(
                locale,
                "Speech recognition unavailable",
                "当前平台未配置可用的语音识别后端",
            ),
            None,
        ),
        SpeechError::Input(e) => {
            let raw = format!("{e:#}");
            if is_missing_linux_capture_device_error(&raw) {
                (
                    tr(locale, "No microphone detected", "未检测到可用的麦克风设备"),
                    Some(
                        tr(
                            locale,
                            "PipeWire/ALSA has no active capture device plugged in (over RDP, krdp does not expose a mic unless redirected).",
                            "系统音频服务（PipeWire/ALSA）当前没有已接入且可用的麦克风输入节点（如通过 RDP 远程连接，请接入宿主机麦克风或配置虚拟音频源）。",
                        )
                        .to_owned(),
                    ),
                )
            } else {
                (
                    tr(locale, "Audio capture error", "音频采集失败"),
                    Some(raw),
                )
            }
        }
        SpeechError::Recognizer(e) => (
            tr(locale, "Voice recognition error", "语音识别失败"),
            Some(format!("{e:#}")),
        ),
    }
}

fn is_missing_linux_capture_device_error(raw: &str) -> bool {
    let lower = raw.to_ascii_lowercase();
    (lower.contains("snd_pcm_hw_params") && lower.contains("no such file or directory"))
        || lower.contains("no target node available")
        || lower.contains("no such entity")
}

/// Formats `transcript` for insertion after `existing_prefix`, inserting a space only
/// when joining two ASCII/Latin words without existing whitespace.
#[must_use]
pub fn join_composer_transcript(existing_prefix: &str, transcript: &str) -> String {
    let cleaned = clean_transcript_text(transcript);
    if cleaned.is_empty() {
        return String::new();
    }
    let prev_char = existing_prefix.chars().last();
    let next_char = cleaned.chars().next();
    let needs_space = match (prev_char, next_char) {
        (Some(p), Some(n)) if !p.is_whitespace() => {
            p.is_ascii_alphanumeric() && n.is_ascii_alphanumeric()
        }
        _ => false,
    };
    if needs_space {
        format!(" {cleaned}")
    } else {
        cleaned
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_backend_routing_matrix() {
        assert_eq!(
            resolve_engine_pure(
                SpeechBackendKind::Auto,
                LocalSttModelId::SenseVoiceSmall,
                true,
                true
            ),
            EffectiveSpeechEngine::Local(LocalSttModelId::SenseVoiceSmall)
        );
        assert_eq!(
            resolve_engine_pure(
                SpeechBackendKind::Auto,
                LocalSttModelId::SenseVoiceSmall,
                false,
                true
            ),
            EffectiveSpeechEngine::System
        );
        assert_eq!(
            resolve_engine_pure(
                SpeechBackendKind::Auto,
                LocalSttModelId::SenseVoiceSmall,
                false,
                false
            ),
            EffectiveSpeechEngine::NeedsLocalModel(LocalSttModelId::SenseVoiceSmall)
        );
        assert_eq!(
            resolve_engine_pure(
                SpeechBackendKind::LocalSherpa,
                LocalSttModelId::Qwen3Asr06B,
                false,
                true
            ),
            EffectiveSpeechEngine::NeedsLocalModel(LocalSttModelId::Qwen3Asr06B)
        );
        assert_eq!(
            resolve_engine_pure(
                SpeechBackendKind::System,
                LocalSttModelId::SenseVoiceSmall,
                true,
                false
            ),
            EffectiveSpeechEngine::SystemUnavailable
        );
    }

    #[test]
    fn cleans_control_tokens_and_joins_bilingual_text() {
        assert_eq!(
            clean_transcript_text("<|zh|><|NEUTRAL|><|Speech|>  帮我修一下 Cargo.toml  "),
            "帮我修一下 Cargo.toml"
        );
        assert_eq!(join_composer_transcript("hello", "world"), " world");
        assert_eq!(join_composer_transcript("hello ", "world"), "world");
        assert_eq!(join_composer_transcript("帮我看看", "这个文件"), "这个文件");
        assert_eq!(join_composer_transcript("", "  test  "), "test");
    }

    #[test]
    fn maps_pipewire_alsa_enoent_to_no_microphone_guidance() {
        let err = SpeechError::input(anyhow!(
            "A backend-specific error has occurred: ALSA function 'snd_pcm_hw_params' failed with error 'No such file or directory (2)'"
        ));
        let (title, detail) = describe_speech_error(&err, crate::i18n::Locale::ZhCn);
        assert_eq!(title, "未检测到可用的麦克风设备");
        assert!(detail.as_deref().is_some_and(|d| d.contains("PipeWire/ALSA")));
    }
}
