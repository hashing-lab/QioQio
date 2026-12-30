//! Single-binary entrypoint for `qioqio-harness`.

use std::process::ExitCode;

use clap::Parser;
use qioqio_cli::commands::{self, Cli, Commands, EvalOutputFormat};
use qioqio_cli::interactive::SharedLogSink;
use qioqio_cli::wiring;
use qioqio_core::RunTermination;
use tracing_subscriber::EnvFilter;

fn init_tracing() -> SharedLogSink {
    let filter = EnvFilter::try_from_env("QIOQIO_LOG")
        .or_else(|_| EnvFilter::try_from_default_env())
        .unwrap_or_else(|_| EnvFilter::new("warn"));

    let log_sink = SharedLogSink::default();

    // Diagnostics default to stderr so --json stdout and bb-mcp stdio framing stay clean,
    // while `chat --ui tui` can temporarily redirect logs to <session_dir>/session.log.
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(log_sink.clone())
        .with_ansi(std::io::IsTerminal::is_terminal(&std::io::stderr()))
        .with_target(false)
        .try_init();

    log_sink
}

fn read_piped_stdin_if_requested(prompt: &str, positional: Option<&str>) -> Option<String> {
    let explicit_dash =
        prompt.trim() == "-" || positional.map(str::trim) == Some("-");
    let missing_prompt =
        prompt.trim().is_empty() && positional.map(str::trim).unwrap_or("").is_empty();
    if explicit_dash || (missing_prompt && !std::io::IsTerminal::is_terminal(&std::io::stdin())) {
        use std::io::Read as _;
        let mut buf = String::new();
        let _ = std::io::stdin().read_to_string(&mut buf);
        Some(buf)
    } else {
        None
    }
}

async fn run_chat_or_print(
    args: commands::ChatArgs,
    log_sink: SharedLogSink,
) -> anyhow::Result<bool> {
    if !args.print {
        qioqio_cli::interactive::run_chat(args, log_sink).await?;
        return Ok(true);
    }
    let as_json = matches!(args.output_format, commands::PrintOutputFormat::Json);
    let mut set_overrides = Vec::new();
    if let Some(eff) = args.effort.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        set_overrides.push(format!("model.reasoning_effort=\"{eff}\""));
        set_overrides.push(format!("roles.worker.reasoning_effort=\"{eff}\""));
    }
    if let Some(exec_raw) = args.executor.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        let base = qioqio_profiles::ProfileConfig::default();
        if let Some((kind, tpl)) =
            qioqio_cli::interactive::settings::resolve_acp_executor_alias(exec_raw, &base)
        {
            match kind {
                qioqio_profiles::ExecutorKindTag::Native => {
                    set_overrides.push("roles.worker.executor=\"native\"".to_owned());
                }
                qioqio_profiles::ExecutorKindTag::Acp => {
                    set_overrides.push("roles.worker.executor=\"acp\"".to_owned());
                    if let Some(t) = tpl {
                        set_overrides.push(format!("roles.worker.acp_template=\"{t}\""));
                    }
                }
                qioqio_profiles::ExecutorKindTag::GenericCli => {}
            }
        } else {
            anyhow::bail!(
                "unknown --executor '{exec_raw}' (expected native, acp:claude_code, acp:codex, acp:antigravity, acp:zcode, acp:codebuddy, acp:pi_agent)"
            );
        }
    }
    let sandbox = if args.worktree && args.sandbox.is_none() {
        Some("git_worktree".to_owned())
    } else {
        args.sandbox
    };
    let mut run_args = commands::RunArgs {
        profile: args.profile,
        model_profile: args.model_profile,
        profile_overlays: args.profile_overlays,
        profiles_dir: args.profiles_dir,
        prompt: args.prompt.unwrap_or_default(),
        positional_prompt: args.positional_prompt,
        steering: Vec::new(),
        follow_ups: Vec::new(),
        workdir: args.workdir,
        mock_script: args.mock_script,
        disable_scaffolds: args.disable_scaffolds,
        session_dir: args.session_dir,
        resume: None,
        resume_at: None,
        model: args.model,
        provider: args.provider,
        context_window: args.context_window,
        compaction_trigger_pct: args.compaction_trigger_pct,
        compaction_token_threshold: args.compaction_token_threshold,
        sandbox,
        no_sandbox: args.no_sandbox,
        topology: None,
        max_steps: None,
        max_tokens: None,
        max_wall_secs: None,
        set_overrides,
        unset_overrides: Vec::new(),
        json: as_json,
        stream_json: matches!(args.output_format, commands::PrintOutputFormat::StreamJson),
        progress: false,
        no_progress: true,
        untrusted_repo: args.untrusted_repo,
        add_dirs: args.add_dirs,
        mcp_configs: Vec::new(),
        work_mode: args.work_mode,
        web_research: args.web_research,
        no_web_research: args.no_web_research,
    };
    let piped_stdin =
        read_piped_stdin_if_requested(&run_args.prompt, run_args.positional_prompt.as_deref());
    let mut resolved = run_args.resolve_effective_prompt(piped_stdin.as_deref())?;
    let resume_log = if let Some(ref resume_path) = args.resume {
        let rp = qioqio_cli::interactive::history::resolve_resume_paths(
            resume_path,
            run_args.session_dir.as_deref(),
            qioqio_profiles::BlackboardBackend::JsonlGit,
        )?;
        if run_args.session_dir.is_none() {
            run_args.session_dir = Some(rp.session_dir);
        }
        Some(rp.log_path)
    } else {
        run_args
            .session_dir
            .as_deref()
            .map(|d| d.join("events.jsonl"))
            .filter(|p| p.is_file())
    };
    if let Some(extra) = args
        .append_system_prompt
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        resolved = format!("{extra}\n\n{resolved}");
    }
    run_args.prompt = resolved;
    let outcome = if matches!(args.output_format, commands::PrintOutputFormat::StreamJson) {
        wiring::exec_run_stream_json_with_resume(run_args, resume_log).await?
    } else {
        let outcome = wiring::exec_run_with_resume(run_args, resume_log).await?;
        if as_json {
            println!("{}", serde_json::to_string_pretty(&outcome)?);
        } else {
            println!("{}", outcome.final_output);
        }
        outcome
    };
    Ok(outcome.verified && matches!(outcome.termination, RunTermination::Completed))
}

async fn dispatch(cli: Cli, log_sink: SharedLogSink) -> anyhow::Result<bool> {
    let resume_continue = cli.resume_continue;
    match cli.command {
        None => {
            return run_chat_or_print(cli.chat, log_sink).await;
        }
        Some(Commands::Setup(args)) => {
            qioqio_cli::interactive::onboarding::run_setup_cli(args).await?;
        }
        Some(Commands::Run(mut args)) => {
            if resume_continue
                && args.resume.is_none()
                && !(args.resume_at.is_some()
                    && args
                        .session_dir
                        .as_deref()
                        .is_some_and(|d| d.join("events.jsonl").is_file()))
            {
                anyhow::bail!("--resume-continue requires --resume <events.jsonl>");
            }
            if resume_continue
                && args.prompt.trim().is_empty()
                && args.positional_prompt.is_none()
            {
                args.prompt = String::new();
            } else {
                let piped_stdin =
                    read_piped_stdin_if_requested(&args.prompt, args.positional_prompt.as_deref());
                args.prompt = args.resolve_effective_prompt(piped_stdin.as_deref())?;
            }
            let as_json = args.json;
            let as_stream_json = args.stream_json;
            let outcome = if as_stream_json {
                let resume_log = args.resume.clone();
                wiring::exec_run_stream_json_with_resume_continue(*args, resume_log, resume_continue)
                    .await?
            } else {
                let outcome = if resume_continue {
                    let resume_log = args.resume.clone();
                    wiring::exec_run_with_resume_continue(*args, resume_log, true).await?
                } else {
                    wiring::exec_run(*args).await?
                };
                if as_json {
                    println!("{}", serde_json::to_string_pretty(&outcome)?);
                } else {
                    println!("{}", outcome.final_output);
                }
                outcome
            };
            if !outcome.verified || !matches!(outcome.termination, RunTermination::Completed) {
                eprintln!(
                    "run did not verify cleanly: verified={}, termination={:?}",
                    outcome.verified, outcome.termination
                );
                return Ok(false);
            }
        }
        Some(Commands::Chat(args)) => {
            return run_chat_or_print(*args, log_sink).await;
        }
        Some(Commands::Recommend(args)) => {
            let as_json = args.json;
            let val = wiring::exec_recommend(args).await?;
            if as_json {
                println!("{}", serde_json::to_string_pretty(&val)?);
            } else {
                println!(
                    "scenario={} topology={} sandbox={} safety={}",
                    val.get("scenario_profile")
                        .and_then(|v| v.as_str())
                        .unwrap_or("unknown"),
                    val.get("topology")
                        .and_then(|v| v.as_str())
                        .unwrap_or("unknown"),
                    val.get("sandbox_kind")
                        .and_then(|v| v.as_str())
                        .unwrap_or("unknown"),
                    val.get("safety_level")
                        .and_then(|v| v.as_str())
                        .unwrap_or("unknown"),
                );
            }
        }
        Some(Commands::Replay(args)) => {
            let as_json = args.json;
            let show_stats = args.stats;
            let val = wiring::exec_replay(args).await?;
            if as_json {
                println!("{}", serde_json::to_string_pretty(&val)?);
            } else if show_stats {
                println!("{}", wiring::format_replay_stats_text(&val));
            } else {
                let count = val
                    .get("count")
                    .and_then(serde_json::Value::as_u64)
                    .unwrap_or(0);
                println!("Replayed {count} event(s).");
            }
        }
        Some(Commands::Tree(args)) => {
            let as_json = args.json;
            let show_steps = args.steps;
            let val = wiring::exec_tree(args).await?;
            if as_json {
                println!("{}", serde_json::to_string_pretty(&val)?);
            } else {
                let head = val
                    .get("head")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or("<none>");
                println!("head={head}");
                if show_steps
                    && let Some(cps) = val.get("checkpoints").and_then(serde_json::Value::as_array)
                {
                    for cp in cps {
                        let step = cp.get("step").and_then(serde_json::Value::as_u64).unwrap_or(0);
                        let eid = cp.get("event_id").and_then(serde_json::Value::as_str).unwrap_or("");
                        let tc = cp.get("tool_count").and_then(serde_json::Value::as_u64).unwrap_or(0);
                        let summary = cp.get("summary").and_then(serde_json::Value::as_str).unwrap_or("");
                        println!("step:{step:<4} {eid} tools={tc} {summary}");
                    }
                }
            }
        }
        Some(Commands::Compact(args)) => {
            let as_json = args.json;
            let out = wiring::exec_compact(*args).await?;
            if as_json {
                println!("{}", serde_json::to_string_pretty(&out)?);
            } else if out.compacted {
                println!(
                    "Compacted context {} -> {} messages (est. {} -> {} tokens, checkpoint={}).",
                    out.before_messages,
                    out.after_messages,
                    out.before_estimated_tokens,
                    out.after_estimated_tokens,
                    out.checkpoint_event_id.as_deref().unwrap_or("<none>")
                );
            } else {
                println!(
                    "{}",
                    out.reason
                        .as_deref()
                        .unwrap_or("Nothing to compact.")
                );
            }
        }
        Some(Commands::Agents(args)) => {
            let _as_json = args.json;
            let val = wiring::exec_agents(args).await?;
            println!("{}", serde_json::to_string_pretty(&val)?);
        }
        Some(Commands::Bb(args)) => {
            let is_validate = matches!(&args.op, commands::BbSubcommand::Validate(_));
            let _as_json = match &args.op {
                commands::BbSubcommand::Read(a) => a.json,
                commands::BbSubcommand::Write(a) => a.json,
                commands::BbSubcommand::Claim(a) => a.json,
                commands::BbSubcommand::Release(a) => a.json,
                commands::BbSubcommand::List(a) => a.json,
                commands::BbSubcommand::Validate(a) => a.json,
            };
            let val = wiring::exec_bb(args).await?;
            println!("{}", serde_json::to_string_pretty(&val)?);
            if is_validate
                && val.get("valid").and_then(serde_json::Value::as_bool) == Some(false)
            {
                return Ok(false);
            }
        }
        Some(Commands::BbMcp(args)) => {
            wiring::exec_bb_mcp(args).await?;
        }
        Some(Commands::HarnessMcp(args)) => {
            wiring::exec_harness_mcp(args).await?;
        }
        Some(Commands::Fact(args)) => {
            let val = wiring::exec_fact(*args).await?;
            println!("{}", serde_json::to_string_pretty(&val)?);
        }
        Some(Commands::FactMcp(args)) => {
            wiring::exec_fact_mcp(args).await?;
        }
        Some(Commands::Redteam(args)) => {
            let as_json = match &args.command {
                commands::RedteamSubcommand::Run(r) => r.json,
                commands::RedteamSubcommand::Convert(c) => c.json,
                commands::RedteamSubcommand::Score(s) => s.json,
                commands::RedteamSubcommand::List(l) => l.json,
            };
            let val = wiring::exec_redteam(args).await?;
            if as_json {
                println!("{}", serde_json::to_string_pretty(&val)?);
            } else {
                println!("{}", wiring::format_redteam_cli_text(&val));
            }
        }
        Some(Commands::PyritMcp(args)) => {
            wiring::exec_pyrit_mcp(*args).await?;
        }
        Some(Commands::Asset(args)) => {
            let val = wiring::exec_asset(*args).await?;
            println!("{}", serde_json::to_string_pretty(&val)?);
        }
        Some(Commands::Eval(args)) => {
            let effective_format = args.effective_output_format();
            let as_json = args.json || matches!(effective_format, EvalOutputFormat::Json);
            let explicit_md = matches!(effective_format, EvalOutputFormat::Markdown) && !args.json;
            let (val, md) = wiring::exec_eval(args).await?;
            if explicit_md {
                print!("{md}");
            } else if as_json {
                println!("{}", serde_json::to_string_pretty(&val)?);
            } else {
                print!("{md}");
            }
        }
        Some(Commands::Daemon(args)) => {
            wiring::exec_daemon(*args).await?;
        }
        Some(Commands::Attach(args)) => {
            wiring::exec_attach(*args, log_sink).await?;
        }
        Some(Commands::Remote(args)) => {
            wiring::exec_remote(args).await?;
        }
        Some(Commands::Curate(args)) => {
            wiring::curate_cmd::exec_curate(args)?;
        }
        Some(Commands::Reflect(args)) => {
            wiring::reflect_cmd::exec_reflect(args).await?;
        }
        Some(Commands::Review(args)) => {
            let as_json = args.json;
            let custom = match args.prompt.as_deref() {
                Some("-") => {
                    use std::io::Read as _;
                    let mut buf = String::new();
                    std::io::stdin().read_to_string(&mut buf)?;
                    let trimmed = buf.trim().to_owned();
                    (!trimmed.is_empty()).then_some(trimmed)
                }
                other => other.map(|s| s.trim().to_owned()).filter(|s| !s.is_empty()),
            };
            let target = if let Some(sha) = args.commit {
                qioqio_cli::interactive::review::ReviewTarget::Commit(sha)
            } else if let Some(base) = args.base {
                qioqio_cli::interactive::review::ReviewTarget::BaseRef(base)
            } else {
                qioqio_cli::interactive::review::ReviewTarget::Uncommitted
            };
            let built = qioqio_cli::interactive::review::build_review_prompt(
                &args.workdir,
                &qioqio_cli::interactive::review::ReviewRequest {
                    target,
                    custom_instructions: custom,
                },
            )?;
            let run_args = commands::RunArgs {
                profile: args.profile,
                model_profile: args.model_profile,
                profile_overlays: args.profile_overlays,
                profiles_dir: args.profiles_dir,
                prompt: built.prompt,
                positional_prompt: None,
                steering: Vec::new(),
                follow_ups: Vec::new(),
                workdir: args.workdir,
                mock_script: args.mock_script,
                disable_scaffolds: false,
                session_dir: None,
                resume: None,
                resume_at: None,
                model: args.model,
                provider: args.provider,
                context_window: None,
                compaction_trigger_pct: None,
                compaction_token_threshold: None,
                sandbox: None,
                no_sandbox: false,
                topology: None,
                max_steps: None,
                max_tokens: None,
                max_wall_secs: None,
                set_overrides: Vec::new(),
                unset_overrides: Vec::new(),
                json: as_json,
                stream_json: false,
                progress: false,
                no_progress: as_json,
                untrusted_repo: args.untrusted_repo,
                add_dirs: Vec::new(),
                mcp_configs: Vec::new(),
                work_mode: commands::WorkModeArg::Act,
                web_research: false,
                no_web_research: false,
            };
            let outcome = wiring::exec_run(run_args).await?;
            if as_json {
                println!("{}", serde_json::to_string_pretty(&outcome)?);
            } else {
                println!("{}", outcome.final_output);
            }
            if !outcome.verified || !matches!(outcome.termination, RunTermination::Completed) {
                return Ok(false);
            }
        }
        Some(Commands::Resume(args)) => {
            let workdir = std::fs::canonicalize(&args.workdir).unwrap_or(args.workdir);
            let qioqio_home = Some(qioqio_profiles::QioqioHome::resolve(None));
            let target_dir = if args.last || args.session.is_none() {
                qioqio_cli::interactive::session_ops::resolve_latest_session(
                    &workdir,
                    qioqio_home.as_deref(),
                )?
                .dir
            } else {
                let dummy = workdir.join(".qioqio").join("sessions").join("__none__");
                qioqio_cli::interactive::session_ops::resolve_resume_target_with_home(
                    &workdir,
                    &dummy,
                    qioqio_home.as_deref(),
                    args.session.as_deref().unwrap_or("last"),
                    qioqio_cli::i18n::Locale::EnUs,
                )?
            };
            let chat_args = commands::ChatArgs {
                profile: args.profile.unwrap_or_else(|| "minimal".to_owned()),
                model_profile: None,
                profile_overlays: Vec::new(),
                profiles_dir: None,
                workdir,
                session_dir: None,
                resume: Some(target_dir),
                ui: args.ui,
                prompt: args.prompt,
                positional_prompt: None,
                mock_script: args.mock_script,
                disable_scaffolds: false,
                model: args.model,
                provider: args.provider,
                context_window: None,
                compaction_trigger_pct: None,
                compaction_token_threshold: None,
                sandbox: None,
                no_sandbox: false,
                untrusted_repo: false,
                add_dirs: Vec::new(),
                continue_last: false,
                fork_session: false,
                print: false,
                output_format: commands::PrintOutputFormat::Text,
                name: None,
                effort: None,
                worktree: false,
                append_system_prompt: None,
                executor: None,
                work_mode: commands::WorkModeArg::Act,
                web_research: false,
                no_web_research: false,
            };
            qioqio_cli::interactive::run_chat(chat_args, log_sink).await?;
        }
        Some(Commands::Fork(args)) => {
            let workdir = std::fs::canonicalize(&args.workdir).unwrap_or(args.workdir);
            let qioqio_home = Some(qioqio_profiles::QioqioHome::resolve(None));
            let src_dir = if args.last || args.session.is_none() {
                qioqio_cli::interactive::session_ops::resolve_latest_session(
                    &workdir,
                    qioqio_home.as_deref(),
                )?
                .dir
            } else {
                let dummy = workdir.join(".qioqio").join("sessions").join("__none__");
                qioqio_cli::interactive::session_ops::resolve_resume_target_with_home(
                    &workdir,
                    &dummy,
                    qioqio_home.as_deref(),
                    args.session.as_deref().unwrap_or("last"),
                    qioqio_cli::i18n::Locale::EnUs,
                )?
            };
            let forked = qioqio_cli::interactive::session_ops::fork_session_dir(
                &src_dir,
                &workdir,
                args.name.as_deref(),
            )?;
            eprintln!(
                "Forked session '{}' from '{}'.",
                forked.id, forked.parent_id
            );
            let chat_args = commands::ChatArgs {
                profile: args.profile.unwrap_or_else(|| "minimal".to_owned()),
                model_profile: None,
                profile_overlays: Vec::new(),
                profiles_dir: None,
                workdir,
                session_dir: None,
                resume: Some(forked.dir),
                ui: args.ui,
                prompt: args.prompt,
                positional_prompt: None,
                mock_script: args.mock_script,
                disable_scaffolds: false,
                model: args.model,
                provider: args.provider,
                context_window: None,
                compaction_trigger_pct: None,
                compaction_token_threshold: None,
                sandbox: None,
                no_sandbox: false,
                untrusted_repo: false,
                add_dirs: Vec::new(),
                continue_last: false,
                fork_session: false,
                print: false,
                output_format: commands::PrintOutputFormat::Text,
                name: None,
                effort: None,
                worktree: false,
                append_system_prompt: None,
                executor: None,
                work_mode: commands::WorkModeArg::Act,
                web_research: false,
                no_web_research: false,
            };
            qioqio_cli::interactive::run_chat(chat_args, log_sink).await?;
        }
        Some(Commands::Sessions(args)) => {
            let qioqio_home = Some(qioqio_profiles::QioqioHome::resolve(None));
            match args.op {
                commands::SessionsSubcommand::List { workdir, all, json } => {
                    let wd = std::fs::canonicalize(&workdir).unwrap_or(workdir);
                    let dummy = wd.join(".qioqio").join("sessions").join("__none__");
                    let sessions =
                        qioqio_cli::interactive::session_ops::discover_sessions_with_home(
                            &wd,
                            &dummy,
                            qioqio_home.as_deref(),
                        );
                    if json {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(
                                &qioqio_cli::interactive::session_manage::sessions_to_json(
                                    &sessions, all
                                )
                            )?
                        );
                    } else {
                        println!(
                            "{}",
                            qioqio_cli::interactive::session_manage::format_sessions_table(
                                &sessions, all
                            )
                        );
                    }
                }
                commands::SessionsSubcommand::Rename {
                    session,
                    title,
                    workdir,
                } => {
                    let wd = std::fs::canonicalize(&workdir).unwrap_or(workdir);
                    let dummy = wd.join(".qioqio").join("sessions").join("__none__");
                    let dir = qioqio_cli::interactive::session_ops::resolve_resume_target_with_home(
                        &wd,
                        &dummy,
                        qioqio_home.as_deref(),
                        &session,
                        qioqio_cli::i18n::Locale::EnUs,
                    )?;
                    let meta =
                        qioqio_cli::interactive::session_manage::rename_session(&dir, &title)?;
                    println!(
                        "Renamed '{}' -> \"{}\"",
                        dir.file_name().and_then(|n| n.to_str()).unwrap_or(&session),
                        meta.title.unwrap_or(title)
                    );
                }
                commands::SessionsSubcommand::Archive { session, workdir } => {
                    let wd = std::fs::canonicalize(&workdir).unwrap_or(workdir);
                    let dummy = wd.join(".qioqio").join("sessions").join("__none__");
                    let dir = qioqio_cli::interactive::session_ops::resolve_resume_target_with_home(
                        &wd,
                        &dummy,
                        qioqio_home.as_deref(),
                        &session,
                        qioqio_cli::i18n::Locale::EnUs,
                    )?;
                    qioqio_cli::interactive::session_manage::set_session_archived(&dir, true)?;
                    println!(
                        "Archived session '{}'.",
                        dir.file_name().and_then(|n| n.to_str()).unwrap_or(&session)
                    );
                }
                commands::SessionsSubcommand::Unarchive { session, workdir } => {
                    let wd = std::fs::canonicalize(&workdir).unwrap_or(workdir);
                    let dummy = wd.join(".qioqio").join("sessions").join("__none__");
                    let dir = qioqio_cli::interactive::session_ops::resolve_resume_target_with_home(
                        &wd,
                        &dummy,
                        qioqio_home.as_deref(),
                        &session,
                        qioqio_cli::i18n::Locale::EnUs,
                    )?;
                    qioqio_cli::interactive::session_manage::set_session_archived(&dir, false)?;
                    println!(
                        "Unarchived session '{}'.",
                        dir.file_name().and_then(|n| n.to_str()).unwrap_or(&session)
                    );
                }
                commands::SessionsSubcommand::Delete { session, workdir } => {
                    let wd = std::fs::canonicalize(&workdir).unwrap_or(workdir);
                    let dummy = wd.join(".qioqio").join("sessions").join("__none__");
                    let dir = qioqio_cli::interactive::session_ops::resolve_resume_target_with_home(
                        &wd,
                        &dummy,
                        qioqio_home.as_deref(),
                        &session,
                        qioqio_cli::i18n::Locale::EnUs,
                    )?;
                    qioqio_cli::interactive::session_manage::delete_session_dir(&dir)?;
                    println!(
                        "Deleted session '{}'.",
                        dir.file_name().and_then(|n| n.to_str()).unwrap_or(&session)
                    );
                }
            }
        }
        Some(Commands::Doctor(args)) => {
            let qioqio_home = qioqio_profiles::QioqioHome::resolve(None);
            let _ = &args.workdir;
            let profiles_dir = wiring::profile::resolve_profiles_dir(None);
            let profile = wiring::profile::load_effective_profile(
                &profiles_dir,
                None,
                Some(&args.profile),
                &[],
                None,
            )?;
            let env = qioqio_cli::auth::scanner::ScannerEnv::from_env();
            if args.json {
                // Task C4: structured unified v0.8 diagnostics (pure JSON on
                // stdout so callers can pipe it straight into a parser).
                let report =
                    qioqio_cli::interactive::doctor::gather_unified_doctor_report(&profile, &env);
                println!("{}", serde_json::to_string_pretty(&report)?);
            } else {
                let out = qioqio_cli::interactive::doctor::format_doctor_text(
                    qioqio_cli::i18n::Locale::EnUs,
                    &profile,
                    &qioqio_home,
                    &env,
                );
                println!("{out}");
                let report =
                    qioqio_cli::interactive::doctor::gather_unified_doctor_report(&profile, &env);
                println!();
                println!(
                    "{}",
                    qioqio_cli::interactive::doctor::render_unified_doctor_text(&report)
                );
            }
        }
        Some(Commands::Completion(args)) => {
            print!("{}", wiring::completion::generate_completion_script(args.shell));
        }
        Some(Commands::Auth(args)) => {
            qioqio_cli::auth::auth_cli::exec_auth(args)?;
        }
        Some(Commands::Schedule(args)) => {
            let as_json = args.json;
            let history_limit = match &args.op {
                commands::ScheduleSubcommand::History { limit, .. } => *limit,
                _ => 20,
            };
            let val = wiring::exec_schedule_cli(*args).await?;
            if as_json {
                println!("{}", serde_json::to_string_pretty(&val)?);
            } else {
                println!("{}", wiring::format_schedule_cli_text(&val, history_limit));
            }
        }
        Some(Commands::Mission(args)) => {
            let val = wiring::exec_mission(*args).await?;
            println!("{}", serde_json::to_string_pretty(&val)?);
        }
        Some(Commands::Worker(args)) => {
            let val = wiring::exec_worker(*args).await?;
            println!("{}", serde_json::to_string_pretty(&val)?);
        }
        Some(Commands::Skill(args)) => {
            let as_json = args.json;
            let val = wiring::exec_skill_cli(*args).await?;
            if as_json {
                println!("{}", serde_json::to_string_pretty(&val)?);
            } else {
                println!("{}", wiring::format_capabilities_cli_text(&val));
            }
        }
        Some(Commands::Mcp(args)) => {
            let as_json = args.json;
            let val = wiring::exec_mcp_cli(*args).await?;
            if as_json {
                println!("{}", serde_json::to_string_pretty(&val)?);
            } else {
                println!("{}", wiring::format_capabilities_cli_text(&val));
            }
        }
        Some(Commands::BuildInfo(args)) => {
            print_cli_build_info(args.json)?;
        }
    }
    Ok(true)
}

const CLI_SOURCE_FP: &str = env!("QIOQIO_CLI_SOURCE_FP");
const EXPECTED_DAEMON_SOURCE_FP: &str = env!("QIOQIO_EXPECTED_DAEMON_SOURCE_FP");
const CLI_BUILD_PROFILE: &str = env!("QIOQIO_BUILD_PROFILE");
const CLI_BUILD_TIMESTAMP: &str = env!("QIOQIO_BUILD_TIMESTAMP");
const CLI_GIT_SHA: &str = env!("QIOQIO_GIT_SHA");

fn print_cli_build_info(as_json: bool) -> anyhow::Result<()> {
    let exe_path = std::env::current_exe().ok();
    let binary_stamp = exe_path.as_deref().and_then(executable_file_stamp);
    let build_ts = CLI_BUILD_TIMESTAMP.parse::<u64>().unwrap_or(0);
    if as_json {
        let payload = serde_json::json!({
            "component": "cli",
            "version": env!("CARGO_PKG_VERSION"),
            "source_fingerprint": CLI_SOURCE_FP,
            "expected_daemon_source_fingerprint": EXPECTED_DAEMON_SOURCE_FP,
            "build_profile": CLI_BUILD_PROFILE,
            "build_timestamp": build_ts,
            "git_sha": CLI_GIT_SHA,
            "binary_path": exe_path.as_ref().map(|p| p.display().to_string()),
            "binary_stamp": binary_stamp,
            "binary_sha256": serde_json::Value::Null,
        });
        println!("{}", serde_json::to_string(&payload)?);
    } else {
        println!(
            "qioqio-harness {} (fp {}, expected-daemon-fp {}, profile {}, git {})",
            env!("CARGO_PKG_VERSION"),
            CLI_SOURCE_FP,
            EXPECTED_DAEMON_SOURCE_FP,
            CLI_BUILD_PROFILE,
            CLI_GIT_SHA,
        );
    }
    Ok(())
}

fn executable_file_stamp(path: &std::path::Path) -> Option<String> {
    let meta = std::fs::metadata(path).ok()?;
    let mtime_nanos = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        Some(format!(
            "u:{}:{}:{}:{}",
            meta.dev(),
            meta.ino(),
            meta.len(),
            mtime_nanos
        ))
    }
    #[cfg(not(unix))]
    {
        Some(format!("w:{}:{}", meta.len(), mtime_nanos))
    }
}

fn runtime_shutdown_timeout() -> std::time::Duration {
    let ms = std::env::var("QIOQIO_RUNTIME_SHUTDOWN_TIMEOUT_MS")
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .map(|v| v.clamp(50, 30_000))
        .unwrap_or(2_000);
    std::time::Duration::from_millis(ms)
}

async fn async_main() -> ExitCode {
    let log_sink = init_tracing();
    let cli = Cli::parse();
    match dispatch(cli, log_sink).await {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(err) => {
            eprintln!("error: {err:#}");
            ExitCode::FAILURE
        }
    }
}

fn main() -> ExitCode {
    let rt = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(err) => {
            eprintln!("error: failed to initialize async runtime: {err}");
            return ExitCode::FAILURE;
        }
    };
    let exit_code = rt.block_on(async_main());
    // Flush stdout/stderr before bounded runtime teardown so headless callers (`--json`,
    // `--stream-json`) always observe complete output prior to process exit.
    let _ = std::io::Write::flush(&mut std::io::stdout());
    let _ = std::io::Write::flush(&mut std::io::stderr());
    // Use bounded shutdown instead of `Runtime::drop` (`shutdown_forever`) so a wedged
    // third-party or cancelled blocking worker can never hang process exit indefinitely.
    rt.shutdown_timeout(runtime_shutdown_timeout());
    exit_code
}
