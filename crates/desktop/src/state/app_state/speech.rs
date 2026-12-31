//! Reactive speech-to-text state, settings persistence, and model download lifecycle.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use gpui_kit::Context;

use crate::domain::{
    LocalSttModelId, SpeechBackendKind, SpeechDownloadPhase, SpeechDownloadProgress,
    SpeechLanguage, ToastLevel,
};
use crate::i18n::{Locale, tr};
use crate::infra::speech::{delete_installed_model, download_and_install_model};

use super::{AppState, DesktopStore};

impl DesktopStore {
    /// Pushes current `config.speech` into the shared recognizer handle and saves `desktop.toml`.
    pub fn sync_speech_settings(&mut self) {
        self.config.speech.sanitize();
        if let Ok(mut guard) = self.speech_settings_handle.write() {
            *guard = self.config.speech.clone();
        }
        let _ = self.config.save(&self.config_path);
    }

    pub fn set_speech_backend(&mut self, backend: SpeechBackendKind) {
        self.config.speech.backend = backend;
        self.sync_speech_settings();
    }

    pub fn set_speech_model(&mut self, model: LocalSttModelId) {
        self.config.speech.model = model;
        self.sync_speech_settings();
    }

    pub fn set_speech_language(&mut self, language: SpeechLanguage) {
        self.config.speech.language = language;
        self.sync_speech_settings();
    }

    pub fn set_speech_custom_model_dir(&mut self, dir: Option<String>) {
        self.config.speech.custom_model_dir = dir;
        self.speech_recognizer.invalidate_cache();
        self.speech_model_revision = self.speech_model_revision.wrapping_add(1);
        self.sync_speech_settings();
    }

    pub fn delete_speech_model(&mut self, model: LocalSttModelId) {
        let root = self.config.speech.models_root_dir();
        let locale = self.active_locale();
        match delete_installed_model(&root, model) {
            Ok(()) => {
                self.speech_recognizer.invalidate_cache();
                self.speech_model_revision = self.speech_model_revision.wrapping_add(1);
                if self
                    .speech_download
                    .as_ref()
                    .is_some_and(|d| d.model == model)
                {
                    self.speech_download = None;
                }
                self.push_toast(
                    ToastLevel::Info,
                    match locale {
                        Locale::EnUs => format!("Removed local model {}", model.short_badge()),
                        Locale::ZhCn => format!("已删除本地语音模型 {}", model.short_badge()),
                    },
                    None,
                );
            }
            Err(err) => {
                self.push_toast(
                    ToastLevel::Error,
                    tr(
                        locale,
                        "Failed to remove speech model",
                        "删除本地语音模型失败",
                    ),
                    Some(err.to_string()),
                );
            }
        }
    }

    pub fn cancel_speech_model_download(&mut self) {
        if let Some(flag) = self.speech_download_cancel.take() {
            flag.store(true, Ordering::Relaxed);
        }
        self.speech_download = None;
    }

    #[must_use]
    pub fn is_speech_download_active(&self) -> bool {
        self.speech_download.as_ref().is_some_and(|d| {
            matches!(
                d.phase,
                SpeechDownloadPhase::Downloading | SpeechDownloadPhase::Extracting
            )
        })
    }
}

impl AppState {
    /// Starts streaming download + `.tar.bz2` extraction for `model` into the local STT model dir.
    pub fn start_speech_model_download(
        &mut self,
        model: LocalSttModelId,
        cx: &mut Context<Self>,
    ) {
        if self.store.is_speech_download_active() {
            return;
        }
        let models_root = self.store.config.speech.models_root_dir();
        let rt = self.store.runtime.clone();
        let locale = self.store.active_locale();
        let cancel = Arc::new(AtomicBool::new(false));
        self.store.speech_download_cancel = Some(cancel.clone());
        self.store.speech_download = Some(SpeechDownloadProgress {
            model,
            bytes_downloaded: 0,
            total_bytes: Some(crate::infra::speech::model_spec(model).expected_bytes),
            phase: SpeechDownloadPhase::Downloading,
            error: None,
        });
        cx.notify();

        enum DownloadMsg {
            Progress(SpeechDownloadProgress),
            Done(Result<(), String>),
        }

        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<DownloadMsg>();
        let tx_progress = tx.clone();
        let cancel_worker = cancel.clone();
        rt.spawn(async move {
            let res = download_and_install_model(
                models_root,
                model,
                cancel_worker,
                move |progress| {
                    let _ = tx_progress.send(DownloadMsg::Progress(progress));
                },
            )
            .await
            .map_err(|err| format!("{err:#}"));
            let _ = tx.send(DownloadMsg::Done(res));
        });

        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            while let Some(msg) = rx.recv().await {
                let alive = weak.update(cx, |this, cx| {
                    let is_current_download = this
                        .store
                        .speech_download_cancel
                        .as_ref()
                        .is_some_and(|cur| Arc::ptr_eq(cur, &cancel));
                    if !is_current_download {
                        return;
                    }
                    match msg {
                        DownloadMsg::Progress(progress) => {
                            this.store.speech_download = Some(progress);
                            cx.notify();
                        }
                        DownloadMsg::Done(Ok(())) => {
                            this.store.speech_download_cancel = None;
                            this.store.speech_download = None;
                            this.store.config.speech.model = model;
                            this.store.speech_recognizer.invalidate_cache();
                            this.store.speech_model_revision =
                                this.store.speech_model_revision.wrapping_add(1);
                            this.store.sync_speech_settings();
                            this.store.speech_popover_open = false;
                            this.store.push_toast(
                                ToastLevel::Success,
                                match locale {
                                    Locale::EnUs => {
                                        format!(
                                            "{} ready — click the mic to speak",
                                            model.short_badge()
                                        )
                                    }
                                    Locale::ZhCn => {
                                        format!(
                                            "{} 已就绪，点击麦克风即可开始说话",
                                            model.short_badge()
                                        )
                                    }
                                },
                                None,
                            );
                            cx.notify();
                        }
                        DownloadMsg::Done(Err(err)) => {
                            let was_cancelled = cancel.load(Ordering::Relaxed);
                            this.store.speech_download_cancel = None;
                            if was_cancelled {
                                this.store.speech_download = None;
                            } else {
                                this.store.speech_download = Some(SpeechDownloadProgress {
                                    model,
                                    bytes_downloaded: 0,
                                    total_bytes: None,
                                    phase: SpeechDownloadPhase::Failed,
                                    error: Some(err.clone()),
                                });
                                this.store.push_toast(
                                    ToastLevel::Error,
                                    tr(
                                        locale,
                                        "Speech model download failed",
                                        "语音模型下载失败",
                                    ),
                                    Some(err),
                                );
                            }
                            cx.notify();
                        }
                    }
                });
                if alive.is_err() {
                    break;
                }
            }
        })
        .detach();
    }
}
