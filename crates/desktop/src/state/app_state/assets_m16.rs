//! Live `M16` (`m16_asset_space`) status inspection & 1-click toggles for the Desktop Asset Space.

use crate::domain::{ModuleScope, ToastLevel};
use crate::i18n::{Locale, tr};

use super::DesktopStore;
use crate::state::{PrimaryMode, SettingsTab};

const M16_MODULE_ID: &str = "m16_asset_space";
const M16_OPT_WRITES: &str = "m16_asset_space.allow_agent_writes";
const M16_OPT_HINT: &str = "m16_asset_space.inject_session_hint";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct M16LiveStatus {
    pub enabled: bool,
    pub allow_agent_writes: bool,
    pub inject_session_hint: bool,
    pub target_scope: ModuleScope,
}

impl M16LiveStatus {
    #[must_use]
    pub const fn scope_label(&self, locale: Locale) -> &'static str {
        match self.target_scope {
            ModuleScope::Global => tr(locale, "Global", "全局"),
            ModuleScope::Project => tr(locale, "Project", "项目"),
            ModuleScope::Session => tr(locale, "Session", "当前会话"),
        }
    }
}

impl DesktopStore {
    fn m16_target_context(&self) -> (ModuleScope, Option<String>, Option<String>) {
        if let Some(tid) = self.active_thread_id.clone() {
            let pid = self
                .threads
                .iter()
                .find(|t| t.id == tid)
                .map(|t| t.project_id.clone());
            return (ModuleScope::Session, pid, Some(tid));
        }
        if let Some(proj) = self.active_project() {
            return (ModuleScope::Project, Some(proj.id.clone()), None);
        }
        (ModuleScope::Global, None, None)
    }

    #[must_use]
    pub fn m16_asset_space_status(&self) -> M16LiveStatus {
        let (target_scope, pid, tid) = self.m16_target_context();
        let enabled = self
            .resolve_modules_for_context(target_scope, pid.as_deref(), tid.as_deref())
            .into_iter()
            .find(|m| m.spec.id == M16_MODULE_ID)
            .is_some_and(|m| m.effective);
        let opts = self.resolve_module_options_for_context(
            M16_MODULE_ID,
            target_scope,
            pid.as_deref(),
            tid.as_deref(),
        );
        let allow_agent_writes = opts
            .iter()
            .find(|o| o.spec.key == M16_OPT_WRITES)
            .is_none_or(|o| o.effective);
        let inject_session_hint = opts
            .iter()
            .find(|o| o.spec.key == M16_OPT_HINT)
            .is_none_or(|o| o.effective);

        M16LiveStatus {
            enabled,
            allow_agent_writes,
            inject_session_hint,
            target_scope,
        }
    }

    /// Toggles `m16_asset_space` for the active thread (or active project / global fallback).
    pub fn toggle_m16_asset_space(&mut self) {
        let locale = self.active_locale();
        let status = self.m16_asset_space_status();
        let next = !status.enabled;
        let (target_scope, pid, tid) = self.m16_target_context();
        self.set_module_override_value(
            target_scope,
            pid.as_deref(),
            tid.as_deref(),
            M16_MODULE_ID,
            Some(next),
        );
        if next {
            self.push_toast(
                ToastLevel::Success,
                tr(locale, "Enabled M16 Asset Space", "已开启 M16 资产空间联动"),
                Some(
                    tr(
                        locale,
                        "Agent can query & link assets on the next turn.",
                        "下一轮对话起 Agent 将自动挂载资产检索与写入能力。",
                    )
                    .to_owned(),
                ),
            );
        } else {
            self.push_toast(
                ToastLevel::Info,
                tr(locale, "Disabled M16 Asset Space", "已关闭 M16 资产空间联动"),
                Some(
                    tr(
                        locale,
                        "Manual browsing remains available; Agent tools paused.",
                        "手动管理不受影响，Agent 侧资产工具已暂停。",
                    )
                    .to_owned(),
                ),
            );
        }
    }

    /// Toggles `m16_asset_space.allow_agent_writes` between Read+Write and Read-Only mode.
    pub fn toggle_m16_agent_writes(&mut self) {
        let locale = self.active_locale();
        let status = self.m16_asset_space_status();
        let next = !status.allow_agent_writes;
        let (target_scope, pid, tid) = self.m16_target_context();
        self.set_module_option_override_value(
            target_scope,
            pid.as_deref(),
            tid.as_deref(),
            M16_OPT_WRITES,
            Some(next),
        );
        self.push_toast(
            ToastLevel::Info,
            if next {
                tr(locale, "M16 Agent mode: Read & Write", "M16 Agent 模式：允许读写")
            } else {
                tr(locale, "M16 Agent mode: Read-Only", "M16 Agent 模式：仅只读检索")
            },
            None,
        );
    }

    /// Jumps directly into `Settings -> Modules` with `m16_asset_space` expanded.
    pub fn open_m16_module_settings(&mut self, timeline_scroll_y: f32) {
        let (target_scope, pid, tid) = self.m16_target_context();
        self.modules_scope = target_scope;
        if let Some(p) = pid {
            self.modules_selected_project_id = Some(p);
        }
        if let Some(t) = tid {
            self.modules_selected_thread_id = Some(t);
        }
        self.modules_expanded_id = Some(M16_MODULE_ID.to_owned());
        self.settings_tab = SettingsTab::Modules;
        self.navigate_to_mode(PrimaryMode::Settings, timeline_scroll_y, false);
    }
}
