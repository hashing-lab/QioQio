use std::fs::{self, OpenOptions};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command;

use qioqio_core::SessionId;
use qioqio_daemon::local_session::{RoomFeedKind, RoomMemberSpec};

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Result<Self, std::io::Error> {
        let dir = std::env::temp_dir().join(format!(
            "qioqio-room-host-test-{}-{}",
            std::process::id(),
            SessionId::new()
        ));
        fs::create_dir_all(&dir)?;
        Ok(Self(dir))
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

use super::dispatch::{find_spec, resolve_send_targets};
use super::feed::RoomFeedStore;
use super::member::{safe_member_dir_name, validate_member_executor};
use super::worktree::{provision_task_worktree_sync, sanitize_slug};

fn member(id: &str, handle: &str, executor: &str, is_lead: bool) -> RoomMemberSpec {
    RoomMemberSpec {
        id: id.to_owned(),
        handle: handle.to_owned(),
        display_name: handle.to_owned(),
        executor: executor.to_owned(),
        provider: None,
        model_id: None,
        effort: None,
        role_prompt: None,
        read_only: false,
        is_lead,
        context_window: None,
    }
}

#[test]
fn feed_store_appends_reloads_tolerating_truncated_tail_and_builds_sliding_delta() {
    let dir = TempDir::new().unwrap();
    let feed_path = dir.path().join("room_feed.jsonl");

    {
        let mut store = RoomFeedStore::open(feed_path.clone()).unwrap();
        assert_eq!(store.latest_seq(), 0);
        assert!(store.build_room_delta(0, None, 24, 12_000).is_none());

        let e1 = store
            .append(
                RoomFeedKind::User,
                None,
                None,
                vec!["coder".to_owned()],
                "Implement token refresh".to_owned(),
                None,
            )
            .unwrap();
        assert_eq!(e1.seq, 1);

        let e2 = store
            .append(
                RoomFeedKind::MemberReply,
                Some("m-coder".to_owned()),
                Some("coder".to_owned()),
                Vec::new(),
                "Updated auth.rs with refresh jitter".to_owned(),
                None,
            )
            .unwrap();
        assert_eq!(e2.seq, 2);

        let e3 = store
            .append(
                RoomFeedKind::MemberReply,
                Some("m-reviewer".to_owned()),
                Some("reviewer".to_owned()),
                Vec::new(),
                "LGTM, verified edge cases".to_owned(),
                None,
            )
            .unwrap();
        assert_eq!(e3.seq, 3);
    }

    // Append a trailing truncated line (simulating crash mid-write).
    {
        let mut f = OpenOptions::new().append(true).open(&feed_path).unwrap();
        f.write_all(b"{\"seq\":4,\"kind\":\"user\",\"text\":\"trun").unwrap();
    }

    let reloaded = RoomFeedStore::open(feed_path).unwrap();
    assert_eq!(reloaded.latest_seq(), 3);
    assert_eq!(reloaded.last_seq_for_member("m-coder"), 2);
    assert_eq!(reloaded.last_seq_for_member("m-reviewer"), 3);
    assert_eq!(reloaded.last_seq_for_member("m-unknown"), 0);

    // Exclude m-coder: sees seq 1 and seq 3 only.
    let delta = reloaded
        .build_room_delta(0, Some("m-coder"), 24, 12_000)
        .expect("unseen entries exist");
    assert!(delta.contains("<room_delta from_seq=\"1\" to_seq=\"3\">"));
    assert!(delta.contains("Implement token refresh"));
    assert!(!delta.contains("Updated auth.rs"));
    assert!(delta.contains("LGTM, verified edge cases"));

    // Cursor at latest_seq -> returns None.
    assert!(reloaded.build_room_delta(3, None, 24, 12_000).is_none());

    // Sliding window max_entries=1 keeps newest matching entry (seq 3).
    let single = reloaded
        .build_room_delta(0, None, 1, 12_000)
        .expect("window of 1");
    assert!(single.contains("<room_delta from_seq=\"3\" to_seq=\"3\">"));
    assert!(!single.contains("Implement token refresh"));

    // build_room_delta_up_to filters out newer entries and attaches blackboard summary.
    let bounded = reloaded
        .build_room_delta_up_to(0, 2, Some("m-reviewer"), 24, 12_000, Some("- auth/status: ready"))
        .expect("bounded delta");
    assert!(bounded.contains("from_seq=\"1\" to_seq=\"2\""));
    assert!(bounded.contains("<room_blackboard>"));
    // Blackboard summary still emits even when no new public feed entries occurred.
    let bb_only = reloaded
        .build_room_delta_up_to(3, 3, Some("m-reviewer"), 24, 12_000, Some("- auth/status: ready"))
        .expect("blackboard-only delta");
    assert!(bb_only.contains("<room_blackboard>"));
    assert!(bb_only.contains("- auth/status: ready"));
    assert!(!bb_only.contains("<room_delta"));
}

#[test]
fn task_worktree_provisions_real_git_repo_and_falls_back_gracefully_for_non_git() {
    // 1. Non-git directory gracefully returns Ok(None).
    let non_git = TempDir::new().unwrap();
    let res_non_git =
        provision_task_worktree_sync(non_git.path(), Some("oauth"), "m-coder", "coder").unwrap();
    assert!(res_non_git.is_none());

    // 2. Git repo with no commits yet (unborn HEAD) gracefully returns Ok(None).
    let git_dir = TempDir::new().unwrap();
    let status = Command::new("git")
        .arg("-C")
        .arg(git_dir.path())
        .args(["init", "-q"])
        .status()
        .expect("git init");
    assert!(status.success());
    let res_unborn =
        provision_task_worktree_sync(git_dir.path(), Some("oauth"), "m-coder", "coder").unwrap();
    assert!(res_unborn.is_none());

    // 3. Git repo with commit provisions isolated worktree + branch.
    fs::write(git_dir.path().join("README.md"), "# room test\n").unwrap();
    assert!(
        Command::new("git")
            .arg("-C")
            .arg(git_dir.path())
            .args(["add", "README.md"])
            .status()
            .unwrap()
            .success()
    );
    assert!(
        Command::new("git")
            .arg("-C")
            .arg(git_dir.path())
            .args([
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.com",
                "commit",
                "-q",
                "-m",
                "init",
            ])
            .status()
            .unwrap()
            .success()
    );

    let (eff_dir, wt) = provision_task_worktree_sync(
        git_dir.path(),
        Some("OAuth Refresh!"),
        "m-coder",
        "coder",
    )
    .unwrap()
    .expect("worktree provisioned");

    assert!(wt.task_id.starts_with("room-"));
    assert!(wt.branch.starts_with("qioqio/room-oauth-refresh-"));
    assert_eq!(wt.member_id.as_deref(), Some("m-coder"));
    assert_eq!(wt.member_handle.as_deref(), Some("coder"));
    let wt_path = std::path::Path::new(&wt.path);
    assert!(wt_path.is_dir(), "worktree dir must exist at {}", wt.path);
    assert_eq!(eff_dir, wt_path);
    assert!(wt_path.join("README.md").is_file());
    assert_eq!(sanitize_slug(Some("  Fix #42 / Auth  "), "coder"), "fix-42-auth");
}

#[test]
fn target_resolution_handles_explicit_mentions_all_and_defaults() {
    let roster = vec![
        member("m-lead", "lead", "native", true),
        member("m-coder", "coder", "native", false),
        member("m-rev", "reviewer", "acp:claude_code", false),
    ];

    // Explicit member IDs / handles.
    let t1 = resolve_send_targets(&roster, None, &["m-coder".into(), "@REVIEWER".into()], "hi");
    assert_eq!(
        t1.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(),
        vec!["m-coder", "m-rev"]
    );

    // Inline @mentions with ASCII, CJK punctuation, and leading parentheses.
    let t2 = resolve_send_targets(&roster, None, &[], "@coder, please patch and @reviewer: verify.");
    assert_eq!(
        t2.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(),
        vec!["m-coder", "m-rev"]
    );
    let t_cjk = resolve_send_targets(&roster, None, &[], "请(@coder)，帮忙修一下并让@reviewer：复核");
    assert_eq!(
        t_cjk.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(),
        vec!["m-coder", "m-rev"]
    );

    // Inline @all expands to all members in roster order.
    let t3 = resolve_send_targets(&roster, None, &[], "@all status check");
    assert_eq!(t3.len(), 3);

    // Fallback to default_target_member_id when no mentions.
    let t4 = resolve_send_targets(&roster, Some("m-coder"), &[], "general update");
    assert_eq!(t4.len(), 1);
    assert_eq!(t4[0].id, "m-coder");

    // Fallback to Lead when default_target_member_id is None.
    let t5 = resolve_send_targets(&roster, None, &[], "coordinate this");
    assert_eq!(t5.len(), 1);
    assert_eq!(t5[0].id, "m-lead");

    assert_eq!(find_spec(&roster, "@Coder").map(|m| m.id.as_str()), Some("m-coder"));
}

#[test]
fn member_validation_enforces_antigravity_redline_and_safe_dir_names() {
    assert!(validate_member_executor(&member("m1", "c", "native", false)).is_ok());
    assert!(validate_member_executor(&member("m2", "a", "acp:antigravity", false)).is_ok());
    assert!(validate_member_executor(&member("m3", "cl", "acp:claude_code", false)).is_ok());

    for bad in ["antigravity", "proxy:antigravity", "acp:antigravity_proxy", "agy"] {
        assert!(
            validate_member_executor(&member("m-bad", "bad", bad, false)).is_err(),
            "expected '{bad}' to be rejected"
        );
    }

    let mut bad_provider = member("m-bad-prov", "bad", "native", false);
    bad_provider.provider = Some("antigravity-proxy".to_owned());
    assert!(validate_member_executor(&bad_provider).is_err());

    assert_eq!(safe_member_dir_name("m-coder_1"), "m-coder_1");
    let escaped = safe_member_dir_name("../etc/passwd");
    assert!(!escaped.contains(".."));
    assert!(!escaped.contains('/'));
}
