use std::path::PathBuf;

use clap::{Args, Subcommand};

#[derive(Debug, Args)]
pub struct AssetArgs {
    /// Workspace/project root directory (used to resolve Project Asset Space `.qioqio/assets`)
    #[arg(long, global = true, default_value = ".")]
    pub workdir: PathBuf,

    /// Explicit session directory (or QIOQIO_ASSET_SESSION_DIR; defaults to <session_dir>/assets)
    #[arg(long = "session-dir", global = true)]
    pub session_dir: Option<PathBuf>,

    /// Emit machine-readable JSON output
    #[arg(long, global = true)]
    pub json: bool,

    #[command(subcommand)]
    pub command: AssetCommand,
}

#[derive(Debug, Subcommand)]
pub enum AssetCommand {
    /// Create/store a new asset in Global, Project, or Session Asset Space
    Put(Box<AssetPutArgs>),
    /// Update metadata, tags, attrs, status, inline content, or sensitivity on an existing asset
    Update(Box<AssetUpdateArgs>),
    /// List assets in one or all scopes
    List {
        /// Scope to list: all | global | project | session
        #[arg(long, default_value = "all")]
        scope: String,
        #[arg(long)]
        kind: Option<String>,
        #[arg(long)]
        status: Option<String>,
        #[arg(long, default_value_t = 50)]
        limit: usize,
    },
    /// Search assets using Contentless FTS5 + structured facet filters
    Search {
        /// Search query text (empty lists recent matches)
        #[arg(default_value = "")]
        query: String,
        /// Scope to search: all | global | project | session
        #[arg(long, default_value = "all")]
        scope: String,
        #[arg(long)]
        kind: Option<String>,
        #[arg(long)]
        status: Option<String>,
        #[arg(long = "tag")]
        tags: Vec<String>,
        /// Optional sensitivity filter: normal | secret
        #[arg(long)]
        sensitivity: Option<String>,
        #[arg(long, default_value_t = 20)]
        limit: usize,
    },
    /// Show full metadata, inbound/outbound links, and local_path for an asset
    Show {
        asset_id: String,
        /// Scope to inspect: all | global | project | session
        #[arg(long, default_value = "all")]
        scope: String,
    },
    /// Create or update a directed AssetLink between two assets
    Link {
        #[arg(long)]
        src: String,
        #[arg(long)]
        rel: String,
        #[arg(long)]
        dst: String,
        #[arg(long, default_value = "discovered")]
        state: String,
        #[arg(long)]
        evidence: Option<String>,
        #[arg(long, default_value = "")]
        note: String,
        /// Scope containing the linked assets: session | project | global
        #[arg(long, default_value = "session")]
        scope: String,
    },
    /// Remove a single directed AssetLink by link ID
    Unlink {
        link_id: String,
        /// Scope containing the link: session | project | global
        #[arg(long, default_value = "session")]
        scope: String,
    },
    /// Query the directed AssetLink coverage matrix
    Matrix {
        #[arg(long = "src-kind")]
        src_kind: Option<String>,
        #[arg(long = "dst-kind")]
        dst_kind: Option<String>,
        #[arg(long)]
        rel: Option<String>,
        #[arg(long)]
        state: Option<String>,
        #[arg(long = "include-unlinked")]
        include_unlinked: bool,
        /// Scope to inspect: session | project | global | all
        #[arg(long, default_value = "session")]
        scope: String,
    },
    /// Inspect a bounded multi-hop directed subgraph or whole-scope topology
    Graph {
        /// Optional root asset ID (omit for whole-scope topology)
        #[arg(long)]
        root: Option<String>,
        /// Traversal direction: outbound | inbound | both
        #[arg(long, default_value = "both")]
        direction: String,
        #[arg(long = "max-depth", default_value_t = 3)]
        max_depth: usize,
        #[arg(long = "max-nodes", default_value_t = 64)]
        max_nodes: usize,
        #[arg(long)]
        kind: Option<String>,
        #[arg(long)]
        rel: Option<String>,
        #[arg(long = "state")]
        states: Vec<String>,
        #[arg(long = "exclude-state")]
        exclude_states: Vec<String>,
        /// Scope to inspect: session | project | global
        #[arg(long, default_value = "session")]
        scope: String,
    },
    /// Find the deterministic BFS shortest path between two linked assets
    Path {
        #[arg(long = "from")]
        from: String,
        #[arg(long = "to")]
        to: String,
        /// Traversal direction: outbound | inbound | both
        #[arg(long, default_value = "outbound")]
        direction: String,
        #[arg(long = "max-depth", default_value_t = 6)]
        max_depth: usize,
        #[arg(long = "rel")]
        rels: Vec<String>,
        #[arg(long = "state")]
        states: Vec<String>,
        #[arg(long = "exclude-state")]
        exclude_states: Vec<String>,
        /// Scope to inspect: session | project | global
        #[arg(long, default_value = "session")]
        scope: String,
    },
    /// Promote a normal-sensitivity asset across scopes (rejects sensitivity=secret)
    Promote {
        asset_id: String,
        /// Source scope: session | project
        #[arg(long = "from", default_value = "session")]
        from: String,
        /// Destination scope: project | global | fact_cloud
        #[arg(long = "to")]
        to: String,
        /// Optional Fact Cloud directory override when --to fact_cloud
        #[arg(long = "facts-dir")]
        facts_dir: Option<PathBuf>,
    },
    /// Delete an asset and any unreferenced managed blob
    Delete {
        asset_id: String,
        /// Scope containing the asset: session | project | global
        #[arg(long, default_value = "session")]
        scope: String,
    },
    /// Batch-import structured CSV / JSON / JSONL records into Asset Space with upsert & graph links
    Import(Box<AssetImportArgs>),
    /// Export matching assets (or a rooted N-hop subgraph) as CSV or JSONL
    Export(Box<AssetExportArgs>),
}

#[derive(Debug, Args)]
pub struct AssetImportArgs {
    /// Source CSV, JSON, or JSONL file path
    #[arg(long)]
    pub file: PathBuf,
    /// Target scope: global | project | session
    #[arg(long, default_value = "project")]
    pub scope: String,
    /// Input format: auto | csv | json | jsonl
    #[arg(long, default_value = "auto")]
    pub format: String,
    /// Optional JSON StructuredImportSpec mapping template file for multi-node/edge extraction
    #[arg(long)]
    pub template: Option<PathBuf>,
    /// Asset kind for simple single-node import (default: entity)
    #[arg(long, default_value = "entity")]
    pub kind: String,
    /// Title column name for simple single-node import (defaults to first column)
    #[arg(long = "title-col")]
    pub title_col: Option<String>,
    /// Optional subtype written into attrs_json["type"]
    #[arg(long = "type")]
    pub subtype: Option<String>,
    /// Optional attrs_json key used for deterministic upsert deduplication
    #[arg(long = "dedup-attr")]
    pub dedup_attr: Option<String>,
    /// Static tags applied to every imported node (repeatable)
    #[arg(long = "tag")]
    pub tags: Vec<String>,
}

#[derive(Debug, Args)]
pub struct AssetExportArgs {
    /// Destination output file path
    #[arg(long)]
    pub out: PathBuf,
    /// Scope to export: all | session | project | global
    #[arg(long, default_value = "project")]
    pub scope: String,
    /// Output format: csv | jsonl
    #[arg(long, default_value = "csv")]
    pub format: String,
    #[arg(long)]
    pub kind: Option<String>,
    /// Filter by attrs_json key=value (repeatable)
    #[arg(long = "attr")]
    pub attrs: Vec<String>,
    /// Filter by tag (repeatable)
    #[arg(long = "tag")]
    pub tags: Vec<String>,
    /// Optional root asset ID to export only its N-hop connected subgraph
    #[arg(long)]
    pub root: Option<String>,
    /// Max traversal hops when --root is set
    #[arg(long = "max-depth", default_value_t = 3)]
    pub max_depth: usize,
    /// Explicit CSV attribute columns to include (defaults to all discovered attrs)
    #[arg(long = "col")]
    pub columns: Vec<String>,
    /// Explicitly include Sensitivity::Secret assets (excluded by default)
    #[arg(long = "include-secrets")]
    pub include_secrets: bool,
}

#[derive(Debug, Args)]
pub struct AssetUpdateArgs {
    pub asset_id: String,
    /// Scope containing the asset: session | project | global
    #[arg(long, default_value = "session")]
    pub scope: String,
    /// Optional new asset kind: file | image | document | snippet | note | entity
    #[arg(long)]
    pub kind: Option<String>,
    #[arg(long)]
    pub title: Option<String>,
    #[arg(long)]
    pub summary: Option<String>,
    #[arg(long)]
    pub content: Option<String>,
    #[arg(long = "mime", alias = "mime-type")]
    pub mime_type: Option<String>,
    /// JSON object of structured attributes
    #[arg(long)]
    pub attrs: Option<String>,
    /// Replaces tags when provided (repeatable)
    #[arg(long = "tag")]
    pub tags: Vec<String>,
    #[arg(long)]
    pub status: Option<String>,
    /// Optional sensitivity upgrade (`secret` only allowed in session scope; downgrades blocked)
    #[arg(long)]
    pub sensitivity: Option<String>,
}

#[derive(Debug, Args)]
pub struct AssetPutArgs {
    /// Target scope: global | project | session
    #[arg(long, default_value = "session")]
    pub scope: String,
    /// Asset kind: file | image | document | snippet | note | entity
    #[arg(long)]
    pub kind: String,
    #[arg(long)]
    pub title: String,
    #[arg(long, default_value = "")]
    pub summary: String,
    /// File path to store as managed_blob (or external_ref with --external)
    #[arg(long)]
    pub file: Option<PathBuf>,
    /// Store --file as external_ref rather than copying into managed_blob
    #[arg(long)]
    pub external: bool,
    /// Inline text content (or text payload when --file is omitted)
    #[arg(long)]
    pub content: Option<String>,
    #[arg(long = "mime-type")]
    pub mime_type: Option<String>,
    /// Structured JSON object attributes
    #[arg(long)]
    pub attrs: Option<String>,
    #[arg(long = "tag")]
    pub tags: Vec<String>,
    #[arg(long)]
    pub status: Option<String>,
    /// Sensitivity boundary: normal (default) | secret (session-only)
    #[arg(long, default_value = "normal")]
    pub sensitivity: String,
    /// Idempotently upsert/merge into an existing matching asset instead of creating a duplicate
    #[arg(long)]
    pub upsert: bool,
    /// Attribute key used for --upsert matching (defaults to kind + title)
    #[arg(long = "upsert-attr")]
    pub upsert_attr: Option<String>,
}
