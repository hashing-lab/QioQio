//! Capability catalog builders and wire-slug helpers for Mobile & Browser Remote Hub.

use std::collections::HashSet;
use std::path::PathBuf;

use qioqio_daemon::{
    DaemonError, DaemonResult, RemoteAgentOption, RemoteHostCatalog, RemoteModelOption,
    RemoteScenarioOption,
};

use crate::domain::{
    CANONICAL_DESKTOP_SCENARIOS, DEFAULT_DESKTOP_SCENARIO_ID, NO_PROJECT_ID, ReasoningEffort,
    ThemePreference, Thread, UiDensity, WorkMode, WorkspaceStrategy, scenario_description,
    scenario_display_label,
};
use crate::i18n::Locale;
use crate::infra::config::DesktopConfig;
use crate::infra::env_check::is_forbidden_abuse_provider_id;
use crate::infra::git::resolve_existing_dir;
use crate::infra::service::AgentBackend;

use super::DesktopStore;

/// Returns the canonical wire slug for an [`AgentBackend`].
#[must_use]
pub(crate) fn agent_backend_slug(backend: AgentBackend) -> &'static str {
    match backend {
        AgentBackend::Native => "native",
        AgentBackend::AcpClaudeCode => "claude_code",
        AgentBackend::AcpCodex => "codex",
        AgentBackend::AcpAntigravity => "antigravity",
        AgentBackend::AcpZcode => "zcode",
        AgentBackend::AcpCodeBuddy => "codebuddy",
        AgentBackend::AcpPi => "pi_agent",
    }
}

/// Resolves an incoming remote `agent_backend` identifier accepting both canonical slugs
/// (`"native"`, `"claude_code"`, `"codex"`, `"antigravity"`, `"zcode"`, `"pi_agent"`) and
/// human-readable `display_name()` labels (`"QioQio"`, `"Claude Code"`, etc.) case-insensitively.
#[must_use]
pub(crate) fn resolve_agent_backend_input(raw: &str) -> Option<AgentBackend> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(backend) = AgentBackend::from_alias(trimmed) {
        return Some(backend);
    }
    AgentBackend::ALL
        .into_iter()
        .find(|b| b.display_name().eq_ignore_ascii_case(trimmed))
}

pub(super) fn parse_work_mode_input(raw: &str) -> DaemonResult<WorkMode> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "act" => Ok(WorkMode::Act),
        "plan" => Ok(WorkMode::Plan),
        "auto" => Ok(WorkMode::Auto),
        "full_access" | "full-access" | "fullaccess" | "yolo" => Ok(WorkMode::FullAccess),
        other => Err(DaemonError::InvalidTarget(format!(
            "unsupported work_mode '{other}'"
        ))),
    }
}

pub(super) fn parse_reasoning_effort_input(raw: &str) -> DaemonResult<ReasoningEffort> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "low" => Ok(ReasoningEffort::Low),
        "medium" | "med" => Ok(ReasoningEffort::Medium),
        "high" => Ok(ReasoningEffort::High),
        "max" | "xhigh" => Ok(ReasoningEffort::Max),
        other => Err(DaemonError::InvalidTarget(format!(
            "unsupported reasoning_effort '{other}'"
        ))),
    }
}

/// Collects local (non-remote, non-sentinel) Desktop project root paths.
#[must_use]
pub(crate) fn local_project_roots(store: &DesktopStore) -> Vec<String> {
    store
        .projects
        .iter()
        .filter(|p| !p.is_no_project_sentinel() && !p.is_remote())
        .map(|p| p.root_path.clone())
        .collect()
}

/// Resolves the effective local on-disk working directory for `thread`, if any.
#[must_use]
pub(crate) fn resolve_thread_workdir(store: &DesktopStore, thread: &Thread) -> Option<PathBuf> {
    if thread.project_id == NO_PROJECT_ID {
        let dir = DesktopConfig::session_scratch_dir(&thread.id);
        return dir.is_dir().then_some(dir);
    }
    let project = store.projects.iter().find(|p| p.id == thread.project_id)?;
    if project.is_remote() {
        return None;
    }
    let project_root = resolve_existing_dir(&project.root_path);
    if let WorkspaceStrategy::Worktree { path, .. } = &thread.workspace_strategy {
        if let Some(abs) = resolve_existing_dir(path) {
            return Some(abs);
        }
        if let Some(ref root) = project_root {
            let joined = root.join(path);
            if joined.is_dir() {
                return Some(joined);
            }
        }
    }
    project_root
}

/// Builds the live [`RemoteHostCatalog`] from `DesktopStore`'s real providers, subscriptions,
/// model catalog, ACP config options, local ACP probe statuses, and canonical scenarios.
#[must_use]
pub(crate) fn build_remote_host_catalog(store: &DesktopStore) -> RemoteHostCatalog {
    let locale = store.active_locale();

    let scenarios = CANONICAL_DESKTOP_SCENARIOS
        .iter()
        .map(|&id| RemoteScenarioOption {
            id: id.to_owned(),
            label: scenario_display_label(id, locale),
            description: scenario_description(id, locale).to_owned(),
        })
        .collect();

    let agents = AgentBackend::ALL
        .into_iter()
        .map(|backend| {
            let available = if backend == AgentBackend::Native {
                true
            } else {
                store
                    .local_acp_backends
                    .iter()
                    .any(|s| s.backend == backend && (s.installed || s.via_npx_fallback))
            };
            RemoteAgentOption {
                id: agent_backend_slug(backend).to_owned(),
                label: backend.display_name().to_owned(),
                available,
            }
        })
        .collect();

    let mut ready_provider_ids: HashSet<&str> = HashSet::new();
    for prov in &store.live_providers {
        if prov.enabled
            && (prov.key_stored || prov.is_local())
            && !is_forbidden_abuse_provider_id(&prov.id)
            && !is_forbidden_abuse_provider_id(&prov.name)
        {
            ready_provider_ids.insert(prov.id.as_str());
        }
    }
    for sub in &store.live_subscriptions {
        if sub.enabled
            && sub.token_stored
            && !is_forbidden_abuse_provider_id(&sub.id)
            && !is_forbidden_abuse_provider_id(&sub.adapter_id)
        {
            ready_provider_ids.insert(sub.id.as_str());
            ready_provider_ids.insert(sub.adapter_id.as_str());
        }
    }

    let mut models: Vec<RemoteModelOption> = Vec::new();
    let mut seen_gateway_models: HashSet<String> = HashSet::new();

    for m in &store.live_model_catalog {
        if !m.enabled || ready_provider_ids.is_empty() || is_forbidden_abuse_provider_id(&m.id) {
            continue;
        }
        let matching_provider = if m.providers.is_empty() {
            Some("Gateway".to_owned())
        } else {
            m.providers
                .iter()
                .find(|pid| ready_provider_ids.contains(pid.as_str()))
                .cloned()
        };
        let Some(provider) = matching_provider else {
            continue;
        };
        if seen_gateway_models.insert(m.id.clone()) {
            let label = if m.label.trim().is_empty() {
                m.id.clone()
            } else {
                m.label.trim().to_owned()
            };
            models.push(RemoteModelOption {
                id: m.id.clone(),
                label,
                provider,
                agent_backend: None,
            });
        }
    }

    for sub in &store.live_subscriptions {
        if !sub.enabled
            || !sub.token_stored
            || is_forbidden_abuse_provider_id(&sub.id)
            || is_forbidden_abuse_provider_id(&sub.adapter_id)
        {
            continue;
        }
        let provider_label = if sub.label.trim().is_empty() {
            sub.adapter_id.clone()
        } else {
            sub.label.trim().to_owned()
        };
        let sub_models = sub.available_models.iter().cloned().chain(
            sub.discovered_models
                .iter()
                .filter(|m| m.available)
                .map(|m| m.id.clone()),
        );
        for mid in sub_models {
            if is_forbidden_abuse_provider_id(&mid) {
                continue;
            }
            if seen_gateway_models.insert(mid.clone()) {
                models.push(RemoteModelOption {
                    id: mid.clone(),
                    label: mid,
                    provider: provider_label.clone(),
                    agent_backend: None,
                });
            }
        }
    }

    for prov in &store.live_providers {
        if !prov.enabled
            || (!prov.key_stored && !prov.is_local())
            || is_forbidden_abuse_provider_id(&prov.id)
            || is_forbidden_abuse_provider_id(&prov.name)
        {
            continue;
        }
        let provider_label = prov.display_name().trim().to_owned();
        if let Some(ref discovered) = prov.discovered_models {
            for mid in discovered {
                if is_forbidden_abuse_provider_id(mid) {
                    continue;
                }
                if seen_gateway_models.insert(mid.clone()) {
                    models.push(RemoteModelOption {
                        id: mid.clone(),
                        label: mid.clone(),
                        provider: provider_label.clone(),
                        agent_backend: None,
                    });
                }
            }
        }
    }

    let mut seen_acp_models: HashSet<(String, &'static str)> = HashSet::new();
    for backend in AgentBackend::ALL {
        if backend == AgentBackend::Native {
            continue;
        }
        let slug = agent_backend_slug(backend);
        for choice in store.dynamic_acp_models_for_backend(backend) {
            if backend != AgentBackend::AcpAntigravity
                && is_forbidden_abuse_provider_id(&choice.value)
            {
                continue;
            }
            if seen_acp_models.insert((choice.value.clone(), slug)) {
                let label = if choice.label.trim().is_empty() {
                    choice.value.clone()
                } else {
                    choice.label.trim().to_owned()
                };
                let provider = choice
                    .group
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| backend.display_name())
                    .to_owned();
                models.push(RemoteModelOption {
                    id: choice.value,
                    label,
                    provider,
                    agent_backend: Some(slug.to_owned()),
                });
            }
        }
    }

    let desktop_theme = match store.config.theme_mode {
        ThemePreference::Light => "light",
        ThemePreference::Dark => "night",
        ThemePreference::QioQioCream => "cream",
        ThemePreference::QioQioMidnight => "midnight",
        ThemePreference::System => "system",
    }
    .to_owned();
    let desktop_locale = match locale {
        Locale::ZhCn => "zh-CN",
        Locale::EnUs => "en-US",
    }
    .to_owned();
    let desktop_density = match store.config.density {
        UiDensity::Comfortable => "comfortable",
        UiDensity::Compact => "compact",
    }
    .to_owned();

    RemoteHostCatalog {
        models,
        agents,
        scenarios,
        work_modes: vec!["act".to_owned(), "plan".to_owned(), "auto".to_owned()],
        default_scenario: DEFAULT_DESKTOP_SCENARIO_ID.to_owned(),
        reasoning_efforts: vec![
            "low".to_owned(),
            "medium".to_owned(),
            "high".to_owned(),
            "max".to_owned(),
        ],
        desktop_theme,
        desktop_locale,
        desktop_font_size_ui: store.config.font_size_ui.round().clamp(14.0, 20.0) as u32,
        desktop_density,
    }
}
