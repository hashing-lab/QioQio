//! Shared pure-Rust GPUI code & JSON presentation components.
//!
//! Used across Call Trace Inspector, Chat Markdown, FileTree preview, Attachment preview,
//! Settings appearance preview, and future developer/gateway inspection views so every
//! language and JSON payload shares one unified `CodeThemePalette` visual system.

pub mod code_block;
pub mod json_tree;
pub mod json_viewer;

pub use code_block::{
    CodeLineHighlight, render_code_card_with_header, render_selectable_code_body,
    render_selectable_code_body_compact, render_selectable_code_body_with_highlight,
    render_selectable_terminal_text, render_treesitter_code_card, render_treesitter_code_preview,
};
pub use json_tree::{format_collapsed_preview, json_path_child, try_parse_json_structure};
pub use json_viewer::{
    JsonViewerAction, JsonViewerDispatch, JsonViewerStateRef, render_json_card,
    render_smart_payload_card,
};
