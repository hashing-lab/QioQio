//! Red-team regression suite: intent-claim races and persistence on every blackboard store.
//!
//! `InMemoryBlackboardStore`, `SqliteWalStore` and `JsonlGitStore` must agree on the lock
//! contract: exactly one winner per key under concurrency, owner-scoped release, lease
//! expiry / zero-lease takeover, and no split-brain between two instances on the same file.
//! They must also stay usable after a hostile lease: `bb_claim` clamps what the model (or a
//! poisoned config) asks for before it reaches the store. Known-open defects live in
//! `redteam_confirmed_bugs.rs`.

use std::sync::Arc;

use qioqio_core::{
    AgentId, BlackboardEntry, BlackboardEntryKind, BlackboardLayer, BlackboardStore,
    HarnessPlugin, InMemoryBlackboardStore, IntentClaim, SessionId, ToolContext,
};
use qioqio_plugins::m04_state_blackboard::{
    BlackboardPluginConfig, JsonlGitConfig, JsonlGitStore, MAX_INTENT_LEASE_SECS,
    SqliteWalStore, StateBlackboardPlugin, clamp_intent_lease_secs,
};
use serde_json::{Value, json};
use tempfile::TempDir;

// ---------------------------------------------------------------------------------------------

async fn race_claims(store: Arc<dyn BlackboardStore>) -> usize {
    let mut tasks = Vec::new();
    for i in 0..32 {
        let store = Arc::clone(&store);
        tasks.push(tokio::spawn(async move {
            let owner = AgentId::from_string(format!("agent-{i}"));
            store
                .claim_intent(IntentClaim::new(format!("file:{}", i % 4), owner, 60, None))
                .await
                .unwrap()
        }));
    }
    let mut winners = 0;
    for task in tasks {
        if task.await.unwrap() {
            winners += 1;
        }
    }
    winners
}

async fn assert_store_semantics(store: Arc<dyn BlackboardStore>, ctx: &str) {
    let a = AgentId::from_string("owner-a");
    let b = AgentId::from_string("owner-b");
    assert!(store.claim_intent(IntentClaim::new("task:1", a.clone(), 60, None)).await.unwrap(), "{ctx}");
    assert!(!store.claim_intent(IntentClaim::new("task:1", b.clone(), 60, None)).await.unwrap(), "{ctx}: conflict");
    assert!(store.claim_intent(IntentClaim::new("task:1", a.clone(), 120, Some("renew".to_owned()))).await.unwrap(), "{ctx}: renew");
    assert!(!store.release_intent("task:1", &b).await.unwrap(), "{ctx}: non-owner cannot release");
    assert!(store.release_intent("task:1", &a).await.unwrap(), "{ctx}: owner releases");
    assert!(!store.release_intent("task:1", &a).await.unwrap(), "{ctx}: double release");
    assert!(store.claim_intent(IntentClaim::new("task:1", b.clone(), 60, None)).await.unwrap());
    // A zero lease is already expired: it never shows up and anyone may take the key.
    assert!(store.claim_intent(IntentClaim::new("task:zero", a.clone(), 0, None)).await.unwrap(), "{ctx}");
    let active = store.list_intents().await.unwrap();
    assert!(active.iter().all(|c| c.key != "task:zero"), "{ctx}: zero lease dropped");
    assert!(store.claim_intent(IntentClaim::new("task:zero", b.clone(), 30, None)).await.unwrap());
    // An expired lease is reclaimed by the next claimant and purged on listing.
    let mut expired = IntentClaim::new("task:old", a.clone(), 1, None);
    expired.acquired_at = chrono::Utc::now() - chrono::TimeDelta::seconds(3600);
    assert!(store.claim_intent(expired).await.unwrap(), "{ctx}");
    assert!(store.list_intents().await.unwrap().iter().all(|c| c.key != "task:old"), "{ctx}");
    assert!(store.claim_intent(IntentClaim::new("task:old", b, 30, None)).await.unwrap(), "{ctx}: takeover");
    assert!(store.claim_intent(IntentClaim::new("", a, 30, None)).await.is_err(), "{ctx}: empty key");
    // Basic entry round trip + bounded listing.
    let blank = BlackboardEntry::new("", BlackboardLayer::Core, BlackboardEntryKind::Fact, json!(1), AgentId::from_string("x"));
    assert!(store.write(blank).await.is_err(), "{ctx}: empty key");
}

#[tokio::test]
async fn intent_claims_have_exactly_one_winner_and_owner_scoped_release_on_every_store() {
    assert_store_semantics(Arc::new(InMemoryBlackboardStore::new()), "memory").await;
    let tmp = TempDir::new().unwrap();
    let sqlite = Arc::new(SqliteWalStore::open(tmp.path().join("bb.sqlite")).unwrap());
    assert_store_semantics(Arc::clone(&sqlite) as Arc<dyn BlackboardStore>, "sqlite").await;
    let jsonl = Arc::new(JsonlGitStore::open(JsonlGitConfig::new(tmp.path().join("bb.jsonl"))).unwrap());
    assert_store_semantics(Arc::clone(&jsonl) as Arc<dyn BlackboardStore>, "jsonl").await;

    // 32 concurrent claims over 4 keys on one shared store: exactly one winner per key.
    for (store, ctx) in [
        (Arc::new(InMemoryBlackboardStore::new()) as Arc<dyn BlackboardStore>, "memory"),
        (sqlite.clone() as Arc<dyn BlackboardStore>, "sqlite"),
        (jsonl.clone() as Arc<dyn BlackboardStore>, "jsonl"),
    ] {
        let before = store.list_intents().await.unwrap().len();
        assert_eq!(race_claims(Arc::clone(&store)).await, 4, "{ctx}: one winner per key");
        let intents = store.list_intents().await.unwrap();
        assert_eq!(intents.len(), before + 4, "{ctx}");
    }

    // Two independent store instances over the same file must not both believe they own a key.
    let other_sqlite = Arc::new(SqliteWalStore::open(tmp.path().join("bb.sqlite")).unwrap());
    assert!(sqlite.claim_intent(IntentClaim::new("shared:1", AgentId::from_string("p1"), 60, None)).await.unwrap());
    assert!(
        !other_sqlite
            .claim_intent(IntentClaim::new("shared:1", AgentId::from_string("p2"), 60, None))
            .await
            .unwrap(),
        "sqlite: stale second instance must see the first owner's claim"
    );
    let other_jsonl = Arc::new(JsonlGitStore::open(JsonlGitConfig::new(tmp.path().join("bb.jsonl"))).unwrap());
    assert!(jsonl.claim_intent(IntentClaim::new("shared:1", AgentId::from_string("p1"), 60, None)).await.unwrap());
    assert!(
        !other_jsonl
            .claim_intent(IntentClaim::new("shared:1", AgentId::from_string("p2"), 60, None))
            .await
            .unwrap(),
        "jsonl: stale second instance must see the first owner's claim"
    );
    // Entries persist across instances.
    let entry = BlackboardEntry::new("k/persist", BlackboardLayer::Working, BlackboardEntryKind::Hint, json!({"v": "👨‍👩‍👧‍👦"}), AgentId::from_string("p1"));
    sqlite.write(entry.clone()).await.unwrap();
    assert!(other_sqlite.read("k/persist").await.unwrap().is_some());
    jsonl.write(entry).await.unwrap();
    assert!(other_jsonl.read("k/persist").await.unwrap().is_some());
}

// ---------------------------------------------------------------------------------------------
// RT-CORE-01 mitigation: `bb_claim` clamps the lease so no store can be poisoned
// ---------------------------------------------------------------------------------------------

/// Runs the model-facing `bb_claim` tool against `store` and returns the lease it reports.
async fn claim_via_tool(
    store: Arc<dyn BlackboardStore>,
    default_lease_secs: u64,
    args: Value,
) -> u64 {
    let plugin = StateBlackboardPlugin::new(
        BlackboardPluginConfig {
            default_lease_secs,
            ..BlackboardPluginConfig::default()
        },
        Arc::clone(&store),
    );
    let tool = plugin
        .tools()
        .into_iter()
        .find(|t| t.spec().name == "bb_claim")
        .expect("bb_claim tool");
    let ctx = ToolContext::new(
        SessionId::new(),
        AgentId::from_string("worker"),
        std::env::temp_dir(),
    );
    let out = tool
        .execute(args, &ctx)
        .await
        .expect("bb_claim succeeds");
    assert!(!out.is_error, "{}", out.content);
    let reported: Value = serde_json::from_str(&out.content).expect("bb_claim reports JSON");
    assert_eq!(reported["claimed"], json!(true), "{}", out.content);
    reported["lease_secs"]
        .as_u64()
        .expect("lease_secs reported")
}

/// The clamped lease must be inert everywhere the raw value used to panic: listing (HUD
/// refresh, M04 projections), a rival claim, release, an ordinary write and a reopened store.
async fn assert_lease_is_inert(
    store: Arc<dyn BlackboardStore>,
    reopen: &dyn Fn() -> Arc<dyn BlackboardStore>,
    ctx: &str,
) {
    let owner = AgentId::from_string("worker");
    let intents = tokio::spawn({
        let store = Arc::clone(&store);
        async move { store.list_intents().await }
    })
    .await
    .unwrap_or_else(|join| panic!("{ctx}: listing intents unwound the task: {join}"))
    .unwrap_or_else(|e| panic!("{ctx}: listing intents failed: {e}"));
    for key in ["task:model", "task:default"] {
        let claim = intents
            .iter()
            .find(|c| c.key == key)
            .unwrap_or_else(|| panic!("{ctx}: {key} is listed"));
        assert_eq!(claim.lease_secs, MAX_INTENT_LEASE_SECS, "{ctx}: {key} is clamped");
    }
    let rival = tokio::spawn({
        let store = Arc::clone(&store);
        async move {
            store
                .claim_intent(IntentClaim::new(
                    "task:model",
                    AgentId::from_string("rival"),
                    60,
                    None,
                ))
                .await
        }
    })
    .await
    .unwrap_or_else(|join| panic!("{ctx}: a rival claim unwound the task: {join}"))
    .unwrap_or_else(|e| panic!("{ctx}: a rival claim failed: {e}"));
    assert!(!rival, "{ctx}: the clamped lease is still a live lock");
    assert!(
        store.release_intent("task:model", &owner).await.unwrap(),
        "{ctx}: the owner releases"
    );
    let entry = BlackboardEntry::new(
        "k/after-clamp",
        BlackboardLayer::Core,
        BlackboardEntryKind::Fact,
        json!(1),
        owner,
    );
    store.write(entry).await.unwrap_or_else(|e| panic!("{ctx}: ordinary write failed: {e}"));
    let reopened = reopen();
    let intents = tokio::spawn(async move { reopened.list_intents().await })
        .await
        .unwrap_or_else(|join| panic!("{ctx}: a reopened store unwound the task: {join}"))
        .unwrap_or_else(|e| panic!("{ctx}: a reopened store failed: {e}"));
    assert!(
        intents.iter().all(|c| c.lease_secs <= MAX_INTENT_LEASE_SECS),
        "{ctx}: a poisoned lease reached the persisted store"
    );
}

#[tokio::test]
async fn bb_claim_tool_clamps_huge_leases_so_no_store_can_be_poisoned() {
    // The clamp is total: zero stays zero (expired on arrival), the cap is inclusive, and the
    // cap sits far below where `TimeDelta::seconds` starts panicking (i64::MAX / 1000).
    assert_eq!(clamp_intent_lease_secs(0), 0);
    assert_eq!(clamp_intent_lease_secs(60), 60);
    assert_eq!(
        clamp_intent_lease_secs(MAX_INTENT_LEASE_SECS),
        MAX_INTENT_LEASE_SECS
    );
    assert_eq!(
        clamp_intent_lease_secs(MAX_INTENT_LEASE_SECS + 1),
        MAX_INTENT_LEASE_SECS
    );
    assert_eq!(
        clamp_intent_lease_secs(i64::MAX as u64),
        MAX_INTENT_LEASE_SECS
    );
    assert_eq!(clamp_intent_lease_secs(u64::MAX), MAX_INTENT_LEASE_SECS);
    assert!(MAX_INTENT_LEASE_SECS < (i64::MAX / 1000) as u64);

    let tmp = TempDir::new().unwrap();
    let sqlite_path = tmp.path().join("clamp.sqlite");
    let jsonl_path = tmp.path().join("clamp.jsonl");
    let open_memory = || -> Arc<dyn BlackboardStore> { Arc::new(InMemoryBlackboardStore::new()) };
    let open_sqlite = || -> Arc<dyn BlackboardStore> {
        Arc::new(SqliteWalStore::open(sqlite_path.clone()).unwrap())
    };
    let open_jsonl = || -> Arc<dyn BlackboardStore> {
        Arc::new(JsonlGitStore::open(JsonlGitConfig::new(jsonl_path.clone())).unwrap())
    };
    for (ctx, open) in [
        ("memory", &open_memory as &dyn Fn() -> Arc<dyn BlackboardStore>),
        ("sqlite", &open_sqlite as &dyn Fn() -> Arc<dyn BlackboardStore>),
        ("jsonl", &open_jsonl as &dyn Fn() -> Arc<dyn BlackboardStore>),
    ] {
        // A hostile model argument and a poisoned config default both land on the cap ...
        let store = open();
        assert_eq!(
            claim_via_tool(
                Arc::clone(&store),
                u64::MAX,
                json!({"key": "task:model", "lease_secs": u64::MAX}),
            )
            .await,
            MAX_INTENT_LEASE_SECS,
            "{ctx}: model argument"
        );
        assert_eq!(
            claim_via_tool(Arc::clone(&store), u64::MAX, json!({"key": "task:default"})).await,
            MAX_INTENT_LEASE_SECS,
            "{ctx}: config default"
        );
        // ... while a sane lease passes through untouched.
        assert_eq!(
            claim_via_tool(
                Arc::clone(&store),
                u64::MAX,
                json!({"key": "task:sane", "lease_secs": 90}),
            )
            .await,
            90,
            "{ctx}: sane lease"
        );
        assert_lease_is_inert(store, open, ctx).await;
    }
}

// ---------------------------------------------------------------------------------------------
// RT-CORE-01, store layer: the persistent stores themselves sanitize hostile leases
// ---------------------------------------------------------------------------------------------

/// Lists intents on a spawned task: a panic inside the expiry check must surface as a test
/// failure, never as a silently unwound future.
async fn list_in_task(store: Arc<dyn BlackboardStore>, ctx: &str) -> Vec<IntentClaim> {
    tokio::spawn(async move { store.list_intents().await })
        .await
        .unwrap_or_else(|join| panic!("{ctx}: listing intents unwound the task: {join}"))
        .unwrap_or_else(|e| panic!("{ctx}: listing intents failed: {e}"))
}

#[tokio::test]
async fn persistent_stores_sanitize_hostile_leases_on_write_and_heal_on_load() {
    let owner = AgentId::from_string("legacy-owner");
    let tmp = TempDir::new().unwrap();
    let sqlite_path = tmp.path().join("sanitize.sqlite");
    let jsonl_path = tmp.path().join("sanitize.jsonl");
    let open_sqlite = || -> Arc<dyn BlackboardStore> {
        Arc::new(SqliteWalStore::open(sqlite_path.clone()).unwrap())
    };
    let open_jsonl = || -> Arc<dyn BlackboardStore> {
        Arc::new(JsonlGitStore::open(JsonlGitConfig::new(jsonl_path.clone())).unwrap())
    };

    // Write path: a lease handed straight to the store API, bypassing every entry point, is
    // clamped before it is persisted, so the next process reads a harmless value.
    for (ctx, open) in [
        ("sqlite", &open_sqlite as &dyn Fn() -> Arc<dyn BlackboardStore>),
        ("jsonl", &open_jsonl as &dyn Fn() -> Arc<dyn BlackboardStore>),
    ] {
        let store = open();
        assert!(
            store
                .claim_intent(IntentClaim::new("task:direct", owner.clone(), u64::MAX, None))
                .await
                .unwrap(),
            "{ctx}: claim accepted"
        );
        let intents = list_in_task(Arc::clone(&store), ctx).await;
        assert_eq!(intents[0].lease_secs, MAX_INTENT_LEASE_SECS, "{ctx}: live state");
        let intents = list_in_task(open(), ctx).await;
        assert_eq!(intents[0].lease_secs, MAX_INTENT_LEASE_SECS, "{ctx}: persisted value");
        assert!(
            store.release_intent("task:direct", &owner).await.unwrap(),
            "{ctx}: release"
        );
    }

    // Load path: a store poisoned before the clamp existed must still open, list and release.
    // sqlite: the hostile row sits straight in the table.
    open_sqlite()
        .claim_intent(IntentClaim::new("task:legacy", owner.clone(), 60, None))
        .await
        .unwrap();
    let conn = rusqlite::Connection::open(&sqlite_path).unwrap();
    conn.execute(
        "UPDATE bb_intents SET lease_secs = ?1 WHERE key = 'task:legacy'",
        [i64::MAX],
    )
    .unwrap();
    drop(conn);
    let healed = open_sqlite();
    let intents = list_in_task(Arc::clone(&healed), "sqlite legacy").await;
    assert_eq!(intents[0].lease_secs, MAX_INTENT_LEASE_SECS, "sqlite: sanitized on load");
    assert!(healed.release_intent("task:legacy", &owner).await.unwrap(), "sqlite: release");

    // jsonl: a log whose only record carries a hostile lease, exactly as an older writer left
    // it. The record shape is taken from a real one so the test does not guess field names.
    let scratch = tmp.path().join("shape.jsonl");
    JsonlGitStore::open(JsonlGitConfig::new(scratch.clone()))
        .unwrap()
        .claim_intent(IntentClaim::new("task:legacy", owner.clone(), 60, None))
        .await
        .unwrap();
    let first_line = std::fs::read_to_string(&scratch)
        .unwrap()
        .lines()
        .next()
        .expect("one record")
        .to_owned();
    let mut rec: Value = serde_json::from_str(&first_line).unwrap();
    rec["claim"]["lease_secs"] = json!(u64::MAX);
    std::fs::write(&jsonl_path, format!("{rec}\n")).unwrap();
    let healed = open_jsonl();
    let intents = list_in_task(Arc::clone(&healed), "jsonl legacy").await;
    assert_eq!(intents[0].lease_secs, MAX_INTENT_LEASE_SECS, "jsonl: sanitized on load");
    assert!(healed.release_intent("task:legacy", &owner).await.unwrap(), "jsonl: release");
}
