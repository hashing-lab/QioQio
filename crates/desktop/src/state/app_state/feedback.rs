//! User feedback modal state, screenshot/local-file attachment management (up to 10 items),
//! desktop screenshot capture helper, and local JSON archive submission pipeline.

use std::path::{Path, PathBuf};
use std::time::Duration;

use chrono::Utc;
use uuid::Uuid;

use super::*;

/// Maximum number of screenshots / image attachments allowed per feedback submission.
pub const FEEDBACK_MAX_ATTACHMENTS: usize = 10;

const DESKTOP_CAPTURE_TIMEOUT_SECS: u64 = 15;

/// Minimal valid opaque 4x4 PNG used ONLY by headless UI tests (`mock_feedback_capture = true`)
/// so automated tests verify capture -> thumbnail -> lightbox -> submit offline with zero OS tools.
const MOCK_CAPTURE_PNG: &[u8] = &[
    0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44,
    0x52, 0x00, 0x00, 0x00, 0x04, 0x00, 0x00, 0x00, 0x04, 0x08, 0x06, 0x00, 0x00, 0x00, 0xA9,
    0xF1, 0x9E, 0x7E, 0x00, 0x00, 0x00, 0x15, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9C, 0x63, 0x34,
    0xCA, 0x5D, 0xF0, 0x9F, 0x01, 0x09, 0x30, 0x31, 0xA0, 0x01, 0xC2, 0x02, 0x00, 0x92, 0xE4,
    0x02, 0x46, 0xFA, 0xC0, 0xFC, 0x1B, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE,
    0x42, 0x60, 0x82,
];

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FeedbackCategory {
    #[default]
    Bug,
    Feature,
    UxPolish,
    Other,
}

impl FeedbackCategory {
    pub const ALL: [Self; 4] = [Self::Bug, Self::Feature, Self::UxPolish, Self::Other];

    #[must_use]
    pub fn id_slug(self) -> &'static str {
        match self {
            Self::Bug => "bug",
            Self::Feature => "feature",
            Self::UxPolish => "ux",
            Self::Other => "other",
        }
    }

    #[must_use]
    pub fn label(self, locale: Locale) -> &'static str {
        match (self, locale) {
            (Self::Bug, Locale::EnUs) => "Bug Report",
            (Self::Bug, Locale::ZhCn) => "问题报告",
            (Self::Feature, Locale::EnUs) => "Feature Idea",
            (Self::Feature, Locale::ZhCn) => "功能建议",
            (Self::UxPolish, Locale::EnUs) => "UI / UX",
            (Self::UxPolish, Locale::ZhCn) => "体验优化",
            (Self::Other, Locale::EnUs) => "Other",
            (Self::Other, Locale::ZhCn) => "其他",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FeedbackAttachment {
    pub id: String,
    pub label: String,
    pub path: PathBuf,
    pub is_image: bool,
    pub size_bytes: u64,
    pub from_screenshot: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SubmittedFeedbackRecord {
    pub ticket_id: String,
    pub category: FeedbackCategory,
    pub message: String,
    pub attachments: Vec<FeedbackAttachment>,
    pub include_diagnostics: bool,
    pub diagnostics_summary: Option<String>,
    pub submitted_at: String,
}

#[derive(Clone, Debug)]
pub struct FeedbackModalState {
    pub open: bool,
    pub generation: u64,
    pub category: FeedbackCategory,
    pub draft_text: String,
    pub attachments: Vec<FeedbackAttachment>,
    pub add_menu_open: bool,
    pub capturing_screenshot: bool,
    pub include_diagnostics: bool,
    pub error: Option<String>,
}

impl Default for FeedbackModalState {
    fn default() -> Self {
        Self {
            open: false,
            generation: 0,
            category: FeedbackCategory::Bug,
            draft_text: String::new(),
            attachments: Vec::new(),
            add_menu_open: false,
            capturing_screenshot: false,
            include_diagnostics: true,
            error: None,
        }
    }
}

fn is_image_path(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| {
            matches!(
                ext.to_ascii_lowercase().as_str(),
                "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" | "svg"
            )
        })
}

impl DesktopStore {
    /// Opens the Feedback modal, optionally pre-filling the draft text (e.g. from `/feedback <text>`).
    pub fn open_feedback_modal(&mut self, initial_text: Option<&str>) {
        self.command_palette_open = false;
        self.context_popover_open = false;
        self.dismiss_composer_popup();
        self.feedback_modal.open = true;
        self.feedback_modal.add_menu_open = false;
        self.feedback_modal.error = None;
        if let Some(seed) = initial_text.map(str::trim).filter(|s| !s.is_empty()) {
            self.feedback_modal.draft_text = seed.to_owned();
        }
        self.feedback_modal.generation = self.feedback_modal.generation.wrapping_add(1);
    }

    /// Closes the Feedback modal without discarding in-progress draft/attachments unless submitted.
    pub fn close_feedback_modal(&mut self) {
        self.feedback_modal.open = false;
        self.feedback_modal.add_menu_open = false;
        self.feedback_modal.error = None;
    }

    /// Attaches local files or captured screenshots up to [`FEEDBACK_MAX_ATTACHMENTS`] (10).
    /// Returns `(added_count, skipped_over_limit)`.
    pub fn add_feedback_attachments(
        &mut self,
        paths: &[PathBuf],
        from_screenshot: bool,
    ) -> (usize, usize) {
        let mut added = 0usize;
        let mut skipped_limit = 0usize;
        for raw_path in paths {
            let path = std::fs::canonicalize(raw_path).unwrap_or_else(|_| raw_path.clone());
            if !from_screenshot
                && self
                    .feedback_modal
                    .attachments
                    .iter()
                    .any(|a| a.path == path)
            {
                continue;
            }
            if self.feedback_modal.attachments.len() >= FEEDBACK_MAX_ATTACHMENTS {
                skipped_limit += 1;
                continue;
            }
            let size_bytes = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
            let label = path
                .file_name()
                .and_then(|n| n.to_str())
                .filter(|s| !s.trim().is_empty())
                .map(str::to_owned)
                .unwrap_or_else(|| {
                    format!("attachment-{}", self.feedback_modal.attachments.len() + 1)
                });
            let id = format!("fb-att-{}", &Uuid::new_v4().simple().to_string()[..8]);
            let is_image = from_screenshot || is_image_path(&path);
            self.feedback_modal.attachments.push(FeedbackAttachment {
                id,
                label,
                path,
                is_image,
                size_bytes,
                from_screenshot,
            });
            added += 1;
        }
        if added > 0 {
            self.feedback_modal.error = None;
        }
        if skipped_limit > 0 {
            let locale = self.active_locale();
            self.push_toast(
                ToastLevel::Warning,
                tr(
                    locale,
                    "Maximum 10 screenshots/attachments reached",
                    "最多支持添加 10 张截图或附件",
                ),
                Some(match locale {
                    Locale::EnUs => format!("Ignored {skipped_limit} extra item(s)."),
                    Locale::ZhCn => format!("已忽略超出的 {skipped_limit} 个文件。"),
                }),
            );
        }
        (added, skipped_limit)
    }

    pub fn remove_feedback_attachment(&mut self, attachment_id: &str) {
        self.feedback_modal
            .attachments
            .retain(|a| a.id != attachment_id);
    }

    fn feedback_scratch_dir(&self) -> PathBuf {
        self.config_path
            .parent()
            .map(|p| p.join("scratch/feedback"))
            .unwrap_or_else(|| std::env::temp_dir().join("qioqio-feedback"))
    }

    fn feedback_archive_dir(&self) -> PathBuf {
        self.config_path
            .parent()
            .map(|p| p.join("feedback"))
            .unwrap_or_else(|| std::env::temp_dir().join("qioqio-feedback-archive"))
    }

    /// Handles OS file/image drag-and-drop or clipboard file paths into the Feedback modal.
    /// Ignores directories/nonexistent entries cleanly and surfaces concise user feedback.
    pub fn attach_feedback_dropped_paths(&mut self, paths: &[PathBuf]) -> (usize, usize) {
        self.feedback_modal.add_menu_open = false;
        let files: Vec<PathBuf> = paths.iter().filter(|p| p.is_file()).cloned().collect();
        if files.is_empty() {
            let locale = self.active_locale();
            self.push_toast(
                ToastLevel::Warning,
                tr(
                    locale,
                    "Only local image or file items can be attached",
                    "仅支持拖入本地图片或文件",
                ),
                None,
            );
            return (0, 0);
        }
        self.add_feedback_attachments(&files, false)
    }

    /// Persists a pasted clipboard image into the local feedback scratch folder and attaches it.
    pub fn attach_feedback_clipboard_image(
        &mut self,
        bytes: &[u8],
        ext: &str,
    ) -> Result<usize, String> {
        if bytes.is_empty() {
            return Ok(0);
        }
        let locale = self.active_locale();
        self.feedback_modal.add_menu_open = false;
        if self.feedback_modal.attachments.len() >= FEEDBACK_MAX_ATTACHMENTS {
            self.push_toast(
                ToastLevel::Warning,
                tr(
                    locale,
                    "Maximum 10 screenshots/attachments reached",
                    "最多支持添加 10 张截图或附件",
                ),
                None,
            );
            return Ok(0);
        }
        let safe_ext = match ext.to_ascii_lowercase().as_str() {
            "png" | "jpg" | "jpeg" | "webp" | "gif" | "bmp" | "svg" | "tif" | "tiff" => {
                ext.to_ascii_lowercase()
            }
            _ => "png".to_owned(),
        };
        let dir = self.feedback_scratch_dir();
        std::fs::create_dir_all(&dir).map_err(|e| format!("create feedback dir: {e}"))?;
        let filename = format!(
            "feedback-paste-{}-{}.{safe_ext}",
            Utc::now().format("%Y%m%d-%H%M%S"),
            &Uuid::new_v4().simple().to_string()[..6]
        );
        let out_path = dir.join(filename);
        std::fs::write(&out_path, bytes).map_err(|e| format!("write pasted image: {e}"))?;
        let (added, _) = self.add_feedback_attachments(&[out_path], true);
        Ok(added)
    }

    /// Persists feedback as a local JSON bundle (+ copied attachments) under
    /// `<config_dir>/feedback/<ticket_id>/feedback.json`, records it in memory,
    /// shows a localized confirmation toast, and resets & closes the modal.
    pub fn submit_feedback_mock(
        &mut self,
        message_override: Option<String>,
    ) -> Result<SubmittedFeedbackRecord, String> {
        let locale = self.active_locale();
        let message = message_override
            .unwrap_or_else(|| self.feedback_modal.draft_text.clone())
            .trim()
            .to_owned();
        if message.is_empty() && self.feedback_modal.attachments.is_empty() {
            let err = tr(
                locale,
                "Please describe your feedback or attach at least one screenshot.",
                "请填写反馈内容，或至少添加一张截图/附件。",
            )
            .to_owned();
            self.feedback_modal.error = Some(err.clone());
            return Err(err);
        }

        let ticket_id = format!(
            "FB-{}",
            Uuid::new_v4().simple().to_string()[..6].to_ascii_uppercase()
        );
        let diagnostics_summary = self.feedback_modal.include_diagnostics.then(|| {
            format!(
                "v{} · {} · {:?} · {:?}",
                env!("CARGO_PKG_VERSION"),
                std::env::consts::OS,
                self.config.theme_mode,
                self.primary_mode
            )
        });
        let record = SubmittedFeedbackRecord {
            ticket_id: ticket_id.clone(),
            category: self.feedback_modal.category,
            message,
            attachments: self.feedback_modal.attachments.clone(),
            include_diagnostics: self.feedback_modal.include_diagnostics,
            diagnostics_summary,
            submitted_at: Utc::now().to_rfc3339(),
        };

        let bundle_dir = self.feedback_archive_dir().join(&ticket_id);
        let archive_result = persist_feedback_bundle(&bundle_dir, &record);
        let bundle_json_path = match archive_result {
            Ok(path) => path,
            Err(io_err) => {
                let err = match locale {
                    Locale::EnUs => format!("Failed to save local feedback archive: {io_err}"),
                    Locale::ZhCn => format!("保存本地反馈归档失败：{io_err}"),
                };
                self.feedback_modal.error = Some(err.clone());
                self.push_toast(
                    ToastLevel::Error,
                    tr(locale, "Could not save feedback", "无法保存反馈"),
                    Some(err.clone()),
                );
                return Err(err);
            }
        };

        let att_count = record.attachments.len();
        self.submitted_feedback.push(record.clone());
        if self.submitted_feedback.len() > 32 {
            let drop_n = self.submitted_feedback.len() - 32;
            self.submitted_feedback.drain(..drop_n);
        }

        // Reset modal state cleanly for the next submission.
        let next_gen = self.feedback_modal.generation.wrapping_add(1);
        self.feedback_modal = FeedbackModalState {
            generation: next_gen,
            ..FeedbackModalState::default()
        };

        let saved_display = bundle_json_path.display().to_string();
        let title = match locale {
            Locale::EnUs => format!("Feedback saved locally (#{ticket_id})"),
            Locale::ZhCn => format!("反馈已保存到本地（#{ticket_id}）"),
        };
        let detail = if att_count > 0 {
            Some(match locale {
                Locale::EnUs => format!(
                    "Archived {att_count} attachment(s) to {saved_display} (not uploaded automatically)."
                ),
                Locale::ZhCn => {
                    format!("已归档至 {saved_display}，含 {att_count} 个附件（不自动上传）。")
                }
            })
        } else {
            Some(match locale {
                Locale::EnUs => format!("Saved to {saved_display} (not uploaded automatically)."),
                Locale::ZhCn => format!("已保存至 {saved_display}（不自动上传）。"),
            })
        };
        self.push_toast(ToastLevel::Success, title, detail);
        Ok(record)
    }
}

fn sanitize_archive_filename(raw: &str, fallback_index: usize) -> String {
    let base = Path::new(raw)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("");
    let cleaned: String = base
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || matches!(ch, '.' | '-' | '_') {
                ch
            } else {
                '_'
            }
        })
        .collect();
    let trimmed = cleaned.trim_matches('.');
    if trimmed.is_empty() {
        format!("attachment-{fallback_index:02}")
    } else {
        format!("{fallback_index:02}-{trimmed}")
    }
}

fn persist_feedback_bundle(
    bundle_dir: &Path,
    record: &SubmittedFeedbackRecord,
) -> Result<PathBuf, String> {
    std::fs::create_dir_all(bundle_dir).map_err(|e| format!("create dir: {e}"))?;
    let att_dir = bundle_dir.join("attachments");
    let mut archived_attachments = Vec::with_capacity(record.attachments.len());

    for (idx, att) in record.attachments.iter().enumerate() {
        let mut archived_rel: Option<String> = None;
        if att.path.is_file() {
            let _ = std::fs::create_dir_all(&att_dir);
            let file_name = sanitize_archive_filename(&att.label, idx + 1);
            let dest = att_dir.join(&file_name);
            if std::fs::copy(&att.path, &dest).is_ok() {
                archived_rel = Some(format!("attachments/{file_name}"));
            }
        }
        archived_attachments.push(serde_json::json!({
            "id": att.id,
            "label": att.label,
            "source_path": att.path.to_string_lossy(),
            "archived_file": archived_rel,
            "is_image": att.is_image,
            "size_bytes": att.size_bytes,
            "from_screenshot": att.from_screenshot,
        }));
    }

    let payload = serde_json::json!({
        "ticket_id": record.ticket_id,
        "category": record.category.id_slug(),
        "message": record.message,
        "include_diagnostics": record.include_diagnostics,
        "diagnostics_summary": record.diagnostics_summary,
        "submitted_at": record.submitted_at,
        "attachments": archived_attachments,
    });
    let json_path = bundle_dir.join("feedback.json");
    let serialized =
        serde_json::to_string_pretty(&payload).map_err(|e| format!("serialize json: {e}"))?;
    std::fs::write(&json_path, serialized).map_err(|e| format!("write feedback.json: {e}"))?;
    Ok(json_path)
}

impl AppState {
    /// Captures a desktop screenshot (or instant valid mock PNG in dev/headless mock mode)
    /// and appends it to the Feedback Modal's attachments (capped at 10).
    pub fn capture_feedback_screenshot(&mut self, cx: &mut Context<Self>) {
        let locale = self.store.active_locale();
        if self.store.feedback_modal.attachments.len() >= FEEDBACK_MAX_ATTACHMENTS {
            self.store.feedback_modal.add_menu_open = false;
            self.store.push_toast(
                ToastLevel::Warning,
                tr(
                    locale,
                    "Maximum 10 screenshots reached",
                    "最多支持添加 10 张截图",
                ),
                None,
            );
            cx.notify();
            return;
        }
        if self.store.feedback_modal.capturing_screenshot {
            return;
        }

        let shot_dir = self.store.feedback_scratch_dir();
        let filename = format!(
            "feedback-shot-{}-{}.png",
            Utc::now().format("%Y%m%d-%H%M%S"),
            &Uuid::new_v4().simple().to_string()[..6]
        );
        let out_path = shot_dir.join(filename);

        // Only use the deterministic mock PNG fixture inside headless UI tests where
        // `mock_feedback_capture` is explicitly enabled; real GUI windows (including those
        // launched with `QIOQIO_DEV_MOCK=1`) must always invoke real OS screen capture.
        if self.store.mock_feedback_capture {
            self.store.feedback_modal.add_menu_open = false;
            if let Err(err) = std::fs::create_dir_all(&shot_dir)
                .and_then(|()| std::fs::write(&out_path, MOCK_CAPTURE_PNG))
            {
                self.store.feedback_modal.error = Some(err.to_string());
            } else {
                let _ = self.store.add_feedback_attachments(&[out_path], true);
            }
            cx.notify();
            return;
        }

        self.store.feedback_modal.add_menu_open = false;
        self.store.feedback_modal.capturing_screenshot = true;
        self.store.feedback_modal.error = None;
        cx.notify();

        let rt = self.store.runtime.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        rt.spawn(async move {
            // Brief pause lets GPUI hide the feedback modal card for one frame so the
            // screenshot captures the workspace underneath instead of the modal itself.
            tokio::time::sleep(Duration::from_millis(160)).await;
            let res = capture_desktop_png(&out_path, locale).await.map(|()| out_path);
            let _ = tx.send(res);
        });

        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            let Ok(result) = rx.await else {
                return;
            };
            let _ = weak.update(cx, |this, cx| {
                this.store.feedback_modal.capturing_screenshot = false;
                let loc = this.store.active_locale();
                match result {
                    Ok(path) => {
                        let _ = this.store.add_feedback_attachments(&[path], true);
                    }
                    Err(err) => {
                        this.store.feedback_modal.error = Some(err.clone());
                        this.store.push_toast(
                            ToastLevel::Error,
                            tr(loc, "Screenshot failed", "截图失败"),
                            Some(err),
                        );
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }
}

fn binary_exists(name: &str) -> bool {
    let p = Path::new(name);
    if p.components().count() > 1 {
        return p.is_file();
    }
    let Some(paths) = std::env::var_os("PATH") else {
        return false;
    };
    std::env::split_paths(&paths).any(|dir| dir.join(name).is_file())
}

fn is_valid_png(bytes: &[u8]) -> bool {
    const SIG: &[u8; 8] = b"\x89PNG\r\n\x1a\n";
    if bytes.len() < 24 || &bytes[0..8] != SIG || &bytes[12..16] != b"IHDR" {
        return false;
    }
    let w = u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
    let h = u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);
    w >= 2 && h >= 2
}

async fn run_shot_cmd(program: &str, args: &[String], out_path: &Path) -> Result<(), String> {
    let _ = tokio::fs::remove_file(out_path).await;
    let output = tokio::time::timeout(
        Duration::from_secs(DESKTOP_CAPTURE_TIMEOUT_SECS),
        tokio::process::Command::new(program)
            .args(args)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true)
            .output(),
    )
    .await
    .map_err(|_| format!("{program} timed out"))?
    .map_err(|e| format!("{program} failed to start: {e}"))?;

    if let Ok(bytes) = tokio::fs::read(out_path).await
        && is_valid_png(&bytes)
    {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
    let detail = if stderr.is_empty() {
        format!("exit status {}", output.status)
    } else {
        stderr
    };
    Err(format!("{program}: {detail}"))
}

async fn capture_desktop_png(out_path: &Path, #[allow(unused_variables)] locale: Locale) -> Result<(), String> {
    if let Some(parent) = out_path.parent() {
        tokio::fs::create_dir_all(parent)
            .await
            .map_err(|e| format!("create screenshot dir: {e}"))?;
    }
    let out = out_path.to_string_lossy().into_owned();

    #[cfg(target_os = "macos")]
    {
        return run_shot_cmd("screencapture", &["-x".into(), out], out_path).await;
    }

    #[cfg(target_os = "windows")]
    {
        let escaped = out.replace('\'', "''");
        let script = format!(
            "Add-Type -AssemblyName System.Windows.Forms,System.Drawing; \
             $b=[System.Windows.Forms.Screen]::PrimaryScreen.Bounds; \
             $bmp=New-Object System.Drawing.Bitmap $b.Width,$b.Height; \
             $g=[System.Drawing.Graphics]::FromImage($bmp); \
             $g.CopyFromScreen($b.Location,[System.Drawing.Point]::Empty,$b.Size); \
             $bmp.Save('{escaped}',[System.Drawing.Imaging.ImageFormat]::Png); \
             $g.Dispose(); $bmp.Dispose()"
        );
        return run_shot_cmd(
            "powershell",
            &[
                "-NoProfile".into(),
                "-NonInteractive".into(),
                "-Command".into(),
                script,
            ],
            out_path,
        )
        .await;
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let is_wayland = std::env::var_os("WAYLAND_DISPLAY").is_some();
        let mut attempts: Vec<(&str, Vec<String>)> = Vec::new();
        if is_wayland {
            attempts.push(("grim", vec![out.clone()]));
        }
        // Prefer current screen (`-m`) on KDE Spectacle: matches "Capture current screen",
        // avoids giant multi-monitor panoramas, and works on virtual Wayland displays where `-f` fails.
        attempts.push((
            "spectacle",
            vec!["-b".into(), "-n".into(), "-m".into(), "-o".into(), out.clone()],
        ));
        attempts.push((
            "spectacle",
            vec!["-b".into(), "-n".into(), "-f".into(), "-o".into(), out.clone()],
        ));
        attempts.push((
            "spectacle",
            vec!["-b".into(), "-n".into(), "-a".into(), "-o".into(), out.clone()],
        ));
        attempts.push(("gnome-screenshot", vec!["-f".into(), out.clone()]));
        attempts.push(("gnome-screenshot", vec!["-w".into(), "-f".into(), out.clone()]));
        attempts.push(("scrot", vec![out.clone()]));
        attempts.push(("maim", vec![out.clone()]));
        attempts.push(("import", vec!["-window".into(), "root".into(), out]));

        let mut errs = Vec::new();
        for (prog, args) in attempts {
            if !binary_exists(prog) {
                continue;
            }
            match run_shot_cmd(prog, &args, out_path).await {
                Ok(()) => return Ok(()),
                Err(err) => errs.push(err),
            }
        }
        if errs.is_empty() {
            Err(tr(
                locale,
                "No system screenshot tool found (Linux supports grim / spectacle / gnome-screenshot / scrot / maim / import)",
                "未找到系统截图工具（Linux 支持 grim / spectacle / gnome-screenshot / scrot / maim / import）",
            )
            .to_owned())
        } else {
            Err(errs.join(" | "))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_store() -> (DesktopStore, tempfile::TempDir) {
        let rt = Arc::new(tokio::runtime::Runtime::new().expect("tokio rt"));
        let tmp = tempfile::tempdir().expect("tempdir");
        let store = DesktopStore::bootstrap(
            rt,
            tmp.path().join("desktop.toml"),
            tmp.path().join("desktop.db"),
            true,
            TracingRingBuffer::new(),
        );
        (store, tmp)
    }

    #[test]
    fn feedback_enforces_ten_attachment_limit_and_mock_submits_cleanly() {
        let (mut store, _guard) = test_store();
        let tmp = tempfile::tempdir().expect("tempdir");
        let mut paths = Vec::new();
        for i in 0..12 {
            let p = tmp.path().join(format!("shot-{i}.png"));
            std::fs::write(&p, MOCK_CAPTURE_PNG).expect("write png");
            paths.push(p);
        }

        store.open_feedback_modal(Some("截图清晰度反馈"));
        assert!(store.feedback_modal.open);
        assert_eq!(store.feedback_modal.draft_text, "截图清晰度反馈");

        let (added, skipped) = store.add_feedback_attachments(&paths, false);
        assert_eq!(added, FEEDBACK_MAX_ATTACHMENTS);
        assert_eq!(skipped, 2);
        assert_eq!(store.feedback_modal.attachments.len(), 10);
        assert!(store.feedback_modal.attachments.iter().all(|a| a.is_image));

        // Removing one opens a slot back up to 10.
        let first_id = store.feedback_modal.attachments[0].id.clone();
        store.remove_feedback_attachment(&first_id);
        assert_eq!(store.feedback_modal.attachments.len(), 9);
        let (added2, skipped2) = store.add_feedback_attachments(&[paths[10].clone()], true);
        assert_eq!((added2, skipped2), (1, 0));
        assert_eq!(store.feedback_modal.attachments.len(), 10);

        // Submit archives JSON + attachment copies, records ticket, and resets modal.
        let rec = store
            .submit_feedback_mock(None)
            .expect("local archive feedback submit");
        assert!(rec.ticket_id.starts_with("FB-"));
        assert_eq!(rec.attachments.len(), 10);
        assert!(!store.feedback_modal.open);
        assert!(store.feedback_modal.attachments.is_empty());
        assert!(store.feedback_modal.draft_text.is_empty());
        assert_eq!(store.submitted_feedback.len(), 1);

        let bundle_json = store
            .feedback_archive_dir()
            .join(&rec.ticket_id)
            .join("feedback.json");
        assert!(bundle_json.is_file(), "feedback.json must be written to local archive");
        let parsed: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&bundle_json).expect("read json"))
                .expect("valid json");
        assert_eq!(parsed["ticket_id"].as_str(), Some(rec.ticket_id.as_str()));
        assert_eq!(parsed["attachments"].as_array().map(Vec::len), Some(10));
    }

    #[test]
    fn empty_feedback_submission_is_rejected_with_error() {
        let (mut store, _guard) = test_store();
        store.open_feedback_modal(None);
        assert!(store.submit_feedback_mock(Some("   ".into())).is_err());
        assert!(store.feedback_modal.error.is_some());
        assert!(store.feedback_modal.open);
        assert!(store.submitted_feedback.is_empty());
    }

    #[test]
    fn live_store_defaults_to_real_screenshot_capture_and_png_validation_checks_dimensions() {
        let (store, _guard) = test_store();
        assert!(
            !store.mock_feedback_capture,
            "live windows must default to real OS screenshot capture even when dev_mock_mode is on"
        );
        assert!(is_valid_png(MOCK_CAPTURE_PNG));
        // Reject tiny 1x1 PNG placeholder or corrupt bytes.
        let tiny_1x1: &[u8] = &[
            0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48,
            0x44, 0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01,
        ];
        assert!(!is_valid_png(tiny_1x1));
        assert!(!is_valid_png(b"not a png"));
    }
}
