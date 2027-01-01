//! Floating workspace overlays, captured before layout so rendering order stays deterministic.

use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{Context, Div, Focusable as _, ParentElement as _, Window};

use crate::state::{
    AttachmentPreviewTarget, DeleteConfirmTarget, DesktopStore, ModulesPopupTarget,
    PendingAgentSwitch, PendingUndoConfirm,
};
use crate::state::app_state::RoomMemberModalState;
use crate::state::app_state::assets::PendingLargeAssetImport;
use crate::state::{
    AssetEditorModalState, McpAddModalState, SkillAddModalState, StructuredImportWizardState,
};
use crate::theme::DesktopPalette;
use crate::ui::attachment_preview::render_attachment_preview_modal;
use crate::ui::command_palette::render_command_palette;
use crate::ui::feedback_modal::render_feedback_modal;
use crate::ui::git_modal::render_git_modal;
use crate::ui::modules_popup::render_modules_popup_modal;
use crate::ui::new_project_modal::render_new_project_modal;
use crate::ui::provider_modal::{
    render_credential_scan_modal, render_delete_confirm_modal, render_provider_modal,
};
use crate::ui::remote_ssh_modal::render_remote_ssh_modal;
use crate::ui::welcome_view::render_welcome_view;
use crate::ui::workspace_views::{
    render_asset_editor_modal, render_large_asset_import_modal, render_mcp_add_modal,
    render_remote_access_modal, render_skill_add_modal, render_structured_import_modal,
};

use super::DesktopShell;
use super::consistency_banner::render_runtime_consistency_modal;
use super::modals::{render_agent_switch_modal, render_undo_confirm_modal};

pub struct OverlayState {
    command_palette_open: bool,
    git_modal_open: bool,
    remote_ssh_modal_open: bool,
    remote_access_modal_open: bool,
    new_project_modal_open: bool,
    feedback_modal_open: bool,
    onboarding_open: bool,
    add_provider_open: bool,
    credential_scan_modal_open: bool,
    delete_confirm_modal: Option<DeleteConfirmTarget>,
    pending_large_asset_import: Option<PendingLargeAssetImport>,
    asset_editor_modal: Option<AssetEditorModalState>,
    asset_import_wizard: Option<StructuredImportWizardState>,
    skill_add_modal: Option<SkillAddModalState>,
    mcp_add_modal: Option<McpAddModalState>,
    attachment_preview: Option<AttachmentPreviewTarget>,
    modules_popup_target: Option<ModulesPopupTarget>,
    room_member_modal: Option<RoomMemberModalState>,
    pending_agent_switch: Option<PendingAgentSwitch>,
    pending_undo_confirm: Option<PendingUndoConfirm>,
    runtime_consistency_modal_open: bool,
}

impl OverlayState {
    pub fn welcome_open(&self) -> bool {
        self.onboarding_open
    }

    pub fn covers_workspace(&self) -> bool {
        self.command_palette_open
            || self.git_modal_open
            || self.remote_ssh_modal_open
            || self.remote_access_modal_open
            || self.new_project_modal_open
            || self.feedback_modal_open
            || self.onboarding_open
            || self.add_provider_open
            || self.credential_scan_modal_open
            || self.delete_confirm_modal.is_some()
            || self.pending_large_asset_import.is_some()
            || self.asset_editor_modal.is_some()
            || self.asset_import_wizard.is_some()
            || self.skill_add_modal.is_some()
            || self.mcp_add_modal.is_some()
            || self.attachment_preview.is_some()
            || self.modules_popup_target.is_some()
            || self.room_member_modal.is_some()
            || self.pending_agent_switch.is_some()
            || self.pending_undo_confirm.is_some()
            || self.runtime_consistency_modal_open
    }

    #[allow(dead_code)]
    #[must_use]
    pub fn is_web_viewport_occluded(&self, store: &DesktopStore, cx: &gpui_kit::App) -> bool {
        crate::infra::web_viewer_macos::is_web_viewport_occluded(
            self.covers_workspace(),
            store,
            cx,
        )
    }

    #[must_use]
    pub fn is_web_viewport_occluded_with_dialog(
        &self,
        store: &DesktopStore,
        has_active_dialog: bool,
        cx: &gpui_kit::App,
    ) -> bool {
        crate::infra::web_viewer_macos::is_web_viewport_occluded_with_dialog(
            self.covers_workspace(),
            store,
            has_active_dialog,
            cx,
        )
    }

    pub fn capture(store: &DesktopStore) -> Self {
        Self {
            command_palette_open: store.command_palette_open,
            git_modal_open: store.git_modal_open,
            remote_ssh_modal_open: store.remote_ssh_modal.open,
            remote_access_modal_open: store.remote_access_modal_open,
            new_project_modal_open: store.new_project_modal.open,
            feedback_modal_open: store.feedback_modal.open,
            onboarding_open: store.onboarding_open,
            add_provider_open: store.add_provider_open,
            credential_scan_modal_open: store.credential_scan_modal_open,
            delete_confirm_modal: store.delete_confirm_modal.clone(),
            pending_large_asset_import: store.assets.pending_large_import.clone(),
            asset_editor_modal: store.assets.editor_modal.clone(),
            asset_import_wizard: store.assets.import_wizard.clone(),
            skill_add_modal: store.capabilities_ui.skill_add_modal.clone(),
            mcp_add_modal: store.capabilities_ui.mcp_add_modal.clone(),
            attachment_preview: store.attachment_preview.clone(),
            modules_popup_target: store.modules_popup_target.clone(),
            room_member_modal: store.room_member_modal.clone(),
            pending_agent_switch: store.pending_agent_switch.clone(),
            pending_undo_confirm: store.pending_undo_confirm.clone(),
            runtime_consistency_modal_open:
                super::consistency_banner::is_runtime_consistency_modal_open(store),
        }
    }
}

impl DesktopShell {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn with_overlays(
        &self,
        root: Div,
        overlays: OverlayState,
        room_modal_gen: u64,
        palette: &DesktopPalette,
        timeline_scroll_y: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let OverlayState {
            command_palette_open,
            git_modal_open,
            remote_ssh_modal_open,
            remote_access_modal_open,
            new_project_modal_open,
            feedback_modal_open,
            onboarding_open: _,
            add_provider_open,
            credential_scan_modal_open,
            delete_confirm_modal,
            pending_large_asset_import,
            asset_editor_modal,
            asset_import_wizard,
            skill_add_modal,
            mcp_add_modal,
            attachment_preview,
            modules_popup_target,
            room_member_modal,
            pending_agent_switch,
            pending_undo_confirm,
            runtime_consistency_modal_open: _,
        } = overlays;
        root
            // Floating Modal Overlays
            .when(command_palette_open, |this| {
                this.child(render_command_palette(
                    &self.app_state,
                    &self.palette_input,
                    &self.palette_focus_scope,
                    &self.palette_scroll,
                    timeline_scroll_y,
                    palette,
                    window,
                    cx,
                ))
            })
            .when_some(pending_agent_switch, |this, pending| {
                this.child(render_agent_switch_modal(
                    &self.app_state,
                    &pending,
                    palette,
                    window,
                    cx,
                ))
            })
            .when_some(pending_undo_confirm, |this, pending| {
                this.child(render_undo_confirm_modal(
                    &self.app_state,
                    &self.composer_input,
                    &pending,
                    palette,
                    window,
                    cx,
                ))
            })
            .when_some(
                render_runtime_consistency_modal(&self.app_state, palette, window, cx),
                gpui_kit::ParentElement::child,
            )
            .when(git_modal_open, |this| {
                this.child(render_git_modal(
                    &self.app_state,
                    &self.commit_input,
                    palette,
                    window,
                    cx,
                ))
            })
            .when(remote_ssh_modal_open, |this| {
                this.child(render_remote_ssh_modal(
                    &self.app_state,
                    palette,
                    window,
                    cx,
                ))
            })
            .when(remote_access_modal_open, |this| {
                this.child(render_remote_access_modal(
                    &self.app_state,
                    Some(&self.remote_relay_url_input),
                    palette,
                    window,
                    cx,
                ))
            })
            .when(new_project_modal_open, |this| {
                this.child(render_new_project_modal(
                    &self.app_state,
                    palette,
                    window,
                    cx,
                ))
            })
            .when(feedback_modal_open, |this| {
                this.child(render_feedback_modal(
                    &self.app_state,
                    palette,
                    window,
                    cx,
                ))
            })
            .when_some(self.welcome_rings.as_ref(), |this, artwork| {
                this.child(render_welcome_view(&self.app_state, palette, artwork, window, cx))
            })
            .when(add_provider_open, |this| {
                this.child(render_provider_modal(
                    &self.app_state,
                    &self.provider_name_input,
                    &self.provider_url_input,
                    &self.add_provider_key_input,
                    &self.provider_test_model_input,
                    &self.provider_limits,
                    &self.oauth_code_input,
                    palette,
                    window,
                    cx,
                ))
            })
            .when(credential_scan_modal_open, |this| {
                this.child(render_credential_scan_modal(
                    &self.app_state,
                    palette,
                    window,
                    cx,
                ))
            })
            .when_some(delete_confirm_modal, |this, target| {
                this.child(render_delete_confirm_modal(
                    &self.app_state,
                    &target,
                    palette,
                    window,
                    cx,
                ))
            })
            .when_some(pending_large_asset_import, |this, pending| {
                this.child(render_large_asset_import_modal(
                    &self.app_state,
                    &pending,
                    palette,
                    window,
                    cx,
                ))
            })
            .when_some(asset_editor_modal, |this, draft| {
                this.child(render_asset_editor_modal(
                    &self.app_state,
                    &draft,
                    palette,
                    window,
                    cx,
                ))
            })
            .when_some(asset_import_wizard, |this, wiz| {
                this.child(render_structured_import_modal(
                    &self.app_state,
                    &wiz,
                    palette,
                    window,
                    cx,
                ))
            })
            .when_some(skill_add_modal, |this, draft| {
                this.child(render_skill_add_modal(
                    &self.app_state,
                    &draft,
                    palette,
                    window,
                    cx,
                ))
            })
            .when_some(mcp_add_modal, |this, draft| {
                this.child(render_mcp_add_modal(
                    &self.app_state,
                    &draft,
                    palette,
                    window,
                    cx,
                ))
            })
            .when_some(attachment_preview, |this, target| {
                this.child(render_attachment_preview_modal(
                    &self.app_state,
                    &target,
                    target.removable_composer_chip_id.as_ref().map(|_| {
                        self.composer_input.read(cx).focus_handle(cx)
                    }),
                    palette,
                    window,
                    cx,
                ))
            })
            .when_some(modules_popup_target, |this, target| {
                this.child(render_modules_popup_modal(
                    &self.app_state,
                    &target,
                    timeline_scroll_y,
                    palette,
                    cx,
                ))
            })
            .when_some(room_member_modal, |this, modal| {
                this.child(crate::ui::room::render_room_member_modal(
                    &self.app_state,
                    &modal,
                    room_modal_gen,
                    palette,
                    window,
                    cx,
                ))
            })
            // Global top-right remote pairing approval card (visible from Workspace / any non-RemoteAccess view)
            .when_some(
                crate::ui::pairing_approval_overlay::render_pairing_approval_overlay(
                    &self.app_state,
                    palette,
                    cx,
                ),
                gpui_kit::ParentElement::child,
            )
            // Unified floating right-click context menu overlay (topmost deferred layer)
            .when_some(
                crate::ui::context_menu::render_active_context_menu_overlay(
                    &self.app_state,
                    palette,
                    window,
                    cx,
                ),
                gpui_kit::ParentElement::child,
            )
    }
}

#[cfg(test)]
mod tests {
    use super::OverlayState;
    use crate::infra::logging::TracingRingBuffer;
    use crate::infra::version_consistency::{
        ComponentConsistencyStatus, ComponentIdentityCheck, RuntimeComponent,
        RuntimeConsistencyReport,
    };
    use crate::state::{DesktopStore, ModulesPopupTarget};
    use std::sync::Arc;

    fn make_test_store() -> (tempfile::TempDir, DesktopStore) {
        let rt = Arc::new(
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("runtime"),
        );
        let tmp = tempfile::tempdir().expect("tempdir");
        let store = DesktopStore::bootstrap(
            rt,
            tmp.path().join("desktop.toml"),
            tmp.path().join("desktop.db"),
            true,
            TracingRingBuffer::new(),
        );
        (tmp, store)
    }

    fn consistent_check(component: RuntimeComponent) -> ComponentIdentityCheck {
        ComponentIdentityCheck {
            component,
            status: ComponentConsistencyStatus::Consistent,
            expected_fp: "aaa".into(),
            actual_fp: Some("aaa".into()),
            expected_profile: "debug".into(),
            actual_profile: Some("debug".into()),
            running_pid: None,
            binary_path: None,
            suggested_binary_path: None,
            detail: "ok".into(),
        }
    }

    #[test]
    fn covers_workspace_includes_modules_popup_and_runtime_consistency_modal() {
        let (_tmp, mut store) = make_test_store();
        assert!(!OverlayState::capture(&store).covers_workspace());

        store.modules_popup_target = Some(ModulesPopupTarget::Session("t1".into()));
        assert!(OverlayState::capture(&store).covers_workspace());
        store.modules_popup_target = None;
        assert!(!OverlayState::capture(&store).covers_workspace());

        let mut daemon = consistent_check(RuntimeComponent::Daemon);
        daemon.status = ComponentConsistencyStatus::StaleBinary;
        daemon.actual_fp = Some("bbb".into());
        let report = RuntimeConsistencyReport {
            checked_at: "now".into(),
            workspace_root: None,
            desktop: consistent_check(RuntimeComponent::Desktop),
            cli: consistent_check(RuntimeComponent::Cli),
            daemon,
        };
        store.runtime_consistency_auto_attempted_sig = Some(report.mismatch_signature());
        store.runtime_consistency = Some(report);
        assert!(OverlayState::capture(&store).covers_workspace());
    }
}
