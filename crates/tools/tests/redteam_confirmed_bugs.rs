//! CONFIRMED-BUG reproductions for `qioqio-tools` (unconditional regression gates).
//!
//! Every test asserts the **correct** behaviour. While the defect is present the assertion
//! now run unconditionally under `cargo test --workspace` so any regression stays red. Root-cause analysis and
//! minimal fix diffs: `REDTEAM_AUDIT_REPORT.md` (IDs `RT-TOOLS-xx`).
#![cfg(target_os = "linux")]

use qioqio_core::{AgentId, SessionId, Tool, ToolContext};
use qioqio_tools::ReadTool;
use serde_json::json;

/// Peak resident set size of this process in KiB (Linux `/proc/self/status` `VmHWM`).
fn peak_rss_kib() -> u64 {
    let status = std::fs::read_to_string("/proc/self/status").unwrap();
    status
        .lines()
        .find(|l| l.starts_with("VmHWM:"))
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|kb| kb.parse().ok())
        .unwrap_or(0)
}

#[tokio::test]
async fn bug_tool_01_read_tool_loads_the_whole_file_no_matter_how_small_the_window_is() {
    let tmp = tempfile::tempdir().unwrap();
    let ws = tmp.path().join("ws");
    std::fs::create_dir_all(&ws).unwrap();
    let ctx = ToolContext::new(SessionId::new(), AgentId::from_string("worker"), ws.clone()).with_work_dir(ws.clone());

    // A sparse 256 MiB file made of NUL bytes (valid UTF-8, one gigantic line): costs nothing
    // on disk, which is exactly what a large dataset / log / core dump in a workspace looks like.
    const SIZE_MIB: u64 = 256;
    let huge = ws.join("dataset.bin");
    let file = std::fs::OpenOptions::new().write(true).create_new(true).open(&huge).unwrap();
    file.set_len(SIZE_MIB << 20).unwrap();
    drop(file);

    let before = peak_rss_kib();
    let started = std::time::Instant::now();
    let out = ReadTool::new()
        .execute(json!({"path": "dataset.bin", "offset": 1, "limit": 1}), &ctx)
        .await;
    let after = peak_rss_kib();
    let growth_mib = after.saturating_sub(before) / 1024;
    let out = out.unwrap_or_else(|e| panic!("read must succeed on a UTF-8 file: {e}"));
    assert!(out.content.starts_with("1:"), "first line only: {} bytes", out.content.len());
    assert!(
        growth_mib < 64,
        "CONFIRMED BUG RT-TOOLS-01 (tools/src/fs_tools.rs ReadTool::execute): the tool always \
         does `fs::read` + `String::from_utf8` + `split_logical_lines` on the whole file before \
         applying `offset`/`limit` (and returns the entire line however long it is). Reading one \
         line of a {SIZE_MIB} MiB file cost {growth_mib} MiB of peak RSS and returned a \
         {}-byte ToolOutput in {:?}; a multi-GiB file OOM-kills the harness and the blob is then \
         handed to the model / event log.",
        out.content.len(),
        started.elapsed()
    );
    assert!(huge.exists());
}
