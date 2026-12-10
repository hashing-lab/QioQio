use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Result, bail};
use qioqio_adapters::BlackboardMcpServer;
use qioqio_core::{
    AgentId, BlackboardEntry, BlackboardEntryKind, BlackboardLayer, BlackboardQuery,
    BlackboardStore, IntentClaim,
};
use qioqio_plugins::m04_state_blackboard::{
    JsonlGitConfig, JsonlGitStore, SqliteWalStore, clamp_intent_lease_secs,
};
use qioqio_profiles::BlackboardBackend;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use crate::commands::{BbArgs, BbMcpArgs, BbSubcommand};

pub(crate) fn resolve_blackboard_path(
    env_override: Option<PathBuf>,
    session_dir: &Path,
    backend: BlackboardBackend,
) -> PathBuf {
    if let Some(p) = env_override
        && !p.as_os_str().is_empty()
    {
        return p;
    }
    match backend {
        BlackboardBackend::SqliteWal => session_dir.join("blackboard.sqlite"),
        BlackboardBackend::JsonlGit | BlackboardBackend::InMemory => {
            session_dir.join("blackboard.jsonl")
        }
    }
}

pub(crate) fn open_blackboard_store(
    backend: BlackboardBackend,
    path: &Path,
) -> Result<Arc<dyn BlackboardStore>> {
    match backend {
        BlackboardBackend::JsonlGit => {
            let store = JsonlGitStore::open(JsonlGitConfig::new(path))?;
            Ok(Arc::new(store))
        }
        BlackboardBackend::SqliteWal => {
            let store = SqliteWalStore::open(path)?;
            Ok(Arc::new(store))
        }
        BlackboardBackend::InMemory => Ok(Arc::new(qioqio_core::InMemoryBlackboardStore::new())),
    }
}

/// A hot scenario switch keeps the session's existing store. Prefer it when the
/// launcher selected a different backend and has no explicit path override.
pub(crate) fn existing_session_blackboard(
    session_dir: &Path,
    path: &Path,
) -> Option<(PathBuf, BlackboardBackend)> {
    if path.exists() || std::env::var_os("QIOQIO_BLACKBOARD_PATH").is_some() {
        return None;
    }
    [BlackboardBackend::SqliteWal, BlackboardBackend::JsonlGit]
        .into_iter()
        .find_map(|backend| {
            let candidate = resolve_blackboard_path(None, session_dir, backend);
            candidate.is_file().then_some((candidate, backend))
        })
}

fn parse_backend_alias(raw: &str) -> Result<BlackboardBackend> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "jsonl" | "jsonl_git" => Ok(BlackboardBackend::JsonlGit),
        "sqlite" | "sqlite_wal" => Ok(BlackboardBackend::SqliteWal),
        "in_memory" | "memory" => Ok(BlackboardBackend::InMemory),
        other => bail!(
            "unsupported blackboard backend '{other}' (expected jsonl, jsonl_git, sqlite, or sqlite_wal)"
        ),
    }
}

fn infer_backend_from_path(path: &Path) -> BlackboardBackend {
    match path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("sqlite" | "sqlite3" | "db") => BlackboardBackend::SqliteWal,
        _ => BlackboardBackend::JsonlGit,
    }
}

pub(super) fn parse_bb_layer(raw: &str) -> Result<BlackboardLayer> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "core" => Ok(BlackboardLayer::Core),
        "working" => Ok(BlackboardLayer::Working),
        "archive" => Ok(BlackboardLayer::Archive),
        other => bail!("invalid blackboard layer '{other}' (expected core, working, or archive)"),
    }
}

fn parse_bb_kind(raw: &str) -> Result<BlackboardEntryKind> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "fact" => Ok(BlackboardEntryKind::Fact),
        "intent" => Ok(BlackboardEntryKind::Intent),
        "hint" => Ok(BlackboardEntryKind::Hint),
        "finding" => Ok(BlackboardEntryKind::Finding),
        other => {
            bail!("invalid blackboard kind '{other}' (expected fact, intent, hint, or finding)")
        }
    }
}

pub async fn exec_bb(args: BbArgs) -> Result<Value> {
    match args.op {
        BbSubcommand::Read(r) => {
            if r.key.trim().is_empty() {
                bail!("--key must not be empty");
            }
            let backend = parse_backend_alias(&r.backend)?;
            if !r.store.exists() {
                return Ok(json!({
                    "found": false,
                    "key": r.key,
                    "entry": Value::Null,
                }));
            }
            let store = open_blackboard_store(backend, &r.store)?;
            match store.read(&r.key).await? {
                Some(entry) => Ok(json!({
                    "found": true,
                    "entry": entry,
                })),
                None => Ok(json!({
                    "found": false,
                    "key": r.key,
                    "entry": Value::Null,
                })),
            }
        }
        BbSubcommand::Write(w) => {
            if w.key.trim().is_empty() {
                bail!("--key must not be empty");
            }
            let backend = parse_backend_alias(&w.backend)?;
            let layer = parse_bb_layer(&w.layer)?;
            let kind = parse_bb_kind(&w.kind)?;
            let parsed_value = serde_json::from_str::<Value>(&w.value)
                .unwrap_or_else(|_| Value::String(w.value.clone()));
            let store = open_blackboard_store(backend, &w.store)?;
            let entry = BlackboardEntry::new(
                w.key.clone(),
                layer,
                kind,
                parsed_value,
                AgentId::from_string(w.author.clone()),
            );
            let version = store.write(entry).await?;
            Ok(json!({
                "key": w.key,
                "layer": layer,
                "kind": kind,
                "author": w.author,
                "version": version,
            }))
        }
        BbSubcommand::Claim(c) => {
            if c.key.trim().is_empty() {
                bail!("--key must not be empty");
            }
            let backend = parse_backend_alias(&c.backend)?;
            let store = open_blackboard_store(backend, &c.store)?;
            let lease_secs = clamp_intent_lease_secs(c.lease_secs);
            let claimed = store
                .claim_intent(IntentClaim::new(
                    c.key.clone(),
                    AgentId::from_string(c.owner.clone()),
                    lease_secs,
                    c.note,
                ))
                .await?;
            Ok(json!({
                "claimed": claimed,
                "key": c.key,
                "owner": c.owner,
                "lease_secs": lease_secs,
            }))
        }
        BbSubcommand::Release(r) => {
            if r.key.trim().is_empty() {
                bail!("--key must not be empty");
            }
            let backend = parse_backend_alias(&r.backend)?;
            let store = open_blackboard_store(backend, &r.store)?;
            let released = store
                .release_intent(&r.key, &AgentId::from_string(r.owner.clone()))
                .await?;
            Ok(json!({
                "released": released,
                "key": r.key,
                "owner": r.owner,
            }))
        }
        BbSubcommand::List(l) => {
            let backend = parse_backend_alias(&l.backend)?;
            if !l.store.exists() {
                return Ok(json!({ "entries": [] }));
            }
            let layer = l.layer.as_deref().map(parse_bb_layer).transpose()?;
            let kind = l.kind.as_deref().map(parse_bb_kind).transpose()?;
            let store = open_blackboard_store(backend, &l.store)?;
            let entries = store
                .list(BlackboardQuery {
                    layer,
                    kind,
                    prefix: l.prefix,
                    top_k: l.top_k,
                })
                .await?;
            Ok(json!({ "entries": entries }))
        }
    }
}

pub async fn exec_bb_mcp(args: BbMcpArgs) -> Result<()> {
    let backend = match args.backend.as_deref() {
        Some(b) => parse_backend_alias(b)?,
        None => infer_backend_from_path(&args.blackboard),
    };
    let store = open_blackboard_store(backend, &args.blackboard)?;
    let server = BlackboardMcpServer::new(store, AgentId::from_string(args.agent_id))
        .with_default_lease_secs(args.default_lease_secs);
    server.serve_stdio(CancellationToken::new()).await?;
    Ok(())
}
