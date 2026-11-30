use std::collections::BTreeMap;

use serde::Serialize;
use serde_json::Value;

use crate::error::{ToolError, ToolsResult};

#[derive(Clone, Debug, Serialize)]
pub(crate) struct StepResultRecord {
    pub(crate) id: String,
    pub(crate) tool: String,
    pub(crate) is_error: bool,
    pub(crate) duration_ms: u64,
    pub(crate) content: String,
}

fn is_ident_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_' || c == '-'
}

fn string_has_dependency(raw: &str) -> bool {
    let mut cursor = 0usize;
    while let Some(rel) = raw[cursor..].find('$') {
        let pos = cursor + rel;
        let rem = &raw[pos..];
        if let Some(after_prev) = rem.strip_prefix("$prev") {
            if after_prev.starts_with('.') || !after_prev.chars().next().is_some_and(is_ident_char) {
                return true;
            }
        } else if rem.starts_with("$steps.") {
            return true;
        }
        cursor = pos + 1;
    }
    false
}

pub(crate) fn value_has_dependency(val: &Value) -> bool {
    match val {
        Value::String(s) => string_has_dependency(s),
        Value::Array(arr) => arr.iter().any(value_has_dependency),
        Value::Object(map) => map.values().any(value_has_dependency),
        _ => false,
    }
}

fn resolve_exact_ref(
    token: &str,
    prev: Option<&StepResultRecord>,
    by_id: &BTreeMap<String, StepResultRecord>,
) -> ToolsResult<Option<Value>> {
    if token == "$prev" || token == "$prev.json" {
        let p = prev.ok_or_else(|| ToolError::InvalidInput {
            tool: "code_mode".to_owned(),
            message: format!("'{token}' referenced before any previous step completed"),
        })?;
        if let Ok(parsed) = serde_json::from_str::<Value>(&p.content) {
            return Ok(Some(parsed));
        }
        return Ok(Some(Value::String(p.content.clone())));
    }
    if token == "$prev.content" {
        let p = prev.ok_or_else(|| ToolError::InvalidInput {
            tool: "code_mode".to_owned(),
            message: "'$prev.content' referenced before any previous step completed".to_owned(),
        })?;
        return Ok(Some(Value::String(p.content.clone())));
    }

    if let Some(rest) = token.strip_prefix("$steps.") {
        if let Some((step_id, field)) = rest.split_once('.') {
            if !step_id.is_empty()
                && step_id.chars().all(is_ident_char)
                && !field.is_empty()
                && field.chars().all(is_ident_char)
            {
                let rec = by_id.get(step_id).ok_or_else(|| ToolError::InvalidInput {
                    tool: "code_mode".to_owned(),
                    message: format!("unknown step reference '$steps.{step_id}'"),
                })?;
                return match field {
                    "content" => Ok(Some(Value::String(rec.content.clone()))),
                    "json" => {
                        let v = serde_json::from_str::<Value>(&rec.content)
                            .unwrap_or_else(|_| Value::String(rec.content.clone()));
                        Ok(Some(v))
                    }
                    other => Err(ToolError::InvalidInput {
                        tool: "code_mode".to_owned(),
                        message: format!("unsupported step field '.{other}' in '{token}'"),
                    }),
                };
            }
            return Ok(None);
        }
        if !rest.is_empty() && rest.chars().all(is_ident_char) {
            let rec = by_id.get(rest).ok_or_else(|| ToolError::InvalidInput {
                tool: "code_mode".to_owned(),
                message: format!("unknown step reference '$steps.{rest}'"),
            })?;
            if let Ok(parsed) = serde_json::from_str::<Value>(&rec.content) {
                return Ok(Some(parsed));
            }
            return Ok(Some(Value::String(rec.content.clone())));
        }
    }

    Ok(None)
}

fn scan_ident(s: &str) -> &str {
    let end = s
        .find(|c: char| !is_ident_char(c))
        .unwrap_or(s.len());
    &s[..end]
}

fn interpolate_string(
    raw: &str,
    prev: Option<&StepResultRecord>,
    by_id: &BTreeMap<String, StepResultRecord>,
) -> ToolsResult<Value> {
    if let Some(exact) = resolve_exact_ref(raw, prev, by_id)? {
        return Ok(exact);
    }

    let mut out = String::with_capacity(raw.len());
    let mut cursor = 0usize;

    while cursor < raw.len() {
        let Some(rel) = raw[cursor..].find('$') else {
            out.push_str(&raw[cursor..]);
            break;
        };
        let pos = cursor + rel;
        out.push_str(&raw[cursor..pos]);

        let rem = &raw[pos..];
        if let Some(after_prev) = rem.strip_prefix("$prev") {
            if let Some(after_dot) = after_prev.strip_prefix('.') {
                let field = scan_ident(after_dot);
                if !field.is_empty() {
                    if field != "content" && field != "json" {
                        return Err(ToolError::InvalidInput {
                            tool: "code_mode".to_owned(),
                            message: format!("unsupported '$prev' field '.{field}' in '{raw}'"),
                        });
                    }
                    let after_field = &after_dot[field.len()..];
                    if let Some(extra_dot) = after_field.strip_prefix('.') {
                        let extra = scan_ident(extra_dot);
                        if !extra.is_empty() {
                            return Err(ToolError::InvalidInput {
                                tool: "code_mode".to_owned(),
                                message: format!(
                                    "unsupported '$prev' field '.{field}.{extra}' in '{raw}'"
                                ),
                            });
                        }
                    }
                    let p = prev.ok_or_else(|| ToolError::InvalidInput {
                        tool: "code_mode".to_owned(),
                        message: format!(
                            "'$prev.{field}' referenced before any previous step completed"
                        ),
                    })?;
                    out.push_str(&p.content);
                    cursor = pos + "$prev.".len() + field.len();
                    continue;
                }
                // Trailing '.' followed by non-identifier (e.g. "$prev. Next"):
                // treat '$prev' as the token and leave '.' literal.
                let p = prev.ok_or_else(|| ToolError::InvalidInput {
                    tool: "code_mode".to_owned(),
                    message: "'$prev' referenced before any previous step completed".to_owned(),
                })?;
                out.push_str(&p.content);
                cursor = pos + "$prev".len();
                continue;
            }

            if after_prev.chars().next().is_some_and(is_ident_char) {
                // Token like "$previous" or "$prev_1" — not a $prev reference.
                out.push_str("$prev");
                cursor = pos + "$prev".len();
                continue;
            }

            let p = prev.ok_or_else(|| ToolError::InvalidInput {
                tool: "code_mode".to_owned(),
                message: "'$prev' referenced before any previous step completed".to_owned(),
            })?;
            out.push_str(&p.content);
            cursor = pos + "$prev".len();
            continue;
        }

        if let Some(after_prefix) = rem.strip_prefix("$steps.") {
            let step_id = scan_ident(after_prefix);
            if step_id.is_empty() {
                return Err(ToolError::InvalidInput {
                    tool: "code_mode".to_owned(),
                    message: format!("malformed '$steps.' reference in '{raw}'"),
                });
            }

            let after_id = &after_prefix[step_id.len()..];
            let mut token_len = "$steps.".len() + step_id.len();

            if let Some(after_dot) = after_id.strip_prefix('.') {
                let field = scan_ident(after_dot);
                if !field.is_empty() {
                    if field != "content" && field != "json" {
                        return Err(ToolError::InvalidInput {
                            tool: "code_mode".to_owned(),
                            message: format!(
                                "unsupported step field '.{field}' in '$steps.{step_id}.{field}'"
                            ),
                        });
                    }
                    let after_field = &after_dot[field.len()..];
                    if let Some(extra_dot) = after_field.strip_prefix('.') {
                        let extra = scan_ident(extra_dot);
                        if !extra.is_empty() {
                            return Err(ToolError::InvalidInput {
                                tool: "code_mode".to_owned(),
                                message: format!(
                                    "unsupported step field '.{field}.{extra}' in '$steps.{step_id}.{field}.{extra}'"
                                ),
                            });
                        }
                    }
                    token_len += 1 + field.len();
                }
            }

            let rec = by_id.get(step_id).ok_or_else(|| ToolError::InvalidInput {
                tool: "code_mode".to_owned(),
                message: format!("unknown step reference '$steps.{step_id}'"),
            })?;
            out.push_str(&rec.content);
            cursor = pos + token_len;
            continue;
        }

        out.push('$');
        cursor = pos + 1;
    }

    Ok(Value::String(out))
}

pub(crate) fn resolve_interpolation(
    val: &Value,
    prev: Option<&StepResultRecord>,
    by_id: &BTreeMap<String, StepResultRecord>,
) -> ToolsResult<Value> {
    match val {
        Value::String(s) => interpolate_string(s, prev, by_id),
        Value::Array(arr) => {
            let mut out = Vec::with_capacity(arr.len());
            for item in arr {
                out.push(resolve_interpolation(item, prev, by_id)?);
            }
            Ok(Value::Array(out))
        }
        Value::Object(map) => {
            let mut out = serde_json::Map::with_capacity(map.len());
            for (k, v) in map {
                out.insert(k.clone(), resolve_interpolation(v, prev, by_id)?);
            }
            Ok(Value::Object(out))
        }
        other => Ok(other.clone()),
    }
}
