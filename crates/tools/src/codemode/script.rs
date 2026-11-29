use serde::Deserialize;
use serde_json::{Value, json};

use crate::error::{ToolError, ToolsResult};

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum OnStepError {
    #[default]
    Abort,
    Continue,
}

#[derive(Clone, Debug, Deserialize)]
pub(crate) struct StepInput {
    #[serde(default)]
    pub(crate) id: Option<String>,
    pub(crate) tool: String,
    #[serde(default)]
    pub(crate) args: Value,
    #[serde(default)]
    pub(crate) on_error: OnStepError,
}

pub(crate) fn parse_script(script: &str) -> ToolsResult<Vec<StepInput>> {
    let mut steps = Vec::new();
    for (idx, raw_line) in script.lines().enumerate() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with('{') {
            let step: StepInput =
                serde_json::from_str(line).map_err(|e| ToolError::InvalidInput {
                    tool: "code_mode".to_owned(),
                    message: format!("invalid JSON step on line {}: {e}", idx + 1),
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
            serde_json::from_str(rest).map_err(|e| ToolError::InvalidInput {
                tool: "code_mode".to_owned(),
                message: format!(
                    "invalid JSON args on script line {} for tool '{tool_name}': {e}",
                    idx + 1
                ),
            })?
        };
        steps.push(StepInput {
            id: None,
            tool: tool_name.to_owned(),
            args,
            on_error: OnStepError::Abort,
        });
    }
    Ok(steps)
}
