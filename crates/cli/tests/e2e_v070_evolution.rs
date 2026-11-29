//! v0.7.0 evolution loop, CLI side: `[evolution]` config through the wiring layer, `/distill`
//! Patch mode with the session-boundary index freeze, untrusted-repo sanitization, the
//! `/curate` four-iron-rule curator and its zero-token gate, `/goal` + compaction, and the
//! bilingual slash/palette/TUI invariants.

#[path = "common/mod.rs"]
mod common;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use common::{TestDir, profiles_dir, tool_call};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use qioqio_cli::i18n::{Locale, TextKey, tr};
use qioqio_cli::interactive::controller::{
    ControllerConfig, ControllerEvent, ControllerSpawnOptions, InteractiveSessionController,
    RunUiState, SessionMetrics,
};
use qioqio_cli::interactive::curate::{ArchiveReason, CuratorInput, CuratorPlan, KeepReason, LOW_WIN_RATE, PROBATION_DAYS, apply_curator_plan, build_curator_plan};
use qioqio_cli::interactive::curate_ui::{format_curate_preview_plain, format_skill_patch_preview_plain};
use qioqio_cli::interactive::distill::RecoveryTrace;
use qioqio_cli::interactive::distill_patch::{DistillPlan, PendingSkillPatch, UntrustedSanitizer, build_patched_skill_md, merge_skill_bodies, plan_distill_mode, unified_diff, validate_distilled_output};
use qioqio_cli::interactive::skill_telemetry::{CurateGate, SKILL_STATS_FILE, SkillStatEntry, SkillStatsBook, TurnTelemetry, evaluate_curate_gate, format_compact_stamp_utc, format_rfc3339_utc, now_epoch_ms};
use qioqio_cli::interactive::slash::{SLASH_COMMANDS, SlashCommand, SlashOutcome, execute_slash_command, format_help_text_for, parse_curate_request, parse_slash_command_localized};
use qioqio_cli::interactive::tui::{TuiAction, handle_key_event};
use qioqio_cli::interactive::tui_state::ChatAppState;
use qioqio_cli::interactive::{curate, distill_patch, tui_render};
use qioqio_cli::policy::SecretRedactor;
use qioqio_cli::wiring::load_effective_profile;
use qioqio_core::{EventPayload, ToolOutput};
use qioqio_plugins::m02_progressive_skills::{SkillActivation, sha256};
use qioqio_profiles::schema::{CurateMode, MIN_CURATE_COOLDOWN_HOURS};
use qioqio_profiles::{CliOverrides, ProfileConfig, UserAuxConfig};
use serde_json::json;

const DAY_MS: u64 = 24 * 60 * 60 * 1000;
const DEFAULT_EVOLUTION: &str = "curate_cooldown_hours = 72\n";
const FOUR_SECTION_BODY: &str = "# fix-build\n\n## When to Use\n- Apply when cargo check fails.\n\n## Procedure\n1. Run cargo check.\n\n## Pitfalls\n- Do not ignore warnings.\n\n## Verification\n- cargo check passes.";

fn skill_md(name: &str, description: &str, triggers: &str, extra: &str, body: &str) -> String {
    format!("---\nname: {name}\ndescription: \"{description}\"\ntriggers: [{triggers}]{extra}\n---\n\n{body}\n")
}

fn write_skill(workdir: &Path, name: &str, md: &str) -> PathBuf {
    let dir = workdir.join(".agents/skills").join(name);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("SKILL.md");
    std::fs::write(&path, md).unwrap();
    path
}

fn builtin_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../skills")
}

fn skill_dirs(workdir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(workdir.join(".agents/skills")).unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
    names.sort();
    names
}

/// Minimal unified-diff applier used to prove the generated diff is valid.
fn apply_unified_diff(old: &str, diff: &str) -> String {
    let old_lines: Vec<&str> = old.lines().collect();
    let mut out: Vec<String> = Vec::new();
    let mut idx = 0usize;
    let mut lines = diff.lines().skip(2).peekable();
    while let Some(header) = lines.next() {
        assert!(header.starts_with("@@ -"), "bad hunk header {header}");
        let old_range = header.split_whitespace().nth(1).unwrap().trim_start_matches('-');
        let (start, len) = old_range.split_once(',').unwrap_or((old_range, "1"));
        let (start, len): (usize, usize) = (start.parse().unwrap(), len.parse().unwrap());
        let start = if len == 0 { start } else { start - 1 };
        while idx < start {
            out.push(old_lines[idx].to_owned());
            idx += 1;
        }
        let mut consumed = 0usize;
        while consumed < len {
            let line = lines.next().expect("hunk body line");
            match line.chars().next() {
                Some('+') => out.push(line[1..].to_owned()),
                Some(' ') => {
                    assert_eq!(&line[1..], old_lines[idx], "context mismatch");
                    out.push(old_lines[idx].to_owned());
                    idx += 1;
                    consumed += 1;
                }
                Some('-') => {
                    assert_eq!(&line[1..], old_lines[idx], "deletion mismatch");
                    idx += 1;
                    consumed += 1;
                }
                other => panic!("unexpected diff line {other:?}: {line}"),
            }
        }
        while lines.peek().is_some_and(|l| l.starts_with('+')) {
            out.push(lines.next().unwrap()[1..].to_owned());
        }
    }
    out.extend(old_lines[idx..].iter().map(|s| (*s).to_owned()));
    out.join("\n")
}

fn load_profile(dir: &TestDir, evolution: &str, extra_tables: &str) -> ProfileConfig {
    let body = format!("[sandbox]\nkind = \"local\"\n\n[plugins.config.m07_deterministic_verifier]\nstop_verify_commands = []\npoc_replay_command = \"$unset\"\n\n{extra_tables}[evolution]\n{evolution}");
    let overlay = dir.write_file("v070_overlay.toml", &body);
    load_effective_profile(&profiles_dir(), None, Some("software-dev"), &[overlay], Some(&CliOverrides::default()))
        .expect("load local profile")
}

type EventRx = tokio::sync::mpsc::UnboundedReceiver<ControllerEvent>;
async fn spawn(dir: &TestDir, workdir: &Path, profile: ProfileConfig, script: Option<PathBuf>, untrusted: bool) -> (InteractiveSessionController, EventRx) {
    let (ctrl, rx, _hitl) = InteractiveSessionController::spawn_with_options(
        ControllerConfig {
            profile,
            workdir: workdir.to_path_buf(),
            session_dir: Some(dir.child("sess")),
            resume: None,
            initial_prompt: None,
            mock_script: script,
            run_stop_without_writes: false,
            locale: Locale::EnUs,
            qioqio_home: Some(dir.qioqio_home()),
        },
        ControllerSpawnOptions { untrusted_repo: untrusted, ..ControllerSpawnOptions::default() },
    ).await.expect("spawn controller");
    (ctrl, rx)
}

/// Collects events until `Idle`, then keeps draining until the channel is quiet for 250ms
/// (telemetry and the curator hint are emitted right after the idle transition).
async fn collect_until_idle(rx: &mut EventRx) -> Vec<ControllerEvent> {
    let mut events = Vec::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(40);
    loop {
        let ev = tokio::time::timeout_at(deadline, rx.recv()).await.expect("timed out waiting for Idle").expect("controller channel closed");
        let done = matches!(ev, ControllerEvent::StatusChanged(RunUiState::Idle));
        events.push(ev);
        if done {
            break;
        }
    }
    while let Ok(Some(ev)) = tokio::time::timeout(Duration::from_millis(250), rx.recv()).await {
        events.push(ev);
    }
    events
}

fn stats(dir: &TestDir) -> SkillStatsBook {
    SkillStatsBook::load_or_default(&dir.qioqio_home().join(SKILL_STATS_FILE)).expect("load skill_stats.json")
}

fn turn_text(text: &str) -> serde_json::Value {
    json!({"role": "worker", "action": "response", "response": {"content": text, "finish_reason": "stop"}})
}

fn turn_tool(call_id: &str, name: &str, args: serde_json::Value) -> serde_json::Value {
    let call = tool_call(call_id, name, args);
    json!({"role": "worker", "action": "response", "response": {"content": "step", "finish_reason": "tool_calls", "tool_calls": [call]}})
}

fn raw_script(dir: &TestDir, turns: Vec<serde_json::Value>) -> PathBuf {
    let path = dir.child("mock_v070.json");
    std::fs::write(&path, serde_json::to_string_pretty(&json!({"schema_version": 1, "turns": turns})).unwrap()).unwrap();
    path
}

/// Number of observed `ToolResult` events of `tool` satisfying `predicate`.
fn tool_hits(events: &[ControllerEvent], tool: &str, predicate: impl Fn(&ToolOutput) -> bool) -> usize {
    events.iter().filter(|e| matches!(e, ControllerEvent::EventObserved(env)
        if matches!(&env.payload, EventPayload::ToolResult { tool_name, output, .. } if tool_name == tool && predicate(output)))).count()
}

fn hints(events: &[ControllerEvent]) -> Vec<String> {
    events.iter().filter_map(|e| match e { ControllerEvent::CurateHint(Some(h)) => Some(h.clone()), _ => None }).collect()
}

fn entry(uses: u64, wins: u64, created_ms: u64, last_used_ms: u64) -> SkillStatEntry {
    SkillStatEntry {
        uses, verified_wins: wins, aborts: uses - wins,
        created_epoch_ms: created_ms, created_at: format_rfc3339_utc(created_ms),
        last_used_epoch_ms: last_used_ms, last_used_at: format_rfc3339_utc(last_used_ms),
        ..SkillStatEntry::default()
    }
}

fn trace_with(failed: usize, skills: &[&str]) -> RecoveryTrace {
    RecoveryTrace {
        turn_index: 2,
        prompt: "fix the build".to_owned(),
        failed_steps: (0..failed).map(|i| format!("read (path=missing_{i}.txt) failed: not found")).collect(),
        recovery_steps: vec!["write (path=recovered.txt) succeeded: ok".to_owned()],
        verification_steps: vec!["Turn completed with verified status".to_owned()],
        final_summary: "recovered".to_owned(),
        tools_involved: vec!["read".to_owned(), "write".to_owned()],
        failed_attempts: failed,
        activated_skills: skills.iter().map(ToString::to_string).collect(),
    }
}

fn fixture(dir: &TestDir, now: u64) -> (SkillStatsBook, BTreeMap<String, String>) {
    let cases: [(&str, String, Option<SkillStatEntry>); 8] = [
        ("ctf-pentest", skill_md("ctf-pentest", "Shadow", "ctf", "", "# BUILTIN_SHADOW\n"), None),
        ("pinned-skill", skill_md("pinned-skill", "Do not touch", "pin", "\npinned: true", "# PINNED\n"), Some(entry(9, 0, now - 90 * DAY_MS, now))),
        ("new-skill", skill_md("new-skill", "Brand new", "fresh", "", "# NEW\n"), Some(entry(2, 0, now - 2 * DAY_MS, now))),
        ("rotten-skill", skill_md("rotten-skill", "Rotten", "rotten", "", "# ROTTEN\n"), Some(entry(6, 1, now - 60 * DAY_MS, now - 5 * DAY_MS))),
        ("zombie-skill", skill_md("zombie-skill", "Zombie", "zombie", "", "# ZOMBIE\n"), Some(entry(0, 0, now - 60 * DAY_MS, 0))),
        ("api-fetch", skill_md("api-fetch", "Fetch JSON APIs", "fetch, api, http", "", "# API\n\n## Steps\n- use http client\n"), Some(entry(10, 8, now - 60 * DAY_MS, now))),
        ("fetch-api", skill_md("fetch-api", "Fetch JSON APIs", "fetch, api, http", "", "# FETCH\n\n## Steps\n- retry on 429\n- use http client\n"), Some(entry(4, 3, now - 60 * DAY_MS, now))),
        ("good-skill", skill_md("good-skill", "Totally different", "garden", "", "# GOOD\n"), Some(entry(10, 9, now - 60 * DAY_MS, now))),
    ];
    let mut book = SkillStatsBook { verified_event_seq: 5, ..SkillStatsBook::default() };
    let mut original = BTreeMap::new();
    for (name, md, stat) in cases {
        write_skill(dir.path(), name, &md);
        original.insert(name.to_owned(), md);
        if let Some(stat) = stat {
            book.skills.insert(name.to_owned(), stat);
        }
    }
    (book, original)
}

/// Seeds `$QIOQIO_HOME/skill_stats.json` with `(skill, uses, wins, mutations)` rows.
fn seed_stats(dir: &TestDir, rows: &[(&str, u64, u64, u64)]) {
    let now = now_epoch_ms();
    let mut book = SkillStatsBook { verified_event_seq: 1, ..SkillStatsBook::default() };
    for (skill, uses, wins, mutations) in rows {
        book.skills.insert((*skill).to_owned(), SkillStatEntry { mutations_since_last_curate: *mutations, ..entry(*uses, *wins, now - 60 * DAY_MS, now - 60 * DAY_MS) });
    }
    book.save_atomic(&dir.qioqio_home().join(SKILL_STATS_FILE)).unwrap();
}

fn render_to_string(state: &mut ChatAppState) -> String {
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    let mut terminal = Terminal::new(TestBackend::new(110, 30)).unwrap();
    terminal.draw(|f| tui_render::render(f, state)).unwrap();
    let buffer = terminal.backend().buffer().clone();
    (0..buffer.area.height).map(|y| (0..buffer.area.width).map(|x| buffer[(x, y)].symbol()).collect::<String>()).collect::<Vec<_>>().join("\n")
}

#[path = "e2e_v070_evolution/distill_curate_tests.rs"]
mod distill_curate_tests;
#[path = "e2e_v070_evolution/daemon_curate_cli_tests.rs"]
mod daemon_curate_cli_tests;
