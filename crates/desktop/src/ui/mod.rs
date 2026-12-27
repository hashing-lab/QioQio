pub mod approvals_drawer;
pub mod attachment_preview;
pub mod blackboard;
pub mod brand_icons;
pub mod call_trace_view;
pub mod chat_header;
pub mod code_view;
pub mod command_palette;
pub mod composer;
pub mod context_menu;
pub mod controls;
pub mod dev_panel;
pub mod diff_panel;
mod document_preview;
pub mod feedback_modal;
pub mod file_icons;
pub mod file_tree_panel;
pub mod git_modal;
mod lens_rings;
pub mod messages_timeline;
pub mod modules_popup;
pub mod motion;
pub mod new_project_modal;
pub mod pairing_approval_overlay;
pub mod popover;
mod preview_scroll;
pub mod provider_modal;
pub mod qr_code;
pub mod rail;
pub mod remote_ssh_modal;
pub mod research_panel;
pub mod room;
pub mod schedules_page;
pub mod settings_modal;
pub mod shell;
mod shortcut_hints;
pub mod sidebar;
pub mod summary_panel;
pub mod surface_picker;
mod panel_tabs;
pub mod terminal_drawer;
pub mod toast;
pub mod web_panel;
pub mod welcome_view;
pub mod window_drag;
pub mod workspace_views;

pub use shell::{
    CloseWindow, DesktopShell, HideApp, HideOthers, MinimizeWindow, NewThread, OpenSettings,
    QuitApp, ShowAllApps, ToggleCommandPalette, ToggleDevPanel, ToggleDiffPanel, ToggleSidebar,
    ToggleSummaryPanel, ToggleTerminalDrawer, ZoomWindow, bind_global_keys,
};

mod thread_confirmation;
