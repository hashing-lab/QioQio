use std::path::PathBuf;

use clap::{Args, Subcommand};

#[derive(Debug, Args)]
pub struct MissionArgs {
    /// Override Mission Queue SQLite database path (defaults to QIOQIO_MISSIONS_DB or $QIOQIO_HOME/missions.db)
    #[arg(long, global = true, env = "QIOQIO_MISSIONS_DB")]
    pub db_path: Option<PathBuf>,

    /// Emit machine-readable JSON output
    #[arg(long, global = true)]
    pub json: bool,

    #[command(subcommand)]
    pub command: MissionCommand,
}

#[derive(Debug, Subcommand)]
pub enum MissionCommand {
    /// Show Mission Queue summary, active units, resource locks, and budgets
    Status {
        #[arg(long = "mission-id")]
        mission_id: Option<String>,
        #[arg(long = "include-events")]
        include_events: bool,
    },
    /// Enqueue a new thread-bound Mission (or append a unit to an existing `--mission-id`) onto the SQLite WAL Mission Queue
    Add {
        /// Optional existing Mission ID to append a new work unit into
        #[arg(long = "mission-id")]
        mission_id: Option<String>,
        #[arg(long)]
        title: String,
        #[arg(long)]
        prompt: String,
        #[arg(long, default_value = "zero-day-audit")]
        profile: String,
        #[arg(long, default_value = ".")]
        workdir: PathBuf,
        #[arg(long = "max-slots", default_value_t = 2)]
        max_slots: usize,
        #[arg(long = "resource-lock")]
        resource_lock: Option<String>,
        #[arg(long)]
        vantage: Option<String>,
        #[arg(long, default_value_t = 50)]
        priority: i32,
        #[arg(long = "unit-token-budget", default_value_t = 0)]
        unit_token_budget: u64,
        #[arg(long = "unit-wall-budget-secs", default_value_t = 0)]
        unit_wall_budget_secs: u64,
        #[arg(long = "mission-token-budget", default_value_t = 0)]
        mission_token_budget: u64,
        #[arg(long = "mission-wall-budget-secs", default_value_t = 0)]
        mission_wall_budget_secs: u64,
    },
    /// Pause a Mission or specific unit (retains resource_lock unless --release-lock is set)
    Pause {
        #[arg(long = "mission-id")]
        mission_id: String,
        #[arg(long = "unit-id")]
        unit_id: Option<String>,
        #[arg(long = "release-lock")]
        release_lock: bool,
    },
    /// Resume a paused/suspended Mission or unit (optionally extending Mission budget)
    Resume {
        #[arg(long = "mission-id")]
        mission_id: String,
        #[arg(long = "unit-id")]
        unit_id: Option<String>,
        #[arg(long = "additional-tokens")]
        additional_tokens: Option<u64>,
        #[arg(long = "additional-wall-secs")]
        additional_wall_secs: Option<u64>,
    },
    /// Inject a steering directive onto a running or pending/suspended Mission unit
    Steer {
        #[arg(long = "mission-id")]
        mission_id: String,
        #[arg(long)]
        message: String,
        #[arg(long = "unit-id")]
        unit_id: Option<String>,
    },
}

#[cfg(test)]
mod tests {
    use clap::Parser;

    use crate::commands::fact::FactCommand;
    use crate::commands::worker::WorkerCommand;
    use crate::commands::{Cli, Commands};

    #[test]
    fn parses_m2_cli_commands_fact_curate_mission_worker_and_resume_continue() {
        let cli = Cli::try_parse_from([
            "qioqio-harness",
            "fact",
            "curate",
            "--session-id",
            "sess-1",
            "--dry-run",
            "--json",
        ])
        .unwrap();
        let Some(Commands::Fact(args)) = cli.command else {
            panic!("expected fact");
        };
        assert!(args.json);
        assert!(matches!(
            args.command,
            FactCommand::Curate {
                session_id: Some(ref s),
                dry_run: true,
            } if s == "sess-1"
        ));

        let cli = Cli::try_parse_from([
            "qioqio-harness",
            "mission",
            "add",
            "--title",
            "audit",
            "--prompt",
            "check auth",
            "--resource-lock",
            "repo:auth",
            "--json",
        ])
        .unwrap();
        let Some(Commands::Mission(args)) = cli.command else {
            panic!("expected mission");
        };
        assert!(args.json);
        assert!(matches!(args.command, super::MissionCommand::Add { .. }));

        for argv in [
            vec!["qioqio-harness", "worker", "list"],
            vec!["qioqio-harness", "worker", "add", "w1"],
            vec!["qioqio-harness", "worker", "revoke", "w1"],
            vec!["qioqio-harness", "worker", "rotate-token", "w1"],
            vec![
                "qioqio-harness",
                "worker",
                "enqueue",
                "--kind",
                "audit",
                "--prompt",
                "scan",
                "--worker",
                "w1",
            ],
            vec!["qioqio-harness", "worker", "status"],
            vec!["qioqio-harness", "worker", "cancel", "t1"],
            vec!["qioqio-harness", "worker", "wakeup", "w1"],
            vec![
                "qioqio-harness",
                "worker",
                "collect",
                "t1",
                "--out-dir",
                "/tmp/out",
            ],
            vec!["qioqio-harness", "worker", "sync", "--out-dir", "/tmp/in"],
            vec!["qioqio-harness", "worker", "broker-serve"],
            vec!["qioqio-harness", "worker", "export-skill", "w1"],
        ] {
            let parsed = Cli::try_parse_from(&argv).expect("worker subcommand should parse");
            assert!(matches!(parsed.command, Some(Commands::Worker(_))));
            if let Some(Commands::Worker(w)) = parsed.command {
                match w.command {
                    WorkerCommand::List
                    | WorkerCommand::Add { .. }
                    | WorkerCommand::Revoke { .. }
                    | WorkerCommand::RotateToken { .. }
                    | WorkerCommand::Enqueue { .. }
                    | WorkerCommand::Status { .. }
                    | WorkerCommand::Cancel { .. }
                    | WorkerCommand::Wakeup { .. }
                    | WorkerCommand::Collect { .. }
                    | WorkerCommand::Sync { .. }
                    | WorkerCommand::BrokerServe { .. }
                    | WorkerCommand::ExportSkill { .. } => {}
                }
            }
        }

        let cli = Cli::try_parse_from([
            "qioqio-harness",
            "run",
            "--resume",
            "/tmp/events.jsonl",
            "--resume-continue",
        ])
        .unwrap();
        assert!(cli.resume_continue);
        assert!(matches!(cli.command, Some(Commands::Run(_))));
    }
}
