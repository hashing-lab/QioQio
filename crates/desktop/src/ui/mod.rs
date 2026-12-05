pub mod approvals_drawer;
pub mod chat_header;
pub mod command_palette;
pub mod composer;
pub mod dev_panel;
pub mod diff_panel;
pub mod git_modal;
pub mod messages_timeline;
pub mod rail;
pub mod settings_modal;
pub mod shell;
pub mod sidebar;
pub mod surface_picker;
pub mod terminal_drawer;
pub mod welcome_view;
pub mod workspace_views;

pub use shell::{DesktopShell, bind_global_keys};
