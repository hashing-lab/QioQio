use std::fmt::Write as _;

use anyhow::{Result, bail};
use qioqio_core::{BlackboardQuery, BlackboardStore, EventLog};
use serde_json::json;

use crate::interactive::controller::InteractiveSessionController;
use crate::interactive::history::{SessionMetrics, TranscriptEntry, format_event_tree};
use crate::wiring::{compute_replay_stats, format_replay_stats_text};

/// Metadata describing a slash command for TUI hints and `rustyline` completion.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SlashCommandSpec {
    pub name: &'static str,
    pub usage: &'static str,
    pub description: &'static str,
}

/// Canonical list of interactive slash commands shared across TUI and plain REPL.
pub const SLASH_COMMANDS: &[SlashCommandSpec] = &[
    SlashCommandSpec {
        name: "/help",
        usage: "/help",
        description: "Show available interactive commands",
    },
    SlashCommandSpec {
        name: "/stats",
        usage: "/stats",
        description: "Show active branch event, tool, token, and KV-cache statistics",
    },
    SlashCommandSpec {
        name: "/tree",
        usage: "/tree",
        description: "Display the session event tree with active lineage and [HEAD]",
    },
    SlashCommandSpec {
        name: "/tree rollback",
        usage: "/tree rollback <event_id>",
        description: "Losslessly roll back .head and context to an event ID or unique prefix",
    },
    SlashCommandSpec {
        name: "/bb",
        usage: "/bb",
        description: "List blackboard entries and active intent locks",
    },
    SlashCommandSpec {
        name: "/bb read",
        usage: "/bb read <key>",
        description: "Read a blackboard entry and any intent lease on <key>",
    },
    SlashCommandSpec {
        name: "/compact",
        usage: "/compact",
        description: "Run L2 context compaction while preserving pinned constraints",
    },
    SlashCommandSpec {
        name: "/clear",
        usage: "/clear",
        description: "Clear the UI transcript view without modifying events.jsonl",
    },
    SlashCommandSpec {
        name: "/mouse",
        usage: "/mouse",
        description: "Toggle terminal mouse capture in TUI mode",
    },
    SlashCommandSpec {
        name: "/exit",
        usage: "/exit",
        description: "Cleanly tear down sandbox and exit chat",
    },
    SlashCommandSpec {
        name: "/quit",
        usage: "/quit",
        description: "Alias for /exit",
    },
];

/// Parsed interactive slash command.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SlashCommand {
    Help,
    Stats,
    Tree,
    TreeRollback(String),
    BbList,
    BbRead(String),
    Compact,
    Clear,
    MouseToggle,
    Quit,
}

/// Outcome returned when executing a `SlashCommand`.
#[derive(Clone, Debug, PartialEq)]
pub enum SlashOutcome {
    Output(String),
    ClearView,
    ToggleMouse,
    Exit,
    HistorySynced {
        notice: String,
        entries: Vec<TranscriptEntry>,
        metrics: SessionMetrics,
    },
}

/// Parses an interactive input line.
///
/// Returns `Ok(None)` if the input does not start with `/`, `Ok(Some(cmd))` on a valid slash
/// command, and `Err(msg)` on an unknown or malformed slash command.
pub fn parse_slash_command(input: &str) -> std::result::Result<Option<SlashCommand>, String> {
    let trimmed = input.trim();
    if !trimmed.starts_with('/') {
        return Ok(None);
    }

    let parts: Vec<&str> = trimmed.split_whitespace().collect();
    let cmd = parts[0].to_ascii_lowercase();
    match cmd.as_str() {
        "/help" | "/?" => {
            if parts.len() > 1 {
                return Err("usage: /help".to_owned());
            }
            Ok(Some(SlashCommand::Help))
        }
        "/stats" => {
            if parts.len() > 1 {
                return Err("usage: /stats".to_owned());
            }
            Ok(Some(SlashCommand::Stats))
        }
        "/tree" => match parts.as_slice() {
            [_] => Ok(Some(SlashCommand::Tree)),
            [_, sub] if sub.eq_ignore_ascii_case("rollback") => {
                Err("usage: /tree rollback <event_id>".to_owned())
            }
            [_, sub, id] if sub.eq_ignore_ascii_case("rollback") => {
                Ok(Some(SlashCommand::TreeRollback((*id).to_owned())))
            }
            _ => Err("usage: /tree | /tree rollback <event_id>".to_owned()),
        },
        "/bb" => match parts.as_slice() {
            [_] => Ok(Some(SlashCommand::BbList)),
            [_, sub] if sub.eq_ignore_ascii_case("list") => Ok(Some(SlashCommand::BbList)),
            [_, sub] if sub.eq_ignore_ascii_case("read") => {
                Err("usage: /bb read <key>".to_owned())
            }
            [_, sub, key] if sub.eq_ignore_ascii_case("read") => {
                Ok(Some(SlashCommand::BbRead((*key).to_owned())))
            }
            _ => Err("usage: /bb | /bb read <key>".to_owned()),
        },
        "/compact" => {
            if parts.len() > 1 {
                return Err("usage: /compact".to_owned());
            }
            Ok(Some(SlashCommand::Compact))
        }
        "/clear" => {
            if parts.len() > 1 {
                return Err("usage: /clear".to_owned());
            }
            Ok(Some(SlashCommand::Clear))
        }
        "/mouse" => {
            if parts.len() > 1 {
                return Err("usage: /mouse".to_owned());
            }
            Ok(Some(SlashCommand::MouseToggle))
        }
        "/exit" | "/quit" => {
            if parts.len() > 1 {
                return Err(format!("usage: {cmd}"));
            }
            Ok(Some(SlashCommand::Quit))
        }
        _ => Err(format!("unknown slash command '{cmd}'; try /help")),
    }
}

/// Formats the interactive `/help` command reference.
pub fn format_help_text() -> String {
    let mut out = String::from("Available slash commands:\n");
    for spec in SLASH_COMMANDS {
        let _ = writeln!(out, "  {:<28} {}", spec.usage, spec.description);
    }
    out.trim_end().to_owned()
}

/// Formats `/stats` over the active branch lineage using `wiring::compute_replay_stats` and
/// `wiring::format_replay_stats_text`.
pub async fn format_stats_text(event_log: &dyn EventLog) -> Result<String> {
    let head = event_log.head().await?;
    let head_str = head.as_ref().map(|h| h.as_str().to_owned());
    let events = match &head {
        Some(hid) => event_log.lineage(hid).await?,
        None => Vec::new(),
    };
    let stats = compute_replay_stats(&events);
    let payload = json!({
        "head": head_str,
        "count": events.len(),
        "stats": stats,
    });
    Ok(format_replay_stats_text(&payload))
}

/// Formats `/bb` listing blackboard entries and active intent locks.
pub async fn format_bb_list_text(store: &dyn BlackboardStore) -> Result<String> {
    let entries = store
        .list(BlackboardQuery {
            layer: None,
            kind: None,
            prefix: None,
            top_k: 64,
        })
        .await?;
    let intents = store.list_intents().await?;

    let mut out = String::new();
    let _ = writeln!(out, "Blackboard entries ({}):", entries.len());
    if entries.is_empty() {
        let _ = writeln!(out, "  (none)");
    } else {
        for entry in &entries {
            let val_preview = serde_json::to_string(&entry.value)
                .unwrap_or_else(|_| entry.value.to_string());
            let truncated: String = val_preview.chars().take(80).collect();
            let suffix = if val_preview.chars().count() > 80 {
                "..."
            } else {
                ""
            };
            let _ = writeln!(
                out,
                "  - {} [layer={:?}, kind={:?}, v={}, author={}] = {}{}",
                entry.key, entry.layer, entry.kind, entry.version, entry.author, truncated, suffix
            );
        }
    }

    let _ = writeln!(out, "Active intent locks ({}):", intents.len());
    if intents.is_empty() {
        let _ = writeln!(out, "  (none)");
    } else {
        for claim in &intents {
            let note = claim
                .note
                .as_deref()
                .map(|n| format!(", note=\"{n}\""))
                .unwrap_or_default();
            let _ = writeln!(
                out,
                "  - {} [owner={}, lease={}s, acquired={}{}]",
                claim.key,
                claim.owner,
                claim.lease_secs,
                claim.acquired_at.to_rfc3339(),
                note
            );
        }
    }

    Ok(out.trim_end().to_owned())
}

/// Formats `/bb read <key>` including entry metadata, JSON value, and any active intent lock.
pub async fn format_bb_read_text(store: &dyn BlackboardStore, key: &str) -> Result<String> {
    let trimmed = key.trim();
    if trimmed.is_empty() {
        bail!("blackboard key must not be empty");
    }

    let entry_opt = store.read(trimmed).await?;
    let intents = store.list_intents().await?;
    let lock = intents.into_iter().find(|c| c.key == trimmed);

    if entry_opt.is_none() && lock.is_none() {
        return Ok(format!("Blackboard key '{trimmed}' not found."));
    }

    let mut out = format!("Blackboard key '{trimmed}':\n");
    if let Some(entry) = entry_opt {
        let pretty = serde_json::to_string_pretty(&entry.value)
            .unwrap_or_else(|_| entry.value.to_string());
        let _ = writeln!(
            out,
            "  layer={:?}, kind={:?}, version={}, author={}, updated={}",
            entry.layer,
            entry.kind,
            entry.version,
            entry.author,
            entry.updated_at.to_rfc3339()
        );
        let _ = writeln!(out, "  value:\n{pretty}");
    } else {
        let _ = writeln!(out, "  entry: (none)");
    }

    if let Some(claim) = lock {
        let note = claim
            .note
            .as_deref()
            .map(|n| format!(", note=\"{n}\""))
            .unwrap_or_default();
        let _ = writeln!(
            out,
            "  intent_lock: owner={}, lease={}s, acquired={}{}",
            claim.owner,
            claim.lease_secs,
            claim.acquired_at.to_rfc3339(),
            note
        );
    }

    Ok(out.trim_end().to_owned())
}

/// Executes non-mutating slash commands directly against `event_log` and `blackboard`,
/// returning `None` for mutating commands (`TreeRollback`, `Compact`).
pub(crate) async fn execute_readonly_slash(
    cmd: &SlashCommand,
    event_log: &dyn EventLog,
    blackboard: &dyn BlackboardStore,
) -> Option<Result<SlashOutcome>> {
    match cmd {
        SlashCommand::Help => Some(Ok(SlashOutcome::Output(format_help_text()))),
        SlashCommand::Stats => Some(format_stats_text(event_log).await.map(SlashOutcome::Output)),
        SlashCommand::Tree => Some(
            async {
                let events = event_log.all_events().await?;
                let head = event_log.head().await?;
                Ok(SlashOutcome::Output(format_event_tree(&events, head.as_ref())))
            }
            .await,
        ),
        SlashCommand::BbList => Some(format_bb_list_text(blackboard).await.map(SlashOutcome::Output)),
        SlashCommand::BbRead(key) => {
            Some(format_bb_read_text(blackboard, key).await.map(SlashOutcome::Output))
        }
        SlashCommand::Clear => Some(Ok(SlashOutcome::ClearView)),
        SlashCommand::MouseToggle => Some(Ok(SlashOutcome::ToggleMouse)),
        SlashCommand::Quit => Some(Ok(SlashOutcome::Exit)),
        SlashCommand::TreeRollback(_) | SlashCommand::Compact => None,
    }
}

/// Executes a parsed `SlashCommand` against a live `InteractiveSessionController`.
pub async fn execute_slash_command(
    cmd: SlashCommand,
    controller: &InteractiveSessionController,
) -> Result<SlashOutcome> {
    if let Some(res) = execute_readonly_slash(
        &cmd,
        controller.event_log().as_ref(),
        controller.blackboard().as_ref(),
    )
    .await
    {
        return res;
    }
    controller.execute_slash(cmd).await
}
