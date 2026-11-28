use std::collections::BTreeMap;
use std::future::{Future, poll_fn};
use std::pin::Pin;
use std::task::Poll;

use qioqio_core::{CoreError, CoreResult};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(super) enum CodeModeOnStepError {
    #[default]
    Abort,
    Continue,
}

#[derive(Clone, Debug, Deserialize)]
pub(super) struct CodeModeStepInput {
    #[serde(default)]
    pub(super) id: Option<String>,
    pub(super) tool: String,
    #[serde(default)]
    pub(super) args: Value,
    #[serde(default)]
    pub(super) on_error: CodeModeOnStepError,
}

#[derive(Debug, Deserialize)]
pub(super) struct PolicyCodeModeArgs {
    #[serde(default)]
    pub(super) steps: Option<Vec<CodeModeStepInput>>,
    #[serde(default)]
    pub(super) script: Option<String>,
    #[serde(default)]
    pub(super) read_only: bool,
    #[serde(default)]
    pub(super) max_steps: Option<usize>,
}

#[derive(Clone, Debug, Serialize)]
pub(super) struct PolicyStepResultRecord {
    pub(super) id: String,
    pub(super) tool: String,
    pub(super) is_error: bool,
    pub(super) duration_ms: u64,
    pub(super) content: String,
}

pub(super) struct PreparedPolicyStep {
    pub(super) id: String,
    pub(super) tool_name: String,
    pub(super) is_concurrency_safe: bool,
    pub(super) args: Value,
    pub(super) on_error: CodeModeOnStepError,
    pub(super) has_dependency: bool,
}

pub(super) enum StepDispatchOutcome {
    Completed(PolicyStepResultRecord),
    PolicyBlocked(PolicyStepResultRecord),
    Fatal(CoreError),
}

pub(super) fn parse_codemode_script(script: &str) -> CoreResult<Vec<CodeModeStepInput>> {
    let mut steps = Vec::new();
    for (idx, raw_line) in script.lines().enumerate() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with('{') {
            let step: CodeModeStepInput = serde_json::from_str(line).map_err(|e| {
                CoreError::tool(
                    "code_mode",
                    format!("invalid JSON step on line {}: {e}", idx + 1),
                )
            })?;
            steps.push(step);
            continue;
        }
        let (tool_name, rest) = match line.split_once(char::is_whitespace) {
            Some((t, r)) => (t.trim(), r.trim()),
            None => (line, ""),
        };
        if tool_name.is_empty() {
            continue;
        }
        let args = if rest.is_empty() {
            json!({})
        } else {
            serde_json::from_str(rest).map_err(|e| {
                CoreError::tool(
                    "code_mode",
                    format!(
                        "invalid JSON args on script line {} for tool '{tool_name}': {e}",
                        idx + 1
                    ),
                )
            })?
        };
        steps.push(CodeModeStepInput {
            id: None,
            tool: tool_name.to_owned(),
            args,
            on_error: CodeModeOnStepError::Abort,
        });
    }
    Ok(steps)
}

fn cm_is_ident_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_' || c == '-'
}

fn cm_string_has_dependency(raw: &str) -> bool {
    let mut cursor = 0usize;
    while let Some(rel) = raw[cursor..].find('$') {
        let pos = cursor + rel;
        let rem = &raw[pos..];
        if let Some(after_prev) = rem.strip_prefix("$prev") {
            if after_prev.starts_with('.') || !after_prev.chars().next().is_some_and(cm_is_ident_char)
            {
                return true;
            }
        } else if rem.starts_with("$steps.") {
            return true;
        }
        cursor = pos + 1;
    }
    false
}

pub(super) fn cm_value_has_dependency(val: &Value) -> bool {
    match val {
        Value::String(s) => cm_string_has_dependency(s),
        Value::Array(arr) => arr.iter().any(cm_value_has_dependency),
        Value::Object(map) => map.values().any(cm_value_has_dependency),
        _ => false,
    }
}

fn cm_scan_ident(s: &str) -> &str {
    let end = s
        .find(|c: char| !cm_is_ident_char(c))
        .unwrap_or(s.len());
    &s[..end]
}

fn cm_resolve_exact_ref(
    token: &str,
    prev: Option<&PolicyStepResultRecord>,
    by_id: &BTreeMap<String, PolicyStepResultRecord>,
) -> CoreResult<Option<Value>> {
    if token == "$prev" || token == "$prev.json" {
        let p = prev.ok_or_else(|| {
            CoreError::tool(
                "code_mode",
                format!("'{token}' referenced before any previous step completed"),
            )
        })?;
        if let Ok(parsed) = serde_json::from_str::<Value>(&p.content) {
            return Ok(Some(parsed));
        }
        return Ok(Some(Value::String(p.content.clone())));
    }
    if token == "$prev.content" {
        let p = prev.ok_or_else(|| {
            CoreError::tool(
                "code_mode",
                "'$prev.content' referenced before any previous step completed",
            )
        })?;
        return Ok(Some(Value::String(p.content.clone())));
    }

    if let Some(rest) = token.strip_prefix("$steps.") {
        if let Some((step_id, field)) = rest.split_once('.') {
            if !step_id.is_empty()
                && step_id.chars().all(cm_is_ident_char)
                && !field.is_empty()
                && field.chars().all(cm_is_ident_char)
            {
                let rec = by_id.get(step_id).ok_or_else(|| {
                    CoreError::tool(
                        "code_mode",
                        format!("unknown step reference '$steps.{step_id}'"),
                    )
                })?;
                return match field {
                    "content" => Ok(Some(Value::String(rec.content.clone()))),
                    "json" => {
                        let v = serde_json::from_str::<Value>(&rec.content)
                            .unwrap_or_else(|_| Value::String(rec.content.clone()));
                        Ok(Some(v))
                    }
                    other => Err(CoreError::tool(
                        "code_mode",
                        format!("unsupported step field '.{other}' in '{token}'"),
                    )),
                };
            }
            return Ok(None);
        }
        if !rest.is_empty() && rest.chars().all(cm_is_ident_char) {
            let rec = by_id.get(rest).ok_or_else(|| {
                CoreError::tool("code_mode", format!("unknown step reference '$steps.{rest}'"))
            })?;
            if let Ok(parsed) = serde_json::from_str::<Value>(&rec.content) {
                return Ok(Some(parsed));
            }
            return Ok(Some(Value::String(rec.content.clone())));
        }
    }

    Ok(None)
}

fn cm_interpolate_string(
    raw: &str,
    prev: Option<&PolicyStepResultRecord>,
    by_id: &BTreeMap<String, PolicyStepResultRecord>,
) -> CoreResult<Value> {
    if let Some(exact) = cm_resolve_exact_ref(raw, prev, by_id)? {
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
                let field = cm_scan_ident(after_dot);
                if !field.is_empty() {
                    if field != "content" && field != "json" {
                        return Err(CoreError::tool(
                            "code_mode",
                            format!("unsupported '$prev' field '.{field}' in '{raw}'"),
                        ));
                    }
                    let after_field = &after_dot[field.len()..];
                    if let Some(extra_dot) = after_field.strip_prefix('.') {
                        let extra = cm_scan_ident(extra_dot);
                        if !extra.is_empty() {
                            return Err(CoreError::tool(
                                "code_mode",
                                format!("unsupported '$prev' field '.{field}.{extra}' in '{raw}'"),
                            ));
                        }
                    }
                    let p = prev.ok_or_else(|| {
                        CoreError::tool(
                            "code_mode",
                            format!("'$prev.{field}' referenced before any previous step completed"),
                        )
                    })?;
                    out.push_str(&p.content);
                    cursor = pos + "$prev.".len() + field.len();
                    continue;
                }
                let p = prev.ok_or_else(|| {
                    CoreError::tool(
                        "code_mode",
                        "'$prev' referenced before any previous step completed",
                    )
                })?;
                out.push_str(&p.content);
                cursor = pos + "$prev".len();
                continue;
            }

            if after_prev.chars().next().is_some_and(cm_is_ident_char) {
                out.push_str("$prev");
                cursor = pos + "$prev".len();
                continue;
            }

            let p = prev.ok_or_else(|| {
                CoreError::tool(
                    "code_mode",
                    "'$prev' referenced before any previous step completed",
                )
            })?;
            out.push_str(&p.content);
            cursor = pos + "$prev".len();
            continue;
        }

        if let Some(after_prefix) = rem.strip_prefix("$steps.") {
            let step_id = cm_scan_ident(after_prefix);
            if step_id.is_empty() {
                return Err(CoreError::tool(
                    "code_mode",
                    format!("malformed '$steps.' reference in '{raw}'"),
                ));
            }
            let after_id = &after_prefix[step_id.len()..];
            let mut token_len = "$steps.".len() + step_id.len();
            if let Some(after_dot) = after_id.strip_prefix('.') {
                let field = cm_scan_ident(after_dot);
                if !field.is_empty() {
                    if field != "content" && field != "json" {
                        return Err(CoreError::tool(
                            "code_mode",
                            format!(
                                "unsupported step field '.{field}' in '$steps.{step_id}.{field}'"
                            ),
                        ));
                    }
                    let after_field = &after_dot[field.len()..];
                    if let Some(extra_dot) = after_field.strip_prefix('.') {
                        let extra = cm_scan_ident(extra_dot);
                        if !extra.is_empty() {
                            return Err(CoreError::tool(
                                "code_mode",
                                format!(
                                    "unsupported step field '.{field}.{extra}' in '$steps.{step_id}.{field}.{extra}'"
                                ),
                            ));
                        }
                    }
                    token_len += 1 + field.len();
                }
            }

            let rec = by_id.get(step_id).ok_or_else(|| {
                CoreError::tool(
                    "code_mode",
                    format!("unknown step reference '$steps.{step_id}'"),
                )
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

pub(super) fn cm_resolve_interpolation(
    val: &Value,
    prev: Option<&PolicyStepResultRecord>,
    by_id: &BTreeMap<String, PolicyStepResultRecord>,
) -> CoreResult<Value> {
    match val {
        Value::String(s) => cm_interpolate_string(s, prev, by_id),
        Value::Array(arr) => {
            let mut out = Vec::with_capacity(arr.len());
            for item in arr {
                out.push(cm_resolve_interpolation(item, prev, by_id)?);
            }
            Ok(Value::Array(out))
        }
        Value::Object(map) => {
            let mut out = serde_json::Map::with_capacity(map.len());
            for (k, v) in map {
                out.insert(k.clone(), cm_resolve_interpolation(v, prev, by_id)?);
            }
            Ok(Value::Object(out))
        }
        other => Ok(other.clone()),
    }
}

pub(super) async fn cm_join_all_borrowed<'a, T>(
    mut futs: Vec<Pin<Box<dyn Future<Output = T> + Send + 'a>>>,
) -> Vec<T> {
    let mut results: Vec<Option<T>> = (0..futs.len()).map(|_| None).collect();
    poll_fn(|cx| {
        let mut all_done = true;
        for (idx, fut) in futs.iter_mut().enumerate() {
            if results[idx].is_none() {
                match fut.as_mut().poll(cx) {
                    Poll::Ready(val) => results[idx] = Some(val),
                    Poll::Pending => all_done = false,
                }
            }
        }
        if all_done {
            Poll::Ready(())
        } else {
            Poll::Pending
        }
    })
    .await;

    results
        .into_iter()
        .map(|item| item.expect("all futures completed"))
        .collect()
}
