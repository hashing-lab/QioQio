use std::fmt::Write as _;

use anyhow::{Result, bail};
use qioqio_core::{BlackboardQuery, BlackboardStore, EventLog};
use serde_json::json;

use crate::i18n::{Locale, TextKey, tr};
use crate::interactive::controller::InteractiveSessionController;
use crate::interactive::distill::PendingDistillSkill;
use crate::interactive::history::{SessionMetrics, TranscriptEntry, format_event_tree};
use crate::interactive::memory_history::HistoryHit;
use crate::interactive::rewind::{RewindMode, RewindTurnNode, parse_rewind_args};
use crate::interactive::session_ops::SessionSummary;
use crate::interactive::settings::PendingSettingsDiff;
use crate::wiring::{compute_replay_stats, format_replay_stats_text};

/// Metadata describing a slash command for TUI hints and `rustyline` completion.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SlashCommandSpec {
    pub name: &'static str,
    pub usage: &'static str,
    pub description: &'static str,
    pub desc_key: TextKey,
}

/// Canonical list of interactive slash commands shared across TUI and plain REPL.
/// All slash command literals remain 100% English across all locales.
pub const SLASH_COMMANDS: &[SlashCommandSpec] = &[
    SlashCommandSpec { name: "/help", usage: "/help", description: "Show available interactive commands", desc_key: TextKey::CmdHelp },
    SlashCommandSpec { name: "/setup", usage: "/setup", description: "Run the 5-step onboarding & credential setup wizard", desc_key: TextKey::CmdSetup },
    SlashCommandSpec { name: "/lang", usage: "/lang [zh|en]", description: "Switch UI language (zh | en) and persist to config.toml", desc_key: TextKey::CmdLang },
    SlashCommandSpec { name: "/login", usage: "/login <provider> <api_key>", description: "Configure provider API key or custom OpenAI-compatible endpoint", desc_key: TextKey::CmdLogin },
    SlashCommandSpec { name: "/logout", usage: "/logout <provider>", description: "Remove a stored provider credential from credentials.toml", desc_key: TextKey::CmdLogout },
    SlashCommandSpec { name: "/provider", usage: "/provider", description: "Show configured/scanned providers, sources, and readiness", desc_key: TextKey::CmdProvider },
    SlashCommandSpec { name: "/stats", usage: "/stats", description: "Show active branch event, tool, token, and KV-cache statistics", desc_key: TextKey::CmdStats },
    SlashCommandSpec { name: "/status", usage: "/status", description: "Show 5-layer effective config, locale, and credential sources", desc_key: TextKey::CmdStatus },
    SlashCommandSpec { name: "/doctor", usage: "/doctor", description: "Run sandbox, network proxy, tools, and ACP adapter diagnostics", desc_key: TextKey::CmdDoctor },
    SlashCommandSpec { name: "/settings", usage: "/settings", description: "Open interactive settings & hot-plug console", desc_key: TextKey::CmdSettings },
    SlashCommandSpec { name: "/config", usage: "/config", description: "Alias for /settings", desc_key: TextKey::CmdConfig },
    SlashCommandSpec { name: "/plugins", usage: "/plugins", description: "Inspect and toggle M01-M12 harness plugins", desc_key: TextKey::CmdPlugins },
    SlashCommandSpec { name: "/model", usage: "/model [name]", description: "Select model ID or adjust reasoning effort", desc_key: TextKey::CmdModel },
    SlashCommandSpec { name: "/effort", usage: "/effort <low|medium|high|max>", description: "Set reasoning effort (low | medium | high | max)", desc_key: TextKey::CmdEffort },
    SlashCommandSpec { name: "/rewind", usage: "/rewind", description: "Rewind conversation memory and/or workspace snapshot", desc_key: TextKey::CmdRewind },
    SlashCommandSpec { name: "/distill", usage: "/distill [skill-name]", description: "Distill verified troubleshooting into a reusable SKILL.md", desc_key: TextKey::CmdDistill },
    SlashCommandSpec { name: "/new", usage: "/new", description: "Start a fresh interactive session", desc_key: TextKey::CmdNew },
    SlashCommandSpec { name: "/resume", usage: "/resume", description: "Resume an existing session from history", desc_key: TextKey::CmdResume },
    SlashCommandSpec { name: "/copy", usage: "/copy", description: "Copy the latest code block or reply via OSC 52", desc_key: TextKey::CmdCopy },
    SlashCommandSpec { name: "/tree", usage: "/tree", description: "Display the session event tree with active lineage and [HEAD]", desc_key: TextKey::CmdTree },
    SlashCommandSpec { name: "/tree rollback", usage: "/tree rollback <event_id>", description: "Losslessly roll back .head and context to an event ID or unique prefix", desc_key: TextKey::CmdTreeRollback },
    SlashCommandSpec { name: "/bb", usage: "/bb", description: "List blackboard entries and active intent locks", desc_key: TextKey::CmdBb },
    SlashCommandSpec { name: "/bb read", usage: "/bb read <key>", description: "Read a blackboard entry and any intent lease on <key>", desc_key: TextKey::CmdBbRead },
    SlashCommandSpec { name: "/bb write", usage: "/bb write <key> <value>", description: "Write a fact entry to the M04 blackboard", desc_key: TextKey::CmdBbWrite },
    SlashCommandSpec { name: "/hud", usage: "/hud [on|off|toggle]", description: "Toggle or inspect Swarm HUD (Alt+H, auto-collapses <85 cols)", desc_key: TextKey::CmdHud },
    SlashCommandSpec { name: "/compact", usage: "/compact", description: "Run L2 context compaction while preserving pinned constraints", desc_key: TextKey::CmdCompact },
    SlashCommandSpec { name: "/clear", usage: "/clear", description: "Clear the UI transcript view without modifying events.jsonl", desc_key: TextKey::CmdClear },
    SlashCommandSpec { name: "/mouse", usage: "/mouse", description: "Toggle terminal mouse capture in TUI mode", desc_key: TextKey::CmdMouse },
    SlashCommandSpec { name: "/exit", usage: "/exit", description: "Cleanly tear down sandbox and exit chat", desc_key: TextKey::CmdExit },
    SlashCommandSpec { name: "/quit", usage: "/quit", description: "Alias for /exit", desc_key: TextKey::CmdQuit },
    SlashCommandSpec { name: "/history", usage: "/history [query]", description: "Search cross-session history via SQLite FTS5", desc_key: TextKey::CmdHistory },
    SlashCommandSpec { name: "/seed", usage: "/seed <har_path | raw_curl>", description: "Import .har or curl auth traffic seed into core:auth_seeds", desc_key: TextKey::CmdSeed },
    SlashCommandSpec { name: "/plan", usage: "/plan [on|off|status]", description: "Toggle or inspect read-only Plan Mode (core:plan)", desc_key: TextKey::CmdPlan },
    SlashCommandSpec { name: "/approve", usage: "/approve", description: "Approve core:plan and unlock write execution", desc_key: TextKey::CmdApprove },
    SlashCommandSpec { name: "/focus", usage: "/focus <agent_id|main>", description: "Focus Swarm HUD stream on <agent_id> or main", desc_key: TextKey::CmdFocus },
    SlashCommandSpec { name: "/kill", usage: "/kill <agent_id>", description: "Abort a stuck subagent branch by <agent_id>", desc_key: TextKey::CmdKill },
    SlashCommandSpec { name: "/team", usage: "/team <dev-squad|audit-wolfpack|ctf-strike>", description: "Switch multi-agent team preset (dev-squad | audit-wolfpack | ctf-strike)", desc_key: TextKey::CmdTeam },
    SlashCommandSpec { name: "/retest", usage: "/retest [id]", description: "Re-run verification or targeted retest [id]", desc_key: TextKey::CmdRetest },
    SlashCommandSpec { name: "/graph", usage: "/graph", description: "Render active multi-agent execution topology graph", desc_key: TextKey::CmdGraph },
    SlashCommandSpec { name: "/detach", usage: "/detach", description: "Detach current session into background mux runner", desc_key: TextKey::CmdDetach },
    SlashCommandSpec { name: "/mode", usage: "/mode [normal|plan|<scenario>|next]", description: "Cycle or select interaction mode (Normal, Plan Mode, or scenario preset)", desc_key: TextKey::CmdMode },
    SlashCommandSpec { name: "/undo", usage: "/undo", description: "Undo Turn-0.5 auto-configured scenario preset and restore previous mode", desc_key: TextKey::CmdUndo },
];

/// Parsed interactive slash command.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SlashCommand {
    Help,
    Setup,
    Lang(Option<String>),
    Login(Vec<String>),
    Logout(Option<String>),
    Provider,
    ProviderSwitch(String),
    Model(Vec<String>),
    Effort(Option<String>),
    Settings(String),
    Plugins(Vec<String>),
    ApplySettingsDiff(PendingSettingsDiff),
    Status,
    Doctor,
    Hud(Option<String>),
    Rewind {
        target: Option<String>,
        mode: Option<RewindMode>,
    },
    New,
    Resume(Option<String>),
    Copy,
    Distill(Option<String>),
    ConfirmDistill(PendingDistillSkill),
    ApplySetup {
        locale: Locale,
        secrets: Vec<String>,
        chosen_provider: Option<String>,
        chosen_model: Option<String>,
        chosen_scenario: Option<String>,
    },
    Stats,
    Tree,
    TreeRollback(String),
    BbList,
    BbRead(String),
    BbWrite {
        key: String,
        value: String,
    },
    Compact,
    Clear,
    MouseToggle,
    Quit,
    History(Option<String>),
    Seed(String),
    Plan(Option<String>),
    Approve,
    Mode(Option<String>),
    Undo,
    Focus(Option<String>),
    Kill(String),
    Team(Option<String>),
    Retest(Option<String>),
    Graph,
    Detach,
}

/// Outcome returned when executing a `SlashCommand`.
#[derive(Clone, Debug, PartialEq)]
pub enum SlashOutcome {
    Output(String),
    ConfirmNlDiff(PendingSettingsDiff),
    ConfirmDistill(PendingDistillSkill),
    ClearView,
    ToggleMouse,
    OpenSetup,
    OpenRewind {
        nodes: Vec<RewindTurnNode>,
        preselected_target: Option<String>,
    },
    OpenSessionPicker(Vec<SessionSummary>),
    OpenHistorySearch {
        query: Option<String>,
        hits: Vec<HistoryHit>,
    },
    Osc52Copy {
        seq: String,
        notice: String,
    },
    Exit,
    HistorySynced {
        notice: String,
        entries: Vec<TranscriptEntry>,
        metrics: SessionMetrics,
    },
}

/// Parses an interactive input line using default English error messages.
pub fn parse_slash_command(input: &str) -> std::result::Result<Option<SlashCommand>, String> {
    parse_slash_command_localized(input, Locale::EnUs)
}

/// Parses an interactive input line, rejecting non-English localized `/` commands cleanly.
pub fn parse_slash_command_localized(
    input: &str,
    locale: Locale,
) -> std::result::Result<Option<SlashCommand>, String> {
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
        "/setup" => {
            if parts.len() > 1 {
                return Err("usage: /setup".to_owned());
            }
            Ok(Some(SlashCommand::Setup))
        }
        "/lang" => match parts.as_slice() {
            [_] => Ok(Some(SlashCommand::Lang(None))),
            [_, arg] => Ok(Some(SlashCommand::Lang(Some((*arg).to_owned())))),
            _ => Err(tr(locale, TextKey::LangUsage).to_owned()),
        },
        "/login" => Ok(Some(SlashCommand::Login(
            parts[1..].iter().map(|s| (*s).to_owned()).collect(),
        ))),
        "/logout" => match parts.as_slice() {
            [_] => Ok(Some(SlashCommand::Logout(None))),
            [_, prov] => Ok(Some(SlashCommand::Logout(Some((*prov).to_owned())))),
            _ => Err(tr(locale, TextKey::LogoutUsage).to_owned()),
        },
        "/provider" => {
            if parts.len() <= 1 {
                Ok(Some(SlashCommand::Provider))
            } else {
                Ok(Some(SlashCommand::ProviderSwitch(parts[1..].join(" "))))
            }
        }
        "/status" => {
            if parts.len() > 1 {
                return Err("usage: /status".to_owned());
            }
            Ok(Some(SlashCommand::Status))
        }
        "/doctor" => {
            if parts.len() > 1 {
                return Err("usage: /doctor".to_owned());
            }
            Ok(Some(SlashCommand::Doctor))
        }
        "/settings" | "/config" => {
            let tail = trimmed
                .split_once(char::is_whitespace)
                .map(|(_, rest)| rest.trim().to_owned())
                .unwrap_or_default();
            Ok(Some(SlashCommand::Settings(tail)))
        }
        "/plugins" => Ok(Some(SlashCommand::Plugins(
            parts[1..].iter().map(|s| (*s).to_owned()).collect(),
        ))),
        "/model" => Ok(Some(SlashCommand::Model(
            parts[1..].iter().map(|s| (*s).to_owned()).collect(),
        ))),
        "/effort" => match parts.as_slice() {
            [_] => Ok(Some(SlashCommand::Effort(None))),
            [_, arg] => Ok(Some(SlashCommand::Effort(Some((*arg).to_owned())))),
            _ => Err("usage: /effort [low|medium|high|max]".to_owned()),
        },
        "/rewind" => {
            let (target, mode) = parse_rewind_args(&parts[1..], locale)?;
            Ok(Some(SlashCommand::Rewind { target, mode }))
        }
        "/distill" => match parts.as_slice() {
            [_] => Ok(Some(SlashCommand::Distill(None))),
            [_, name] => Ok(Some(SlashCommand::Distill(Some((*name).to_owned())))),
            _ => Err("usage: /distill [skill-name]".to_owned()),
        },
        "/new" => {
            if parts.len() > 1 {
                return Err("usage: /new".to_owned());
            }
            Ok(Some(SlashCommand::New))
        }
        "/resume" => {
            let tail = trimmed
                .split_once(char::is_whitespace)
                .map(|(_, rest)| rest.trim().to_owned())
                .unwrap_or_default();
            if tail.is_empty() {
                Ok(Some(SlashCommand::Resume(None)))
            } else {
                Ok(Some(SlashCommand::Resume(Some(tail))))
            }
        }
        "/copy" => {
            if parts.len() > 1 {
                return Err("usage: /copy".to_owned());
            }
            Ok(Some(SlashCommand::Copy))
        }
        "/hud" => match parts.as_slice() {
            [_] => Ok(Some(SlashCommand::Hud(None))),
            [_, arg] => Ok(Some(SlashCommand::Hud(Some((*arg).to_owned())))),
            _ => Err("usage: /hud [on|off|toggle|status]".to_owned()),
        },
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
            [_, sub, key, rest @ ..] if sub.eq_ignore_ascii_case("write") && !rest.is_empty() => {
                Ok(Some(SlashCommand::BbWrite {
                    key: (*key).to_owned(),
                    value: rest.join(" "),
                }))
            }
            [_, sub, ..] if sub.eq_ignore_ascii_case("write") => {
                Err("usage: /bb write <key> <value>".to_owned())
            }
            _ => Err("usage: /bb | /bb read <key> | /bb write <key> <value>".to_owned()),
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
        "/history" => match parts.as_slice() {
            [] | [_] => Ok(Some(SlashCommand::History(None))),
            [_, rest @ ..] => Ok(Some(SlashCommand::History(Some(rest.join(" "))))),
        },
        "/seed" => {
            let tail = trimmed
                .split_once(char::is_whitespace)
                .map(|(_, rest)| rest.trim().to_owned())
                .unwrap_or_default();
            if tail.is_empty() {
                return Err(tr(locale, TextKey::SeedUsage).to_owned());
            }
            Ok(Some(SlashCommand::Seed(tail)))
        }
        "/plan" => {
            let tail = trimmed
                .split_once(char::is_whitespace)
                .map(|(_, rest)| rest.trim().to_owned())
                .filter(|s| !s.is_empty());
            Ok(Some(SlashCommand::Plan(tail)))
        }
        "/approve" => {
            if parts.len() > 1 {
                return Err("usage: /approve".to_owned());
            }
            Ok(Some(SlashCommand::Approve))
        }
        "/mode" => {
            let tail = trimmed
                .split_once(char::is_whitespace)
                .map(|(_, rest)| rest.trim().to_owned())
                .filter(|s| !s.is_empty());
            Ok(Some(SlashCommand::Mode(tail)))
        }
        "/undo" => {
            if parts.len() > 1 {
                return Err("usage: /undo".to_owned());
            }
            Ok(Some(SlashCommand::Undo))
        }
        "/focus" => match parts.as_slice() {
            [_] => Ok(Some(SlashCommand::Focus(None))),
            [_, target] => Ok(Some(SlashCommand::Focus(Some((*target).to_owned())))),
            _ => Err(tr(locale, TextKey::FocusUsage).to_owned()),
        },
        "/kill" => match parts.as_slice() {
            [_, id] => Ok(Some(SlashCommand::Kill((*id).to_owned()))),
            _ => Err(tr(locale, TextKey::KillUsage).to_owned()),
        },
        "/team" => match parts.as_slice() {
            [_] => Ok(Some(SlashCommand::Team(None))),
            [_, preset] => Ok(Some(SlashCommand::Team(Some((*preset).to_owned())))),
            _ => Err(tr(locale, TextKey::TeamUsage).to_owned()),
        },
        "/retest" => match parts.as_slice() {
            [_] => Ok(Some(SlashCommand::Retest(None))),
            [_, id] => Ok(Some(SlashCommand::Retest(Some((*id).to_owned())))),
            _ => Err(tr(locale, TextKey::RetestUsage).to_owned()),
        },
        "/graph" => {
            if parts.len() > 1 {
                return Err("usage: /graph".to_owned());
            }
            Ok(Some(SlashCommand::Graph))
        }
        "/detach" => {
            if parts.len() > 1 {
                return Err("usage: /detach".to_owned());
            }
            Ok(Some(SlashCommand::Detach))
        }
        _ => Err(format!(
            "{} '{cmd}'; {}",
            tr(locale, TextKey::UnknownSlashPrefix),
            tr(locale, TextKey::TryHelpSuffix)
        )),
    }
}

/// Formats the interactive `/help` command reference in English.
pub fn format_help_text() -> String {
    format_help_text_for(Locale::EnUs)
}

/// Formats the interactive `/help` command reference in `locale`, preserving 100% English `/` literals.
pub fn format_help_text_for(locale: Locale) -> String {
    let mut out = format!("{}\n", tr(locale, TextKey::HelpHeader));
    for spec in SLASH_COMMANDS {
        let desc = tr(locale, spec.desc_key);
        let _ = writeln!(out, "  {:<28} {}", spec.usage, desc);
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
/// returning `None` for controller-handled commands.
pub(crate) async fn execute_readonly_slash(
    cmd: &SlashCommand,
    locale: Locale,
    event_log: &dyn EventLog,
    blackboard: &dyn BlackboardStore,
) -> Option<Result<SlashOutcome>> {
    match cmd {
        SlashCommand::Help => Some(Ok(SlashOutcome::Output(format_help_text_for(locale)))),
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
        SlashCommand::Setup => Some(Ok(SlashOutcome::OpenSetup)),
        SlashCommand::Clear => Some(Ok(SlashOutcome::ClearView)),
        SlashCommand::MouseToggle => Some(Ok(SlashOutcome::ToggleMouse)),
        SlashCommand::Quit => Some(Ok(SlashOutcome::Exit)),
        SlashCommand::TreeRollback(_)
        | SlashCommand::Compact
        | SlashCommand::Lang(_)
        | SlashCommand::Login(_)
        | SlashCommand::Logout(_)
        | SlashCommand::Provider
        | SlashCommand::ProviderSwitch(_)
        | SlashCommand::Model(_)
        | SlashCommand::Effort(_)
        | SlashCommand::Settings(_)
        | SlashCommand::Plugins(_)
        | SlashCommand::ApplySettingsDiff(_)
        | SlashCommand::Status
        | SlashCommand::Doctor
        | SlashCommand::Hud(_)
        | SlashCommand::Rewind { .. }
        | SlashCommand::New
        | SlashCommand::Resume(_)
        | SlashCommand::Copy
        | SlashCommand::Distill(_)
        | SlashCommand::ConfirmDistill(_)
        | SlashCommand::BbWrite { .. }
        | SlashCommand::ApplySetup { .. }
        | SlashCommand::History(_)
        | SlashCommand::Seed(_)
        | SlashCommand::Plan(_)
        | SlashCommand::Approve
        | SlashCommand::Mode(_)
        | SlashCommand::Undo
        | SlashCommand::Focus(_)
        | SlashCommand::Kill(_)
        | SlashCommand::Team(_)
        | SlashCommand::Retest(_)
        | SlashCommand::Graph
        | SlashCommand::Detach => None,
    }
}

/// Executes a parsed `SlashCommand` against a live `InteractiveSessionController`.
pub async fn execute_slash_command(
    cmd: SlashCommand,
    controller: &InteractiveSessionController,
) -> Result<SlashOutcome> {
    if let Some(res) = execute_readonly_slash(
        &cmd,
        controller.locale(),
        controller.event_log().as_ref(),
        controller.blackboard().as_ref(),
    )
    .await
    {
        return res;
    }
    controller.execute_slash(cmd).await
}
