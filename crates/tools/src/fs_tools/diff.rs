use serde::Deserialize;

use crate::error::{ToolError, ToolsResult};

#[derive(Debug, Deserialize)]
pub(crate) struct ApplyPatchArgs {
    pub(crate) patch: String,
    #[serde(default = "default_strip_prefix")]
    pub(crate) strip_prefix: usize,
}

fn default_strip_prefix() -> usize {
    1
}

#[derive(Clone, Debug)]
pub(crate) enum DiffLine {
    Context(String),
    Add(String),
    Remove(String),
}

#[derive(Clone, Debug)]
pub(crate) struct Hunk {
    pub(crate) old_start: usize,
    pub(crate) old_count: usize,
    pub(crate) new_count: usize,
    pub(crate) lines: Vec<DiffLine>,
    pub(crate) no_eof_newline_old: bool,
    pub(crate) no_eof_newline_new: bool,
}

#[derive(Clone, Debug)]
pub(crate) struct FilePatch {
    pub(crate) old_path: Option<String>,
    pub(crate) new_path: Option<String>,
    pub(crate) hunks: Vec<Hunk>,
}

fn clean_diff_header_path(raw: &str, strip_prefix: usize) -> Option<String> {
    let without_ts = raw.split('\t').next().unwrap_or(raw).trim();
    if without_ts == "/dev/null" {
        return None;
    }
    let unquoted = without_ts
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .unwrap_or(without_ts);

    let mut parts: Vec<&str> = unquoted
        .split('/')
        .filter(|seg| !seg.is_empty())
        .collect();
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

fn parse_hunk_header(line: &str) -> ToolsResult<(usize, usize, usize, usize)> {
    let rest = line
        .strip_prefix("@@ ")
        .and_then(|s| s.split(" @@").next())
        .ok_or_else(|| ToolError::InvalidInput {
            tool: "apply_patch".to_owned(),
            message: format!("malformed hunk header: '{line}'"),
        })?;
    let mut parts = rest.split_whitespace();
    let old_part = parts
        .next()
        .and_then(|s| s.strip_prefix('-'))
        .ok_or_else(|| ToolError::InvalidInput {
            tool: "apply_patch".to_owned(),
            message: format!("malformed old range in hunk header: '{line}'"),
        })?;
    let new_part = parts
        .next()
        .and_then(|s| s.strip_prefix('+'))
        .ok_or_else(|| ToolError::InvalidInput {
            tool: "apply_patch".to_owned(),
            message: format!("malformed new range in hunk header: '{line}'"),
        })?;

    let parse_range = |spec: &str| -> ToolsResult<(usize, usize)> {
        if let Some((start_s, count_s)) = spec.split_once(',') {
            let start = start_s.parse::<usize>().map_err(|_| ToolError::InvalidInput {
                tool: "apply_patch".to_owned(),
                message: format!("invalid hunk start '{start_s}'"),
            })?;
            let count = count_s.parse::<usize>().map_err(|_| ToolError::InvalidInput {
                tool: "apply_patch".to_owned(),
                message: format!("invalid hunk count '{count_s}'"),
            })?;
            Ok((start, count))
        } else {
            let start = spec.parse::<usize>().map_err(|_| ToolError::InvalidInput {
                tool: "apply_patch".to_owned(),
                message: format!("invalid hunk start '{spec}'"),
            })?;
            Ok((start, 1))
        }
    };

    let (old_start, old_count) = parse_range(old_part)?;
    let (new_start, new_count) = parse_range(new_part)?;
    Ok((old_start, old_count, new_start, new_count))
}

pub(crate) fn parse_unified_diff(patch: &str, strip_prefix: usize) -> ToolsResult<Vec<FilePatch>> {
    let raw_lines: Vec<&str> = patch.lines().collect();
    let mut i = 0usize;
    let mut files = Vec::new();

    while i < raw_lines.len() {
        let line = raw_lines[i];
        if line.is_empty()
            || line.starts_with("diff ")
            || line.starts_with("index ")
            || line.starts_with("new file mode")
            || line.starts_with("deleted file mode")
        {
            i += 1;
            continue;
        }
        if !line.starts_with("--- ") {
            return Err(ToolError::InvalidInput {
                tool: "apply_patch".to_owned(),
                message: format!("unexpected line outside file header at line {}: '{line}'", i + 1),
            });
        }
        let old_raw = line.strip_prefix("--- ").expect("checked prefix");
        i += 1;
        if i >= raw_lines.len() || !raw_lines[i].starts_with("+++ ") {
            return Err(ToolError::InvalidInput {
                tool: "apply_patch".to_owned(),
                message: format!("expected '+++' header after '---' at line {}", i + 1),
            });
        }
        let new_raw = raw_lines[i].strip_prefix("+++ ").expect("checked prefix");
        i += 1;

        let old_path = clean_diff_header_path(old_raw, strip_prefix);
        let new_path = clean_diff_header_path(new_raw, strip_prefix);
        if old_path.is_none() && new_path.is_none() {
            return Err(ToolError::InvalidInput {
                tool: "apply_patch".to_owned(),
                message: "patch file entry cannot have both sides as /dev/null".to_owned(),
            });
        }

        let mut hunks = Vec::new();
        while i < raw_lines.len() {
            let cur = raw_lines[i];
            if cur.starts_with("--- ") || cur.starts_with("diff ") {
                break;
            }
            if cur.is_empty() {
                i += 1;
                continue;
            }
            if !cur.starts_with("@@ ") {
                return Err(ToolError::InvalidInput {
                    tool: "apply_patch".to_owned(),
                    message: format!("expected '@@' hunk header at line {}: '{cur}'", i + 1),
                });
            }
            let (old_start, old_count, _new_start, new_count) = parse_hunk_header(cur)?;
            i += 1;

            let mut diff_lines = Vec::new();
            let mut old_seen = 0usize;
            let mut new_seen = 0usize;
            let mut last_tag: Option<char> = None;
            let mut no_eof_old = false;
            let mut no_eof_new = false;

            while i < raw_lines.len() {
                let hline = raw_lines[i];
                if hline == r"\ No newline at end of file" {
                    match last_tag {
                        Some('-') => no_eof_old = true,
                        Some('+') => no_eof_new = true,
                        Some(' ') => {
                            no_eof_old = true;
                            no_eof_new = true;
                        }
                        _ => {}
                    }
                    i += 1;
                    continue;
                }
                if old_seen >= old_count && new_seen >= new_count {
                    break;
                }
                if hline.starts_with("@@ ") || hline.starts_with("--- ") || hline.starts_with("diff ")
                {
                    break;
                }
                let first = hline.chars().next();
                match first {
                    Some(' ') => {
                        diff_lines.push(DiffLine::Context(hline[1..].to_owned()));
                        old_seen += 1;
                        new_seen += 1;
                        last_tag = Some(' ');
                    }
                    Some('-') => {
                        diff_lines.push(DiffLine::Remove(hline[1..].to_owned()));
                        old_seen += 1;
                        last_tag = Some('-');
                    }
                    Some('+') => {
                        diff_lines.push(DiffLine::Add(hline[1..].to_owned()));
                        new_seen += 1;
                        last_tag = Some('+');
                    }
                    _ => {
                        return Err(ToolError::InvalidInput {
                            tool: "apply_patch".to_owned(),
                            message: format!("unexpected hunk line at {}: '{hline}'", i + 1),
                        });
                    }
                }
                i += 1;
            }

            if old_seen != old_count || new_seen != new_count {
                return Err(ToolError::InvalidInput {
                    tool: "apply_patch".to_owned(),
                    message: format!(
                        "hunk line count mismatch: expected -{old_count}/+{new_count}, got -{old_seen}/+{new_seen}"
                    ),
                });
            }

            hunks.push(Hunk {
                old_start,
                old_count,
                new_count,
                lines: diff_lines,
                no_eof_newline_old: no_eof_old,
                no_eof_newline_new: no_eof_new,
            });
        }

        if hunks.is_empty() {
            return Err(ToolError::InvalidInput {
                tool: "apply_patch".to_owned(),
                message: "file patch entry has no hunks".to_owned(),
            });
        }

        files.push(FilePatch {
            old_path,
            new_path,
            hunks,
        });
    }

    if files.is_empty() {
        return Err(ToolError::InvalidInput {
            tool: "apply_patch".to_owned(),
            message: "empty patch: no file diffs found".to_owned(),
        });
    }
    Ok(files)
}
