//! Deterministic white-box / code-audit attack-surface seeder for `M01` -> `M14`/`M17`.
//!
//! Scans source trees and unified git diffs across 12 language families without relying on an
//! LLM to remember the denominator of public entry points, RPCs, or modified hunks.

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
pub const DIFF_HUNK_PRIORITY: u8 = 95;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CodeLanguage {
    Solidity,
    Rust,
    Python,
    JavaScriptTypeScript,
    Go,
    C,
    Cpp,
    Header,
    CSharp,
    Java,
    Protobuf,
    Idl,
}

impl CodeLanguage {
    pub fn from_extension(ext: &str) -> Option<Self> {
        match ext.trim().to_ascii_lowercase().as_str() {
            "sol" => Some(Self::Solidity),
            "rs" => Some(Self::Rust),
            "py" => Some(Self::Python),
            "js" | "ts" | "tsx" => Some(Self::JavaScriptTypeScript),
            "go" => Some(Self::Go),
            "c" => Some(Self::C),
            "cpp" | "cc" | "cxx" => Some(Self::Cpp),
            "h" | "hpp" | "hh" => Some(Self::Header),
            "cs" => Some(Self::CSharp),
            "java" => Some(Self::Java),
            "proto" => Some(Self::Protobuf),
            "idl" => Some(Self::Idl),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Solidity => "solidity",
            Self::Rust => "rust",
            Self::Python => "python",
            Self::JavaScriptTypeScript => "js_ts",
            Self::Go => "go",
            Self::C => "c",
            Self::Cpp => "cpp",
            Self::Header => "header",
            Self::CSharp => "csharp",
            Self::Java => "java",
            Self::Protobuf => "protobuf",
            Self::Idl => "idl",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CodeSurfaceCandidate {
    pub surface_key: String,
    pub file_path: String,
    pub line: usize,
    pub dimensions: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub language: Option<CodeLanguage>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SeedCodeSurfacesReport {
    pub scanned_files: usize,
    pub surfaces_discovered: usize,
    pub cells_created: usize,
    pub cells_existing: usize,
    pub sample_surfaces: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiffSeedReport {
    pub files_in_diff: usize,
    pub hunks_parsed: usize,
    pub surfaces_discovered: usize,
    pub cells_created: usize,
    pub cells_updated: usize,
    pub sample_surfaces: Vec<String>,
}

fn re_solidity_fn() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"\bfunction\s+([A-Za-z_][A-Za-z0-9_]*)\s*\([^)]*\)[^{;]*\b(external|public)\b")
            .expect("sol fn re")
    })
}

fn re_solidity_interface_decl() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"\binterface\s+[A-Za-z_][A-Za-z0-9_]*\b").expect("sol iface decl re")
    })
}

fn re_solidity_fn_start() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"\b(?:function\s+([A-Za-z_][A-Za-z0-9_]*)|(receive|fallback))\s*\(")
            .expect("sol fn start re")
    })
}

fn re_solidity_vis() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\b(?:external|public)\b").expect("sol vis re"))
}

/// Replaces Solidity comments (`//...`, `/*...*/`) and quoted string contents with ASCII spaces
/// while preserving `\n` and exact byte offsets so multi-line scanning maps 1:1 to line numbers.
fn mask_solidity_comments_and_strings(src: &str) -> String {
    let bytes = src.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
            while i < bytes.len() && bytes[i] != b'\n' {
                out.push(b' ');
                i += 1;
            }
            continue;
        }
        if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
            out.push(b' ');
            out.push(b' ');
            i += 2;
            while i < bytes.len() {
                if bytes[i] == b'*' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
                    out.push(b' ');
                    out.push(b' ');
                    i += 2;
                    break;
                }
                out.push(if bytes[i] == b'\n' { b'\n' } else { b' ' });
                i += 1;
            }
            continue;
        }
        if b == b'"' || b == b'\'' {
            let quote = b;
            out.push(b' ');
            i += 1;
            while i < bytes.len() {
                let c = bytes[i];
                if c == b'\\' && i + 1 < bytes.len() {
                    out.push(b' ');
                    out.push(if bytes[i + 1] == b'\n' { b'\n' } else { b' ' });
                    i += 2;
                    continue;
                }
                out.push(if c == b'\n' { b'\n' } else { b' ' });
                i += 1;
                if c == quote {
                    break;
                }
            }
            continue;
        }
        out.push(b);
        i += 1;
    }
    String::from_utf8(out).unwrap_or_else(|_| src.to_owned())
}

/// Multi-line Solidity extractor: detects formatted `function ...(\n...\n) external/public ... {`,
/// `receive() external ... {`, and `fallback(...) external ... {` implementations while skipping
/// bodyless declarations (`;`) and pure `interface { ... }` blocks.
fn extract_solidity_file_candidates(rel: &str, content: &str) -> Vec<CodeSurfaceCandidate> {
    let masked = mask_solidity_comments_and_strings(content);
    let bytes = masked.as_bytes();

    // Collect byte spans of `interface Name { ... }` blocks so bodyless interface declarations are skipped.
    let mut interface_spans = Vec::new();
    for m in re_solidity_interface_decl().find_iter(&masked) {
        let mut i = m.end();
        while i < bytes.len() && bytes[i] != b'{' && bytes[i] != b';' {
            i += 1;
        }
        if i < bytes.len() && bytes[i] == b'{' {
            let open = i;
            let mut depth = 0usize;
            while i < bytes.len() {
                match bytes[i] {
                    b'{' => depth += 1,
                    b'}' => {
                        depth = depth.saturating_sub(1);
                        if depth == 0 {
                            interface_spans.push((open, i));
                            break;
                        }
                    }
                    _ => {}
                }
                i += 1;
            }
        }
    }

    let mut out = Vec::new();
    for cap in re_solidity_fn_start().captures_iter(&masked) {
        let Some(whole) = cap.get(0) else {
            continue;
        };
        let start = whole.start();
        if interface_spans
            .iter()
            .any(|&(lo, hi)| start >= lo && start <= hi)
        {
            continue;
        }
        let Some(sym) = cap.get(1).or_else(|| cap.get(2)).map(|m| m.as_str()) else {
            continue;
        };

        // Match parameter list `(...)` across lines.
        let open_paren = whole.end().saturating_sub(1);
        let mut i = open_paren;
        let mut paren_depth = 0usize;
        let mut close_paren = None;
        while i < bytes.len() {
            match bytes[i] {
                b'(' => paren_depth += 1,
                b')' => {
                    paren_depth = paren_depth.saturating_sub(1);
                    if paren_depth == 0 {
                        close_paren = Some(i);
                        break;
                    }
                }
                _ => {}
            }
            i += 1;
        }
        let Some(cp) = close_paren else {
            continue;
        };

        // Scan modifiers/returns until `{` (implementation) or `;` (declaration-only).
        let mut j = cp + 1;
        let mut found_body = false;
        while j < bytes.len() {
            match bytes[j] {
                b'{' => {
                    found_body = true;
                    break;
                }
                b';' | b'}' => break,
                _ => j += 1,
            }
        }
        if !found_body {
            continue;
        }

        let mods = &masked[cp + 1..j];
        if !re_solidity_vis().is_match(mods) {
            continue;
        }

        let line_no = masked[..start].bytes().filter(|&b| b == b'\n').count() + 1;
        out.push(CodeSurfaceCandidate {
            surface_key: format!("{rel}::{sym}"),
            file_path: rel.to_owned(),
            line: line_no,
            dimensions: vec![
                "access_control".to_owned(),
                "reentrancy".to_owned(),
                "accounting".to_owned(),
            ],
            language: Some(CodeLanguage::Solidity),
        });
    }
    out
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

fn re_c_top_fn() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r#"^(?:(?:extern(?:\s+"C")?|static|inline|JNIEXPORT|JNICALL|EXPORT|__attribute__\s*\(\([^)]*\)\)|__declspec\([^)]*\))\s+)*(?:const\s+|unsigned\s+|signed\s+|struct\s+|enum\s+|union\s+)*(?:[A-Za-z_][A-Za-z0-9_:*\s]*?)\s+\**([A-Za-z_][A-Za-z0-9_]*)\s*\([^;]*$"#)
            .expect("c top fn re")
    })
}

fn re_cpp_method_or_fn() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r#"^\s*(?:template\s*<[^>]*>\s*)?(?:(?:virtual|static|inline|explicit|extern(?:\s+"C")?|constexpr|__declspec\([^)]*\))\s+)*(?:[A-Za-z_][A-Za-z0-9_:<>~*&,\s]*?)\s+([A-Za-z_][A-Za-z0-9_]*(?:::[A-Za-z_~][A-Za-z0-9_]*)?)\s*\([^;]*$"#)
            .expect("cpp fn re")
    })
}

fn re_header_proto() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r#"^\s*(?:(?:extern(?:\s+"C")?|inline|JNIEXPORT|JNICALL|EXPORT|__declspec\([^)]*\))\s+)*(?:const\s+|unsigned\s+|signed\s+|struct\s+|enum\s+)*(?:[A-Za-z_][A-Za-z0-9_:*&<>\s]*?)\s+\**([A-Za-z_][A-Za-z0-9_]*)\s*\([^)]*\)\s*(?:;|override|final|const)?"#)
            .expect("header proto re")
    })
}

fn re_csharp_route_attr() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r#"\[\s*(HttpGet|HttpPost|HttpPut|HttpDelete|HttpPatch|Route)\s*\(\s*"([^"]+)"\s*\)"#)
            .expect("csharp route re")
    })
}

fn re_csharp_method() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"^\s*(?:public|internal|protected)\s+(?:(?:static|async|virtual|override|sealed|extern|unsafe|new)\s+)*(?:[A-Za-z_][A-Za-z0-9_<>\[\]?,.\s]+?)\s+([A-Za-z_][A-Za-z0-9_]*)\s*\(")
            .expect("csharp method re")
    })
}

fn re_java_route_attr() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r#"@\s*(GetMapping|PostMapping|PutMapping|DeleteMapping|PatchMapping|RequestMapping|Path)\s*\(\s*(?:value\s*=\s*)?"([^"]+)""#)
            .expect("java route re")
    })
}

fn re_java_method() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"^\s*(?:public|protected)\s+(?:(?:static|final|synchronized|native|abstract)\s+)*(?:<[^>]+>\s+)?(?:[A-Za-z_][A-Za-z0-9_<>\[\]?,.\s]+?)\s+([A-Za-z_][A-Za-z0-9_]*)\s*\(")
            .expect("java method re")
    })
}

fn re_proto_decl() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"^\s*(service|rpc|message)\s+([A-Za-z_][A-Za-z0-9_]*)").expect("proto decl re")
    })
}

fn re_idl_iface() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"^\s*(?:\[[^\]]*\]\s*)*(?:interface|dispinterface|coclass)\s+([A-Za-z_][A-Za-z0-9_]*)")
            .expect("idl iface re")
    })
}

fn re_idl_member() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"^\s*(?:\[[^\]]*\]\s*)*(?:(?:readonly\s+)?attribute\s+[A-Za-z0-9_:<>\[\]\s]+|(?:HRESULT|void|boolean|long|short|unsigned\s+\w+|BSTR|VARIANT|DOMString|Promise<[^>]+>|[A-Za-z_][A-Za-z0-9_<>]*))\s+([A-Za-z_][A-Za-z0-9_]*)\s*(?:\(|;)")
            .expect("idl member re")
    })
}

fn re_diff_hunk() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"^@@\s+-\d+(?:,\d+)?\s+\+(\d+)(?:,(\d+))?\s+@@(?:\s+(.*))?$")
            .expect("diff hunk re")
    })
}

fn is_control_keyword(name: &str) -> bool {
    matches!(
        name,
        "if" | "for"
            | "while"
            | "switch"
            | "return"
            | "sizeof"
            | "else"
            | "do"
            | "case"
            | "typeof"
            | "defined"
            | "catch"
            | "new"
            | "delete"
            | "throw"
            | "typedef"
    )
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
            && CodeLanguage::from_extension(ext).is_some()
        {
            out.push(path);
        }
    }
}

fn extract_line_candidates(
    lang: CodeLanguage,
    rel: &str,
    line_no: usize,
    line: &str,
) -> Vec<CodeSurfaceCandidate> {
    let mut out = Vec::new();
    let trimmed = line.trim();
    if trimmed.is_empty()
        || trimmed.starts_with("//")
        || trimmed.starts_with("/*")
        || trimmed.starts_with('*')
        || (trimmed.starts_with('#') && !trimmed.starts_with("#["))
    {
        return out;
    }

    match lang {
        CodeLanguage::Solidity => {
            if !trimmed.ends_with(';')
                && let Some(cap) = re_solidity_fn().captures(line)
                && let Some(name) = cap.get(1)
            {
                out.push(CodeSurfaceCandidate {
                    surface_key: format!("{rel}::{}", name.as_str()),
                    file_path: rel.to_owned(),
                    line: line_no,
                    dimensions: vec![
                        "access_control".to_owned(),
                        "reentrancy".to_owned(),
                        "accounting".to_owned(),
                    ],
                    language: Some(lang),
                });
            }
        }
        CodeLanguage::Rust => {
            if let Some(cap) = re_rust_route_attr().captures(line)
                && let (Some(m), Some(p)) = (cap.get(1), cap.get(2))
            {
                out.push(CodeSurfaceCandidate {
                    surface_key: format!("{} {}", m.as_str().to_ascii_uppercase(), p.as_str()),
                    file_path: rel.to_owned(),
                    line: line_no,
                    dimensions: vec![
                        "auth:unauth".to_owned(),
                        "auth:role_a".to_owned(),
                        "injection".to_owned(),
                    ],
                    language: Some(lang),
                });
            } else if let Some(cap) = re_rust_axum_route().captures(line)
                && let Some(p) = cap.get(1)
            {
                out.push(CodeSurfaceCandidate {
                    surface_key: format!("ROUTE {}", p.as_str()),
                    file_path: rel.to_owned(),
                    line: line_no,
                    dimensions: vec![
                        "auth:unauth".to_owned(),
                        "auth:role_a".to_owned(),
                        "injection".to_owned(),
                    ],
                    language: Some(lang),
                });
            } else if let Some(cap) = re_rust_pub_fn().captures(line)
                && let Some(name) = cap.get(1)
            {
                out.push(CodeSurfaceCandidate {
                    surface_key: format!("{rel}::{}", name.as_str()),
                    file_path: rel.to_owned(),
                    line: line_no,
                    dimensions: vec![
                        "access_control".to_owned(),
                        "input_validation".to_owned(),
                    ],
                    language: Some(lang),
                });
            }
        }
        CodeLanguage::Python => {
            if let Some(cap) = re_py_route().captures(line)
                && let (Some(m), Some(p)) = (cap.get(1), cap.get(2))
            {
                let method = if m.as_str().eq_ignore_ascii_case("route") {
                    "ROUTE".to_owned()
                } else {
                    m.as_str().to_ascii_uppercase()
                };
                out.push(CodeSurfaceCandidate {
                    surface_key: format!("{method} {}", p.as_str()),
                    file_path: rel.to_owned(),
                    line: line_no,
                    dimensions: vec![
                        "auth:unauth".to_owned(),
                        "auth:role_a".to_owned(),
                        "injection".to_owned(),
                    ],
                    language: Some(lang),
                });
            }
        }
        CodeLanguage::JavaScriptTypeScript => {
            if let Some(cap) = re_js_route().captures(line)
                && let (Some(m), Some(p)) = (cap.get(1), cap.get(2))
            {
                out.push(CodeSurfaceCandidate {
                    surface_key: format!("{} {}", m.as_str().to_ascii_uppercase(), p.as_str()),
                    file_path: rel.to_owned(),
                    line: line_no,
                    dimensions: vec![
                        "auth:unauth".to_owned(),
                        "auth:role_a".to_owned(),
                        "injection".to_owned(),
                    ],
                    language: Some(lang),
                });
            }
        }
        CodeLanguage::Go => {
            if let Some(cap) = re_go_route().captures(line)
                && let Some(p) = cap.get(2)
            {
                let method = cap
                    .get(1)
                    .map(|m| m.as_str().to_ascii_uppercase())
                    .unwrap_or_else(|| "ROUTE".to_owned());
                out.push(CodeSurfaceCandidate {
                    surface_key: format!("{method} {}", p.as_str()),
                    file_path: rel.to_owned(),
                    line: line_no,
                    dimensions: vec![
                        "auth:unauth".to_owned(),
                        "auth:role_a".to_owned(),
                        "injection".to_owned(),
                    ],
                    language: Some(lang),
                });
            }
        }
        CodeLanguage::C => {
            if !trimmed.ends_with(';')
                && !trimmed.starts_with("typedef ")
                && let Some(cap) = re_c_top_fn().captures(line)
                && let Some(name) = cap.get(1)
            {
                let sym = name.as_str();
                if !is_control_keyword(sym) {
                    out.push(CodeSurfaceCandidate {
                        surface_key: format!("code://{rel}#{sym}"),
                        file_path: rel.to_owned(),
                        line: line_no,
                        dimensions: vec![
                            "input_validation".to_owned(),
                            "memory_safety".to_owned(),
                            "ffi_boundary".to_owned(),
                        ],
                        language: Some(lang),
                    });
                }
            }
        }
        CodeLanguage::Cpp => {
            if !trimmed.ends_with(';')
                && !trimmed.starts_with("typedef ")
                && let Some(cap) = re_cpp_method_or_fn().captures(line)
                && let Some(name) = cap.get(1)
            {
                let sym = name.as_str();
                let leaf = sym.rsplit("::").next().unwrap_or(sym);
                if !is_control_keyword(leaf) {
                    out.push(CodeSurfaceCandidate {
                        surface_key: format!("code://{rel}#{sym}"),
                        file_path: rel.to_owned(),
                        line: line_no,
                        dimensions: vec![
                            "input_validation".to_owned(),
                            "memory_safety".to_owned(),
                            "access_control".to_owned(),
                        ],
                        language: Some(lang),
                    });
                }
            }
        }
        CodeLanguage::Header => {
            if !trimmed.starts_with("typedef ")
                && let Some(cap) = re_header_proto().captures(line)
                && let Some(name) = cap.get(1)
            {
                let sym = name.as_str();
                if !is_control_keyword(sym) {
                    out.push(CodeSurfaceCandidate {
                        surface_key: format!("code://{rel}#{sym}"),
                        file_path: rel.to_owned(),
                        line: line_no,
                        dimensions: vec![
                            "ffi_boundary".to_owned(),
                            "input_validation".to_owned(),
                        ],
                        language: Some(lang),
                    });
                }
            }
        }
        CodeLanguage::CSharp => {
            if let Some(cap) = re_csharp_route_attr().captures(line)
                && let (Some(attr), Some(route)) = (cap.get(1), cap.get(2))
            {
                out.push(CodeSurfaceCandidate {
                    surface_key: format!("code://{rel}#{}:{}", attr.as_str(), route.as_str()),
                    file_path: rel.to_owned(),
                    line: line_no,
                    dimensions: vec![
                        "access_control".to_owned(),
                        "input_validation".to_owned(),
                    ],
                    language: Some(lang),
                });
            }
            if let Some(cap) = re_csharp_method().captures(line)
                && let Some(name) = cap.get(1)
            {
                let sym = name.as_str();
                if !is_control_keyword(sym) {
                    out.push(CodeSurfaceCandidate {
                        surface_key: format!("code://{rel}#{sym}"),
                        file_path: rel.to_owned(),
                        line: line_no,
                        dimensions: vec![
                            "access_control".to_owned(),
                            "input_validation".to_owned(),
                        ],
                        language: Some(lang),
                    });
                }
            }
        }
        CodeLanguage::Java => {
            if let Some(cap) = re_java_route_attr().captures(line)
                && let (Some(attr), Some(route)) = (cap.get(1), cap.get(2))
            {
                out.push(CodeSurfaceCandidate {
                    surface_key: format!("code://{rel}#{}:{}", attr.as_str(), route.as_str()),
                    file_path: rel.to_owned(),
                    line: line_no,
                    dimensions: vec![
                        "access_control".to_owned(),
                        "input_validation".to_owned(),
                    ],
                    language: Some(lang),
                });
            }
            if let Some(cap) = re_java_method().captures(line)
                && let Some(name) = cap.get(1)
            {
                let sym = name.as_str();
                if !is_control_keyword(sym) {
                    out.push(CodeSurfaceCandidate {
                        surface_key: format!("code://{rel}#{sym}"),
                        file_path: rel.to_owned(),
                        line: line_no,
                        dimensions: vec![
                            "access_control".to_owned(),
                            "input_validation".to_owned(),
                        ],
                        language: Some(lang),
                    });
                }
            }
        }
        CodeLanguage::Protobuf => {
            if let Some(cap) = re_proto_decl().captures(line)
                && let (Some(kind), Some(name)) = (cap.get(1), cap.get(2))
            {
                out.push(CodeSurfaceCandidate {
                    surface_key: format!("code://{rel}#{}:{}", kind.as_str(), name.as_str()),
                    file_path: rel.to_owned(),
                    line: line_no,
                    dimensions: vec![
                        "rpc_service".to_owned(),
                        "input_validation".to_owned(),
                    ],
                    language: Some(lang),
                });
            }
        }
        CodeLanguage::Idl => {
            if let Some(cap) = re_idl_iface().captures(line)
                && let Some(name) = cap.get(1)
            {
                out.push(CodeSurfaceCandidate {
                    surface_key: format!("code://{rel}#{}", name.as_str()),
                    file_path: rel.to_owned(),
                    line: line_no,
                    dimensions: vec![
                        "ipc_boundary".to_owned(),
                        "access_control".to_owned(),
                    ],
                    language: Some(lang),
                });
            } else if let Some(cap) = re_idl_member().captures(line)
                && let Some(name) = cap.get(1)
            {
                let sym = name.as_str();
                if !is_control_keyword(sym) {
                    out.push(CodeSurfaceCandidate {
                        surface_key: format!("code://{rel}#{sym}"),
                        file_path: rel.to_owned(),
                        line: line_no,
                        dimensions: vec![
                            "ipc_boundary".to_owned(),
                            "input_validation".to_owned(),
                        ],
                        language: Some(lang),
                    });
                }
            }
        }
    }

    out
}

/// Deterministically scans `root` for public contract/code entrypoints and HTTP/IPC/RPC routes.
pub fn scan_code_surfaces(root: &Path, max_files: usize) -> (usize, Vec<CodeSurfaceCandidate>) {
    scan_code_surfaces_relative_to(root, root, max_files)
}

/// Scans `scan_root` while formatting relative file paths and surface keys against `base_root`
/// (typically `work_dir`), so subdirectory scans (`path = "contracts"`) keep workspace-relative
/// paths matching `M08::CitationVerifier` (`contracts/Vault.sol::withdraw`).
pub fn scan_code_surfaces_relative_to(
    scan_root: &Path,
    base_root: &Path,
    max_files: usize,
) -> (usize, Vec<CodeSurfaceCandidate>) {
    let mut files = Vec::new();
    collect_source_files(scan_root, max_files.max(1), &mut files);
    let scanned_files = files.len();
    let canon_base = std::fs::canonicalize(base_root).ok();

    let mut seen = BTreeSet::new();
    let mut out = Vec::new();

    for file in files {
        let Ok(content) = std::fs::read_to_string(&file) else {
            continue;
        };
        let rel = if let Ok(r) = file.strip_prefix(base_root) {
            r.to_string_lossy().replace('\\', "/")
        } else if let Some(cb) = canon_base.as_deref()
            && let Ok(cf) = std::fs::canonicalize(&file)
            && let Ok(stripped) = cf.strip_prefix(cb)
        {
            stripped.to_string_lossy().replace('\\', "/")
        } else {
            file.strip_prefix(scan_root)
                .unwrap_or(&file)
                .to_string_lossy()
                .replace('\\', "/")
        };
        let Some(lang) = file
            .extension()
            .and_then(|e| e.to_str())
            .and_then(CodeLanguage::from_extension)
        else {
            continue;
        };

        if lang == CodeLanguage::Solidity {
            for cand in extract_solidity_file_candidates(&rel, &content) {
                if seen.insert(cand.surface_key.clone()) {
                    out.push(cand);
                }
            }
        } else {
            for (idx, line) in content.lines().enumerate() {
                for cand in extract_line_candidates(lang, &rel, idx + 1, line) {
                    if seen.insert(cand.surface_key.clone()) {
                        out.push(cand);
                    }
                }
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
    seed_code_surfaces_via_sink_relative(store, sink, root, root, max_files, evidence_event_id, author)
        .await
}

/// Scans `scan_root` with workspace-relative paths anchored at `base_root` and registers
/// discovered code/route entry points via [`FrontierSinkHandle`].
pub async fn seed_code_surfaces_via_sink_relative(
    store: &dyn BlackboardStore,
    sink: &dyn FrontierSinkHandle,
    scan_root: &Path,
    base_root: &Path,
    max_files: usize,
    evidence_event_id: Option<&str>,
    author: &AgentId,
) -> CoreResult<SeedCodeSurfacesReport> {
    let (scanned_files, candidates) = scan_code_surfaces_relative_to(scan_root, base_root, max_files);
    let records: Vec<BridgeSinkRecord> = candidates
        .iter()
        .map(|cand| BridgeSinkRecord {
            uri: cand.surface_key.clone(),
            dims: cand.dimensions.clone(),
            trust: "confirmed".to_owned(),
            meta: Some(json!({
                "file": cand.file_path,
                "line": cand.line,
                "language": cand.language.map(CodeLanguage::as_str),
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

fn find_enclosing_symbol(
    workdir: &Path,
    rel_path: &str,
    lang: CodeLanguage,
    target_line: usize,
) -> Option<CodeSurfaceCandidate> {
    let full = workdir.join(rel_path);
    let content = std::fs::read_to_string(full).ok()?;
    if lang == CodeLanguage::Solidity {
        return extract_solidity_file_candidates(rel_path, &content)
            .into_iter()
            .rfind(|c| c.line <= target_line);
    }
    let mut best: Option<CodeSurfaceCandidate> = None;
    for (idx, line) in content.lines().enumerate() {
        let ln = idx + 1;
        if ln > target_line {
            break;
        }
        let cands = extract_line_candidates(lang, rel_path, ln, line);
        if let Some(last) = cands.into_iter().last() {
            best = Some(last);
        }
    }
    best
}

/// Parses a standard git unified diff without requiring an external `git` subprocess,
/// extracting modified/added hunk surfaces at `priority = 95` (`DIFF_HUNK_PRIORITY`).
pub async fn seed_diff_surfaces(
    workdir: &Path,
    diff_text: &str,
    sink: &dyn FrontierSinkHandle,
    store: &dyn BlackboardStore,
    author: &AgentId,
) -> CoreResult<DiffSeedReport> {
    let mut files_seen = BTreeSet::new();
    let mut seen_uris = BTreeSet::new();
    let mut records = Vec::new();
    let mut sample_surfaces = Vec::new();
    let mut hunks_parsed = 0usize;

    let mut current_file: Option<String> = None;
    let mut hunk_start: usize = 0;
    let mut hunk_line: usize = 0;
    let mut hunk_enclosing: Option<String> = None;
    let mut hunk_had_added_surface = false;
    let mut hunk_had_changes = false;

    let flush_hunk_fallback = |current_file: &Option<String>,
                               hunk_start: usize,
                               hunk_enclosing: &Option<String>,
                               hunk_had_added_surface: bool,
                               hunk_had_changes: bool,
                               seen_uris: &mut BTreeSet<String>,
                               records: &mut Vec<BridgeSinkRecord>,
                               sample_surfaces: &mut Vec<String>| {
        if !hunk_had_changes || hunk_had_added_surface {
            return;
        }
        let Some(rel) = current_file.as_deref() else {
            return;
        };
        let lang = Path::new(rel)
            .extension()
            .and_then(|e| e.to_str())
            .and_then(CodeLanguage::from_extension);
        if let Some(lang) = lang {
            if let Some(enc_line) = hunk_enclosing.as_deref() {
                for cand in extract_line_candidates(lang, rel, hunk_start.max(1), enc_line) {
                    if seen_uris.insert(cand.surface_key.clone()) {
                        if sample_surfaces.len() < 12 {
                            sample_surfaces.push(format!("{} ({}:{})", cand.surface_key, rel, hunk_start.max(1)));
                        }
                        records.push(
                            BridgeSinkRecord {
                                uri: cand.surface_key,
                                dims: cand.dimensions,
                                trust: "confirmed".to_owned(),
                                meta: Some(json!({
                                    "file": rel,
                                    "line": hunk_start.max(1),
                                    "language": lang.as_str(),
                                })),
                            }
                            .with_priority(DIFF_HUNK_PRIORITY)
                            .with_source("diff_hunk"),
                        );
                        return;
                    }
                }
            }
            if let Some(cand) = find_enclosing_symbol(workdir, rel, lang, hunk_start.max(1))
                && seen_uris.insert(cand.surface_key.clone())
            {
                if sample_surfaces.len() < 12 {
                    sample_surfaces.push(format!("{} ({}:{})", cand.surface_key, rel, hunk_start.max(1)));
                }
                records.push(
                    BridgeSinkRecord {
                        uri: cand.surface_key,
                        dims: cand.dimensions,
                        trust: "confirmed".to_owned(),
                        meta: Some(json!({
                            "file": rel,
                            "line": hunk_start.max(1),
                            "language": lang.as_str(),
                        })),
                    }
                    .with_priority(DIFF_HUNK_PRIORITY)
                    .with_source("diff_hunk"),
                );
                return;
            }
        }
        let fallback_uri = format!("code://{rel}#L{}", hunk_start.max(1));
        if seen_uris.insert(fallback_uri.clone()) {
            if sample_surfaces.len() < 12 {
                sample_surfaces.push(format!("{fallback_uri} ({rel}:{})", hunk_start.max(1)));
            }
            records.push(
                BridgeSinkRecord {
                    uri: fallback_uri,
                    dims: vec!["input_validation".to_owned(), "access_control".to_owned()],
                    trust: "confirmed".to_owned(),
                    meta: Some(json!({
                        "file": rel,
                        "line": hunk_start.max(1),
                        "language": lang.map(CodeLanguage::as_str),
                    })),
                }
                .with_priority(DIFF_HUNK_PRIORITY)
                .with_source("diff_hunk"),
            );
        }
    };

    for raw_line in diff_text.lines() {
        if let Some(rest) = raw_line.strip_prefix("diff --git ") {
            flush_hunk_fallback(
                &current_file,
                hunk_start,
                &hunk_enclosing,
                hunk_had_added_surface,
                hunk_had_changes,
                &mut seen_uris,
                &mut records,
                &mut sample_surfaces,
            );
            hunk_had_changes = false;
            hunk_had_added_surface = false;
            hunk_enclosing = None;
            if let Some((_, b_part)) = rest.rsplit_once(" b/") {
                let rel = b_part.trim().replace('\\', "/");
                if !rel.is_empty() {
                    files_seen.insert(rel.clone());
                    current_file = Some(rel);
                }
            }
            continue;
        }
        if let Some(b_path) = raw_line.strip_prefix("+++ ") {
            let trimmed = b_path.trim();
            if trimmed == "/dev/null" {
                current_file = None;
            } else {
                let rel = trimmed.strip_prefix("b/").unwrap_or(trimmed).replace('\\', "/");
                if !rel.is_empty() {
                    files_seen.insert(rel.clone());
                    current_file = Some(rel);
                }
            }
            continue;
        }
        if raw_line.starts_with("--- ") {
            continue;
        }
        if let Some(cap) = re_diff_hunk().captures(raw_line) {
            flush_hunk_fallback(
                &current_file,
                hunk_start,
                &hunk_enclosing,
                hunk_had_added_surface,
                hunk_had_changes,
                &mut seen_uris,
                &mut records,
                &mut sample_surfaces,
            );
            hunks_parsed += 1;
            hunk_start = cap
                .get(1)
                .and_then(|m| m.as_str().parse::<usize>().ok())
                .unwrap_or(1);
            hunk_line = hunk_start;
            hunk_enclosing = cap
                .get(3)
                .map(|m| m.as_str().trim().to_owned())
                .filter(|s| !s.is_empty());
            hunk_had_added_surface = false;
            hunk_had_changes = false;
            continue;
        }

        if let Some(added) = raw_line.strip_prefix('+') {
            hunk_had_changes = true;
            if let Some(rel) = current_file.as_deref()
                && let Some(lang) = Path::new(rel)
                    .extension()
                    .and_then(|e| e.to_str())
                    .and_then(CodeLanguage::from_extension)
            {
                for cand in extract_line_candidates(lang, rel, hunk_line.max(1), added) {
                    hunk_had_added_surface = true;
                    if seen_uris.insert(cand.surface_key.clone()) {
                        if sample_surfaces.len() < 12 {
                            sample_surfaces.push(format!("{} ({}:{})", cand.surface_key, rel, hunk_line.max(1)));
                        }
                        records.push(
                            BridgeSinkRecord {
                                uri: cand.surface_key,
                                dims: cand.dimensions,
                                trust: "confirmed".to_owned(),
                                meta: Some(json!({
                                    "file": rel,
                                    "line": hunk_line.max(1),
                                    "language": lang.as_str(),
                                })),
                            }
                            .with_priority(DIFF_HUNK_PRIORITY)
                            .with_source("diff_hunk"),
                        );
                    }
                }
            }
            hunk_line = hunk_line.saturating_add(1);
        } else if raw_line.starts_with('-') {
            hunk_had_changes = true;
        } else if raw_line.starts_with(' ') {
            hunk_line = hunk_line.saturating_add(1);
        }
    }

    flush_hunk_fallback(
        &current_file,
        hunk_start,
        &hunk_enclosing,
        hunk_had_added_surface,
        hunk_had_changes,
        &mut seen_uris,
        &mut records,
        &mut sample_surfaces,
    );

    let surfaces_discovered = records.len();
    let ingest_report = if records.is_empty() {
        Default::default()
    } else {
        sink.ingest_records(store, &records, &[], None, author).await?
    };

    Ok(DiffSeedReport {
        files_in_diff: files_seen.len(),
        hunks_parsed,
        surfaces_discovered,
        cells_created: ingest_report.cells_created,
        cells_updated: ingest_report.cells_updated,
        sample_surfaces,
    })
}

/// Lightweight read-oriented tool exposed by `M01` to deterministically populate
/// `M14`/`M17` frontier entries from white-box source trees (and optionally unified diffs).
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
        let (scanned_files, candidates) =
            scan_code_surfaces_relative_to(&root, &ctx.work_dir, max_files);
        let payload = json!({
            "scanned_files": scanned_files,
            "surfaces_discovered": candidates.len(),
            "surfaces": candidates,
        });
        Ok(ToolOutput::ok(serde_json::to_string_pretty(&payload)?))
    }
}

/// Read-oriented tool exposed by `M01` to seed changed git unified diff hunks at `priority = 95`.
pub struct SeedDiffSurfacesTool;

#[async_trait]
impl Tool for SeedDiffSurfacesTool {
    fn spec(&self) -> ToolSpec {
        let mut schema = BTreeMap::new();
        schema.insert("type".to_owned(), json!("object"));
        schema.insert(
            "properties".to_owned(),
            json!({
                "diff_text": {
                    "type": "string",
                    "description": "Unified diff text to parse and seed at priority 95."
                },
                "diff_ref": {
                    "type": "string",
                    "description": "Git revision/range (e.g. HEAD~1..HEAD) passed to `git diff` when diff_text is omitted."
                }
            }),
        );
        ToolSpec::new(
            "seed_diff_surfaces",
            "Parses a git unified diff and seeds modified hunks/enclosing symbols at priority 95 via FrontierSinkHandle.",
            schema,
        )
        .with_read_only(true)
        .with_tags(vec!["search".to_owned(), "frontier".to_owned(), "diff".to_owned()])
    }

    fn is_concurrency_safe(&self) -> bool {
        true
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> CoreResult<ToolOutput> {
        let diff_text = resolve_diff_text_from_args(&args, &ctx.work_dir).await?;
        let store = qioqio_core::InMemoryBlackboardStore::new();
        let report = seed_diff_surfaces(
            &ctx.work_dir,
            &diff_text,
            &M14FrontierSinkHandle,
            &store,
            &ctx.agent_id,
        )
        .await?;
        Ok(ToolOutput::ok(serde_json::to_string_pretty(&report)?))
    }
}

pub(crate) async fn resolve_diff_text_from_args(args: &Value, work_dir: &Path) -> CoreResult<String> {
    if let Some(raw) = args
        .get("diff_text")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
    {
        return Ok(raw.to_owned());
    }
    if let Some(diff_ref) = args
        .get("diff_ref")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if diff_ref.starts_with('-') {
            return Err(qioqio_core::CoreError::SafetyViolation(format!(
                "diff_ref '{diff_ref}' must not begin with '-'"
            )));
        }
        let output = tokio::process::Command::new("git")
            .arg("diff")
            .arg(diff_ref)
            .current_dir(work_dir)
            .output()
            .await
            .map_err(|e| qioqio_core::CoreError::tool("seed_diff_surfaces", e.to_string()))?;
        if !output.status.success() {
            let err = String::from_utf8_lossy(&output.stderr);
            return Err(qioqio_core::CoreError::tool(
                "seed_diff_surfaces",
                format!("git diff failed: {}", err.trim()),
            ));
        }
        return Ok(String::from_utf8_lossy(&output.stdout).into_owned());
    }
    Ok(String::new())
}
