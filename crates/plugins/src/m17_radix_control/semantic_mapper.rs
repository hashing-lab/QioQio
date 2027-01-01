//! Layer-2 async short-window non-reasoning semantic mapper for `m17_radix_control`.
//!
//! Runs out-of-band via `tokio::spawn` strictly on longer runs (`elapsed >= 60s` or
//! `total_steps >= 10` with `unmapped_steps >= 6`), parses strict JSON deltas into
//! typed `RadixState` structures, and silently degrades on error/timeout.

use std::fmt::Write as _;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use qioqio_core::{ChatMessage, LlmProvider, LlmRequest, ReasoningEffort};
use serde::Deserialize;

use super::RadixControlConfig;
use super::endpoint_map::{
    expand_remote_primary_alias, extract_uri_parts, normalize_local_tunnel_key,
    normalize_remote_tunnel_target, resolve_primary_alias_hosts,
};
use super::gating::is_reasoning_effort_param_rejection;
use super::observer::clip_chars;
use super::state::{
    IdentityScope, ObjectiveMode, OutcomeClass, RadixSharedState, RadixState, ScopedObservation,
    WorkPhase, is_code_surface_ref, is_ephemeral_identity, validate_code_surface_in_workdir,
};

struct InFlightResetGuard {
    flag: Arc<RadixSharedState>,
}

impl Drop for InFlightResetGuard {
    fn drop(&mut self) {
        self.flag.mapper_in_flight.store(false, Ordering::Release);
    }
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum SurfaceDeltaItem {
    Plain(String),
    Structured {
        surface: String,
        #[serde(default = "default_condition")]
        condition: String,
        #[serde(default = "default_priority")]
        priority: u8,
    },
}

fn default_condition() -> String {
    "semantic".to_owned()
}

fn default_priority() -> u8 {
    80
}

#[derive(Debug, Deserialize)]
struct IdentityDeltaItem {
    id: String,
    #[serde(default)]
    label: String,
    #[serde(default = "default_identity_kind")]
    kind: String,
}

fn default_identity_kind() -> String {
    "discovered".to_owned()
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum OutcomeDeltaValue {
    Text(String),
    StatusCode(u16),
}

#[derive(Debug, Deserialize)]
struct ObservationDeltaItem {
    surface: String,
    #[serde(default)]
    identity: Option<String>,
    #[serde(default)]
    condition: Option<String>,
    #[serde(default)]
    outcome: Option<OutcomeDeltaValue>,
}

#[derive(Debug, Deserialize)]
struct EndpointAliasDeltaItem {
    local: String,
    #[serde(default)]
    remote: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
struct MapperDelta {
    #[serde(default)]
    surfaces: Vec<SurfaceDeltaItem>,
    #[serde(default)]
    identities: Vec<IdentityDeltaItem>,
    #[serde(default)]
    observations: Vec<ObservationDeltaItem>,
    #[serde(default)]
    endpoint_aliases: Vec<EndpointAliasDeltaItem>,
    #[serde(default)]
    pivot_hosts: Vec<String>,
    #[serde(default)]
    reopen_surfaces: Vec<String>,
    #[serde(default)]
    raw_evidence_refs: Vec<String>,
    #[serde(default)]
    semantic_cues: Vec<String>,
    #[serde(default)]
    work_phase: Option<WorkPhase>,
}

pub fn should_trigger_mapper(config: &RadixControlConfig, shared: &RadixSharedState) -> bool {
    if !config.mapper_enabled {
        return false;
    }
    if shared.mapper_in_flight.load(Ordering::Acquire) {
        return false;
    }
    let unmapped = shared.unmapped_steps.load(Ordering::Acquire);
    if unmapped < config.mapper_interval_steps.max(1) {
        return false;
    }
    let now_ms = shared.now_ms();
    shared.read_state(|s| {
        let elapsed_secs = now_ms.saturating_sub(s.telemetry.started_at_ms) / 1000;
        elapsed_secs >= config.mapper_min_elapsed_secs
            || s.telemetry.total_steps >= config.mapper_min_steps
    })
}

pub fn maybe_spawn_mapper(
    config: &RadixControlConfig,
    shared: &Arc<RadixSharedState>,
    mapper_llm: Option<&Arc<dyn LlmProvider>>,
    mapper_model: Option<&str>,
) {
    let Some(llm) = mapper_llm else {
        return;
    };
    let Some(model) = mapper_model
        .map(str::trim)
        .filter(|m| !m.is_empty())
        .map(str::to_owned)
    else {
        return;
    };
    if !should_trigger_mapper(config, shared) {
        return;
    }
    if shared
        .mapper_in_flight
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return;
    }
    shared.unmapped_steps.store(0, Ordering::Release);

    let recent_slices = shared.recent_slices();
    let evidence_slices_lower: Vec<String> = recent_slices
        .iter()
        .map(|s| strip_slice_header(s).to_ascii_lowercase())
        .collect();
    let prompt = build_mapper_prompt(shared, &recent_slices, config.mapper_max_input_chars);
    let objective_mode = config.objective_mode;
    let sieve_cues_enabled = config.semantic_sieve_cues_enabled;
    let work_dir = shared.plugin_context().map(|c| c.work_dir);
    let shared_cloned = Arc::clone(shared);
    let llm_cloned = Arc::clone(llm);

    let handle = tokio::spawn(async move {
        let _guard = InFlightResetGuard {
            flag: Arc::clone(&shared_cloned),
        };
        let sys_prompt = if sieve_cues_enabled {
            MAPPER_SYSTEM_PROMPT_WITH_SIEVE
        } else {
            MAPPER_SYSTEM_PROMPT
        };
        let started = std::time::Instant::now();
        let budget = Duration::from_secs(60);
        let req = LlmRequest {
            model,
            static_system_prefix: sys_prompt.to_owned(),
            messages: vec![ChatMessage::user(prompt)],
            tools: Vec::new(),
            visible_tool_mask: None,
            // Start with `Zero` for fast non-reasoning extraction; if a mandatory-thinking
            // backend rejects `Zero` / `reasoning_effort`, step down cleanly to `Low` -> `None`.
            reasoning_effort: Some(ReasoningEffort::Zero),
            cache_hint: None,
            temperature: Some(0.0),
            max_tokens: Some(2048),
            timeout_ms: Some(55_000),
        };

        let mut final_res = tokio::time::timeout(budget, llm_cloned.complete(req.clone())).await;
        for next_effort in [Some(ReasoningEffort::Low), None] {
            let should_retry = matches!(
                &final_res,
                Ok(Err(err)) if is_reasoning_effort_param_rejection(&err.to_string())
            );
            if !should_retry {
                break;
            }
            let rem = budget.saturating_sub(started.elapsed());
            if rem.as_millis() < 1_000 {
                break;
            }
            let mut fb = req.clone();
            fb.reasoning_effort = next_effort;
            fb.timeout_ms = Some(rem.as_millis() as u64);
            final_res = tokio::time::timeout(rem, llm_cloned.complete(fb)).await;
        }
        if shared_cloned.is_cancelled() {
            return;
        }
        let resp = match final_res {
            Ok(Ok(r)) => r,
            Ok(Err(err)) => {
                shared_cloned.emit_state_trace(
                    "mapper_result",
                    "",
                    serde_json::json!({ "status": "error", "error": err.to_string() }),
                );
                return;
            }
            Err(_) => {
                shared_cloned.emit_state_trace(
                    "mapper_result",
                    "",
                    serde_json::json!({ "status": "timeout", "timeout_secs": 60 }),
                );
                return;
            }
        };
        let delta_opt = parse_mapper_delta(&resp.content).or_else(|| {
            resp.reasoning_content
                .as_deref()
                .and_then(parse_mapper_delta)
        });
        let Some(delta) = delta_opt else {
            shared_cloned.emit_state_trace(
                "mapper_result",
                "",
                serde_json::json!({
                    "status": "parse_empty",
                    "content_len": resp.content.len(),
                    "reasoning_len": resp.reasoning_content.as_ref().map_or(0, String::len),
                }),
            );
            return;
        };
        shared_cloned.emit_state_trace(
            "mapper_result",
            "",
            serde_json::json!({
                "status": "ok",
                "surfaces": delta.surfaces.len(),
                "identities": delta.identities.len(),
                "observations": delta.observations.len(),
            }),
        );
        apply_mapper_delta(
            &shared_cloned,
            objective_mode,
            work_dir.as_deref(),
            &evidence_slices_lower,
            delta,
        );
    });
    shared.track_bg_task(handle);
}

const MAPPER_SYSTEM_PROMPT: &str = "\
You are a strictly structured state-mapping sidecar. Extract ONLY factual evidence directly \
present in the provided slices: newly discovered surfaces (concise file paths, URLs, or \
host:port tokens ONLY — never parenthetical prose descriptions), identity scopes/credentials, \
completed observations (`observations`: full scheme URIs like `tcp://host:port` or \
`http://host:port/path` concretely probed/accessed in these slices with `outcome` in \
\"success\"|\"access_denied\"|\"blocked_by_filter\"|\"not_found\"|\"validation_error\"|\
\"transient_error\"), local port-forward/proxy aliases (`endpoint_aliases`: `local` as \
\"127.0.0.1:<port>\", `remote` as \"<host>:<port>\" or null for dynamic proxies), pivot hosts, \
and surfaces that merit reopening. Output valid JSON ONLY:\n\
{\"surfaces\":[],\"identities\":[{\"id\":\"\",\"label\":\"\",\"kind\":\"\"}],\
\"observations\":[{\"surface\":\"\",\"identity\":\"anonymous\",\"condition\":\"semantic\",\
\"outcome\":\"success\"}],\"endpoint_aliases\":[{\"local\":\"\",\"remote\":null}],\
\"pivot_hosts\":[],\"reopen_surfaces\":[],\"raw_evidence_refs\":[]}\n\
Never output prose explanations, ungrounded surfaces, or negative impossibility claims.";

const MAPPER_SYSTEM_PROMPT_WITH_SIEVE: &str = "\
You are a strictly structured state-mapping sidecar (`SemanticSieve`). Extract ONLY factual \
evidence directly present in the provided slices: newly discovered surfaces (concise file paths, \
URLs, or host:port tokens ONLY — never parenthetical prose descriptions), identity scopes/\
credentials, completed observations (`observations`: full scheme URIs like `tcp://host:port` or \
`http://host:port/path` concretely probed/accessed in these slices with `outcome` in \
\"success\"|\"access_denied\"|\"blocked_by_filter\"|\"not_found\"|\"validation_error\"|\
\"transient_error\"), local port-forward/proxy aliases (`endpoint_aliases`: `local` as \
\"127.0.0.1:<port>\", `remote` as \"<host>:<port>\" or null), pivot hosts, surfaces to reopen, \
0 to 4 concise technical component/mechanism cues (`semantic_cues`, e.g. \"library-name\" or \
\"protocol-mechanism\") for local fact lookup, and the current `work_phase` (one of \
\"exploring\", \"inspecting_code\", \"authoring_test\", \"debugging_execution\", \"verified\"). \
Output valid JSON ONLY:\n\
{\"surfaces\":[],\"identities\":[{\"id\":\"\",\"label\":\"\",\"kind\":\"\"}],\
\"observations\":[{\"surface\":\"\",\"identity\":\"anonymous\",\"condition\":\"semantic\",\
\"outcome\":\"success\"}],\"endpoint_aliases\":[{\"local\":\"\",\"remote\":null}],\
\"pivot_hosts\":[],\"reopen_surfaces\":[],\"raw_evidence_refs\":[],\
\"semantic_cues\":[],\"work_phase\":\"exploring\"}\n\
Never output prose explanations, ungrounded surfaces, or negative impossibility claims.";

fn build_mapper_prompt(
    shared: &RadixSharedState,
    slices: &[String],
    max_chars: usize,
) -> String {
    let mut out = String::new();
    shared.read_state(|s| {
        let id_list: Vec<&str> = s.identities.iter().map(|i| i.id.as_str()).collect();
        let _ = writeln!(out, "Known identities: {}", id_list.join(", "));
        if !s.primary_hosts.is_empty() {
            let aliases: Vec<String> = s
                .primary_hosts
                .iter()
                .enumerate()
                .map(|(i, h)| {
                    if i == 0 {
                        format!("primary={h}")
                    } else {
                        format!("primary-{i}={h}")
                    }
                })
                .collect();
            let _ = writeln!(out, "Primary host aliases: {}", aliases.join(", "));
        }
        if !s.local_tunnels.is_empty() {
            let tunnels: Vec<String> = s
                .local_tunnels
                .iter()
                .take(12)
                .map(|(l, r)| match r {
                    Some(rem) => format!("{l}->{rem}"),
                    None => format!("{l}->proxy"),
                })
                .collect();
            let _ = writeln!(out, "Known endpoint aliases: {}", tunnels.join(", "));
        }
        let _ = writeln!(out, "Current open frontier (top 12):");
        for entry in s.prioritized_open_frontier(12) {
            let _ = writeln!(
                out,
                "- {} [{}] prio={} status={:?}",
                entry.surface, entry.condition, entry.priority, entry.status
            );
        }
    });
    out.push_str("\nRecent raw evidence slices:\n");
    for slice in slices {
        let _ = writeln!(out, "{slice}");
    }
    clip_chars(&out, max_chars.max(512))
}

pub fn strip_json_fences(raw: &str) -> &str {
    let trimmed = raw.trim();
    if let Some(rest) = trimmed.strip_prefix("```json") {
        rest.trim().strip_suffix("```").unwrap_or(rest).trim()
    } else if let Some(rest) = trimmed.strip_prefix("```") {
        rest.trim().strip_suffix("```").unwrap_or(rest).trim()
    } else {
        trimmed
    }
}

fn parse_mapper_delta(raw: &str) -> Option<MapperDelta> {
    let cleaned = strip_json_fences(raw);
    if cleaned.is_empty() || !cleaned.starts_with('{') {
        return None;
    }
    serde_json::from_str::<MapperDelta>(cleaned).ok()
}

fn sanitize_mapper_surface(raw: &str) -> String {
    let trimmed = raw.trim();
    if let Some((head, _)) = trimmed.split_once(" (") {
        let h = head.trim();
        if !h.is_empty() {
            return h.to_owned();
        }
    }
    trimmed.to_owned()
}

fn should_validate_mapper_code_surface(surface: &str, objective_mode: ObjectiveMode) -> bool {
    let trimmed = surface.trim();
    if trimmed.is_empty() {
        return false;
    }
    if is_code_surface_ref(trimmed) {
        return true;
    }
    objective_mode == ObjectiveMode::Coverage && !trimmed.contains("://")
}

fn strip_slice_header(slice: &str) -> &str {
    if slice.starts_with("[step ")
        && let Some(idx) = slice.find("] ")
    {
        return &slice[idx + 2..];
    }
    slice
}

fn parse_mapper_outcome(raw: Option<&OutcomeDeltaValue>) -> Option<OutcomeClass> {
    match raw? {
        OutcomeDeltaValue::StatusCode(code) => {
            let class = OutcomeClass::from_status_code(*code);
            (class != OutcomeClass::Unknown).then_some(class)
        }
        OutcomeDeltaValue::Text(s) => {
            let lower = s.trim().to_ascii_lowercase();
            match lower.as_str() {
                "success" | "ok" | "explored" => Some(OutcomeClass::Success),
                "access_denied" | "denied" | "forbidden" | "unauthorized" => {
                    Some(OutcomeClass::AccessDenied)
                }
                "blocked_by_filter" | "blocked" | "waf" => Some(OutcomeClass::BlockedByFilter),
                "not_found" | "missing" => Some(OutcomeClass::NotFound),
                "validation_error" | "invalid" => Some(OutcomeClass::ValidationError),
                "transient_error" | "timeout" | "unreachable" => Some(OutcomeClass::TransientError),
                _ => None,
            }
        }
    }
}

fn contains_token_digits(haystack: &str, digits: &str) -> bool {
    if digits.is_empty() {
        return false;
    }
    haystack.match_indices(digits).any(|(idx, _)| {
        let left_ok = idx == 0 || !haystack.as_bytes()[idx - 1].is_ascii_digit();
        let end = idx + digits.len();
        let right_ok = end == haystack.len() || !haystack.as_bytes()[end].is_ascii_digit();
        left_ok && right_ok
    })
}

fn is_endpoint_alias_grounded(
    local: &str,
    remote: Option<&str>,
    state: &RadixState,
    evidence_slices: &[String],
) -> bool {
    let Some(local_key) = normalize_local_tunnel_key(local) else {
        return false;
    };
    let Some((_, lport)) = local_key.rsplit_once(':') else {
        return false;
    };
    if let Some(raw_remote) = remote {
        let Some(remote_key) = normalize_remote_tunnel_target(raw_remote) else {
            return false;
        };
        let Some((rhost, rport)) = remote_key.rsplit_once(':') else {
            return false;
        };
        let candidate_rhosts = resolve_primary_alias_hosts(rhost, &state.primary_hosts);
        return evidence_slices.iter().any(|slice| {
            contains_token_digits(slice, lport)
                && contains_token_digits(slice, rport)
                && candidate_rhosts.iter().any(|rh| slice.contains(rh.as_str()))
        });
    }
    let port_bind = format!(":{lport}");
    evidence_slices.iter().any(|slice| {
        contains_token_digits(slice, lport)
            && (slice.contains("127.0.0.1")
                || slice.contains("localhost")
                || slice.contains(&port_bind)
                || slice.contains("proxy")
                || slice.contains("listen"))
    })
}

fn http_path_matches_slice(http_path: Option<&str>, slice: &str) -> bool {
    let Some(path) = http_path else {
        return true;
    };
    if path == "/" {
        return true;
    }
    slice.contains(path)
}

fn is_observation_grounded(
    raw_surface: &str,
    state: &RadixState,
    evidence_slices: &[String],
) -> bool {
    let trimmed = raw_surface.trim();
    if trimmed.is_empty() || evidence_slices.is_empty() {
        return false;
    }
    let raw_lower = trimmed.to_ascii_lowercase();
    if evidence_slices.iter().any(|slice| slice.contains(&raw_lower)) {
        return true;
    }
    if let Some((scheme, host, explicit_port, http_path)) = extract_uri_parts(&raw_lower) {
        let candidate_hosts = resolve_primary_alias_hosts(&host, &state.primary_hosts);
        let effective_port = explicit_port.clone().or_else(|| match scheme.as_str() {
            "http" => Some("80".to_owned()),
            "https" => Some("443".to_owned()),
            _ => None,
        });
        let direct_match = evidence_slices.iter().any(|slice| {
            let host_ok = candidate_hosts.iter().any(|h| {
                slice.contains(h.as_str())
                    || ((h == "127.0.0.1" || h == "localhost")
                        && (slice.contains("127.0.0.1") || slice.contains("localhost")))
            });
            let port_ok = explicit_port
                .as_deref()
                .is_none_or(|p| contains_token_digits(slice, p));
            host_ok && port_ok && http_path_matches_slice(http_path.as_deref(), slice)
        });
        if direct_match {
            return true;
        }
        if let Some(ref port) = effective_port {
            let target_hps: Vec<String> = candidate_hosts
                .iter()
                .map(|h| format!("{h}:{port}"))
                .collect();
            let via_tunnel = state.local_tunnels.iter().any(|(local_hp, remote_opt)| {
                let remote_matches = remote_opt
                    .as_deref()
                    .is_some_and(|r| target_hps.iter().any(|t| t == r));
                if !remote_matches {
                    return false;
                }
                local_hp.rsplit_once(':').is_some_and(|(_, lp)| {
                    evidence_slices.iter().any(|slice| {
                        contains_token_digits(slice, lp)
                            && http_path_matches_slice(http_path.as_deref(), slice)
                    })
                })
            });
            if via_tunnel {
                return true;
            }
        }
        return false;
    }
    if is_code_surface_ref(trimmed) {
        let base = trimmed
            .strip_prefix("code://")
            .unwrap_or(trimmed)
            .split(['#', ':'])
            .next()
            .unwrap_or("")
            .rsplit('/')
            .next()
            .unwrap_or("")
            .to_ascii_lowercase();
        return base.len() >= 3 && evidence_slices.iter().any(|slice| slice.contains(&base));
    }
    false
}

fn apply_mapper_delta(
    shared: &RadixSharedState,
    objective_mode: ObjectiveMode,
    work_dir: Option<&Path>,
    evidence_slices: &[String],
    delta: MapperDelta,
) {
    let now_ms = shared.now_ms();
    let (changed, progressed) = shared.write_state(|state| {
        let step = state.telemetry.total_steps;
        let prev_epoch = state.telemetry.progress_epoch;
        let mut any = false;

        // 1. Register grounded endpoint aliases first so subsequent surface/observation
        //    updates immediately suppress loopback pollution and sync remote targets.
        for alias in delta.endpoint_aliases {
            if is_endpoint_alias_grounded(&alias.local, alias.remote.as_deref(), state, evidence_slices)
            {
                let expanded_remote = alias
                    .remote
                    .as_deref()
                    .map(|r| expand_remote_primary_alias(r, &state.primary_hosts));
                any |= state.register_local_tunnel(&alias.local, expanded_remote.as_deref());
            }
        }

        for ident in delta.identities {
            if ident.id.trim().is_empty() {
                continue;
            }
            let label = if ident.label.trim().is_empty() {
                ident.id.clone()
            } else {
                ident.label
            };
            let ephemeral = is_ephemeral_identity(&ident.id, &ident.kind);
            any |= state.register_identity(
                IdentityScope {
                    id: ident.id,
                    label,
                    kind: ident.kind,
                    discovered_at_step: step,
                    ephemeral,
                    stale: false,
                },
                now_ms,
            );
        }

        for surf in delta.surfaces {
            let (raw_surface, condition, priority) = match surf {
                SurfaceDeltaItem::Plain(s) => (s, "semantic".to_owned(), 80),
                SurfaceDeltaItem::Structured {
                    surface,
                    condition,
                    priority,
                } => (surface, condition, priority),
            };
            let surface = sanitize_mapper_surface(&raw_surface);
            if surface.is_empty() {
                continue;
            }
            if should_validate_mapper_code_surface(&surface, objective_mode) {
                if let Some(wd) = work_dir
                    && wd.is_dir()
                    && !validate_code_surface_in_workdir(&surface, wd)
                {
                    continue;
                }
                if state.has_closed_equivalent_code_surface(&surface) {
                    continue;
                }
            }
            if condition == "semantic" {
                let norm = state.normalize_surface(&surface);
                if state
                    .frontier
                    .iter()
                    .any(|e| e.vantage.is_empty() && e.surface == norm)
                {
                    continue;
                }
            }
            any |= state.upsert_frontier(&surface, &condition, priority, now_ms);
        }

        for host in delta.pivot_hosts {
            any |= state.upsert_frontier(&host, "pivot:host", 85, now_ms);
        }

        // Apply evidence-grounded observations so non-HTTP tools and custom scripts close
        // frontier entries and advance progress_epoch without brittle CLI whitelists.
        for obs in delta.observations {
            let surface = sanitize_mapper_surface(&obs.surface);
            let Some(outcome_class) = parse_mapper_outcome(obs.outcome.as_ref()) else {
                continue;
            };
            if !is_observation_grounded(&surface, state, evidence_slices) {
                continue;
            }
            let identity = obs
                .identity
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("anonymous")
                .to_owned();
            let condition = obs
                .condition
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("semantic")
                .to_owned();
            let obs_progressed = state.record_observation(
                ScopedObservation {
                    surface,
                    identity,
                    condition,
                    outcome_code: None,
                    outcome_class,
                    raw_evidence_ref: format!("mapper:step:{step}"),
                    observed_at_step: step,
                    timestamp_ms: now_ms,
                },
                now_ms,
            );
            any |= obs_progressed || outcome_class != OutcomeClass::TransientError;
        }

        for reopen in delta.reopen_surfaces {
            if should_validate_mapper_code_surface(&reopen, objective_mode)
                && let Some(wd) = work_dir
                && wd.is_dir()
                && !validate_code_surface_in_workdir(&reopen, wd)
            {
                continue;
            }
            any |= state.reopen_surface(&reopen, 92, now_ms);
        }

        for ev_ref in delta.raw_evidence_refs {
            let trimmed = ev_ref.trim();
            if !trimmed.is_empty() {
                any |= state.record_verified_asset(trimmed, now_ms);
            }
        }
        if let Some(phase) = delta.work_phase
            && state.telemetry.work_phase != Some(phase)
        {
            state.telemetry.work_phase = Some(phase);
            if matches!(
                phase,
                WorkPhase::AuthoringTest | WorkPhase::DebuggingExecution | WorkPhase::Verified
            ) {
                shared.mark_active_validation();
            }
            any = true;
        }
        (any, state.telemetry.progress_epoch > prev_epoch)
    });

    if progressed {
        shared.reset_nudge_backoff();
    }

    if !delta.semantic_cues.is_empty() {
        let bounded: Vec<String> = delta
            .semantic_cues
            .into_iter()
            .map(|c| c.trim().to_owned())
            .filter(|c| c.len() >= 3 && c.len() <= 64)
            .take(4)
            .collect();
        shared.record_recall_cues(&bounded);
    }

    if changed {
        shared.persist();
    }
}
