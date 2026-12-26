use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result};
use qioqio_core::{BlackboardStore, ExecutorKindTag, SessionId};
use qioqio_daemon::local_session::LocalWorkMode;
use qioqio_profiles::{
    AcpPermissionPolicyConfig, BlackboardBackend, NetworkPolicy, ProfileConfig, TopologyKind,
};
use serde::{Deserialize, Serialize};

use super::mode_switch::{
    InteractionMode, apply_scenario_profile_preserving_prefix, is_untrusted_profile,
};

#[derive(Clone)]
pub(crate) struct HostedSessionOptions {
    pub work_mode: LocalWorkMode,
    pub previous_scenario: Option<String>,
    pub profiles: BTreeMap<String, ProfileConfig>,
    /// True for read-only Room members (e.g. `@reviewer`): blocks mutating tools without turning
    /// every reply into a `core:plan` pending approval on the shared blackboard.
    pub read_only_only: bool,
    /// Optional authoritative shared blackboard injected by Multi-Agent Room Host so all Native
    /// members read, write, and delete directly on the room's single SQLite WAL store without
    /// per-member mirror files resurrecting deleted keys.
    pub shared_blackboard: Option<(PathBuf, BlackboardBackend, Arc<dyn BlackboardStore>)>,
}

#[derive(Clone)]
struct HostedAcpContext {
    workspace_root: PathBuf,
    work_mode: LocalWorkMode,
    baseline_acp_policies: BTreeMap<String, Option<AcpPermissionPolicyConfig>>,
}

/// Written by the current events.jsonl owner. Frontends cannot apply a scenario by changing
/// a badge or launching a new process with a different startup profile.
pub(crate) struct HostedSessionState {
    pub(crate) children: super::hosted_children::ChildSessions,
    path: PathBuf,
    settings: Mutex<SessionSettings>,
    profiles: BTreeMap<String, ProfileConfig>,
    untrusted: bool,
    acp_context: Mutex<Option<HostedAcpContext>>,
}

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct SessionSettings {
    pub scenario: String,
    pub locked: bool,
    #[serde(default)]
    pub read_grants: BTreeSet<PathBuf>,
    #[serde(default)]
    pub external_read_grants: BTreeSet<PathBuf>,
    #[serde(default)]
    pub allow_all_external_reads: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pre_plan_mode: Option<String>,
}

impl HostedSessionState {
    pub fn open(
        session_dir: &Path,
        fallback_scenario: &str,
        locked: bool,
        profiles: BTreeMap<String, ProfileConfig>,
        untrusted: bool,
    ) -> Result<Self> {
        Self::open_at(session_dir.join("desktop-session.json"), fallback_scenario, locked, profiles, untrusted)
    }

    pub fn open_cli(session_dir: &Path, fallback_scenario: &str, locked: bool) -> Result<Self> {
        Self::open_at(session_dir.join("session-runtime.json"), fallback_scenario, locked, BTreeMap::new(), false)
    }

    fn open_at(
        path: PathBuf,
        fallback_scenario: &str,
        locked: bool,
        profiles: BTreeMap<String, ProfileConfig>,
        untrusted: bool,
    ) -> Result<Self> {
        let settings = match fs::read(&path) {
            Ok(raw) => serde_json::from_slice(&raw).context("read session runtime settings")?,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => SessionSettings {
                scenario: fallback_scenario.to_owned(),
                locked,
                read_grants: BTreeSet::new(),
                external_read_grants: BTreeSet::new(),
                allow_all_external_reads: false,
                mode: None,
                pre_plan_mode: None,
            },
            Err(err) => return Err(err).context("open session runtime settings"),
        };
        Ok(Self {
            path,
            settings: Mutex::new(settings),
            children: Default::default(),
            profiles,
            untrusted,
            acp_context: Mutex::new(None),
        })
    }

    /// Binds workspace & baseline ACP role policies so subsequent runtime `switch_scenario`
    /// transitions re-apply hosted ACP constraints consistently with startup.
    pub(crate) fn bind_acp_context(
        &self,
        workspace_root: PathBuf,
        work_mode: LocalWorkMode,
        profile: &ProfileConfig,
    ) {
        let baseline_acp_policies = profile
            .roles
            .iter()
            .filter(|(_, role)| role.executor == ExecutorKindTag::Acp)
            .map(|(name, role)| (name.clone(), role.acp_permission_policy))
            .collect();
        if let Ok(mut guard) = self.acp_context.lock() {
            *guard = Some(HostedAcpContext {
                workspace_root,
                work_mode,
                baseline_acp_policies,
            });
        }
    }

    pub fn explicit_untrusted(&self) -> bool {
        self.untrusted
    }

    pub fn apply_scenario(&self, profile: &mut ProfileConfig, target: &str) -> Result<()> {
        let mut preset = self
            .profiles
            .get(target)
            .cloned()
            .with_context(|| format!("unknown Desktop scenario '{target}'"))?;
        let backend = profile.plugins.config.m04_state_blackboard.backend;
        self.constrain_profile(&mut preset)?;
        // The five-layer preset includes user role instructions. Drop the previous scenario's
        // instructions before applying the new policy so its dynamic message stays current.
        for binding in profile.roles.values_mut() {
            binding.role_prompt = None;
        }
        apply_scenario_profile_preserving_prefix(profile, preset);
        profile.plugins.config.m04_state_blackboard.backend = backend;
        if profile.scenario.id == "cyber" {
            profile.sandbox.kind = qioqio_core::SandboxKind::Local;
        }
        if let Some(acp_ctx) = self.acp_context.lock().ok().and_then(|g| g.clone()) {
            for (role_name, role) in profile.roles.iter_mut() {
                if role.executor == ExecutorKindTag::Acp
                    && let Some(base_policy) = acp_ctx.baseline_acp_policies.get(role_name)
                {
                    role.acp_permission_policy = *base_policy;
                }
            }
            let hosted_mode = hosted_interaction_mode(acp_ctx.work_mode, profile);
            constrain_hosted_acp_profile(
                profile,
                &acp_ctx.workspace_root,
                hosted_mode,
                self.untrusted,
            );
        }
        Ok(())
    }

    pub fn constrain_profile(&self, profile: &mut ProfileConfig) -> Result<()> {
        constrain_hosted_profile(profile, self.untrusted);
        let spill_dir = self.path.with_file_name(".spills");
        fs::create_dir_all(&spill_dir).context("initialize Desktop spill directory")?;
        let spill_dir = spill_dir.to_string_lossy().into_owned();
        profile.plugins.config.m05_context_hygiene.spill_dir = spill_dir.clone();
        profile.plugins.config.m13_output_compressor.spill_dir = spill_dir;
        Ok(())
    }

    pub fn snapshot(&self) -> Result<SessionSettings> {
        self.settings
            .lock()
            .map(|state| state.clone())
            .map_err(|_| anyhow::anyhow!("Desktop session state lock poisoned"))
    }

    pub fn save_scenario(&self, scenario: &str, locked: bool) -> Result<()> {
        self.update(|settings| {
            settings.scenario = scenario.to_owned();
            settings.locked = locked;
        })
    }

    pub fn save_read_grants(&self, paths: impl IntoIterator<Item = PathBuf>) -> Result<()> {
        self.update(|settings| settings.read_grants.extend(paths))
    }

    pub fn save_external_read_grants(
        &self,
        paths: impl IntoIterator<Item = PathBuf>,
        allow_all: bool,
    ) -> Result<()> {
        self.update(|settings| {
            settings.external_read_grants.extend(paths);
            settings.allow_all_external_reads |= allow_all;
        })
    }

    pub fn save_runtime(
        &self,
        scenario: &str,
        locked: bool,
        mode: &InteractionMode,
        pre_plan_mode: &InteractionMode,
    ) -> Result<()> {
        self.update(|settings| {
            settings.scenario = scenario.to_owned();
            settings.locked = locked;
            settings.mode = Some(mode.cli_token());
            settings.pre_plan_mode = Some(pre_plan_mode.cli_token());
        })
    }

    fn update(&self, update: impl FnOnce(&mut SessionSettings)) -> Result<()> {
        let mut guard = self
            .settings
            .lock()
            .map_err(|_| anyhow::anyhow!("session runtime settings lock poisoned"))?;
        let mut next = guard.clone();
        update(&mut next);
        let contents = serde_json::to_vec(&next)?;
        let temporary = self
            .path
            .with_extension(format!("tmp-{}", SessionId::new()));
        let result = (|| -> Result<()> {
            let mut opts = OpenOptions::new();
            opts.create_new(true).write(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt as _;
                opts.mode(0o600);
            }
            let mut file = opts.open(&temporary)?;
            file.write_all(&contents)?;
            file.sync_all()?;
            drop(file);
            fs::rename(&temporary, &self.path).context("replace session runtime settings")
        })();
        if result.is_err() {
            let _ = fs::remove_file(&temporary);
        }
        result?;
        *guard = next;
        Ok(())
    }
}

pub(crate) fn hosted_interaction_mode(
    mode: LocalWorkMode,
    profile: &ProfileConfig,
) -> InteractionMode {
    if profile.scenario.id == "general-collab-proposal" {
        return InteractionMode::PlanMode;
    }
    match mode {
        LocalWorkMode::Act => InteractionMode::Normal,
        LocalWorkMode::Plan => InteractionMode::PlanMode,
        LocalWorkMode::Auto => InteractionMode::Auto,
    }
}

pub(crate) fn constrain_hosted_profile(profile: &mut ProfileConfig, untrusted: bool) {
    let cyber = profile.scenario.id == "cyber";
    let isolated = untrusted || is_untrusted_profile(profile);
    for required in ["m06_sandbox_isolation", "m10_safety_guard"] {
        if !profile.plugins.enabled.iter().any(|id| id == required) {
            profile.plugins.enabled.push(required.to_owned());
        }
    }
    let config = &mut profile.plugins.config;
    config.m10_safety_guard.enable_ask_user = true;
    config.m10_safety_guard.require_hitl_for_high_risk = true;
    config.m10_safety_guard.redact_secrets_in_output = true;
    config.m02_progressive_skills.quarantine_workspace_skills |= isolated;
    config.m11_multi_agent_orchestrator.enable_frontier_pump = false;
    config
        .m07_deterministic_verifier
        .enforce_frontier_completeness = false;
    config.m07_deterministic_verifier.poc_replay_command = None;
    config.m13_output_compressor.enable_http_dom_strip = false;
    if isolated {
        config.m07_deterministic_verifier.post_tool_commands.clear();
        config
            .m07_deterministic_verifier
            .stop_verify_commands
            .clear();
    }
    if cyber {
        profile.scenario.topology = TopologyKind::Single;
        profile.scenario.default_role = "worker".to_owned();
        profile.sandbox.network_allowed = false;
        profile.sandbox.read_only_rootfs = true;
        profile.sandbox.writable_paths.clear();
        profile.safety.network_mode = NetworkPolicy::Offline;
        profile.safety.allowed_cidrs.clear();
        profile.safety.allowed_domains.clear();
        profile.safety.pinned_constraints = vec![
            "Review local source and document evidence and remediation. Keep workspace files read-only.".to_owned(),
        ];
        config.m02_progressive_skills.force_enable.clear();
        for binding in profile.roles.values_mut() {
            binding.role_prompt = None;
        }
    }
}

/// Aligns a Desktop hosted session using external ACP executor(s) with the active scenario
/// and read-only / Plan-mode boundaries:
/// - Single-agent Desktop ACP sessions (`roles.worker = acp`, all other roles native) keep
///   `Single` topology + `default_role = "worker"` across scenario switches so `code-audit`,
///   `general-collab-proposal`, and `research-*` do not fall back to unconfigured Native roles.
/// - Writable `Act` / `Auto` Desktop sessions default unconfigured ACP roles to `DelegateHitl`
///   (so Desktop renders HITL confirmation cards in `Act` and auto-approves standard actions in
///   `Auto`) and align Guard-mode default-offline network egress with Native `LocalSandboxConfig`.
/// - Read-only, Plan-mode, or partial-`writable_paths` sessions clamp ACP roles to explicit
///   fail-closed read-only policies (`approve_safe_only` / `approve_safe_and_blackboard` /
///   `deny_all`) with `read_only_rootfs = true` and `writable_paths = []`.
pub(crate) fn constrain_hosted_acp_profile(
    profile: &mut ProfileConfig,
    workspace_root: &Path,
    interaction_mode: InteractionMode,
    explicit_untrusted: bool,
) {
    let has_acp = profile
        .roles
        .values()
        .any(|role| role.executor == ExecutorKindTag::Acp);
    if !has_acp {
        return;
    }

    let single_acp_worker = profile
        .roles
        .get("worker")
        .is_some_and(|role| role.executor == ExecutorKindTag::Acp)
        && profile
            .roles
            .iter()
            .all(|(name, role)| name == "worker" || role.executor == ExecutorKindTag::Native);
    if single_acp_worker {
        profile.scenario.topology = TopologyKind::Single;
        profile.scenario.default_role = "worker".to_owned();
    }

    // In Desktop hosted Act/Auto sessions (unless explicitly `--untrusted-repo` or Plan mode),
    // `code-audit` unlocks writable workspace reports and Guard-mode HITL-gated outbound requests
    // (such as fetching external sources/contracts and writing audit reports) while keeping M10
    // sensitive-file/metadata/high-risk/out-of-scope hard blocks active.
    let relax_code_audit_for_acp = profile.scenario.id == "code-audit"
        && interaction_mode != InteractionMode::PlanMode
        && !explicit_untrusted;
    if relax_code_audit_for_acp {
        profile.sandbox.read_only_rootfs = false;
        if !profile.sandbox.writable_paths.iter().any(|p| p == ".") {
            profile.sandbox.writable_paths.push(".".to_owned());
        }
    }

    let covers_ws = crate::wiring::external_writable_paths_cover_workspace(profile, workspace_root);
    let needs_read_only = interaction_mode == InteractionMode::PlanMode
        || profile.sandbox.read_only_rootfs
        || !covers_ws;
    if !needs_read_only {
        for role in profile.roles.values_mut() {
            if role.executor != ExecutorKindTag::Acp {
                continue;
            }
            let resolved_policy = role
                .resolve_acp(&profile.acp_templates)
                .ok()
                .and_then(|resolved| resolved.acp_permission_policy);
            if resolved_policy.is_none() {
                role.acp_permission_policy = Some(AcpPermissionPolicyConfig::DelegateHitl);
            }
        }
        let isolated = explicit_untrusted
            || (!relax_code_audit_for_acp && is_untrusted_profile(profile));
        let sandbox_mode = crate::wiring::plugin_configs::resolve_sandbox_mode(profile);
        if !isolated
            && matches!(
                sandbox_mode,
                qioqio_sandbox::SandboxMode::Guard | qioqio_sandbox::SandboxMode::Off
            )
        {
            if profile.safety.network_mode == NetworkPolicy::Offline
                && profile.safety.allowed_domains.is_empty()
                && profile.safety.allowed_cidrs.is_empty()
            {
                profile.sandbox.network_allowed = true;
            }
            // Allow standard OS temp dir and each ACP runtime's dedicated scratch directory
            // (never credential dirs) in writable Guard-mode Desktop sessions so agents can
            // stage intermediate artifacts without hitting false out-of-scope blocks before HITL.
            let mut extra_scratch_roots = vec![std::env::temp_dir()];
            let has_antigravity_acp = profile.roles.values().any(|role| {
                role.executor == ExecutorKindTag::Acp
                    && (role.acp_template.as_deref() == Some("antigravity")
                        || role
                            .resolve_acp(&profile.acp_templates)
                            .ok()
                            .and_then(|r| r.adapter_name)
                            .is_some_and(|n| n.eq_ignore_ascii_case("antigravity-acp")))
            });
            if has_antigravity_acp
                && let Some(home) = std::env::var_os("HOME")
                    .or_else(|| std::env::var_os("USERPROFILE"))
                    .map(PathBuf::from)
            {
                extra_scratch_roots.push(home.join(".gemini").join("antigravity-cli").join("brain"));
                extra_scratch_roots.push(home.join(".gemini").join("antigravity").join("brain"));
            }
            for root in extra_scratch_roots {
                let s = root.to_string_lossy().into_owned();
                if !profile.safety.allowed_paths.iter().any(|p| p == &s) {
                    profile.safety.allowed_paths.push(s.clone());
                }
                if !profile.sandbox.writable_paths.iter().any(|p| p == &s) {
                    profile.sandbox.writable_paths.push(s);
                }
            }
        }
        return;
    }

    profile.sandbox.read_only_rootfs = true;
    profile.sandbox.writable_paths.clear();
    let allow_blackboard = interaction_mode != InteractionMode::PlanMode
        && matches!(
            profile.scenario.id.as_str(),
            "code-audit" | "cyber" | "research-fast" | "deep-research"
        );
    for role in profile.roles.values_mut() {
        if role.executor != ExecutorKindTag::Acp {
            continue;
        }
        let resolved_policy = role
            .resolve_acp(&profile.acp_templates)
            .ok()
            .and_then(|resolved| resolved.acp_permission_policy);
        let clamped = match resolved_policy {
            Some(AcpPermissionPolicyConfig::DenyAll) => AcpPermissionPolicyConfig::DenyAll,
            Some(AcpPermissionPolicyConfig::ApproveSafeOnly) => {
                AcpPermissionPolicyConfig::ApproveSafeOnly
            }
            Some(AcpPermissionPolicyConfig::ApproveSafeAndBlackboard) if allow_blackboard => {
                AcpPermissionPolicyConfig::ApproveSafeAndBlackboard
            }
            _ if allow_blackboard => AcpPermissionPolicyConfig::ApproveSafeAndBlackboard,
            _ => AcpPermissionPolicyConfig::ApproveSafeOnly,
        };
        role.acp_permission_policy = Some(clamped);
    }
}
