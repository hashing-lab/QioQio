//! Asset Space file/folder/clipboard import, single-asset & structured CSV/JSONL export,
//! reusable structured mapping templates, and Chat-to-Asset capture actions.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use qioqio_assets::{
    AssetKind, AssetRecord, AssetScope, AssetStore, EdgeMappingSpec, LinkState,
    NewAssetInput, NodeMappingSpec, Sensitivity, StorageMode, StructuredFormat,
    StructuredImportReport, StructuredImportSpec, StructuredTable, UpsertMatchPolicy,
    export_records_csv, export_records_jsonl, parse_structured_file,
};
use serde_json::json;

use crate::domain::ToastLevel;
use crate::i18n::{Locale, tr};

use super::{
    ASSET_LARGE_FILE_THRESHOLD_BYTES, AssetScopeFilter, DesktopStore, PendingLargeAssetImport,
    StructuredImportMode, StructuredImportWizardState,
};

const MAX_FOLDER_IMPORT_FILES: usize = 500;

fn templates_dir() -> PathBuf {
    qioqio_profiles::QioqioHome::resolve(None).join("asset-import-templates")
}

fn sanitize_template_name(raw: &str) -> String {
    let mut out = String::new();
    for ch in raw.trim().chars() {
        if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.') {
            out.push(ch);
        } else if ch.is_whitespace() {
            out.push('-');
        }
    }
    let cleaned = out.trim_matches(['.', '-', '_']).to_owned();
    if cleaned.is_empty() {
        "custom-template".to_owned()
    } else {
        cleaned
    }
}

fn collect_folder_files(dir: &Path, out: &mut Vec<PathBuf>) {
    if out.len() >= MAX_FOLDER_IMPORT_FILES {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut paths: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    paths.sort();
    for path in paths {
        if out.len() >= MAX_FOLDER_IMPORT_FILES {
            break;
        }
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if name.starts_with('.')
            || matches!(
                name,
                "node_modules" | "target" | "__pycache__" | "dist" | "build"
            )
        {
            continue;
        }
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_symlink() {
            continue;
        }
        if meta.is_dir() {
            collect_folder_files(&path, out);
        } else if meta.is_file() {
            out.push(path);
        }
    }
}

fn sanitize_export_filename(title: &str, fallback_ext: &str) -> String {
    let cleaned: String = title
        .trim()
        .chars()
        .map(|c| {
            if matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|') {
                '_'
            } else {
                c
            }
        })
        .collect();
    let base = if cleaned.is_empty() {
        "asset".to_owned()
    } else {
        cleaned
    };
    if Path::new(&base).extension().is_some() || fallback_ext.is_empty() {
        base
    } else {
        format!("{base}.{fallback_ext}")
    }
}

impl DesktopStore {
    /// Imports local files explicitly using `storage_mode` (`ManagedBlob` or `ExternalRef`).
    pub fn import_local_assets_with_mode(
        &mut self,
        paths: Vec<PathBuf>,
        storage_mode: StorageMode,
    ) {
        let target_scope = self.default_write_asset_scope();
        if storage_mode == StorageMode::ExternalRef {
            for path in paths {
                if path.is_file() {
                    let _ = self.import_local_asset_in_scope(
                        target_scope,
                        &path,
                        StorageMode::ExternalRef,
                        Sensitivity::Normal,
                    );
                }
            }
            return;
        }
        // ManagedBlob preserves the >10 MiB confirmation guard.
        let mut small_files = Vec::new();
        let mut large_files = Vec::new();
        for path in paths {
            if !path.is_file() {
                continue;
            }
            let size = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
            if size > ASSET_LARGE_FILE_THRESHOLD_BYTES {
                large_files.push((path, size));
            } else {
                small_files.push(path);
            }
        }
        for path in small_files {
            let _ = self.import_local_asset_in_scope(
                target_scope,
                &path,
                StorageMode::ManagedBlob,
                Sensitivity::Normal,
            );
        }
        if !large_files.is_empty() {
            self.assets.pending_large_import = Some(PendingLargeAssetImport {
                scope: target_scope,
                files: large_files,
            });
        }
    }

    /// Recursively imports regular non-hidden files from `dir` into the active write scope.
    pub fn import_local_folder(&mut self, dir: &Path, storage_mode: StorageMode) -> usize {
        let locale = self.active_locale();
        if !dir.is_dir() {
            return 0;
        }
        let mut files = Vec::new();
        collect_folder_files(dir, &mut files);
        if files.is_empty() {
            self.push_toast(
                ToastLevel::Info,
                tr(
                    locale,
                    "No importable files found in folder",
                    "文件夹内未发现可导入的文件",
                ),
                Some(dir.display().to_string()),
            );
            return 0;
        }
        let target_scope = self.default_write_asset_scope();
        let mut imported = 0usize;
        for file in &files {
            let effective_mode = if storage_mode == StorageMode::ExternalRef {
                StorageMode::ExternalRef
            } else {
                let sz = std::fs::metadata(file).map(|m| m.len()).unwrap_or(0);
                if sz > ASSET_LARGE_FILE_THRESHOLD_BYTES {
                    StorageMode::ExternalRef
                } else {
                    StorageMode::ManagedBlob
                }
            };
            if self
                .import_local_asset_in_scope(target_scope, file, effective_mode, Sensitivity::Normal)
                .is_ok()
            {
                imported += 1;
            }
        }
        let title = match locale {
            Locale::ZhCn => format!("已从文件夹导入 {imported} 项资产"),
            Locale::EnUs => format!("Imported {imported} asset(s) from folder"),
        };
        let detail = if files.len() >= MAX_FOLDER_IMPORT_FILES {
            Some(
                tr(
                    locale,
                    "Reached 500-file batch limit",
                    "已达单次文件夹导入上限（500 个文件）",
                )
                .to_owned(),
            )
        } else {
            dir.file_name()
                .and_then(|n| n.to_str())
                .map(ToOwned::to_owned)
        };
        self.push_toast(ToastLevel::Success, title, detail);
        imported
    }

    /// Imports raw image bytes from clipboard directly as a managed `Image` asset.
    pub fn import_clipboard_image_bytes(
        &mut self,
        bytes: &[u8],
        ext: &str,
        mime: &str,
    ) -> Result<AssetRecord, String> {
        let locale = self.active_locale();
        let scope = self.default_write_asset_scope();
        let Some(dir) = self.resolved_asset_dir(scope) else {
            let msg = format!("no asset directory available for scope '{scope}'");
            self.assets.last_error = Some(msg.clone());
            return Err(msg);
        };
        let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S");
        let title = format!("clipboard-{stamp}.{ext}");
        let mut input =
            NewAssetInput::managed_blob_bytes(AssetKind::Image, &title, bytes.to_vec());
        input.mime_type = Some(mime.to_owned());
        input.tags = vec!["clipboard".to_owned()];
        match AssetStore::open(&dir, scope).and_then(|s| s.put(input)) {
            Ok(rec) => {
                self.assets.last_error = None;
                self.refresh_assets_snapshot();
                self.select_asset_in_scope(scope, Some(rec.id.clone()));
                Ok(rec)
            }
            Err(err) => {
                let msg = err.to_string();
                self.assets.last_error = Some(msg.clone());
                self.push_toast(
                    ToastLevel::Error,
                    tr(locale, "Clipboard paste failed", "粘贴图片失败"),
                    Some(msg.clone()),
                );
                Err(msg)
            }
        }
    }

    /// Suggested default filename when exporting a single asset to disk.
    #[must_use]
    pub fn suggested_export_filename(rec: &AssetRecord) -> String {
        let ext = match rec.kind {
            AssetKind::Image => rec
                .mime_type
                .as_deref()
                .and_then(|m| m.strip_prefix("image/"))
                .unwrap_or("png"),
            AssetKind::Document | AssetKind::Note => "md",
            AssetKind::Snippet => "txt",
            AssetKind::Entity => "json",
            AssetKind::File => "",
        };
        sanitize_export_filename(&rec.title, ext)
    }

    /// Exports a single asset (`ManagedBlob`, `ExternalRef`, or `Inline`) to `dest_path`.
    pub fn export_asset_to_path(
        &mut self,
        scope: AssetScope,
        asset_id: &str,
        dest_path: &Path,
    ) -> Result<(), String> {
        let locale = self.active_locale();
        let Some(dir) = self.resolved_asset_dir(scope) else {
            return Err(format!("no asset directory for scope '{scope}'"));
        };
        let store = AssetStore::open(&dir, scope).map_err(|e| e.to_string())?;
        let detail = store.get_detail(asset_id).map_err(|e| e.to_string())?;
        let rec = &detail.asset;
        if let Some(parent) = dest_path.parent()
            && !parent.as_os_str().is_empty()
        {
            let _ = std::fs::create_dir_all(parent);
        }
        let write_res: std::io::Result<()> = match rec.storage_mode {
            StorageMode::ManagedBlob | StorageMode::ExternalRef => {
                if let Some(src) = detail.resolved_local_path.as_deref().filter(|p| p.is_file()) {
                    std::fs::copy(src, dest_path).map(|_| ())
                } else {
                    return Err(tr(
                        locale,
                        "Source file for this asset is missing on disk",
                        "该资产对应的本地源文件已丢失",
                    )
                    .to_owned());
                }
            }
            StorageMode::Inline => {
                let body = rec
                    .inline_text
                    .as_deref()
                    .filter(|s| !s.is_empty())
                    .map(ToOwned::to_owned)
                    .unwrap_or_else(|| {
                        serde_json::to_string_pretty(rec).unwrap_or_else(|_| rec.summary.clone())
                    });
                std::fs::write(dest_path, body)
            }
        };
        match write_res {
            Ok(()) => {
                self.push_toast(
                    ToastLevel::Success,
                    tr(locale, "Asset exported", "资产已导出"),
                    Some(dest_path.display().to_string()),
                );
                Ok(())
            }
            Err(err) => {
                let msg = err.to_string();
                self.push_toast(
                    ToastLevel::Error,
                    tr(locale, "Asset export failed", "导出资产失败"),
                    Some(msg.clone()),
                );
                Err(msg)
            }
        }
    }

    /// Exports the currently visible/filtered/focused asset records as CSV or JSONL.
    pub fn export_visible_assets_structured(
        &mut self,
        dest_path: &Path,
        as_jsonl: bool,
        include_secrets: bool,
    ) -> Result<usize, String> {
        let locale = self.active_locale();
        let records = self.assets.items.clone();
        let attr_cols = self.effective_table_attr_columns();
        let (payload, skipped_secrets) = if as_jsonl {
            export_records_jsonl(&records, include_secrets)
        } else {
            export_records_csv(&records, &attr_cols, include_secrets)
        };
        if let Some(parent) = dest_path.parent()
            && !parent.as_os_str().is_empty()
        {
            let _ = std::fs::create_dir_all(parent);
        }
        std::fs::write(dest_path, payload).map_err(|e| e.to_string())?;
        let exported = records.len().saturating_sub(skipped_secrets);
        let title = match locale {
            Locale::ZhCn => format!(
                "已导出 {exported} 条资产（{}）",
                if as_jsonl { "JSONL" } else { "CSV" }
            ),
            Locale::EnUs => format!(
                "Exported {exported} asset(s) ({})",
                if as_jsonl { "JSONL" } else { "CSV" }
            ),
        };
        let detail = if skipped_secrets > 0 {
            Some(match locale {
                Locale::ZhCn => {
                    format!("{} · 已自动跳过 {skipped_secrets} 项机密资产", dest_path.display())
                }
                Locale::EnUs => {
                    format!("{} · skipped {skipped_secrets} secret asset(s)", dest_path.display())
                }
            })
        } else {
            Some(dest_path.display().to_string())
        };
        self.push_toast(ToastLevel::Success, title, detail);
        Ok(exported)
    }

    /// One-click capture of a Chat code block into the current Session (or Project/Global fallback) Asset Space.
    pub fn save_chat_snippet_to_assets(
        &mut self,
        language: &str,
        code: &str,
    ) -> Result<AssetRecord, String> {
        let locale = self.active_locale();
        let scope = self.default_chat_capture_asset_scope();
        let Some(dir) = self.resolved_asset_dir(scope) else {
            let msg = format!("no asset directory available for scope '{scope}'");
            self.push_toast(
                ToastLevel::Error,
                tr(locale, "Could not save snippet", "保存代码片段失败"),
                Some(msg.clone()),
            );
            return Err(msg);
        };
        let lang = language.trim();
        let first_line = code
            .lines()
            .find(|l| !l.trim().is_empty())
            .map(str::trim)
            .unwrap_or("snippet");
        let snippet_preview: String = first_line.chars().take(42).collect();
        let title = if lang.is_empty() {
            snippet_preview
        } else {
            format!("[{lang}] {snippet_preview}")
        };
        let mut input = NewAssetInput::inline(AssetKind::Snippet, title, code.to_owned());
        if !lang.is_empty() {
            input
                .attrs_json
                .insert("language".to_owned(), json!(lang.to_owned()));
            input.tags.push(lang.to_ascii_lowercase());
        }
        input.tags.push("chat-capture".to_owned());
        match AssetStore::open(&dir, scope).and_then(|s| s.put(input)) {
            Ok(rec) => {
                if self.primary_mode == super::PrimaryMode::Assets {
                    self.refresh_assets_snapshot();
                }
                self.push_toast(
                    ToastLevel::Success,
                    tr(locale, "Saved snippet to Assets", "已保存代码片段到资产"),
                    Some(format!("{} ({})", rec.title, scope.as_str())),
                );
                Ok(rec)
            }
            Err(err) => {
                let msg = err.to_string();
                self.push_toast(
                    ToastLevel::Error,
                    tr(locale, "Could not save snippet", "保存代码片段失败"),
                    Some(msg.clone()),
                );
                Err(msg)
            }
        }
    }

    /// One-click capture of a Chat inline image into the current Session (or Project/Global fallback) Asset Space.
    pub fn save_chat_image_to_assets(
        &mut self,
        path: &Path,
        caption: &str,
    ) -> Result<AssetRecord, String> {
        let locale = self.active_locale();
        let scope = self.default_chat_capture_asset_scope();
        let Some(dir) = self.resolved_asset_dir(scope) else {
            let msg = format!("no asset directory available for scope '{scope}'");
            self.push_toast(
                ToastLevel::Error,
                tr(locale, "Could not save image", "保存图片到资产失败"),
                Some(msg.clone()),
            );
            return Err(msg);
        };
        let title = if !caption.trim().is_empty() {
            caption.trim().to_owned()
        } else {
            path.file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("image.png")
                .to_owned()
        };
        let mut input = NewAssetInput::managed_blob_file(AssetKind::Image, title, path);
        input.tags.push("chat-capture".to_owned());
        match AssetStore::open(&dir, scope).and_then(|s| s.put(input)) {
            Ok(rec) => {
                if self.primary_mode == super::PrimaryMode::Assets {
                    self.refresh_assets_snapshot();
                }
                self.push_toast(
                    ToastLevel::Success,
                    tr(locale, "Saved image to Assets", "已保存图片到资产"),
                    Some(format!("{} ({})", rec.title, scope.as_str())),
                );
                Ok(rec)
            }
            Err(err) => {
                let msg = err.to_string();
                self.push_toast(
                    ToastLevel::Error,
                    tr(locale, "Could not save image", "保存图片到资产失败"),
                    Some(msg.clone()),
                );
                Err(msg)
            }
        }
    }

    // -------------------------------------------------------------------------
    // Structured CSV / JSON / JSONL Import Wizard & Template Persistence
    // -------------------------------------------------------------------------

    #[must_use]
    pub fn list_saved_import_templates(&self) -> Vec<String> {
        let dir = templates_dir();
        let Ok(entries) = std::fs::read_dir(&dir) else {
            return Vec::new();
        };
        let mut names: Vec<String> = entries
            .flatten()
            .filter_map(|e| {
                let p = e.path();
                if p.extension().and_then(|s| s.to_str()) == Some("json") {
                    p.file_stem().and_then(|s| s.to_str()).map(ToOwned::to_owned)
                } else {
                    None
                }
            })
            .collect();
        names.sort();
        names
    }

    pub fn open_structured_import_wizard(&mut self, preloaded_path: Option<PathBuf>) {
        let scope = self.default_write_asset_scope();
        let saved_templates = self.list_saved_import_templates();
        let next_gen = self
            .assets
            .import_wizard
            .as_ref()
            .map_or(1, |w| w.session_gen.wrapping_add(1));
        self.assets.import_wizard = Some(StructuredImportWizardState {
            scope,
            source_path: None,
            table: StructuredTable::default(),
            mode: StructuredImportMode::SimpleTable,
            simple_kind: AssetKind::Entity,
            simple_title_col: String::new(),
            simple_subtype: String::new(),
            simple_dedup_attr: String::new(),
            simple_static_tags: String::new(),
            simple_selected_attrs: Vec::new(),
            template_name: String::new(),
            spec: StructuredImportSpec::default(),
            saved_templates,
            last_report: None,
            last_error: None,
            session_gen: next_gen,
        });
        if let Some(p) = preloaded_path {
            self.load_structured_import_file(&p);
        }
    }

    pub fn close_structured_import_wizard(&mut self) {
        self.assets.import_wizard = None;
    }

    pub fn load_structured_import_file(&mut self, path: &Path) {
        if self.assets.import_wizard.is_none() {
            self.open_structured_import_wizard(None);
        }
        match parse_structured_file(path, StructuredFormat::Auto) {
            Ok(table) => {
                if let Some(wiz) = self.assets.import_wizard.as_mut() {
                    let first_col = table.columns.first().cloned().unwrap_or_default();
                    let all_cols = table.columns.clone();
                    wiz.source_path = Some(path.to_path_buf());
                    wiz.simple_title_col = first_col.clone();
                    wiz.simple_selected_attrs = all_cols.clone();
                    if wiz.spec.nodes.is_empty() && !first_col.is_empty() {
                        // Seed a clean starter 2-node graph spec when at least 2 columns exist.
                        let mut nodes = vec![NodeMappingSpec {
                            alias: "node_1".to_owned(),
                            kind: AssetKind::Entity,
                            title_template: format!("{{{first_col}}}"),
                            summary_template: String::new(),
                            subtype: Some(first_col.clone()),
                            attr_columns: vec![first_col],
                            tag_columns: Vec::new(),
                            static_tags: Vec::new(),
                            dedup_policy: UpsertMatchPolicy::ByKindAndTitle,
                            sensitivity: Sensitivity::Normal,
                        }];
                        let mut edges = Vec::new();
                        if let Some(second_col) = all_cols.get(1) {
                            nodes.push(NodeMappingSpec {
                                alias: "node_2".to_owned(),
                                kind: AssetKind::Entity,
                                title_template: format!("{{{second_col}}}"),
                                summary_template: String::new(),
                                subtype: Some(second_col.clone()),
                                attr_columns: all_cols.clone(),
                                tag_columns: Vec::new(),
                                static_tags: Vec::new(),
                                dedup_policy: UpsertMatchPolicy::ByKindAndTitle,
                                sensitivity: Sensitivity::Normal,
                            });
                            edges.push(EdgeMappingSpec {
                                src_alias: "node_1".to_owned(),
                                rel: "contains".to_owned(),
                                dst_alias: "node_2".to_owned(),
                                state: LinkState::Discovered,
                                note_template: String::new(),
                            });
                        }
                        wiz.spec = StructuredImportSpec {
                            name: path
                                .file_stem()
                                .and_then(|s| s.to_str())
                                .unwrap_or("import")
                                .to_owned(),
                            description: String::new(),
                            nodes,
                            edges,
                        };
                    }
                    wiz.table = table;
                    wiz.last_report = None;
                    wiz.last_error = None;
                    wiz.session_gen = wiz.session_gen.wrapping_add(1);
                }
            }
            Err(err) => {
                if let Some(wiz) = self.assets.import_wizard.as_mut() {
                    wiz.last_error = Some(err.to_string());
                }
            }
        }
    }

    pub fn build_effective_wizard_spec(wiz: &StructuredImportWizardState) -> StructuredImportSpec {
        match wiz.mode {
            StructuredImportMode::SimpleTable => {
                let tags: Vec<String> = wiz
                    .simple_static_tags
                    .split([',', '，'])
                    .map(|s| s.trim().trim_start_matches('#').to_owned())
                    .filter(|s| !s.is_empty())
                    .collect();
                let dedup = (!wiz.simple_dedup_attr.trim().is_empty())
                    .then(|| wiz.simple_dedup_attr.trim().to_owned());
                let subtype = (!wiz.simple_subtype.trim().is_empty())
                    .then(|| wiz.simple_subtype.trim().to_owned());
                StructuredImportSpec::simple_table(
                    wiz.simple_kind,
                    wiz.simple_title_col.clone(),
                    subtype,
                    dedup,
                    wiz.simple_selected_attrs.clone(),
                    tags,
                )
            }
            StructuredImportMode::MultiNodeGraph => wiz.spec.clone(),
        }
    }

    pub fn save_structured_import_template(&mut self, raw_name: &str) -> Result<String, String> {
        let locale = self.active_locale();
        let Some(wiz) = self.assets.import_wizard.as_ref() else {
            return Err("import wizard is not open".to_owned());
        };
        let clean = sanitize_template_name(raw_name);
        let mut spec = Self::build_effective_wizard_spec(wiz);
        spec.name = clean.clone();
        let dir = templates_dir();
        std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        let path = dir.join(format!("{clean}.json"));
        let json_str = serde_json::to_string_pretty(&spec).map_err(|e| e.to_string())?;
        std::fs::write(&path, json_str).map_err(|e| e.to_string())?;
        let updated_list = self.list_saved_import_templates();
        if let Some(w) = self.assets.import_wizard.as_mut() {
            w.saved_templates = updated_list;
            w.template_name = clean.clone();
            w.last_error = None;
        }
        let _ = locale;
        Ok(clean)
    }

    pub fn load_structured_import_template(&mut self, name: &str) -> Result<(), String> {
        let locale = self.active_locale();
        let clean = sanitize_template_name(name);
        let path = templates_dir().join(format!("{clean}.json"));
        let raw = std::fs::read_to_string(&path).map_err(|e| e.to_string())?;
        let spec: StructuredImportSpec =
            serde_json::from_str(&raw).map_err(|e| e.to_string())?;
        if let Some(wiz) = self.assets.import_wizard.as_mut() {
            wiz.template_name = clean.clone();
            if spec.nodes.len() > 1 || !spec.edges.is_empty() {
                wiz.mode = StructuredImportMode::MultiNodeGraph;
            } else if let Some(first) = spec.nodes.first() {
                wiz.mode = StructuredImportMode::SimpleTable;
                wiz.simple_kind = first.kind;
                wiz.simple_title_col = first
                    .title_template
                    .trim()
                    .trim_start_matches('{')
                    .trim_end_matches('}')
                    .to_owned();
                wiz.simple_subtype = first.subtype.clone().unwrap_or_default();
                wiz.simple_dedup_attr = match &first.dedup_policy {
                    UpsertMatchPolicy::ByKindAndAttr { key } => key.clone(),
                    UpsertMatchPolicy::ByKindAndTitle => String::new(),
                };
                wiz.simple_static_tags = first.static_tags.join(", ");
                wiz.simple_selected_attrs = first.attr_columns.clone();
            }
            wiz.spec = spec;
            wiz.last_error = None;
            wiz.session_gen = wiz.session_gen.wrapping_add(1);
        }
        let _ = (locale, clean);
        Ok(())
    }

    pub fn delete_structured_import_template(&mut self, name: &str) {
        let clean = sanitize_template_name(name);
        let path = templates_dir().join(format!("{clean}.json"));
        let _ = std::fs::remove_file(path);
        let updated_list = self.list_saved_import_templates();
        if let Some(wiz) = self.assets.import_wizard.as_mut() {
            wiz.saved_templates = updated_list;
        }
    }

    pub fn execute_structured_import_wizard(&mut self) -> Result<StructuredImportReport, String> {
        let locale = self.active_locale();
        let Some(wiz) = self.assets.import_wizard.clone() else {
            return Err("import wizard is not open".to_owned());
        };
        if wiz.table.rows.is_empty() {
            let msg = tr(
                locale,
                "Please choose a non-empty CSV, JSON, or JSONL file first.",
                "请先选择包含数据的 CSV / JSON / JSONL 文件。",
            )
            .to_owned();
            if let Some(w) = self.assets.import_wizard.as_mut() {
                w.last_error = Some(msg.clone());
            }
            return Err(msg);
        }
        let spec = Self::build_effective_wizard_spec(&wiz);
        let Some(dir) = self.resolved_asset_dir(wiz.scope) else {
            let msg = format!("no asset directory available for scope '{}'", wiz.scope);
            if let Some(w) = self.assets.import_wizard.as_mut() {
                w.last_error = Some(msg.clone());
            }
            return Err(msg);
        };
        let store = match AssetStore::open(&dir, wiz.scope) {
            Ok(s) => s,
            Err(err) => {
                let msg = err.to_string();
                if let Some(w) = self.assets.import_wizard.as_mut() {
                    w.last_error = Some(msg.clone());
                }
                self.push_toast(
                    ToastLevel::Error,
                    tr(locale, "Structured import failed", "结构化导入失败"),
                    Some(msg.clone()),
                );
                return Err(msg);
            }
        };
        let report = match store.import_structured_table(&wiz.table, &spec) {
            Ok(r) => r,
            Err(err) => {
                let msg = err.to_string();
                if let Some(w) = self.assets.import_wizard.as_mut() {
                    w.last_error = Some(msg.clone());
                }
                self.push_toast(
                    ToastLevel::Error,
                    tr(locale, "Structured import failed", "结构化导入失败"),
                    Some(msg.clone()),
                );
                return Err(msg);
            }
        };
        if let Some(w) = self.assets.import_wizard.as_mut() {
            w.last_report = Some(report.clone());
            w.last_error = None;
        }
        // Switch view to Table (or Graph if edges were created) on the target scope for immediate feedback.
        self.assets.scope = wiz.scope;
        if report.edges_upserted > 0 {
            self.assets.scope_filter = AssetScopeFilter::Scoped(wiz.scope);
        }
        self.assets.table_columns_customized = false;
        self.refresh_assets_snapshot();
        let toast_title = match locale {
            Locale::ZhCn => format!(
                "结构化导入完成：新增 {}，合并更新 {}，关联边 {}",
                report.nodes_created, report.nodes_updated, report.edges_upserted
            ),
            Locale::EnUs => format!(
                "Imported: {} created, {} merged, {} links",
                report.nodes_created, report.nodes_updated, report.edges_upserted
            ),
        };
        self.push_toast(ToastLevel::Success, toast_title, None);
        Ok(report)
    }
}

/// Parses inline `attr:key=value` tokens out of a raw search bar string.
#[must_use]
pub(super) fn split_inline_attr_tokens(raw: &str) -> (String, BTreeMap<String, String>) {
    let mut text_parts = Vec::new();
    let mut attrs = BTreeMap::new();
    for tok in raw.split_whitespace() {
        if let Some(rest) = tok
            .strip_prefix("attr:")
            .or_else(|| tok.strip_prefix("ATTR:"))
            && let Some((k, v)) = rest.split_once('=')
        {
            let kt = k.trim();
            let vt = v.trim();
            if !kt.is_empty() && !vt.is_empty() {
                attrs.insert(kt.to_owned(), vt.to_owned());
                continue;
            }
        }
        text_parts.push(tok);
    }
    (text_parts.join(" "), attrs)
}
