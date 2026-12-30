use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use globset::{Glob, GlobSet, GlobSetBuilder};
use ipnet::IpNet;
use qioqio_adapters::{AcpPermissionRequest, is_safe_permission_request};
use qioqio_core::{SandboxHandle, SandboxKind};
use qioqio_plugins::m10_safety_guard::{
    SafetyGuardConfig, canonicalize_with_nonexistent_tail, default_sensitive_file_globs,
};
use qioqio_profiles::{NetworkPolicy, ProfileConfig};
use qioqio_sandbox::net_proxy::{
    cidr_allowed as sandbox_cidr_allowed, domain_allowed as sandbox_domain_allowed,
};
use regex::Regex;
use serde_json::{Value, json};

use crate::policy::{parse_policy_uri_or_path, policy_normalize_rule_path};
use super::acp_scan::{acp_extract_network_targets, acp_is_env_dump};
use super::plugin_configs::regex_escape_pattern;

pub(crate) struct AcpPolicyGuard {
    pub(super) effective_root: PathBuf,
    pub(super) allowed_roots: Vec<PathBuf>,
    pub(super) resolved_writable: Vec<PathBuf>,
    pub(super) covers_ws: bool,
    pub(super) sensitive_globset: GlobSet,
    pub(super) high_risk_regexes: Vec<Regex>,
    pub(super) denied_command_regexes: Vec<Regex>,
    pub(super) enforce_network_scope: bool,
    pub(super) allow_external_reads: bool,
    pub(super) is_permissive_sandbox: bool,
    pub(super) m10_enabled: bool,
    pub(super) m10_require_hitl_for_high_risk: bool,
    pub(super) escalate_soft_blocks_to_hitl: bool,
    pub(super) allowed_cidrs: Vec<IpNet>,
    pub(super) allowed_domains: Vec<String>,
}

impl AcpPolicyGuard {
    pub(super) fn from_profile(profile: &ProfileConfig, workspace_root: &Path) -> Result<Self> {
        Self::for_execution(profile, workspace_root, workspace_root, None)
    }

    pub(super) fn for_execution(
        profile: &ProfileConfig,
        workspace_root: &Path,
        work_dir: &Path,
        sandbox_handle: Option<&SandboxHandle>,
    ) -> Result<Self> {
        let canon_ws = canonicalize_with_nonexistent_tail(workspace_root)
            .unwrap_or_else(|_| workspace_root.to_path_buf());
        let canon_wd = if !work_dir.as_os_str().is_empty() && work_dir.exists() {
            canonicalize_with_nonexistent_tail(work_dir).unwrap_or_else(|_| canon_ws.clone())
        } else {
            canon_ws.clone()
        };
        let is_worktree = sandbox_handle.is_some_and(|h| h.kind == SandboxKind::GitWorktree)
            || (profile.sandbox.kind == SandboxKind::GitWorktree && canon_wd != canon_ws);
        let effective_root = if is_worktree || !canon_wd.starts_with(&canon_ws) {
            canon_wd.clone()
        } else {
            canon_ws.clone()
        };
        let repo_root = sandbox_handle
            .and_then(|h| canonicalize_with_nonexistent_tail(&h.workspace_root).ok());

        let mut allowed_roots = vec![effective_root.clone()];
        for raw in &profile.safety.allowed_paths {
            if raw == "." {
                continue;
            }
            let p = Path::new(raw);
            if is_worktree {
                if p.is_absolute() {
                    let norm_abs = policy_normalize_rule_path(p, &canon_ws);
                    if let Ok(rel) = norm_abs.strip_prefix(&canon_ws) {
                        let remapped = if rel.as_os_str().is_empty() {
                            canon_wd.clone()
                        } else {
                            canon_wd.join(rel)
                        };
                        allowed_roots.push(remapped);
                    } else if let Some(rr) = repo_root.as_ref()
                        && let Ok(rel) = norm_abs.strip_prefix(rr)
                    {
                        let remapped = if rel.as_os_str().is_empty() {
                            canon_wd.clone()
                        } else {
                            canon_wd.join(rel)
                        };
                        allowed_roots.push(remapped);
                    } else {
                        allowed_roots.push(norm_abs);
                    }
                } else {
                    allowed_roots.push(policy_normalize_rule_path(p, &canon_wd));
                }
            } else {
                let joined = if p.is_absolute() {
                    p.to_path_buf()
                } else {
                    canon_ws.join(p)
                };
                if let Ok(canon) = canonicalize_with_nonexistent_tail(&joined) {
                    allowed_roots.push(canon);
                }
            }
        }

        let mut resolved_writable = Vec::new();
        let mut covers_ws = false;
        for raw_wp in &profile.sandbox.writable_paths {
            if raw_wp == "." {
                covers_ws = true;
                if is_worktree {
                    resolved_writable.push(canon_wd.clone());
                } else {
                    resolved_writable.push(canon_ws.clone());
                    if canon_wd != canon_ws {
                        resolved_writable.push(canon_wd.clone());
                    }
                }
            } else {
                let wp_path = Path::new(raw_wp);
                if wp_path.is_absolute() {
                    let norm_abs = policy_normalize_rule_path(wp_path, &canon_ws);
                    if is_worktree {
                        if let Ok(rel) = norm_abs.strip_prefix(&canon_ws) {
                            let remapped = if rel.as_os_str().is_empty() {
                                canon_wd.clone()
                            } else {
                                canon_wd.join(rel)
                            };
                            if remapped == canon_wd {
                                covers_ws = true;
                            }
                            resolved_writable.push(remapped);
                        } else if let Some(rr) = repo_root.as_ref()
                            && let Ok(rel) = norm_abs.strip_prefix(rr)
                        {
                            let remapped = if rel.as_os_str().is_empty() {
                                canon_wd.clone()
                            } else {
                                canon_wd.join(rel)
                            };
                            if remapped == canon_wd {
                                covers_ws = true;
                            }
                            resolved_writable.push(remapped);
                        } else {
                            if norm_abs == canon_wd {
                                covers_ws = true;
                            }
                            resolved_writable.push(norm_abs);
                        }
                    } else {
                        if norm_abs == canon_ws || norm_abs == canon_wd {
                            covers_ws = true;
                        }
                        resolved_writable.push(norm_abs);
                    }
                } else if is_worktree {
                    let norm_wd_wp = policy_normalize_rule_path(wp_path, &canon_wd);
                    if norm_wd_wp == canon_wd {
                        covers_ws = true;
                    }
                    resolved_writable.push(norm_wd_wp);
                } else {
                    let norm_ws_wp = policy_normalize_rule_path(wp_path, &canon_ws);
                    if norm_ws_wp == canon_ws {
                        covers_ws = true;
                    }
                    resolved_writable.push(norm_ws_wp);
                    if canon_wd != canon_ws {
                        let norm_wd_wp = policy_normalize_rule_path(wp_path, &canon_wd);
                        if norm_wd_wp == canon_wd {
                            covers_ws = true;
                        }
                        resolved_writable.push(norm_wd_wp);
                    }
                }
            }
        }

        let mut sensitive_globs = default_sensitive_file_globs();
        for d in profile
            .safety
            .denied_paths
            .iter()
            .chain(profile.sandbox.denied_paths.iter())
        {
            if !sensitive_globs.contains(d) {
                sensitive_globs.push(d.clone());
            }
        }
        let mut glob_builder = GlobSetBuilder::new();
        for raw in &sensitive_globs {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                continue;
            }
            if let Some(rest) = trimmed.strip_prefix("~/") {
                let expanded = format!("**/{rest}");
                glob_builder.add(
                    Glob::new(&expanded)
                        .with_context(|| format!("invalid sensitive glob '{trimmed}'"))?,
                );
            }
            glob_builder.add(
                Glob::new(trimmed).with_context(|| format!("invalid sensitive glob '{trimmed}'"))?,
            );
        }
        let sensitive_globset = glob_builder
            .build()
            .context("failed to build ACP sensitive globset")?;

        let mut high_risk_regexes = Vec::new();
        for pat in &SafetyGuardConfig::default().high_risk_command_patterns {
            high_risk_regexes.push(
                Regex::new(pat)
                    .with_context(|| format!("invalid high-risk command regex '{pat}'"))?,
            );
        }

        let mut denied_command_regexes = Vec::new();
        for pat in &profile.safety.denied_commands {
            if !pat.trim().is_empty() {
                let escaped = regex_escape_pattern(pat);
                denied_command_regexes.push(
                    Regex::new(&escaped)
                        .with_context(|| format!("invalid denied command pattern '{pat}'"))?,
                );
            }
        }

        let mut allowed_cidrs = Vec::new();
        for raw in &profile.safety.allowed_cidrs {
            let net: IpNet = raw
                .parse()
                .with_context(|| format!("invalid safety.allowed_cidrs entry '{raw}'"))?;
            allowed_cidrs.push(net);
        }

        // Align with Native `build_local_sandbox_config` / `build_web_tools_config`:
        // in permissive `Guard` / `Off` sandbox modes (never `StrictUntrusted` / `--untrusted-repo`),
        // when no explicit domain/CIDR allowlist is set, permit public outbound egress both when
        // `network_mode = "offline"` (TOML default when `fail_closed = true` forbids `unrestricted`)
        // and when hosted/runtime config explicitly sets `network_allowed = true` + `unrestricted`.
        // Explicit `ScopedWhitelist` (including empty allowlists when a user disables Network in
        // Settings) and `StrictUntrusted` stay strictly enforced; cloud metadata endpoints remain
        // hard-blocked in all modes.
        let sandbox_mode = crate::wiring::plugin_configs::resolve_sandbox_mode(profile);
        let is_permissive_sandbox = matches!(
            sandbox_mode,
            qioqio_sandbox::SandboxMode::Guard | qioqio_sandbox::SandboxMode::Off
        );
        if is_permissive_sandbox
            && let Some(home) = std::env::var_os("HOME")
                .or_else(|| std::env::var_os("USERPROFILE"))
                .map(PathBuf::from)
        {
            for root in crate::interactive::hosted_state::acp_runtime_scratch_roots(profile, &home)
            {
                let canon = canonicalize_with_nonexistent_tail(&root).unwrap_or(root);
                if !allowed_roots.contains(&canon) {
                    allowed_roots.push(canon);
                }
            }
        }
        let has_explicit_network_allowlist = !profile.safety.allowed_domains.is_empty()
            || !profile.safety.allowed_cidrs.is_empty();
        let unrestricted_permissive = is_permissive_sandbox
            && profile.sandbox.network_allowed
            && profile.safety.network_mode == NetworkPolicy::Unrestricted;
        let guard_public_default = unrestricted_permissive
            || (is_permissive_sandbox
                && profile.sandbox.network_allowed
                && !has_explicit_network_allowlist
                && profile.safety.network_mode == NetworkPolicy::Offline);
        let enforce_network_scope = !is_permissive_sandbox
            || (!guard_public_default
                && (has_explicit_network_allowlist
                    || profile.safety.network_mode != NetworkPolicy::Unrestricted
                    || (profile.safety.fail_closed && !profile.sandbox.network_allowed)));
        let allow_external_reads = profile.sandbox.allow_external_reads && is_permissive_sandbox;
        let m10_enabled = profile
            .plugins
            .effective_enabled()
            .iter()
            .any(|id| id == "m10_safety_guard");
        let m10_require_hitl_for_high_risk =
            profile.plugins.config.m10_safety_guard.require_hitl_for_high_risk;
        let escalate_soft_blocks_to_hitl =
            is_permissive_sandbox && !profile.plugins.config.m10_safety_guard.fail_closed;

        Ok(Self {
            effective_root,
            allowed_roots,
            resolved_writable,
            covers_ws,
            sensitive_globset,
            high_risk_regexes,
            denied_command_regexes,
            enforce_network_scope,
            allow_external_reads,
            is_permissive_sandbox,
            m10_enabled,
            m10_require_hitl_for_high_risk,
            escalate_soft_blocks_to_hitl,
            allowed_cidrs,
            allowed_domains: profile.safety.allowed_domains.clone(),
        })
    }
}

mod guard_checks;
pub(crate) use guard_checks::AcpGuardCheckError;
