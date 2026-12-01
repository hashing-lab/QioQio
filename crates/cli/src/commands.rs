use std::path::PathBuf;

use clap::{Args, Parser, Subcommand, ValueEnum};

#[derive(Debug, Parser)]
#[command(
    name = "qioqio-harness",
    version,
    about = "Unified, RAG-free, hot-pluggable Agent Harness"
)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Option<Commands>,

    #[command(flatten)]
    pub chat: ChatArgs,
}

#[derive(Debug, Subcommand)]
pub enum Commands {
    /// Run the 5-step onboarding & credential setup wizard
    Setup(SetupArgs),
    /// Execute a task non-interactively using a 4-layer profile (aliases: exec, e)
    #[command(visible_alias = "exec", alias = "e")]
    Run(Box<RunArgs>),
    /// Start an interactive multi-turn chat session (TUI or plain REPL)
    Chat(Box<ChatArgs>),
    /// Recommend a 4-D task diagnostic profile, topology, and sandbox
    Recommend(RecommendArgs),
    /// Replay events (or lineage up to a head event) from an event log JSONL
    Replay(ReplayArgs),
    /// Inspect or roll back the tree head pointer on an event log JSONL
    Tree(TreeArgs),
    /// List active executors, sandbox config, and plugins for a profile
    Agents(AgentsArgs),
    /// Interact with the shared blackboard (read, write, claim, release, list)
    Bb(BbArgs),
    /// Serve the shared blackboard over MCP stdio (NDJSON-RPC 2.0)
    #[command(name = "bb-mcp")]
    BbMcp(BbMcpArgs),
    /// Run an offline evaluation suite and optional Deletion Test ablation
    Eval(EvalArgs),
    /// Start a persistent qioqio-daemon session host (local IPC, --stdio, or authenticated WebSocket)
    Daemon(Box<DaemonArgs>),
    /// Attach to a running daemon session (local session ID/socket, ssh://, or ws://|wss://)
    Attach(Box<AttachArgs>),
    /// Headless curator: scan .agents/skills/ and reversibly archive rotten skills
    Curate(CurateArgs),
    /// Run a non-interactive prioritized code review against uncommitted changes, a base ref, or a commit
    Review(Box<ReviewArgs>),
    /// Resume a previous interactive session by id/title or --last
    Resume(Box<ResumeCliArgs>),
    /// Fork a previous interactive session into an independent sibling session
    Fork(Box<ForkCliArgs>),
    /// Manage saved sessions (list, rename, archive, unarchive, delete)
    Sessions(SessionsArgs),
    /// Diagnose local sandbox, network proxy, provider credentials, and adapters
    Doctor(DoctorCliArgs),
    /// Generate shell completion scripts for bash, zsh, or fish
    Completion(CompletionArgs),
}

#[derive(Debug, Args)]
pub struct CurateArgs {
    /// Working directory whose .agents/skills/ tree is curated (default: cwd)
    #[arg(long)]
    pub workdir: Option<PathBuf>,

    /// Report only: print the curator plan without touching anything
    #[arg(long = "dry-run")]
    pub dry_run: bool,

    /// Apply immediately, bypassing the cooldown / threshold gate
    #[arg(long)]
    pub force: bool,

    /// Emit a machine-readable JSON summary instead of the markdown report
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Args)]
pub struct RunArgs {
    /// Scenario profile name or TOML path (e.g. minimal, software-dev, code-audit, pentest-ctf, general-collab-proposal)
    #[arg(long, default_value = "minimal")]
    pub profile: String,

    /// Optional model profile name or TOML path (e.g. claude, openai-codex, deepseek-gemini)
    #[arg(long)]
    pub model_profile: Option<String>,

    /// Optional Layer-4 TOML overlay file(s)
    #[arg(long = "profile-overlay")]
    pub profile_overlays: Vec<PathBuf>,

    /// Explicit profiles directory override
    #[arg(long)]
    pub profiles_dir: Option<PathBuf>,

    /// Task prompt (can also be supplied positionally or via `-` / piped stdin)
    #[arg(long, default_value = "")]
    pub prompt: String,

    /// Optional positional task prompt (use `-` to read from stdin)
    #[arg(value_name = "PROMPT")]
    pub positional_prompt: Option<String>,

    /// Steering instructions injected between tool execution waves
    #[arg(long)]
    pub steering: Vec<String>,

    /// Follow-up prompts queued in the outer execution loop
    #[arg(long = "follow-up")]
    pub follow_ups: Vec<String>,

    /// Workspace directory
    #[arg(long, default_value = ".")]
    pub workdir: PathBuf,

    /// Optional offline MockLlmProvider script JSON path
    #[arg(long)]
    pub mock_script: Option<PathBuf>,

    /// Disable all Durability::Scaffold plugins (e.g. m12_temporary_scaffolds)
    #[arg(long)]
    pub disable_scaffolds: bool,

    /// Explicit session artifact directory (defaults to <workdir>/.qioqio/sessions/<id>)
    #[arg(long)]
    pub session_dir: Option<PathBuf>,

    /// Override default model ID
    #[arg(long)]
    pub model: Option<String>,

    /// Override default model provider
    #[arg(long)]
    pub provider: Option<String>,

    /// Override sandbox kind (local | git_worktree | docker)
    #[arg(long)]
    pub sandbox: Option<String>,

    /// Disable m06 sandbox enforcement entirely (app-layer guards only)
    #[arg(long = "no-sandbox")]
    pub no_sandbox: bool,

    /// Override orchestration topology (single | orchestrator_worker | blackboard_swarm | group_debate)
    #[arg(long)]
    pub topology: Option<String>,

    /// Override max steps budget
    #[arg(long)]
    pub max_steps: Option<usize>,

    /// Override max tokens budget
    #[arg(long)]
    pub max_tokens: Option<u64>,

    /// Override max wall clock seconds budget
    #[arg(long)]
    pub max_wall_secs: Option<u64>,

    /// Dotted TOML key=value override(s)
    #[arg(long = "set")]
    pub set_overrides: Vec<String>,

    /// Dotted key(s) to unset via $unset
    #[arg(long = "unset")]
    pub unset_overrides: Vec<String>,

    /// Emit structured JSON to stdout
    #[arg(long)]
    pub json: bool,

    /// Force-enable concise single-line progress output on stderr
    #[arg(long, conflicts_with = "no_progress")]
    pub progress: bool,

    /// Disable stderr progress output (even when stderr is an interactive TTY)
    #[arg(long = "no-progress", conflicts_with = "progress")]
    pub no_progress: bool,

    /// Isolate untrusted repository files (AGENTS.md, CLAUDE.md, .qioqio/MEMORY.md, .mcp.json)
    #[arg(long = "untrusted-repo")]
    pub untrusted_repo: bool,
}

impl RunArgs {
    pub fn effective_progress(&self) -> bool {
        if self.progress {
            true
        } else if self.no_progress {
            false
        } else {
            std::io::IsTerminal::is_terminal(&std::io::stderr())
        }
    }

    /// Resolves the final prompt from `--prompt`, positional `[PROMPT]`, and optional
    /// piped stdin text (matching `codex exec` semantics: `-` reads stdin; piped stdin
    /// alongside an explicit prompt appends a `<stdin>` block).
    pub fn resolve_effective_prompt(&self, piped_stdin: Option<&str>) -> anyhow::Result<String> {
        let base = if !self.prompt.trim().is_empty() {
            Some(self.prompt.trim())
        } else {
            self.positional_prompt
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
        };
        let stdin_clean = piped_stdin.map(str::trim).filter(|s| !s.is_empty());
        match (base, stdin_clean) {
            (Some("-"), Some(s)) | (None, Some(s)) => Ok(s.to_owned()),
            (Some("-"), None) => anyhow::bail!("prompt '-' requested stdin, but stdin was empty"),
            (Some(p), Some(s)) => Ok(format!("{p}\n\n<stdin>\n{s}\n</stdin>")),
            (Some(p), None) => Ok(p.to_owned()),
            (None, None) => {
                anyhow::bail!("missing task prompt: pass --prompt <text>, positional <PROMPT>, or pipe via stdin")
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum ChatUiMode {
    Auto,
    Tui,
    Plain,
}

#[derive(Debug, Args)]
pub struct SetupArgs {
    /// Interactive UI mode (auto resolves to tui when stdin and stdout are TTYs, else plain)
    #[arg(long, value_enum, default_value_t = ChatUiMode::Auto)]
    pub ui: ChatUiMode,

    /// Workspace directory
    #[arg(long, default_value = ".")]
    pub workdir: PathBuf,

    /// Explicit profiles directory override
    #[arg(long)]
    pub profiles_dir: Option<PathBuf>,
}

#[derive(Debug, Args)]
pub struct ChatArgs {
    /// Scenario profile name or TOML path (e.g. minimal, software-dev, code-audit, pentest-ctf, general-collab-proposal)
    #[arg(long, default_value = "minimal")]
    pub profile: String,

    /// Optional model profile name or TOML path (e.g. claude, openai-codex, deepseek-gemini)
    #[arg(long)]
    pub model_profile: Option<String>,

    /// Optional Layer-4 TOML overlay file(s)
    #[arg(long = "profile-overlay")]
    pub profile_overlays: Vec<PathBuf>,

    /// Explicit profiles directory override
    #[arg(long)]
    pub profiles_dir: Option<PathBuf>,

    /// Workspace directory
    #[arg(long, default_value = ".")]
    pub workdir: PathBuf,

    /// Explicit session artifact directory (defaults to <workdir>/.qioqio/sessions/<id>)
    #[arg(long)]
    pub session_dir: Option<PathBuf>,

    /// Resume an existing session directory or events.jsonl log along its active .head lineage
    #[arg(long)]
    pub resume: Option<PathBuf>,

    /// Interactive UI mode (auto resolves to tui when stdin and stdout are TTYs, else plain)
    #[arg(long, value_enum, default_value_t = ChatUiMode::Auto)]
    pub ui: ChatUiMode,

    /// Optional initial prompt executed immediately on session start
    #[arg(long)]
    pub prompt: Option<String>,

    /// Optional positional initial prompt (e.g. `qioqio-harness "fix the bug"`)
    #[arg(value_name = "PROMPT")]
    pub positional_prompt: Option<String>,

    /// Optional offline MockLlmProvider script JSON path
    #[arg(long)]
    pub mock_script: Option<PathBuf>,

    /// Disable all Durability::Scaffold plugins (e.g. m12_temporary_scaffolds)
    #[arg(long)]
    pub disable_scaffolds: bool,

    /// Override default model ID
    #[arg(long)]
    pub model: Option<String>,

    /// Override default model provider
    #[arg(long)]
    pub provider: Option<String>,

    /// Override sandbox kind (local | git_worktree | docker)
    #[arg(long)]
    pub sandbox: Option<String>,

    /// Disable m06 sandbox enforcement entirely (app-layer guards only)
    #[arg(long = "no-sandbox")]
    pub no_sandbox: bool,

    /// Isolate untrusted repository files (AGENTS.md, CLAUDE.md, .qioqio/MEMORY.md, .mcp.json)
    #[arg(long = "untrusted-repo")]
    pub untrusted_repo: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum RecommendMode {
    Deterministic,
    Llm,
}

#[derive(Debug, Args)]
pub struct RecommendArgs {
    /// Task description to diagnose
    #[arg(long)]
    pub task: String,

    /// Recommendation mode
    #[arg(long, value_enum, default_value_t = RecommendMode::Deterministic)]
    pub mode: RecommendMode,

    /// Optional mock script for offline LLM classification mode
    #[arg(long)]
    pub mock_script: Option<PathBuf>,

    /// Optional model profile for classifier model selection
    #[arg(long)]
    pub model_profile: Option<String>,

    /// Explicit profiles directory override
    #[arg(long)]
    pub profiles_dir: Option<PathBuf>,

    /// Emit structured JSON to stdout
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Args)]
pub struct ReplayArgs {
    /// Path to events.jsonl
    #[arg(long)]
    pub log: PathBuf,

    /// Optional target head event ID for lineage reconstruction
    #[arg(long)]
    pub head: Option<String>,

    /// Compute and display statistics over the active branch lineage
    #[arg(long)]
    pub stats: bool,

    /// Emit structured JSON to stdout
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Args)]
pub struct TreeArgs {
    /// Path to events.jsonl
    #[arg(long)]
    pub log: PathBuf,

    /// Roll back head pointer (.head sidecar) to the given event ID without mutating history
    #[arg(long)]
    pub rollback: Option<String>,

    /// Emit structured JSON to stdout
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Args)]
pub struct AgentsArgs {
    /// Scenario profile name or TOML path
    #[arg(long, default_value = "minimal")]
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

    /// Exclude Durability::Scaffold plugins
    #[arg(long)]
    pub disable_scaffolds: bool,

    /// Emit structured JSON to stdout
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Args)]
pub struct BbArgs {
    #[command(subcommand)]
    pub op: BbSubcommand,
}

#[derive(Debug, Subcommand)]
pub enum BbSubcommand {
    /// Read a blackboard entry by key
    Read(BbReadArgs),
    /// Write or update a blackboard entry
    Write(BbWriteArgs),
    /// Claim an atomic intent lock on a key
    Claim(BbClaimArgs),
    /// Release an atomic intent lock on a key
    Release(BbReleaseArgs),
    /// List blackboard entries with optional filters
    List(BbListArgs),
}

#[derive(Debug, Args)]
pub struct BbReadArgs {
    #[arg(long)]
    pub store: PathBuf,
    #[arg(long, default_value = "jsonl")]
    pub backend: String,
    #[arg(long)]
    pub key: String,
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Args)]
pub struct BbWriteArgs {
    #[arg(long)]
    pub store: PathBuf,
    #[arg(long, default_value = "jsonl")]
    pub backend: String,
    #[arg(long)]
    pub key: String,
    #[arg(long, default_value = "working")]
    pub layer: String,
    #[arg(long, default_value = "fact")]
    pub kind: String,
    #[arg(long)]
    pub value: String,
    #[arg(long, default_value = "cli")]
    pub author: String,
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Args)]
pub struct BbClaimArgs {
    #[arg(long)]
    pub store: PathBuf,
    #[arg(long, default_value = "jsonl")]
    pub backend: String,
    #[arg(long)]
    pub key: String,
    #[arg(long)]
    pub owner: String,
    #[arg(long, default_value_t = 120)]
    pub lease_secs: u64,
    #[arg(long)]
    pub note: Option<String>,
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Args)]
pub struct BbReleaseArgs {
    #[arg(long)]
    pub store: PathBuf,
    #[arg(long, default_value = "jsonl")]
    pub backend: String,
    #[arg(long)]
    pub key: String,
    #[arg(long)]
    pub owner: String,
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Args)]
pub struct BbListArgs {
    #[arg(long)]
    pub store: PathBuf,
    #[arg(long, default_value = "jsonl")]
    pub backend: String,
    #[arg(long)]
    pub layer: Option<String>,
    #[arg(long)]
    pub kind: Option<String>,
    #[arg(long)]
    pub prefix: Option<String>,
    #[arg(long, default_value_t = 32)]
    pub top_k: usize,
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Args)]
pub struct BbMcpArgs {
    /// Path to the shared blackboard store file
    #[arg(long, env = "QIOQIO_BLACKBOARD_PATH")]
    pub blackboard: PathBuf,

    /// Optional backend override (jsonl | jsonl_git | sqlite | sqlite_wal)
    #[arg(long)]
    pub backend: Option<String>,

    /// Default agent ID recorded on blackboard mutations
    #[arg(long, env = "QIOQIO_AGENT_ID", default_value = "bb-mcp")]
    pub agent_id: String,

    /// Default lock lease duration in seconds when bb_claim_intent omits lease_secs
    #[arg(long, env = "QIOQIO_DEFAULT_LEASE_SECS", default_value_t = 120)]
    pub default_lease_secs: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum EvalOutputFormat {
    Json,
    Markdown,
}

#[derive(Debug, Args)]
pub struct EvalArgs {
    /// Path to EvalSuite JSON manifest
    #[arg(long)]
    pub suite: PathBuf,

    /// Disable Durability::Scaffold plugins for a single-pass evaluation run
    #[arg(long)]
    pub disable_scaffolds: bool,

    /// Run a two-pass Deletion Test comparing baseline vs no-scaffold runs
    #[arg(long)]
    pub compare_deletion: bool,

    /// Optional output report path
    #[arg(long)]
    pub out: Option<PathBuf>,

    /// Report format when --out or stdout is rendered (defaults to markdown for .md/--out, else json)
    #[arg(long, value_enum)]
    pub format: Option<EvalOutputFormat>,

    /// Explicit profiles directory override
    #[arg(long)]
    pub profiles_dir: Option<PathBuf>,

    /// Emit JSON report to stdout
    #[arg(long)]
    pub json: bool,

    /// Force-enable concise single-line progress output on stderr
    #[arg(long, conflicts_with = "no_progress")]
    pub progress: bool,

    /// Disable stderr progress output (even when stderr is an interactive TTY)
    #[arg(long = "no-progress", conflicts_with = "progress")]
    pub no_progress: bool,
}

impl EvalArgs {
    pub fn effective_progress(&self) -> bool {
        if self.progress {
            true
        } else if self.no_progress {
            false
        } else {
            std::io::IsTerminal::is_terminal(&std::io::stderr())
        }
    }

    pub fn effective_output_format(&self) -> EvalOutputFormat {
        if let Some(fmt) = self.format {
            return fmt;
        }
        if let Some(out) = &self.out
            && out
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|ext| {
                    ext.eq_ignore_ascii_case("md") || ext.eq_ignore_ascii_case("markdown")
                })
        {
            return EvalOutputFormat::Markdown;
        }
        EvalOutputFormat::Json
    }
}

#[derive(Debug, Args)]
pub struct DaemonArgs {
    /// Workspace directory
    #[arg(long, default_value = ".")]
    pub workdir: PathBuf,

    /// Explicit session ID (auto-generated if omitted)
    #[arg(long)]
    pub session_id: Option<String>,

    /// Scenario profile name or TOML path
    #[arg(long, default_value = "minimal")]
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

    /// Explicit session artifact directory
    #[arg(long)]
    pub session_dir: Option<PathBuf>,

    /// Optional offline MockLlmProvider script JSON path
    #[arg(long)]
    pub mock_script: Option<PathBuf>,

    /// Disable all Durability::Scaffold plugins
    #[arg(long)]
    pub disable_scaffolds: bool,

    /// Isolate untrusted repository files
    #[arg(long = "untrusted-repo")]
    pub untrusted_repo: bool,

    /// Serve NDJSON-RPC framing over stdin/stdout (for `ssh://` stdio tunnels)
    #[arg(long)]
    pub stdio: bool,

    /// Bind authenticated WebSocket server at `<ip:port>`
    #[arg(long)]
    pub ws: Option<String>,

    /// Bearer auth token for WebSocket / client handshakes
    #[arg(long)]
    pub token: Option<String>,

    /// Optional outbound webhook notification URL
    #[arg(long)]
    pub webhook: Option<String>,

    /// Explicit local IPC Unix socket path or Windows pipe name
    #[arg(long)]
    pub ipc_path: Option<PathBuf>,
}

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
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum CompletionShell {
    Bash,
    Zsh,
    Fish,
}

#[derive(Debug, Args)]
pub struct CompletionArgs {
    /// Target shell
    #[arg(value_enum)]
    pub shell: CompletionShell,
}
