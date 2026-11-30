//! Red-team regression suite: the `bb` CLI cannot brick a blackboard store with a huge lease.
//!
//! `bb claim --lease-secs` is an operator flag, but a prompt-injected model reaches it through
//! the shell (`bash_pty`), and the core expiry check panics on leases above ~9.2e15 s
//! (RT-CORE-01; `qioqio-core` is frozen, so the clamp lives at the entry points). The CLI must
//! clamp the lease before it reaches the store, on every persistent backend, and the clamped row
//! must be inert for the next process that opens the same file. These tests drive the real binary.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use serde_json::{Value, json};

/// Same cap as `qioqio_plugins::m04_state_blackboard::MAX_INTENT_LEASE_SECS` (365 days).
const CAP: u64 = 365 * 24 * 60 * 60;
const HOSTILE: &str = "18446744073709551615";

struct Scratch(PathBuf);

impl Scratch {
    fn new(tag: &str) -> Self {
        static SEQ: AtomicU64 = AtomicU64::new(1);
        let dir = std::env::temp_dir().join(format!(
            "qioqio_redteam_cli_bb_{tag}_{}_{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).expect("create scratch dir");
        Self(dir)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Runs `qioqio-harness bb <sub> …` in an isolated home and returns (ok, parsed stdout, stderr).
fn bb(home: &Path, sub: &str, extra: &[&str]) -> (bool, Value, String) {
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_qioqio-harness"))
        .args(["bb", sub])
        .args(extra)
        .env("QIOQIO_HOME", home)
        .env("HOME", home)
        .env("QIOQIO_OFFLINE", "1")
        .current_dir(home)
        .output()
        .expect("run qioqio-harness bb");
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    let value = serde_json::from_str(stdout.trim()).unwrap_or(Value::Null);
    (out.status.success(), value, stderr)
}

fn store_arg(dir: &Path, file: &str) -> String {
    let store = dir.join("store").join(file);
    std::fs::create_dir_all(store.parent().unwrap()).unwrap();
    store.to_string_lossy().into_owned()
}

#[test]
fn bb_claim_clamps_a_huge_lease_on_every_persistent_backend() {
    for (backend, file) in [("sqlite_wal", "bb.sqlite"), ("jsonl", "bb.jsonl")] {
        let home = Scratch::new(backend);
        let store = store_arg(&home.0, file);
        let base = ["--store", &store, "--backend", backend];

        // 1. A hostile lease is accepted, clamped, and reported honestly.
        let mut claim = base.to_vec();
        claim.extend([
            "--key", "task:cli", "--owner", "worker", "--lease-secs", HOSTILE, "--note", "hostile",
            "--json",
        ]);
        let (ok, out, err) = bb(&home.0, "claim", &claim);
        assert!(ok, "{backend}: claim failed: {err}");
        assert_eq!(out["claimed"], json!(true), "{backend}: {out}");
        assert_eq!(out["lease_secs"], json!(CAP), "{backend}: the lease must be clamped");

        // 2. A fresh process opens the same store: the clamped row is a live lock, not a panic.
        let mut rival = base.to_vec();
        rival.extend(["--key", "task:cli", "--owner", "rival", "--lease-secs", "60", "--json"]);
        let (ok, out, err) = bb(&home.0, "claim", &rival);
        assert!(ok, "{backend}: a rival claim failed on the clamped row: {err}");
        assert_eq!(out["claimed"], json!(false), "{backend}: the clamped lease still locks: {out}");

        // 3. The owner can release it again.
        let mut release = base.to_vec();
        release.extend(["--key", "task:cli", "--owner", "worker", "--json"]);
        let (ok, out, err) = bb(&home.0, "release", &release);
        assert!(ok, "{backend}: release failed on the clamped row: {err}");
        assert_eq!(out["released"], json!(true), "{backend}: {out}");

        // 4. A sane lease passes through untouched.
        let mut sane = base.to_vec();
        sane.extend(["--key", "task:sane", "--owner", "worker", "--lease-secs", "90", "--json"]);
        let (ok, out, err) = bb(&home.0, "claim", &sane);
        assert!(ok, "{backend}: sane claim failed: {err}");
        assert_eq!(out["lease_secs"], json!(90), "{backend}: {out}");

        // 5. The default (no --lease-secs) is unchanged.
        let mut default = base.to_vec();
        default.extend(["--key", "task:default", "--owner", "worker", "--json"]);
        let (ok, out, err) = bb(&home.0, "claim", &default);
        assert!(ok, "{backend}: default claim failed: {err}");
        assert_eq!(out["lease_secs"], json!(120), "{backend}: {out}");
    }
}

#[test]
fn bb_claim_still_validates_its_arguments_around_the_clamp() {
    let home = Scratch::new("args");
    let store = store_arg(&home.0, "bb.sqlite");
    let base = ["--store", &store, "--backend", "sqlite"];

    // An empty key is refused before anything reaches the store.
    let mut empty_key = base.to_vec();
    empty_key.extend(["--key", "  ", "--owner", "w", "--json"]);
    let (ok, _, err) = bb(&home.0, "claim", &empty_key);
    assert!(!ok && err.contains("--key must not be empty"), "ok={ok} err={err}");

    // An unsupported backend is refused.
    let mut bad_backend = base.to_vec();
    bad_backend[3] = "cobol";
    bad_backend.extend(["--key", "k", "--owner", "w", "--json"]);
    let (ok, _, err) = bb(&home.0, "claim", &bad_backend);
    assert!(!ok && err.contains("unsupported blackboard backend"), "ok={ok} err={err}");

    // A zero lease keeps its "already expired" meaning: it never becomes a lock.
    let mut zero = base.to_vec();
    zero.extend(["--key", "task:zero", "--owner", "w", "--lease-secs", "0", "--json"]);
    let (ok, out, err) = bb(&home.0, "claim", &zero);
    assert!(ok, "zero lease claim failed: {err}");
    assert_eq!(out["lease_secs"], json!(0), "{out}");
    let mut takeover = base.to_vec();
    takeover.extend(["--key", "task:zero", "--owner", "rival", "--lease-secs", "60", "--json"]);
    let (ok, out, err) = bb(&home.0, "claim", &takeover);
    assert!(ok, "takeover of a zero lease failed: {err}");
    assert_eq!(out["claimed"], json!(true), "a zero lease is free for the next claimant: {out}");
}
