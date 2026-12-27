//! Speech-to-text (STT) domain types for composer voice input and Settings.

use serde::{Deserialize, Serialize};

use crate::i18n::{Locale, tr};

/// Selected speech recognition backend.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SpeechBackendKind {
    /// Prefer an installed local `sherpa-onnx` model; on macOS/Windows fall back
    /// to the OS speech recognizer when no local model is installed yet.
    #[default]
    Auto,
    /// Always use the local offline `sherpa-onnx` engine.
    LocalSherpa,
    /// Always use the OS-provided speech recognizer (macOS `SFSpeechRecognizer` / Windows WinRT).
    System,
}

impl SpeechBackendKind {
    #[must_use]
    pub const fn supports_system_on_this_platform() -> bool {
        cfg!(any(target_os = "macos", target_os = "windows"))
    }

    #[must_use]
    pub fn label(self, locale: Locale) -> &'static str {
        match self {
            Self::Auto => tr(locale, "Auto", "自动"),
            Self::LocalSherpa => tr(locale, "Local (sherpa-onnx)", "本地离线"),
            Self::System => tr(locale, "System", "系统自带"),
        }
    }
}

/// Curated local `sherpa-onnx` speech-to-text models downloadable on demand.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LocalSttModelId {
    /// Alibaba FunAudioLLM SenseVoice-Small int8 (zh/en/ja/ko/yue, auto punctuation + ITN, ~158 MB).
    #[default]
    SenseVoiceSmall,
    /// Bilingual Chinese-English Streaming Zipformer (real-time partial output, ~331 MB).
    StreamingZipformerZhEn,
    /// FireRedASR2 CTC int8 bilingual Chinese-English (~496 MB).
    FireRedAsr2Ctc,
    /// Qwen3-ASR 0.6B int8 LLM-backed multilingual/code-switching (~838 MB).
    Qwen3Asr06B,
}

impl LocalSttModelId {
    pub const ALL: [Self; 4] = [
        Self::SenseVoiceSmall,
        Self::StreamingZipformerZhEn,
        Self::FireRedAsr2Ctc,
        Self::Qwen3Asr06B,
    ];

    #[must_use]
    pub const fn slug(self) -> &'static str {
        match self {
            Self::SenseVoiceSmall => "sense-voice-small-int8",
            Self::StreamingZipformerZhEn => "streaming-zipformer-zh-en",
            Self::FireRedAsr2Ctc => "firered-asr2-ctc-int8",
            Self::Qwen3Asr06B => "qwen3-asr-0.6b-int8",
        }
    }

    #[must_use]
    pub const fn short_badge(self) -> &'static str {
        match self {
            Self::SenseVoiceSmall => "SenseVoice",
            Self::StreamingZipformerZhEn => "Zipformer",
            Self::FireRedAsr2Ctc => "FireRedASR2",
            Self::Qwen3Asr06B => "Qwen3-ASR",
        }
    }

    #[must_use]
    pub const fn is_streaming(self) -> bool {
        matches!(self, Self::StreamingZipformerZhEn)
    }

    #[must_use]
    pub const fn approx_size_label(self) -> &'static str {
        match self {
            Self::SenseVoiceSmall => "~158 MB",
            Self::StreamingZipformerZhEn => "~331 MB",
            Self::FireRedAsr2Ctc => "~496 MB",
            Self::Qwen3Asr06B => "~838 MB",
        }
    }

    #[must_use]
    pub fn display_name(self, locale: Locale) -> &'static str {
        match self {
            Self::SenseVoiceSmall => {
                tr(locale, "SenseVoice-Small (Recommended)", "SenseVoice-Small（推荐）")
            }
            Self::StreamingZipformerZhEn => tr(
                locale,
                "Streaming Zipformer (Live ZH/EN)",
                "Streaming Zipformer（实时流式）",
            ),
            Self::FireRedAsr2Ctc => {
                tr(locale, "FireRedASR2 CTC (High Accuracy)", "FireRedASR2 CTC（高精度）")
            }
            Self::Qwen3Asr06B => tr(
                locale,
                "Qwen3-ASR 0.6B (Code & Terms)",
                "Qwen3-ASR 0.6B（代码术语强）",
            ),
        }
    }

    #[must_use]
    pub fn description(self, locale: Locale) -> &'static str {
        match self {
            Self::SenseVoiceSmall => tr(
                locale,
                "Fast CPU inference, auto punctuation, great ZH/EN code-switching.",
                "纯 CPU 毫秒级出字，自带标点与数字规整，中英混说均衡首选。",
            ),
            Self::StreamingZipformerZhEn => tr(
                locale,
                "True streaming bilingual model showing words live while you speak.",
                "真流式中英双语模型，边说边实时出字。",
            ),
            Self::FireRedAsr2Ctc => tr(
                locale,
                "High-accuracy bilingual ZH/EN model for accented or noisy speech.",
                "高精度中英双语模型，抗口音与复杂口语更稳。",
            ),
            Self::Qwen3Asr06B => tr(
                locale,
                "LLM-backed ASR with strong code-switching and technical term recognition.",
                "大模型解码架构，对编程英文术语与中英混说理解最强。",
            ),
        }
    }
}

/// Preferred recognition language hint.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SpeechLanguage {
    #[default]
    Auto,
    Zh,
    En,
}

impl SpeechLanguage {
    #[must_use]
    pub const fn sense_voice_code(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Zh => "zh",
            Self::En => "en",
        }
    }

    #[must_use]
    pub const fn system_locale_tag(self) -> Option<&'static str> {
        match self {
            Self::Auto => None,
            Self::Zh => Some("zh-CN"),
            Self::En => Some("en-US"),
        }
    }

    #[must_use]
    pub fn label(self, locale: Locale) -> &'static str {
        match self {
            Self::Auto => tr(locale, "Auto", "自动"),
            Self::Zh => tr(locale, "Chinese", "中文"),
            Self::En => "English",
        }
    }
}

/// Lifecycle phase of an in-flight local STT model download.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SpeechDownloadPhase {
    Downloading,
    Extracting,
    Ready,
    Failed,
}

/// Live UI-facing progress snapshot for downloading a local STT model.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SpeechDownloadProgress {
    pub model: LocalSttModelId,
    pub bytes_downloaded: u64,
    pub total_bytes: Option<u64>,
    pub phase: SpeechDownloadPhase,
    pub error: Option<String>,
}

impl SpeechDownloadProgress {
    #[must_use]
    pub fn fraction(&self) -> Option<f32> {
        let total = self.total_bytes.filter(|&t| t > 0)?;
        Some((self.bytes_downloaded as f64 / total as f64).clamp(0.0, 1.0) as f32)
    }

    #[must_use]
    pub fn formatted_size(&self) -> String {
        let dl_mb = self.bytes_downloaded as f64 / (1024.0 * 1024.0);
        match self.total_bytes.filter(|&t| t > 0) {
            Some(total) => {
                let tot_mb = total as f64 / (1024.0 * 1024.0);
                format!("{dl_mb:.1} / {tot_mb:.0} MB")
            }
            None => format!("{dl_mb:.1} MB"),
        }
    }
}
