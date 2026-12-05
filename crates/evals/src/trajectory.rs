//! Trajectory statistics extracted from a session's `events.jsonl`.
//!
//! The stats back two things: the cost objectives of the GEPA comparison (steps, tokens) and
//! the baseline diagnosis of *wasted* work (failed calls, repeated identical calls, critic
//! retries, budget exhaustion).

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use qioqio_core::{EventLog, EventPayload, HookStage, JsonlTreeEventLog, Role};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::{EvalError, EvalResult};
use crate::suite::ExpectedTrajectoryEvent;

/// Tools whose only purpose is to look at code; counted separately as "retrieval".
const RETRIEVAL_TOOLS: &[&str] = &["read", "audited_rg", "ast_grep_wrapper", "skill_load"];
/// Longest tool sequence and message head kept in the report.
const MAX_TOOL_SEQUENCE: usize = 600;
const MAX_MESSAGE_HEAD: usize = 600;

/// Missing fields default to zero so reports written by older verifiers still parse.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct TrajectoryStats {
    pub events: usize,
    /// Number of model round trips (one per agent step, critic loops included).
    pub model_calls: usize,
    pub tool_calls: usize,
    pub failed_tool_calls: usize,
    /// Calls that repeat an earlier `(tool, arguments)` pair verbatim.
    pub repeated_tool_calls: usize,
    pub retrieval_calls: usize,
    /// Verbose model turns that produced text only (no tool call).
    pub text_only_turns: usize,
    pub critic_reviews: usize,
    pub stop_retries: usize,
    pub budget_exceeded: bool,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cached_tokens: u64,
    pub reasoning_tokens: u64,
    pub total_tokens: u64,
    pub tool_histogram: BTreeMap<String, usize>,
    pub tool_sequence: Vec<String>,
    /// Model calls made by sub-agents rather than the main agent.
    pub subagent_model_calls: usize,
    /// Successful `skill_load` calls: whether the skill under test was actually read.
    pub skill_loads: usize,
    /// Head of the last non-empty assistant message.
    pub final_message_head: String,
}

#[derive(Default)]
struct Collector {
    stats: TrajectoryStats,
    seen_calls: BTreeSet<(String, String)>,
    final_message: String,
    /// `agent_id` of the agent that received the user prompt.
    main_agent: Option<String>,
}

/// Parses `events.jsonl`, ignoring lines that are not valid JSON events.
pub fn parse(events_path: &Path) -> EvalResult<(TrajectoryStats, String)> {
    let raw = std::fs::read_to_string(events_path).map_err(|err| {
        EvalError::Execution(format!(
            "cannot read trajectory '{}': {err}",
            events_path.display()
        ))
    })?;
    let mut collector = Collector::default();
    for line in raw.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let Ok(event) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        collector.ingest(&event);
    }
    let mut stats = collector.stats;
    stats.total_tokens = stats.input_tokens.saturating_add(stats.output_tokens);
    stats.final_message_head = head(&collector.final_message, MAX_MESSAGE_HEAD);
    Ok((stats, collector.final_message))
}

/// Checks an ordered subsequence of the active lineage, excluding abandoned branches.
pub(crate) async fn check_required_events(
    events_path: &Path,
    required: &[ExpectedTrajectoryEvent],
) -> EvalResult<()> {
    let log = JsonlTreeEventLog::open(events_path)?;
    let mut events = match log.head().await? {
        Some(head) => log.lineage(&head).await?,
        None => Vec::new(),
    }
    .into_iter();
    for expected in required {
        if !events.any(|event| matches_expected_event(&event.payload, expected)) {
            return Err(EvalError::Execution(format!(
                "trial lineage missing required event in sequence: {expected:?}"
            )));
        }
    }
    Ok(())
}

fn matches_expected_event(payload: &EventPayload, expected: &ExpectedTrajectoryEvent) -> bool {
    match (payload, expected) {
        (
            EventPayload::CompactionCheckpoint { kept_messages, .. },
            ExpectedTrajectoryEvent::CompactionCheckpoint {
                retained_tool_call,
                retained_result_contains,
            },
        ) => {
            // A retained result must still be preceded by its originating assistant call.
            kept_messages
                .iter()
                .skip_while(|message| {
                    message.role != Role::Assistant
                        || !message
                            .tool_calls
                            .iter()
                            .any(|call| &call.call_id == retained_tool_call)
                })
                .skip(1)
                .any(|message| {
                    message.role == Role::Tool
                        && message.tool_call_id.as_ref() == Some(retained_tool_call)
                        && message.content.contains(retained_result_contains)
                })
        }
        (
            EventPayload::VerificationResult {
                verifier, passed, ..
            },
            ExpectedTrajectoryEvent::VerificationResult {
                verifier: expected_verifier,
                passed: expected_passed,
            },
        ) => verifier == expected_verifier && passed == expected_passed,
        (
            EventPayload::HookDecision {
                stage: HookStage::OnStop,
                plugin_id,
                decision,
                ..
            },
            ExpectedTrajectoryEvent::StopRetry {
                plugin_id: expected_plugin,
            },
        ) => plugin_id == expected_plugin && decision == "retry",
        _ => false,
    }
}

impl Collector {
    fn ingest(&mut self, event: &Value) {
        self.stats.events += 1;
        let Some(payload) = event.get("payload") else {
            return;
        };
        let Some(kind) = payload.get("type").and_then(Value::as_str) else {
            return;
        };
        match kind {
            "user_input" => {
                let agent = event.get("agent_id").and_then(Value::as_str);
                if self.main_agent.is_none() {
                    self.main_agent = agent.map(str::to_owned);
                }
            }
            "model_response" => {
                let agent = event.get("agent_id").and_then(Value::as_str);
                if self
                    .main_agent
                    .as_deref()
                    .is_some_and(|main| Some(main) != agent)
                {
                    self.stats.subagent_model_calls += 1;
                }
                self.on_model_response(payload, agent);
            }
            "tool_call" => self.on_tool_call(payload),
            "tool_result" => self.on_tool_result(payload),
            "verification_result" => {
                if payload.get("verifier").and_then(Value::as_str) == Some("m08_clean_critic") {
                    self.stats.critic_reviews += 1;
                }
            }
            "hook_decision" => {
                let decision = payload
                    .get("decision")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                if decision == "budget_exceeded" {
                    self.stats.budget_exceeded = true;
                } else if decision == "retry" {
                    self.stats.stop_retries += 1;
                }
            }
            _ => {}
        }
    }

    fn on_model_response(&mut self, payload: &Value, agent: Option<&str>) {
        self.stats.model_calls += 1;
        // Only the main agent's prose is a candidate final answer; a sub-agent's closing
        // message is routine and does not count as a verbose turn.
        let is_main = self
            .main_agent
            .as_deref()
            .is_none_or(|main| Some(main) == agent);
        if let Some(usage) = payload.get("usage") {
            self.stats.input_tokens = self
                .stats
                .input_tokens
                .saturating_add(u64_of(usage, "input_tokens"));
            self.stats.output_tokens = self
                .stats
                .output_tokens
                .saturating_add(u64_of(usage, "output_tokens"));
            self.stats.cached_tokens = self
                .stats
                .cached_tokens
                .saturating_add(u64_of(usage, "cached_tokens"));
            self.stats.reasoning_tokens = self
                .stats
                .reasoning_tokens
                .saturating_add(u64_of(usage, "reasoning_tokens"));
        }
        let has_tool_calls = payload
            .get("tool_calls")
            .and_then(Value::as_array)
            .is_some_and(|calls| !calls.is_empty());
        if !has_tool_calls && is_main {
            self.stats.text_only_turns += 1;
        }
        if let Some(content) = payload.get("content").and_then(Value::as_str)
            && !content.trim().is_empty()
            && is_main
        {
            self.final_message = content.to_owned();
        }
    }

    fn on_tool_call(&mut self, payload: &Value) {
        let tool = payload
            .get("tool_name")
            .and_then(Value::as_str)
            .unwrap_or("");
        if tool.is_empty() {
            return;
        }
        self.stats.tool_calls += 1;
        *self
            .stats
            .tool_histogram
            .entry(tool.to_owned())
            .or_insert(0) += 1;
        if self.stats.tool_sequence.len() < MAX_TOOL_SEQUENCE {
            self.stats.tool_sequence.push(tool.to_owned());
        }
        if RETRIEVAL_TOOLS.contains(&tool) {
            self.stats.retrieval_calls += 1;
        }
        let arguments = arguments_key(payload.get("arguments"));
        if !self.seen_calls.insert((tool.to_owned(), arguments.clone())) {
            self.stats.repeated_tool_calls += 1;
        }
    }

    fn on_tool_result(&mut self, payload: &Value) {
        let is_error = payload
            .get("output")
            .and_then(|out| out.get("is_error"))
            .and_then(Value::as_bool)
            .unwrap_or(false);
        if is_error {
            self.stats.failed_tool_calls += 1;
        }
        if payload.get("tool_name").and_then(Value::as_str) == Some("skill_load") && !is_error {
            self.stats.skill_loads += 1;
        }
    }
}

fn u64_of(usage: &Value, key: &str) -> u64 {
    usage.get(key).and_then(Value::as_u64).unwrap_or(0)
}

/// Canonical key for a tool call so that repeated identical calls are detected regardless
/// of key order or whitespace. Object keys are sorted explicitly because the `serde_json`
/// map type may preserve insertion order.
fn arguments_key(arguments: Option<&Value>) -> String {
    let mut out = String::new();
    if let Some(value) = arguments {
        canonical(value, &mut out);
    }
    out
}

fn canonical(value: &Value, out: &mut String) {
    match value {
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            out.push('{');
            for key in keys {
                out.push_str(&serde_json::to_string(key).unwrap_or_default());
                out.push(':');
                canonical(&map[key], out);
                out.push(',');
            }
            out.push('}');
        }
        Value::Array(items) => {
            out.push('[');
            for item in items {
                canonical(item, out);
                out.push(',');
            }
            out.push(']');
        }
        other => out.push_str(&other.to_string()),
    }
}

fn head(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_owned();
    }
    text.chars().take(max_chars).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_events(lines: &[&str]) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "qioqio-traj-{}-{}",
            std::process::id(),
            lines.len()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("events.jsonl");
        std::fs::write(&path, lines.join("\n")).unwrap();
        path
    }

    #[test]
    fn counts_steps_tokens_and_wasted_calls() {
        let main = |payload: &str| format!(r#"{{"agent_id":"reviewer","payload":{payload}}}"#);
        let lines = [
            main(r#"{"type":"user_input","content":"audit"}"#),
            main(r#"{"type":"model_response","content":"","tool_calls":[{"name":"read"}],"usage":{"input_tokens":100,"output_tokens":10,"cached_tokens":60,"reasoning_tokens":4}}"#),
            // a sub-agent turn: counted, but its prose never becomes the final answer
            r#"{"agent_id":"sub-1","payload":{"type":"model_response","content":"subagent says hi","tool_calls":[],"usage":{"input_tokens":5,"output_tokens":5}}}"#.to_owned(),
            main(r#"{"type":"tool_call","tool_name":"read","arguments":{"path":"a.sol","start":1}}"#),
            main(r#"{"type":"tool_result","tool_name":"skill_load","output":{"is_error":false}}"#),
            main(r#"{"type":"model_response","content":"","tool_calls":[{"name":"read"}],"usage":{"input_tokens":50,"output_tokens":5}}"#),
            // same call, different key order -> a repeat
            main(r#"{"type":"tool_call","tool_name":"read","arguments":{"start":1,"path":"a.sol"}}"#),
            main(r#"{"type":"tool_result","tool_name":"read","output":{"is_error":true,"content":"nope"}}"#),
            main(r#"{"type":"model_response","content":"final answer","tool_calls":[],"usage":{"input_tokens":20,"output_tokens":30}}"#),
            main(r#"{"type":"verification_result","verifier":"m08_clean_critic","passed":false}"#),
            main(r#"{"type":"hook_decision","stage":"on_stop","plugin_id":"m08_clean_critic","decision":"retry","reason":"x"}"#),
            main(r#"{"type":"hook_decision","stage":"wrap_tool_call","plugin_id":"m10_safety_guard","decision":"budget_exceeded","reason":"y"}"#),
            "not json at all".to_owned(),
            String::new(),
        ];
        let lines: Vec<&str> = lines.iter().map(String::as_str).collect();
        let path = write_events(&lines);
        let (stats, final_message) = parse(&path).unwrap();
        let _ = std::fs::remove_dir_all(path.parent().unwrap());

        assert_eq!(stats.events, 12, "unparseable and empty lines are skipped");
        assert_eq!(stats.model_calls, 4);
        assert_eq!(stats.subagent_model_calls, 1);
        assert_eq!(stats.tool_calls, 2);
        assert_eq!(stats.failed_tool_calls, 1);
        assert_eq!(stats.repeated_tool_calls, 1);
        assert_eq!(stats.retrieval_calls, 2);
        assert_eq!(stats.skill_loads, 1, "a successful skill_load is counted");
        assert_eq!(stats.text_only_turns, 1);
        assert_eq!(stats.input_tokens, 175);
        assert_eq!(stats.cached_tokens, 60);
        assert_eq!(stats.total_tokens, 225);
        assert_eq!(stats.critic_reviews, 1);
        assert_eq!(stats.stop_retries, 1);
        assert!(stats.budget_exceeded);
        assert_eq!(stats.tool_histogram.get("read"), Some(&2));
        assert_eq!(stats.tool_sequence, vec!["read", "read"]);
        assert_eq!(final_message, "final answer");
        assert_eq!(stats.final_message_head, "final answer");
    }

    #[test]
    fn reports_written_by_older_verifiers_still_parse() {
        let legacy = r#"{"events":3,"model_calls":2,"tool_calls":1,"failed_tool_calls":0,
            "repeated_tool_calls":0,"retrieval_calls":1,"text_only_turns":0,"critic_reviews":0,
            "stop_retries":0,"budget_exceeded":false,"input_tokens":10,"output_tokens":2,
            "cached_tokens":0,"reasoning_tokens":0,"total_tokens":12,"tool_histogram":{"read":1},
            "tool_sequence":["read"],"final_message_head":"ok"}"#;
        let stats: TrajectoryStats = serde_json::from_str(legacy).expect("legacy JSON parses");
        assert_eq!(stats.skill_loads, 0, "fields added later default to zero");
        assert_eq!(stats.subagent_model_calls, 0);
        assert_eq!(stats.model_calls, 2);
    }

    #[test]
    fn missing_file_is_an_error_and_long_messages_are_clamped() {
        let err = parse(Path::new("/nonexistent/events.jsonl")).unwrap_err();
        assert!(err.to_string().contains("cannot read trajectory"));
        assert_eq!(head("abcdef", 3), "abc");
    }
}
