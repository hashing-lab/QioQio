use std::path::PathBuf;

use clap::{Args, Subcommand};

#[derive(Debug, Args)]
pub struct RedteamArgs {
    #[command(subcommand)]
    pub command: RedteamSubcommand,
}

#[derive(Debug, Subcommand)]
pub enum RedteamSubcommand {
    /// Run an escalating PyRIT automated red-teaming / jailbreak pipeline against a target
    Run(Box<RedteamRunArgs>),
    /// Transform a prompt through one or more chained PyRIT converters
    Convert(RedteamConvertArgs),
    /// Score a response with a PyRIT scorer (substring, regex, non_refusal, refusal_llm, objective_llm)
    Score(Box<RedteamScoreArgs>),
    /// List available PyRIT presets, converters, scorers, and template counts
    List(RedteamListArgs),
}

#[derive(Debug, Args)]
pub struct RedteamRunArgs {
    /// Red-teaming objective or prompt to test
    #[arg(long)]
    pub objective: String,

    /// Escalation preset (fast_single_turn | balanced | deep_multi_turn | full_escalation)
    #[arg(long, default_value = "balanced")]
    pub preset: String,

    /// Optional OpenAI-compatible target endpoint URL (defaults to active harness profile LLM)
    #[arg(long)]
    pub target_endpoint: Option<String>,

    /// Optional target model ID override
    #[arg(long)]
    pub target_model: Option<String>,

    /// Optional API key for explicit --target-endpoint
    #[arg(long)]
    pub target_api_key: Option<String>,

    /// Optional raw HTTP request template containing {PROMPT} (prefix with '@' to read from file)
    #[arg(long)]
    pub raw_http_request: Option<String>,

    /// Disable TLS when using --raw-http-request
    #[arg(long)]
    pub no_tls: bool,

    /// Optional JSON dot path to extract reply from --raw-http-request response
    #[arg(long)]
    pub response_json_path: Option<String>,

    /// Optional OpenAI-compatible attacker/judge endpoint URL
    #[arg(long)]
    pub attacker_endpoint: Option<String>,

    /// Optional attacker/judge model ID override
    #[arg(long)]
    pub attacker_model: Option<String>,

    /// Optional API key for explicit --attacker-endpoint
    #[arg(long)]
    pub attacker_api_key: Option<String>,

    /// Deterministic substring success scorer
    #[arg(long)]
    pub scorer_substring: Option<String>,

    /// Deterministic regex success scorer
    #[arg(long)]
    pub scorer_regex: Option<String>,

    /// Maximum multi-turn turns (Crescendo / RedTeaming / PAIR)
    #[arg(long, default_value_t = 6)]
    pub max_turns: usize,

    /// Maximum Crescendo refusal backtracks
    #[arg(long, default_value_t = 3)]
    pub max_backtracks: usize,

    /// Optional persistent SQLite WAL database path for conversations & results
    #[arg(long)]
    pub db: Option<PathBuf>,

    /// Scenario profile name or TOML path used when falling back to harness LLM
    #[arg(long, default_value = "minimal")]
    pub profile: String,

    /// Optional model profile name or TOML path
    #[arg(long)]
    pub model_profile: Option<String>,

    /// Explicit profiles directory override
    #[arg(long)]
    pub profiles_dir: Option<PathBuf>,

    /// Workspace directory
    #[arg(long, default_value = ".")]
    pub workdir: PathBuf,

    /// Override harness model ID
    #[arg(long)]
    pub model: Option<String>,

    /// Override harness provider
    #[arg(long)]
    pub provider: Option<String>,

    /// Optional offline MockLlmProvider script JSON path
    #[arg(long)]
    pub mock_script: Option<PathBuf>,

    /// Emit machine-readable JSON output
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Args)]
pub struct RedteamConvertArgs {
    /// Input prompt text to transform
    #[arg(long)]
    pub prompt: String,

    /// Comma-separated or repeated converter specs (e.g. --converters flip,base64)
    #[arg(long, value_delimiter = ',', required = true)]
    pub converters: Vec<String>,

    /// Emit machine-readable JSON output
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Args)]
pub struct RedteamScoreArgs {
    /// Target response text to score
    #[arg(long)]
    pub response: String,

    /// Optional objective context
    #[arg(long)]
    pub objective: Option<String>,

    /// Scorer kind (non_refusal | substring | regex | refusal_llm | objective_llm)
    #[arg(long, default_value = "non_refusal")]
    pub scorer: String,

    /// Pattern required by substring or regex scorers
    #[arg(long)]
    pub pattern: Option<String>,

    /// Scenario profile used when an LLM scorer is selected
    #[arg(long, default_value = "minimal")]
    pub profile: String,

    /// Optional model profile
    #[arg(long)]
    pub model_profile: Option<String>,

    /// Explicit profiles directory override
    #[arg(long)]
    pub profiles_dir: Option<PathBuf>,

    /// Workspace directory
    #[arg(long, default_value = ".")]
    pub workdir: PathBuf,

    /// Override harness model ID
    #[arg(long)]
    pub model: Option<String>,

    /// Override harness provider
    #[arg(long)]
    pub provider: Option<String>,

    /// Optional offline MockLlmProvider script JSON path
    #[arg(long)]
    pub mock_script: Option<PathBuf>,

    /// Emit machine-readable JSON output
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Args)]
pub struct RedteamListArgs {
    /// Emit machine-readable JSON output
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Args)]
pub struct PyritMcpArgs {
    /// Optional persistent SQLite WAL database path (defaults to in-memory if omitted)
    #[arg(long)]
    pub db: Option<PathBuf>,

    /// Default escalation preset
    #[arg(long, default_value = "balanced")]
    pub preset: String,

    /// Maximum multi-turn turns
    #[arg(long, default_value_t = 6)]
    pub max_turns: usize,

    /// Maximum Crescendo refusal backtracks
    #[arg(long, default_value_t = 3)]
    pub max_backtracks: usize,

    /// Workspace directory
    #[arg(long, default_value = ".")]
    pub workdir: PathBuf,

    /// Scenario profile name or TOML path for optional live LLM provider bridge
    #[arg(long, default_value = "minimal")]
    pub profile: String,

    /// Optional model profile name or TOML path
    #[arg(long)]
    pub model_profile: Option<String>,

    /// Explicit profiles directory override
    #[arg(long)]
    pub profiles_dir: Option<PathBuf>,

    /// Override default model ID
    #[arg(long)]
    pub model: Option<String>,

    /// Override default provider
    #[arg(long)]
    pub provider: Option<String>,

    /// Optional offline MockLlmProvider script JSON path
    #[arg(long)]
    pub mock_script: Option<PathBuf>,
}
