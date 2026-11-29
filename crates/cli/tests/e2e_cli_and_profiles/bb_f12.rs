use super::*;

// ============================================================================
// F12: M04 Blackboard (`bb`, JsonlGit, SqliteWal, Intent Locks) (5 T1 + 5 T2)
// ============================================================================

#[test]
fn t1_f12_bb_write_and_read_jsonl_roundtrip() {
    let dir = TestDir::new("f12_jsonl_rw");
    let store = dir.child("bb.jsonl");
    let (_, wval) = HarnessCmd::new(&dir)
        .args(["bb", "write", "--store"])
        .arg(&store)
        .args([
            "--backend",
            "jsonl",
            "--key",
            "arch/entry",
            "--layer",
            "core",
            "--kind",
            "fact",
            "--value",
            "{\"port\":8080}",
            "--author",
            "planner",
            "--json",
        ])
        .run_json();
    assert_eq!(wval.get("version").and_then(Value::as_u64), Some(1));

    let (_, rval) = HarnessCmd::new(&dir)
        .args(["bb", "read", "--store"])
        .arg(&store)
        .args(["--backend", "jsonl", "--key", "arch/entry", "--json"])
        .run_json();
    let entry = rval.get("entry").unwrap_or(&rval);
    assert_eq!(entry.get("key").and_then(Value::as_str), Some("arch/entry"));
    assert_eq!(entry.get("layer").and_then(Value::as_str), Some("core"));
    assert_eq!(entry.get("kind").and_then(Value::as_str), Some("fact"));
}

#[test]
fn t1_f12_bb_write_and_read_sqlite_roundtrip() {
    let dir = TestDir::new("f12_sqlite_rw");
    let store = dir.child("bb.sqlite");
    let (_, wval) = HarnessCmd::new(&dir)
        .args(["bb", "write", "--store"])
        .arg(&store)
        .args([
            "--backend",
            "sqlite",
            "--key",
            "audit/finding-1",
            "--layer",
            "working",
            "--kind",
            "finding",
            "--value",
            "unchecked unwrap in parser",
            "--author",
            "auditor",
            "--json",
        ])
        .run_json();
    assert_eq!(wval.get("version").and_then(Value::as_u64), Some(1));

    let (_, rval) = HarnessCmd::new(&dir)
        .args(["bb", "read", "--store"])
        .arg(&store)
        .args(["--backend", "sqlite", "--key", "audit/finding-1", "--json"])
        .run_json();
    let entry = rval.get("entry").unwrap_or(&rval);
    assert_eq!(entry.get("kind").and_then(Value::as_str), Some("finding"));
    assert_eq!(entry.get("author").and_then(Value::as_str), Some("auditor"));
}

#[test]
fn t1_f12_bb_list_filters_layer_kind_prefix_topk() {
    let dir = TestDir::new("f12_list_filter");
    let store = dir.child("bb.jsonl");
    for (k, layer, kind) in [
        ("core/a", "core", "fact"),
        ("work/b", "working", "finding"),
        ("work/c", "working", "hint"),
        ("arch/d", "archive", "finding"),
    ] {
        let out = HarnessCmd::new(&dir)
            .args(["bb", "write", "--store"])
            .arg(&store)
            .args([
                "--backend", "jsonl", "--key", k, "--layer", layer, "--kind", kind, "--value", k,
                "--author", "tester", "--json",
            ])
            .run();
        assert!(out.success, "write {k} failed: {}", out.stderr);
    }

    let (_, filtered) = HarnessCmd::new(&dir)
        .args(["bb", "list", "--store"])
        .arg(&store)
        .args([
            "--backend", "jsonl", "--layer", "working", "--kind", "finding", "--prefix", "work/",
            "--top-k", "1", "--json",
        ])
        .run_json();
    let entries = filtered.get("entries").and_then(Value::as_array).expect("entries array");
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].get("key").and_then(Value::as_str), Some("work/b"));
}

#[test]
fn t1_f12_bb_claim_and_release_intent_lifecycle() {
    let dir = TestDir::new("f12_claim_release");
    let store = dir.child("bb.sqlite");
    let (_, claim) = HarnessCmd::new(&dir)
        .args(["bb", "claim", "--store"])
        .arg(&store)
        .args([
            "--backend", "sqlite", "--key", "file:src/lib.rs", "--owner", "worker-1",
            "--lease-secs", "60", "--json",
        ])
        .run_json();
    assert_eq!(claim.get("claimed").and_then(Value::as_bool), Some(true));

    let (_, rel) = HarnessCmd::new(&dir)
        .args(["bb", "release", "--store"])
        .arg(&store)
        .args([
            "--backend", "sqlite", "--key", "file:src/lib.rs", "--owner", "worker-1", "--json",
        ])
        .run_json();
    assert_eq!(rel.get("released").and_then(Value::as_bool), Some(true));
}

#[test]
fn t1_f12_bb_version_increments_monotonically_on_overwrite() {
    let dir = TestDir::new("f12_version");
    let store = dir.child("bb.jsonl");
    for expected_ver in [1_u64, 2, 3] {
        let (_, val) = HarnessCmd::new(&dir)
            .args(["bb", "write", "--store"])
            .arg(&store)
            .args([
                "--backend", "jsonl", "--key", "k/1", "--layer", "working", "--kind", "fact",
                "--value", "v", "--author", "a", "--json",
            ])
            .run_json();
        assert_eq!(val.get("version").and_then(Value::as_u64), Some(expected_ver));
    }
}

#[test]
fn t2_f12_bb_claim_conflict_foreign_owner_rejected() {
    let dir = TestDir::new("f12_conflict");
    let store = dir.child("bb.sqlite");
    let (_, c1) = HarnessCmd::new(&dir)
        .args(["bb", "claim", "--store"])
        .arg(&store)
        .args(["--backend", "sqlite", "--key", "lock/a", "--owner", "alice", "--lease-secs", "120", "--json"])
        .run_json();
    assert_eq!(c1.get("claimed").and_then(Value::as_bool), Some(true));

    let out2 = HarnessCmd::new(&dir)
        .args(["bb", "claim", "--store"])
        .arg(&store)
        .args(["--backend", "sqlite", "--key", "lock/a", "--owner", "bob", "--lease-secs", "120", "--json"])
        .run();
    if out2.success {
        let c2 = out2.parse_json();
        assert_eq!(c2.get("claimed").and_then(Value::as_bool), Some(false));
    } else {
        assert_failure_diagnostic(&out2, "foreign claim conflict must fail or return claimed=false");
        let msg = format!("{}{}", out2.stdout, out2.stderr).to_lowercase();
        assert!(
            msg.contains("claim") || msg.contains("lock") || msg.contains("conflict") || msg.contains("owner"),
            "expected lock conflict diagnostic, got: {msg}"
        );
    }
}

#[test]
fn t2_f12_bb_claim_zero_lease_immediately_expired() {
    let dir = TestDir::new("f12_zero_lease");
    let store = dir.child("bb.jsonl");
    let (_, c1) = HarnessCmd::new(&dir)
        .args(["bb", "claim", "--store"])
        .arg(&store)
        .args(["--backend", "jsonl", "--key", "lock/z", "--owner", "alice", "--lease-secs", "0", "--json"])
        .run_json();
    assert_eq!(c1.get("claimed").and_then(Value::as_bool), Some(true));

    let (_, c2) = HarnessCmd::new(&dir)
        .args(["bb", "claim", "--store"])
        .arg(&store)
        .args(["--backend", "jsonl", "--key", "lock/z", "--owner", "bob", "--lease-secs", "60", "--json"])
        .run_json();
    assert_eq!(
        c2.get("claimed").and_then(Value::as_bool),
        Some(true),
        "lease_secs=0 must allow immediate takeover by bob"
    );
}

#[test]
fn t2_f12_bb_release_wrong_owner_fails_or_false() {
    let dir = TestDir::new("f12_wrong_owner");
    let store = dir.child("bb.jsonl");
    let (_, c1) = HarnessCmd::new(&dir)
        .args(["bb", "claim", "--store"])
        .arg(&store)
        .args(["--backend", "jsonl", "--key", "lock/x", "--owner", "alice", "--lease-secs", "60", "--json"])
        .run_json();
    assert_eq!(c1.get("claimed").and_then(Value::as_bool), Some(true));

    let rel = HarnessCmd::new(&dir)
        .args(["bb", "release", "--store"])
        .arg(&store)
        .args(["--backend", "jsonl", "--key", "lock/x", "--owner", "mallory", "--json"])
        .run();
    if rel.success {
        let v = rel.parse_json();
        assert_eq!(v.get("released").and_then(Value::as_bool), Some(false));
    } else {
        assert_failure_diagnostic(&rel, "release by wrong owner must fail or return released=false");
    }
    let bob_claim = HarnessCmd::new(&dir)
        .args(["bb", "claim", "--store"])
        .arg(&store)
        .args(["--backend", "jsonl", "--key", "lock/x", "--owner", "bob", "--lease-secs", "60", "--json"])
        .run();
    if bob_claim.success {
        assert_eq!(
            bob_claim.parse_json().get("claimed").and_then(Value::as_bool),
            Some(false),
            "alice's lock must remain intact after wrong-owner release"
        );
    } else {
        assert_failure_diagnostic(&bob_claim, "bob must remain blocked by alice's lock");
    }
}

#[test]
fn t2_f12_bb_empty_key_rejected_nonzero() {
    let dir = TestDir::new("f12_empty_key");
    let store = dir.child("bb.jsonl");
    let out = HarnessCmd::new(&dir)
        .args(["bb", "write", "--store"])
        .arg(&store)
        .args([
            "--backend", "jsonl", "--key", "", "--layer", "working", "--kind", "fact", "--value",
            "x", "--author", "a",
        ])
        .run();
    assert_failure_diagnostic(&out, "empty blackboard key must fail");
}

#[test]
fn t2_f12_bb_same_owner_renews_idempotently() {
    let dir = TestDir::new("f12_renew");
    let store = dir.child("bb.sqlite");
    for _ in 0..2 {
        let (_, val) = HarnessCmd::new(&dir)
            .args(["bb", "claim", "--store"])
            .arg(&store)
            .args(["--backend", "sqlite", "--key", "lock/r", "--owner", "alice", "--lease-secs", "30", "--json"])
            .run_json();
        assert_eq!(val.get("claimed").and_then(Value::as_bool), Some(true));
    }
}

