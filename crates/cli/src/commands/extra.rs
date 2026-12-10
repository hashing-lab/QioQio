use std::path::PathBuf;

use clap::{Args, Subcommand, ValueEnum};

use super::ChatUiMode;

#[derive(Debug, Args)]
pub struct AttachArgs {
    /// Target session ID, local socket path, `ssh://user@host/session`, or `ws://|wss://host:port`
    pub target: String,

    /// Optional Bearer auth token for daemon handshake
    #[arg(long)]
    pub token: Option<String>,

    /// Replay buffered events starting after sequence number
    #[arg(long, default_value_t = 0)]
    pub from_seq: u64,

    /// Interactive UI mode (auto resolves to tui when stdin and stdout are TTYs, else plain)
    #[arg(long, value_enum, default_value_t = ChatUiMode::Auto)]
    pub ui: ChatUiMode,

    /// Optional initial follow-up prompt sent immediately after attach
    #[arg(long)]
    pub prompt: Option<String>,

    /// Optional remote command override for `ssh://` targets
    #[arg(long)]
    pub ssh_remote_cmd: Option<String>,

    /// Connect to `ssh://` targets via the persistent multiplexed `qioqio-remote-server` proxy
    #[arg(long)]
    pub remote_server: bool,
}

#[derive(Debug, Args)]
pub struct ReviewArgs {
    /// Review uncommitted working tree changes vs HEAD (default when neither --base nor --commit is given)
    #[arg(long, conflicts_with_all = ["base", "commit"])]
    pub uncommitted: bool,

    /// Review changes against the given base branch or git ref (e.g. main, HEAD~1)
    #[arg(long, conflicts_with = "commit")]
    pub base: Option<String>,

    /// Review the changes introduced by a specific commit SHA
    #[arg(long)]
    pub commit: Option<String>,

    /// Custom review focus instructions (use `-` to read from stdin)
    pub prompt: Option<String>,

    /// Workspace directory
    #[arg(long, default_value = ".")]
    pub workdir: PathBuf,

    /// Scenario profile name or TOML path (defaults to read-only `code-audit`)
    #[arg(long, default_value = "code-audit")]
    pub profile: String,

    /// Optional model profile name or TOML path
    #[arg(long)]
    pub model_profile: Option<String>,

    /// Optional Layer-4 TOML overlay file(s)
    #[arg(long = "profile-overlay")]
    pub profile_overlays: Vec<PathBuf>,

    /// Explicit profiles directory override
    #[arg(long)]
    pub profiles_dir: Option<PathBuf>,

    /// Override default model ID
    #[arg(long)]
    pub model: Option<String>,

    /// Override default model provider
    #[arg(long)]
    pub provider: Option<String>,

    /// Optional offline MockLlmProvider script JSON path
    #[arg(long)]
    pub mock_script: Option<PathBuf>,

    /// Emit structured JSON to stdout
    #[arg(long)]
    pub json: bool,

    /// Isolate untrusted repository files
    #[arg(long = "untrusted-repo")]
    pub untrusted_repo: bool,
}

#[derive(Debug, Args)]
pub struct ResumeCliArgs {
    /// Session id, title, prefix, or path (omit or pass --last for most recent)
    pub session: Option<String>,

    /// Optional follow-up prompt to execute immediately after resuming
    pub prompt: Option<String>,

    /// Resume the most recently modified non-archived session
    #[arg(long)]
    pub last: bool,

    /// Workspace directory
    #[arg(long, default_value = ".")]
    pub workdir: PathBuf,

    /// Interactive UI mode
    #[arg(long, value_enum, default_value_t = ChatUiMode::Auto)]
    pub ui: ChatUiMode,

    /// Override scenario profile
    #[arg(long)]
    pub profile: Option<String>,

    /// Override default model ID
    #[arg(long)]
    pub model: Option<String>,

    /// Override default model provider
    #[arg(long)]
    pub provider: Option<String>,

    /// Optional offline MockLlmProvider script JSON path
    #[arg(long)]
    pub mock_script: Option<PathBuf>,
}

#[derive(Debug, Args)]
pub struct ForkCliArgs {
    /// Session id, title, prefix, or path to fork (omit or pass --last for most recent)
    pub session: Option<String>,

    /// Optional initial prompt to execute in the forked session
    pub prompt: Option<String>,

    /// Fork the most recently modified non-archived session
    #[arg(long)]
    pub last: bool,

    /// Optional human-readable label/title for the new forked session
    #[arg(long)]
    pub name: Option<String>,

    /// Workspace directory
    #[arg(long, default_value = ".")]
    pub workdir: PathBuf,

    /// Interactive UI mode
    #[arg(long, value_enum, default_value_t = ChatUiMode::Auto)]
    pub ui: ChatUiMode,

    /// Override scenario profile
    #[arg(long)]
    pub profile: Option<String>,

    /// Override default model ID
    #[arg(long)]
    pub model: Option<String>,

    /// Override default model provider
    #[arg(long)]
    pub provider: Option<String>,

    /// Optional offline MockLlmProvider script JSON path
    #[arg(long)]
    pub mock_script: Option<PathBuf>,
}

#[derive(Debug, Args)]
pub struct SessionsArgs {
    #[command(subcommand)]
    pub op: SessionsSubcommand,
}

#[derive(Debug, Subcommand)]
pub enum SessionsSubcommand {
    /// List saved sessions for the workspace
    List {
        /// Workspace directory
        #[arg(long, default_value = ".")]
        workdir: PathBuf,
        /// Include archived sessions
        #[arg(long)]
        all: bool,
        /// Emit structured JSON
        #[arg(long)]
        json: bool,
    },
    /// Set a human-readable title for a saved session
    Rename {
        /// Session id, title, prefix, or path
        session: String,
        /// New session title
        title: String,
        /// Workspace directory
        #[arg(long, default_value = ".")]
        workdir: PathBuf,
    },
    /// Archive a saved session so it is hidden from default listings
    Archive {
        /// Session id, title, prefix, or path
        session: String,
        /// Workspace directory
        #[arg(long, default_value = ".")]
        workdir: PathBuf,
    },
    /// Restore an archived session to active listings
    Unarchive {
        /// Session id, title, prefix, or path
        session: String,
        /// Workspace directory
        #[arg(long, default_value = ".")]
        workdir: PathBuf,
    },
    /// Permanently delete a saved session directory
    Delete {
        /// Session id, title, prefix, or path
        session: String,
        /// Workspace directory
        #[arg(long, default_value = ".")]
        workdir: PathBuf,
    },
}

#[derive(Debug, Args)]
pub struct DoctorCliArgs {
    /// Scenario profile to diagnose (defaults to minimal)
    #[arg(long, default_value = "minimal")]
    pub profile: String,

    /// Workspace directory
    #[arg(long, default_value = ".")]
    pub workdir: PathBuf,

    /// Emit the structured unified v0.8 DoctorReport as JSON instead of
    /// human-readable text (task C4)
    #[arg(long)]
    pub json: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum CompletionShell {
    Bash,
    Zsh,
    Fish,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, ValueEnum)]
pub enum PrintOutputFormat {
    #[default]
    Text,
    Json,
    StreamJson,
}

#[derive(Debug, Args)]
pub struct CompletionArgs {
    /// Target shell
    #[arg(value_enum)]
    pub shell: CompletionShell,
}

/// Unified credential authority inspection & migration (task C3,
/// docs/v0.8/CONTRACTS.md §2 D12). Output is always secret-free.
#[derive(Debug, Args)]
pub struct AuthArgs {
    #[command(subcommand)]
    pub op: AuthSubcommand,
}

#[derive(Debug, Subcommand)]
pub enum AuthSubcommand {
    /// Show the active credential authority (gateway vs legacy_fallback), the
    /// resolved Gateway home, registered provider ids, and key presence flags
    Status(AuthStatusArgs),
    /// Preview (--dry-run, default) or execute (--apply) the one-way import of
    /// legacy $QIOQIO_HOME/credentials.toml into the Gateway provider registry
    /// + keychain; the legacy file is never deleted
    MigrateGateway(AuthMigrateGatewayArgs),
}

#[derive(Debug, Args)]
pub struct AuthStatusArgs {
    /// Emit structured JSON to stdout
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Args)]
pub struct CompactArgs {
    /// Session directory containing `events.jsonl`
    #[arg(long = "session-dir")]
    pub session_dir: Option<PathBuf>,

    /// Direct path to `events.jsonl`
    #[arg(long)]
    pub log: Option<PathBuf>,

    /// Workspace directory
    #[arg(long, default_value = ".")]
    pub workdir: PathBuf,

    /// Scenario profile name or TOML path
    #[arg(long, default_value = "minimal")]
    pub profile: String,

    /// Optional model profile name or TOML path
    #[arg(long)]
    pub model_profile: Option<String>,

    /// Optional one-shot target token budget for this compaction
    #[arg(long = "target-tokens")]
    pub target_tokens: Option<usize>,

    /// Optional keep-recent message count override for this compaction
    #[arg(long = "keep-recent")]
    pub keep_recent: Option<usize>,

    /// Optional idempotency request ID (retrying with the same ID returns the committed checkpoint)
    #[arg(long = "request-id")]
    pub request_id: Option<String>,

    /// Optional Bearer auth token when routing compaction through an authenticated live daemon
    #[arg(long, env = "QIOQIO_DAEMON_TOKEN")]
    pub token: Option<String>,

    /// Emit structured JSON output
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Args)]
pub struct AuthMigrateGatewayArgs {
    /// Preview only (default when neither flag is given): nothing is written
    #[arg(long = "dry-run", conflicts_with = "apply")]
    pub dry_run: bool,

    /// Execute the migration (writes providers.json + keychain entries;
    /// rolls back automatically on failure)
    #[arg(long)]
    pub apply: bool,

    /// Emit structured JSON to stdout
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Args)]
pub struct RemoteArgs {
    #[command(subcommand)]
    pub command: RemoteSubcommand,
}

#[derive(Debug, Subcommand)]
pub enum RemoteSubcommand {
    /// Start the opt-in Mobile/Browser HTTP+WebSocket Remote Hub (serves embedded PWA + pairing)
    Hub {
        /// Bind address (defaults to loopback 127.0.0.1:8788; use Tailscale/LAN IP explicitly)
        #[arg(long, default_value = "127.0.0.1:8788")]
        bind: String,
        /// Immediately generate and print a 180s QR/6-digit pairing challenge on startup
        #[arg(long)]
        pair: bool,
    },
    /// Start a standalone zero-knowledge E2EE WebSocket Relay server (`qioqio-relay`)
    Relay {
        /// Bind address (e.g. 0.0.0.0:9443 or 127.0.0.1:9443)
        #[arg(long, default_value = "127.0.0.1:9443")]
        bind: String,
    },
    /// Probe an SSH target host across Linux, macOS, and Windows for qioqio-remote-server readiness
    Probe {
        /// Target `[user@]host[:port]` or `ssh://[user@]host[:port]`
        host: String,
        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
    },
}
