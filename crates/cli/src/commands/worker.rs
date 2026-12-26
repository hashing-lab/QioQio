use std::path::PathBuf;

use clap::{Args, Subcommand};

#[derive(Debug, Args)]
pub struct WorkerArgs {
    /// Cloud Web Worker data directory (defaults to QIOQIO_CLOUD_WORKER_DATA_DIR or $QIOQIO_HOME/cloud-workers)
    #[arg(long = "data-dir", global = true, env = "QIOQIO_CLOUD_WORKER_DATA_DIR")]
    pub data_dir: Option<PathBuf>,

    /// Remote or local Cloud Web Worker Broker URL (defaults to http://127.0.0.1:18086)
    #[arg(long = "broker-url", global = true, env = "QIOQIO_CLOUD_WORKER_URL")]
    pub broker_url: Option<String>,

    /// Admin Bearer token for remote Broker HTTP API
    #[arg(long = "admin-token", global = true, env = "QIOQIO_CLOUD_WORKER_ADMIN_TOKEN")]
    pub admin_token: Option<String>,

    /// Emit machine-readable JSON output
    #[arg(long, global = true)]
    pub json: bool,

    #[command(subcommand)]
    pub command: WorkerCommand,
}

#[derive(Debug, Subcommand)]
pub enum WorkerCommand {
    /// Register a new Cloud Web Worker and print its one-time bearer token and MCP endpoints
    Add {
        worker_id: String,
        #[arg(long)]
        name: Option<String>,
        #[arg(long, value_delimiter = ',')]
        tags: Vec<String>,
        #[arg(long = "wakeup-url")]
        wakeup_url: Option<String>,
        #[arg(long = "wakeup-prompt")]
        wakeup_prompt: Option<String>,
        #[arg(long = "input-selector")]
        input_selector: Option<String>,
        #[arg(long = "submit-selector")]
        submit_selector: Option<String>,
        #[arg(long = "allow-path-token")]
        allow_path_token: bool,
    },
    /// List registered Cloud Web Workers
    List,
    /// Revoke a Cloud Web Worker token immediately
    Revoke {
        worker_id: String,
    },
    /// Rotate a Cloud Web Worker bearer token and return the new one-time token
    #[command(name = "rotate-token")]
    RotateToken {
        worker_id: String,
    },
    /// Enqueue an asynchronous task for a Cloud Web Worker
    Enqueue {
        #[arg(long, default_value = "")]
        title: String,
        #[arg(long, default_value = "research")]
        kind: String,
        #[arg(long)]
        prompt: String,
        #[arg(long)]
        worker: Option<String>,
        #[arg(long, value_delimiter = ',')]
        tags: Vec<String>,
        #[arg(long, default_value_t = 50)]
        priority: i32,
        #[arg(long = "attach")]
        attach: Vec<PathBuf>,
        #[arg(long)]
        wakeup: bool,
        #[arg(long = "on-complete-mission-json")]
        on_complete_mission_json: Option<String>,
    },
    /// Query Cloud Web Worker task status or list recent tasks
    Status {
        task_id: Option<String>,
        #[arg(long)]
        status: Option<String>,
    },
    /// Cancel a queued or leased Cloud Web Worker task
    Cancel {
        task_id: String,
    },
    /// Inspect or trigger a browser extension wakeup nudge for a registered worker
    Wakeup {
        worker_id: String,
    },
    /// Collect completed task results (wrapped as untrusted), verify SHA-256 artifacts, and optionally write to blackboard
    Collect {
        task_id: String,
        #[arg(long = "out-dir")]
        out_dir: Option<PathBuf>,
        #[arg(long = "write-blackboard")]
        write_blackboard: Option<PathBuf>,
    },
    /// Pull completed tasks & artifacts from a remote Cloud Web Worker Broker into local isolated storage
    Sync {
        #[arg(long = "out-dir")]
        out_dir: Option<PathBuf>,
        #[arg(long = "write-blackboard")]
        write_blackboard: Option<PathBuf>,
    },
    /// Serve the standalone Cloud Web Worker HTTP/MCP/Artifact broker (VPS or local mode)
    #[command(name = "broker-serve")]
    BrokerServe {
        #[arg(long, default_value = "127.0.0.1:18086")]
        bind: String,
        #[arg(long = "public-base-url")]
        public_base_url: Option<String>,
        #[arg(long = "missions-db")]
        missions_db: Option<PathBuf>,
    },
    /// Export the qioqio-worker SKILL.md template (optionally customized for a registered worker_id)
    #[command(name = "export-skill")]
    ExportSkill {
        worker_id: Option<String>,
        #[arg(long = "public-base-url")]
        public_base_url: Option<String>,
    },
}
