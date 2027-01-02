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

    /// Optional provider override for hybrid LLM compaction summarization
    #[arg(long)]
    pub provider: Option<String>,

    /// Optional model override for hybrid LLM compaction summarization
    #[arg(long)]
    pub model: Option<String>,

    /// Force deterministic offline compaction without invoking any LLM summarization call
    #[arg(long)]
    pub offline: bool,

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
        /// Optional runtime static Web/SPA distribution directory (overrides built-in PWA shell)
        #[arg(long = "web-dist", env = "QIOQIO_WEB_DIST")]
        web_dist: Option<PathBuf>,
    },
    /// Start a standalone zero-knowledge E2EE WebSocket Relay server (`qioqio-relay`)
    Relay {
        /// Bind address (e.g. 0.0.0.0:9443 or 127.0.0.1:9443)
        #[arg(long, default_value = "127.0.0.1:9443")]
        bind: String,
        /// Disable serving the static Web/Mobile Companion PWA shell on HTTP GET routes
        #[arg(long)]
        no_pwa: bool,
        /// Optional runtime static Web/SPA distribution directory (overrides built-in PWA shell)
        #[arg(long = "web-dist", env = "QIOQIO_WEB_DIST")]
        web_dist: Option<PathBuf>,
        /// Maximum concurrent host rooms (default 512)
        #[arg(long, default_value_t = 512)]
        max_rooms: usize,
        /// Maximum concurrent client devices per host room (default 16)
        #[arg(long, default_value_t = 16)]
        max_clients_per_room: usize,
        /// Optional coturn STUN/TURN domain for WebRTC NAT hole-punching
        #[arg(long = "turn-domain", env = "QIOQIO_TURN_DOMAIN")]
        turn_domain: Option<String>,
        /// Optional shared coturn static-auth-secret for ephemeral HMAC-SHA1 TURN credentials
        #[arg(long = "turn-secret", env = "QIOQIO_TURN_SECRET")]
        turn_secret: Option<String>,
        /// coturn STUN/TURN UDP+TCP port (default 3479)
        #[arg(long = "turn-stun-port", env = "QIOQIO_TURN_STUN_PORT", default_value_t = 3479)]
        turn_stun_port: u16,
        /// coturn TURNS TLS TCP+UDP port (default 5349)
        #[arg(long = "turn-tls-port", env = "QIOQIO_TURN_TLS_PORT", default_value_t = 5349)]
        turn_tls_port: u16,
        /// Ephemeral TURN credential TTL in seconds (default 600)
        #[arg(long = "turn-ttl-secs", env = "QIOQIO_TURN_TTL_SECS", default_value_t = 600)]
        turn_ttl_secs: u64,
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

/// Execution work mode for headless `run` / `chat --print` and scheduled tasks.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, ValueEnum)]
pub enum WorkModeArg {
    #[default]
    Act,
    Plan,
    Auto,
    #[value(name = "full-access", alias = "full_access")]
    FullAccess,
}

impl WorkModeArg {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Act => "act",
            Self::Plan => "plan",
            Self::Auto => "auto",
            Self::FullAccess => "full_access",
        }
    }
}

/// Manage persistent scheduled/recurring tasks (`qioqiod` Control API or offline file fallback).
#[derive(Debug, Args)]
pub struct ScheduleArgs {
    /// Working directory context (used for project root & QIOQIO_HOME resolution)
    #[arg(long, default_value = ".")]
    pub workdir: PathBuf,

    /// Emit structured JSON output
    #[arg(long, global = true)]
    pub json: bool,

    #[command(subcommand)]
    pub op: ScheduleSubcommand,
}

#[derive(Debug, Subcommand)]
pub enum ScheduleSubcommand {
    /// List configured scheduled tasks
    List {
        /// Filter by project ID
        #[arg(long)]
        project: Option<String>,
        /// Filter by thread ID
        #[arg(long)]
        thread: Option<String>,
    },
    /// Create a new scheduled task (one-shot, interval >= 60s, or 5-field Cron / macro)
    Add {
        /// Concise title (defaults to first 36 chars of prompt)
        #[arg(long)]
        title: Option<String>,
        /// Prompt executed when the schedule triggers
        #[arg(long)]
        prompt: String,
        /// One-shot relative delay (e.g. `10m`, `+2h`)
        #[arg(long = "in", conflicts_with_all = ["at", "every", "cron"])]
        in_delay: Option<String>,
        /// One-shot local datetime (`YYYY-MM-DD HH:MM`) or ISO UTC (`YYYY-MM-DDTHH:MMZ`)
        #[arg(long, conflicts_with_all = ["in_delay", "every", "cron"])]
        at: Option<String>,
        /// Fixed repeat interval (e.g. `15m`, `1h`, `1d`; minimum 60s)
        #[arg(long, conflicts_with_all = ["in_delay", "at", "cron"])]
        every: Option<String>,
        /// 5-field Cron expression (`0 9 * * MON-FRI`) or macro (`@hourly`, `@daily`, `@weekly`, `@monthly`, `@yearly`)
        #[arg(long, conflicts_with_all = ["in_delay", "at", "every"])]
        cron: Option<String>,
        /// Execution work mode (act | plan | auto)
        #[arg(long = "work-mode", value_enum, default_value_t = WorkModeArg::Act)]
        work_mode: WorkModeArg,
        /// Maximum number of executions before auto-disabling
        #[arg(long = "max-runs")]
        max_runs: Option<u64>,
        /// Maximum automatic retries on failure (0..=5)
        #[arg(long = "max-retries", default_value_t = 0)]
        max_retries: u32,
        /// Base retry backoff in seconds (60..=3600)
        #[arg(long = "retry-backoff-secs")]
        retry_backoff_secs: Option<u64>,
        /// Optional model override for headless execution
        #[arg(long)]
        model: Option<String>,
        /// Optional provider override for headless execution
        #[arg(long)]
        provider: Option<String>,
        /// Optional profile override for headless execution
        #[arg(long)]
        profile: Option<String>,
        /// Optional executor override for headless execution
        #[arg(long)]
        executor: Option<String>,
        /// Optional HTTP/HTTPS webhook callback URL on run completion
        #[arg(long = "webhook")]
        webhook_url: Option<String>,
        /// Optional project ID
        #[arg(long)]
        project: Option<String>,
        /// Optional thread ID
        #[arg(long)]
        thread: Option<String>,
        /// Session strategy: `reuse` (persistent thread) or `new` (fresh thread each run)
        #[arg(long = "session-mode")]
        session_mode: Option<String>,
        /// Create in disabled/paused state
        #[arg(long)]
        disabled: bool,
    },
    /// Update an existing scheduled task
    Update {
        /// Schedule ID
        id: String,
        #[arg(long)]
        title: Option<String>,
        #[arg(long)]
        prompt: Option<String>,
        #[arg(long = "in", conflicts_with_all = ["at", "every", "cron"])]
        in_delay: Option<String>,
        #[arg(long, conflicts_with_all = ["in_delay", "every", "cron"])]
        at: Option<String>,
        #[arg(long, conflicts_with_all = ["in_delay", "at", "cron"])]
        every: Option<String>,
        #[arg(long, conflicts_with_all = ["in_delay", "at", "every"])]
        cron: Option<String>,
        #[arg(long = "work-mode", value_enum)]
        work_mode: Option<WorkModeArg>,
        #[arg(long = "max-runs")]
        max_runs: Option<u64>,
        #[arg(long = "max-retries")]
        max_retries: Option<u32>,
        /// Base retry backoff in seconds (60..=3600)
        #[arg(long = "retry-backoff-secs")]
        retry_backoff_secs: Option<u64>,
        #[arg(long = "webhook")]
        webhook_url: Option<String>,
        #[arg(long)]
        model: Option<String>,
        #[arg(long)]
        provider: Option<String>,
        #[arg(long)]
        profile: Option<String>,
        #[arg(long)]
        executor: Option<String>,
        /// Optional bound thread ID
        #[arg(long)]
        thread: Option<String>,
        /// Session strategy: `reuse` (persistent thread) or `new` (fresh thread each run)
        #[arg(long = "session-mode")]
        session_mode: Option<String>,
    },
    /// Pause an active scheduled task
    Pause {
        /// Schedule ID
        id: String,
    },
    /// Resume a paused scheduled task
    Resume {
        /// Schedule ID
        id: String,
    },
    /// Delete a scheduled task
    #[command(visible_alias = "rm")]
    Delete {
        /// Schedule ID
        id: String,
    },
    /// Trigger a scheduled task immediately (requires running qioqiod)
    Run {
        /// Schedule ID
        id: String,
    },
    /// Show recent execution history for all schedules or a single schedule ID
    History {
        /// Optional schedule ID filter
        id: Option<String>,
        /// Maximum entries to display
        #[arg(long, default_value_t = 20)]
        limit: usize,
    },
}

#[derive(Debug, Args)]
pub struct ReflectArgs {
    #[command(subcommand)]
    pub command: ReflectCommand,
}

#[derive(Debug, Subcommand)]
pub enum ReflectCommand {
    /// Deterministically replay historical events.jsonl traces through M02 push-imprint matchers (0 LLM tokens)
    Sim(ReflectSimArgs),
    /// Run out-of-band reflection to consolidate resources and synthesize gated isolated-overlay proposals
    Run(ReflectRunArgs),
    /// Apply accepted reflection proposals strictly into an isolated skill overlay directory (never builtin skills/)
    Apply(ReflectApplyArgs),
}

#[derive(Debug, Args)]
pub struct ReflectSimArgs {
    /// Corpus manifest JSON, directory containing events.jsonl traces, or a single events.jsonl file
    #[arg(long)]
    pub corpus: PathBuf,

    /// Skill root directory (repeatable; defaults to builtin skills/)
    #[arg(long = "skills-dir")]
    pub skills_dir: Vec<PathBuf>,

    /// Baseline isolated skill overlay directory (repeatable; defaults to QIOQIO_SKILL_OVERLAY_DIR / $QIOQIO_HOME/skill_overlays)
    #[arg(long = "overlay-dir")]
    pub overlay_dir: Vec<PathBuf>,

    /// Candidate isolated overlay directory to compare against baseline (repeatable)
    #[arg(long = "candidate-overlay-dir")]
    pub candidate_overlay_dir: Vec<PathBuf>,

    /// Restrict simulation to specific skill name(s) (repeatable; empty = all discovered skills)
    #[arg(long = "skills", alias = "skill")]
    pub skills: Vec<String>,

    /// Emit machine-readable JSON simulation report
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Args)]
pub struct ReflectRunArgs {
    /// Corpus manifest JSON, directory containing events.jsonl traces, or a single events.jsonl file
    #[arg(long)]
    pub corpus: PathBuf,

    /// Skill root directory (repeatable; defaults to builtin skills/)
    #[arg(long = "skills-dir")]
    pub skills_dir: Vec<PathBuf>,

    /// Baseline isolated skill overlay directory (repeatable)
    #[arg(long = "overlay-dir")]
    pub overlay_dir: Vec<PathBuf>,

    /// Restrict reflection & simulation to specific skill name(s) (repeatable)
    #[arg(long = "skills", alias = "skill")]
    pub skills: Vec<String>,

    /// Output directory for reflection report bundles (defaults to $QIOQIO_HOME/reflection_reports)
    #[arg(long = "out-dir")]
    pub out_dir: Option<PathBuf>,

    /// Deterministic digest & 3-resource consolidation only (0 LLM calls)
    #[arg(long = "digest-only")]
    pub digest_only: bool,

    /// Optional offline MockLlmProvider script JSON path for deterministic testing
    #[arg(long = "mock-script")]
    pub mock_script: Option<PathBuf>,

    /// Explicit profiles directory override
    #[arg(long = "profiles-dir")]
    pub profiles_dir: Option<PathBuf>,

    /// Optional model profile name or TOML path
    #[arg(long = "model-profile")]
    pub model_profile: Option<String>,

    /// Optional model ID override for the reflector LLM
    #[arg(long)]
    pub model: Option<String>,

    /// Maximum self-correction retries when the deterministic gate rejects proposals
    #[arg(long = "max-retries", default_value_t = 1)]
    pub max_retries: usize,

    /// Custom distillation focus instruction(s) passed verbatim to the reflector (repeatable)
    #[arg(long = "focus")]
    pub focus: Vec<String>,

    /// Path to a UTF-8 file containing custom distillation focus instructions
    #[arg(long = "focus-file")]
    pub focus_file: Option<PathBuf>,

    /// Restrict output to specific proposal kinds (comma-separated or repeatable:
    /// reusable_notes, trigger_patches, new_imprints, skill_patches, resource_gaps,
    /// tuning_suggestions, all)
    #[arg(long = "kinds", value_delimiter = ',')]
    pub kinds: Vec<String>,

    /// Disable deterministic anti-overfit and secret-redaction gate (use when tasks are correlated)
    #[arg(long = "no-sanitize-gate", alias = "no-anti-overfit")]
    pub no_sanitize_gate: bool,

    /// Immediately stage accepted proposals into this isolated overlay directory (physically refuses builtin skills/)
    #[arg(long = "stage-overlay")]
    pub stage_overlay: Option<PathBuf>,

    /// Emit machine-readable JSON output
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Args)]
pub struct ReflectApplyArgs {
    /// Reflection report directory or explicit proposals.json file path
    #[arg(long)]
    pub report: PathBuf,

    /// Target isolated skill overlay directory (defaults to QIOQIO_SKILL_OVERLAY_DIR / $QIOQIO_HOME/skill_overlays)
    #[arg(long = "overlay-dir")]
    pub overlay_dir: Option<PathBuf>,

    /// Apply only specific proposal ID(s) (repeatable; empty = all accepted proposals)
    #[arg(long = "only")]
    pub only: Vec<String>,

    /// Emit machine-readable JSON output
    #[arg(long)]
    pub json: bool,
}
