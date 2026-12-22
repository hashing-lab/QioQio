//! Ctrl/Cmd & Shift multi-selection and batch operations for the Asset Space Explorer.

use std::collections::HashSet;

use qioqio_assets::{AssetRecord, AssetScope, AssetSpacePaths, AssetStore, Sensitivity, StorageMode};

use crate::domain::ToastLevel;
use crate::i18n::{Locale, tr};

use crate::state::DeleteConfirmTarget;

use super::DesktopStore;

impl DesktopStore {
    #[must_use]
    pub fn is_asset_selected(&self, asset_id: &str) -> bool {
        self.assets.selected_asset_ids.contains(asset_id)
            || self.assets.selected_asset_id.as_deref() == Some(asset_id)
    }

    #[must_use]
    pub fn selected_visible_assets(&self) -> Vec<AssetRecord> {
        if !self.assets.selected_asset_ids.is_empty() {
            return self
                .assets
                .items
                .iter()
                .filter(|item| self.assets.selected_asset_ids.contains(&item.id))
                .cloned()
                .collect();
        }
        if let Some(ref id) = self.assets.selected_asset_id {
            return self
                .assets
                .items
                .iter()
                .filter(|item| &item.id == id)
                .cloned()
                .collect();
        }
        Vec::new()
    }

    #[must_use]
    pub fn multi_selection_count(&self) -> usize {
        if self.assets.selected_asset_ids.is_empty() {
            return 0;
        }
        self.assets
            .items
            .iter()
            .filter(|item| self.assets.selected_asset_ids.contains(&item.id))
            .count()
    }

    #[must_use]
    pub fn is_asset_multi_select_active(&self) -> bool {
        self.multi_selection_count() > 1
    }

    pub fn clear_asset_multi_selection(&mut self) -> bool {
        let had = !self.assets.selected_asset_ids.is_empty();
        self.assets.selected_asset_ids.clear();
        if self.assets.selected_asset_id.is_none() {
            self.assets.selection_anchor_id = None;
        }
        had
    }

    pub fn select_all_visible_assets(&mut self) {
        let count = self.assets.items.len();
        if count == 0 {
            self.clear_asset_multi_selection();
            return;
        }
        if count == 1 {
            let only = self.assets.items[0].id.clone();
            self.select_asset(Some(only));
            return;
        }
        self.assets.selected_asset_ids = self.assets.items.iter().map(|i| i.id.clone()).collect();
        if self.assets.selection_anchor_id.is_none() {
            self.assets.selection_anchor_id = Some(self.assets.items[0].id.clone());
        }
        self.clear_single_asset_detail_for_multi();
    }

    fn clear_single_asset_detail_for_multi(&mut self) {
        self.assets.selected_asset_id = None;
        self.assets.selected_detail = None;
        self.assets.editing_asset_id = None;
        self.assets.link_draft_open = false;
        self.assets.link_draft_src_id = None;
        self.assets.path_result = None;
    }

    /// Handles left-click on an asset card or list row with standard desktop multi-select
    /// semantics:
    /// - Plain click: single-select and open the detail drawer (sets anchor).
    /// - `Ctrl+Click` / `Cmd+Click`: toggle item in/out of selection (upgrades single selection).
    /// - `Shift+Click`: select contiguous visual range from anchor to clicked item.
    /// - `Ctrl+Shift+Click`: union contiguous range from anchor to clicked item into selection.
    pub fn handle_asset_item_click(
        &mut self,
        asset_id: &str,
        ctrl_or_cmd: bool,
        shift: bool,
    ) {
        if !ctrl_or_cmd && !shift {
            self.select_asset(Some(asset_id.to_owned()));
            return;
        }

        if shift {
            let end_idx = self.assets.items.iter().position(|i| i.id == asset_id);
            let start_idx = self
                .assets
                .selection_anchor_id
                .as_deref()
                .and_then(|aid| self.assets.items.iter().position(|i| i.id == aid))
                .or_else(|| {
                    self.assets
                        .selected_asset_id
                        .as_deref()
                        .and_then(|sid| self.assets.items.iter().position(|i| i.id == sid))
                })
                .or(end_idx);

            if let (Some(start), Some(end)) = (start_idx, end_idx) {
                let anchor_id = self.assets.items[start].id.clone();
                if ctrl_or_cmd {
                    if self.assets.selected_asset_ids.is_empty()
                        && let Some(prev) = self.assets.selected_asset_id.clone()
                    {
                        self.assets.selected_asset_ids.insert(prev);
                    }
                } else {
                    self.assets.selected_asset_ids.clear();
                }
                for item in &self.assets.items[start.min(end)..=start.max(end)] {
                    self.assets.selected_asset_ids.insert(item.id.clone());
                }
                self.assets.selection_anchor_id = Some(anchor_id);
                if self.assets.selected_asset_ids.len() > 1 {
                    self.clear_single_asset_detail_for_multi();
                } else if let Some(only) = self.assets.selected_asset_ids.iter().next().cloned() {
                    self.select_asset(Some(only));
                }
                return;
            }
            self.select_asset(Some(asset_id.to_owned()));
            return;
        }

        // Ctrl / Cmd toggle click
        if self.assets.selected_asset_ids.is_empty() {
            if let Some(prev) = self.assets.selected_asset_id.clone() {
                if prev == asset_id {
                    self.select_asset(None);
                    return;
                }
                self.assets.selected_asset_ids.insert(prev);
                self.assets.selected_asset_ids.insert(asset_id.to_owned());
                self.assets.selection_anchor_id = Some(asset_id.to_owned());
                self.clear_single_asset_detail_for_multi();
                return;
            }
            self.assets.selected_asset_ids.insert(asset_id.to_owned());
            self.assets.selection_anchor_id = Some(asset_id.to_owned());
            return;
        }

        if self.assets.selected_asset_ids.contains(asset_id) {
            self.assets.selected_asset_ids.remove(asset_id);
            if self.assets.selected_asset_ids.is_empty() {
                self.select_asset(None);
            } else if self.assets.selection_anchor_id.as_deref() == Some(asset_id) {
                self.assets.selection_anchor_id = self
                    .assets
                    .items
                    .iter()
                    .find(|i| self.assets.selected_asset_ids.contains(&i.id))
                    .map(|i| i.id.clone());
            }
        } else {
            self.assets.selected_asset_ids.insert(asset_id.to_owned());
            self.assets.selection_anchor_id = Some(asset_id.to_owned());
            if self.assets.selected_asset_ids.len() > 1 {
                self.clear_single_asset_detail_for_multi();
            }
        }
    }

    #[must_use]
    pub fn build_assets_delete_confirm_target(
        &self,
        asset_ids: &[String],
    ) -> Option<DeleteConfirmTarget> {
        let wanted: HashSet<&str> = asset_ids.iter().map(String::as_str).collect();
        let matched: Vec<&AssetRecord> = self
            .assets
            .items
            .iter()
            .filter(|i| wanted.contains(i.id.as_str()))
            .collect();
        match matched.as_slice() {
            [] => None,
            [single] => Some(DeleteConfirmTarget::Asset {
                id: single.id.clone(),
                title: single.title.clone(),
                scope: single.scope,
                storage_mode: single.storage_mode,
            }),
            many => Some(DeleteConfirmTarget::AssetsBatch {
                scope: self.assets.scope,
                ids: many.iter().map(|r| r.id.clone()).collect(),
                titles: many.iter().map(|r| r.title.clone()).collect(),
                external_ref_count: many
                    .iter()
                    .filter(|r| r.storage_mode == StorageMode::ExternalRef)
                    .count(),
            }),
        }
    }

    pub fn delete_assets_batch(
        &mut self,
        scope: AssetScope,
        asset_ids: &[String],
    ) -> Result<usize, String> {
        let locale = self.active_locale();
        if asset_ids.is_empty() {
            return Ok(0);
        }
        let Some(dir) = self.resolved_asset_dir(scope) else {
            let msg = format!("no asset directory available for scope '{scope}'");
            self.assets.last_error = Some(msg.clone());
            self.push_toast(
                ToastLevel::Error,
                tr(locale, "Failed to delete assets", "批量删除资产失败"),
                Some(msg.clone()),
            );
            return Err(msg);
        };
        if !AssetSpacePaths::db_path(&dir).exists() {
            let msg = format!("asset store not initialized for scope '{scope}'");
            self.assets.last_error = Some(msg.clone());
            self.push_toast(
                ToastLevel::Error,
                tr(locale, "Failed to delete assets", "批量删除资产失败"),
                Some(msg.clone()),
            );
            return Err(msg);
        }
        let store = match AssetStore::open(&dir, scope) {
            Ok(s) => s,
            Err(err) => {
                let msg = err.to_string();
                self.assets.last_error = Some(msg.clone());
                self.push_toast(
                    ToastLevel::Error,
                    tr(locale, "Failed to delete assets", "批量删除资产失败"),
                    Some(msg.clone()),
                );
                return Err(msg);
            }
        };

        let mut deleted = 0usize;
        let mut last_err: Option<String> = None;
        for id in asset_ids {
            match store.delete(id) {
                Ok(()) => {
                    deleted += 1;
                    self.assets.selected_asset_ids.remove(id);
                    if self.assets.selected_asset_id.as_deref() == Some(id.as_str()) {
                        self.assets.selected_asset_id = None;
                        self.assets.selected_detail = None;
                    }
                    if self.assets.editing_asset_id.as_deref() == Some(id.as_str()) {
                        self.assets.editing_asset_id = None;
                    }
                    if self.assets.selection_anchor_id.as_deref() == Some(id.as_str()) {
                        self.assets.selection_anchor_id = None;
                    }
                }
                Err(err) => {
                    last_err = Some(err.to_string());
                }
            }
        }

        self.refresh_assets_snapshot();

        if deleted > 0 {
            self.assets.last_error = last_err.clone();
            let title = match locale {
                Locale::ZhCn => format!("已删除 {deleted} 项资产"),
                Locale::EnUs if deleted == 1 => "Deleted 1 asset".to_owned(),
                Locale::EnUs => format!("Deleted {deleted} assets"),
            };
            self.push_toast(ToastLevel::Info, title, last_err);
            Ok(deleted)
        } else {
            let msg = last_err.unwrap_or_else(|| "no assets deleted".to_owned());
            self.assets.last_error = Some(msg.clone());
            self.push_toast(
                ToastLevel::Error,
                tr(locale, "Failed to delete assets", "批量删除资产失败"),
                Some(msg.clone()),
            );
            Err(msg)
        }
    }

    pub fn promote_assets_batch(
        &mut self,
        source_scope: AssetScope,
        asset_ids: &[String],
        target_scope: AssetScope,
    ) -> Result<(usize, usize), String> {
        let locale = self.active_locale();
        if asset_ids.is_empty() {
            return Ok((0, 0));
        }
        if !source_scope.can_promote_to(target_scope) {
            let msg = format!("cannot promote assets from '{source_scope}' to '{target_scope}'");
            self.assets.last_error = Some(msg.clone());
            self.push_toast(
                ToastLevel::Error,
                tr(locale, "Asset promotion failed", "资产晋升失败"),
                Some(msg.clone()),
            );
            return Err(msg);
        }
        let Some(source_dir) = self.resolved_asset_dir(source_scope) else {
            let msg = format!("no asset directory available for source scope '{source_scope}'");
            self.assets.last_error = Some(msg.clone());
            return Err(msg);
        };
        if !AssetSpacePaths::db_path(&source_dir).exists() {
            let msg = format!("asset store not initialized for scope '{source_scope}'");
            self.assets.last_error = Some(msg.clone());
            return Err(msg);
        }
        let source_store = AssetStore::open(&source_dir, source_scope).map_err(|e| {
            let msg = e.to_string();
            self.assets.last_error = Some(msg.clone());
            msg
        })?;

        let mut promotable_ids = Vec::new();
        let mut skipped_secret = 0usize;
        for id in asset_ids {
            match source_store.get(id) {
                Ok(rec) if rec.sensitivity == Sensitivity::Secret => {
                    skipped_secret += 1;
                }
                Ok(_) => promotable_ids.push(id.clone()),
                Err(_) => {}
            }
        }

        // Hard UI/state-layer safety gate: never touch/create destination store if all selected are Secret.
        if promotable_ids.is_empty() {
            let msg = tr(
                locale,
                "Secret assets cannot be promoted to a higher scope",
                "机密资产禁止晋升到更高作用域",
            )
            .to_owned();
            self.assets.last_error = Some(msg.clone());
            self.push_toast(
                ToastLevel::Warning,
                tr(
                    locale,
                    "Cannot promote secret assets",
                    "禁止晋升机密资产",
                ),
                Some(msg.clone()),
            );
            return Err(msg);
        }

        let Some(target_dir) = self.resolved_asset_dir(target_scope) else {
            let msg = format!("no asset directory available for target scope '{target_scope}'");
            self.assets.last_error = Some(msg.clone());
            return Err(msg);
        };
        let target_store = AssetStore::open(&target_dir, target_scope).map_err(|e| {
            let msg = e.to_string();
            self.assets.last_error = Some(msg.clone());
            msg
        })?;

        let mut promoted = 0usize;
        for id in &promotable_ids {
            if source_store.promote_to(id, &target_store).is_ok() {
                promoted += 1;
            }
        }

        self.assets.last_error = None;
        let title = match locale {
            Locale::ZhCn => format!("已晋升 {promoted} 项资产至 {target_scope}"),
            Locale::EnUs => format!("Promoted {promoted} asset(s) to {target_scope}"),
        };
        let detail = (skipped_secret > 0).then(|| match locale {
            Locale::ZhCn => format!("已跳过 {skipped_secret} 项机密资产"),
            Locale::EnUs => format!("Skipped {skipped_secret} secret asset(s)"),
        });
        self.push_toast(ToastLevel::Success, title, detail);
        Ok((promoted, skipped_secret))
    }

    pub fn insert_assets_into_chat_batch(&mut self, asset_ids: &[String]) -> usize {
        let locale = self.active_locale();
        let wanted: HashSet<&str> = asset_ids.iter().map(String::as_str).collect();
        let scope_root = self.resolved_asset_dir(self.assets.scope);
        let records: Vec<AssetRecord> = self
            .assets
            .items
            .iter()
            .filter(|i| wanted.contains(i.id.as_str()))
            .cloned()
            .collect();
        if records.is_empty() {
            return 0;
        }
        for rec in &records {
            let local_path = scope_root
                .as_deref()
                .and_then(|root| rec.resolved_local_path(root));
            self.add_composer_asset_chip(rec, local_path.as_deref());
        }
        let count = records.len();
        self.clear_asset_multi_selection();
        self.close_assets_explorer();
        let title = match locale {
            Locale::ZhCn => format!("已将 {count} 项资产引用添加到输入框"),
            Locale::EnUs if count == 1 => "Attached 1 asset reference to composer".to_owned(),
            Locale::EnUs => format!("Attached {count} asset references to composer"),
        };
        self.push_toast(ToastLevel::Success, title, None);
        count
    }
}
