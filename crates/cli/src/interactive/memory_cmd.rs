//! Claude Code-style `/memory` project & global instruction/memory manager.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use anyhow::{Result, bail};

use crate::interactive::memory_history::append_project_memory;

struct MemoryFileSpec {
    label: &'static str,
    scope: &'static str,
    path: PathBuf,
}

fn discover_memory_files(workdir: &Path, qioqio_home: &Path) -> Vec<MemoryFileSpec> {
    vec![
        MemoryFileSpec {
            label: "project-memory",
            scope: "project",
            path: workdir.join(".qioqio").join("MEMORY.md"),
        },
        MemoryFileSpec {
            label: "AGENTS.md",
            scope: "project",
            path: workdir.join("AGENTS.md"),
        },
        MemoryFileSpec {
            label: "CLAUDE.md",
            scope: "project",
            path: workdir.join("CLAUDE.md"),
        },
        MemoryFileSpec {
            label: "project-rules",
            scope: "project",
            path: workdir.join(".qioqio").join("rules.md"),
        },
        MemoryFileSpec {
            label: "global-memory",
            scope: "global",
            path: qioqio_home.join("MEMORY.md"),
        },
    ]
}

fn format_overview(workdir: &Path, qioqio_home: &Path, untrusted_repo: bool) -> String {
    let files = discover_memory_files(workdir, qioqio_home);
    let mut out = String::from("Memory & Instruction Files:\n");
    if untrusted_repo {
        let _ = writeln!(
            out,
            "  [untrusted-repo active: project instruction files are isolated from prompt injection]"
        );
    }
    for spec in &files {
        if let Ok(content) = std::fs::read_to_string(&spec.path) {
            let lines = content.lines().count();
            let bytes = content.len();
            let _ = writeln!(
                out,
                "  ✓ {:<15} ({:<7}) {} — {} lines, {} B",
                spec.label,
                spec.scope,
                spec.path.display(),
                lines,
                bytes
            );
        } else {
            let _ = writeln!(
                out,
                "  · {:<15} ({:<7}) {} — (not present)",
                spec.label,
                spec.scope,
                spec.path.display()
            );
        }
    }
    let _ = writeln!(
        out,
        "\nUsage:\n  /memory show [project|global|agents|claude]\n  /memory add <note>\n  /memory clear"
    );
    out.trim_end().to_owned()
}

fn show_memory_file(workdir: &Path, qioqio_home: &Path, selector: Option<&str>) -> Result<String> {
    let target = match selector.map(str::trim).unwrap_or("project").to_ascii_lowercase().as_str() {
        "" | "project" | "memory" => workdir.join(".qioqio").join("MEMORY.md"),
        "global" | "user" => qioqio_home.join("MEMORY.md"),
        "agents" | "agents.md" => workdir.join("AGENTS.md"),
        "claude" | "claude.md" => workdir.join("CLAUDE.md"),
        "rules" | "rules.md" => workdir.join(".qioqio").join("rules.md"),
        other => bail!("unknown memory target '{other}'; expected project | global | agents | claude | rules"),
    };
    if !target.is_file() {
        return Ok(format!("No memory file at '{}'.", target.display()));
    }
    let raw = std::fs::read_to_string(&target)?;
    let lines: Vec<&str> = raw.lines().collect();
    let cap = 120usize;
    let body = lines.iter().take(cap).copied().collect::<Vec<_>>().join("\n");
    let mut out = format!("{} ({} lines):\n{}", target.display(), lines.len(), body);
    if lines.len() > cap {
        let _ = write!(out, "\n… +{} more lines", lines.len() - cap);
    }
    Ok(out)
}

/// Executes `/memory [show [target] | add <note> | clear]`.
pub fn execute_memory_slash(
    workdir: &Path,
    qioqio_home: &Path,
    untrusted_repo: bool,
    raw_args: Option<&str>,
) -> Result<String> {
    let Some(trimmed) = raw_args.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(format_overview(workdir, qioqio_home, untrusted_repo));
    };
    let (sub, rest) = trimmed
        .split_once(char::is_whitespace)
        .map(|(a, b)| (a.to_ascii_lowercase(), b.trim()))
        .unwrap_or_else(|| (trimmed.to_ascii_lowercase(), ""));
    match sub.as_str() {
        "list" | "status" => Ok(format_overview(workdir, qioqio_home, untrusted_repo)),
        "show" | "view" | "cat" => show_memory_file(
            workdir,
            qioqio_home,
            (!rest.is_empty()).then_some(rest),
        ),
        "add" | "append" => {
            if rest.is_empty() {
                bail!("usage: /memory add <note>");
            }
            let res = append_project_memory(
                workdir,
                rest,
                crate::i18n::Locale::EnUs,
                untrusted_repo,
            )
            .map_err(anyhow::Error::msg)?;
            let msg = match res {
                crate::interactive::memory_history::MemoryAppendResult::Appended {
                    message, ..
                }
                | crate::interactive::memory_history::MemoryAppendResult::Empty { message } => {
                    message
                }
                crate::interactive::memory_history::MemoryAppendResult::RejectedOverflow {
                    message,
                    ..
                } => bail!("{message}"),
            };
            Ok(msg)
        }
        "clear" => {
            let path = workdir.join(".qioqio").join("MEMORY.md");
            if path.is_file() {
                std::fs::write(&path, "")?;
                Ok(format!("Cleared {}.", path.display()))
            } else {
                Ok("Project MEMORY.md is already empty.".to_owned())
            }
        }
        _ => bail!("unknown /memory subcommand '{sub}'; expected show | add <note> | clear"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_overview_add_show_and_clear_roundtrip() {
        let ws = std::env::temp_dir().join(format!("qioqio_mem_cmd_{}", std::process::id()));
        let home = ws.join("home");
        let _ = std::fs::remove_dir_all(&ws);
        std::fs::create_dir_all(&home).unwrap();
        std::fs::write(ws.join("AGENTS.md"), "# Demo\n").unwrap();

        let overview = execute_memory_slash(&ws, &home, false, None).unwrap();
        assert!(overview.contains("AGENTS.md"));
        assert!(overview.contains("✓"));

        let added = execute_memory_slash(&ws, &home, false, Some("add Always run cargo test")).unwrap();
        assert!(added.contains("MEMORY.md"));

        let shown = execute_memory_slash(&ws, &home, false, Some("show project")).unwrap();
        assert!(shown.contains("Always run cargo test"));

        let cleared = execute_memory_slash(&ws, &home, false, Some("clear")).unwrap();
        assert!(cleared.contains("Cleared"));
        assert_eq!(std::fs::read_to_string(ws.join(".qioqio/MEMORY.md")).unwrap(), "");

        let _ = std::fs::remove_dir_all(&ws);
    }
}
