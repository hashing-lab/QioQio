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
    /// Optional `(role_handle, role_prompt)` preserved for Native Room members across hosted
    /// scenario constraints (including `cyber` and scenario switches) while forcing single-agent
    /// topology per member so nested `GroupDebate`/hybrid topologies never run inside a member.
    pub room_member_role: Option<(String, Option<String>)>,
}

pub const SCENARIO_CAPABILITIES_ENV: &str = "QIOQIO_SCENARIO_CAPABILITIES_JSON";
pub const HOSTED_CYBER_PROFILE_ENV: &str = "QIOQIO_HOSTED_CYBER_PROFILE";
pub const IN_CONTAINER_ENV: &str = "QIOQIO_IN_CONTAINER";

/// Returns `true` when running inside an outer Linux container (Docker/Podman),
/// honoring an explicit `QIOQIO_IN_CONTAINER=0|1` override for deterministic testing.
pub(crate) fn is_inside_container() -> bool {
    if let Ok(raw) = std::env::var(IN_CONTAINER_ENV) {
        let trimmed = raw.trim().to_ascii_lowercase();
        if !trimmed.is_empty() {
            return matches!(trimmed.as_str(), "1" | "true" | "yes" | "on");
        }
    }
    Path::new("/.dockerenv").exists() || Path::new("/run/.containerenv").exists()
}

/// Resolves which scenario TOML backs Desktop hosted `"cyber"` sessions:
/// 1. Explicit `QIOQIO_HOSTED_CYBER_PROFILE` when present in `profiles_dir/scenarios/` (or file path);
/// 2. Inside a container (`is_inside_container()`), prefers containerized cyber profiles
///    (`cyber-radix` -> `cyber-session`) when available in `profiles_dir`;
/// 3. Falls back to `"cyber"` on normal host machines.
pub(crate) fn resolve_hosted_cyber_backing_profile(profiles_dir: &Path) -> String {
    let scenario_exists = |name: &str| {
        let p = Path::new(name);
        p.is_file() || profiles_dir.join("scenarios").join(format!("{name}.toml")).is_file()
    };
    if let Ok(raw) = std::env::var(HOSTED_CYBER_PROFILE_ENV) {
        let trimmed = raw.trim();
        if !trimmed.is_empty() && scenario_exists(trimmed) {
            return trimmed.to_owned();
        }
    }
    if is_inside_container() {
        for candidate in ["cyber-radix", "cyber-session"] {
            if scenario_exists(candidate) {
                return candidate.to_owned();
            }
        }
    }
    "cyber".to_owned()
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostedScenarioCapabilityOverride {
    #[serde(default)]
    pub allow_shell: Option<bool>,
    #[serde(default)]
    pub allow_workspace_write: Option<bool>,
    #[serde(default)]
    pub allow_external_reads: Option<bool>,
    #[serde(default)]
    pub allow_network: Option<bool>,
}

pub(crate) fn load_scenario_capability_overrides_from_env()
-> BTreeMap<String, HostedScenarioCapabilityOverride> {
    let Ok(raw) = std::env::var(SCENARIO_CAPABILITIES_ENV) else {
        return BTreeMap::new();
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return BTreeMap::new();
    }
    serde_json::from_str::<BTreeMap<String, HostedScenarioCapabilityOverride>>(trimmed)
        .unwrap_or_default()
        .into_iter()
        .map(|(k, v)| {
            let norm = qioqio_profiles::canonical_scenario_alias(k.trim())
                .map_or_else(|| k.trim().to_ascii_lowercase(), str::to_owned);
            (norm, v)
        })
        .collect()
}

/// Resolves `(allow_shell, allow_workspace_write, allow_external_reads, allow_network)`
/// for a Desktop hosted scenario, combining practical out-of-the-box defaults with
/// explicit user overrides configured in Desktop Settings (`QIOQIO_SCENARIO_CAPABILITIES_JSON`).
pub(crate) fn effective_hosted_scenario_capabilities(
    scenario_id: &str,
    explicit_untrusted: bool,
    overrides: &BTreeMap<String, HostedScenarioCapabilityOverride>,
) -> (bool, bool, bool, bool) {
    let norm = qioqio_profiles::canonical_scenario_alias(scenario_id.trim())
        .unwrap_or_else(|| scenario_id.trim());
    let (mut allow_shell, mut allow_write, mut allow_external_reads, mut allow_network) =
        if explicit_untrusted {
            (false, false, false, false)
        } else {
            match norm {
                "cyber" | "code-audit" => (true, true, true, true),
                "general-collab-proposal" => (false, false, false, true),
                _ => (true, true, false, true),
            }
        };
    if !explicit_untrusted
        && let Some(ov) = overrides.get(norm)
    {
        if let Some(v) = ov.allow_shell {
            allow_shell = v;
        }
        if let Some(v) = ov.allow_workspace_write {
            allow_write = v;
        }
        if let Some(v) = ov.allow_external_reads {
            allow_external_reads = v;
        }
        if let Some(v) = ov.allow_network {
            allow_network = v;
        }
    }
    (allow_shell, allow_write, allow_external_reads, allow_network)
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
    scenario_overrides: BTreeMap<String, HostedScenarioCapabilityOverride>,
    session_id: Mutex<Option<SessionId>>,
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
            scenario_overrides: load_scenario_capability_overrides_from_env(),
            session_id: Mutex::new(None),
            acp_context: Mutex::new(None),
        })
    }

    pub(crate) fn bind_session_id(&self, session_id: SessionId) {
        if let Ok(mut guard) = self.session_id.lock() {
            *guard = Some(session_id);
        }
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
        let user_disabled_m10 = !self.untrusted
            && !profile
                .plugins
                .enabled
                .iter()
                .any(|id| id == "m10_safety_guard");
        let user_m10_cfg = (!self.untrusted).then_some(profile.plugins.config.m10_safety_guard);
        self.constrain_profile(&mut preset)?;
        // The five-layer preset includes user role instructions. Drop the previous scenario's
        // instructions before applying the new policy so its dynamic message stays current.
        for binding in profile.roles.values_mut() {
            binding.role_prompt = None;
        }
        apply_scenario_profile_preserving_prefix(profile, preset);
        profile.safety.budget.max_steps = 0;
        profile.safety.budget.max_tokens = 0;
        profile.safety.budget.max_wall_secs = 0;
        if user_disabled_m10 {
            profile.plugins.enabled.retain(|id| id != "m10_safety_guard");
        }
        if let Some(m10_cfg) = user_m10_cfg {
            profile.plugins.config.m10_safety_guard.require_hitl_for_high_risk =
                m10_cfg.require_hitl_for_high_risk;
            profile.plugins.config.m10_safety_guard.redact_secrets_in_output =
                m10_cfg.redact_secrets_in_output;
            profile.plugins.config.m10_safety_guard.enable_ask_user = m10_cfg.enable_ask_user;
            profile.plugins.config.m10_safety_guard.fail_closed = false;
        }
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
        if let Some(sid) = self.session_id.lock().ok().and_then(|g| g.clone()) {
            qioqio_tools::explicit_read_grants::set_session_scenario_external_reads(
                &sid,
                profile.sandbox.allow_external_reads,
            );
        }
        Ok(())
    }

    pub fn constrain_profile(&self, profile: &mut ProfileConfig) -> Result<()> {
        constrain_hosted_profile_with_overrides(profile, self.untrusted, &self.scenario_overrides);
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
    if profile.scenario.id == "general-collab-proposal"
        && profile.sandbox.read_only_rootfs
        && profile.sandbox.allow_shell != Some(true)
    {
        return InteractionMode::PlanMode;
    }
    match mode {
        LocalWorkMode::Act => InteractionMode::Normal,
        LocalWorkMode::Plan => InteractionMode::PlanMode,
        LocalWorkMode::Auto => InteractionMode::Auto,
        LocalWorkMode::FullAccess => InteractionMode::FullAccess,
    }
}

/// Returns `true` for security/offensive/zero-day scenarios that maintain dedicated
/// special-purpose token & compaction budgets (left untouched by non-security ceiling scaling).
/// Non-credential runtime scratch / tool-output directories owned by each built-in ACP agent.
/// Strictly excludes credential, auth, settings, and security subdirectories.
pub(crate) fn acp_runtime_scratch_roots(profile: &ProfileConfig, home: &Path) -> Vec<PathBuf> {
    let mut roots = Vec::new();
    let mut push_unique = |p: PathBuf| {
        if !roots.contains(&p) {
            roots.push(p);
        }
    };
    for role in profile.roles.values() {
        if role.executor != ExecutorKindTag::Acp {
            continue;
        }
        let tpl = role.acp_template.as_deref().unwrap_or("");
        let adapter = role
            .resolve_acp(&profile.acp_templates)
            .ok()
            .and_then(|r| r.adapter_name)
            .unwrap_or_default();
        let tpl_l = tpl.to_ascii_lowercase();
        let adp_l = adapter.to_ascii_lowercase();
        if tpl_l == "antigravity" || adp_l.contains("antigravity") {
            push_unique(home.join(".gemini").join("antigravity-cli").join("brain"));
            push_unique(home.join(".gemini").join("antigravity").join("brain"));
        } else if tpl_l == "codebuddy" || adp_l.contains("codebuddy") {
            push_unique(home.join(".codebuddy").join("projects"));
            push_unique(home.join(".codebuddy").join("workspace"));
        } else if tpl_l == "claude_code" || adp_l.contains("claude") {
            push_unique(home.join(".claude").join("projects"));
            push_unique(home.join(".claude").join("tasks"));
            push_unique(home.join(".claude").join("todos"));
            push_unique(home.join(".claude").join("plans"));
            push_unique(home.join(".claude").join("file-history"));
        } else if tpl_l == "codex" || adp_l.contains("codex") {
            push_unique(home.join(".codex").join("sessions"));
            push_unique(home.join(".codex").join("attachments"));
            push_unique(home.join(".codex").join("tmp"));
        } else if tpl_l == "gemini_cli" || adp_l.contains("gemini") {
            push_unique(home.join(".gemini").join("tmp"));
        } else if tpl_l == "zcode" || adp_l.contains("zcode") {
            push_unique(home.join(".zcode").join("tmp"));
            push_unique(home.join(".zcode").join("workspace"));
            push_unique(home.join(".zcode").join("worktrees"));
        } else if tpl_l == "opencode" || adp_l.contains("opencode") {
            push_unique(
                home.join(".local")
                    .join("share")
                    .join("opencode")
                    .join("tool-output"),
            );
            push_unique(
                home.join(".local")
                    .join("share")
                    .join("opencode")
                    .join("storage"),
            );
        } else if tpl_l == "pi_agent" || adp_l.contains("pi-acp") {
            push_unique(home.join(".pi").join("agent").join("sessions"));
        }
    }
    roots
}

pub(crate) fn constrain_hosted_profile_with_overrides(
    profile: &mut ProfileConfig,
    untrusted: bool,
    overrides: &BTreeMap<String, HostedScenarioCapabilityOverride>,
) {
    let cyber = profile.scenario.id == "cyber";
    let isolated = untrusted || is_untrusted_profile(profile);
    let (allow_shell, allow_write, allow_external_reads, allow_network) =
        effective_hosted_scenario_capabilities(&profile.scenario.id, untrusted, overrides);
    let container_cyber = cyber
        && !untrusted
        && allow_shell
        && allow_write
        && allow_external_reads
        && allow_network
        && matches!(
            crate::wiring::plugin_configs::resolve_sandbox_mode(profile),
            qioqio_sandbox::SandboxMode::Off
        );

    if container_cyber {
        // Outer container provides isolation; keep `m06_sandbox_isolation` off so
        // `ScopedNetProxy` does not intercept probes and `bash_pty` uses auto-detach.
        profile
            .plugins
            .enabled
            .retain(|id| id != "m06_sandbox_isolation");
    } else {
        if matches!(
            crate::wiring::plugin_configs::resolve_sandbox_mode(profile),
            qioqio_sandbox::SandboxMode::Off
        ) {
            profile.sandbox.mode = "guard".to_owned();
        }
        if !profile
            .plugins
            .enabled
            .iter()
            .any(|id| id == "m06_sandbox_isolation")
        {
            profile.plugins.enabled.push("m06_sandbox_isolation".to_owned());
        }
    }
    if untrusted
        && !profile
            .plugins
            .enabled
            .iter()
            .any(|id| id == "m10_safety_guard")
    {
        profile.plugins.enabled.push("m10_safety_guard".to_owned());
    }
    let config = &mut profile.plugins.config;
    if untrusted {
        config.m10_safety_guard.fail_closed = true;
        config.m10_safety_guard.enable_ask_user = true;
        config.m10_safety_guard.require_hitl_for_high_risk = true;
        config.m10_safety_guard.redact_secrets_in_output = true;
    } else {
        // Interactive Desktop sessions escalate soft M10 blocks (`env`/`printenv`, high-risk
        // commands, non-sensitive out-of-workspace paths) to Desktop HITL approval cards instead
        // of silently denying, while respecting explicit user toggles in Settings -> Modules.
        config.m10_safety_guard.fail_closed = false;
        // Keep test-tamper protection opt-in rather than blocking everyday Desktop test edits.
        config.m10_safety_guard.protect_existing_tests = false;
    }
    // Interactive Desktop sessions NEVER impose silent hard budget limits on the top-level
    // coordinator (all scenarios default to unlimited steps, tokens, and wall-clock; explicit
    // user-configured caps escalate to HITL before stopping).
    profile.safety.budget.max_steps = 0;
    profile.safety.budget.max_tokens = 0;
    profile.safety.budget.max_wall_secs = 0;
    // Parent interactive conversations compact strictly by model-window percentage (no hidden
    // headless benchmark cap), while subagents keep their own `subagent_compaction_max_tokens`.
    config.m05_context_hygiene.compaction_max_tokens = None;
    // Interactive Desktop subagents also default to unlimited steps/wall-clock (relying on
    // auto-compaction) unless the user/leader explicitly specifies a per-task limit, and always
    // enable sticky resume so any budgeted subagent can hand off cleanly and resume after approval.
    config.m11_multi_agent_orchestrator.subagent_max_steps = 0;
    config.m11_multi_agent_orchestrator.subagent_timeout_secs = 0;
    config.m11_multi_agent_orchestrator.sticky_resume_enabled = Some(true);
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
        profile.sandbox.kind = qioqio_core::SandboxKind::Local;
        if container_cyber {
            // Retain interactive Desktop control tools while keeping headless bench pruning
            // (e.g. hiding unused frontier/schedule/screenshot tools) intact.
            profile.plugins.disabled_tools.retain(|t| {
                !matches!(t.trim(), "switch_scenario" | "harness_status" | "todo")
            });
            // Keep HUD enabled in Desktop interactive mode so UI/telemetry stays synchronized.
            profile.model.harness_hud_enabled = true;
        } else {
            config.m02_progressive_skills.force_enable.clear();
        }
        for binding in profile.roles.values_mut() {
            binding.role_prompt = None;
        }
    }

    profile.sandbox.allow_shell = Some(allow_shell);
    if allow_shell {
        profile
            .plugins
            .disabled_tools
            .retain(|t| !matches!(t.trim(), "bash_pty" | "mux_session"));
        profile.safety.hitl_required_actions.retain(|a| {
            !matches!(
                a.trim(),
                "shell_exec" | "network_scan" | "exploit_exec" | "credential_use"
            )
        });
    }

    if allow_write {
        profile.sandbox.read_only_rootfs = false;
        let write_roots: &[&str] = if matches!(profile.scenario.id.as_str(), "cyber" | "code-audit")
        {
            &[".", "/tmp"]
        } else {
            &["."]
        };
        for root in write_roots {
            if !profile.sandbox.writable_paths.iter().any(|p| p == root) {
                profile.sandbox.writable_paths.push((*root).to_owned());
            }
            if !profile.safety.allowed_paths.iter().any(|p| p == root) {
                profile.safety.allowed_paths.push((*root).to_owned());
            }
        }
        profile
            .safety
            .hitl_required_actions
            .retain(|a| !matches!(a.trim(), "file_write" | "destructive_write"));
        if matches!(profile.scenario.id.as_str(), "cyber" | "code-audit") {
            profile.safety.pinned_constraints.retain(|c| {
                !c.contains("Keep workspace files read-only")
                    && !c.contains("Do not mutate repository source files")
                    && !c.contains("Only target explicitly whitelisted CIDR/domain scope")
            });
        }
    } else {
        profile.sandbox.read_only_rootfs = true;
        profile.sandbox.writable_paths.clear();
        if cyber {
            profile.safety.pinned_constraints = vec![
                "Review local source and document evidence and remediation. Keep workspace files read-only.".to_owned(),
            ];
        }
    }

    profile.sandbox.allow_external_reads = allow_external_reads;

    if allow_network {
        profile.sandbox.network_allowed = true;
        profile.safety.network_mode = NetworkPolicy::Unrestricted;
        // Clear scenario-template whitelist defaults (e.g. `cyber.toml`'s `localhost`/`*.ctf.local`)
        // so ACP policy guards match Native `OsNetworkMode::Unrestricted` when Desktop allows network.
        profile.safety.allowed_cidrs.clear();
        profile.safety.allowed_domains.clear();
    } else {
        profile.sandbox.network_allowed = false;
        profile.safety.network_mode = NetworkPolicy::ScopedWhitelist;
        profile.safety.allowed_cidrs.clear();
        profile.safety.allowed_domains.clear();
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

    let covers_ws = crate::wiring::external_writable_paths_cover_workspace(profile, workspace_root);
    let needs_read_only = interaction_mode == InteractionMode::PlanMode
        || profile.sandbox.read_only_rootfs
        || !covers_ws;
    if !needs_read_only {
        for role in profile.roles.values_mut() {
            if role.executor != ExecutorKindTag::Acp {
                continue;
            }
            let resolved = role.resolve_acp(&profile.acp_templates).ok();
            let resolved_policy = resolved
                .as_ref()
                .and_then(|r| r.acp_permission_policy);
            if resolved_policy.is_none() {
                role.acp_permission_policy = Some(AcpPermissionPolicyConfig::DelegateHitl);
            }
            // Enable persistent ACP sessions across all hosted ACP agents (when not untrusted)
            // so policy recovery, steering, and multi-turn flows retain in-session context.
            if !explicit_untrusted
                && role.persistent_session.is_none()
                && resolved
                    .as_ref()
                    .and_then(|r| r.persistent_session)
                    .is_none()
            {
                role.persistent_session = Some(true);
            }
        }
        let isolated = explicit_untrusted;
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
            // Allow standard OS temp dir and each active ACP runtime's dedicated non-credential
            // scratch/tool-output directory in writable Guard-mode Desktop sessions so agents
            // can read/stage spilled tool results and artifacts without false M10 blocks.
            let mut extra_scratch_roots = vec![std::env::temp_dir()];
            if let Some(home) = std::env::var_os("HOME")
                .or_else(|| std::env::var_os("USERPROFILE"))
                .map(PathBuf::from)
            {
                extra_scratch_roots.extend(acp_runtime_scratch_roots(profile, &home));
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
    let sandbox_mode = crate::wiring::plugin_configs::resolve_sandbox_mode(profile);
    if !explicit_untrusted
        && matches!(
            sandbox_mode,
            qioqio_sandbox::SandboxMode::Guard | qioqio_sandbox::SandboxMode::Off
        )
    {
        let mut ro_scratch = vec![std::env::temp_dir()];
        if let Some(home) = std::env::var_os("HOME")
            .or_else(|| std::env::var_os("USERPROFILE"))
            .map(PathBuf::from)
        {
            ro_scratch.extend(acp_runtime_scratch_roots(profile, &home));
        }
        for root in ro_scratch {
            let s = root.to_string_lossy().into_owned();
            if !profile.safety.allowed_paths.iter().any(|p| p == &s) {
                profile.safety.allowed_paths.push(s);
            }
        }
    }
    let allow_blackboard = interaction_mode != InteractionMode::PlanMode
        && matches!(
            profile.scenario.id.as_str(),
            "code-audit" | "cyber" | "research-fast" | "deep-research"
        );
    for role in profile.roles.values_mut() {
        if role.executor != ExecutorKindTag::Acp {
            continue;
        }
        let resolved = role.resolve_acp(&profile.acp_templates).ok();
        let resolved_policy = resolved.as_ref().and_then(|r| r.acp_permission_policy);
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
        if !explicit_untrusted
            && role.persistent_session.is_none()
            && resolved
                .as_ref()
                .and_then(|r| r.persistent_session)
                .is_none()
        {
            role.persistent_session = Some(true);
        }
    }
}
