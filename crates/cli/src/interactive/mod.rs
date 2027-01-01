pub mod add_dir;
pub mod backend_hook;
pub mod bang_exec;
pub mod clipboard_notify;
pub mod controller;
mod controller_actor;
pub mod controller_runtime;
pub mod controller_settings;
mod controller_spawn;
mod stream_preview;
mod stream_session;
pub mod controller_ux;
pub mod cost;
pub mod curate;
pub mod curate_ui;
pub mod distill;
pub mod distill_patch;
mod evolution_actor;
pub mod doctor;
pub mod file_picker;
pub mod git_diff;
pub mod history;
pub mod hitl;
mod hosted_session;
mod hosted_children;
pub(crate) mod hosted_state;
pub mod hud;
pub mod inspect_catalog;
pub mod interception;
mod limit_gate;
pub mod live_backend_hook;
pub mod log_sink;
pub mod memory_cmd;
pub mod memory_history;
pub mod mode_switch;
mod mode_switch_actor;
pub mod onboarding;
pub mod onboarding_options;
pub mod palette;
pub mod palette_items;
pub mod paste_pill;
pub mod plain;
pub mod plain_io;
pub mod plain_slash;
pub mod plan_lease;
pub mod review;
pub mod rewind;
mod room_host;
pub mod seed;
mod seed_parse;
pub mod session_manage;
pub mod session_ops;
pub mod session_repair;
pub mod settings;
pub mod settings_catalog;
pub mod settings_nl;
pub mod settings_output;
pub mod settings_persist;
pub mod skill_telemetry;
pub mod slash;
pub mod slash_pickers;
pub mod swarm_control;
pub mod todos;
pub mod turn_exec;
pub mod workspace_ops;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_controller;
#[cfg(test)]
mod tests_delta_r2;
#[cfg(test)]
mod tests_delta_r3;
#[cfg(test)]
mod tests_delta_r4;
#[cfg(test)]
mod tests_delta_r4_flows;
#[cfg(test)]
mod tests_delta_r5;
#[cfg(test)]
mod tests_delta_r6;
#[cfg(test)]
mod tests_delta_r6_swarm;
#[cfg(test)]
mod tests_history;
#[cfg(test)]
mod tests_m2;
#[cfg(test)]
mod tests_m4_micro;
#[cfg(test)]
mod tests_m5;
#[cfg(test)]
mod tests_pickers;
#[cfg(test)]
mod tests_m5_distill;
#[cfg(test)]
mod tests_plain;
#[cfg(test)]
mod tests_selfheal;
#[cfg(test)]
mod tests_sandbox;
#[cfg(test)]
mod tests_runtime_resilience;
#[cfg(test)]
mod tests_v061_hardening;
#[cfg(test)]
mod tests_v071_output_ceiling;
#[cfg(test)]
mod tests_m18_settings;

use std::io::{self, IsTerminal};
use std::path::Path;

use qioqio_profiles::CliOverrides;

use crate::commands::{ChatArgs, ChatUiMode};
pub use controller::{
    ControllerCommand, ControllerConfig, ControllerEvent, InteractiveSessionController,
    RunUiState, SessionMetrics, TranscriptEntry, TranscriptKind,
};
pub use hitl::{ChannelHitlApprover, HitlUiRequest};
pub use log_sink::{LogSinkGuard, LogSinkTarget, SharedLogSink, SharedLogWriter, strip_ansi_csi};
pub use slash::{SlashCommand, SlashOutcome, execute_slash_command, parse_slash_command};

/// Resolved concrete UI mode after inspecting terminal capabilities.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResolvedUiMode {
    Tui,
    Plain,
}

/// Resolves `--ui auto|tui|plain` using the current process's stdin/stdout TTY state.
pub fn resolve_ui_mode(mode: ChatUiMode) -> ResolvedUiMode {
    resolve_ui_mode_with(
        mode,
        io::stdin().is_terminal(),
        io::stdout().is_terminal(),
    )
}

/// Deterministic helper for resolving `--ui` from explicit TTY flags.
pub fn resolve_ui_mode_with(
    mode: ChatUiMode,
    stdin_is_tty: bool,
    stdout_is_tty: bool,
) -> ResolvedUiMode {
    match mode {
        ChatUiMode::Tui => ResolvedUiMode::Tui,
        ChatUiMode::Plain | ChatUiMode::DesktopStdio => ResolvedUiMode::Plain,
        ChatUiMode::Auto => {
            if stdin_is_tty && stdout_is_tty {
                ResolvedUiMode::Tui
            } else {
                ResolvedUiMode::Plain
            }
        }
    }
}

fn is_inside_git_repo(dir: &Path) -> bool {
    let start = std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    start.ancestors().any(|anc| anc.join(".git").exists())
}

fn is_no_config_env() -> bool {
    std::env::var("QIOQIO_NO_CONFIG")
        .ok()
        .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
}

/// Gate determining whether missing `$QIOQIO_HOME/config.toml` should auto-trigger `/setup`.
#[allow(clippy::too_many_arguments)]
pub fn should_auto_trigger_setup_with(
    has_config_file: bool,
    has_mock_script: bool,
    has_prompt: bool,
    has_resume: bool,
    is_offline: bool,
    no_config: bool,
    stdin_is_tty: bool,
    stdout_is_tty: bool,
) -> bool {
    !has_config_file
        && !has_mock_script
        && !has_prompt
        && !has_resume
        && !is_offline
        && !no_config
        && stdin_is_tty
        && stdout_is_tty
}

fn has_explicit_cli_profile_arg() -> bool {
    std::env::args_os().any(|arg| {
        let s = arg.to_string_lossy();
        s == "--profile" || s.starts_with("--profile=")
    })
}

/// Interactive `qioqio-harness chat` entrypoint dispatching to the `iocraft` inline streaming UI or `rustyline` REPL.
pub async fn run_chat(mut args: ChatArgs, log_sink: SharedLogSink) -> anyhow::Result<()> {
    if !args.workdir.exists() || !args.workdir.is_dir() {
        anyhow::bail!(
            "chat workdir '{}' does not exist or is not a directory",
            args.workdir.display()
        );
    }
    let qioqio_home_early = qioqio_profiles::QioqioHome::resolve(None);
    if args.worktree && args.sandbox.is_none() {
        args.sandbox = Some("git_worktree".to_owned());
    }
    if args.continue_last && args.resume.is_none() {
        let wd = std::fs::canonicalize(&args.workdir).unwrap_or_else(|_| args.workdir.clone());
        let latest = session_ops::resolve_latest_session(&wd, Some(&qioqio_home_early))?;
        args.resume = Some(latest.dir);
    }
    if args.fork_session
        && let Some(src) = args.resume.clone()
    {
        let wd = std::fs::canonicalize(&args.workdir).unwrap_or_else(|_| args.workdir.clone());
        let forked = session_ops::fork_session_dir(&src, &wd, args.name.as_deref())?;
        args.resume = Some(forked.dir);
    }

    let profiles_dir = crate::wiring::resolve_profiles_dir(args.profiles_dir.as_deref());
    let sandbox_override = args
        .sandbox
        .as_deref()
        .map(crate::wiring::parse_sandbox_kind_str)
        .transpose()?;
    let mut overrides = CliOverrides {
        model: args.model.clone(),
        provider: args.provider.clone(),
        context_window: args.context_window,
        compaction_trigger_pct: args.compaction_trigger_pct,
        compaction_token_threshold: args.compaction_token_threshold,
        sandbox: sandbox_override,
        disable_scaffolds: args.disable_scaffolds.then_some(true),
        ..CliOverrides::default()
    };
    if args.web_research {
        overrides.apply_expr("plugins.config.web_research.enabled=true")?;
    } else if args.no_web_research {
        overrides.apply_expr("plugins.config.web_research.enabled=false")?;
    }
    let explicit_profile = has_explicit_cli_profile_arg()
        || args.profile != "minimal"
        || (args.ui != ChatUiMode::DesktopStdio && !args.profile_overlays.is_empty());
    let preferred_scenario = if !explicit_profile {
        (!args.untrusted_repo)
            .then(|| mode_switch::read_project_default_scenario(&args.workdir))
            .flatten()
            .or_else(|| {
            (args.ui == ChatUiMode::DesktopStdio)
                .then(|| {
                    std::env::var("QIOQIO_HOSTED_DEFAULT_SCENARIO")
                        .ok()
                        .map(|s| qioqio_profiles::normalize_scenario_name(&s))
                        .filter(|s| qioqio_profiles::CANONICAL_SCENARIOS.contains(&s.as_str()))
                })
                .flatten()
        })
    } else {
        None
    };
    let effective_scenario = preferred_scenario.as_deref().unwrap_or(&args.profile);
    let startup_backing = if args.ui == ChatUiMode::DesktopStdio && effective_scenario == "cyber" {
        hosted_state::resolve_hosted_cyber_backing_profile(&profiles_dir)
    } else {
        effective_scenario.to_owned()
    };
    let load_scenario = |scenario: &str| match crate::wiring::profile::load_effective_profile_5layer_for_repo(
        &profiles_dir,
        &args.workdir,
        args.model_profile.as_deref(),
        Some(scenario),
        &args.profile_overlays,
        Some(&overrides),
        args.untrusted_repo,
    ) {
        Ok((loaded, has_ov)) => Ok((loaded.profile, loaded.user_aux, has_ov)),
        Err(err) if mode_switch::is_project_profile_corrupt(&args.workdir) => {
            tracing::warn!(
                error = %err,
                "ignoring corrupt .qioqio/profile.toml and falling back to base scenario profile"
            );
            let p = crate::wiring::load_effective_profile(
                &profiles_dir,
                args.model_profile.as_deref(),
                Some(scenario),
                &args.profile_overlays,
                Some(&overrides),
            )?;
            Ok((p, qioqio_profiles::UserAuxConfig::default(), !args.profile_overlays.is_empty()))
        }
        Err(err) => Err(err),
    };
    let (loaded_profile, user_aux, has_overlays) = load_scenario(&startup_backing)
        .or_else(|_| load_scenario(effective_scenario))?;
    let mut profile = loaded_profile;
    if args.ui == ChatUiMode::DesktopStdio && effective_scenario.starts_with("cyber") {
        profile.scenario.id = "cyber".to_owned();
    }
    let explicit_effort = if let Some(raw_effort) =
        args.effort.as_deref().map(str::trim).filter(|s| !s.is_empty())
    {
        let norm = match raw_effort.to_ascii_lowercase().as_str() {
            "low" => qioqio_core::ReasoningEffort::Low,
            "medium" | "med" => qioqio_core::ReasoningEffort::Medium,
            "high" => qioqio_core::ReasoningEffort::High,
            "xhigh" | "max" => qioqio_core::ReasoningEffort::Max,
            other => anyhow::bail!("invalid --effort '{other}'; expected low | medium | high | max"),
        };
        profile.model.reasoning_effort = Some(norm);
        for binding in profile.roles.values_mut() {
            binding.reasoning_effort = Some(norm);
        }
        let default_role = profile.scenario.default_role.clone();
        profile
            .roles
            .entry(default_role)
            .or_default()
            .reasoning_effort = Some(norm);
        Some(norm)
    } else {
        None
    };
    if let Some(extra_sys) = args
        .append_system_prompt
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        profile.safety.pinned_constraints.push(extra_sys.to_owned());
    }
    let explicit_model_arg = args
        .model
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    if let Some(exec_raw) = args
        .executor
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let Some((kind, tpl)) = settings::resolve_acp_executor_alias(exec_raw, &profile) else {
            anyhow::bail!(
                "unknown --executor '{exec_raw}' (expected native, acp:claude_code, acp:codex, acp:antigravity, acp:zcode, acp:codebuddy, acp:pi_agent)"
            );
        };
        let binding = profile
            .roles
            .entry("worker".to_owned())
            .or_default();
        binding.executor = kind;
        binding.acp_template = tpl;
        if kind == qioqio_core::ExecutorKindTag::Acp {
            if let Some(model) = explicit_model_arg.as_ref() {
                binding.model = Some(model.clone());
            }
            // Clear CORE_DEFAULTS_TOML's Native default ("medium") unless the user
            // explicitly passed `--effort`, so ACP agents keep their own default level.
            binding.reasoning_effort = explicit_effort;
        }
    }

    let effective_ui_arg = match (args.ui, user_aux.default_ui.as_deref()) {
        (ChatUiMode::Auto, Some(s)) if s.trim().eq_ignore_ascii_case("plain") => ChatUiMode::Plain,
        _ => args.ui,
    };
    let resolved_ui = resolve_ui_mode(effective_ui_arg);
    if resolved_ui == ResolvedUiMode::Tui
        && (!io::stdin().is_terminal() || !io::stdout().is_terminal())
    {
        anyhow::bail!(
            "--ui tui requires interactive stdin and stdout TTYs; use --ui plain or --ui auto"
        );
    }

    let qioqio_home = qioqio_profiles::QioqioHome::resolve(None);
    let locale = crate::i18n::detect_locale(user_aux.language.as_deref());
    let should_auto_setup = should_auto_trigger_setup_with(
        qioqio_profiles::QioqioHome::config_path(&qioqio_home).is_file(),
        args.mock_script.is_some(),
        args.prompt.is_some(),
        args.resume.is_some(),
        crate::wiring::is_offline_env(),
        is_no_config_env(),
        io::stdin().is_terminal(),
        io::stdout().is_terminal(),
    );

    crate::wiring::apply_env_profile_defaults(
        &mut profile,
        args.model_profile.is_some(),
        has_overlays,
        args.provider.is_some(),
        args.model.is_some(),
        args.sandbox.is_some(),
        args.mock_script.is_some() || crate::wiring::is_offline_env(),
    )?;
    crate::wiring::apply_env_context_overrides(
        &mut profile,
        args.context_window.is_some(),
        args.compaction_trigger_pct.is_some(),
        args.compaction_token_threshold.is_some(),
    )?;
    crate::wiring::apply_env_web_research_override(
        &mut profile,
        args.web_research || args.no_web_research,
    )?;

    let zero_config_default = preferred_scenario.is_none()
        && args.profile == "minimal"
        && args.profile_overlays.is_empty()
        && args.sandbox.is_none();
    if zero_config_default {
        if profile.sandbox.kind == qioqio_core::SandboxKind::GitWorktree
            && !is_inside_git_repo(&args.workdir)
        {
            profile.sandbox.kind = qioqio_core::SandboxKind::Local;
        }
        let default_swdev_cmds = [
            "cargo check --workspace".to_owned(),
            "cargo test --workspace".to_owned(),
        ];
        if !args.workdir.join("Cargo.toml").exists()
            && profile
                .plugins
                .config
                .m07_deterministic_verifier
                .stop_verify_commands
                == default_swdev_cmds
        {
            profile
                .plugins
                .config
                .m07_deterministic_verifier
                .stop_verify_commands
                .clear();
        }
    }

    let mut cfg = ControllerConfig::from_chat_args(&args, profile.clone());
    cfg.locale = locale;
    cfg.qioqio_home = Some(qioqio_home);
    // Interactive `chat` runs M07 stop verification only on turns that actually
    // modified files, never on pure Q&A / read-only turns.
    cfg.run_stop_without_writes = false;
    let initial_prompt = cfg.initial_prompt.clone();
    let spawn_opts = controller::ControllerSpawnOptions {
        user_aux: Some(user_aux),
        untrusted_repo: args.untrusted_repo,
        explicit_profile,
        add_dirs: args.add_dirs.clone(),
        ..controller::ControllerSpawnOptions::default()
    };
    if args.ui == ChatUiMode::DesktopStdio {
        let mut profiles = std::collections::BTreeMap::new();
        let cyber_backing = if explicit_profile && effective_scenario.starts_with("cyber") {
            effective_scenario.to_owned()
        } else {
            hosted_state::resolve_hosted_cyber_backing_profile(&profiles_dir)
        };
        for &scenario in qioqio_profiles::CANONICAL_SCENARIOS {
            let backing = if scenario == "cyber" {
                cyber_backing.as_str()
            } else {
                scenario
            };
            let (mut scenario_profile, _, _) =
                load_scenario(backing).or_else(|_| load_scenario(scenario))?;
            scenario_profile.scenario.id = scenario.to_owned();
            if let Some(eff) = explicit_effort {
                scenario_profile.model.reasoning_effort = Some(eff);
                for binding in scenario_profile.roles.values_mut() {
                    binding.reasoning_effort = Some(eff);
                }
                let default_role = scenario_profile.scenario.default_role.clone();
                scenario_profile
                    .roles
                    .entry(default_role)
                    .or_default()
                    .reasoning_effort = Some(eff);
            }
            profiles.insert(scenario.to_owned(), scenario_profile);
        }
        return hosted_session::serve(cfg, spawn_opts, profiles).await;
    }
    let (controller, event_rx, hitl_rx) =
        InteractiveSessionController::spawn_with_options(cfg, spawn_opts).await?;
    if let Some(title) = args.name.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        let _ = session_manage::rename_session(controller.session_dir(), title);
    }

    // Unified dispatch: interactive TTY mode runs the protocol-native `iocraft`
    // inline streaming frontend over `ui_core::UiController`; `--ui plain` and
    // non-TTY pipes use `PlainUiFrontend`.
    let mut _tui_log_guard: Option<LogSinkGuard> = None;
    let res = match resolved_ui {
        ResolvedUiMode::Tui => {
            let log_path = controller.session_dir().join("session.log");
            _tui_log_guard = Some(log_sink.redirect_to_file(&log_path, 512)?);
            tracing::info!(
                session_id = %controller.session_id(),
                profile = %profile.scenario.id,
                "starting interactive iocraft inline session"
            );
            let frontend = Box::new(crate::ui_iocraft::IocraftFrontend::new(
                args.workdir.clone(),
                locale,
                initial_prompt,
                should_auto_setup,
                None,
            ));
            crate::ui_core::run_headless_session(&controller, event_rx, hitl_rx, frontend).await
        }
        ResolvedUiMode::Plain => {
            tracing::info!(
                session_id = %controller.session_id(),
                profile = %profile.scenario.id,
                "starting interactive plain REPL session"
            );
            let frontend: Box<dyn crate::ui_core::UiFrontend> =
                Box::new(plain::PlainUiFrontend::new(
                    controller.clone(),
                    event_rx,
                    hitl_rx,
                    initial_prompt,
                    should_auto_setup,
                ));
            let (action_tx, protocol_event_rx, snapshot_rx) =
                crate::ui_core::frontend::detached_protocol_channels();
            let r = frontend.run(action_tx, protocol_event_rx, snapshot_rx).await;
            let _ = controller.shutdown().await;
            r
        }
    };
    match resolved_ui {
        ResolvedUiMode::Tui => {
            tracing::info!(
                session_id = %controller.session_id(),
                "ended interactive iocraft inline session"
            );
        }
        ResolvedUiMode::Plain => {
            tracing::info!(
                session_id = %controller.session_id(),
                "ended interactive plain REPL session"
            );
        }
    }
    res
}

#[cfg(test)]
mod mod_tests {
    use std::io::Write;
    use std::sync::atomic::{AtomicU64, Ordering};
    use tracing_subscriber::fmt::MakeWriter;

    use super::*;

    static LOG_TEST_SEQ: AtomicU64 = AtomicU64::new(1);

    #[test]
    fn resolve_ui_mode_with_handles_auto_and_explicit_modes() {
        assert_eq!(
            resolve_ui_mode_with(ChatUiMode::Auto, true, true),
            ResolvedUiMode::Tui
        );
        assert_eq!(
            resolve_ui_mode_with(ChatUiMode::Auto, true, false),
            ResolvedUiMode::Plain
        );
        assert_eq!(
            resolve_ui_mode_with(ChatUiMode::Auto, false, true),
            ResolvedUiMode::Plain
        );
        assert_eq!(
            resolve_ui_mode_with(ChatUiMode::Auto, false, false),
            ResolvedUiMode::Plain
        );
        assert_eq!(
            resolve_ui_mode_with(ChatUiMode::Tui, false, false),
            ResolvedUiMode::Tui
        );
        assert_eq!(
            resolve_ui_mode_with(ChatUiMode::Plain, true, true),
            ResolvedUiMode::Plain
        );
    }

    #[test]
    fn shared_log_sink_redirects_strips_ansi_and_restores_stderr_on_drop() {
        struct CleanDir(std::path::PathBuf);
        impl Drop for CleanDir {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }

        let seq = LOG_TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = CleanDir(std::env::temp_dir().join(format!(
            "qioqio_log_sink_{}_{seq}",
            std::process::id()
        )));
        std::fs::create_dir_all(&dir.0).expect("create temp dir");
        let log_path = dir.0.join("nested/session.log");

        let sink = SharedLogSink::default();
        assert!(sink.current_is_stderr());

        {
            let guard = sink
                .redirect_to_file(&log_path, 2)
                .expect("redirect log sink to file");
            assert!(!sink.current_is_stderr());

            {
                let mut w = sink.make_writer();
                w.write_all(b"\x1b[32mINFO\x1b[0m line one\n")
                    .expect("write line 1");
                w.write_all(b"\x1b[1;33mWARN\x1b[0m line two\n")
                    .expect("write line 2");
                w.write_all(b"\x1b[31mERR\x1b[0m line three")
                    .expect("write partial line 3");
                w.flush().expect("flush writer");
            }

            let file_contents = std::fs::read_to_string(&log_path).expect("read session.log");
            assert_eq!(
                file_contents,
                "INFO line one\nWARN line two\nERR line three"
            );
            assert!(!file_contents.contains('\x1b'));

            let ring_lines: Vec<String> = guard
                .ring()
                .lock()
                .expect("lock ring")
                .iter()
                .cloned()
                .collect();
            assert_eq!(ring_lines, vec!["WARN line two", "ERR line three"]);
        }

        assert!(sink.current_is_stderr(), "LogSinkGuard drop must restore Stderr");
    }
}
