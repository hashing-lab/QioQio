//! Headless UI protocol core (`ui_core`): the render-free business layer of
//! interactive `chat`.
//!
//! # Dependency rule (one-way, enforced)
//!
//! ```text
//!   UiFrontend (ratatui / iocraft / test mock)  ← only paints & emits
//!        │  UiAction            ▲ UiEvent + UiViewSnapshot (watch)
//!        ▼                      │
//!   UiController ──► InteractiveSessionController ──► agent engine
//!   ComposerCore (pure input state machine)
//!   SemanticBlock (pure scrollback model)
//! ```
//!
//! Nothing in `ui_core/` may import `ratatui`, `iocraft`, `crossterm` drawing
//! types, or embed ANSI escape sequences. Rendering frontends depend on
//! `ui_core`, never the reverse.

pub mod composer_core;
pub mod controller;
pub mod frontend;
pub mod paste_pool;
pub mod protocol;
pub mod semantic_blocks;

#[cfg(test)]
mod composer_core_tests;

pub use composer_core::{
    ComposerCore, FileCompleter, HistoryRing, PasteExpandError, PopupItem, PopupKind,
    PopupMenuModel, WorkspaceFileCompleter, default_slash_popup_items, PILL_FOLD_CHARS,
    PILL_FOLD_LINES,
};
pub use controller::{UiController, UiControllerSession};
pub use frontend::{
    MockFrontend, MockFrontendRecorder, UiFrontend, detached_protocol_channels, run_headless_session,
};
pub use protocol::{
    ApprovalDecision, ApprovalPrompt, ApprovalTier, AskUserPrompt, ConfirmKind, ConfirmPrompt,
    NoticeLevel, SandboxBadge, StreamingDelta, TokenBudgetStatus, TurnPhase, UiAction, UiEvent,
    UiViewSnapshot,
};
pub use semantic_blocks::{
    DiffHunk, DiffLine, DiffLineKind, SemanticBlock, ToolCallAggregator, ToolCallStatus,
    classify_approval_tier, concise_tool_title, extract_file_diffs, truncate_preview,
};
