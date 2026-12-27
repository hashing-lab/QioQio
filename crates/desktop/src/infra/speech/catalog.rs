//! Curated catalog and filesystem resolver for local `sherpa-onnx` STT models.

use std::fs;
use std::path::{Path, PathBuf};

use crate::domain::LocalSttModelId;

const ASR_MODELS_BASE_URL: &str =
    "https://github.com/k2-fsa/sherpa-onnx/releases/download/asr-models";

pub const SILERO_VAD_FILENAME: &str = "silero_vad.onnx";
pub const SILERO_VAD_URL: &str =
    "https://github.com/k2-fsa/sherpa-onnx/releases/download/asr-models/silero_vad.onnx";

/// Download specification for a curated local STT model.
#[derive(Clone, Copy, Debug)]
pub struct LocalSttModelSpec {
    pub id: LocalSttModelId,
    pub archive_filename: &'static str,
    pub expected_bytes: u64,
    pub needs_vad: bool,
}

impl LocalSttModelSpec {
    #[must_use]
    pub fn download_url(&self) -> String {
        format!("{ASR_MODELS_BASE_URL}/{}", self.archive_filename)
    }
}

#[must_use]
pub const fn model_spec(id: LocalSttModelId) -> LocalSttModelSpec {
    match id {
        LocalSttModelId::SenseVoiceSmall => LocalSttModelSpec {
            id,
            archive_filename: "sherpa-onnx-sense-voice-zh-en-ja-ko-yue-int8-2025-09-09.tar.bz2",
            expected_bytes: 165_783_878,
            needs_vad: true,
        },
        LocalSttModelId::StreamingZipformerZhEn => LocalSttModelSpec {
            id,
            archive_filename: "sherpa-onnx-streaming-zipformer-bilingual-zh-en-2023-02-20-mobile.tar.bz2",
            expected_bytes: 346_965_352,
            needs_vad: false,
        },
        LocalSttModelId::FireRedAsr2Ctc => LocalSttModelSpec {
            id,
            archive_filename: "sherpa-onnx-fire-red-asr2-ctc-zh_en-int8-2026-02-25.tar.bz2",
            expected_bytes: 520_516_278,
            needs_vad: true,
        },
        LocalSttModelId::Qwen3Asr06B => LocalSttModelSpec {
            id,
            archive_filename: "sherpa-onnx-qwen3-asr-0.6B-int8-2026-03-25.tar.bz2",
            expected_bytes: 878_702_423,
            needs_vad: true,
        },
    }
}

/// Canonical installation directory for a model under `models_root`.
#[must_use]
pub fn model_install_dir(models_root: &Path, id: LocalSttModelId) -> PathBuf {
    models_root.join(id.slug())
}

/// Optional Silero VAD file path shared by offline models under `models_root`.
#[must_use]
pub fn silero_vad_path(models_root: &Path) -> Option<PathBuf> {
    let candidate = models_root.join(SILERO_VAD_FILENAME);
    candidate.is_file().then_some(candidate)
}

/// Resolved ONNX model artifacts required to instantiate a `sherpa-onnx` recognizer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ResolvedModelFiles {
    SenseVoice {
        model: PathBuf,
        tokens: PathBuf,
    },
    StreamingTransducer {
        encoder: PathBuf,
        decoder: PathBuf,
        joiner: PathBuf,
        tokens: PathBuf,
    },
    FireRedAsrCtc {
        model: PathBuf,
        tokens: PathBuf,
    },
    Qwen3Asr {
        conv_frontend: PathBuf,
        encoder: PathBuf,
        decoder: PathBuf,
        tokenizer: PathBuf,
    },
}

/// Inspects `models_root/<slug>` (and a single nested archive subdirectory if present)
/// to resolve the model's required ONNX files.
#[must_use]
pub fn resolve_model_files(models_root: &Path, id: LocalSttModelId) -> Option<ResolvedModelFiles> {
    let base = model_install_dir(models_root, id);
    if !base.is_dir() {
        return None;
    }
    let dir = effective_model_dir(&base);
    match id {
        LocalSttModelId::SenseVoiceSmall => {
            let model = find_file_by_candidates(&dir, &["model.int8.onnx", "model.onnx"])?;
            let tokens = find_file_by_candidates(&dir, &["tokens.txt"])?;
            Some(ResolvedModelFiles::SenseVoice { model, tokens })
        }
        LocalSttModelId::StreamingZipformerZhEn => {
            let encoder = find_file_matching(&dir, "encoder", ".int8.onnx")
                .or_else(|| find_file_matching(&dir, "encoder", ".onnx"))?;
            let decoder = find_file_matching(&dir, "decoder", ".int8.onnx")
                .or_else(|| find_file_matching(&dir, "decoder", ".onnx"))?;
            let joiner = find_file_matching(&dir, "joiner", ".int8.onnx")
                .or_else(|| find_file_matching(&dir, "joiner", ".onnx"))?;
            let tokens = find_file_by_candidates(&dir, &["tokens.txt"])?;
            Some(ResolvedModelFiles::StreamingTransducer {
                encoder,
                decoder,
                joiner,
                tokens,
            })
        }
        LocalSttModelId::FireRedAsr2Ctc => {
            let model = find_file_by_candidates(&dir, &["model.int8.onnx", "model.onnx"])?;
            let tokens = find_file_by_candidates(&dir, &["tokens.txt"])?;
            Some(ResolvedModelFiles::FireRedAsrCtc { model, tokens })
        }
        LocalSttModelId::Qwen3Asr06B => {
            let conv_frontend =
                find_file_by_candidates(&dir, &["conv_frontend.onnx", "conv_frontend.int8.onnx"])?;
            let encoder = find_file_by_candidates(&dir, &["encoder.int8.onnx", "encoder.onnx"])?;
            let decoder = find_file_by_candidates(&dir, &["decoder.int8.onnx", "decoder.onnx"])?;
            let tokenizer = dir.join("tokenizer");
            if !tokenizer.is_dir() {
                return None;
            }
            Some(ResolvedModelFiles::Qwen3Asr {
                conv_frontend,
                encoder,
                decoder,
                tokenizer,
            })
        }
    }
}

#[must_use]
pub fn is_model_installed(models_root: &Path, id: LocalSttModelId) -> bool {
    resolve_model_files(models_root, id).is_some()
}

/// Computes total on-disk bytes for an installed model directory (0 when absent).
#[must_use]
pub fn installed_model_bytes(models_root: &Path, id: LocalSttModelId) -> u64 {
    let dir = model_install_dir(models_root, id);
    if !dir.is_dir() {
        return 0;
    }
    dir_size_recursive(&dir)
}

/// Removes an installed model directory safely.
pub fn delete_installed_model(models_root: &Path, id: LocalSttModelId) -> std::io::Result<()> {
    let dir = model_install_dir(models_root, id);
    if dir.exists() {
        fs::remove_dir_all(&dir)?;
    }
    Ok(())
}

fn effective_model_dir(base: &Path) -> PathBuf {
    let Ok(entries) = fs::read_dir(base) else {
        return base.to_path_buf();
    };
    let mut subdirs = Vec::new();
    let mut has_files = false;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            subdirs.push(path);
        } else if path.is_file() {
            has_files = true;
        }
    }
    if !has_files && subdirs.len() == 1 {
        subdirs.remove(0)
    } else {
        base.to_path_buf()
    }
}

fn find_file_by_candidates(dir: &Path, names: &[&str]) -> Option<PathBuf> {
    for name in names {
        let p = dir.join(name);
        if p.is_file() {
            return Some(p);
        }
    }
    None
}

fn find_file_matching(dir: &Path, prefix: &str, suffix: &str) -> Option<PathBuf> {
    let entries = fs::read_dir(dir).ok()?;
    let mut matches: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.is_file()
                && p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.starts_with(prefix) && n.ends_with(suffix))
        })
        .collect();
    matches.sort();
    matches.into_iter().next()
}

fn dir_size_recursive(dir: &Path) -> u64 {
    let Ok(entries) = fs::read_dir(dir) else {
        return 0;
    };
    let mut total = 0u64;
    for entry in entries.flatten() {
        let path = entry.path();
        if let Ok(meta) = fs::symlink_metadata(&path) {
            if meta.is_file() {
                total = total.saturating_add(meta.len());
            } else if meta.is_dir() {
                total = total.saturating_add(dir_size_recursive(&path));
            }
        }
    }
    total
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_flat_and_nested_sense_voice_dirs() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tmp.path();
        assert!(!is_model_installed(root, LocalSttModelId::SenseVoiceSmall));

        let nested = model_install_dir(root, LocalSttModelId::SenseVoiceSmall)
            .join("sherpa-onnx-sense-voice-zh-en-ja-ko-yue-int8-2025-09-09");
        fs::create_dir_all(&nested).unwrap();
        fs::write(nested.join("model.int8.onnx"), b"onnx").unwrap();
        fs::write(nested.join("tokens.txt"), b"tokens").unwrap();

        let resolved = resolve_model_files(root, LocalSttModelId::SenseVoiceSmall)
            .expect("should resolve nested sensevoice");
        assert!(matches!(resolved, ResolvedModelFiles::SenseVoice { .. }));
        assert_eq!(installed_model_bytes(root, LocalSttModelId::SenseVoiceSmall), 10);

        delete_installed_model(root, LocalSttModelId::SenseVoiceSmall).unwrap();
        assert!(!is_model_installed(root, LocalSttModelId::SenseVoiceSmall));
    }

    #[test]
    fn resolves_streaming_zipformer_and_qwen3_models() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tmp.path();

        let zip_dir = model_install_dir(root, LocalSttModelId::StreamingZipformerZhEn);
        fs::create_dir_all(&zip_dir).unwrap();
        fs::write(zip_dir.join("encoder-epoch-99-avg-1.int8.onnx"), b"e").unwrap();
        fs::write(zip_dir.join("decoder-epoch-99-avg-1.onnx"), b"d").unwrap();
        fs::write(zip_dir.join("joiner-epoch-99-avg-1.int8.onnx"), b"j").unwrap();
        fs::write(zip_dir.join("tokens.txt"), b"t").unwrap();
        assert!(matches!(
            resolve_model_files(root, LocalSttModelId::StreamingZipformerZhEn),
            Some(ResolvedModelFiles::StreamingTransducer { .. })
        ));

        let qwen_dir = model_install_dir(root, LocalSttModelId::Qwen3Asr06B);
        fs::create_dir_all(qwen_dir.join("tokenizer")).unwrap();
        fs::write(qwen_dir.join("conv_frontend.onnx"), b"c").unwrap();
        fs::write(qwen_dir.join("encoder.int8.onnx"), b"e").unwrap();
        fs::write(qwen_dir.join("decoder.int8.onnx"), b"d").unwrap();
        assert!(matches!(
            resolve_model_files(root, LocalSttModelId::Qwen3Asr06B),
            Some(ResolvedModelFiles::Qwen3Asr { .. })
        ));
    }
}
