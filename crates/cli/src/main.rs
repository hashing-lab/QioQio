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
        .with_target(false)
        .try_init();

    log_sink
}

async fn dispatch(cli: Cli, log_sink: SharedLogSink) -> anyhow::Result<bool> {
    match cli.command {
        None => {
            qioqio_cli::interactive::run_chat(cli.chat, log_sink).await?;
        }
        Some(Commands::Setup(args)) => {
            qioqio_cli::interactive::onboarding::run_setup_cli(args).await?;
        }
        Some(Commands::Run(args)) => {
            let as_json = args.json;
            let outcome = wiring::exec_run(*args).await?;
            if as_json {
                println!("{}", serde_json::to_string_pretty(&outcome)?);
            } else {
                println!("{}", outcome.final_output);
            }
            if !outcome.verified || !matches!(outcome.termination, RunTermination::Completed) {
                eprintln!(
                    "run did not verify cleanly: verified={}, termination={:?}",
                    outcome.verified, outcome.termination
                );
                return Ok(false);
            }
        }
        Some(Commands::Chat(args)) => {
            qioqio_cli::interactive::run_chat(*args, log_sink).await?;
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
            let val = wiring::exec_tree(args).await?;
            if as_json {
                println!("{}", serde_json::to_string_pretty(&val)?);
            } else {
                let head = val
                    .get("head")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or("<none>");
                println!("head={head}");
            }
        }
        Some(Commands::Agents(args)) => {
            let _as_json = args.json;
            let val = wiring::exec_agents(args).await?;
            println!("{}", serde_json::to_string_pretty(&val)?);
        }
        Some(Commands::Bb(args)) => {
            let _as_json = match &args.op {
                commands::BbSubcommand::Read(a) => a.json,
                commands::BbSubcommand::Write(a) => a.json,
                commands::BbSubcommand::Claim(a) => a.json,
                commands::BbSubcommand::Release(a) => a.json,
                commands::BbSubcommand::List(a) => a.json,
            };
            let val = wiring::exec_bb(args).await?;
            println!("{}", serde_json::to_string_pretty(&val)?);
        }
        Some(Commands::BbMcp(args)) => {
            wiring::exec_bb_mcp(args).await?;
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
        Some(Commands::Curate(args)) => {
            wiring::curate_cmd::exec_curate(args)?;
        }
    }
    Ok(true)
}

#[tokio::main]
async fn main() -> ExitCode {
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
