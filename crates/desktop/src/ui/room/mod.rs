//! Native GPUI Multi-Agent Room UI components:
//! - Theme-aware deterministic participant accents & attribution badges (`accents.rs`)
//! - Compact 36px Member Strip shown strictly on multi-agent threads (`member_strip.rs`)
//! - Add / Edit Room Member modal with built-in team presets (`member_modal.rs`)
//! - Right Dock Member Inspector with independent tool log & steer box (`member_inspector.rs`)

pub mod accents;
pub mod composer_controls;
pub mod member_inspector;
mod member_inspector_stream;
pub mod member_modal;
mod member_modal_fields;
pub mod member_strip;

pub use accents::{
    RoomAccentColors, member_state_dot_color, member_state_label, member_state_short_label,
    render_participant_badge, room_accent_colors,
};
pub use composer_controls::{
    build_room_target_popover, render_room_worktree_toggle, resolve_room_busy_steer_target,
};
pub use member_inspector::render_room_member_inspector;
pub use member_modal::render_room_member_modal;
pub use member_strip::render_member_strip;
