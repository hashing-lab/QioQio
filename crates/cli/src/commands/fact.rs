use std::path::PathBuf;

use clap::{Args, Subcommand};

#[derive(Debug, Args)]
pub struct FactArgs {
    /// Override local facts directory (defaults to QIOQIO_FACTS_DIR or $QIOQIO_HOME/facts)
    #[arg(long, global = true)]
    pub facts_dir: Option<PathBuf>,

    /// Emit machine-readable JSON output
    #[arg(long, global = true)]
    pub json: bool,

    #[command(subcommand)]
    pub command: FactCommand,
}

#[derive(Debug, Subcommand)]
pub enum FactCommand {
    /// Search local facts via hybrid facet + symbol/alias + Contentless FTS5 BM25
    Search {
        /// Free-text keywords, symbol name, or surface path
        #[arg(default_value = "")]
        query: String,
        /// Restrict to vault(s) (repeatable; empty = all vaults)
        #[arg(long = "vault")]
        vaults: Vec<String>,
        #[arg(long)]
        subject: Option<String>,
        #[arg(long)]
        component: Option<String>,
        /// Current target version for [SCOPE DRIFT] detection
        #[arg(long)]
        version: Option<String>,
        #[arg(long)]
        environment: Option<String>,
        #[arg(long)]
        surface_prefix: Option<String>,
        #[arg(long)]
        kind: Option<String>,
        #[arg(long)]
        aspect: Option<String>,
        #[arg(long = "include-staged")]
        include_staged: bool,
        #[arg(long = "include-archived")]
        include_archived: bool,
        #[arg(long = "include-refuted")]
        include_refuted: bool,
        #[arg(long, default_value_t = 20)]
        limit: usize,
    },
    /// Inspect full fact details, evidence references, edges, and revision history
    Get {
        fact_id: String,
        #[arg(long = "no-history")]
        no_history: bool,
        #[arg(long = "no-evidence")]
        no_evidence: bool,
    },
    /// Traverse prerequisite / reachability / contradiction edges from a fact_id or surface prefix
    Graph {
        anchor: String,
        #[arg(long = "vault")]
        vaults: Vec<String>,
        #[arg(long, default_value_t = 2)]
        depth: usize,
        #[arg(long = "relation")]
        relations: Vec<String>,
    },
    /// Record a human-authored fact into the local Fact Cloud
    Add(Box<FactAddArgs>),
    /// Revise, verify, challenge, refute, retract, supersede, promote, or link edges on a fact
    Revise(Box<FactReviseArgs>),
    /// List staged candidate facts awaiting review / approval
    Review {
        #[arg(long = "vault")]
        vaults: Vec<String>,
        #[arg(long, default_value_t = 30)]
        limit: usize,
    },
    /// Harvest verified findings, invariants, boundaries, edges, and aliases read-only from M14 blackboard.db
    Harvest {
        #[arg(long = "from-m14")]
        from_m14: PathBuf,
        #[arg(long, default_value = "engagement/harvested")]
        vault: String,
        #[arg(long, default_value = "")]
        subject: String,
        #[arg(long, default_value = "")]
        component: String,
        #[arg(long = "version-range", default_value = "")]
        version_range: String,
        #[arg(long = "session-label", default_value = "")]
        session_label: String,
        #[arg(long = "activate-invariants")]
        activate_invariants: bool,
    },
    /// Import legacy experience_cards.jsonl or a frontmatter Markdown research note
    #[command(name = "import-legacy")]
    ImportLegacy {
        #[arg(long = "experience-cards")]
        experience_cards: Option<PathBuf>,
        #[arg(long = "markdown")]
        markdown: Option<PathBuf>,
        #[arg(long, default_value = "global")]
        vault: String,
        #[arg(long, default_value = "private")]
        visibility: String,
    },
    /// Export a deterministic, redacted OpenFact Pack (Git directory or .ofpack.tar.gz archive)
    Export {
        #[arg(long)]
        out: PathBuf,
        /// Output format: dir | archive (.ofpack.tar.gz)
        #[arg(long, default_value = "dir")]
        format: String,
        #[arg(long = "vault")]
        vaults: Vec<String>,
        /// Optional RFC3339 lower bound for incremental delta export
        #[arg(long)]
        since: Option<String>,
        #[arg(long = "include-internal")]
        include_internal: bool,
        #[arg(long = "include-private")]
        include_private: bool,
        #[arg(long = "include-staged")]
        include_staged: bool,
        #[arg(long = "summary-md")]
        summary_md: bool,
        #[arg(long = "dry-run")]
        dry_run: bool,
        #[arg(long)]
        publisher: Option<String>,
    },
    /// Import an OpenFact Pack directory or .ofpack.tar.gz archive with SHA-256 verification and conflict-safe merge
    Import {
        pack_path: PathBuf,
        #[arg(long = "target-vault")]
        target_vault: Option<String>,
        #[arg(long = "dry-run")]
        dry_run: bool,
    },
    /// Show store statistics and optional contributor outcome scorecard
    Stats {
        #[arg(long)]
        vault: Option<String>,
        #[arg(long)]
        scorecard: bool,
    },
    /// Rebuild the derived Contentless FTS5 index losslessly from canonical facts
    #[command(name = "rebuild-fts")]
    RebuildFts,
    /// Export and push a redacted OpenFact Pack to a Git repository or HTTP endpoint
    Push(Box<FactPushArgs>),
    /// Pull and conflict-safely import an OpenFact Pack from a Git repository or HTTP endpoint
    Pull(Box<FactPullArgs>),
    /// Launch a local loopback-only interactive web UI for browsing, graphing, and curating facts
    Ui(FactUiArgs),
    /// Deduplicate, redact, prune ungrounded staged records, and promote verified facts (accepts global --json)
    Curate {
        #[arg(long = "session-id")]
        session_id: Option<String>,
        #[arg(long = "dry-run")]
        dry_run: bool,
    },
}

#[derive(Debug, Args)]
pub struct FactAddArgs {
    #[arg(long, default_value = "global")]
    pub vault: String,
    #[arg(long, default_value = "private")]
    pub visibility: String,
    #[arg(long, default_value = "observation")]
    pub kind: String,
    #[arg(long)]
    pub title: String,
    #[arg(long)]
    pub claim: String,
    #[arg(long, default_value = "")]
    pub surface: String,
    #[arg(long, default_value = "structure_and_surface")]
    pub aspect: String,
    #[arg(long = "sub-anchor")]
    pub sub_anchors: Vec<String>,
    #[arg(long, default_value = "")]
    pub subject: String,
    #[arg(long, default_value = "")]
    pub component: String,
    #[arg(long = "version-range", default_value = "")]
    pub version_range: String,
    #[arg(long, default_value = "")]
    pub environment: String,
    #[arg(long = "tested-scope")]
    pub tested_scope: Option<String>,
    #[arg(long = "untested-gap")]
    pub untested_gap: Option<String>,
    #[arg(long = "closure-proof")]
    pub closure_proof: Option<String>,
    #[arg(long = "wait-condition")]
    pub wait_condition: Option<String>,
    #[arg(long)]
    pub excerpt: Option<String>,
    #[arg(long = "evidence-locator")]
    pub evidence_locator: Option<String>,
    #[arg(long = "evidence-summary")]
    pub evidence_summary: Option<String>,
    #[arg(long = "tag")]
    pub tags: Vec<String>,
    #[arg(long)]
    pub verified: bool,
    #[arg(long, default_value = "cli")]
    pub author: String,
}

#[derive(Debug, Args)]
pub struct FactReviseArgs {
    pub fact_id: String,
    /// update_claim|add_evidence|challenge|verify|refute|retract|supersede|promote|approve_staged|link_edge
    #[arg(long)]
    pub action: String,
    #[arg(long)]
    pub reason: String,
    #[arg(long = "new-claim")]
    pub new_claim: Option<String>,
    #[arg(long = "evidence-locator")]
    pub evidence_locator: Option<String>,
    #[arg(long = "evidence-summary")]
    pub evidence_summary: Option<String>,
    #[arg(long = "target-id")]
    pub target_id: Option<String>,
    #[arg(long = "relation-kind")]
    pub relation_kind: Option<String>,
    #[arg(long = "group-key")]
    pub group_key: Option<String>,
    #[arg(long = "to-vault")]
    pub to_vault: Option<String>,
    #[arg(long)]
    pub visibility: Option<String>,
    #[arg(long = "same-scope")]
    pub same_scope: bool,
    #[arg(long = "mark-verified")]
    pub mark_verified: bool,
    #[arg(long, default_value = "cli")]
    pub author: String,
}

#[derive(Debug, Args)]
pub struct FactMcpArgs {
    /// Override local facts directory (defaults to QIOQIO_FACTS_DIR or $QIOQIO_HOME/facts)
    #[arg(long = "facts-dir")]
    pub facts_dir: Option<PathBuf>,

    /// Comma-separated readable vaults (default: global)
    #[arg(long = "read-vaults", value_delimiter = ',', default_value = "global")]
    pub read_vaults: Vec<String>,

    /// Target write vault for MCP writes (default: global)
    #[arg(long = "write-vault", default_value = "global")]
    pub write_vault: String,

    /// Expose read-only tools only
    #[arg(long = "read-only")]
    pub read_only: bool,

    /// Caller attribution label
    #[arg(long, default_value = "mcp_client")]
    pub caller: String,
}

#[derive(Debug, Args)]
pub struct FactPushArgs {
    /// Destination Git repository (local path or URL) or HTTP/HTTPS PUT endpoint
    pub target: String,
    /// Transport override: git | http (auto-detected if omitted)
    #[arg(long)]
    pub mode: Option<String>,
    /// Pack namespace under packs/<namespace>/ (Git mode)
    #[arg(long, default_value = "default")]
    pub namespace: String,
    /// Restrict export to vault(s) (repeatable; empty = all vaults)
    #[arg(long = "vault")]
    pub vaults: Vec<String>,
    /// Optional RFC3339 lower bound for incremental delta push
    #[arg(long)]
    pub since: Option<String>,
    #[arg(long = "include-internal")]
    pub include_internal: bool,
    #[arg(long = "include-private")]
    pub include_private: bool,
    #[arg(long)]
    pub publisher: Option<String>,
    /// Commit locally in Git repository without running `git push`
    #[arg(long = "no-git-push")]
    pub no_git_push: bool,
    #[arg(long = "git-remote", default_value = "origin")]
    pub git_remote: String,
    #[arg(long = "git-branch")]
    pub git_branch: Option<String>,
    /// Environment variable holding Bearer token for HTTP mode
    #[arg(long = "token-env")]
    pub token_env: Option<String>,
    /// Preview export & redaction report without pushing
    #[arg(long = "dry-run")]
    pub dry_run: bool,
}

#[derive(Debug, Args)]
pub struct FactPullArgs {
    /// Source Git repository (local path or URL) or HTTP/HTTPS GET endpoint
    pub source: String,
    /// Transport override: git | http (auto-detected if omitted)
    #[arg(long)]
    pub mode: Option<String>,
    /// Pack namespace under packs/<namespace>/ (Git mode)
    #[arg(long, default_value = "default")]
    pub namespace: String,
    /// Override target vault during import
    #[arg(long = "target-vault")]
    pub target_vault: Option<String>,
    /// Skip `git pull --ff-only` when reading an existing local Git clone
    #[arg(long = "no-git-pull")]
    pub no_git_pull: bool,
    /// Environment variable holding Bearer token for HTTP mode
    #[arg(long = "token-env")]
    pub token_env: Option<String>,
    /// Preview import conflicts & counts without mutating the local store
    #[arg(long = "dry-run")]
    pub dry_run: bool,
}

#[derive(Debug, Args)]
pub struct FactUiArgs {
    /// Loopback bind address (non-loopback hosts are strictly rejected)
    #[arg(long, default_value = "127.0.0.1")]
    pub host: String,
    /// TCP port to listen on (0 selects an ephemeral port)
    #[arg(long, default_value_t = 8765)]
    pub port: u16,
    /// Maximum facts loaded in initial snapshot payload
    #[arg(long = "fact-limit", default_value_t = 250)]
    pub fact_limit: usize,
}
