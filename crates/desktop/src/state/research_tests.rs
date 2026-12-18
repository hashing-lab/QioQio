use super::*;
use crate::state::blackboard::BlackboardSnapshot;
use chrono::Utc;
use qioqio_core::{AgentId, BlackboardEntry, BlackboardEntryKind, BlackboardLayer};
use qioqio_plugins::m14_frontier_ledger::FrontierCell;
use serde_json::json;

#[test]
fn citation_rewrite_links_valid_indices_and_skips_code_and_existing_links() {
    let md = "Fact [1] and pair [2, 3]. Keep `arr[1]`, [1](https://example.com), [99], and ![img[1]](a.png).\n[1]: https://ref.example";
    let rewritten = rewrite_research_citations(md, 3);
    assert!(
        rewritten.contains("[\\[1\\]](qioqio-cite://source/1)"),
        "rewritten={rewritten}"
    );
    assert!(
        rewritten.contains("[\\[2\\]](qioqio-cite://source/2), [\\[3\\]](qioqio-cite://source/3)"),
        "rewritten={rewritten}"
    );
    assert!(rewritten.contains("`arr[1]`"), "must preserve code span");
    assert!(
        rewritten.contains("[1](https://example.com)"),
        "must preserve existing markdown link"
    );
    assert!(rewritten.contains("[99]"), "out-of-range index stays literal");
    assert!(
        rewritten.contains("[1]: https://ref.example"),
        "reference definition stays literal"
    );
    assert_eq!(parse_citation_href("qioqio-cite://source/2"), Some(2));
    assert_eq!(parse_citation_href("qioqio-cite://source/0"), None);
    assert_eq!(parse_citation_href("https://example.com"), None);
}

#[test]
fn projects_sources_report_frontier_and_m08_badges_from_disk_and_blackboard() {
    let dir = tempfile::tempdir().expect("tempdir");
    let research_dir = dir.path().join(".qioqio/research/thr-1");
    let sources_dir = research_dir.join("sources");
    fs::create_dir_all(&sources_dir).expect("mkdir sources");
    fs::write(
        sources_dir.join("abc123_rfc.md"),
        "# RFC 9110\n\nHTTP semantics specification excerpt line.\n",
    )
    .expect("write md");
    fs::write(
        sources_dir.join("abc123_rfc.meta.json"),
        serde_json::to_string_pretty(&json!({
            "source_id": "src-rfc",
            "requested_url": "https://datatracker.ietf.org/doc/html/rfc9110",
            "final_url": "https://datatracker.ietf.org/doc/html/rfc9110",
            "independence_key": "ietf.org",
            "title": "RFC 9110: HTTP Semantics",
            "fetched_at_utc": "2026-12-17T00:00:00Z",
            "channel": "deepseek_fetch"
        }))
        .unwrap(),
    )
    .expect("write meta");
    fs::write(research_dir.join("report.md"), "# Research Report\n\nFindings [1].\n")
        .expect("write report");

    fs::write(
        research_dir.join("verification_status.json"),
        r#"{"sources":[{"source_id":"src-rfc","status":"verified"}]}"#,
    ).unwrap();
    let mut bb = BlackboardSnapshot::default();
    let ev_entry = BlackboardEntry::new(
        "frontier/evidence/e2",
        BlackboardLayer::Working,
        BlackboardEntryKind::Fact,
        json!({
            "title": "Conflicting benchmark",
            "evidence_event_id": "ev-1",
            "provenance": {
                "source_id": "src-blog",
                "source_locator": "https://bench.example.org/post",
                "independence_key": "example.org",
                "channel": "browser_dom",
                "verbatim_excerpt": "Benchmarks showed opposite latency trend.",
                "contradicts": ["src-rfc"]
            }
        }),
        AgentId::from_string("worker"),
    );
    bb.entries.push(ev_entry);
    let verified_cell: FrontierCell = serde_json::from_value(json!({
        "cell_key": "rfc9110::primary_evidence",
        "surface_key": "rfc9110",
        "dimension": "primary_evidence",
        "path_prefix": "/",
        "state": { "state": "verified", "evidence_event_id": "ev-1" },
        "base_priority": 1.0,
        "updated_at": Utc::now(),
    }))
    .expect("verified frontier cell");
    let closed_cell: FrontierCell = serde_json::from_value(json!({
        "cell_key": "blog::counter_evidence",
        "surface_key": "blog",
        "dimension": "counter_evidence",
        "path_prefix": "/",
        "state": { "state": "hard_closed", "evidence_event_id": "ev-2" },
        "base_priority": 1.0,
        "updated_at": Utc::now(),
    }))
    .expect("hard_closed frontier cell");
    bb.frontier_cells.push(verified_cell);
    bb.frontier_cells.push(closed_cell);

    let snap = project_research_snapshot(&bb, Some(dir.path()), Some("thr-1"), None);
    assert!(snap.has_report());
    assert!(snap.report_markdown.as_deref().unwrap().contains("Research Report"));
    assert_eq!(snap.sources.len(), 2);
    assert_eq!(snap.sources[0].index, 1);
    assert_eq!(snap.sources[0].verification, CitationVerificationStatus::Verified);
    assert_eq!(snap.sources[0].channel_label, "DeepSeek API");
    assert_eq!(snap.sources[1].index, 2);
    assert_eq!(snap.sources[1].verification, CitationVerificationStatus::Contradicted);
    assert_eq!(snap.sources[1].channel_label, "Browser DOM");
    assert_eq!(snap.verified_count, 1);
    assert_eq!(snap.contradicted_count, 1);
    assert_eq!(snap.frontier.covered, 2);
    assert_eq!(snap.frontier.total, 2);
    assert_eq!(snap.frontier.closed_boundaries, 1);
}

#[test]
fn detects_human_action_required_challenge_notice() {
    let out = "Browser task paused (human_action_required): challenge at https://example.com/verify.";
    let detected = detect_human_action_required("browser_research", out);
    assert_eq!(
        detected.as_ref().and_then(|(u, _)| u.as_deref()),
        Some("https://example.com/verify")
    );
    assert!(detect_human_action_required("read", out).is_none());
}

#[test]
fn missing_current_session_never_borrows_another_report_or_sources() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join(".qioqio/research");
    fs::create_dir_all(root.join("other/sources")).unwrap();
    fs::write(root.join("other/report.md"), "# Other session").unwrap();
    fs::write(root.join("report.md"), "# Shared report").unwrap();
    fs::write(root.join("other/sources/item.meta.json"), r#"{"source_id":"other"}"#).unwrap();
    for tid in [Some("missing"), None] {
        let snap = project_research_snapshot(&BlackboardSnapshot::default(), Some(dir.path()), tid, None);
        assert!(!snap.has_report());
        assert!(snap.sources.is_empty());
    }

    // A nested research run can have a different ID from the desktop thread.
    let mut bb = BlackboardSnapshot::default();
    bb.entries.push(BlackboardEntry::new(
        "research/meta", BlackboardLayer::Working, BlackboardEntryKind::Fact,
        json!({"session_id":"child-run", "report_path":".qioqio/research/other/report.md"}),
        AgentId::from_string("fixture"),
    ));
    fs::create_dir_all(root.join("child-run")).unwrap();
    fs::write(root.join("child-run/report.md"), "# Child report").unwrap();
    let snap = project_research_snapshot(&bb, Some(dir.path()), Some("parent"), None);
    assert_eq!(snap.report_markdown.as_deref(), Some("# Child report"));
    assert!(snap.sources.is_empty());
}

#[test]
fn source_badge_requires_an_explicit_verification_record() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join(".qioqio/research/thread");
    fs::create_dir_all(root.join("sources")).unwrap();
    fs::write(root.join("sources/doc.meta.json"), r#"{"source_id":"fixture","final_url":"https://example.org/Paper"}"#).unwrap();
    fs::write(root.join("sources/doc.md"), "A local snapshot alone is not proof.").unwrap();
    let project = || project_research_snapshot(&BlackboardSnapshot::default(), Some(dir.path()), Some("thread"), None);
    assert_eq!(project().unverified_count, 1);
    fs::write(root.join("verification_status.json"), r#"{"sources":[{"url":"https://example.org/paper","status":"verified"}]}"#).unwrap();
    assert_eq!(project().unverified_count, 1);
    fs::write(root.join("verification_status.json"), r#"{"sources":[{"source_id":"fixture","status":"verified"}]}"#).unwrap();
    assert_eq!(project().verified_count, 1);
}

#[cfg(unix)]
#[test]
fn research_surface_ignores_artifact_symlinks() {
    use std::os::unix::fs::symlink;
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join(".qioqio/research");
    fs::create_dir_all(root.join("a/sources")).unwrap();
    fs::create_dir_all(root.join("b/sources")).unwrap();
    fs::write(root.join("b/report.md"), "Other report").unwrap();
    fs::write(root.join("b/sources/doc.meta.json"), r#"{"source_id":"other"}"#).unwrap();
    symlink(root.join("b/report.md"), root.join("a/report.md")).unwrap();
    symlink(root.join("b/sources/doc.meta.json"), root.join("a/sources/doc.meta.json")).unwrap();
    symlink(root.join("b"), root.join("c")).unwrap();
    for tid in ["a", "c"] {
        let snap = project_research_snapshot(&BlackboardSnapshot::default(), Some(dir.path()), Some(tid), None);
        assert!(!snap.has_report());
        assert!(snap.sources.is_empty());
    }
}
