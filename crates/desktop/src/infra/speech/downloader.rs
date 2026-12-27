//! Pure-Rust streaming downloader and `.tar.bz2` extractor for local `sherpa-onnx` STT models.

use std::fs::{self, File};
use std::io::Write as _;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, anyhow, bail};
use bzip2::read::BzDecoder;
use futures_util::StreamExt as _;
use tar::Archive;

use crate::domain::{LocalSttModelId, SpeechDownloadPhase, SpeechDownloadProgress};

use super::catalog::{
    SILERO_VAD_FILENAME, SILERO_VAD_URL, is_model_installed, model_install_dir, model_spec,
    silero_vad_path,
};

/// Downloads and unpacks `model_id` into `models_root/<slug>`, reporting progress via `on_progress`.
/// For offline models, also fetches `silero_vad.onnx` (~644 KB) on a best-effort basis.
pub async fn download_and_install_model<F>(
    models_root: PathBuf,
    model_id: LocalSttModelId,
    cancel: Arc<AtomicBool>,
    mut on_progress: F,
) -> Result<()>
where
    F: FnMut(SpeechDownloadProgress) + Send + 'static,
{
    let spec = model_spec(model_id);
    fs::create_dir_all(&models_root)
        .with_context(|| format!("create STT models directory {}", models_root.display()))?;

    let tmp_archive = models_root.join(format!(".{}.part", spec.archive_filename));
    let _ = fs::remove_file(&tmp_archive);

    let url = spec.download_url();
    on_progress(SpeechDownloadProgress {
        model: model_id,
        bytes_downloaded: 0,
        total_bytes: Some(spec.expected_bytes),
        phase: SpeechDownloadPhase::Downloading,
        error: None,
    });

    let client = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(20))
        .user_agent("qioqio-desktop")
        .build()
        .context("build reqwest client for STT model download")?;

    let download_res = stream_url_to_file(
        &client,
        &url,
        &tmp_archive,
        model_id,
        Some(spec.expected_bytes),
        &cancel,
        &mut on_progress,
    )
    .await;

    if let Err(err) = download_res {
        let _ = fs::remove_file(&tmp_archive);
        return Err(err);
    }

    if cancel.load(Ordering::Relaxed) {
        let _ = fs::remove_file(&tmp_archive);
        bail!("download cancelled");
    }

    on_progress(SpeechDownloadProgress {
        model: model_id,
        bytes_downloaded: spec.expected_bytes,
        total_bytes: Some(spec.expected_bytes),
        phase: SpeechDownloadPhase::Extracting,
        error: None,
    });

    let root_for_unpack = models_root.clone();
    let archive_for_unpack = tmp_archive.clone();
    let cancel_for_unpack = cancel.clone();
    let unpack_res = tokio::task::spawn_blocking(move || {
        extract_tar_bz2_safely(
            &archive_for_unpack,
            &root_for_unpack,
            model_id,
            &cancel_for_unpack,
        )
    })
    .await
    .map_err(|e| anyhow!("extract task panicked: {e}"))?;

    let _ = fs::remove_file(&tmp_archive);
    unpack_res?;

    if !is_model_installed(&models_root, model_id) {
        bail!(
            "downloaded archive for {} did not contain the expected ONNX files",
            model_id.slug()
        );
    }

    // Best-effort fetch of compact Silero VAD (~644 KB) for offline pause-chunking.
    if spec.needs_vad && silero_vad_path(&models_root).is_none() && !cancel.load(Ordering::Relaxed)
    {
        let vad_part = models_root.join(format!(".{SILERO_VAD_FILENAME}.part"));
        let vad_dest = models_root.join(SILERO_VAD_FILENAME);
        let mut noop = |_: SpeechDownloadProgress| {};
        if stream_url_to_file(
            &client,
            SILERO_VAD_URL,
            &vad_part,
            model_id,
            None,
            &cancel,
            &mut noop,
        )
        .await
        .is_ok()
        {
            let _ = fs::rename(&vad_part, &vad_dest);
        } else {
            let _ = fs::remove_file(&vad_part);
        }
    }

    on_progress(SpeechDownloadProgress {
        model: model_id,
        bytes_downloaded: spec.expected_bytes,
        total_bytes: Some(spec.expected_bytes),
        phase: SpeechDownloadPhase::Ready,
        error: None,
    });
    Ok(())
}

async fn stream_url_to_file<F>(
    client: &reqwest::Client,
    url: &str,
    dest_path: &Path,
    model_id: LocalSttModelId,
    fallback_total: Option<u64>,
    cancel: &AtomicBool,
    on_progress: &mut F,
) -> Result<()>
where
    F: FnMut(SpeechDownloadProgress),
{
    let response = client
        .get(url)
        .send()
        .await
        .with_context(|| format!("request failed: {url}"))?;
    if !response.status().is_success() {
        bail!("HTTP {} while downloading {}", response.status(), url);
    }
    let total_bytes = response.content_length().or(fallback_total);

    let mut file =
        File::create(dest_path).with_context(|| format!("create {}", dest_path.display()))?;
    let mut stream = response.bytes_stream();
    let mut downloaded = 0u64;
    let mut last_emit = Instant::now();

    while let Some(chunk) = stream.next().await {
        if cancel.load(Ordering::Relaxed) {
            bail!("download cancelled");
        }
        let bytes = chunk.context("read download stream chunk")?;
        file.write_all(&bytes)
            .with_context(|| format!("write {}", dest_path.display()))?;
        downloaded = downloaded.saturating_add(bytes.len() as u64);

        if last_emit.elapsed() >= Duration::from_millis(120) {
            last_emit = Instant::now();
            on_progress(SpeechDownloadProgress {
                model: model_id,
                bytes_downloaded: downloaded,
                total_bytes,
                phase: SpeechDownloadPhase::Downloading,
                error: None,
            });
        }
    }
    file.flush()
        .with_context(|| format!("flush {}", dest_path.display()))?;
    on_progress(SpeechDownloadProgress {
        model: model_id,
        bytes_downloaded: downloaded,
        total_bytes,
        phase: SpeechDownloadPhase::Downloading,
        error: None,
    });
    Ok(())
}

/// Extracts a `.tar.bz2` archive into a staging directory rejecting path traversal and symlinks,
/// then atomically replaces `models_root/<slug>`.
pub(crate) fn extract_tar_bz2_safely(
    archive_path: &Path,
    models_root: &Path,
    model_id: LocalSttModelId,
    cancel: &AtomicBool,
) -> Result<()> {
    let staging = models_root.join(format!(".{}.staging", model_id.slug()));
    if staging.exists() {
        let _ = fs::remove_dir_all(&staging);
    }
    fs::create_dir_all(&staging)
        .with_context(|| format!("create staging dir {}", staging.display()))?;

    let unpack_res: Result<()> = (|| {
        let file = File::open(archive_path)
            .with_context(|| format!("open archive {}", archive_path.display()))?;
        let decoder = BzDecoder::new(file);
        let mut archive = Archive::new(decoder);

        for entry in archive.entries().context("read tar entries")? {
            if cancel.load(Ordering::Relaxed) {
                bail!("download cancelled");
            }
            let mut entry = entry.context("read tar entry")?;
            let entry_type = entry.header().entry_type();
            if entry_type.is_symlink() || entry_type.is_hard_link() {
                continue;
            }
            let rel_path = entry.path().context("read tar entry path")?.into_owned();
            let safe_rel = sanitize_relative_path(&rel_path)?;
            if safe_rel.as_os_str().is_empty() {
                continue;
            }
            let out_path = staging.join(&safe_rel);
            if entry_type.is_dir() {
                fs::create_dir_all(&out_path)?;
            } else if entry_type.is_file() {
                if let Some(parent) = out_path.parent() {
                    fs::create_dir_all(parent)?;
                }
                let mut out_file = File::create(&out_path)?;
                std::io::copy(&mut entry, &mut out_file)?;
            }
        }
        Ok(())
    })();

    if let Err(err) = unpack_res {
        let _ = fs::remove_dir_all(&staging);
        return Err(err);
    }

    let final_dir = model_install_dir(models_root, model_id);
    if final_dir.exists() {
        fs::remove_dir_all(&final_dir)
            .with_context(|| format!("remove previous {}", final_dir.display()))?;
    }
    fs::rename(&staging, &final_dir).with_context(|| {
        format!(
            "promote staging {} -> {}",
            staging.display(),
            final_dir.display()
        )
    })?;
    Ok(())
}

pub(crate) fn sanitize_relative_path(path: &Path) -> Result<PathBuf> {
    let mut clean = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::Normal(part) => clean.push(part),
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                bail!("unsafe path component in STT archive: {}", path.display());
            }
        }
    }
    Ok(clean)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_path_traversal_in_archive_entries() {
        assert!(sanitize_relative_path(Path::new("../escape.onnx")).is_err());
        assert!(sanitize_relative_path(Path::new("/etc/passwd")).is_err());
        assert_eq!(
            sanitize_relative_path(Path::new("./model_dir/model.int8.onnx")).unwrap(),
            PathBuf::from("model_dir/model.int8.onnx")
        );
    }

    #[test]
    fn extracts_valid_tar_bz2_into_model_dir() {
        let tmp = tempfile::tempdir().unwrap();
        let archive_path = tmp.path().join("test.tar.bz2");
        {
            let file = File::create(&archive_path).unwrap();
            let enc = bzip2::write::BzEncoder::new(file, bzip2::Compression::fast());
            let mut builder = tar::Builder::new(enc);
            let mut hdr = tar::Header::new_gnu();
            let body = b"dummy-onnx";
            hdr.set_size(body.len() as u64);
            hdr.set_mode(0o644);
            hdr.set_cksum();
            builder
                .append_data(&mut hdr, "pkg/model.int8.onnx", &body[..])
                .unwrap();

            let mut hdr2 = tar::Header::new_gnu();
            let tok = b"a 0\n";
            hdr2.set_size(tok.len() as u64);
            hdr2.set_mode(0o644);
            hdr2.set_cksum();
            builder
                .append_data(&mut hdr2, "pkg/tokens.txt", &tok[..])
                .unwrap();
            builder.into_inner().unwrap().finish().unwrap();
        }

        let models_root = tmp.path().join("stt");
        fs::create_dir_all(&models_root).unwrap();
        let cancel = AtomicBool::new(false);
        extract_tar_bz2_safely(
            &archive_path,
            &models_root,
            LocalSttModelId::SenseVoiceSmall,
            &cancel,
        )
        .unwrap();
        assert!(is_model_installed(&models_root, LocalSttModelId::SenseVoiceSmall));
    }
}
