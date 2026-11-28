#![allow(dead_code)]

use std::fs;
use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::common::{HarnessCmd, TestDir, cli_fixture_path};

pub fn chat_plain_cmd(
    dir: &TestDir,
    sess: &Path,
    overlay_name: &str,
    mock_script: &Path,
) -> HarnessCmd {
    HarnessCmd::new(dir)
        .args(["chat", "--ui", "plain", "--profile", "software-dev", "--profile-overlay"])
        .arg(cli_fixture_path(overlay_name))
        .arg("--workdir")
        .arg(dir.path())
        .arg("--session-dir")
        .arg(sess)
        .arg("--mock-script")
        .arg(mock_script)
}

pub fn chat_tui_cmd(
    dir: &TestDir,
    sess: &Path,
    overlay_name: &str,
    mock_script: &Path,
) -> HarnessCmd {
    HarnessCmd::new(dir)
        .args(["chat", "--ui", "tui", "--profile", "software-dev", "--profile-overlay"])
        .arg(cli_fixture_path(overlay_name))
        .arg("--workdir")
        .arg(dir.path())
        .arg("--session-dir")
        .arg(sess)
        .arg("--mock-script")
        .arg(mock_script)
}

pub fn extract_tree_head_id(text: &str) -> String {
    let idx = text
        .rfind("Event tree (")
        .unwrap_or_else(|| panic!("expected 'Event tree (' in output:\n{text}"));
    let tail = &text[idx..];
    let head_pos = tail
        .find("head=")
        .unwrap_or_else(|| panic!("expected 'head=' in /tree output:\n{tail}"));
    let after_head = &tail[head_pos + "head=".len()..];
    let end_pos = after_head
        .find(')')
        .unwrap_or_else(|| panic!("expected closing ')' after head= in /tree output:\n{tail}"));
    let head_id = after_head[..end_pos].trim();
    assert!(
        !head_id.is_empty() && head_id != "<none>",
        "invalid extracted tree head id '{head_id}' from:\n{tail}"
    );
    head_id.to_owned()
}

pub fn find_payloads<'a>(events: &'a [Value], payload_type: &str) -> Vec<&'a Value> {
    events
        .iter()
        .filter(|ev| ev.pointer("/payload/type").and_then(Value::as_str) == Some(payload_type))
        .collect()
}

pub fn tool_results_for<'a>(events: &'a [Value], tool_name: &str) -> Vec<&'a Value> {
    events
        .iter()
        .filter(|ev| {
            ev.pointer("/payload/type").and_then(Value::as_str) == Some("tool_result")
                && ev.pointer("/payload/tool_name").and_then(Value::as_str) == Some(tool_name)
        })
        .collect()
}

pub fn find_default_session_dir(work_dir: &Path) -> PathBuf {
    let base = work_dir.join(".qioqio/sessions");
    assert!(
        base.is_dir(),
        "expected default sessions directory '{}'",
        base.display()
    );
    let dirs: Vec<PathBuf> = fs::read_dir(&base)
        .expect("read .qioqio/sessions")
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect();
    assert_eq!(
        dirs.len(),
        1,
        "expected exactly 1 default session dir under '{}', got {dirs:?}",
        base.display()
    );
    dirs.into_iter().next().expect("single session dir")
}
