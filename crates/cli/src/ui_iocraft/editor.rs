//! Codex / Claude-style `Ctrl+G` external `$VISUAL` / `$EDITOR` prompt composition.
//!
//! Safely suspends fullscreen raw mode, launches the user's preferred terminal
//! editor on a temporary Markdown draft file, restores the fullscreen TUI via
//! an RAII guard, and returns the edited prompt text.

use std::io::{self, Write};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::{Result, bail};
use crossterm::cursor::{Hide, Show};
use crossterm::event::{
    DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture,
};
use crossterm::execute;
use crossterm::terminal::{
    Clear, ClearType, EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode,
    enable_raw_mode,
};

static DRAFT_SEQ: AtomicU64 = AtomicU64::new(1);

/// Parses `$VISUAL` / `$EDITOR` (supporting flags like `code --wait`), falling back to `vi`.
pub fn resolve_editor_command(visual: Option<&str>, editor: Option<&str>) -> Vec<String> {
    let raw = visual
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| editor.map(str::trim).filter(|s| !s.is_empty()))
        .unwrap_or("vi");
    let parts: Vec<String> = raw.split_whitespace().map(str::to_owned).collect();
    if parts.is_empty() {
        vec!["vi".to_owned()]
    } else {
        parts
    }
}

struct TuiSuspendGuard;

impl TuiSuspendGuard {
    fn enter() -> io::Result<Self> {
        let mut out = io::stdout();
        let _ = disable_raw_mode();
        execute!(
            out,
            DisableMouseCapture,
            DisableBracketedPaste,
            LeaveAlternateScreen,
            Show
        )?;
        out.flush()?;
        Ok(Self)
    }
}

impl Drop for TuiSuspendGuard {
    fn drop(&mut self) {
        let mut out = io::stdout();
        let _ = execute!(
            out,
            EnterAlternateScreen,
            Clear(ClearType::All),
            EnableMouseCapture,
            EnableBracketedPaste,
            Hide
        );
        let _ = enable_raw_mode();
        let _ = out.flush();
    }
}

/// Opens `initial_text` in `$VISUAL` / `$EDITOR` (fallback `vi`), returning the
/// edited buffer text once the editor exits cleanly.
pub fn edit_draft_in_external_editor(initial_text: &str) -> Result<String> {
    let seq = DRAFT_SEQ.fetch_add(1, Ordering::Relaxed);
    let path = std::env::temp_dir().join(format!("qioqio-draft-{}-{seq}.md", std::process::id()));
    std::fs::write(&path, initial_text)?;

    let cmd_parts = resolve_editor_command(
        std::env::var("VISUAL").ok().as_deref(),
        std::env::var("EDITOR").ok().as_deref(),
    );
    let program = &cmd_parts[0];
    let args = &cmd_parts[1..];

    let status = {
        let _guard = TuiSuspendGuard::enter()?;
        Command::new(program).args(args).arg(&path).status()
    };

    let read_res = std::fs::read_to_string(&path);
    let _ = std::fs::remove_file(&path);

    let status = status.map_err(|e| anyhow::anyhow!("failed to launch editor '{program}': {e}"))?;
    if !status.success() {
        bail!("editor '{program}' exited with status {status}");
    }
    let edited = read_res?;
    Ok(edited.trim_end_matches(['\r', '\n']).to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_visual_then_editor_with_flags_and_falls_back_to_vi() {
        assert_eq!(
            resolve_editor_command(Some("code --wait"), Some("nano")),
            vec!["code", "--wait"]
        );
        assert_eq!(
            resolve_editor_command(Some("   "), Some("nvim -u NONE")),
            vec!["nvim", "-u", "NONE"]
        );
        assert_eq!(resolve_editor_command(None, None), vec!["vi"]);
    }
}
