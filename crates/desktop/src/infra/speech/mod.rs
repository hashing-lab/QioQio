//! Local offline (`sherpa-onnx`) + platform system speech-to-text infrastructure.

pub mod catalog;
pub mod downloader;
pub mod recognizer;

pub use catalog::{
    LocalSttModelSpec, ResolvedModelFiles, SILERO_VAD_FILENAME, delete_installed_model,
    installed_model_bytes, is_model_installed, model_install_dir, model_spec, resolve_model_files,
    silero_vad_path,
};
pub use downloader::download_and_install_model;
pub use recognizer::{
    DispatchSpeechRecognizer, EffectiveSpeechEngine, SpeechSettingsHandle, clean_transcript_text,
    describe_speech_error, join_composer_transcript,
};
