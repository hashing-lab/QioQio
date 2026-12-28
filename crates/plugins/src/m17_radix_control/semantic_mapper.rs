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
use super::observer::clip_chars;
use super::state::{
    IdentityScope, ObjectiveMode, RadixSharedState, WorkPhase, is_code_surface_ref,
    is_ephemeral_identity, validate_code_surface_in_workdir,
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

#[derive(Debug, Default, Deserialize)]
struct MapperDelta {
    #[serde(default)]
    surfaces: Vec<SurfaceDeltaItem>,
    #[serde(default)]
    identities: Vec<IdentityDeltaItem>,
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

    let prompt = build_mapper_prompt(shared, config.mapper_max_input_chars);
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
        let req = LlmRequest {
            model,
            static_system_prefix: sys_prompt.to_owned(),
            messages: vec![ChatMessage::user(prompt)],
            tools: Vec::new(),
            visible_tool_mask: None,
            reasoning_effort: Some(ReasoningEffort::Zero),
            cache_hint: None,
            temperature: Some(0.0),
            max_tokens: Some(1024),
            timeout_ms: Some(15_000),
        };

        let Ok(Ok(resp)) =
            tokio::time::timeout(Duration::from_secs(20), llm_cloned.complete(req)).await
        else {
            return;
        };
        if shared_cloned.is_cancelled() {
            return;
        }
        let Some(delta) = parse_mapper_delta(&resp.content) else {
            return;
        };
        apply_mapper_delta(&shared_cloned, objective_mode, work_dir.as_deref(), delta);
    });
    shared.track_bg_task(handle);
}

const MAPPER_SYSTEM_PROMPT: &str = "\
You are a strictly structured state-mapping sidecar. Extract ONLY factual newly discovered \
surfaces (concise file paths, URLs, or host:port tokens ONLY — never parenthetical prose \
descriptions), identity scopes/credentials, pivot hosts, and surfaces that merit reopening from \
the provided evidence slices. Output valid JSON ONLY matching:\n\
{\"surfaces\":[],\"identities\":[{\"id\":\"\",\"label\":\"\",\"kind\":\"\"}],\
\"pivot_hosts\":[],\"reopen_surfaces\":[],\"raw_evidence_refs\":[]}\n\
Never output prose explanations or negative impossibility claims.";

const MAPPER_SYSTEM_PROMPT_WITH_SIEVE: &str = "\
You are a strictly structured state-mapping sidecar (`SemanticSieve`). Extract ONLY factual newly \
discovered surfaces (concise file paths, URLs, or host:port tokens ONLY — never parenthetical \
prose descriptions), identity scopes/credentials, pivot hosts, surfaces to reopen, 0 to 4 concise \
technical component/mechanism cues (`semantic_cues`, e.g. \"library-name\" or \"protocol-mechanism\") \
for local fact lookup, and the current `work_phase` (one of \"exploring\", \"inspecting_code\", \
\"authoring_test\", \"debugging_execution\", \"verified\"). Output valid JSON ONLY matching:\n\
{\"surfaces\":[],\"identities\":[{\"id\":\"\",\"label\":\"\",\"kind\":\"\"}],\
\"pivot_hosts\":[],\"reopen_surfaces\":[],\"raw_evidence_refs\":[],\
\"semantic_cues\":[],\"work_phase\":\"exploring\"}\n\
Never output prose explanations or negative impossibility claims.";

fn build_mapper_prompt(shared: &RadixSharedState, max_chars: usize) -> String {
    let mut out = String::new();
    let slices = shared.recent_slices();
    shared.read_state(|s| {
        let id_list: Vec<&str> = s.identities.iter().map(|i| i.id.as_str()).collect();
        let _ = writeln!(out, "Known identities: {}", id_list.join(", "));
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

fn apply_mapper_delta(
    shared: &RadixSharedState,
    objective_mode: ObjectiveMode,
    work_dir: Option<&Path>,
    delta: MapperDelta,
) {
    let now_ms = shared.now_ms();
    let changed = shared.write_state(|state| {
        let step = state.telemetry.total_steps;
        let mut any = false;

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
            any |= state.upsert_frontier(&surface, &condition, priority, now_ms);
        }

        for host in delta.pivot_hosts {
            any |= state.upsert_frontier(&host, "pivot:host", 85, now_ms);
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
        any
    });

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
