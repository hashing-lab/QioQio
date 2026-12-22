//! Unsent text, prompt history, and context attachments.

use super::super::*;

impl DesktopStore {
    /// Returns the last user prompt in the active thread (used by the ErrorBanner Retry action).
    #[must_use]
    pub fn last_user_prompt(&self) -> Option<String> {
        self.active_timeline().iter().rev().find_map(|item| match item {
            TimelineItem::UserMessage { text, .. } if !text.trim().is_empty() => Some(text.clone()),
            _ => None,
        })
    }

    /// Closes the inline composer autocomplete popup and resets its query, selection, and token span.
    pub fn dismiss_composer_popup(&mut self) {
        self.composer_popup = None;
        self.composer_popup_query.clear();
        self.composer_popup_selected = 0;
        self.composer_popup_token_range = None;
    }

    pub fn composer_draft_text(&self, thread_id: Option<&str>) -> &str {
        self.composer_draft_content(thread_id).map_or("", |content| content.text().as_ref())
    }

    pub fn composer_draft_content(&self, thread_id: Option<&str>) -> Option<&InputContent> {
        self.composer_draft_text.get(&thread_id.map(str::to_owned))
    }

    pub fn set_composer_draft_content(&mut self, thread_id: Option<ThreadId>, content: InputContent) {
        if content.text().is_empty()
            || thread_id.as_ref().is_some_and(|id| !self.threads.iter().any(|t| &t.id == id))
        {
            self.composer_draft_text.remove(&thread_id);
        } else {
            self.composer_draft_text.insert(thread_id, content);
        }
    }

    pub fn clear_active_composer_draft_text(&mut self) {
        self.composer_draft_text.remove(&self.active_thread_id);
    }

    pub(in crate::state::app_state) fn clear_composer_drafts(&mut self) {
        self.composer_chips.clear();
        self.composer_draft_text.clear();
        self.inactive_composer_chips.clear();
        self.dismiss_composer_popup();
        self.reset_prompt_history_navigation();
    }

    // The OS file picker can finish after navigation; attach to the draft that opened it.
    pub fn add_composer_files_for_draft(
        &mut self,
        thread_id: Option<ThreadId>,
        paths: &[PathBuf],
    ) -> usize {
        if thread_id == self.active_thread_id {
            return self.add_composer_files(paths);
        }
        if thread_id.as_ref().is_some_and(|id| !self.threads.iter().any(|t| &t.id == id)) {
            return 0;
        }
        let mut target_chips = self.inactive_composer_chips.remove(&thread_id).unwrap_or_default();
        std::mem::swap(&mut self.composer_chips, &mut target_chips);
        let added = self.add_composer_files(paths);
        std::mem::swap(&mut self.composer_chips, &mut target_chips);
        if !target_chips.is_empty() {
            self.inactive_composer_chips.insert(thread_id, target_chips);
        }
        added
    }

    pub fn add_composer_chip(&mut self, kind: ContextChipKind, label: &str, detail: &str) {
        let duplicate = self.composer_chips.iter().any(|c| {
            if !detail.is_empty() {
                c.detail == detail
            } else {
                c.label == label
            }
        });
        if duplicate {
            return;
        }
        self.composer_chips.push(ContextChip {
            id: Uuid::new_v4().to_string(),
            kind,
            label: label.to_string(),
            detail: detail.to_string(),
        });
    }

    /// Attaches an Asset Space record into `composer_chips`, classifying local image assets as
    /// `ContextChipKind::Image` and non-image assets as compact `ContextChipKind::Asset` handles.
    pub fn add_composer_asset_chip(
        &mut self,
        asset: &qioqio_assets::AssetRecord,
        local_path: Option<&std::path::Path>,
    ) {
        let is_img = asset.kind == qioqio_assets::AssetKind::Image
            || asset
                .mime_type
                .as_deref()
                .is_some_and(|m| m.trim().to_ascii_lowercase().starts_with("image/"));
        let local_path_str = local_path
            .map(|p| p.display().to_string())
            .filter(|s| !s.trim().is_empty());
        if is_img && let Some(path_str) = local_path_str {
            self.add_composer_chip(ContextChipKind::Image, &asset.title, &path_str);
        } else {
            let path_part = local_path_str.as_deref().unwrap_or("none");
            let detail = format!(
                "{} | {} | {} | path: {}",
                asset.scope, asset.kind, asset.id, path_part
            );
            self.add_composer_chip(ContextChipKind::Asset, &asset.title, &detail);
        }
    }

    /// Attaches one or more local file/image/folder paths (from OS drag-and-drop or file picker)
    /// into `composer_chips`, classifying images automatically and deduplicating by full path.
    pub fn add_composer_files(&mut self, paths: &[PathBuf]) -> usize {
        let before = self.composer_chips.len();
        for path in paths {
            let full = path.display().to_string();
            if full.trim().is_empty() {
                continue;
            }
            let name = path
                .file_name()
                .and_then(|n| n.to_str())
                .map(str::to_string)
                .unwrap_or_else(|| full.clone());
            let kind = if crate::domain::is_image_path(&full) {
                ContextChipKind::Image
            } else {
                ContextChipKind::File
            };
            self.add_composer_chip(kind, &name, &full);
        }
        self.composer_chips.len().saturating_sub(before)
    }

    /// Persists a pasted clipboard image into a local scratch directory and attaches it
    /// to the active composer chips (with a localized toast).
    pub fn attach_composer_clipboard_image(
        &mut self,
        bytes: &[u8],
        ext: &str,
    ) -> Result<usize, String> {
        if bytes.is_empty() {
            return Ok(0);
        }
        let safe_ext = match ext.to_ascii_lowercase().as_str() {
            "png" | "jpg" | "jpeg" | "webp" | "gif" | "bmp" | "svg" | "tif" | "tiff" => {
                ext.to_ascii_lowercase()
            }
            _ => "png".to_owned(),
        };
        let dir = self
            .config_path
            .parent()
            .map(|p| p.join("pasted-images"))
            .unwrap_or_else(|| std::env::temp_dir().join("qioqio-desktop-pasted-images"));
        std::fs::create_dir_all(&dir).map_err(|e| format!("create pasted-images dir: {e}"))?;
        let filename = format!(
            "paste-{}-{}.{safe_ext}",
            Utc::now().format("%Y%m%d-%H%M%S"),
            &Uuid::new_v4().simple().to_string()[..6]
        );
        let out_path = dir.join(filename);
        std::fs::write(&out_path, bytes).map_err(|e| format!("write pasted image: {e}"))?;
        let added = self.add_composer_files(&[out_path]);
        if added > 0 {
            let locale = self.active_locale();
            self.push_toast(
                ToastLevel::Success,
                tr(locale, "Pasted image from clipboard", "已粘贴剪贴板图片"),
                None,
            );
        }
        Ok(added)
    }

    pub fn remove_composer_chip(&mut self, chip_id: &str) {
        self.composer_chips.retain(|c| c.id != chip_id);
        if self
            .attachment_preview
            .as_ref()
            .and_then(|t| t.removable_composer_chip_id.as_deref())
            == Some(chip_id)
        {
            self.attachment_preview = None;
        }
    }

    pub fn open_attachment_preview(
        &mut self,
        chip: ContextChip,
        removable_composer_chip_id: Option<String>,
    ) {
        self.attachment_preview = Some(AttachmentPreviewTarget {
            chip,
            removable_composer_chip_id,
        });
    }

    pub fn close_attachment_preview(&mut self) {
        self.attachment_preview = None;
    }

    fn ensure_prompt_history_seeded(&mut self) {
        if !self.prompt_history.is_empty() {
            return;
        }
        let Some(tid) = self.active_thread_id.as_ref() else {
            return;
        };
        let Some(items) = self.timelines.get(tid) else {
            return;
        };
        for item in items {
            if let TimelineItem::UserMessage { text, .. } = item {
                let trimmed = text.trim();
                if !trimmed.is_empty()
                    && self.prompt_history.last().map(String::as_str) != Some(trimmed)
                {
                    self.prompt_history.push(trimmed.to_owned());
                    if self.prompt_history.len() > 50 {
                        self.prompt_history.remove(0);
                    }
                }
            }
        }
    }

    #[must_use]
    pub fn has_prompt_history(&self) -> bool {
        if !self.prompt_history.is_empty() {
            return true;
        }
        self.active_timeline()
            .iter()
            .any(|item| matches!(item, TimelineItem::UserMessage { text, .. } if !text.trim().is_empty()))
    }

    pub fn reset_prompt_history_navigation(&mut self) {
        self.prompt_history_cursor = None;
        self.prompt_history_draft = None;
    }

    pub fn prompt_history_prev_with_draft(&mut self, current_input: &str) -> Option<String> {
        self.prompt_history_prev_with_content(InputContent::new(current_input))
    }

    pub fn prompt_history_prev_with_content(&mut self, current_input: InputContent) -> Option<String> {
        self.ensure_prompt_history_seeded();
        if self.prompt_history.is_empty() {
            return None;
        }
        let next_idx = match self.prompt_history_cursor {
            None => {
                self.prompt_history_draft = Some(current_input);
                self.prompt_history.len() - 1
            }
            Some(0) => return None,
            Some(i) => i - 1,
        };
        self.prompt_history_cursor = Some(next_idx);
        self.prompt_history.get(next_idx).cloned()
    }

    pub fn prompt_history_prev(&mut self) -> Option<String> {
        self.ensure_prompt_history_seeded();
        if self.prompt_history.is_empty() {
            return None;
        }
        let next_idx = match self.prompt_history_cursor {
            None => self.prompt_history.len() - 1,
            Some(0) => 0,
            Some(i) => i - 1,
        };
        self.prompt_history_cursor = Some(next_idx);
        self.prompt_history.get(next_idx).cloned()
    }

    pub fn prompt_history_next(&mut self) -> Option<String> {
        self.prompt_history_next_content().map(|content| content.text().to_string())
    }

    pub fn prompt_history_next_content(&mut self) -> Option<InputContent> {
        let cur = self.prompt_history_cursor?;
        if cur + 1 >= self.prompt_history.len() {
            self.prompt_history_cursor = None;
            return Some(self.prompt_history_draft.take().unwrap_or_else(|| InputContent::new("")));
        }
        let next_idx = cur + 1;
        self.prompt_history_cursor = Some(next_idx);
        self.prompt_history.get(next_idx).map(|text| InputContent::new(text.as_str()))
    }
}
