use std::collections::BTreeSet;

use super::types::CommandKind;

pub fn detect_command_kind(command: &str) -> CommandKind {
    let trimmed = command.trim();
    if trimmed.is_empty() {
        return CommandKind::Generic;
    }

    let tokens: Vec<String> = trimmed
        .split_whitespace()
        .map(|t| {
            t.trim_matches(['"', '\'', ';'])
                .rsplit('/')
                .next()
                .unwrap_or(t)
                .to_ascii_lowercase()
        })
        .collect();

    for (idx, tok) in tokens.iter().enumerate() {
        if tok == "env" || tok.contains('=') || matches!(tok.as_str(), "&&" | "||" | "|") {
            continue;
        }
        match tok.as_str() {
            "git" => return CommandKind::Git,
            "cargo" => return CommandKind::Cargo,
            "pytest" | "py.test" | "jest" | "vitest" => return CommandKind::PytestJest,
            "npm" | "pnpm" | "yarn" | "bun" => {
                if tokens
                    .get(idx + 1)
                    .is_some_and(|n| matches!(n.as_str(), "test" | "run"))
                {
                    return CommandKind::PytestJest;
                }
            }
            "python" | "python3" => {
                if tokens
                    .iter()
                    .skip(idx + 1)
                    .any(|n| n == "pytest" || n == "unittest")
                {
                    return CommandKind::PytestJest;
                }
            }
            "forge" => return CommandKind::Forge,
            "heimdall" => return CommandKind::Heimdall,
            "ls" | "tree" | "find" | "exa" | "eza" => return CommandKind::LsTree,
            "docker" | "podman" => return CommandKind::Docker,
            _ => {}
        }
    }
    CommandKind::Generic
}

fn is_error_line(line: &str) -> bool {
    let lower = line.to_ascii_lowercase();
    lower.contains("error")
        || lower.contains("failed")
        || lower.contains("[fail")
        || lower.contains("failures:")
        || lower.contains("traces:")
        || lower.contains("panic")
        || lower.contains("revert")
        || lower.contains("traceback")
        || lower.contains("assertion")
        || lower.contains("exception")
        || lower.contains("fatal:")
        || lower.contains("rejected")
        || line.trim_start().starts_with("-->")
        || line.trim_start().starts_with('|')
        || line.trim_start().starts_with('^')
}

fn extract_failure_stack(raw: &str, exit_code: Option<i32>, prefix: &str) -> String {
    let lines: Vec<&str> = raw.lines().collect();
    let mut keep_idx = BTreeSet::new();
    for (i, line) in lines.iter().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let noisy_pass = trimmed.starts_with("Compiling ")
            || trimmed.starts_with("Checking ")
            || trimmed.starts_with("Downloading ")
            || (trimmed.starts_with("test ") && trimmed.ends_with("... ok"))
            || trimmed.starts_with("[PASS]")
            || trimmed.contains(" CACHED");
        if !noisy_pass && is_error_line(line) {
            keep_idx.insert(i);
            if i + 1 < lines.len() && !lines[i + 1].trim().is_empty() {
                keep_idx.insert(i + 1);
            }
        }
    }

    let mut kept: Vec<&str> = if keep_idx.is_empty() {
        lines.iter().copied().rev().take(20).collect::<Vec<_>>().into_iter().rev().collect()
    } else {
        keep_idx.into_iter().take(40).map(|i| lines[i]).collect()
    };

    if kept.is_empty() {
        kept.push("(no error lines captured)");
    }

    let exit_tag = exit_code.map_or_else(String::new, |c| format!(" [exit_code: {c}]"));
    format!(
        "[{prefix} failed{exit_tag} — {} -> {} lines]\n{}",
        lines.len(),
        kept.len(),
        kept.join("\n")
    )
}

fn dehydrate_cargo(raw: &str, ok: bool, exit_code: Option<i32>) -> String {
    if !ok {
        return extract_failure_stack(raw, exit_code, "cargo");
    }
    let mut passed_total = 0usize;
    let mut ignored_total = 0usize;
    let mut saw_test_result = false;
    for line in raw.lines() {
        let t = line.trim();
        if let Some(rest) = t.strip_prefix("test result: ok.") {
            saw_test_result = true;
            for part in rest.split(';') {
                let p = part.trim();
                if let Some(num) = p.strip_suffix(" passed")
                    && let Ok(n) = num.trim().parse::<usize>()
                {
                    passed_total = passed_total.saturating_add(n);
                } else if let Some(num) = p.strip_suffix(" ignored")
                    && let Ok(n) = num.trim().parse::<usize>()
                {
                    ignored_total = ignored_total.saturating_add(n);
                }
            }
        }
    }
    if saw_test_result {
        format!("cargo test: ok ({passed_total} passed, 0 failed, {ignored_total} ignored) [exit 0]")
    } else {
        let total_lines = raw.lines().count();
        let finished = raw
            .lines()
            .rev()
            .find(|l| l.trim_start().starts_with("Finished "))
            .map(str::trim)
            .unwrap_or("ok");
        format!("cargo: {finished} ({total_lines} lines collapsed) [exit 0]")
    }
}

fn dehydrate_pytest_jest(raw: &str, ok: bool, exit_code: Option<i32>) -> String {
    if !ok {
        return extract_failure_stack(raw, exit_code, "tests");
    }
    let summary = raw
        .lines()
        .rev()
        .find(|l| {
            let low = l.to_ascii_lowercase();
            low.contains("passed") || low.starts_with("tests:") || low.starts_with("ok")
        })
        .map(|s| s.trim().trim_matches('=').trim())
        .unwrap_or("all tests passed");
    let total_lines = raw.lines().count();
    format!("tests: {summary} ({total_lines} lines collapsed) [exit 0]")
}

fn dehydrate_forge(raw: &str, ok: bool, exit_code: Option<i32>) -> String {
    if !ok {
        return extract_failure_stack(raw, exit_code, "forge");
    }
    let pass_count = raw
        .lines()
        .filter(|l| l.trim_start().starts_with("[PASS]"))
        .count();
    let total_lines = raw.lines().count();
    if pass_count > 0 {
        format!("forge test: ok ({pass_count} passed, 0 failed; {total_lines} lines collapsed) [exit 0]")
    } else {
        format!("forge: ok ({total_lines} lines collapsed) [exit 0]")
    }
}

fn dehydrate_git(raw: &str, ok: bool, exit_code: Option<i32>) -> String {
    if !ok {
        return extract_failure_stack(raw, exit_code, "git");
    }
    let lines: Vec<&str> = raw.lines().filter(|l| !l.trim().is_empty()).collect();
    if lines.len() <= 12 {
        return raw.trim().to_owned();
    }
    let diff_files: Vec<&str> = lines
        .iter()
        .copied()
        .filter(|l| l.starts_with("diff --git ") || l.starts_with("+++ ") || l.starts_with("--- "))
        .take(20)
        .collect();
    if !diff_files.is_empty() {
        return format!(
            "git diff: {} total lines; {} file header(s) shown:\n{}",
            lines.len(),
            diff_files.len(),
            diff_files.join("\n")
        );
    }
    let head = lines.iter().take(10).copied().collect::<Vec<_>>().join("\n");
    format!(
        "git: {} lines collapsed (showing first 10):\n{head}",
        lines.len()
    )
}

fn dehydrate_heimdall(raw: &str, ok: bool, exit_code: Option<i32>) -> String {
    if !ok {
        return extract_failure_stack(raw, exit_code, "heimdall");
    }
    let lines: Vec<&str> = raw.lines().collect();
    let key_lines: Vec<&str> = lines
        .iter()
        .copied()
        .filter(|l| {
            let t = l.trim();
            t.starts_with("function ")
                || t.starts_with("event ")
                || t.starts_with("error ")
                || t.starts_with("contract ")
                || t.starts_with("storage ")
                || t.contains("0x")
                || t.contains("slot")
        })
        .take(25)
        .collect();
    if !key_lines.is_empty() && key_lines.len() * 2 < lines.len() {
        format!(
            "heimdall: {} lines -> {} signature/storage lines:\n{}",
            lines.len(),
            key_lines.len(),
            key_lines.join("\n")
        )
    } else {
        dehydrate_generic(raw, true, exit_code)
    }
}

fn dehydrate_ls_tree(raw: &str, ok: bool, exit_code: Option<i32>) -> String {
    if !ok {
        return extract_failure_stack(raw, exit_code, "ls/tree");
    }
    let lines: Vec<&str> = raw.lines().filter(|l| !l.trim().is_empty()).collect();
    if lines.len() <= 15 {
        return raw.trim().to_owned();
    }
    let head = lines.iter().take(8).copied().collect::<Vec<_>>().join("\n");
    let tail = lines
        .iter()
        .rev()
        .take(4)
        .copied()
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect::<Vec<_>>()
        .join("\n");
    format!(
        "listing: {} entries (showing 8 head + 4 tail):\n{head}\n... ({} omitted) ...\n{tail}",
        lines.len(),
        lines.len().saturating_sub(12)
    )
}

fn dehydrate_docker(raw: &str, ok: bool, exit_code: Option<i32>) -> String {
    if !ok {
        return extract_failure_stack(raw, exit_code, "docker");
    }
    let lines: Vec<&str> = raw.lines().collect();
    let useful: Vec<&str> = lines
        .iter()
        .copied()
        .filter(|l| {
            let t = l.trim();
            !t.is_empty() && !t.contains(" CACHED") && !t.contains("sha256:")
        })
        .take(15)
        .collect();
    format!(
        "docker: ok ({} lines -> {} key lines) [exit 0]\n{}",
        lines.len(),
        useful.len(),
        useful.join("\n")
    )
}

fn dehydrate_generic(raw: &str, ok: bool, exit_code: Option<i32>) -> String {
    if !ok {
        return extract_failure_stack(raw, exit_code, "command");
    }
    let lines: Vec<&str> = raw.lines().collect();
    if lines.len() <= 20 {
        return raw.trim().to_owned();
    }
    let head = lines.iter().take(6).copied().collect::<Vec<_>>().join("\n");
    let tail = lines
        .iter()
        .rev()
        .take(4)
        .copied()
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect::<Vec<_>>()
        .join("\n");
    format!(
        "command: ok ({} lines collapsed) [exit 0]\n{head}\n... ({} omitted) ...\n{tail}",
        lines.len(),
        lines.len().saturating_sub(10)
    )
}

pub fn dehydrate_command_output(
    kind: CommandKind,
    _command: &str,
    raw_output: &str,
    exit_code: Option<i32>,
    is_error: bool,
) -> String {
    let ok = !is_error && exit_code.unwrap_or(0) == 0;
    match kind {
        CommandKind::Cargo => dehydrate_cargo(raw_output, ok, exit_code),
        CommandKind::PytestJest => dehydrate_pytest_jest(raw_output, ok, exit_code),
        CommandKind::Forge => dehydrate_forge(raw_output, ok, exit_code),
        CommandKind::Git => dehydrate_git(raw_output, ok, exit_code),
        CommandKind::Heimdall => dehydrate_heimdall(raw_output, ok, exit_code),
        CommandKind::LsTree => dehydrate_ls_tree(raw_output, ok, exit_code),
        CommandKind::Docker => dehydrate_docker(raw_output, ok, exit_code),
        CommandKind::Generic => dehydrate_generic(raw_output, ok, exit_code),
    }
}
