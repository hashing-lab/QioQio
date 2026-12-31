//! Desktop state & async actions for local-first Skill & MCP management + best-effort `qioqiod` sync.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;

use gpui_kit::Context;
use qioqio_adapters::{McpProbeResult, McpServerConfig, probe_mcp_server};
use qioqio_profiles::capabilities::{
    CapabilityScope, ConflictPolicy, McpCatalogSnapshot, McpJsonCandidate, McpSecretEntry,
    McpServerRecord, McpTransportKind, RemoteSkillPreview, SkillCandidate, SkillEntry,
    SkillUpdateStatus, apply_skill_update, check_skill_update, copy_external_mcp_to_qioqio,
    copy_external_skill_to_qioqio, create_blank_skill, delete_mcp_secrets, delete_mcp_server,
    delete_owned_skill, discover_all_mcp_servers, discover_all_skills, import_local_skills,
    import_mcp_json_candidates, import_zip_skills, install_remote_skills, parse_mcp_json_preview,
    preview_local_skill_source, preview_remote_skill_source, preview_zip_skill_source,
    read_skill_markdown, resolve_qioqio_home, resolve_runtime_mcp_configs,
    revoke_project_mcp_trust, set_mcp_enabled, set_mcp_secrets, set_skill_enabled,
    trust_project_mcp, update_owned_skill, upsert_mcp_server,
};

use super::*;
use crate::infra::service::LocalSkillInfo;

/// Scope filter shared by the Master-Detail Skills and MCP Settings pages.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum CapabilityScopeFilter {
    #[default]
    All,
    Global,
    Project,
    External,
}

/// Active tab inside the `+ Add Skill` wizard modal.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum SkillAddTab {
    #[default]
    Local,
    RemoteUrl,
    Zip,
    Blank,
}

/// Interactive state for the `+ Add Skill` multi-tab import & creation modal.
#[derive(Debug, Clone)]
pub struct SkillAddModalState {
    pub session_gen: u64,
    pub tab: SkillAddTab,
    pub scope: CapabilityScope,
    pub conflict: ConflictPolicy,
    pub source_input: String,
    pub candidates: Vec<SkillCandidate>,
    pub selected_rel_paths: HashSet<String>,
    pub remote_preview: Option<RemoteSkillPreview>,
    pub loading: bool,
    pub error: Option<String>,
}

/// Active tab inside the `+ Add MCP` wizard modal.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum McpAddTab {
    #[default]
    Form,
    JsonImport,
}

/// Interactive state for the `+ Add / Edit / Import MCP` modal.
#[derive(Debug, Clone)]
pub struct McpAddModalState {
    pub session_gen: u64,
    pub tab: McpAddTab,
    pub editing_original_name: Option<String>,
    pub original_scope: Option<CapabilityScope>,
    pub original_disabled: bool,
    pub existing_env_keys: Vec<String>,
    pub existing_header_keys: Vec<String>,
    pub scope: CapabilityScope,
    pub conflict: ConflictPolicy,
    pub transport: McpTransportKind,
    pub name: String,
    pub command: String,
    pub args_line: String,
    pub cwd: String,
    pub url: String,
    pub env_rows: Vec<(String, String)>,
    pub header_rows: Vec<(String, String)>,
    pub tool_prefix: String,
    pub deferred: bool,
    pub target_agents: Vec<String>,
    pub note: String,
    pub json_candidates: Vec<McpJsonCandidate>,
    pub selected_names: HashSet<String>,
    pub error: Option<String>,
}

/// Live connection probe status for one MCP server row.
#[derive(Debug, Clone)]
pub enum McpProbeState {
    Testing,
    Ok(McpProbeResult),
    Err(String),
}

/// Complete Desktop UI state for `Settings → Skill` and `Settings → MCP`.
#[derive(Debug, Clone, Default)]
pub struct CapabilitiesUiState {
    pub modal_gen_seq: u64,
    pub skills: Vec<SkillEntry>,
    pub skills_scope_filter: CapabilityScopeFilter,
    pub skills_selected_key: Option<String>,
    pub skills_editing: bool,
    pub skills_edit_gen: u64,
    pub skills_edit_draft: String,
    pub skills_update_statuses: HashMap<String, SkillUpdateStatus>,
    pub skills_checking_updates: bool,
    pub skill_add_modal: Option<SkillAddModalState>,
    pub confirm_delete_skill: Option<(CapabilityScope, String, String)>,

    pub mcp_catalog: McpCatalogSnapshot,
    pub mcp_scope_filter: CapabilityScopeFilter,
    pub mcp_selected_key: Option<String>,
    pub mcp_probe_states: HashMap<String, McpProbeState>,
    pub mcp_active_session_dirty: bool,
    pub mcp_add_modal: Option<McpAddModalState>,
    pub mcp_secret_gen: u64,
    pub confirm_delete_mcp: Option<(CapabilityScope, String)>,
}

/// Known ACP agent identifiers offered as opt-in MCP passthrough toggles.
pub const ACP_TARGET_AGENT_OPTIONS: &[(&str, &str)] = &[
    ("claude-code", "Claude Code"),
    ("codex", "Codex"),
    ("antigravity", "Antigravity"),
    ("codebuddy", "CodeBuddy"),
    ("pi", "Pi"),
];

fn split_args_line(raw: &str) -> Vec<String> {
    let mut args = Vec::new();
    let mut cur = String::new();
    let mut in_quote: Option<char> = None;
    let mut escaped = false;
    for ch in raw.chars() {
        if escaped {
            cur.push(ch);
            escaped = false;
            continue;
        }
        if ch == '\\' && in_quote != Some('\'') {
            escaped = true;
            continue;
        }
        if let Some(q) = in_quote {
            if ch == q {
                in_quote = None;
            } else {
                cur.push(ch);
            }
        } else if ch == '"' || ch == '\'' {
            in_quote = Some(ch);
        } else if ch.is_whitespace() {
            if !cur.is_empty() {
                args.push(std::mem::take(&mut cur));
            }
        } else {
            cur.push(ch);
        }
    }
    if !cur.is_empty() {
        args.push(cur);
    }
    args
}

impl DesktopStore {
    /// Refreshes both local-first Skill & MCP catalogs and syncs enabled skills into `local_skills`
    /// so `$skill` Composer completion immediately reflects additions and toggles.
    pub fn refresh_capabilities_catalog(&mut self) {
        let qhome = resolve_qioqio_home();
        let wd = self.active_workdir();
        let skills = discover_all_skills(&qhome, wd.as_deref());

        // Sync enabled, non-shadowed skills into `local_skills` for Composer `$skill` popup.
        let mut composer_skills = Vec::new();
        let mut seen_names = HashSet::new();
        for sk in &skills {
            if !sk.enabled || sk.shadowed_by.is_some() {
                continue;
            }
            if seen_names.insert(sk.name.to_ascii_lowercase()) {
                composer_skills.push(LocalSkillInfo {
                    name: sk.name.clone(),
                    description: sk.description.clone(),
                    source_label: sk.source_label.clone(),
                    path: sk.path.clone(),
                });
            }
        }
        composer_skills.sort_by(|a, b| a.name.cmp(&b.name));
        self.local_skills = composer_skills;

        let mcp_catalog = discover_all_mcp_servers(&qhome, wd.as_deref());

        // Preserve selection if still present, otherwise select first available item.
        if let Some(ref sel) = self.capabilities_ui.skills_selected_key {
            if !skills.iter().any(|s| &s.key == sel) {
                self.capabilities_ui.skills_selected_key = skills.first().map(|s| s.key.clone());
                self.capabilities_ui.skills_editing = false;
            }
        } else {
            self.capabilities_ui.skills_selected_key = skills.first().map(|s| s.key.clone());
        }

        if let Some(ref sel) = self.capabilities_ui.mcp_selected_key {
            if !mcp_catalog.servers.iter().any(|s| &s.key == sel) {
                self.capabilities_ui.mcp_selected_key =
                    mcp_catalog.servers.first().map(|s| s.key.clone());
            }
        } else {
            self.capabilities_ui.mcp_selected_key =
                mcp_catalog.servers.first().map(|s| s.key.clone());
        }

        self.capabilities_ui.skills = skills;
        self.capabilities_ui.mcp_catalog = mcp_catalog;
    }

    pub fn open_skill_add_modal(&mut self, initial_tab: SkillAddTab) {
        self.capabilities_ui.modal_gen_seq = self.capabilities_ui.modal_gen_seq.wrapping_add(1);
        self.capabilities_ui.skill_add_modal = Some(SkillAddModalState {
            session_gen: self.capabilities_ui.modal_gen_seq,
            tab: initial_tab,
            scope: CapabilityScope::Global,
            conflict: ConflictPolicy::Skip,
            source_input: String::new(),
            candidates: Vec::new(),
            selected_rel_paths: HashSet::new(),
            remote_preview: None,
            loading: false,
            error: None,
        });
    }

    pub fn close_skill_add_modal(&mut self) {
        self.capabilities_ui.skill_add_modal = None;
    }

    pub fn preview_skill_local_or_zip_path(&mut self, path: PathBuf, is_zip: bool) {
        let qhome = resolve_qioqio_home();
        let wd = self.active_workdir();
        let scope = self
            .capabilities_ui
            .skill_add_modal
            .as_ref()
            .map_or(CapabilityScope::Global, |m| m.scope);
        let target_root = match scope {
            CapabilityScope::Global => Some(qhome.join("skills")),
            CapabilityScope::Project => wd.as_ref().map(|w| w.join(".qioqio/skills")),
        };
        let res = if is_zip {
            preview_zip_skill_source(&path, target_root.as_deref())
        } else {
            preview_local_skill_source(&path, target_root.as_deref())
        };
        if let Some(modal) = self.capabilities_ui.skill_add_modal.as_mut() {
            modal.source_input = path.display().to_string();
            modal.remote_preview = None;
            modal.loading = false;
            match res {
                Ok(cands) => {
                    modal.selected_rel_paths = cands.iter().map(|c| c.rel_path.clone()).collect();
                    modal.candidates = cands;
                    modal.error = None;
                }
                Err(err) => {
                    modal.candidates.clear();
                    modal.selected_rel_paths.clear();
                    modal.error = Some(err.to_string());
                }
            }
        }
    }

    pub fn open_mcp_add_modal(&mut self, initial_tab: McpAddTab) {
        self.capabilities_ui.modal_gen_seq = self.capabilities_ui.modal_gen_seq.wrapping_add(1);
        self.capabilities_ui.mcp_add_modal = Some(McpAddModalState {
            session_gen: self.capabilities_ui.modal_gen_seq,
            tab: initial_tab,
            editing_original_name: None,
            original_scope: None,
            original_disabled: false,
            existing_env_keys: Vec::new(),
            existing_header_keys: Vec::new(),
            scope: CapabilityScope::Global,
            conflict: ConflictPolicy::Skip,
            transport: McpTransportKind::Stdio,
            name: String::new(),
            command: String::new(),
            args_line: String::new(),
            cwd: String::new(),
            url: String::new(),
            env_rows: Vec::new(),
            header_rows: Vec::new(),
            tool_prefix: String::new(),
            deferred: false,
            target_agents: Vec::new(),
            note: String::new(),
            json_candidates: Vec::new(),
            selected_names: HashSet::new(),
            error: None,
        });
    }

    pub fn open_mcp_edit_modal(&mut self, scope: CapabilityScope, rec: &McpServerRecord) {
        self.capabilities_ui.modal_gen_seq = self.capabilities_ui.modal_gen_seq.wrapping_add(1);
        self.capabilities_ui.mcp_add_modal = Some(McpAddModalState {
            session_gen: self.capabilities_ui.modal_gen_seq,
            tab: McpAddTab::Form,
            editing_original_name: Some(rec.name.clone()),
            original_scope: Some(scope),
            original_disabled: rec.disabled,
            existing_env_keys: rec.env_keys.clone(),
            existing_header_keys: rec.header_keys.clone(),
            scope,
            conflict: ConflictPolicy::Overwrite,
            transport: rec.transport,
            name: rec.name.clone(),
            command: rec.command.clone().unwrap_or_default(),
            args_line: rec.args.join(" "),
            cwd: rec.cwd.clone().unwrap_or_default(),
            url: rec.url.clone().unwrap_or_default(),
            env_rows: Vec::new(),
            header_rows: Vec::new(),
            tool_prefix: rec.tool_prefix.clone().unwrap_or_default(),
            deferred: rec.deferred,
            target_agents: rec.target_agents.clone(),
            note: rec.note.clone().unwrap_or_default(),
            json_candidates: Vec::new(),
            selected_names: HashSet::new(),
            error: None,
        });
    }

    pub fn close_mcp_add_modal(&mut self) {
        self.capabilities_ui.mcp_add_modal = None;
    }

    pub fn preview_mcp_json_text(&mut self, raw_json: &str) {
        let qhome = resolve_qioqio_home();
        let wd = self.active_workdir();
        let scope = self
            .capabilities_ui
            .mcp_add_modal
            .as_ref()
            .map_or(CapabilityScope::Global, |m| m.scope);
        match parse_mcp_json_preview(raw_json, &qhome, wd.as_deref(), scope) {
            Ok(cands) => {
                if let Some(modal) = self.capabilities_ui.mcp_add_modal.as_mut() {
                    modal.selected_names = cands.iter().map(|c| c.record.name.clone()).collect();
                    modal.json_candidates = cands;
                    modal.error = None;
                }
            }
            Err(err) => {
                if let Some(modal) = self.capabilities_ui.mcp_add_modal.as_mut() {
                    modal.json_candidates.clear();
                    modal.selected_names.clear();
                    modal.error = Some(err.to_string());
                }
            }
        }
    }

    pub fn start_editing_selected_skill(&mut self) {
        if let Some(sel_key) = self.capabilities_ui.skills_selected_key.clone() {
            self.start_editing_skill_by_key(&sel_key);
        }
    }

    pub fn start_editing_skill_by_key(&mut self, key: &str) {
        let Some(entry) = self
            .capabilities_ui
            .skills
            .iter()
            .find(|s| s.key == key && !s.read_only)
            .cloned()
        else {
            return;
        };
        match read_skill_markdown(&entry.path) {
            Ok(md) => {
                self.capabilities_ui.skills_selected_key = Some(entry.key);
                self.capabilities_ui.skills_edit_gen =
                    self.capabilities_ui.skills_edit_gen.wrapping_add(1);
                self.capabilities_ui.skills_edit_draft = md;
                self.capabilities_ui.skills_editing = true;
            }
            Err(err) => {
                self.push_toast(
                    ToastLevel::Error,
                    "Failed reading SKILL.md",
                    Some(err.to_string()),
                );
            }
        }
    }

    pub(crate) fn mark_mcp_changed_for_active_session(&mut self) {
        if self.active_harness_bridge.is_some() {
            self.capabilities_ui.mcp_active_session_dirty = true;
        }
    }
}

impl AppState {
    /// Asynchronously fetches and previews Skills from a GitHub repo, Git URL, or HTTPS raw URL.
    pub fn preview_remote_skill_url(&mut self, raw_url: String, cx: &mut Context<Self>) {
        let trimmed = raw_url.trim().to_owned();
        if trimmed.is_empty() {
            if let Some(modal) = self.store.capabilities_ui.skill_add_modal.as_mut() {
                modal.error = Some("Please enter a GitHub repo or HTTPS SKILL.md URL".into());
            }
            cx.notify();
            return;
        }
        let qhome = resolve_qioqio_home();
        let wd = self.store.active_workdir();
        let scope = self
            .store
            .capabilities_ui
            .skill_add_modal
            .as_ref()
            .map_or(CapabilityScope::Global, |m| m.scope);
        let target_root = match scope {
            CapabilityScope::Global => Some(qhome.join("skills")),
            CapabilityScope::Project => wd.as_ref().map(|w| w.join(".qioqio/skills")),
        };
        if let Some(modal) = self.store.capabilities_ui.skill_add_modal.as_mut() {
            modal.source_input = trimmed.clone();
            modal.loading = true;
            modal.error = None;
            modal.candidates.clear();
            modal.remote_preview = None;
        }
        cx.notify();

        let rt = self.store.runtime.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        rt.spawn(async move {
            let res = preview_remote_skill_source(&trimmed, target_root.as_deref()).await;
            let _ = tx.send(res);
        });
        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            if let Ok(result) = rx.await {
                let _ = weak.update(cx, |this, cx| {
                    if let Some(modal) = this.store.capabilities_ui.skill_add_modal.as_mut() {
                        modal.loading = false;
                        match result {
                            Ok(preview) => {
                                modal.selected_rel_paths =
                                    preview.candidates.iter().map(|c| c.rel_path.clone()).collect();
                                modal.candidates = preview.candidates.clone();
                                modal.remote_preview = Some(preview);
                                modal.error = None;
                            }
                            Err(err) => {
                                modal.error = Some(err.to_string());
                            }
                        }
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// Commits installation from the open Skill Add modal (Local, Zip, Remote, or Blank).
    pub fn confirm_skill_add_modal(
        &mut self,
        blank_slug: Option<String>,
        blank_name: Option<String>,
        blank_desc: Option<String>,
        blank_body: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let Some(modal) = self.store.capabilities_ui.skill_add_modal.clone() else {
            return;
        };
        let qhome = resolve_qioqio_home();
        let wd = self.store.active_workdir();
        let locale = self.store.active_locale();

        if modal.tab == SkillAddTab::Blank {
            let slug = blank_slug.unwrap_or_default();
            match create_blank_skill(
                &qhome,
                wd.as_deref(),
                modal.scope,
                &slug,
                blank_name.as_deref(),
                blank_desc.as_deref().unwrap_or(""),
                blank_body.as_deref(),
                modal.conflict,
            ) {
                Ok(entry) => {
                    self.store.capabilities_ui.skill_add_modal = None;
                    self.store.refresh_capabilities_catalog();
                    self.store.capabilities_ui.skills_selected_key = Some(entry.key.clone());
                    if modal.scope == CapabilityScope::Global {
                        self.best_effort_sync_skill_to_qioqiod(entry, cx);
                    }
                }
                Err(err) => {
                    if let Some(m) = self.store.capabilities_ui.skill_add_modal.as_mut() {
                        m.error = Some(err.to_string());
                    }
                }
            }
            cx.notify();
            return;
        }

        let selected: Vec<String> = modal.selected_rel_paths.iter().cloned().collect();
        if selected.is_empty() {
            if let Some(m) = self.store.capabilities_ui.skill_add_modal.as_mut() {
                m.error = Some(
                    tr(
                        locale,
                        "Select at least one skill candidate first.",
                        "请先预览并勾选至少一个候选 Skill。",
                    )
                    .to_owned(),
                );
            }
            cx.notify();
            return;
        }

        let res = match modal.tab {
            SkillAddTab::Local => import_local_skills(
                &PathBuf::from(&modal.source_input),
                Some(&selected),
                &qhome,
                wd.as_deref(),
                modal.scope,
                modal.conflict,
            ),
            SkillAddTab::Zip => import_zip_skills(
                &PathBuf::from(&modal.source_input),
                Some(&selected),
                &qhome,
                wd.as_deref(),
                modal.scope,
                modal.conflict,
            ),
            SkillAddTab::RemoteUrl => {
                if let Some(ref preview) = modal.remote_preview {
                    install_remote_skills(
                        preview,
                        Some(&selected),
                        &qhome,
                        wd.as_deref(),
                        modal.scope,
                        modal.conflict,
                    )
                } else {
                    Err(qioqio_profiles::capabilities::CapabilityError::Validation(
                        "Preview the remote URL before installing".into(),
                    ))
                }
            }
            SkillAddTab::Blank => unreachable!(),
        };

        match res {
            Ok(report) => {
                let installed_n = report.installed.len();
                let skipped_n = report.skipped.len();
                let first_slug = report.installed.first().map(|o| o.slug.clone());
                self.store.capabilities_ui.skill_add_modal = None;
                self.store.refresh_capabilities_catalog();
                if let Some(slug) = first_slug
                    && let Some(entry) = self
                        .store
                        .capabilities_ui
                        .skills
                        .iter()
                        .find(|s| s.scope == Some(modal.scope) && s.slug == slug)
                        .cloned()
                {
                    self.store.capabilities_ui.skills_selected_key = Some(entry.key.clone());
                    if modal.scope == CapabilityScope::Global {
                        self.best_effort_sync_skill_to_qioqiod(entry, cx);
                    }
                }
                self.store.push_toast(
                    if installed_n > 0 {
                        ToastLevel::Success
                    } else {
                        ToastLevel::Warning
                    },
                    match locale {
                        Locale::ZhCn => {
                            format!("已安装 {installed_n} 个 Skill（跳过 {skipped_n} 个）")
                        }
                        Locale::EnUs => {
                            format!("Installed {installed_n} skill(s) ({skipped_n} skipped)")
                        }
                    },
                    report.errors.first().and_then(|e| e.message.clone()),
                );
            }
            Err(err) => {
                if let Some(m) = self.store.capabilities_ui.skill_add_modal.as_mut() {
                    m.error = Some(err.to_string());
                }
            }
        }
        cx.notify();
    }

    /// Saves inline edits to the currently selected QioQio-owned Skill.
    pub fn save_editing_selected_skill(&mut self, markdown: String, cx: &mut Context<Self>) {
        let Some(sel_key) = self.store.capabilities_ui.skills_selected_key.clone() else {
            return;
        };
        let Some(entry) = self
            .store
            .capabilities_ui
            .skills
            .iter()
            .find(|s| s.key == sel_key && !s.read_only)
            .cloned()
        else {
            return;
        };
        let Some(scope) = entry.scope else {
            return;
        };
        let qhome = resolve_qioqio_home();
        let wd = self.store.active_workdir();
        match update_owned_skill(&qhome, wd.as_deref(), scope, &entry.slug, &markdown) {
            Ok(_) => {
                self.store.capabilities_ui.skills_editing = false;
                self.store.refresh_capabilities_catalog();
                if scope == CapabilityScope::Global
                    && let Some(updated) = self
                        .store
                        .capabilities_ui
                        .skills
                        .iter()
                        .find(|s| s.scope == Some(CapabilityScope::Global) && s.slug == entry.slug)
                        .cloned()
                {
                    self.best_effort_sync_skill_to_qioqiod(updated, cx);
                }
            }
            Err(err) => {
                self.store.push_toast(
                    ToastLevel::Error,
                    "Failed saving SKILL.md",
                    Some(err.to_string()),
                );
            }
        }
        cx.notify();
    }

    /// Toggles enabled/disabled state for a skill and refreshes `$skill` composer catalog immediately.
    pub fn toggle_skill_enabled(
        &mut self,
        skill_name: String,
        scope: CapabilityScope,
        enabled: bool,
        cx: &mut Context<Self>,
    ) {
        let qhome = resolve_qioqio_home();
        let wd = self.store.active_workdir();
        match set_skill_enabled(&qhome, wd.as_deref(), scope, &skill_name, enabled) {
            Ok(()) => {
                self.store.refresh_capabilities_catalog();
            }
            Err(err) => {
                self.store.push_toast(
                    ToastLevel::Error,
                    "Failed updating skill state",
                    Some(err.to_string()),
                );
            }
        }
        cx.notify();
    }

    /// Copies a read-only external/workspace Skill into QioQio Global or Project scope.
    pub fn copy_external_skill(
        &mut self,
        source_dir: PathBuf,
        target_scope: CapabilityScope,
        cx: &mut Context<Self>,
    ) {
        let qhome = resolve_qioqio_home();
        let wd = self.store.active_workdir();
        match copy_external_skill_to_qioqio(
            &qhome,
            wd.as_deref(),
            &source_dir,
            target_scope,
            ConflictPolicy::Rename,
        ) {
            Ok(copied) => {
                self.store.refresh_capabilities_catalog();
                self.store.capabilities_ui.skills_selected_key = Some(copied.key.clone());
                if target_scope == CapabilityScope::Global {
                    self.best_effort_sync_skill_to_qioqiod(copied, cx);
                }
            }
            Err(err) => {
                self.store.push_toast(
                    ToastLevel::Error,
                    "Failed copying skill",
                    Some(err.to_string()),
                );
            }
        }
        cx.notify();
    }

    /// Deletes a confirmed QioQio-owned Skill directory.
    pub fn confirm_delete_skill(&mut self, cx: &mut Context<Self>) {
        let Some((scope, slug, _display_name)) =
            self.store.capabilities_ui.confirm_delete_skill.take()
        else {
            return;
        };
        let qhome = resolve_qioqio_home();
        let wd = self.store.active_workdir();
        match delete_owned_skill(&qhome, wd.as_deref(), scope, &slug) {
            Ok(()) => {
                self.store.capabilities_ui.skills_editing = false;
                self.store.refresh_capabilities_catalog();
                if scope == CapabilityScope::Global
                    && self.store.http_client.gateway_config().is_some()
                {
                    let (rt, client) = (self.store.runtime.clone(), self.store.http_client.clone());
                    let slug_bg = slug.clone();
                    rt.spawn(async move {
                        let _ = client.delete_qioqio_skill(&slug_bg).await;
                    });
                }
            }
            Err(err) => {
                self.store.push_toast(
                    ToastLevel::Error,
                    "Failed deleting skill",
                    Some(err.to_string()),
                );
            }
        }
        cx.notify();
    }

    /// Checks upstream updates for all remote-tracked QioQio Skills.
    pub fn check_all_skill_updates(&mut self, cx: &mut Context<Self>) {
        let tracked: Vec<SkillEntry> = self
            .store
            .capabilities_ui
            .skills
            .iter()
            .filter(|s| !s.read_only && s.upstream.is_some())
            .cloned()
            .collect();
        if tracked.is_empty() {
            self.store.push_toast(
                ToastLevel::Info,
                tr(
                    self.store.active_locale(),
                    "No remote-tracked skills to check.",
                    "当前没有来自远程 URL / GitHub 的可检查更新 Skill。",
                ),
                None,
            );
            cx.notify();
            return;
        }
        self.store.capabilities_ui.skills_checking_updates = true;
        cx.notify();

        let rt = self.store.runtime.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        rt.spawn(async move {
            let mut results = Vec::with_capacity(tracked.len());
            for sk in tracked {
                let st = check_skill_update(&sk).await;
                results.push((sk.key, st));
            }
            let _ = tx.send(results);
        });
        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            if let Ok(results) = rx.await {
                let _ = weak.update(cx, |this, cx| {
                    this.store.capabilities_ui.skills_checking_updates = false;
                    let mut avail = 0usize;
                    for (k, st) in results {
                        if matches!(st, SkillUpdateStatus::UpdateAvailable { .. }) {
                            avail += 1;
                        }
                        this.store
                            .capabilities_ui
                            .skills_update_statuses
                            .insert(k, st);
                    }
                    let locale = this.store.active_locale();
                    this.store.push_toast(
                        ToastLevel::Info,
                        match locale {
                            Locale::ZhCn => {
                                if avail > 0 {
                                    format!("检测到 {avail} 个 Skill 有可用更新")
                                } else {
                                    "所有远程 Skill 均已是最新版本".to_owned()
                                }
                            }
                            Locale::EnUs => {
                                if avail > 0 {
                                    format!("{avail} skill update(s) available")
                                } else {
                                    "All tracked skills are up to date".to_owned()
                                }
                            }
                        },
                        None,
                    );
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// Applies an available upstream update for a single tracked Skill.
    pub fn apply_skill_update_for_key(&mut self, key: String, cx: &mut Context<Self>) {
        let Some(entry) = self
            .store
            .capabilities_ui
            .skills
            .iter()
            .find(|s| s.key == key)
            .cloned()
        else {
            return;
        };
        let Some(SkillUpdateStatus::UpdateAvailable {
            remote_hash,
            remote_version,
            remote_markdown,
            ..
        }) = self
            .store
            .capabilities_ui
            .skills_update_statuses
            .get(&key)
            .cloned()
        else {
            return;
        };
        let qhome = resolve_qioqio_home();
        let wd = self.store.active_workdir();
        match apply_skill_update(
            &qhome,
            wd.as_deref(),
            &entry,
            &remote_markdown,
            &remote_hash,
            remote_version.as_deref(),
        ) {
            Ok(_) => {
                self.store.capabilities_ui.skills_update_statuses.insert(
                    key,
                    SkillUpdateStatus::UpToDate {
                        checked_at: qioqio_profiles::capabilities::now_unix_ms(),
                    },
                );
                self.store.refresh_capabilities_catalog();
                self.store.push_toast(
                    ToastLevel::Success,
                    format!("Updated skill ${}", entry.name),
                    None,
                );
            }
            Err(err) => {
                self.store.push_toast(
                    ToastLevel::Error,
                    "Failed updating skill",
                    Some(err.to_string()),
                );
            }
        }
        cx.notify();
    }

    fn best_effort_sync_skill_to_qioqiod(&self, entry: SkillEntry, cx: &mut Context<Self>) {
        if self.store.http_client.gateway_config().is_none() {
            return;
        }
        let Ok(raw_md) = read_skill_markdown(&entry.path) else {
            return;
        };
        let (rt, client) = (self.store.runtime.clone(), self.store.http_client.clone());
        let weak = cx.entity().downgrade();
        let (tx, rx) = tokio::sync::oneshot::channel();
        rt.spawn(async move {
            let _ = client
                .upsert_qioqio_skill(&entry.slug, &entry.name, &entry.description, &raw_md)
                .await;
            let snap = client.fetch_capabilities_snapshot().await;
            let _ = tx.send(snap);
        });
        cx.spawn(async move |_, cx| {
            if let Ok(Ok(snap)) = rx.await {
                let _ = weak.update(cx, |this, cx| {
                    this.store.live_capabilities = Some(snap);
                    cx.notify();
                });
            }
        })
        .detach();
    }

    // -------------------------------------------------------------------------
    // MCP Server Operations (Local SSOT + 0600 Secrets + Live Probe + qioqiod Sync)
    // -------------------------------------------------------------------------

    /// Saves the structured MCP form from the Add/Edit modal.
    #[allow(clippy::too_many_arguments)]
    pub fn confirm_mcp_form_modal(
        &mut self,
        name: String,
        command: String,
        args_line: String,
        cwd: String,
        url: String,
        tool_prefix: String,
        note: String,
        env_text: String,
        headers_text: String,
        cx: &mut Context<Self>,
    ) {
        let Some(modal) = self.store.capabilities_ui.mcp_add_modal.clone() else {
            return;
        };
        let qhome = resolve_qioqio_home();
        let wd = self.store.active_workdir();

        let is_editing = modal.editing_original_name.is_some();
        let orig_scope = modal.original_scope.unwrap_or(modal.scope);
        let (parsed_env_keys, parsed_env_map) = parse_multiline_kv(&env_text);
        let (parsed_header_keys, parsed_hdr_map) = parse_multiline_kv(&headers_text);

        let mut env_keys = if is_editing {
            modal.existing_env_keys.clone()
        } else {
            Vec::new()
        };
        for k in parsed_env_keys {
            if !env_keys.contains(&k) {
                env_keys.push(k);
            }
        }
        let mut header_keys = if is_editing {
            modal.existing_header_keys.clone()
        } else {
            Vec::new()
        };
        for k in parsed_header_keys {
            if !header_keys.contains(&k) {
                header_keys.push(k);
            }
        }

        let clean_name = name.trim().to_owned();
        let record = McpServerRecord {
            name: clean_name.clone(),
            transport: modal.transport,
            command: (modal.transport == McpTransportKind::Stdio)
                .then(|| command.trim().to_owned())
                .filter(|s| !s.is_empty()),
            args: if modal.transport == McpTransportKind::Stdio {
                split_args_line(&args_line)
            } else {
                Vec::new()
            },
            cwd: (modal.transport == McpTransportKind::Stdio)
                .then(|| cwd.trim().to_owned())
                .filter(|s| !s.is_empty()),
            url: (modal.transport != McpTransportKind::Stdio)
                .then(|| url.trim().to_owned())
                .filter(|s| !s.is_empty()),
            env_keys,
            header_keys,
            tool_prefix: Some(tool_prefix.trim().to_owned()).filter(|s| !s.is_empty()),
            deferred: modal.deferred,
            disabled: if is_editing {
                modal.original_disabled
            } else {
                false
            },
            target_agents: modal.target_agents.clone(),
            note: Some(note.trim().to_owned()).filter(|s| !s.is_empty()),
        };

        let is_rename_or_move = modal
            .editing_original_name
            .as_deref()
            .is_some_and(|orig| orig != clean_name || orig_scope != modal.scope);

        // Preserve & migrate existing 0600 secrets BEFORE any rename/scope deletion.
        let mut merged_env = BTreeMap::new();
        let mut merged_hdr = BTreeMap::new();
        if let Some(orig) = modal.editing_original_name.as_deref()
            && let Some(existing_sec) =
                load_existing_mcp_secrets(&qhome, wd.as_deref(), orig_scope, orig)
        {
            merged_env = existing_sec.env;
            merged_hdr = existing_sec.headers;
        }
        let has_new_secret_input = !parsed_env_map.is_empty() || !parsed_hdr_map.is_empty();
        merged_env.extend(parsed_env_map);
        merged_hdr.extend(parsed_hdr_map);
        let secrets = if (is_rename_or_move || has_new_secret_input)
            && (!merged_env.is_empty() || !merged_hdr.is_empty())
        {
            Some(McpSecretEntry {
                env: merged_env.clone(),
                headers: merged_hdr.clone(),
            })
        } else {
            None
        };

        match upsert_mcp_server(&qhome, wd.as_deref(), modal.scope, record.clone(), secrets) {
            Ok(_) => {
                // Delete old entry & old secret key only AFTER the new entry + migrated secrets succeed.
                if is_rename_or_move
                    && let Some(ref orig) = modal.editing_original_name
                {
                    let _ = delete_mcp_server(&qhome, wd.as_deref(), orig_scope, orig);
                }
                self.store.capabilities_ui.mcp_add_modal = None;
                self.store.mark_mcp_changed_for_active_session();
                self.store.refresh_capabilities_catalog();
                let new_key = format!("{}:{}", modal.scope.as_str(), clean_name);
                self.store.capabilities_ui.mcp_selected_key = Some(new_key);
                if modal.scope == CapabilityScope::Global {
                    self.best_effort_sync_mcp_to_qioqiod(record, merged_env, merged_hdr, cx);
                }
            }
            Err(err) => {
                if let Some(m) = self.store.capabilities_ui.mcp_add_modal.as_mut() {
                    m.error = Some(err.to_string());
                }
            }
        }
        cx.notify();
    }

    /// Commits selected candidates from the JSON Import tab of the MCP modal.
    pub fn confirm_mcp_json_import_modal(&mut self, cx: &mut Context<Self>) {
        let Some(modal) = self.store.capabilities_ui.mcp_add_modal.clone() else {
            return;
        };
        let selected: Vec<String> = modal.selected_names.iter().cloned().collect();
        if selected.is_empty() {
            if let Some(m) = self.store.capabilities_ui.mcp_add_modal.as_mut() {
                m.error = Some("Select at least one MCP server to import.".into());
            }
            cx.notify();
            return;
        }
        let qhome = resolve_qioqio_home();
        let wd = self.store.active_workdir();
        match import_mcp_json_candidates(
            &modal.json_candidates,
            Some(&selected),
            &qhome,
            wd.as_deref(),
            modal.scope,
            modal.conflict,
        ) {
            Ok(report) => {
                let imp_n = report.imported.len();
                let skip_n = report.skipped.len();
                let first_name = report.imported.first().map(|o| o.name.clone());
                self.store.capabilities_ui.mcp_add_modal = None;
                self.store.mark_mcp_changed_for_active_session();
                self.store.refresh_capabilities_catalog();
                if let Some(name) = first_name {
                    self.store.capabilities_ui.mcp_selected_key =
                        Some(format!("{}:{name}", modal.scope.as_str()));
                }
                if modal.scope == CapabilityScope::Global {
                    for cand in &modal.json_candidates {
                        if report.imported.iter().any(|o| o.name == cand.record.name) {
                            self.best_effort_sync_mcp_to_qioqiod(
                                cand.record.clone(),
                                cand.secret_env.clone(),
                                cand.secret_headers.clone(),
                                cx,
                            );
                        }
                    }
                }
                let locale = self.store.active_locale();
                self.store.push_toast(
                    if imp_n > 0 {
                        ToastLevel::Success
                    } else {
                        ToastLevel::Warning
                    },
                    match locale {
                        Locale::ZhCn => format!("已导入 {imp_n} 个 MCP（跳过 {skip_n} 个）"),
                        Locale::EnUs => format!("Imported {imp_n} MCP server(s) ({skip_n} skipped)"),
                    },
                    report.errors.first().and_then(|e| e.message.clone()),
                );
            }
            Err(err) => {
                if let Some(m) = self.store.capabilities_ui.mcp_add_modal.as_mut() {
                    m.error = Some(err.to_string());
                }
            }
        }
        cx.notify();
    }

    pub fn toggle_mcp_enabled(
        &mut self,
        scope: CapabilityScope,
        server_name: String,
        enabled: bool,
        cx: &mut Context<Self>,
    ) {
        let qhome = resolve_qioqio_home();
        let wd = self.store.active_workdir();
        match set_mcp_enabled(&qhome, wd.as_deref(), scope, &server_name, enabled) {
            Ok(()) => {
                self.store.mark_mcp_changed_for_active_session();
                self.store.refresh_capabilities_catalog();
            }
            Err(err) => {
                self.store.push_toast(
                    ToastLevel::Error,
                    "Failed updating MCP server",
                    Some(err.to_string()),
                );
            }
        }
        cx.notify();
    }

    pub fn copy_external_mcp(
        &mut self,
        source_record: McpServerRecord,
        target_scope: CapabilityScope,
        cx: &mut Context<Self>,
    ) {
        let qhome = resolve_qioqio_home();
        let wd = self.store.active_workdir();
        match copy_external_mcp_to_qioqio(
            &qhome,
            wd.as_deref(),
            &source_record,
            target_scope,
            ConflictPolicy::Rename,
        ) {
            Ok(saved) => {
                self.store.mark_mcp_changed_for_active_session();
                self.store.refresh_capabilities_catalog();
                self.store.capabilities_ui.mcp_selected_key =
                    Some(format!("{}:{}", target_scope.as_str(), saved.name));
                if target_scope == CapabilityScope::Global {
                    self.best_effort_sync_mcp_to_qioqiod(
                        saved,
                        BTreeMap::new(),
                        BTreeMap::new(),
                        cx,
                    );
                }
            }
            Err(err) => {
                self.store.push_toast(
                    ToastLevel::Error,
                    "Failed importing external MCP",
                    Some(err.to_string()),
                );
            }
        }
        cx.notify();
    }

    pub fn confirm_delete_mcp(&mut self, cx: &mut Context<Self>) {
        let Some((scope, name)) = self.store.capabilities_ui.confirm_delete_mcp.take() else {
            return;
        };
        let qhome = resolve_qioqio_home();
        let wd = self.store.active_workdir();
        match delete_mcp_server(&qhome, wd.as_deref(), scope, &name) {
            Ok(_) => {
                self.store.mark_mcp_changed_for_active_session();
                self.store.refresh_capabilities_catalog();
                if scope == CapabilityScope::Global
                    && self.store.http_client.gateway_config().is_some()
                {
                    let (rt, client) = (self.store.runtime.clone(), self.store.http_client.clone());
                    let id = format!("qioqio-mcp-{name}");
                    rt.spawn(async move {
                        let _ = client.delete_external_mcp(&id).await;
                    });
                }
            }
            Err(err) => {
                self.store.push_toast(
                    ToastLevel::Error,
                    "Failed deleting MCP server",
                    Some(err.to_string()),
                );
            }
        }
        cx.notify();
    }

    /// Adds or updates a private `0600` env or HTTP header secret for an MCP server.
    pub fn add_mcp_secret_kv(
        &mut self,
        scope: CapabilityScope,
        server_name: String,
        is_header: bool,
        key: String,
        value: String,
        cx: &mut Context<Self>,
    ) {
        let clean_key = key.trim().to_owned();
        if clean_key.is_empty() || value.is_empty() {
            self.store.push_toast(
                ToastLevel::Warning,
                "Secret key and value cannot be empty",
                None,
            );
            cx.notify();
            return;
        }
        let qhome = resolve_qioqio_home();
        let wd = self.store.active_workdir();
        let mut entry = load_existing_mcp_secrets(&qhome, wd.as_deref(), scope, &server_name)
            .unwrap_or_default();
        if entry.env.is_empty()
            && entry.headers.is_empty()
            && let Some(existing) = resolve_runtime_mcp_configs(&qhome, wd.as_deref(), false, None)
                .into_iter()
                .find(|s| s.scope == scope && s.record.name == server_name)
        {
            entry.env = existing.env;
            entry.headers = existing.headers;
        }
        if is_header {
            entry.headers.insert(clean_key.clone(), value);
        } else {
            entry.env.insert(clean_key.clone(), value);
        }
        match set_mcp_secrets(&qhome, wd.as_deref(), scope, &server_name, entry.clone()) {
            Ok(_) => {
                // Also record key name in server record so config metadata stays accurate.
                if let Some(item) = self
                    .store
                    .capabilities_ui
                    .mcp_catalog
                    .servers
                    .iter()
                    .find(|s| s.scope == Some(scope) && s.config.name == server_name)
                    .cloned()
                {
                    let mut rec = item.config;
                    if is_header {
                        if !rec.header_keys.contains(&clean_key) {
                            rec.header_keys.push(clean_key.clone());
                        }
                    } else if !rec.env_keys.contains(&clean_key) {
                        rec.env_keys.push(clean_key.clone());
                    }
                    let _ = upsert_mcp_server(&qhome, wd.as_deref(), scope, rec, None);
                }
                self.store.capabilities_ui.mcp_secret_gen =
                    self.store.capabilities_ui.mcp_secret_gen.wrapping_add(1);
                self.store.mark_mcp_changed_for_active_session();
                self.store.refresh_capabilities_catalog();
            }
            Err(err) => {
                self.store.push_toast(
                    ToastLevel::Error,
                    "Failed storing MCP secret",
                    Some(err.to_string()),
                );
            }
        }
        cx.notify();
    }

    pub fn clear_mcp_secrets(
        &mut self,
        scope: CapabilityScope,
        server_name: String,
        cx: &mut Context<Self>,
    ) {
        let qhome = resolve_qioqio_home();
        let wd = self.store.active_workdir();
        let _ = delete_mcp_secrets(&qhome, wd.as_deref(), scope, &server_name);
        self.store.mark_mcp_changed_for_active_session();
        self.store.refresh_capabilities_catalog();
        cx.notify();
    }

    /// Toggles opt-in ACP target agent passthrough on a QioQio-managed MCP server.
    pub fn toggle_mcp_target_agent(
        &mut self,
        scope: CapabilityScope,
        server_name: String,
        agent_id: String,
        cx: &mut Context<Self>,
    ) {
        let qhome = resolve_qioqio_home();
        let wd = self.store.active_workdir();
        let Some(item) = self
            .store
            .capabilities_ui
            .mcp_catalog
            .servers
            .iter()
            .find(|s| s.scope == Some(scope) && s.config.name == server_name)
            .cloned()
        else {
            return;
        };
        let mut rec = item.config;
        if let Some(pos) = rec.target_agents.iter().position(|a| a == &agent_id) {
            rec.target_agents.remove(pos);
        } else {
            rec.target_agents.push(agent_id);
        }
        match upsert_mcp_server(&qhome, wd.as_deref(), scope, rec, None) {
            Ok(_) => {
                self.store.refresh_capabilities_catalog();
            }
            Err(err) => {
                self.store.push_toast(
                    ToastLevel::Error,
                    "Failed updating ACP target agents",
                    Some(err.to_string()),
                );
            }
        }
        cx.notify();
    }

    pub fn trust_active_project_mcp(&mut self, cx: &mut Context<Self>) {
        let Some(ws) = self.store.active_workdir() else {
            return;
        };
        let qhome = resolve_qioqio_home();
        match trust_project_mcp(&qhome, &ws) {
            Ok(_) => {
                self.store.mark_mcp_changed_for_active_session();
                self.store.refresh_capabilities_catalog();
            }
            Err(err) => {
                self.store.push_toast(
                    ToastLevel::Error,
                    "Failed trusting project .mcp.json",
                    Some(err.to_string()),
                );
            }
        }
        cx.notify();
    }

    pub fn revoke_active_project_mcp_trust(&mut self, cx: &mut Context<Self>) {
        let Some(ws) = self.store.active_workdir() else {
            return;
        };
        let qhome = resolve_qioqio_home();
        let _ = revoke_project_mcp_trust(&qhome, &ws);
        self.store.mark_mcp_changed_for_active_session();
        self.store.refresh_capabilities_catalog();
        cx.notify();
    }

    /// Probes any QioQio-managed MCP server live (`stdio` / `streamable_http` / `sse`) without
    /// requiring `qioqiod`, discovering its tools, resources, prompts, and latency.
    pub fn test_mcp_server(
        &mut self,
        key: String,
        scope: CapabilityScope,
        server_name: String,
        cx: &mut Context<Self>,
    ) {
        let qhome = resolve_qioqio_home();
        let wd = self.store.active_workdir();
        let resolved = resolve_runtime_mcp_configs(&qhome, wd.as_deref(), false, None)
            .into_iter()
            .find(|s| s.scope == scope && s.record.name == server_name);

        let cfg = match resolved {
            Some(srv) => {
                let rec = srv.record;
                let mut c = match rec.transport {
                    McpTransportKind::Stdio => {
                        let cmd = rec.command.unwrap_or_default();
                        let mut base = McpServerConfig::new(rec.name, cmd)
                            .with_args(rec.args)
                            .with_envs(srv.env);
                        if let Some(cwd) = srv.effective_cwd {
                            base = base.with_cwd(cwd);
                        }
                        base
                    }
                    McpTransportKind::StreamableHttp => {
                        McpServerConfig::new_http(rec.name, rec.url.unwrap_or_default())
                            .with_headers(srv.headers)
                    }
                    McpTransportKind::Sse => {
                        McpServerConfig::new_sse(rec.name, rec.url.unwrap_or_default())
                            .with_headers(srv.headers)
                    }
                };
                if let Some(prefix) = rec.tool_prefix {
                    c = c.with_tool_prefix(prefix);
                }
                c
            }
            None => {
                self.store.capabilities_ui.mcp_probe_states.insert(
                    key,
                    McpProbeState::Err(
                        "Server is disabled or project .mcp.json is not yet trusted.".into(),
                    ),
                );
                cx.notify();
                return;
            }
        };

        self.store
            .capabilities_ui
            .mcp_probe_states
            .insert(key.clone(), McpProbeState::Testing);
        cx.notify();

        let rt = self.store.runtime.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        rt.spawn(async move {
            let res = probe_mcp_server(cfg).await;
            let _ = tx.send(res);
        });
        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            if let Ok(result) = rx.await {
                let _ = weak.update(cx, |this, cx| {
                    match result {
                        Ok(probe) => {
                            this.store
                                .capabilities_ui
                                .mcp_probe_states
                                .insert(key, McpProbeState::Ok(probe));
                        }
                        Err(err) => {
                            this.store
                                .capabilities_ui
                                .mcp_probe_states
                                .insert(key, McpProbeState::Err(err.to_string()));
                        }
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// Triggers manual MCP reload inside the active `qioqio-harness daemon` session between turns.
    pub fn reload_active_session_mcp(&mut self, cx: &mut Context<Self>) {
        if let Some(bridge) = self.store.active_harness_bridge.as_ref() {
            match bridge.reload_mcp() {
                Ok(()) => {
                    self.store.capabilities_ui.mcp_active_session_dirty = false;
                }
                Err(err) => {
                    self.store.push_toast(
                        ToastLevel::Error,
                        "Failed reloading session MCP",
                        Some(err.to_string()),
                    );
                }
            }
        } else {
            self.store.capabilities_ui.mcp_active_session_dirty = false;
        }
        cx.notify();
    }

    /// Calls `qioqiod` lifecycle actions (`authorize` / `connect` / `disconnect` / `refresh`) on a
    /// Gateway-managed MCP server when `qioqiod` is connected.
    pub fn run_gateway_mcp_action(
        &self,
        server_id: String,
        action: &'static str,
        body: serde_json::Value,
        cx: &mut Context<Self>,
    ) {
        let (rt, client) = (self.store.runtime.clone(), self.store.http_client.clone());
        let (tx, rx) = tokio::sync::oneshot::channel();
        rt.spawn(async move {
            let res = client.gateway_mcp_action(&server_id, action, body).await;
            let _ = tx.send(res);
        });
        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            if let Ok(result) = rx.await {
                let _ = weak.update(cx, |this, cx| {
                    match result {
                        Ok(snap) => {
                            this.store.live_capabilities = Some(snap);
                        }
                        Err(err) => {
                            this.store.push_toast(
                                ToastLevel::Error,
                                format!("Gateway MCP {action} failed"),
                                Some(err.to_string()),
                            );
                        }
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn best_effort_sync_mcp_to_qioqiod(
        &self,
        rec: McpServerRecord,
        env_secrets: BTreeMap<String, String>,
        header_secrets: BTreeMap<String, String>,
        cx: &mut Context<Self>,
    ) {
        if self.store.http_client.gateway_config().is_none() {
            return;
        }
        let id = format!("qioqio-mcp-{}", rec.name);
        let cmd_or_url = match rec.transport {
            McpTransportKind::Stdio => rec.command.clone().unwrap_or_default(),
            McpTransportKind::StreamableHttp | McpTransportKind::Sse => {
                rec.url.clone().unwrap_or_default()
            }
        };
        let payload = serde_json::json!({
            "id": id,
            "name": rec.name,
            "transport": rec.transport.as_str(),
            "commandOrUrl": cmd_or_url,
            "args": rec.args,
            "envKeys": rec.env_keys,
            "targetAgents": rec.target_agents,
            "enabled": !rec.disabled,
            "note": rec.note,
        });
        let (rt, client) = (self.store.runtime.clone(), self.store.http_client.clone());
        let weak = cx.entity().downgrade();
        let (tx, rx) = tokio::sync::oneshot::channel();
        rt.spawn(async move {
            let _ = client.upsert_external_mcp(payload).await;
            if !env_secrets.is_empty() || !header_secrets.is_empty() {
                let _ = client
                    .put_gateway_mcp_secrets(&id, &env_secrets, &header_secrets)
                    .await;
            }
            let snap = client.fetch_capabilities_snapshot().await;
            let _ = tx.send(snap);
        });
        cx.spawn(async move |_, cx| {
            if let Ok(Ok(snap)) = rx.await {
                let _ = weak.update(cx, |this, cx| {
                    this.store.live_capabilities = Some(snap);
                    cx.notify();
                });
            }
        })
        .detach();
    }
}

fn load_existing_mcp_secrets(
    qioqio_home: &std::path::Path,
    workspace_root: Option<&std::path::Path>,
    scope: CapabilityScope,
    server_name: &str,
) -> Option<McpSecretEntry> {
    let raw = std::fs::read_to_string(
        qioqio_home.join(qioqio_profiles::capabilities::mcp::MCP_SECRETS_FILE),
    )
    .ok()?;
    let doc: serde_json::Value = serde_json::from_str(&raw).ok()?;
    let servers = doc.get("servers")?.as_object()?;
    let clean = server_name.trim();
    let key = match scope {
        CapabilityScope::Global => format!("global::{clean}"),
        CapabilityScope::Project => {
            let ws_key = workspace_root
                .map(|ws| {
                    std::fs::canonicalize(ws)
                        .unwrap_or_else(|_| ws.to_path_buf())
                        .display()
                        .to_string()
                })
                .unwrap_or_default();
            format!("project::{ws_key}::{clean}")
        }
    };
    let entry_val = servers.get(&key).or_else(|| servers.get(clean))?;
    serde_json::from_value::<McpSecretEntry>(entry_val.clone()).ok()
}

fn parse_multiline_kv(raw: &str) -> (Vec<String>, BTreeMap<String, String>) {
    let mut keys = Vec::new();
    let mut map = BTreeMap::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if let Some((k, v)) = trimmed.split_once('=').or_else(|| trimmed.split_once(':')) {
            let key = k.trim();
            let val = v.trim();
            if !key.is_empty() {
                keys.push(key.to_owned());
                if !val.is_empty() {
                    map.insert(key.to_owned(), val.to_owned());
                }
            }
        } else {
            keys.push(trimmed.to_owned());
        }
    }
    (keys, map)
}
