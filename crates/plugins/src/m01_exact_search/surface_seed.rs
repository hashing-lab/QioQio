//! Deterministic white-box / code-audit attack-surface seeder for `M01` -> `M04::FrontierMatrix`.
//!
//! Scans source files without relying on an LLM to remember the denominator of public entry
//! points or web routes, batch-registering each discovered surface as initial `Uncovered`
//! cells in `FrontierMatrix`.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use async_trait::async_trait;
use qioqio_core::{
    AgentId, BlackboardStore, CoreResult, Tool, ToolContext, ToolOutput, ToolSpec,
};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::m14_frontier_ledger::sink::M14FrontierSinkHandle;
use crate::state_bridge::{BridgeSinkRecord, FrontierSinkHandle};

pub const DEFAULT_SEED_MAX_FILES: usize = 256;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CodeSurfaceCandidate {
    pub surface_key: String,
    pub file_path: String,
    pub line: usize,
    pub dimensions: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SeedCodeSurfacesReport {
    pub scanned_files: usize,
    pub surfaces_discovered: usize,
    pub cells_created: usize,
    pub cells_existing: usize,
    pub sample_surfaces: Vec<String>,
}

fn re_solidity_fn() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"\bfunction\s+([A-Za-z_][A-Za-z0-9_]*)\s*\([^)]*\)[^{;]*\b(external|public)\b")
            .expect("sol fn re")
    })
}

fn re_rust_route_attr() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r#"#\[\s*(get|post|put|delete|patch)\s*\(\s*"([^"]+)"\s*\)"#)
            .expect("rust route attr re")
    })
}

fn re_rust_axum_route() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r#"\.route\s*\(\s*"(/[^"]*)"\s*,"#).expect("axum route re"))
}

fn re_rust_pub_fn() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"^\s*pub\s+(?:async\s+)?fn\s+([A-Za-z_][A-Za-z0-9_]*)\s*[<(]")
            .expect("rust pub fn re")
    })
}

fn re_py_route() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r#"@\w+\.(route|get|post|put|delete|patch)\s*\(\s*["']([^"']+)["']"#)
            .expect("py route re")
    })
}

fn re_js_route() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r#"\b(?:app|router|server)\.(get|post|put|delete|patch)\s*\(\s*["']([^"']+)["']"#)
            .expect("js route re")
    })
}

fn re_go_route() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r#"(?:HandleFunc|\.(GET|POST|PUT|DELETE|PATCH))\s*\(\s*"([^"]+)""#)
            .expect("go route re")
    })
}

fn collect_source_files(root: &Path, max_files: usize, out: &mut Vec<PathBuf>) {
    if out.len() >= max_files {
        return;
    }
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };
    let mut paths: Vec<PathBuf> = entries.filter_map(Result::ok).map(|e| e.path()).collect();
    paths.sort();
    for path in paths {
        if out.len() >= max_files {
            break;
        }
        if path.is_dir() {
            let skip = path
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| {
                    matches!(
                        n,
                        ".git" | "target" | "node_modules" | ".qioqio" | "dist" | "build" | ".venv"
                    )
                });
            if !skip {
                collect_source_files(&path, max_files, out);
            }
        } else if let Some(ext) = path.extension().and_then(|e| e.to_str())
            && matches!(ext, "sol" | "rs" | "py" | "js" | "ts" | "tsx" | "go")
        {
            out.push(path);
        }
    }
}

/// Deterministically scans `root` for public contract/code entrypoints and HTTP routes.
pub fn scan_code_surfaces(root: &Path, max_files: usize) -> (usize, Vec<CodeSurfaceCandidate>) {
    let mut files = Vec::new();
    collect_source_files(root, max_files.max(1), &mut files);
    let scanned_files = files.len();

    let mut seen = BTreeSet::new();
    let mut out = Vec::new();

    for file in files {
        let Ok(content) = std::fs::read_to_string(&file) else {
            continue;
        };
        let rel = file
            .strip_prefix(root)
            .unwrap_or(&file)
            .to_string_lossy()
            .replace('\\', "/");
        let ext = file.extension().and_then(|e| e.to_str()).unwrap_or("");

        for (idx, line) in content.lines().enumerate() {
            let line_no = idx + 1;
            match ext {
                "sol" => {
                    if let Some(cap) = re_solidity_fn().captures(line)
                        && let Some(name) = cap.get(1)
                    {
                        let key = format!("{rel}::{}", name.as_str());
                        if seen.insert(key.clone()) {
                            out.push(CodeSurfaceCandidate {
                                surface_key: key,
                                file_path: rel.clone(),
                                line: line_no,
                                dimensions: vec![
                                    "access_control".to_owned(),
                                    "reentrancy".to_owned(),
                                    "accounting".to_owned(),
                                ],
                            });
                        }
                    }
                }
                "rs" => {
                    if let Some(cap) = re_rust_route_attr().captures(line)
                        && let (Some(m), Some(p)) = (cap.get(1), cap.get(2))
                    {
                        let key = format!("{} {}", m.as_str().to_ascii_uppercase(), p.as_str());
                        if seen.insert(key.clone()) {
                            out.push(CodeSurfaceCandidate {
                                surface_key: key,
                                file_path: rel.clone(),
                                line: line_no,
                                dimensions: vec![
                                    "auth:unauth".to_owned(),
                                    "auth:role_a".to_owned(),
                                    "injection".to_owned(),
                                ],
                            });
                        }
                    } else if let Some(cap) = re_rust_axum_route().captures(line)
                        && let Some(p) = cap.get(1)
                    {
                        let key = format!("ROUTE {}", p.as_str());
                        if seen.insert(key.clone()) {
                            out.push(CodeSurfaceCandidate {
                                surface_key: key,
                                file_path: rel.clone(),
                                line: line_no,
                                dimensions: vec![
                                    "auth:unauth".to_owned(),
                                    "auth:role_a".to_owned(),
                                    "injection".to_owned(),
                                ],
                            });
                        }
                    } else if let Some(cap) = re_rust_pub_fn().captures(line)
                        && let Some(name) = cap.get(1)
                    {
                        let key = format!("{rel}::{}", name.as_str());
                        if seen.insert(key.clone()) {
                            out.push(CodeSurfaceCandidate {
                                surface_key: key,
                                file_path: rel.clone(),
                                line: line_no,
                                dimensions: vec![
                                    "access_control".to_owned(),
                                    "input_validation".to_owned(),
                                ],
                            });
                        }
                    }
                }
                "py" => {
                    if let Some(cap) = re_py_route().captures(line)
                        && let (Some(m), Some(p)) = (cap.get(1), cap.get(2))
                    {
                        let method = if m.as_str().eq_ignore_ascii_case("route") {
                            "ROUTE".to_owned()
                        } else {
                            m.as_str().to_ascii_uppercase()
                        };
                        let key = format!("{method} {}", p.as_str());
                        if seen.insert(key.clone()) {
                            out.push(CodeSurfaceCandidate {
                                surface_key: key,
                                file_path: rel.clone(),
                                line: line_no,
                                dimensions: vec![
                                    "auth:unauth".to_owned(),
                                    "auth:role_a".to_owned(),
                                    "injection".to_owned(),
                                ],
                            });
                        }
                    }
                }
                "js" | "ts" | "tsx" => {
                    if let Some(cap) = re_js_route().captures(line)
                        && let (Some(m), Some(p)) = (cap.get(1), cap.get(2))
                    {
                        let key = format!("{} {}", m.as_str().to_ascii_uppercase(), p.as_str());
                        if seen.insert(key.clone()) {
                            out.push(CodeSurfaceCandidate {
                                surface_key: key,
                                file_path: rel.clone(),
                                line: line_no,
                                dimensions: vec![
                                    "auth:unauth".to_owned(),
                                    "auth:role_a".to_owned(),
                                    "injection".to_owned(),
                                ],
                            });
                        }
                    }
                }
                "go" => {
                    if let Some(cap) = re_go_route().captures(line)
                        && let Some(p) = cap.get(2)
                    {
                        let method = cap
                            .get(1)
                            .map(|m| m.as_str().to_ascii_uppercase())
                            .unwrap_or_else(|| "ROUTE".to_owned());
                        let key = format!("{method} {}", p.as_str());
                        if seen.insert(key.clone()) {
                            out.push(CodeSurfaceCandidate {
                                surface_key: key,
                                file_path: rel.clone(),
                                line: line_no,
                                dimensions: vec![
                                    "auth:unauth".to_owned(),
                                    "auth:role_a".to_owned(),
                                    "injection".to_owned(),
                                ],
                            });
                        }
                    }
                }
                _ => {}
            }
        }
    }

    (scanned_files, out)
}

/// Scans `root` and batch-registers discovered code/route entry points via [`FrontierSinkHandle`].
pub async fn seed_code_surfaces_via_sink(
    store: &dyn BlackboardStore,
    sink: &dyn FrontierSinkHandle,
    root: &Path,
    max_files: usize,
    evidence_event_id: Option<&str>,
    author: &AgentId,
) -> CoreResult<SeedCodeSurfacesReport> {
    let (scanned_files, candidates) = scan_code_surfaces(root, max_files);
    let records: Vec<BridgeSinkRecord> = candidates
        .iter()
        .map(|cand| BridgeSinkRecord {
            uri: cand.surface_key.clone(),
            dims: cand.dimensions.clone(),
            trust: "confirmed".to_owned(),
            meta: Some(json!({
                "file": cand.file_path,
                "line": cand.line,
            })),
        })
        .collect();
    let report = sink
        .ingest_records(store, &records, &[], evidence_event_id, author)
        .await?;
    let cells_created = report.cells_created;
    let cells_existing = report.cells_updated;

    let sample_surfaces = candidates
        .iter()
        .take(12)
        .map(|c| format!("{} ({}:{})", c.surface_key, c.file_path, c.line))
        .collect();

    Ok(SeedCodeSurfacesReport {
        scanned_files,
        surfaces_discovered: candidates.len(),
        cells_created,
        cells_existing,
        sample_surfaces,
    })
}

/// Convenience helper delegating directly to `M14FrontierSinkHandle`.
pub async fn seed_code_surfaces(
    store: &dyn BlackboardStore,
    root: &Path,
    max_files: usize,
    author: &AgentId,
) -> CoreResult<SeedCodeSurfacesReport> {
    seed_code_surfaces_via_sink(store, &M14FrontierSinkHandle, root, max_files, None, author).await
}

/// Lightweight read-oriented tool exposed by `M01` to deterministically populate
/// `M04::FrontierMatrix` from white-box source trees.
pub struct SeedCodeSurfacesTool;

#[async_trait]
impl Tool for SeedCodeSurfacesTool {
    fn spec(&self) -> ToolSpec {
        let mut schema = BTreeMap::new();
        schema.insert("type".to_owned(), json!("object"));
        schema.insert(
            "properties".to_owned(),
            json!({
                "path": {
                    "type": "string",
                    "description": "Optional relative directory inside work_dir to scan (defaults to work_dir)."
                },
                "max_files": {
                    "type": "integer",
                    "minimum": 1,
                    "maximum": 2000,
                    "description": "Maximum source files to scan (default 256)."
                }
            }),
        );
        ToolSpec::new(
            "seed_code_surfaces",
            "Deterministically scans source files for public entry points and HTTP routes, registering them as initial Uncovered cells in M14 FrontierMatrix via FrontierSinkHandle.",
            schema,
        )
        .with_read_only(true)
        .with_tags(vec!["search".to_owned(), "frontier".to_owned(), "cyber".to_owned()])
    }

    fn is_concurrency_safe(&self) -> bool {
        true
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> CoreResult<ToolOutput> {
        let sub = args
            .get("path")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let root = match sub {
            Some(rel) => ctx.work_dir.join(rel),
            None => ctx.work_dir.clone(),
        };
        let max_files = args
            .get("max_files")
            .and_then(Value::as_u64)
            .map(|n| usize::try_from(n).unwrap_or(DEFAULT_SEED_MAX_FILES))
            .unwrap_or(DEFAULT_SEED_MAX_FILES);
        let (scanned_files, candidates) = scan_code_surfaces(&root, max_files);
        let payload = json!({
            "scanned_files": scanned_files,
            "surfaces_discovered": candidates.len(),
            "surfaces": candidates,
        });
        Ok(ToolOutput::ok(serde_json::to_string_pretty(&payload)?))
    }
}
