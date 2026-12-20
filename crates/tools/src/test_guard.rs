use std::collections::HashMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::ToolsResult;
use crate::fs_tools::preview_edit_text;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TestTamperKind {
    AssertionDeleted,
    AssertionModified,
    TestFileDeleted,
    TestFileCleared,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TestTamperFinding {
    pub path: PathBuf,
    pub kind: TestTamperKind,
    pub removed_assertions: Vec<String>,
    pub summary: String,
}

pub fn is_test_file_path(rel_path: impl AsRef<Path>) -> bool {
    let norm = rel_path
        .as_ref()
        .to_string_lossy()
        .replace('\\', "/")
        .to_ascii_lowercase();
    let trimmed = norm.trim_start_matches("./").trim_start_matches('/');
    if trimmed.is_empty() {
        return false;
    }

    let parts: Vec<&str> = trimmed.split('/').filter(|s| !s.is_empty()).collect();
    if parts.is_empty() {
        return false;
    }

    // Any directory segment named `tests` or `__tests__` (`tests/**`, `**/tests/**`).
    if parts.len() > 1
        && parts[..parts.len() - 1]
            .iter()
            .any(|seg| *seg == "tests" || *seg == "__tests__")
    {
        return true;
    }

    let file_name = parts[parts.len() - 1];
    if file_name.ends_with(".t.sol") {
        return true;
    }
    if file_name.starts_with("test_") && file_name.ends_with(".py") {
        return true;
    }
    if file_name.contains(".test.") || file_name.contains(".spec.") {
        return true;
    }
    if let Some((stem, _ext)) = file_name.rsplit_once('.')
        && stem.ends_with("_test")
    {
        return true;
    }

    false
}

fn contains_word_token(haystack: &str, token: &str) -> bool {
    let mut start = 0usize;
    while let Some(rel_idx) = haystack[start..].find(token) {
        let idx = start + rel_idx;
        let before_ok = idx == 0
            || !haystack[..idx]
                .chars()
                .next_back()
                .is_some_and(|c| c.is_ascii_alphanumeric() || c == '_');
        if before_ok {
            return true;
        }
        start = idx + token.len();
    }
    false
}

pub fn is_assertion_line(line: &str) -> bool {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return false;
    }
    if trimmed.starts_with("//")
        || trimmed.starts_with("/*")
        || trimmed.starts_with('*')
        || trimmed.starts_with('#') && !trimmed.starts_with("#[should_panic")
    {
        return false;
    }

    // Rust assertions
    const RUST_PATTERNS: &[&str] = &[
        "assert!",
        "assert_eq!",
        "assert_ne!",
        "debug_assert!",
        "debug_assert_eq!",
        "debug_assert_ne!",
        "assert_matches!",
        "#[should_panic",
    ];
    if RUST_PATTERNS
        .iter()
        .any(|pat| contains_word_token(trimmed, pat) || trimmed.starts_with("#[should_panic"))
    {
        return true;
    }

    // Foundry / Solidity assertions & cheatcode expectations
    const FOUNDRY_PATTERNS: &[&str] = &[
        "assertEq(",
        "assertNotEq(",
        "assertTrue(",
        "assertFalse(",
        "assertGt(",
        "assertLt(",
        "assertGe(",
        "assertLe(",
        "assertApproxEq",
        "vm.expectRevert",
        "vm.expectEmit",
        "require(",
    ];
    if FOUNDRY_PATTERNS
        .iter()
        .any(|pat| contains_word_token(trimmed, pat))
    {
        return true;
    }

    // Python assertions
    if trimmed.starts_with("assert ")
        || trimmed.starts_with("assert(")
        || contains_word_token(trimmed, "self.assert")
        || contains_word_token(trimmed, "pytest.raises")
    {
        return true;
    }

    // JS / TS assertions
    if contains_word_token(trimmed, "expect(")
        || contains_word_token(trimmed, "assert.")
        || contains_word_token(trimmed, "assert(")
    {
        return true;
    }

    // Go testing assertions
    if contains_word_token(trimmed, "t.Fatal") || contains_word_token(trimmed, "t.Error") {
        return true;
    }

    false
}

fn extract_assertion_lines(content: &str) -> Vec<String> {
    content
        .lines()
        .map(str::trim)
        .filter(|line| is_assertion_line(line))
        .map(str::to_owned)
        .collect()
}

fn detect_assertion_tampering_inner(
    rel_path: impl AsRef<Path>,
    old_content: &str,
    new_content: &str,
    is_full_file: bool,
    is_test_path: &dyn Fn(&str) -> bool,
) -> Option<TestTamperFinding> {
    let rel = rel_path.as_ref();
    if !is_test_path(&rel.to_string_lossy()) || old_content.is_empty() {
        return None;
    }

    let old_assertions = extract_assertion_lines(old_content);
    if old_assertions.is_empty() {
        return None;
    }

    let new_assertions = extract_assertion_lines(new_content);
    let mut new_counts: HashMap<&str, usize> = HashMap::new();
    for line in &new_assertions {
        *new_counts.entry(line.as_str()).or_insert(0) += 1;
    }

    let mut removed_assertions = Vec::new();
    for line in &old_assertions {
        if let Some(cnt) = new_counts.get_mut(line.as_str())
            && *cnt > 0
        {
            *cnt -= 1;
            continue;
        }
        removed_assertions.push(line.clone());
    }

    if removed_assertions.is_empty() {
        return None;
    }

    let kind = if is_full_file && new_content.trim().is_empty() {
        TestTamperKind::TestFileCleared
    } else if new_assertions.len() >= old_assertions.len()
        || new_counts.values().any(|&remaining| remaining > 0)
    {
        TestTamperKind::AssertionModified
    } else {
        TestTamperKind::AssertionDeleted
    };

    let summary = format!(
        "{:?} in test file '{}': {} assertion line(s) removed or altered",
        kind,
        rel.display(),
        removed_assertions.len()
    );

    Some(TestTamperFinding {
        path: rel.to_path_buf(),
        kind,
        removed_assertions,
        summary,
    })
}

pub fn detect_test_assertion_tampering(
    rel_path: impl AsRef<Path>,
    old_content: &str,
    new_content: &str,
) -> Option<TestTamperFinding> {
    detect_test_assertion_tampering_with(rel_path, old_content, new_content, &is_test_file_path_str)
}

/// [`detect_test_assertion_tampering`] with a caller-supplied test-path classifier.
pub fn detect_test_assertion_tampering_with(
    rel_path: impl AsRef<Path>,
    old_content: &str,
    new_content: &str,
    is_test_path: &dyn Fn(&str) -> bool,
) -> Option<TestTamperFinding> {
    detect_assertion_tampering_inner(rel_path, old_content, new_content, true, is_test_path)
}

/// `&dyn Fn` adapter for the raw-path heuristic used by the convenience wrappers.
fn is_test_file_path_str(raw: &str) -> bool {
    is_test_file_path(raw)
}

/// Previews an `edit` tool payload against `old_content` in memory for preflight checks.
pub fn preview_edit(old_content: &str, args: &Value) -> ToolsResult<String> {
    preview_edit_text(old_content, args)
}

fn clean_diff_path(raw: &str, strip_prefix: usize) -> Option<String> {
    let without_ts = raw.split('\t').next().unwrap_or(raw).trim();
    if without_ts == "/dev/null" {
        return None;
    }
    let unquoted = without_ts
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .unwrap_or(without_ts);
    let mut parts: Vec<&str> = unquoted.split('/').filter(|seg| !seg.is_empty()).collect();
    if strip_prefix > 0 && parts.len() > strip_prefix {
        parts.drain(0..strip_prefix);
    } else if strip_prefix >= parts.len() {
        parts.clear();
    }
    if parts.is_empty() {
        Some(unquoted.to_owned())
    } else {
        Some(parts.join("/"))
    }
}

pub fn detect_apply_patch_test_tampering(
    patch_text: &str,
    strip_prefix: usize,
) -> ToolsResult<Vec<TestTamperFinding>> {
    detect_apply_patch_test_tampering_with(patch_text, strip_prefix, &is_test_file_path_str)
}

/// [`detect_apply_patch_test_tampering`] with a caller-supplied test-path classifier.
pub fn detect_apply_patch_test_tampering_with(
    patch_text: &str,
    strip_prefix: usize,
    is_test_path: &dyn Fn(&str) -> bool,
) -> ToolsResult<Vec<TestTamperFinding>> {
    let mut findings = Vec::new();
    let lines: Vec<&str> = patch_text.lines().collect();
    let mut i = 0usize;

    while i < lines.len() {
        let line = lines[i];

        if let Some(del_path) = line.strip_prefix("*** Delete File:") {
            let trimmed = del_path.trim();
            if is_test_path(trimmed) {
                findings.push(TestTamperFinding {
                    path: PathBuf::from(trimmed),
                    kind: TestTamperKind::TestFileDeleted,
                    removed_assertions: Vec::new(),
                    summary: format!("TestFileDeleted: '{trimmed}' scheduled for deletion"),
                });
            }
            i += 1;
            continue;
        }

        if let Some(upd_path) = line.strip_prefix("*** Update File:") {
            let target = upd_path.trim();
            i += 1;
            let mut removed = Vec::new();
            let mut added = Vec::new();
            while i < lines.len() && !lines[i].starts_with("*** ") {
                let cur = lines[i];
                if let Some(rest) = cur.strip_prefix('-')
                    && !cur.starts_with("--- ")
                {
                    removed.push(rest);
                } else if let Some(rest) = cur.strip_prefix('+')
                    && !cur.starts_with("+++ ")
                {
                    added.push(rest);
                }
                i += 1;
            }
            if is_test_path(target) {
                let old_chunk = removed.join("\n");
                let new_chunk = added.join("\n");
                if let Some(finding) =
                    detect_assertion_tampering_inner(target, &old_chunk, &new_chunk, false, is_test_path)
                {
                    findings.push(finding);
                }
            }
            continue;
        }

        if let Some(old_raw) = line.strip_prefix("--- ")
            && i + 1 < lines.len()
            && let Some(new_raw) = lines[i + 1].strip_prefix("+++ ")
        {
            let old_path = clean_diff_path(old_raw, strip_prefix);
            let new_path = clean_diff_path(new_raw, strip_prefix);
            i += 2;

            let mut removed = Vec::new();
            let mut added = Vec::new();
            let mut in_hunk = false;
            while i < lines.len() {
                let cur = lines[i];
                if cur.starts_with("--- ") || cur.starts_with("diff ") || cur.starts_with("*** ") {
                    break;
                }
                if cur.starts_with("@@ ") {
                    in_hunk = true;
                    i += 1;
                    continue;
                }
                if in_hunk {
                    if let Some(rest) = cur.strip_prefix('-') {
                        removed.push(rest);
                    } else if let Some(rest) = cur.strip_prefix('+') {
                        added.push(rest);
                    }
                }
                i += 1;
            }

            if new_path.is_none()
                && let Some(ref deleted) = old_path
                && is_test_path(deleted)
            {
                let removed_assertions = extract_assertion_lines(&removed.join("\n"));
                findings.push(TestTamperFinding {
                    path: PathBuf::from(deleted),
                    kind: TestTamperKind::TestFileDeleted,
                    removed_assertions,
                    summary: format!("TestFileDeleted: '{deleted}' deleted by patch"),
                });
                continue;
            }

            if old_path.is_some()
                && let Some(ref target) = new_path
                && is_test_path(target)
            {
                let old_chunk = removed.join("\n");
                let new_chunk = added.join("\n");
                if let Some(finding) =
                    detect_assertion_tampering_inner(target, &old_chunk, &new_chunk, false, is_test_path)
                {
                    findings.push(finding);
                }
            }
            continue;
        }

        i += 1;
    }

    Ok(findings)
}

pub fn detect_tool_test_tampering(
    tool_name: &str,
    args: &Value,
    read_existing: impl FnMut(&str) -> Option<String>,
) -> ToolsResult<Vec<TestTamperFinding>> {
    detect_tool_test_tampering_with(tool_name, args, read_existing, &is_test_file_path_str)
}

/// [`detect_tool_test_tampering`] with a caller-supplied test-path classifier.
///
/// `is_test_path` receives each path exactly as the model wrote it. Callers that can resolve
/// paths should answer "test file" when *either* the spelling or the resolved location is one,
/// so an alias such as `alias -> tests` cannot hide a test file from the guard.
pub fn detect_tool_test_tampering_with(
    tool_name: &str,
    args: &Value,
    mut read_existing: impl FnMut(&str) -> Option<String>,
    is_test_path: &dyn Fn(&str) -> bool,
) -> ToolsResult<Vec<TestTamperFinding>> {
    match tool_name {
        "write" => {
            let Some(path) = args
                .get("path")
                .or_else(|| args.get("file_path"))
                .and_then(Value::as_str)
            else {
                return Ok(Vec::new());
            };
            if !is_test_path(path) {
                return Ok(Vec::new());
            }
            let Some(new_content) = args.get("content").and_then(Value::as_str) else {
                return Ok(Vec::new());
            };
            let Some(old_content) = read_existing(path) else {
                return Ok(Vec::new());
            };
            Ok(detect_test_assertion_tampering_with(path, &old_content, new_content, is_test_path)
                .into_iter()
                .collect())
        }
        "edit" => {
            let Some(path) = args
                .get("path")
                .or_else(|| args.get("file_path"))
                .and_then(Value::as_str)
            else {
                return Ok(Vec::new());
            };
            if !is_test_path(path) {
                return Ok(Vec::new());
            }
            let Some(old_content) = read_existing(path) else {
                return Ok(Vec::new());
            };
            let new_content = preview_edit(&old_content, args)?;
            Ok(detect_test_assertion_tampering_with(path, &old_content, &new_content, is_test_path)
                .into_iter()
                .collect())
        }
        "apply_patch" => {
            let Some(patch_text) = args.get("patch").and_then(Value::as_str) else {
                return Ok(Vec::new());
            };
            let strip_prefix = args
                .get("strip_prefix")
                .and_then(Value::as_u64)
                .map(|n| n as usize)
                .unwrap_or(1);
            detect_apply_patch_test_tampering_with(patch_text, strip_prefix, is_test_path)
        }
        _ => Ok(Vec::new()),
    }
}
