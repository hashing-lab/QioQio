use std::time::Duration;

use tokio::sync::mpsc;

use crate::domain::{ToolKind, ToolStatus, WorkLogEntry};

#[derive(Clone, Debug)]
pub enum MockStreamDelta {
    ThinkingChunk {
        generation: u64,
        thread_id: String,
        turn_id: String,
        chunk: String,
    },
    ToolUpdate {
        generation: u64,
        thread_id: String,
        turn_id: String,
        entry: WorkLogEntry,
    },
    MarkdownChunk {
        generation: u64,
        thread_id: String,
        turn_id: String,
        chunk: String,
    },
    TerminalBytes {
        generation: u64,
        bytes: Vec<u8>,
    },
    TurnComplete {
        generation: u64,
        thread_id: String,
        turn_id: String,
    },
}

/// Spawns a realistic incremental agent turn simulation on Tokio, streaming thinking,
/// tool calls, terminal ANSI output, and markdown tokens back to GPUI.
pub fn spawn_mock_turn_stream(
    rt: &tokio::runtime::Runtime,
    generation: u64,
    thread_id: String,
    turn_id: String,
    prompt: String,
    delay_ms: u64,
) -> mpsc::UnboundedReceiver<MockStreamDelta> {
    let (tx, rx) = mpsc::unbounded_channel();
    let step_delay = Duration::from_millis(delay_ms.clamp(10, 400));

    rt.spawn(async move {
        let thinking_steps = [
            "Analyzing repository structure and active worktree status... ",
            "Checking related symbols with `rg` and verifying safety constraints... ",
            "Formulating minimal, well-tested implementation.",
        ];
        for chunk in thinking_steps {
            tokio::time::sleep(step_delay).await;
            if tx
                .send(MockStreamDelta::ThinkingChunk {
                    generation,
                    thread_id: thread_id.clone(),
                    turn_id: turn_id.clone(),
                    chunk: chunk.to_string(),
                })
                .is_err()
            {
                return;
            }
        }

        let tool_id = format!("sim-tool-{generation}");
        let _ = tx.send(MockStreamDelta::ToolUpdate {
            generation,
            thread_id: thread_id.clone(),
            turn_id: turn_id.clone(),
            entry: WorkLogEntry {
                id: tool_id.clone(),
                kind: ToolKind::Search,
                title: "Search workspace references".into(),
                target: format!("rg --files-with-matches \"{}\" crates/", truncate(&prompt, 24)),
                status: ToolStatus::Running,
                duration_ms: 120,
                summary: "Scanning crates/...".into(),
                detail_output: "Inspecting crates/core, crates/desktop, crates/daemon".into(),
                expanded: false,
                diff_stats: None,
                delegated_agent: None,
            },
        });

        let _ = tx.send(MockStreamDelta::TerminalBytes {
            generation,
            bytes: format!(
                "\r\n\x1b[36m[mock-agent]\x1b[0m handling prompt: \x1b[1m{}\x1b[0m\r\n",
                truncate(&prompt, 64)
            )
            .into_bytes(),
        });

        tokio::time::sleep(step_delay * 2).await;

        let _ = tx.send(MockStreamDelta::ToolUpdate {
            generation,
            thread_id: thread_id.clone(),
            turn_id: turn_id.clone(),
            entry: WorkLogEntry {
                id: tool_id,
                kind: ToolKind::Search,
                title: "Search workspace references".into(),
                target: "rg crates/".into(),
                status: ToolStatus::Success,
                duration_ms: 215,
                summary: "Found 4 matching symbols".into(),
                detail_output: "crates/desktop/src/ui/shell.rs\ncrates/core/src/engine.rs".into(),
                expanded: false,
                diff_stats: Some((12, 3)),
                delegated_agent: None,
            },
        });

        let md_chunks = [
            "### Mock Agent Response\n\n",
            "I processed your request (`",
            &truncate(&prompt, 48),
            "`) inside the isolated **worktree**.\n\n",
            "- Updated reactive state and recorded a new checkpoint.\n",
            "- Verified syntax tokens via **Tree-sitter** and Markdown via **pulldown-cmark**.\n\n",
            "```rust\n",
            "pub fn apply_mock_patch(thread_id: &str) -> bool {\n",
            "    tracing::info!(thread_id, \"applied mock patch\");\n",
            "    true\n",
            "}\n",
            "```\n\n",
            "> Tip: Open the **Developer Panel (`Ctrl+Shift+D`)** to inject approvals, questions, diffs, or errors at any time.",
        ];

        for chunk in md_chunks {
            tokio::time::sleep(step_delay).await;
            if tx
                .send(MockStreamDelta::MarkdownChunk {
                    generation,
                    thread_id: thread_id.clone(),
                    turn_id: turn_id.clone(),
                    chunk: chunk.to_string(),
                })
                .is_err()
            {
                return;
            }
        }

        let _ = tx.send(MockStreamDelta::TerminalBytes {
            generation,
            bytes: b"\x1b[32m[mock-agent]\x1b[0m turn completed (exit 0)\r\n".to_vec(),
        });

        let _ = tx.send(MockStreamDelta::TurnComplete {
            generation,
            thread_id,
            turn_id,
        });
    });

    rx
}

fn truncate(s: &str, max_chars: usize) -> String {
    let clean = s.replace('\n', " ");
    if clean.chars().count() <= max_chars {
        clean
    } else {
        let mut out: String = clean.chars().take(max_chars).collect();
        out.push_str("...");
        out
    }
}
