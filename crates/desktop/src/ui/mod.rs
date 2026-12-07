pub mod approvals_drawer;
pub mod brand_icons;
pub mod chat_header;
pub mod command_palette;
pub mod composer;
pub mod controls;
pub mod dev_panel;
pub mod diff_panel;
pub mod file_tree_panel;
pub mod git_modal;
pub mod messages_timeline;
pub mod motion;
pub mod provider_modal;
pub mod rail;
pub mod settings_modal;
pub mod shell;
pub mod sidebar;
pub mod status_bar;
pub mod surface_picker;
pub mod terminal_drawer;
pub mod toast;
pub mod welcome_view;
pub mod window_drag;
pub mod workspace_views;

pub use shell::{
    CloseWindow, DesktopShell, HideApp, HideOthers, MinimizeWindow, NewThread, OpenSettings,
    QuitApp, ShowAllApps, ToggleCommandPalette, ToggleDevPanel, ToggleDiffPanel, ToggleSidebar,
    ToggleTerminalDrawer, ZoomWindow, bind_global_keys,
};
