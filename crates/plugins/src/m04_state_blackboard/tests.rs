use std::fs::OpenOptions;
use std::io::Write;
use std::process::Command;
use std::sync::Arc;

use chrono::{TimeDelta, Utc};
use qioqio_core::{
    AgentId, BlackboardEntry, BlackboardEntryKind, BlackboardLayer, BlackboardQuery,
    BlackboardStore, CoreError, InMemoryBlackboardStore, IntentClaim,
};
use serde_json::json;
use tempfile::TempDir;
use tokio::task::JoinSet;

use super::store_jsonl::{JsonlGitConfig, JsonlGitStore, lockfile_path_for};
use super::store_sqlite::SqliteWalStore;

async fn run_store_parity_suite(store: &dyn BlackboardStore) {
    let a1 = AgentId::from_string("agent-1");
    let a2 = AgentId::from_string("agent-2");

    assert!(matches!(
        store
            .write(BlackboardEntry::new(
                "",
                BlackboardLayer::Core,
                BlackboardEntryKind::Fact,
                json!(1),
                a1.clone()
            ))
            .await,
        Err(CoreError::Blackboard(_))
    ));
    assert!(matches!(
        store
            .claim_intent(IntentClaim::new("", a1.clone(), 60, None))
            .await,
        Err(CoreError::Blackboard(_))
    ));

    let v1 = store
        .write(BlackboardEntry::new(
            "work/1",
            BlackboardLayer::Working,
            BlackboardEntryKind::Finding,
            json!({"msg": "initial"}),
            a1.clone(),
        ))
        .await
        .unwrap();
    assert_eq!(v1, 1);

    let v2 = store
        .write(BlackboardEntry::new(
            "work/1",
            BlackboardLayer::Working,
            BlackboardEntryKind::Finding,
            json!({"msg": "updated"}),
            a1.clone(),
        ))
        .await
        .unwrap();
    assert_eq!(v2, 2);
    assert_eq!(
        store.read("work/1").await.unwrap().unwrap().value,
        json!({"msg": "updated"})
    );

    let mut core_old = BlackboardEntry::new(
        "core/1",
        BlackboardLayer::Core,
        BlackboardEntryKind::Fact,
        json!("goal"),
        a1.clone(),
    );
    core_old.updated_at = Utc::now() - TimeDelta::seconds(30);
    store.write(core_old).await.unwrap();

    store
        .write(BlackboardEntry::new(
            "arch/1",
            BlackboardLayer::Archive,
            BlackboardEntryKind::Hint,
            json!("hint"),
            a1.clone(),
        ))
        .await
        .unwrap();
    store
        .write(BlackboardEntry::new(
            "work/2",
            BlackboardLayer::Working,
            BlackboardEntryKind::Intent,
            json!("intent-note"),
            a1.clone(),
        ))
        .await
        .unwrap();

    let top2 = store
        .list(BlackboardQuery {
            top_k: 2,
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(top2.len(), 2);
    assert_eq!(top2[0].key, "core/1");
    assert!(top2[1].key.starts_with("work/"));

    let prefixed = store
        .list(BlackboardQuery {
            prefix: Some("work/".to_owned()),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(prefixed.len(), 2);

    assert!(store.delete("arch/1", &a1).await.unwrap());
    assert!(!store.delete("arch/1", &a1).await.unwrap());

    assert!(
        store
            .claim_intent(IntentClaim::new("file:a.rs", a1.clone(), 60, None))
            .await
            .unwrap()
    );
    assert!(
        !store
            .claim_intent(IntentClaim::new("file:a.rs", a2.clone(), 60, None))
            .await
            .unwrap()
    );
    assert!(
        store
            .claim_intent(IntentClaim::new(
                "file:a.rs",
                a1.clone(),
                120,
                Some("renew".to_owned())
            ))
            .await
            .unwrap()
    );
    assert!(!store.release_intent("file:a.rs", &a2).await.unwrap());
    assert!(store.release_intent("file:a.rs", &a1).await.unwrap());
    assert!(
        store
            .claim_intent(IntentClaim::new("file:a.rs", a2.clone(), 60, None))
            .await
            .unwrap()
    );

    let zero_lease = IntentClaim::new("task:zero", a1.clone(), 0, None);
    assert!(store.claim_intent(zero_lease).await.unwrap());
    assert!(
        store
            .claim_intent(IntentClaim::new("task:zero", a2.clone(), 60, None))
            .await
            .unwrap()
    );
}

#[tokio::test]
async fn m04_jsonl_git_vs_sqlite_wal_parity() {
    let mem = InMemoryBlackboardStore::new();
    run_store_parity_suite(&mem).await;

    let dir = TempDir::new().unwrap();
    let jsonl_path = dir.path().join("bb/state.jsonl");
    let jsonl_store = JsonlGitStore::open(JsonlGitConfig::new(&jsonl_path)).unwrap();
    run_store_parity_suite(&jsonl_store).await;
    let jsonl_reopened = JsonlGitStore::open(JsonlGitConfig::new(&jsonl_path)).unwrap();
    assert_eq!(
        jsonl_reopened.read("work/1").await.unwrap().unwrap().version,
        2
    );

    let git_dir = TempDir::new().unwrap();
    assert!(
        Command::new("git")
            .arg("-C")
            .arg(git_dir.path())
            .arg("init")
            .output()
            .unwrap()
            .status
            .success()
    );
    let mut git_cfg = JsonlGitConfig::new(git_dir.path().join("blackboard.jsonl"));
    git_cfg.auto_git_commit = true;
    let git_store = JsonlGitStore::open(git_cfg).unwrap();
    git_store
        .write(BlackboardEntry::new(
            "core/goal",
            BlackboardLayer::Core,
            BlackboardEntryKind::Fact,
            json!("ship it"),
            AgentId::from_string("planner"),
        ))
        .await
        .unwrap();
    let log_out = Command::new("git")
        .arg("-C")
        .arg(git_dir.path())
        .args(["log", "--oneline"])
        .output()
        .unwrap();
    assert!(log_out.status.success());
    assert!(String::from_utf8_lossy(&log_out.stdout).contains("qioqio-bb: write core/goal"));

    let sql_mem = SqliteWalStore::open_in_memory().unwrap();
    run_store_parity_suite(&sql_mem).await;

    let db_path = dir.path().join("bb.sqlite");
    let sql_file = SqliteWalStore::open(&db_path).unwrap();
    assert_eq!(sql_file.journal_mode().unwrap().to_lowercase(), "wal");
    run_store_parity_suite(&sql_file).await;
    let sql_reopened = SqliteWalStore::open(&db_path).unwrap();
    assert_eq!(
        sql_reopened.read("work/1").await.unwrap().unwrap().version,
        2
    );
}

#[tokio::test]
async fn m04_jsonl_crash_recovery_and_64_way_contention() {
    let dir = TempDir::new().unwrap();
    let jsonl_path = dir.path().join("crash.jsonl");
    let store = Arc::new(JsonlGitStore::open(JsonlGitConfig::new(&jsonl_path)).unwrap());
    store
        .write(BlackboardEntry::new(
            "k1",
            BlackboardLayer::Core,
            BlackboardEntryKind::Fact,
            json!("ok"),
            AgentId::from_string("a1"),
        ))
        .await
        .unwrap();
    {
        let mut f = OpenOptions::new().append(true).open(&jsonl_path).unwrap();
        f.write_all(br#"{"op":"write","truncated":"#).unwrap();
    }
    let recovered = Arc::new(JsonlGitStore::open(JsonlGitConfig::new(&jsonl_path)).unwrap());
    assert!(recovered.read("k1").await.unwrap().is_some());

    let db_path = dir.path().join("contention.sqlite");
    let sqlite_store = Arc::new(SqliteWalStore::open(&db_path).unwrap());

    for target in [
        recovered as Arc<dyn BlackboardStore>,
        sqlite_store.clone() as Arc<dyn BlackboardStore>,
    ] {
        let mut set = JoinSet::new();
        for i in 0..64 {
            let st = Arc::clone(&target);
            set.spawn(async move {
                let agent = AgentId::from_string(format!("worker-{i}"));
                let claimed = st
                    .claim_intent(IntentClaim::new("hot-lock", agent.clone(), 60, None))
                    .await
                    .unwrap();
                let ver = st
                    .write(BlackboardEntry::new(
                        "shared-counter",
                        BlackboardLayer::Working,
                        BlackboardEntryKind::Fact,
                        json!(i),
                        agent,
                    ))
                    .await
                    .unwrap();
                (claimed, ver)
            });
        }

        let mut winners = 0usize;
        let mut versions = Vec::new();
        while let Some(res) = set.join_next().await {
            let (claimed, ver) = res.unwrap();
            if claimed {
                winners += 1;
            }
            versions.push(ver);
        }
        assert_eq!(winners, 1);
        versions.sort();
        assert_eq!(versions, (1..=64).collect::<Vec<u64>>());
    }

    let second_handle = SqliteWalStore::open(&db_path).unwrap();
    assert_eq!(
        second_handle.read("shared-counter").await.unwrap().unwrap().version,
        64
    );
}

#[tokio::test]
async fn m04_jsonl_git_multi_handle_concurrent_contention() {
    let dir = TempDir::new().unwrap();
    let jsonl_path = dir.path().join("multi_handle.jsonl");

    let handles: Vec<Arc<JsonlGitStore>> = (0..4)
        .map(|_| Arc::new(JsonlGitStore::open(JsonlGitConfig::new(&jsonl_path)).unwrap()))
        .collect();

    let mut set = JoinSet::new();
    for (h_idx, handle) in handles.iter().enumerate() {
        for t_idx in 0..8 {
            let st = Arc::clone(handle);
            set.spawn(async move {
                let agent = AgentId::from_string(format!("h{h_idx}-w{t_idx}"));
                let claimed = st
                    .claim_intent(IntentClaim::new("exclusive-slot", agent.clone(), 60, None))
                    .await
                    .unwrap();
                let ver = st
                    .write(BlackboardEntry::new(
                        "multi-counter",
                        BlackboardLayer::Working,
                        BlackboardEntryKind::Fact,
                        json!({"handle": h_idx, "task": t_idx}),
                        agent,
                    ))
                    .await
                    .unwrap();
                (claimed, ver)
            });
        }
    }

    let mut winners = 0usize;
    let mut versions = Vec::new();
    while let Some(res) = set.join_next().await {
        let (claimed, ver) = res.unwrap();
        if claimed {
            winners += 1;
        }
        versions.push(ver);
    }

    assert_eq!(winners, 1, "exactly one handle/task must win claim_intent");
    versions.sort();
    assert_eq!(versions, (1..=32).collect::<Vec<u64>>());
    assert!(lockfile_path_for(&jsonl_path).exists());

    let verifier = JsonlGitStore::open(JsonlGitConfig::new(&jsonl_path)).unwrap();
    assert_eq!(
        verifier.read("multi-counter").await.unwrap().unwrap().version,
        32
    );
}

#[tokio::test]
async fn m04_jsonl_delete_and_release_intent_preserve_memory_on_io_error() {
    let dir = TempDir::new().unwrap();
    let jsonl_path = dir.path().join("io_err.jsonl");
    let store = JsonlGitStore::open(JsonlGitConfig::new(&jsonl_path)).unwrap();
    let agent = AgentId::from_string("a1");

    let payload = "x".repeat(8192);
    store
        .write(BlackboardEntry::new(
            "target-key",
            BlackboardLayer::Working,
            BlackboardEntryKind::Fact,
            json!(payload),
            agent.clone(),
        ))
        .await
        .unwrap();
    assert!(
        store
            .claim_intent(IntentClaim::new("target-lock", agent.clone(), 60, None))
            .await
            .unwrap()
    );

    let backup_bytes = std::fs::read(&jsonl_path).unwrap();
    std::fs::remove_file(&jsonl_path).unwrap();
    std::fs::create_dir(&jsonl_path).unwrap();

    assert!(store.delete("target-key", &agent).await.is_err());
    assert!(store.release_intent("target-lock", &agent).await.is_err());

    std::fs::remove_dir(&jsonl_path).unwrap();
    std::fs::write(&jsonl_path, backup_bytes).unwrap();

    assert!(store.read("target-key").await.unwrap().is_some());
    let intents = store.list_intents().await.unwrap();
    assert_eq!(intents.len(), 1);
    assert_eq!(intents[0].key, "target-lock");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn m04_sqlite_wal_multi_handle_concurrent_open_and_claim() {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("cold_concurrent.sqlite");
    let threads = 16usize;
    let open_barrier = Arc::new(std::sync::Barrier::new(threads));

    let mut join_handles = Vec::with_capacity(threads);
    for _ in 0..threads {
        let path = db_path.clone();
        let b = Arc::clone(&open_barrier);
        join_handles.push(std::thread::spawn(move || {
            b.wait();
            Arc::new(SqliteWalStore::open(&path).expect("concurrent cold-start open succeeds"))
        }));
    }

    let stores: Vec<Arc<SqliteWalStore>> = join_handles
        .into_iter()
        .map(|h| h.join().expect("open thread joins cleanly"))
        .collect();
    for store in &stores {
        assert_eq!(store.journal_mode().unwrap().to_lowercase(), "wal");
    }

    let async_barrier = Arc::new(tokio::sync::Barrier::new(threads));
    let mut set = JoinSet::new();
    for (idx, store) in stores.into_iter().enumerate() {
        let b = Arc::clone(&async_barrier);
        set.spawn(async move {
            b.wait().await;
            let agent = AgentId::from_string(format!("agent-{idx}"));
            let claimed = store
                .claim_intent(IntentClaim::new("race-key", agent.clone(), 60, None))
                .await
                .expect("claim_intent succeeds");
            let ver = store
                .write(BlackboardEntry::new(
                    "counter",
                    BlackboardLayer::Working,
                    BlackboardEntryKind::Fact,
                    json!(idx),
                    agent,
                ))
                .await
                .expect("write succeeds");
            (claimed, ver)
        });
    }

    let mut winners = 0usize;
    let mut versions = Vec::with_capacity(threads);
    while let Some(res) = set.join_next().await {
        let (claimed, ver) = res.unwrap();
        if claimed {
            winners += 1;
        }
        versions.push(ver);
    }
    assert_eq!(winners, 1, "strictly one winner across 16 handles");
    versions.sort();
    assert_eq!(versions, (1..=16).collect::<Vec<u64>>());
}
