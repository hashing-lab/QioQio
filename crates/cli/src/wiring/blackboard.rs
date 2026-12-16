use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Result, bail};
use qioqio_adapters::BlackboardMcpServer;
use qioqio_core::{
    AgentId, BlackboardEntry, BlackboardEntryKind, BlackboardLayer, BlackboardQuery,
    BlackboardStore, IntentClaim,
};
use qioqio_plugins::m04_state_blackboard::{
    BlackboardValidationIssue, BlackboardValidationReport, JsonlGitConfig, JsonlGitStore,
    LEDGER_QUERY_TOP_K, SqliteWalStore, clamp_intent_lease_secs, validate_jsonl_store,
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
        BbSubcommand::Validate(v) => {
            let backend = parse_backend_alias(&v.backend)?;
            let report = validate_blackboard(backend, &v.store).await?;
            Ok(serde_json::to_value(&report)?)
        }
    }
}

pub async fn validate_blackboard(
    backend: BlackboardBackend,
    path: &Path,
) -> Result<BlackboardValidationReport> {
    match backend {
        BlackboardBackend::JsonlGit => Ok(validate_jsonl_store(path)?),
        BlackboardBackend::SqliteWal => {
            if !path.exists() {
                return Ok(BlackboardValidationReport {
                    valid: false,
                    backend: "sqlite_wal".to_owned(),
                    path: path.display().to_string(),
                    exists: false,
                    total_lines: 0,
                    valid_records: 0,
                    blank_lines: 0,
                    active_entries: 0,
                    active_intents: 0,
                    corrupt_lines: 0,
                    issues: vec![BlackboardValidationIssue {
                        line: 0,
                        message: "blackboard store file does not exist".to_owned(),
                    }],
                });
            }
            let valid_sqlite_header = std::fs::File::open(path)
                .and_then(|mut f| {
                    use std::io::Read as _;
                    let mut buf = [0u8; 16];
                    f.read_exact(&mut buf)?;
                    Ok(buf == *b"SQLite format 3\0")
                })
                .unwrap_or(false);
            if !valid_sqlite_header {
                return Ok(BlackboardValidationReport {
                    valid: false,
                    backend: "sqlite_wal".to_owned(),
                    path: path.display().to_string(),
                    exists: true,
                    total_lines: 0,
                    valid_records: 0,
                    blank_lines: 0,
                    active_entries: 0,
                    active_intents: 0,
                    corrupt_lines: 1,
                    issues: vec![BlackboardValidationIssue {
                        line: 0,
                        message: "invalid sqlite database header".to_owned(),
                    }],
                });
            }
            match SqliteWalStore::open(path) {
                Ok(store) => {
                    let entries = store
                        .list(BlackboardQuery {
                            layer: None,
                            kind: None,
                            prefix: None,
                            top_k: LEDGER_QUERY_TOP_K,
                        })
                        .await;
                    let intents = store.list_intents().await;
                    match (entries, intents) {
                        (Ok(entries), Ok(intents)) => Ok(BlackboardValidationReport {
                            valid: true,
                            backend: "sqlite_wal".to_owned(),
                            path: path.display().to_string(),
                            exists: true,
                            total_lines: 0,
                            valid_records: entries.len() + intents.len(),
                            blank_lines: 0,
                            active_entries: entries.len(),
                            active_intents: intents.len(),
                            corrupt_lines: 0,
                            issues: Vec::new(),
                        }),
                        (Err(err), _) | (_, Err(err)) => Ok(BlackboardValidationReport {
                            valid: false,
                            backend: "sqlite_wal".to_owned(),
                            path: path.display().to_string(),
                            exists: true,
                            total_lines: 0,
                            valid_records: 0,
                            blank_lines: 0,
                            active_entries: 0,
                            active_intents: 0,
                            corrupt_lines: 1,
                            issues: vec![BlackboardValidationIssue {
                                line: 0,
                                message: format!("sqlite read validation failed: {err}"),
                            }],
                        }),
                    }
                }
                Err(err) => Ok(BlackboardValidationReport {
                    valid: false,
                    backend: "sqlite_wal".to_owned(),
                    path: path.display().to_string(),
                    exists: true,
                    total_lines: 0,
                    valid_records: 0,
                    blank_lines: 0,
                    active_entries: 0,
                    active_intents: 0,
                    corrupt_lines: 1,
                    issues: vec![BlackboardValidationIssue {
                        line: 0,
                        message: format!("sqlite open validation failed: {err}"),
                    }],
                }),
            }
        }
        BlackboardBackend::InMemory => Ok(BlackboardValidationReport {
            valid: true,
            backend: "in_memory".to_owned(),
            path: path.display().to_string(),
            exists: false,
            total_lines: 0,
            valid_records: 0,
            blank_lines: 0,
            active_entries: 0,
            active_intents: 0,
            corrupt_lines: 0,
            issues: Vec::new(),
        }),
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

#[cfg(test)]
mod tests {
    use std::io::Write as _;
    use std::sync::atomic::{AtomicU64, Ordering};

    use clap::Parser;

    use super::*;
    use crate::commands::{BbValidateArgs, BbWriteArgs, Cli, Commands};

    struct TestDir(PathBuf);

    impl TestDir {
        fn new(label: &str) -> Self {
            static COUNTER: AtomicU64 = AtomicU64::new(1);
            let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "qioqio-bb-test-{label}-{}-{seq}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[tokio::test]
    async fn bb_validate_jsonl_detects_corrupt_lines_read_only_and_accepts_clean_store() {
        let dir = TestDir::new("jsonl");
        let path = dir.path().join("bb.jsonl");

        // Missing store reports valid=false without creating the file.
        let missing = exec_bb(BbArgs {
            op: BbSubcommand::Validate(BbValidateArgs {
                store: path.clone(),
                backend: "jsonl".to_owned(),
                json: true,
            }),
        })
        .await
        .unwrap();
        assert_eq!(missing["valid"], json!(false));
        assert_eq!(missing["exists"], json!(false));
        assert!(!path.exists());

        // Write a valid entry via bb write and validate cleanly.
        exec_bb(BbArgs {
            op: BbSubcommand::Write(BbWriteArgs {
                store: path.clone(),
                backend: "jsonl".to_owned(),
                key: "k1".to_owned(),
                layer: "core".to_owned(),
                kind: "fact".to_owned(),
                value: r#"{"summary":"ok"}"#.to_owned(),
                author: "cli".to_owned(),
                json: true,
            }),
        })
        .await
        .unwrap();
        let clean = exec_bb(BbArgs {
            op: BbSubcommand::Validate(BbValidateArgs {
                store: path.clone(),
                backend: "jsonl_git".to_owned(),
                json: true,
            }),
        })
        .await
        .unwrap();
        assert_eq!(clean["valid"], json!(true));
        assert_eq!(clean["corrupt_lines"], json!(0));
        assert_eq!(clean["active_entries"], json!(1));

        // Append a corrupt JSON line (line 2) and non-UTF8 line (line 3).
        {
            let mut f = std::fs::OpenOptions::new().append(true).open(&path).unwrap();
            f.write_all(b"{corrupt json\n").unwrap();
            f.write_all(&[0xff, 0xfe, b'\n']).unwrap();
        }
        let raw_before = std::fs::read(&path).unwrap();
        let invalid = exec_bb(BbArgs {
            op: BbSubcommand::Validate(BbValidateArgs {
                store: path.clone(),
                backend: "jsonl".to_owned(),
                json: true,
            }),
        })
        .await
        .unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), raw_before, "validate must be read-only");
        assert_eq!(invalid["valid"], json!(false));
        assert_eq!(invalid["corrupt_lines"], json!(2));
        assert_eq!(invalid["valid_records"], json!(1));
        assert_eq!(invalid["issues"][0]["line"], json!(2));
        assert_eq!(invalid["issues"][1]["line"], json!(3));
    }

    #[tokio::test]
    async fn bb_validate_sqlite_accepts_valid_db_and_rejects_corrupt_file_without_mutation() {
        let dir = TestDir::new("sqlite");
        let db_path = dir.path().join("bb.sqlite");
        exec_bb(BbArgs {
            op: BbSubcommand::Write(BbWriteArgs {
                store: db_path.clone(),
                backend: "sqlite_wal".to_owned(),
                key: "k1".to_owned(),
                layer: "core".to_owned(),
                kind: "fact".to_owned(),
                value: "hello".to_owned(),
                author: "cli".to_owned(),
                json: true,
            }),
        })
        .await
        .unwrap();
        let ok = exec_bb(BbArgs {
            op: BbSubcommand::Validate(BbValidateArgs {
                store: db_path.clone(),
                backend: "sqlite".to_owned(),
                json: true,
            }),
        })
        .await
        .unwrap();
        assert_eq!(ok["valid"], json!(true));
        assert_eq!(ok["active_entries"], json!(1));

        let bad_path = dir.path().join("corrupt.sqlite");
        let garbage = b"not a sqlite database";
        std::fs::write(&bad_path, garbage).unwrap();
        let bad = exec_bb(BbArgs {
            op: BbSubcommand::Validate(BbValidateArgs {
                store: bad_path.clone(),
                backend: "sqlite_wal".to_owned(),
                json: true,
            }),
        })
        .await
        .unwrap();
        assert_eq!(bad["valid"], json!(false));
        assert_eq!(std::fs::read(&bad_path).unwrap(), garbage);
    }

    #[test]
    fn cli_parses_bb_validate_subcommand() {
        let cli = Cli::try_parse_from([
            "qioqio-harness",
            "bb",
            "validate",
            "--store",
            "/tmp/bb.jsonl",
            "--backend",
            "jsonl_git",
            "--json",
        ])
        .expect("bb validate CLI parses");
        match cli.command {
            Some(Commands::Bb(BbArgs {
                op: BbSubcommand::Validate(args),
            })) => {
                assert_eq!(args.store, PathBuf::from("/tmp/bb.jsonl"));
                assert_eq!(args.backend, "jsonl_git");
                assert!(args.json);
            }
            other => panic!("unexpected parsed command: {other:?}"),
        }
    }
}
