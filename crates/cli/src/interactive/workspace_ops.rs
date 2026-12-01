//! Workspace scaffolding (`/init` -> `AGENTS.md`) and Markdown transcript
//! export (`/export [path]`).

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use anyhow::{Result, bail};

use crate::interactive::history::{TranscriptEntry, TranscriptKind};

/// Result of `/init [--force]` scaffolding `AGENTS.md`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InitAgentsResult {
    pub path: PathBuf,
    pub detected_stacks: Vec<String>,
    pub overwritten: bool,
}

/// Inspects `workdir` manifests & top-level layout and writes a tailored `AGENTS.md`.
pub fn scaffold_agents_md(workdir: &Path, force: bool) -> Result<InitAgentsResult> {
    let dest = workdir.join("AGENTS.md");
    let existed = dest.exists();
    if existed && !force {
        bail!(
            "AGENTS.md already exists at '{}' (re-run `/init --force` to overwrite)",
            dest.display()
        );
    }

    let project_name = workdir
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("workspace");

    let mut stacks: Vec<String> = Vec::new();
    let mut commands: Vec<String> = Vec::new();

    if workdir.join("Cargo.toml").is_file() {
        stacks.push("Rust (Cargo)".to_owned());
        commands.push("cargo check --workspace --all-targets".to_owned());
        commands.push("cargo clippy --workspace --all-targets -- -D warnings".to_owned());
        commands.push("cargo test --workspace".to_owned());
    }
    if workdir.join("package.json").is_file() {
        let pm = if workdir.join("pnpm-lock.yaml").is_file() {
            "pnpm"
        } else if workdir.join("bun.lockb").is_file() || workdir.join("bun.lock").is_file() {
            "bun"
        } else if workdir.join("yarn.lock").is_file() {
            "yarn"
        } else {
            "npm"
        };
        stacks.push(format!("Node.js / TypeScript ({pm})"));
        commands.push(format!("{pm} test"));
        commands.push(format!("{pm} run build"));
    }
    if workdir.join("pyproject.toml").is_file() || workdir.join("requirements.txt").is_file() {
        stacks.push("Python".to_owned());
        commands.push("pytest".to_owned());
    }
    if workdir.join("go.mod").is_file() {
        stacks.push("Go".to_owned());
        commands.push("go test ./...".to_owned());
    }
    if workdir.join("Makefile").is_file() {
        stacks.push("Make".to_owned());
        commands.push("make test".to_owned());
    }
    if stacks.is_empty() {
        stacks.push("General Workspace".to_owned());
    }

    let skip = [
        ".git",
        ".qioqio",
        ".qioqio-worktrees",
        "target",
        "node_modules",
        "dist",
        "build",
        "__pycache__",
        ".venv",
    ];
    let mut top_dirs: Vec<String> = Vec::new();
    if let Ok(rd) = std::fs::read_dir(workdir) {
        for entry in rd.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if skip.contains(&name.as_str()) {
                continue;
            }
            if entry.path().is_dir() {
                top_dirs.push(format!("{name}/"));
            }
        }
    }
    top_dirs.sort();

    let mut md = String::new();
    let _ = writeln!(md, "# AGENTS.md — {project_name}\n");
    let _ = writeln!(md, "## Stack");
    for s in &stacks {
        let _ = writeln!(md, "- {s}");
    }
    if !top_dirs.is_empty() {
        let _ = writeln!(md, "\n## Repository Layout");
        for d in top_dirs.iter().take(20) {
            let _ = writeln!(md, "- `{d}`");
        }
    }
    if !commands.is_empty() {
        let _ = writeln!(md, "\n## Verification Commands");
        let _ = writeln!(md, "```bash");
        for c in &commands {
            let _ = writeln!(md, "{c}");
        }
        let _ = writeln!(md, "```");
    }
    let _ = writeln!(md, "\n## Working Conventions");
    let _ = writeln!(md, "- Prefer minimal, well-scoped edits with unit/integration tests.");
    let _ = writeln!(md, "- Run the verification commands above before finishing non-trivial changes.");
    let _ = writeln!(md, "- Never commit secrets, credentials, or local `.env` files.");

    std::fs::write(&dest, md)?;
    Ok(InitAgentsResult {
        path: dest,
        detected_stacks: stacks,
        overwritten: existed,
    })
}

/// Exports the active session transcript into a clean standalone Markdown file.
pub fn export_transcript_markdown(
    workdir: &Path,
    session_id: &str,
    title: Option<&str>,
    entries: &[TranscriptEntry],
    raw_target: Option<&str>,
) -> Result<PathBuf> {
    let target_path = match raw_target.map(str::trim).filter(|s| !s.is_empty()) {
        Some(custom) => {
            let p = PathBuf::from(custom);
            if p.is_absolute() { p } else { workdir.join(p) }
        }
        None => workdir.join(format!("{session_id}-transcript.md")),
    };
    if let Some(parent) = target_path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)?;
    }

    let mut md = String::new();
    let heading = title.unwrap_or(session_id);
    let _ = writeln!(md, "# Session Transcript — {heading}\n");
    let _ = writeln!(md, "- **Session ID**: `{session_id}`");
    let _ = writeln!(md, "- **Workspace**: `{}`", workdir.display());
    let _ = writeln!(md, "- **Entries**: {}\n", entries.len());
    let _ = writeln!(md, "---\n");

    if entries.is_empty() {
        let _ = writeln!(md, "*(No conversation messages recorded yet.)*");
    } else {
        for entry in entries {
            match &entry.kind {
                TranscriptKind::User => {
                    let _ = writeln!(md, "## User\n\n{}\n", entry.content.trim());
                }
                TranscriptKind::Assistant { .. } => {
                    let _ = writeln!(md, "## Assistant\n\n{}\n", entry.content.trim());
                }
                TranscriptKind::ToolCall { tool_name, .. } => {
                    let _ = writeln!(
                        md,
                        "> **Tool Call (`{tool_name}`)**: `{}`\n",
                        entry.content.lines().next().unwrap_or("")
                    );
                }
                TranscriptKind::ToolResult {
                    tool_name,
                    is_error,
                    ..
                } => {
                    let status = if *is_error { "error" } else { "ok" };
                    let preview: String = entry
                        .content
                        .lines()
                        .take(12)
                        .collect::<Vec<_>>()
                        .join("\n");
                    let _ = writeln!(
                        md,
                        "<details>\n<summary>Tool Result (`{tool_name}`, {status})</summary>\n\n```text\n{preview}\n```\n</details>\n"
                    );
                }
                TranscriptKind::Steering { source } => {
                    let _ = writeln!(md, "> **Steering ({source})**: {}\n", entry.content.trim());
                }
                _ => {
                    let _ = writeln!(md, "> {}\n", entry.content.trim());
                }
            }
        }
    }

    std::fs::write(&target_path, md)?;
    Ok(target_path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scaffold_agents_md_detects_stack_and_respects_force_guard() {
        let dir = std::env::temp_dir().join(format!("qioqio_init_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::write(dir.join("Cargo.toml"), "[package]\nname = \"demo\"\n").unwrap();

        let res = scaffold_agents_md(&dir, false).expect("first init");
        assert!(!res.overwritten);
        assert!(res.detected_stacks.iter().any(|s| s.contains("Rust")));
        let content = std::fs::read_to_string(&res.path).unwrap();
        assert!(content.contains("cargo test --workspace"));
        assert!(content.contains("`src/`"));

        // Second call without --force refuses to clobber.
        assert!(scaffold_agents_md(&dir, false).is_err());

        // With --force succeeds.
        let res2 = scaffold_agents_md(&dir, true).expect("force init");
        assert!(res2.overwritten);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn export_transcript_writes_clean_markdown_document() {
        let dir = std::env::temp_dir().join(format!("qioqio_export_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let entries = vec![
            TranscriptEntry {
                event_id: None,
                agent_id: "user".to_owned(),
                timestamp: String::new(),
                kind: TranscriptKind::User,
                content: "Explain the bug".to_owned(),
            },
            TranscriptEntry {
                event_id: None,
                agent_id: "worker".to_owned(),
                timestamp: String::new(),
                kind: TranscriptKind::Assistant {
                    model: "claude".to_owned(),
                    reasoning: None,
                },
                content: "Found an off-by-one in `parser.rs`.".to_owned(),
            },
        ];

        let out_path = export_transcript_markdown(
            &dir,
            "sess-123",
            Some("Parser Bug Hunt"),
            &entries,
            Some("exports/chat.md"),
        )
        .expect("export");
        assert!(out_path.is_file());
        let raw = std::fs::read_to_string(&out_path).unwrap();
        assert!(raw.contains("# Session Transcript — Parser Bug Hunt"));
        assert!(raw.contains("## User"));
        assert!(raw.contains("Explain the bug"));
        assert!(raw.contains("## Assistant"));
        assert!(raw.contains("off-by-one"));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
