use std::fs;
use std::path::{Component, Path, PathBuf};

use globset::{Glob, GlobSet, GlobSetBuilder};
use serde::{Deserialize, Deserializer, Serialize};

use crate::error::{ToolError, ToolsResult};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuleDoc {
    pub source_path: PathBuf,
    pub globs: Vec<String>,
    pub always_apply: bool,
    pub description: Option<String>,
    pub body: String,
}

impl RuleDoc {
    pub fn matches_glob_only(&self, rel_path: impl AsRef<Path>) -> bool {
        if self.globs.is_empty() {
            return false;
        }
        let Some(norm) = normalize_rel_path_str(rel_path.as_ref()) else {
            return false;
        };
        let Ok(set) = build_glob_set(&self.globs) else {
            return false;
        };
        set.is_match(&norm)
    }

    pub fn matches_path(&self, rel_path: impl AsRef<Path>) -> bool {
        self.always_apply || self.matches_glob_only(rel_path)
    }
}

#[derive(Debug, Default, Deserialize)]
struct RawRuleFrontmatter {
    #[serde(default, alias = "paths", deserialize_with = "deserialize_globs")]
    globs: Vec<String>,
    #[serde(default, alias = "alwaysApply")]
    always_apply: bool,
    #[serde(default)]
    description: Option<String>,
}

fn normalize_glob_pattern(raw: &str) -> Option<String> {
    let mut s = raw.trim().replace('\\', "/");
    while let Some(stripped) = s.strip_prefix("./") {
        s = stripped.to_owned();
    }
    while let Some(stripped) = s.strip_prefix('/') {
        s = stripped.to_owned();
    }
    let trimmed = s.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_owned())
    }
}

fn split_glob_list(raw: &str) -> Vec<String> {
    let mut parts = Vec::new();
    let mut current = String::new();
    let mut brace_depth = 0usize;
    let mut in_char_class = false;

    for ch in raw.chars() {
        match ch {
            '[' if !in_char_class => {
                in_char_class = true;
                current.push(ch);
            }
            ']' if in_char_class => {
                in_char_class = false;
                current.push(ch);
            }
            '{' if !in_char_class => {
                brace_depth += 1;
                current.push(ch);
            }
            '}' if !in_char_class => {
                brace_depth = brace_depth.saturating_sub(1);
                current.push(ch);
            }
            ',' if !in_char_class && brace_depth == 0 => {
                parts.push(std::mem::take(&mut current));
            }
            _ => current.push(ch),
        }
    }
    parts.push(current);
    parts
}

fn deserialize_globs<'de, D>(deserializer: D) -> Result<Vec<String>, D::Error>
where
    D: Deserializer<'de>,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum GlobsField {
        One(String),
        Many(Vec<String>),
        Null,
    }

    let field = Option::<GlobsField>::deserialize(deserializer)?;
    let raw_items = match field {
        None | Some(GlobsField::Null) => Vec::new(),
        Some(GlobsField::One(s)) => split_glob_list(&s),
        Some(GlobsField::Many(items)) => items
            .into_iter()
            .flat_map(|item| split_glob_list(&item))
            .collect(),
    };

    let mut out = Vec::new();
    for item in raw_items {
        if let Some(norm) = normalize_glob_pattern(&item)
            && !out.contains(&norm)
        {
            out.push(norm);
        }
    }
    Ok(out)
}

fn build_glob_set(patterns: &[String]) -> ToolsResult<GlobSet> {
    let mut builder = GlobSetBuilder::new();
    for pat in patterns {
        let glob = Glob::new(pat).map_err(|e| ToolError::InvalidInput {
            tool: "rule_globs".to_owned(),
            message: format!("invalid glob pattern '{pat}': {e}"),
        })?;
        builder.add(glob);
    }
    builder.build().map_err(|e| ToolError::InvalidInput {
        tool: "rule_globs".to_owned(),
        message: format!("failed to compile globset: {e}"),
    })
}

fn normalize_rel_path_str(path: &Path) -> Option<String> {
    let raw = path.to_string_lossy().replace('\\', "/");
    let mut segments: Vec<&str> = Vec::new();
    for seg in raw.split('/') {
        match seg {
            "" | "." => {}
            ".." => return None,
            other => segments.push(other),
        }
    }
    if segments.is_empty() {
        None
    } else {
        Some(segments.join("/"))
    }
}

pub fn normalize_workspace_rel_path(root: &Path, path: &Path) -> Option<String> {
    if path.as_os_str().is_empty() {
        return None;
    }
    if !path.is_absolute() {
        return normalize_rel_path_str(path);
    }
    if let Ok(rel) = path.strip_prefix(root) {
        return normalize_rel_path_str(rel);
    }
    let canon_root = fs::canonicalize(root).ok()?;
    let canon_path = fs::canonicalize(path).ok()?;
    let rel = canon_path.strip_prefix(&canon_root).ok()?;
    normalize_rel_path_str(rel)
}

fn quote_yaml_scalar(val: &str) -> String {
    let escaped = val.replace('\\', "\\\\").replace('"', "\\\"");
    format!("\"{escaped}\"")
}

fn sanitize_unquoted_glob_scalars(yaml: &str) -> String {
    let mut out = String::with_capacity(yaml.len() + 16);
    for line in yaml.lines() {
        let indent_len = line.len() - line.trim_start().len();
        let (indent, rest) = line.split_at(indent_len);
        if let Some((key, raw_val)) = rest.split_once(':')
            && matches!(key.trim(), "globs" | "paths")
        {
            let val = raw_val.trim();
            if !val.is_empty()
                && !val.starts_with('"')
                && !val.starts_with('\'')
                && !val.starts_with('[')
                && !val.starts_with('#')
            {
                out.push_str(indent);
                out.push_str(key);
                out.push_str(": ");
                out.push_str(&quote_yaml_scalar(val));
                out.push('\n');
                continue;
            }
        } else if let Some(item) = rest.strip_prefix("- ") {
            let val = item.trim();
            if !val.is_empty()
                && !val.starts_with('"')
                && !val.starts_with('\'')
                && (val.starts_with('*')
                    || val.starts_with('?')
                    || val.starts_with('!')
                    || val.starts_with('{'))
            {
                out.push_str(indent);
                out.push_str("- ");
                out.push_str(&quote_yaml_scalar(val));
                out.push('\n');
                continue;
            }
        }
        out.push_str(line);
        out.push('\n');
    }
    out
}

pub fn parse_rule_doc(source_path: impl Into<PathBuf>, raw: &str) -> ToolsResult<RuleDoc> {
    let source_path = source_path.into();
    let normalized = raw.replace("\r\n", "\n");
    let mut lines = normalized.split_inclusive('\n');
    let Some(first_line) = lines.next() else {
        return Ok(RuleDoc {
            source_path,
            globs: Vec::new(),
            always_apply: false,
            description: None,
            body: String::new(),
        });
    };

    if first_line.trim_end_matches('\n').trim() != "---" {
        return Ok(RuleDoc {
            source_path,
            globs: Vec::new(),
            always_apply: false,
            description: None,
            body: normalized.trim().to_owned(),
        });
    }

    let mut yaml_buf = String::new();
    let mut consumed = first_line.len();
    let mut found_closing = false;

    for line in lines {
        consumed += line.len();
        if line.trim_end_matches('\n').trim() == "---" {
            found_closing = true;
            break;
        }
        yaml_buf.push_str(line);
    }

    if !found_closing {
        return Err(ToolError::InvalidInput {
            tool: "rule_globs".to_owned(),
            message: format!(
                "rule '{}' has unclosed YAML frontmatter delimiter '---'",
                source_path.display()
            ),
        });
    }

    let fm: RawRuleFrontmatter = if yaml_buf.trim().is_empty() {
        RawRuleFrontmatter::default()
    } else {
        match yaml_serde::from_str(&yaml_buf) {
            Ok(parsed) => parsed,
            Err(first_err) => {
                let sanitized = sanitize_unquoted_glob_scalars(&yaml_buf);
                yaml_serde::from_str(&sanitized).map_err(|_| ToolError::InvalidInput {
                    tool: "rule_globs".to_owned(),
                    message: format!(
                        "failed to parse YAML frontmatter in '{}': {first_err}",
                        source_path.display()
                    ),
                })?
            }
        }
    };

    // Validate globs at parse time so malformed patterns fail explicitly.
    let _ = build_glob_set(&fm.globs)?;

    let body = normalized[consumed..].trim_start_matches('\n').to_owned();
    Ok(RuleDoc {
        source_path,
        globs: fm.globs,
        always_apply: fm.always_apply,
        description: fm.description.and_then(|d| {
            let trimmed = d.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_owned())
            }
        }),
        body,
    })
}

fn collect_rule_files(
    canon_root: &Path,
    dir: &Path,
    ext: &str,
    out: &mut Vec<PathBuf>,
) {
    let Ok(canon_dir) = fs::canonicalize(dir) else {
        return;
    };
    if !canon_dir.starts_with(canon_root) {
        return;
    }
    let Ok(entries) = fs::read_dir(&canon_dir) else {
        return;
    };
    let mut paths: Vec<PathBuf> = entries.filter_map(|e| e.ok().map(|de| de.path())).collect();
    paths.sort();

    for path in paths {
        let Ok(canon_entry) = fs::canonicalize(&path) else {
            continue;
        };
        if !canon_entry.starts_with(canon_root) {
            tracing::warn!(
                path = %path.display(),
                "skipping rule entry escaping workspace root"
            );
            continue;
        }
        if canon_entry.is_dir() {
            collect_rule_files(canon_root, &canon_entry, ext, out);
        } else if canon_entry.is_file()
            && canon_entry.extension().and_then(|s| s.to_str()) == Some(ext)
        {
            out.push(canon_entry);
        }
    }
}

pub fn load_workspace_rules(root: &Path) -> Vec<RuleDoc> {
    let Ok(canon_root) = fs::canonicalize(root) else {
        return Vec::new();
    };

    let mut candidates = Vec::new();
    let cursor_dir = canon_root.join(".cursor").join("rules");
    if cursor_dir.exists() {
        collect_rule_files(&canon_root, &cursor_dir, "mdc", &mut candidates);
    }
    let claude_dir = canon_root.join(".claude").join("rules");
    if claude_dir.exists() {
        collect_rule_files(&canon_root, &claude_dir, "md", &mut candidates);
    }

    let mut docs = Vec::new();
    for canon_file in candidates {
        let rel_path = match canon_file.strip_prefix(&canon_root) {
            Ok(rel) => rel.to_path_buf(),
            Err(_) => continue,
        };
        if rel_path
            .components()
            .any(|c| matches!(c, Component::ParentDir))
        {
            continue;
        }
        let Ok(raw) = fs::read_to_string(&canon_file) else {
            continue;
        };
        match parse_rule_doc(&rel_path, &raw) {
            Ok(doc) => docs.push(doc),
            Err(err) => {
                tracing::warn!(
                    path = %rel_path.display(),
                    error = %err,
                    "skipping malformed rule file"
                );
            }
        }
    }

    docs.sort_by(|a, b| a.source_path.cmp(&b.source_path));
    docs
}

pub fn match_rules_for_path(
    rules: &[RuleDoc],
    rel_path: impl AsRef<Path>,
) -> Vec<&RuleDoc> {
    let rel = rel_path.as_ref();
    let Some(norm) = normalize_rel_path_str(rel) else {
        return Vec::new();
    };
    rules
        .iter()
        .filter(|rule| rule.matches_path(Path::new(&norm)))
        .collect()
}
