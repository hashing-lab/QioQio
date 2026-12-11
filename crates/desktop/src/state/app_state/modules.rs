use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use crate::domain::{
    HOT_PLUG_MODULES, ModulePreset, ModuleScope, ProjectId, ResolvedModuleOptionState,
    ResolvedModuleState, ThreadId, is_known_module_id, is_known_module_option_key,
    module_options_for, read_project_profile_module_option_overrides,
    read_project_profile_module_overrides, render_desktop_modules_overlay_toml_with_options,
    resolve_all_modules, resolve_module_options_for, sanitize_module_overrides,
    sync_project_profile_toml_with_options,
};

use super::{DesktopStore, PrimaryMode, SettingsTab};

/// Which floating picker popover is open on the Settings → Modules page.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModulesPopover {
    Project,
    Session,
    Preset,
}

/// Target opened in the floating Modules quick-config popup (triggered from the left sidebar
/// context menu on a thread row or project header).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ModulesPopupTarget {
    Session(ThreadId),
    Project(ProjectId),
}

fn expand_project_root_path(raw: &str) -> PathBuf {
    let trimmed = raw.trim();
    if let Some(rest) = trimmed.strip_prefix("~/")
        && let Ok(home) = std::env::var("HOME")
        && !home.trim().is_empty()
    {
        return PathBuf::from(home.trim()).join(rest);
    }
    PathBuf::from(trimmed)
}

impl DesktopStore {
    /// Resolves the project currently targeted in Settings → Modules (defaults to the active
    /// thread's project, then falls back to the first workspace project).
    #[must_use]
    pub fn effective_modules_target_project_id(&self) -> Option<ProjectId> {
        if let Some(ref pid) = self.modules_selected_project_id
            && self.projects.iter().any(|p| p.id == *pid)
        {
            return Some(pid.clone());
        }
        if let Some(active) = self.active_thread()
            && self.projects.iter().any(|p| p.id == active.project_id)
        {
            return Some(active.project_id.clone());
        }
        self.projects.first().map(|p| p.id.clone())
    }

    /// Resolves the thread/session currently targeted in Settings → Modules (defaults to the
    /// active thread, then falls back to the first non-archived thread).
    #[must_use]
    pub fn effective_modules_target_thread_id(&self) -> Option<ThreadId> {
        if let Some(ref tid) = self.modules_selected_thread_id
            && self.threads.iter().any(|t| t.id == *tid)
        {
            return Some(tid.clone());
        }
        if let Some(ref tid) = self.active_thread_id
            && self.threads.iter().any(|t| t.id == *tid)
        {
            return Some(tid.clone());
        }
        self.threads
            .iter()
            .find(|t| !t.archived)
            .or_else(|| self.threads.first())
            .map(|t| t.id.clone())
    }

    #[must_use]
    pub fn project_module_overrides(&self, project_id: &str) -> Option<&BTreeMap<String, bool>> {
        self.projects
            .iter()
            .find(|p| p.id == project_id)
            .map(|p| &p.module_overrides)
    }

    #[must_use]
    pub fn thread_module_overrides(&self, thread_id: &str) -> Option<&BTreeMap<String, bool>> {
        self.threads
            .iter()
            .find(|t| t.id == thread_id)
            .map(|t| &t.module_overrides)
    }

    #[must_use]
    pub fn project_module_option_overrides(
        &self,
        project_id: &str,
    ) -> Option<&BTreeMap<String, bool>> {
        self.projects
            .iter()
            .find(|p| p.id == project_id)
            .map(|p| &p.module_option_overrides)
    }

    #[must_use]
    pub fn thread_module_option_overrides(
        &self,
        thread_id: &str,
    ) -> Option<&BTreeMap<String, bool>> {
        self.threads
            .iter()
            .find(|t| t.id == thread_id)
            .map(|t| &t.module_option_overrides)
    }

    /// Resolves all configurable per-module options for `module_id` at `(scope, project_id, thread_id)`.
    #[must_use]
    pub fn resolve_module_options_for_context(
        &self,
        module_id: &str,
        scope: ModuleScope,
        project_id: Option<&str>,
        thread_id: Option<&str>,
    ) -> Vec<ResolvedModuleOptionState> {
        let resolved_project_id: Option<String> = match scope {
            ModuleScope::Global => None,
            ModuleScope::Project => project_id
                .map(str::to_owned)
                .or_else(|| self.effective_modules_target_project_id()),
            ModuleScope::Session => {
                let tid = thread_id
                    .map(str::to_owned)
                    .or_else(|| self.effective_modules_target_thread_id());
                tid.as_deref()
                    .and_then(|id| self.threads.iter().find(|t| t.id == id))
                    .map(|t| t.project_id.clone())
                    .or_else(|| project_id.map(str::to_owned))
            }
        };
        let resolved_thread_id: Option<String> = match scope {
            ModuleScope::Session => thread_id
                .map(str::to_owned)
                .or_else(|| self.effective_modules_target_thread_id()),
            ModuleScope::Global | ModuleScope::Project => None,
        };
        let proj_ov = resolved_project_id
            .as_deref()
            .and_then(|pid| self.project_module_option_overrides(pid));
        let sess_ov = resolved_thread_id
            .as_deref()
            .and_then(|tid| self.thread_module_option_overrides(tid));

        resolve_module_options_for(
            module_id,
            scope,
            &self.config.module_option_overrides,
            proj_ov,
            sess_ov,
        )
    }

    /// Resolves all 13 hot-pluggable modules for a concrete `(scope, project_id, thread_id)` context.
    #[must_use]
    pub fn resolve_modules_for_context(
        &self,
        scope: ModuleScope,
        project_id: Option<&str>,
        thread_id: Option<&str>,
    ) -> Vec<ResolvedModuleState> {
        let resolved_project_id: Option<String> = match scope {
            ModuleScope::Global => None,
            ModuleScope::Project => project_id
                .map(str::to_owned)
                .or_else(|| self.effective_modules_target_project_id()),
            ModuleScope::Session => {
                let tid = thread_id
                    .map(str::to_owned)
                    .or_else(|| self.effective_modules_target_thread_id());
                tid.as_deref()
                    .and_then(|id| self.threads.iter().find(|t| t.id == id))
                    .map(|t| t.project_id.clone())
                    .or_else(|| project_id.map(str::to_owned))
            }
        };
        let resolved_thread_id: Option<String> = match scope {
            ModuleScope::Session => thread_id
                .map(str::to_owned)
                .or_else(|| self.effective_modules_target_thread_id()),
            ModuleScope::Global | ModuleScope::Project => None,
        };

        let proj_ov = resolved_project_id
            .as_deref()
            .and_then(|pid| self.project_module_overrides(pid));
        let sess_ov = resolved_thread_id
            .as_deref()
            .and_then(|tid| self.thread_module_overrides(tid));

        let mut modules = resolve_all_modules(scope, &self.config.module_overrides, proj_ov, sess_ov);
        if let Some(tid) = resolved_thread_id.as_deref()
            && let Some(thread) = self.threads.iter().find(|thread| thread.id == tid)
        {
            let scenario = thread.scenario_id.as_ref()
                .or_else(|| self.project_default_scenarios.get(&thread.project_id));
            if let Some(scenario) = scenario {
                let enabled = qioqio_profiles::default_plugins_for_scenario(scenario);
                for module in &mut modules {
                    if module.origin == crate::domain::ModuleValueOrigin::Default {
                        module.effective = enabled.iter().any(|id| id == module.spec.id);
                    }
                }
            }
        }
        modules
    }

    /// Hydrates empty SQLite project overrides and cached default scenarios from
    /// `<project_root>/.qioqio/profile.toml` on load.
    pub fn hydrate_projects_from_profile_toml(&mut self) {
        let mut dirty_ids: Vec<ProjectId> = Vec::new();
        for proj in &mut self.projects {
            let root = expand_project_root_path(&proj.root_path);
            if !root.is_dir() {
                continue;
            }
            if let Some(default_sc) = crate::domain::read_project_profile_default_scenario(&root) {
                self.project_default_scenarios
                    .insert(proj.id.clone(), default_sc);
            } else {
                self.project_default_scenarios.remove(&proj.id);
            }
            let mut dirty = false;
            if proj.module_overrides.is_empty() {
                let loaded = read_project_profile_module_overrides(&root);
                if !loaded.is_empty() {
                    proj.module_overrides = loaded;
                    dirty = true;
                }
            }
            if proj.module_option_overrides.is_empty() {
                let loaded_opts = read_project_profile_module_option_overrides(&root);
                if !loaded_opts.is_empty() {
                    proj.module_option_overrides = loaded_opts;
                    dirty = true;
                }
            }
            if dirty {
                dirty_ids.push(proj.id.clone());
            }
        }
        for pid in dirty_ids {
            if let Some(proj) = self.projects.iter().find(|p| p.id == pid) {
                let _ = self.db.upsert_project(proj);
            }
        }
    }

    /// Persists a project's `module_overrides` to SQLite AND automatically writes
    /// `<project_root>/.qioqio/profile.toml` when `root_path` is an existing local directory.
    fn persist_project_modules(&mut self, project_id: &str) {
        let Some(proj) = self.projects.iter().find(|p| p.id == project_id).cloned() else {
            return;
        };
        let _ = self.db.upsert_project(&proj);
        let root = expand_project_root_path(&proj.root_path);
        match sync_project_profile_toml_with_options(
            &root,
            &proj.module_overrides,
            &proj.module_option_overrides,
        ) {
            Ok(Some(path)) => {
                self.modules_last_profile_sync = Some(Ok(path));
            }
            Ok(None) => {}
            Err(err) => {
                tracing::warn!(
                    project_id = %proj.id,
                    root = %root.display(),
                    error = %err,
                    "failed syncing project modules to .qioqio/profile.toml"
                );
                self.modules_last_profile_sync = Some(Err(err.to_string()));
            }
        }
    }

    /// Toggles `module_id` in `scope` (`Global` / `Project` / `Session`), persisting immediately.
    ///
    /// Anti-ghost-override behavior: when toggling a module back so its new value matches the
    /// value inherited from the upper layer (and it was already overridden in this layer), the
    /// redundant override key is removed so provenance returns cleanly to inherited.
    pub fn toggle_module_override(
        &mut self,
        scope: ModuleScope,
        project_id: Option<&str>,
        thread_id: Option<&str>,
        module_id: &str,
    ) {
        if !is_known_module_id(module_id) {
            return;
        }
        let states = self.resolve_modules_for_context(scope, project_id, thread_id);
        let Some(cur) = states.into_iter().find(|s| s.spec.id == module_id) else {
            return;
        };
        let next_val = !cur.effective;
        self.set_module_override_value(
            scope,
            project_id,
            thread_id,
            module_id,
            if next_val == cur.inherited_value {
                None
            } else {
                Some(next_val)
            },
        );
    }

    /// Explicitly sets (`Some(bool)`) or clears (`None`, restore inheritance) a single module
    /// override in `scope`, saving immediately to `desktop.toml` / SQLite + `.qioqio/profile.toml`.
    pub fn set_module_override_value(
        &mut self,
        scope: ModuleScope,
        project_id: Option<&str>,
        thread_id: Option<&str>,
        module_id: &str,
        value: Option<bool>,
    ) {
        if !is_known_module_id(module_id) {
            return;
        }
        match scope {
            ModuleScope::Global => {
                match value {
                    Some(v) => {
                        self.config.module_overrides.insert(module_id.to_owned(), v);
                    }
                    None => {
                        self.config.module_overrides.remove(module_id);
                    }
                }
                let _ = self.config.save(&self.config_path);
            }
            ModuleScope::Project => {
                let Some(pid) = project_id
                    .map(str::to_owned)
                    .or_else(|| self.effective_modules_target_project_id())
                else {
                    return;
                };
                if let Some(proj) = self.projects.iter_mut().find(|p| p.id == pid) {
                    match value {
                        Some(v) => {
                            proj.module_overrides.insert(module_id.to_owned(), v);
                        }
                        None => {
                            proj.module_overrides.remove(module_id);
                        }
                    }
                }
                self.persist_project_modules(&pid);
            }
            ModuleScope::Session => {
                let Some(tid) = thread_id
                    .map(str::to_owned)
                    .or_else(|| self.effective_modules_target_thread_id())
                else {
                    return;
                };
                if let Some(thread) = self.threads.iter_mut().find(|t| t.id == tid) {
                    match value {
                        Some(v) => {
                            thread.module_overrides.insert(module_id.to_owned(), v);
                        }
                        None => {
                            thread.module_overrides.remove(module_id);
                        }
                    }
                    let _ = self.db.upsert_thread(thread);
                }
            }
        }
    }

    /// Removes a single override in `scope`, restoring inheritance from the upper layer.
    pub fn clear_module_override(
        &mut self,
        scope: ModuleScope,
        project_id: Option<&str>,
        thread_id: Option<&str>,
        module_id: &str,
    ) {
        self.set_module_override_value(scope, project_id, thread_id, module_id, None);
    }

    /// Toggles a per-module option (`"<module_id>.<toml_key>"`) in `scope`, persisting immediately
    /// with anti-ghost-override cleanup when returning to the inherited value.
    pub fn toggle_module_option_override(
        &mut self,
        scope: ModuleScope,
        project_id: Option<&str>,
        thread_id: Option<&str>,
        option_key: &str,
    ) {
        let Some(spec) = crate::domain::find_module_option_spec(option_key) else {
            return;
        };
        let states =
            self.resolve_module_options_for_context(spec.module_id, scope, project_id, thread_id);
        let Some(cur) = states.into_iter().find(|s| s.spec.key == option_key) else {
            return;
        };
        let next_val = !cur.effective;
        self.set_module_option_override_value(
            scope,
            project_id,
            thread_id,
            option_key,
            if next_val == cur.inherited_value {
                None
            } else {
                Some(next_val)
            },
        );
    }

    /// Explicitly sets (`Some(bool)`) or clears (`None`) a single per-module option override in `scope`.
    pub fn set_module_option_override_value(
        &mut self,
        scope: ModuleScope,
        project_id: Option<&str>,
        thread_id: Option<&str>,
        option_key: &str,
        value: Option<bool>,
    ) {
        if !is_known_module_option_key(option_key) {
            return;
        }
        match scope {
            ModuleScope::Global => {
                match value {
                    Some(v) => {
                        self.config
                            .module_option_overrides
                            .insert(option_key.to_owned(), v);
                    }
                    None => {
                        self.config.module_option_overrides.remove(option_key);
                    }
                }
                let _ = self.config.save(&self.config_path);
            }
            ModuleScope::Project => {
                let Some(pid) = project_id
                    .map(str::to_owned)
                    .or_else(|| self.effective_modules_target_project_id())
                else {
                    return;
                };
                if let Some(proj) = self.projects.iter_mut().find(|p| p.id == pid) {
                    match value {
                        Some(v) => {
                            proj.module_option_overrides
                                .insert(option_key.to_owned(), v);
                        }
                        None => {
                            proj.module_option_overrides.remove(option_key);
                        }
                    }
                }
                self.persist_project_modules(&pid);
            }
            ModuleScope::Session => {
                let Some(tid) = thread_id
                    .map(str::to_owned)
                    .or_else(|| self.effective_modules_target_thread_id())
                else {
                    return;
                };
                if let Some(thread) = self.threads.iter_mut().find(|t| t.id == tid) {
                    match value {
                        Some(v) => {
                            thread
                                .module_option_overrides
                                .insert(option_key.to_owned(), v);
                        }
                        None => {
                            thread.module_option_overrides.remove(option_key);
                        }
                    }
                    let _ = self.db.upsert_thread(thread);
                }
            }
        }
    }

    /// Clears a single per-module option override in `scope`, restoring inheritance.
    pub fn clear_module_option_override(
        &mut self,
        scope: ModuleScope,
        project_id: Option<&str>,
        thread_id: Option<&str>,
        option_key: &str,
    ) {
        self.set_module_option_override_value(scope, project_id, thread_id, option_key, None);
    }

    /// Clears all per-module option overrides belonging to `module_id` in `scope`.
    pub fn clear_module_all_option_overrides(
        &mut self,
        scope: ModuleScope,
        project_id: Option<&str>,
        thread_id: Option<&str>,
        module_id: &str,
    ) {
        let keys: Vec<&'static str> = module_options_for(module_id).map(|o| o.key).collect();
        if keys.is_empty() {
            return;
        }
        match scope {
            ModuleScope::Global => {
                for key in keys {
                    self.config.module_option_overrides.remove(key);
                }
                let _ = self.config.save(&self.config_path);
            }
            ModuleScope::Project => {
                let Some(pid) = project_id
                    .map(str::to_owned)
                    .or_else(|| self.effective_modules_target_project_id())
                else {
                    return;
                };
                if let Some(proj) = self.projects.iter_mut().find(|p| p.id == pid) {
                    for key in keys {
                        proj.module_option_overrides.remove(key);
                    }
                }
                self.persist_project_modules(&pid);
            }
            ModuleScope::Session => {
                let Some(tid) = thread_id
                    .map(str::to_owned)
                    .or_else(|| self.effective_modules_target_thread_id())
                else {
                    return;
                };
                if let Some(thread) = self.threads.iter_mut().find(|t| t.id == tid) {
                    for key in keys {
                        thread.module_option_overrides.remove(key);
                    }
                    let _ = self.db.upsert_thread(thread);
                }
            }
        }
    }

    /// Clears all module & option overrides in `scope` (`Reset scope`).
    pub fn clear_scope_module_overrides(
        &mut self,
        scope: ModuleScope,
        project_id: Option<&str>,
        thread_id: Option<&str>,
    ) {
        match scope {
            ModuleScope::Global => {
                self.config.module_overrides.clear();
                self.config.module_option_overrides.clear();
                let _ = self.config.save(&self.config_path);
            }
            ModuleScope::Project => {
                let Some(pid) = project_id
                    .map(str::to_owned)
                    .or_else(|| self.effective_modules_target_project_id())
                else {
                    return;
                };
                if let Some(proj) = self.projects.iter_mut().find(|p| p.id == pid) {
                    proj.module_overrides.clear();
                    proj.module_option_overrides.clear();
                }
                self.persist_project_modules(&pid);
            }
            ModuleScope::Session => {
                let Some(tid) = thread_id
                    .map(str::to_owned)
                    .or_else(|| self.effective_modules_target_thread_id())
                else {
                    return;
                };
                if let Some(thread) = self.threads.iter_mut().find(|t| t.id == tid) {
                    thread.module_overrides.clear();
                    thread.module_option_overrides.clear();
                    let _ = self.db.upsert_thread(thread);
                }
            }
        }
    }

    /// Applies a curated preset to `scope` as the minimal delta against the upper inherited layer.
    pub fn apply_module_preset(
        &mut self,
        scope: ModuleScope,
        project_id: Option<&str>,
        thread_id: Option<&str>,
        preset: ModulePreset,
    ) {
        let states = self.resolve_modules_for_context(scope, project_id, thread_id);
        let mut next_map = BTreeMap::new();
        for st in states {
            let desired = preset.enables(st.spec.id);
            if desired != st.inherited_value {
                next_map.insert(st.spec.id.to_owned(), desired);
            }
        }
        let clean = sanitize_module_overrides(&next_map);
        match scope {
            ModuleScope::Global => {
                self.config.module_overrides = clean;
                let _ = self.config.save(&self.config_path);
            }
            ModuleScope::Project => {
                let Some(pid) = project_id
                    .map(str::to_owned)
                    .or_else(|| self.effective_modules_target_project_id())
                else {
                    return;
                };
                if let Some(proj) = self.projects.iter_mut().find(|p| p.id == pid) {
                    proj.module_overrides = clean;
                }
                self.persist_project_modules(&pid);
            }
            ModuleScope::Session => {
                let Some(tid) = thread_id
                    .map(str::to_owned)
                    .or_else(|| self.effective_modules_target_thread_id())
                else {
                    return;
                };
                if let Some(thread) = self.threads.iter_mut().find(|t| t.id == tid) {
                    thread.module_overrides = clean;
                    let _ = self.db.upsert_thread(thread);
                }
            }
        }
    }

    /// Materializes the explicit Global, Project and Session overrides for this thread.
    ///
    /// Returns `Some(overlay_path)` to pass via `--profile-overlay`, or `None` when no runtime
    /// override exists (removing any stale overlay file).
    #[must_use]
    pub fn materialize_thread_module_overlay(&self, thread_id: &str) -> Option<PathBuf> {
        let thread = self.threads.iter().find(|t| t.id == thread_id);
        let proj_ov = thread
            .and_then(|t| self.project_module_overrides(&t.project_id));
        let sess_ov = thread.map(|t| &t.module_overrides);
        let proj_opt_ov = thread
            .and_then(|t| self.project_module_option_overrides(&t.project_id));
        let sess_opt_ov = thread.map(|t| &t.module_option_overrides);
        let session_dir = self.thread_session_dir(thread_id);
        let overlay_path = session_dir.join("desktop-modules-overlay.toml");

        let Some(toml_body) = render_desktop_modules_overlay_toml_with_options(
            &self.config.module_overrides,
            proj_ov,
            sess_ov,
            &self.config.module_option_overrides,
            proj_opt_ov,
            sess_opt_ov,
        ) else {
            if overlay_path.is_file() {
                let _ = std::fs::remove_file(&overlay_path);
            }
            return None;
        };

        if let Err(err) = std::fs::create_dir_all(&session_dir) {
            tracing::warn!(
                session_dir = %session_dir.display(),
                error = %err,
                "failed creating session dir for desktop-modules-overlay.toml"
            );
            return None;
        }
        let tmp_path = session_dir.join(".desktop-modules-overlay.toml.tmp");
        let wrote = (std::fs::write(&tmp_path, &toml_body).is_ok()
            && std::fs::rename(&tmp_path, &overlay_path).is_ok())
            || std::fs::write(&overlay_path, &toml_body).is_ok();
        wrote.then_some(overlay_path)
    }

    /// Opens the floating Modules quick-config popup scoped to a specific session/thread.
    pub fn open_modules_popup_for_session(&mut self, thread_id: String) {
        self.modules_popup_target = Some(ModulesPopupTarget::Session(thread_id));
        self.modules_popup_only_overridden = false;
        self.modules_active_popover = None;
    }

    /// Opens the floating Modules quick-config popup scoped to a specific project.
    pub fn open_modules_popup_for_project(&mut self, project_id: String) {
        self.modules_popup_target = Some(ModulesPopupTarget::Project(project_id));
        self.modules_popup_only_overridden = false;
        self.modules_active_popover = None;
    }

    /// Closes the floating Modules quick-config popup.
    pub fn close_modules_popup(&mut self) {
        self.modules_popup_target = None;
    }

    /// Navigates from the floating Modules popup directly into Settings → Modules pre-focused
    /// on the same Session or Project target.
    pub fn jump_from_modules_popup_to_settings(&mut self, timeline_scroll_y: f32) {
        if let Some(target) = self.modules_popup_target.take() {
            match target {
                ModulesPopupTarget::Session(tid) => {
                    self.modules_scope = ModuleScope::Session;
                    self.modules_selected_thread_id = Some(tid);
                }
                ModulesPopupTarget::Project(pid) => {
                    self.modules_scope = ModuleScope::Project;
                    self.modules_selected_project_id = Some(pid);
                }
            }
        }
        self.settings_tab = SettingsTab::Modules;
        self.navigate_to_mode(PrimaryMode::Settings, timeline_scroll_y, false);
    }

    /// Counts how many modules are currently enabled for `thread_id` (across all 3 layers).
    #[must_use]
    pub fn active_module_count_for_thread(&self, thread_id: &str) -> usize {
        self.resolve_modules_for_context(ModuleScope::Session, None, Some(thread_id))
            .into_iter()
            .filter(|m| m.effective)
            .count()
    }

    /// Returns whether `project_id`'s `root_path` exists on disk so `.qioqio/profile.toml`
    /// auto-sync is active.
    #[must_use]
    pub fn project_has_local_dir(&self, project_id: &str) -> bool {
        self.projects
            .iter()
            .find(|p| p.id == project_id)
            .is_some_and(|p| expand_project_root_path(&p.root_path).is_dir())
    }

    /// Display path for `<project_root>/.qioqio/profile.toml`.
    #[must_use]
    pub fn project_profile_toml_path(&self, project_id: &str) -> Option<PathBuf> {
        self.projects
            .iter()
            .find(|p| p.id == project_id)
            .map(|p| expand_project_root_path(&p.root_path).join(".qioqio").join("profile.toml"))
    }
}

#[allow(dead_code)]
fn _ensure_catalog_linked(_p: &Path) -> usize {
    HOT_PLUG_MODULES.len()
}
