pub mod bang_exec;
pub mod clipboard_notify;
pub mod controller;
pub mod controller_runtime;
pub mod controller_settings;
pub mod controller_ux;
pub mod distill;
pub mod doctor;
pub mod file_picker;
pub mod history;
pub mod hitl;
pub mod hud;
pub mod interception;
pub mod log_sink;
pub mod onboarding;
pub mod palette;
pub mod palette_items;
pub mod palette_render;
pub mod paste_pill;
pub mod plain;
pub mod plain_io;
pub mod rewind;
pub mod session_ops;
pub mod settings;
pub mod settings_catalog;
pub mod settings_nl;
pub mod settings_persist;
pub mod slash;
pub mod tui;
pub mod tui_modal;
pub mod tui_palette;
pub mod tui_render;
pub mod tui_state;
pub mod tui_text;
pub mod turn_exec;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_controller;
#[cfg(test)]
mod tests_history;
#[cfg(test)]
mod tests_m2;
#[cfg(test)]
mod tests_m3;
#[cfg(test)]
mod tests_m4;
#[cfg(test)]
mod tests_m4_micro;
#[cfg(test)]
mod tests_m5;
#[cfg(test)]
mod tests_m5_distill;
#[cfg(test)]
mod tests_plain;
#[cfg(test)]
mod tests_tui;

use std::io::{self, IsTerminal};
use std::path::Path;
use std::sync::Arc;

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
        ChatUiMode::Plain => ResolvedUiMode::Plain,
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

/// Interactive `qioqio-harness chat` entrypoint dispatching to `ratatui` TUI or `rustyline` REPL.
pub async fn run_chat(args: ChatArgs, log_sink: SharedLogSink) -> anyhow::Result<()> {
    if !args.workdir.exists() || !args.workdir.is_dir() {
        anyhow::bail!(
            "chat workdir '{}' does not exist or is not a directory",
            args.workdir.display()
        );
    }

    let profiles_dir = crate::wiring::resolve_profiles_dir(args.profiles_dir.as_deref());
    let sandbox_override = args
        .sandbox
        .as_deref()
        .map(crate::wiring::parse_sandbox_kind_str)
        .transpose()?;
    let overrides = CliOverrides {
        model: args.model.clone(),
        provider: args.provider.clone(),
        sandbox: sandbox_override,
        disable_scaffolds: args.disable_scaffolds.then_some(true),
        ..CliOverrides::default()
    };
    let (loaded, has_overlays) = crate::wiring::load_effective_profile_5layer(
        &profiles_dir,
        &args.workdir,
        args.model_profile.as_deref(),
        Some(&args.profile),
        &args.profile_overlays,
        Some(&overrides),
    )?;
    let user_aux = loaded.user_aux;
    let mut profile = loaded.profile;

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

    let zero_config_default =
        args.profile == "software-dev" && args.profile_overlays.is_empty() && args.sandbox.is_none();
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
    if zero_config_default {
        cfg.run_stop_without_writes = false;
    }
    let initial_prompt = cfg.initial_prompt.clone();
    let (controller, event_rx, hitl_rx) =
        InteractiveSessionController::spawn_with_user_aux(cfg, user_aux).await?;

    match resolved_ui {
        ResolvedUiMode::Tui => {
            let log_path = controller.session_dir().join("session.log");
            let log_guard = log_sink.redirect_to_file(&log_path, 512)?;
            tracing::info!(
                session_id = %controller.session_id(),
                profile = %profile.scenario.id,
                "starting interactive TUI session"
            );
            let res = tui::run_tui_with_setup(
                controller.clone(),
                event_rx,
                hitl_rx,
                Arc::clone(log_guard.ring()),
                initial_prompt,
                should_auto_setup,
            )
            .await;
            let _ = controller.shutdown().await;
            tracing::info!(
                session_id = %controller.session_id(),
                "ended interactive TUI session"
            );
            drop(log_guard);
            res
        }
        ResolvedUiMode::Plain => {
            tracing::info!(
                session_id = %controller.session_id(),
                profile = %profile.scenario.id,
                "starting interactive plain REPL session"
            );
            let res = plain::run_plain_with_setup(
                controller.clone(),
                event_rx,
                hitl_rx,
                initial_prompt,
                should_auto_setup,
            )
            .await;
            let _ = controller.shutdown().await;
            tracing::info!(
                session_id = %controller.session_id(),
                "ended interactive plain REPL session"
            );
            res
        }
    }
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
