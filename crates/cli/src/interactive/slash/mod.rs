use std::fmt::Write as _;

use anyhow::{Result, bail};
use qioqio_core::{BlackboardQuery, BlackboardStore, EventLog};
use serde_json::json;

use crate::i18n::{Locale, TextKey, tr};
use crate::interactive::controller::InteractiveSessionController;
use crate::interactive::curate::{CurateRequest, CuratorPlan};
use crate::interactive::distill::PendingDistillSkill;
use crate::interactive::distill_patch::PendingSkillPatch;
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
    SlashCommandSpec { name: "/context", usage: "/context", description: "Visualize context window token distribution, tools/MCP, skills, and compaction headroom", desc_key: TextKey::CmdContext },
    SlashCommandSpec { name: "/status", usage: "/status", description: "Show 5-layer effective config, locale, and credential sources", desc_key: TextKey::CmdStatus },
    SlashCommandSpec { name: "/doctor", usage: "/doctor", description: "Run sandbox, network proxy, tools, and ACP adapter diagnostics", desc_key: TextKey::CmdDoctor },
    SlashCommandSpec { name: "/settings", usage: "/settings", description: "Open interactive settings & hot-plug console", desc_key: TextKey::CmdSettings },
    SlashCommandSpec { name: "/config", usage: "/config", description: "Alias for /settings", desc_key: TextKey::CmdConfig },
    SlashCommandSpec { name: "/plugins", usage: "/plugins", description: "Inspect and toggle M01-M12 harness plugins", desc_key: TextKey::CmdPlugins },
    SlashCommandSpec { name: "/model", usage: "/model [name]", description: "Select model ID or adjust reasoning effort", desc_key: TextKey::CmdModel },
    SlashCommandSpec { name: "/effort", usage: "/effort <low|medium|high|max>", description: "Set reasoning effort (low | medium | high | max)", desc_key: TextKey::CmdEffort },
    SlashCommandSpec { name: "/rewind", usage: "/rewind", description: "Rewind conversation memory and/or workspace snapshot", desc_key: TextKey::CmdRewind },
    SlashCommandSpec { name: "/sandbox", usage: "/sandbox [guard|strict|off|allow <path>|cross-warn on|off]", description: "Show or hot-switch the sandbox tier; grant session paths", desc_key: TextKey::CmdSandbox },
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
    SlashCommandSpec { name: "/compact", usage: "/compact [target_tokens]", description: "Run L2 context compaction; optional one-shot target token budget (preserves pinned constraints)", desc_key: TextKey::CmdCompact },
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
    SlashCommandSpec { name: "/spawn", usage: "/spawn [--role <role>] [--exec] [--executor <target>] [--steps <1..=12>] <task>", description: "Spawn a context-isolated subagent for a focused subtask", desc_key: TextKey::CmdSpawn },
    SlashCommandSpec { name: "/team", usage: "/team <dev-squad|audit-wolfpack|ctf-strike>", description: "Switch multi-agent team preset (dev-squad | audit-wolfpack | ctf-strike)", desc_key: TextKey::CmdTeam },
    SlashCommandSpec { name: "/retest", usage: "/retest [id]", description: "Re-run verification or targeted retest [id]", desc_key: TextKey::CmdRetest },
    SlashCommandSpec { name: "/graph", usage: "/graph", description: "Render active multi-agent execution topology graph", desc_key: TextKey::CmdGraph },
    SlashCommandSpec { name: "/detach", usage: "/detach", description: "Detach current session into background mux runner", desc_key: TextKey::CmdDetach },
    SlashCommandSpec { name: "/mode", usage: "/mode [act|plan|auto|next]", description: "Cycle or select work mode (act | plan | auto)", desc_key: TextKey::CmdMode },
    SlashCommandSpec { name: "/scenario", usage: "/scenario [minimal|software-dev|code-audit|cyber|general-collab-proposal]", description: "Show or switch active scenario preset (locks against auto-override)", desc_key: TextKey::CmdMode },
    SlashCommandSpec { name: "/undo", usage: "/undo", description: "Undo Turn-0.5 auto-configured scenario preset and restore previous mode", desc_key: TextKey::CmdUndo },
    SlashCommandSpec { name: "/curate", usage: "/curate [--dry-run | --force]", description: "Curator: preview and reversibly archive rotten skills / merge redundant ones", desc_key: TextKey::CmdCurate },
    SlashCommandSpec { name: "/goal", usage: "/goal [text]", description: "Show or update the sticky top-level goal kept across compactions", desc_key: TextKey::CmdGoal },
    SlashCommandSpec { name: "/diff", usage: "/diff [--staged | <git-ref>]", description: "Show uncommitted, staged, or branch git diff with line-level highlighting", desc_key: TextKey::CmdDiff },
    SlashCommandSpec { name: "/review", usage: "/review [base <ref> | commit <sha> | <focus>]", description: "Run prioritized [P0]-[P3] code review on uncommitted changes, base branch, or commit", desc_key: TextKey::CmdReview },
    SlashCommandSpec { name: "/fork", usage: "/fork [label]", description: "Fork the current session lineage into an independent branch session", desc_key: TextKey::CmdFork },
    SlashCommandSpec { name: "/rename", usage: "/rename [title]", description: "Show or set a human-friendly title for the current session", desc_key: TextKey::CmdRename },
    SlashCommandSpec { name: "/init", usage: "/init [--force]", description: "Generate a starter AGENTS.md guide from the workspace layout & build manifests", desc_key: TextKey::CmdInit },
    SlashCommandSpec { name: "/export", usage: "/export [path.md]", description: "Export the active session conversation transcript to a Markdown file", desc_key: TextKey::CmdExport },
    SlashCommandSpec { name: "/ps", usage: "/ps", description: "List active background subagent lanes, turn status, and intent locks", desc_key: TextKey::CmdPs },
    SlashCommandSpec { name: "/mcp", usage: "/mcp", description: "Inspect configured MCP servers, connection status, tools, and token footprint", desc_key: TextKey::CmdMcp },
    SlashCommandSpec { name: "/permissions", usage: "/permissions [read-only|workspace-write|full-auto]", description: "Show or apply a unified permission preset (read-only | workspace-write | full-auto)", desc_key: TextKey::CmdPermissions },
    SlashCommandSpec { name: "/cost", usage: "/cost", description: "Show session token usage, KV-cache savings, and estimated USD cost", desc_key: TextKey::CmdCost },
    SlashCommandSpec { name: "/memory", usage: "/memory [show|add <note>|clear]", description: "Inspect, view, add, or clear project and global memory/instruction files", desc_key: TextKey::CmdMemory },
    SlashCommandSpec { name: "/add-dir", usage: "/add-dir [path]", description: "List or grant read/write access to an additional directory for this session", desc_key: TextKey::CmdAddDir },
    SlashCommandSpec { name: "/todos", usage: "/todos [add|start|done|toggle|remove|clear]", description: "Manage the session task checklist and sync live progress to the HUD", desc_key: TextKey::CmdTodos },
    SlashCommandSpec { name: "/skills", usage: "/skills [show <name>]", description: "List discovered SKILL.md workflows or inspect one via /skills show <name>", desc_key: TextKey::CmdSkills },
    SlashCommandSpec { name: "/hooks", usage: "/hooks", description: "Inspect active harness lifecycle hooks, sandbox guards, and stop verifiers", desc_key: TextKey::CmdHooks },
    SlashCommandSpec { name: "/security-review", usage: "/security-review [base <ref> | commit <sha> | <focus>]", description: "Run automated secret pre-scan and security vulnerability review on pending changes", desc_key: TextKey::CmdSecurityReview },
    SlashCommandSpec { name: "/vim", usage: "/vim [on|off]", description: "Toggle Vim normal/insert keybindings in the interactive composer", desc_key: TextKey::CmdVim },
    SlashCommandSpec { name: "/theme", usage: "/theme [dark|light|high-contrast]", description: "Switch TUI color theme (dark | light | high-contrast | next)", desc_key: TextKey::CmdTheme },
    SlashCommandSpec { name: "/schedule", usage: "/schedule [list|add in <10m> <prompt>|add every <30m> <prompt>|add cron \"<expr>\" <prompt>|pause <id>|resume <id>|rm <id>|run <id>|history [id]]", description: "Manage persistent scheduled/recurring tasks", desc_key: TextKey::CmdSchedule },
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
        force: bool,
    },
    /// `/sandbox [guard|strict|off|allow <path>|cross-warn on|off]` — show or hot-switch
    /// the sandbox tier (`guard` is the denylist-only default; `ws` stays as a legacy
    /// alias), grant a session path, or toggle the cross-workspace write reminder.
    Sandbox(Option<String>),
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
    Context,
    Tree,
    TreeRollback(String),
    BbList,
    BbRead(String),
    BbWrite {
        key: String,
        value: String,
    },
    /// `/compact [target_tokens]`: the optional positive integer overrides the compaction
    /// target for this one manual run only.
    Compact(Option<usize>),
    Clear,
    MouseToggle,
    Quit,
    History(Option<String>),
    Seed(String),
    Plan(Option<String>),
    Approve,
    Mode(Option<String>),
    Scenario(Option<String>),
    Undo,
    Focus(Option<String>),
    Kill(String),
    /// `/spawn [--role <role>] [--exec] [--executor <target>] [--steps <1..=12>] <task>`:
    /// spawn a context-isolated subagent directly via M11.
    Spawn(String),
    Team(Option<String>),
    Retest(Option<String>),
    Graph,
    Detach,
    /// `/curate [--dry-run | --force]`: raw argument tail.
    Curate(Option<String>),
    /// Apply a previously previewed curator plan.
    ConfirmCurate(CuratorPlan),
    /// `/goal [text]`: show (no text) or update the sticky top-level goal.
    Goal(Option<String>),
    /// `/diff [--staged | <git-ref>]`: show workspace git diff as structured FileDiffBlocks.
    Diff(Option<String>),
    /// `/review [base <ref> | commit <sha> | <focus>]`: run prioritized code review.
    Review(Option<String>),
    /// `/fork [label]`: fork the active session into an independent sibling session.
    Fork(Option<String>),
    /// `/rename [title]`: show or set a human-readable title for the active session.
    Rename(Option<String>),
    /// `/init [--force]`: scaffold a starter `AGENTS.md` in the workspace.
    Init { force: bool },
    /// `/export [path.md]`: export active session transcript to Markdown.
    Export(Option<String>),
    /// `/ps`: list active subagents, turn state, and blackboard intent locks.
    Ps,
    /// `/mcp`: inspect configured MCP servers and their tools.
    Mcp,
    /// `/permissions [read-only|workspace-write|full-auto]`: inspect or apply permission preset.
    Permissions(Option<String>),
    /// `/cost`: show session token usage and estimated USD spend breakdown.
    Cost,
    /// `/memory [show|add <note>|clear]`: manage project & global memory files.
    Memory(Option<String>),
    /// `/add-dir [path]`: list or grant read/write access to an additional workspace directory.
    AddDir(Option<String>),
    /// `/todos [add|start|done|toggle|remove|clear]`: manage session checklist.
    Todos(Option<String>),
    /// `/skills [show <name>]`: inspect discovered SKILL.md files.
    Skills(Option<String>),
    /// `/hooks`: inspect active harness lifecycle hooks & plugins.
    Hooks,
    /// `/security-review [base <ref> | commit <sha> | <focus>]`: security & secret audit.
    SecurityReview(Option<String>),
    /// `/vim [on|off]`: toggle Vim keybindings in TUI composer.
    Vim(Option<String>),
    /// `/theme [dark|light|high-contrast]`: switch runtime TUI palette.
    Theme(Option<String>),
    /// `/schedule [list|add ...|pause|resume|rm|run|history]`: manage scheduled tasks.
    Schedule(Option<String>),
    /// Apply a previously previewed `/distill` Patch.
    ConfirmSkillPatch(PendingSkillPatch),
}

/// Parses `/curate` flags: none → `Preview`, exactly one of `--dry-run` / `--force`.
pub fn parse_curate_request(raw: Option<&str>, locale: Locale) -> std::result::Result<CurateRequest, String> {
    let Some(raw) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(CurateRequest::Preview);
    };
    let mut flags = Vec::new();
    for token in raw.split_whitespace() {
        match token.to_ascii_lowercase().as_str() {
            "--dry-run" | "--dry" => flags.push(CurateRequest::DryRun),
            "--force" | "-f" => flags.push(CurateRequest::Force),
            _ => return Err(format!("{} (got '{token}')", tr(locale, TextKey::CurateUsage))),
        }
    }
    match flags.as_slice() {
        [single] => Ok(*single),
        _ => Err(tr(locale, TextKey::CurateUsage).to_owned()),
    }
}

/// Outcome returned when executing a `SlashCommand`.
#[derive(Clone, Debug, PartialEq)]
pub enum SlashOutcome {
    Output(String),
    ContextInspector(Box<crate::ui_core::ContextInspectorData>),
    DiffReport(Box<crate::interactive::git_diff::WorkspaceDiffReport>),
    /// Emits `banner` notice and immediately dispatches `prompt` as an agent turn.
    SubmitPrompt {
        banner: String,
        prompt: String,
    },
    ConfirmNlDiff(PendingSettingsDiff),
    ConfirmDistill(PendingDistillSkill),
    ConfirmCurate(CuratorPlan),
    ConfirmSkillPatch(PendingSkillPatch),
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
            let (target, mode, force) = parse_rewind_args(&parts[1..], locale)?;
            Ok(Some(SlashCommand::Rewind { target, mode, force }))
        }
        "/sandbox" => {
            let tail = trimmed
                .split_once(char::is_whitespace)
                .map(|(_, rest)| rest.trim())
                .filter(|s| !s.is_empty());
            Ok(Some(SlashCommand::Sandbox(tail.map(str::to_owned))))
        }
        "/distill" => match parts.as_slice() {
            [_] => Ok(Some(SlashCommand::Distill(None))),
            [_, name] => Ok(Some(SlashCommand::Distill(Some((*name).to_owned())))),
            _ => Err("usage: /distill [skill-name]".to_owned()),
        },
        "/curate" => {
            let tail = trimmed
                .split_once(char::is_whitespace)
                .map(|(_, rest)| rest.trim())
                .filter(|s| !s.is_empty());
            parse_curate_request(tail, locale).map(|req| {
                Some(SlashCommand::Curate(match req {
                    CurateRequest::Preview => None,
                    CurateRequest::DryRun => Some("--dry-run".to_owned()),
                    CurateRequest::Force => Some("--force".to_owned()),
                }))
            })
        }
        "/goal" => {
            let tail = trimmed
                .split_once(char::is_whitespace)
                .map(|(_, rest)| rest.trim())
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            Ok(Some(SlashCommand::Goal(tail)))
        }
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
        "/context" => {
            if parts.len() > 1 {
                return Err("usage: /context".to_owned());
            }
            Ok(Some(SlashCommand::Context))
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
            let target = match parts.get(1) {
                None => None,
                Some(raw) => Some(
                    raw.parse::<usize>()
                        .ok()
                        .filter(|n| *n > 0)
                        .ok_or_else(|| tr(locale, TextKey::CompactUsage).to_owned())?,
                ),
            };
            if parts.len() > 2 {
                return Err(tr(locale, TextKey::CompactUsage).to_owned());
            }
            Ok(Some(SlashCommand::Compact(target)))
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
        "/scenario" => {
            let tail = trimmed
                .split_once(char::is_whitespace)
                .map(|(_, rest)| rest.trim().to_owned())
                .filter(|s| !s.is_empty());
            Ok(Some(SlashCommand::Scenario(tail)))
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
        "/spawn" => {
            let tail = trimmed
                .split_once(char::is_whitespace)
                .map(|(_, rest)| rest.trim())
                .unwrap_or("");
            if tail.is_empty() || matches!(tail, "--help" | "-h") {
                Err(tr(locale, TextKey::SpawnUsage).to_owned())
            } else {
                Ok(Some(SlashCommand::Spawn(tail.to_owned())))
            }
        }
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
        "/diff" => {
            let tail = trimmed
                .split_once(char::is_whitespace)
                .map(|(_, rest)| rest.trim().to_owned())
                .filter(|s| !s.is_empty());
            Ok(Some(SlashCommand::Diff(tail)))
        }
        "/review" => {
            let tail = trimmed
                .split_once(char::is_whitespace)
                .map(|(_, rest)| rest.trim().to_owned())
                .filter(|s| !s.is_empty());
            Ok(Some(SlashCommand::Review(tail)))
        }
        "/fork" => {
            let tail = trimmed
                .split_once(char::is_whitespace)
                .map(|(_, rest)| rest.trim().to_owned())
                .filter(|s| !s.is_empty());
            Ok(Some(SlashCommand::Fork(tail)))
        }
        "/rename" => {
            let tail = trimmed
                .split_once(char::is_whitespace)
                .map(|(_, rest)| rest.trim().to_owned())
                .filter(|s| !s.is_empty());
            Ok(Some(SlashCommand::Rename(tail)))
        }
        "/init" => match parts.as_slice() {
            [_] => Ok(Some(SlashCommand::Init { force: false })),
            [_, "--force" | "-f"] => Ok(Some(SlashCommand::Init { force: true })),
            _ => Err("usage: /init [--force]".to_owned()),
        },
        "/export" => {
            let tail = trimmed
                .split_once(char::is_whitespace)
                .map(|(_, rest)| rest.trim().to_owned())
                .filter(|s| !s.is_empty());
            Ok(Some(SlashCommand::Export(tail)))
        }
        "/ps" => {
            if parts.len() > 1 {
                return Err("usage: /ps".to_owned());
            }
            Ok(Some(SlashCommand::Ps))
        }
        "/mcp" => {
            if parts.len() > 1 {
                return Err("usage: /mcp".to_owned());
            }
            Ok(Some(SlashCommand::Mcp))
        }
        "/permissions" | "/perms" => {
            let tail = trimmed
                .split_once(char::is_whitespace)
                .map(|(_, rest)| rest.trim().to_owned())
                .filter(|s| !s.is_empty());
            Ok(Some(SlashCommand::Permissions(tail)))
        }
        "/cost" => {
            if parts.len() > 1 {
                return Err("usage: /cost".to_owned());
            }
            Ok(Some(SlashCommand::Cost))
        }
        "/memory" => {
            let tail = trimmed
                .split_once(char::is_whitespace)
                .map(|(_, rest)| rest.trim().to_owned())
                .filter(|s| !s.is_empty());
            Ok(Some(SlashCommand::Memory(tail)))
        }
        "/add-dir" => {
            let tail = trimmed
                .split_once(char::is_whitespace)
                .map(|(_, rest)| rest.trim().to_owned())
                .filter(|s| !s.is_empty());
            Ok(Some(SlashCommand::AddDir(tail)))
        }
        "/todos" | "/todo" => {
            let tail = trimmed
                .split_once(char::is_whitespace)
                .map(|(_, rest)| rest.trim().to_owned())
                .filter(|s| !s.is_empty());
            Ok(Some(SlashCommand::Todos(tail)))
        }
        "/skills" => {
            let tail = trimmed
                .split_once(char::is_whitespace)
                .map(|(_, rest)| rest.trim().to_owned())
                .filter(|s| !s.is_empty());
            Ok(Some(SlashCommand::Skills(tail)))
        }
        "/hooks" => {
            if parts.len() > 1 {
                return Err("usage: /hooks".to_owned());
            }
            Ok(Some(SlashCommand::Hooks))
        }
        "/security-review" => {
            let tail = trimmed
                .split_once(char::is_whitespace)
                .map(|(_, rest)| rest.trim().to_owned())
                .filter(|s| !s.is_empty());
            Ok(Some(SlashCommand::SecurityReview(tail)))
        }
        "/vim" => {
            let tail = trimmed
                .split_once(char::is_whitespace)
                .map(|(_, rest)| rest.trim().to_owned())
                .filter(|s| !s.is_empty());
            Ok(Some(SlashCommand::Vim(tail)))
        }
        "/theme" => {
            let tail = trimmed
                .split_once(char::is_whitespace)
                .map(|(_, rest)| rest.trim().to_owned())
                .filter(|s| !s.is_empty());
            Ok(Some(SlashCommand::Theme(tail)))
        }
        "/schedule" | "/sched" => {
            let tail = trimmed
                .split_once(char::is_whitespace)
                .map(|(_, rest)| rest.trim().to_owned())
                .filter(|s| !s.is_empty());
            Ok(Some(SlashCommand::Schedule(tail)))
        }
        _ => Err(format!(
            "{} '{cmd}'; {}",
            tr(locale, TextKey::UnknownSlashPrefix),
            tr(locale, TextKey::TryHelpSuffix)
        )),
    }
}

mod formatters;

pub use formatters::{
    execute_slash_command, format_bb_list_text, format_bb_read_text, format_help_text,
    format_help_text_for, format_stats_text,
};
pub(crate) use formatters::execute_readonly_slash;
