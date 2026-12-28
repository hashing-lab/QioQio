use std::path::PathBuf;

use clap::{Args, Subcommand, ValueEnum};

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum CliCapScope {
    Global,
    Project,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum CliCapScopeFilter {
    All,
    Global,
    Project,
    External,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum CliMcpTransport {
    Stdio,
    #[value(name = "streamable_http", alias = "http", alias = "streamable-http")]
    StreamableHttp,
    Sse,
}

#[derive(Debug, Args)]
pub struct SkillArgs {
    /// Working directory for project-scoped operations (defaults to current directory)
    #[arg(long, global = true)]
    pub workdir: Option<PathBuf>,

    /// Emit machine-readable JSON output
    #[arg(long, global = true)]
    pub json: bool,

    #[command(subcommand)]
    pub op: SkillSubcommand,
}

#[derive(Debug, Subcommand)]
pub enum SkillSubcommand {
    /// List discovered skills across project, global, and external read-only roots
    List {
        /// Filter by scope/source
        #[arg(long, value_enum, default_value = "all")]
        scope: CliCapScopeFilter,
    },
    /// Import or install skill(s) from a local folder, SKILL.md, .zip archive, or GitHub/Git/HTTPS URL
    Add {
        /// Local directory, SKILL.md/.md file, .zip path, `owner/repo`, or HTTPS URL
        source: String,
        /// Target QioQio scope
        #[arg(long, value_enum, default_value = "global")]
        scope: CliCapScope,
        /// Select specific skill slug(s)/rel_path(s) when source contains multiple skills
        #[arg(long = "skill")]
        skills: Vec<String>,
        /// Install all discovered skills in a multi-skill source without filtering
        #[arg(long)]
        all: bool,
        /// Preview discovered candidates without installing
        #[arg(long)]
        preview: bool,
        /// Overwrite existing skill(s) with the same slug in the target scope
        #[arg(long, conflicts_with = "rename")]
        overwrite: bool,
        /// Auto-rename conflicting skill slugs (e.g. name-2)
        #[arg(long, conflicts_with = "overwrite")]
        rename: bool,
    },
    /// Create a new blank or custom QioQio-managed SKILL.md
    New {
        /// Filesystem-safe skill slug
        slug: String,
        /// Optional display name (defaults to slug)
        #[arg(long)]
        name: Option<String>,
        /// Short description in YAML frontmatter
        #[arg(long, default_value = "")]
        description: String,
        /// Optional markdown body
        #[arg(long)]
        body: Option<String>,
        /// Target scope
        #[arg(long, value_enum, default_value = "global")]
        scope: CliCapScope,
        /// Overwrite if slug already exists
        #[arg(long)]
        overwrite: bool,
    },
    /// Copy a scanned external/workspace skill into QioQio-managed storage (external stays read-only)
    Copy {
        /// Skill name or slug to copy
        name: String,
        /// Target QioQio scope
        #[arg(long, value_enum, default_value = "global")]
        scope: CliCapScope,
        /// Overwrite if slug already exists
        #[arg(long, conflicts_with = "rename")]
        overwrite: bool,
        /// Auto-rename if slug already exists
        #[arg(long, conflicts_with = "overwrite")]
        rename: bool,
    },
    /// Show metadata and SKILL.md contents for a skill
    Show {
        /// Skill name or slug
        name: String,
    },
    /// Enable a skill for the specified scope
    Enable {
        /// Skill name or slug
        name: String,
        #[arg(long, value_enum, default_value = "global")]
        scope: CliCapScope,
    },
    /// Disable a skill for the specified scope without deleting it
    Disable {
        /// Skill name or slug
        name: String,
        #[arg(long, value_enum, default_value = "global")]
        scope: CliCapScope,
    },
    /// Delete a QioQio-owned skill (refuses read-only external skills)
    Remove {
        /// Skill slug
        slug: String,
        #[arg(long, value_enum, default_value = "global")]
        scope: CliCapScope,
    },
    /// Check remote-installed QioQio skills for upstream SKILL.md updates
    #[command(name = "check-updates")]
    CheckUpdates,
    /// Apply upstream updates to a specific remote-installed skill or `--all`
    Update {
        /// Target skill slug (omit when passing `--all`)
        slug: Option<String>,
        /// Update all tracked skills that have upstream updates available
        #[arg(long)]
        all: bool,
    },
}

#[derive(Debug, Args)]
pub struct McpArgs {
    /// Working directory for project-scoped operations (defaults to current directory)
    #[arg(long, global = true)]
    pub workdir: Option<PathBuf>,

    /// Emit machine-readable JSON output
    #[arg(long, global = true)]
    pub json: bool,

    #[command(subcommand)]
    pub op: McpSubcommand,
}

#[derive(Debug, Subcommand)]
pub enum McpSubcommand {
    /// List configured and externally discovered MCP servers + project trust status
    List {
        /// Filter by scope/source
        #[arg(long, value_enum, default_value = "all")]
        scope: CliCapScopeFilter,
    },
    /// Add or update an MCP server (stdio, streamable_http, or sse); secrets go to 0600 mcp-secrets.json
    Add {
        /// Unique MCP server name
        name: String,
        /// Target scope (global `$QIOQIO_HOME/mcp.json` or project `.mcp.json`)
        #[arg(long, value_enum, default_value = "global")]
        scope: CliCapScope,
        /// Transport protocol (auto-inferred from --command / --url if omitted)
        #[arg(long, value_enum)]
        transport: Option<CliMcpTransport>,
        /// Executable command for stdio transport
        #[arg(long)]
        command: Option<String>,
        /// Command arguments for stdio transport (repeatable)
        #[arg(long = "arg")]
        args: Vec<String>,
        /// Working directory for stdio transport
        #[arg(long)]
        cwd: Option<String>,
        /// Endpoint URL for streamable_http or sse transport
        #[arg(long)]
        url: Option<String>,
        /// Environment variables `KEY=VALUE` (stored privately in 0600 mcp-secrets.json) or `KEY`
        #[arg(long = "env")]
        envs: Vec<String>,
        /// HTTP headers `Header=Value` (stored privately in 0600 mcp-secrets.json)
        #[arg(long = "header")]
        headers: Vec<String>,
        /// Optional prefix prepended to exposed tool names
        #[arg(long = "tool-prefix")]
        tool_prefix: Option<String>,
        /// Register exposed tools as deferred (loaded via tool_search)
        #[arg(long)]
        deferred: bool,
        /// Opt-in ACP target agents to receive this MCP via `session/new` (e.g. claude-code, codex, *)
        #[arg(long = "target-agent")]
        target_agents: Vec<String>,
        /// Optional human-readable note
        #[arg(long)]
        note: Option<String>,
        /// Overwrite if a server with the same name already exists in target scope
        #[arg(long)]
        overwrite: bool,
    },
    /// Import MCP server(s) from a JSON file or stdin (`-`) compatible with Claude/Cursor `.mcp.json`
    Import {
        /// Path to JSON file or `-` to read from stdin
        source: String,
        /// Target scope
        #[arg(long, value_enum, default_value = "global")]
        scope: CliCapScope,
        /// Import only specific server name(s)
        #[arg(long = "server")]
        servers: Vec<String>,
        /// Import all parsed servers
        #[arg(long)]
        all: bool,
        /// Preview parsed servers without writing
        #[arg(long)]
        preview: bool,
        /// Overwrite conflicting server names
        #[arg(long, conflicts_with = "rename")]
        overwrite: bool,
        /// Auto-rename conflicting server names
        #[arg(long, conflicts_with = "overwrite")]
        rename: bool,
    },
    /// Copy a read-only external agent MCP server into QioQio-managed storage
    Copy {
        /// External MCP server name
        name: String,
        #[arg(long, value_enum, default_value = "global")]
        scope: CliCapScope,
        #[arg(long, conflicts_with = "rename")]
        overwrite: bool,
        #[arg(long, conflicts_with = "overwrite")]
        rename: bool,
    },
    /// Enable a QioQio-managed MCP server
    Enable {
        name: String,
        #[arg(long, value_enum, default_value = "global")]
        scope: CliCapScope,
    },
    /// Disable a QioQio-managed MCP server without deleting it
    Disable {
        name: String,
        #[arg(long, value_enum, default_value = "global")]
        scope: CliCapScope,
    },
    /// Delete a QioQio-managed MCP server and its private secrets
    Remove {
        name: String,
        #[arg(long, value_enum, default_value = "global")]
        scope: CliCapScope,
    },
    /// Manage `0600` private env/header secrets for an MCP server
    Secret {
        #[command(subcommand)]
        op: McpSecretSubcommand,
    },
    /// Probe an MCP server live (initialize + tools/resources/prompts discovery + latency)
    Test {
        /// MCP server name to test
        name: String,
        /// Optional scope disambiguation
        #[arg(long, value_enum)]
        scope: Option<CliCapScope>,
    },
    /// Inspect, trust, or revoke trust for the project workspace `.mcp.json`
    Trust {
        /// Only report current trust status without changing the trust ledger
        #[arg(long)]
        status: bool,
        /// Revoke machine-local trust for the project `.mcp.json`
        #[arg(long)]
        revoke: bool,
    },
}

#[derive(Debug, Subcommand)]
pub enum McpSecretSubcommand {
    /// List stored secret key names (never prints secret values)
    List {
        name: String,
        #[arg(long, value_enum, default_value = "global")]
        scope: CliCapScope,
    },
    /// Set env and/or header secret values (`KEY=VALUE`) in `0600` `$QIOQIO_HOME/mcp-secrets.json`
    Set {
        name: String,
        #[arg(long, value_enum, default_value = "global")]
        scope: CliCapScope,
        #[arg(long = "env")]
        envs: Vec<String>,
        #[arg(long = "header")]
        headers: Vec<String>,
    },
    /// Remove stored env and/or header secret keys (or `--all`)
    Unset {
        name: String,
        #[arg(long, value_enum, default_value = "global")]
        scope: CliCapScope,
        #[arg(long = "env")]
        env_keys: Vec<String>,
        #[arg(long = "header")]
        header_keys: Vec<String>,
        #[arg(long)]
        all: bool,
    },
}
