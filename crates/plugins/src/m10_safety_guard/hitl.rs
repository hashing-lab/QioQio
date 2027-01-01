use std::collections::BTreeSet;

use qioqio_core::{CoreError, CoreResult, HookStage, PluginContext};
use qioqio_sandbox::HARNESS_POLICY_BLOCK_PREFIX;
use qioqio_sandbox::net_proxy_guard::format_harness_policy_block;
use regex::Regex;
use serde_json::Value;

use super::{ApprovalRequest, HitlApprover, PLUGIN_ID};

pub fn default_high_risk_command_patterns() -> Vec<String> {
    [
        r"(?i)\brm\s+-[a-z]*r[a-z]*f\b",
        r"(?i)\brm\s+-[a-z]*f[a-z]*r\b",
        r"(?i)\bgit\s+reset\s+--hard\b",
        r"(?i)\bgit\s+clean\s+-[a-z]*f",
        r"(?i)\bgit\s+push\s+(?:--force|-f)\b",
        r"(?i)\bmkfs(?:\.[a-z0-9]+)?\b",
        r"(?i)\bdd\s+if=",
        r"(?i)\b(?:shred|wipefs|fdisk|parted)\b",
        r"(?i)\bchmod\s+-R\s+777\b",
        r"(?i)\bchown\s+-R\b",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect()
}

pub fn ensure_policy_block_prefix(msg: &str) -> String {
    if msg.starts_with(HARNESS_POLICY_BLOCK_PREFIX) {
        msg.to_owned()
    } else {
        format_harness_policy_block(msg)
    }
}

pub fn is_apply_patch_deletion(args: &Value) -> bool {
    args.get("patch")
        .and_then(Value::as_str)
        .is_some_and(|patch| {
            patch.lines().any(|l| {
                let t = l.trim_start();
                t.starts_with("+++ /dev/null")
                    || t.starts_with("*** Delete File:")
                    || t.starts_with("deleted file mode")
            })
        })
}

fn collect_command_strings(val: &Value, depth: usize, out: &mut Vec<String>) {
    if depth > 12 {
        return;
    }
    match val {
        Value::String(s) if !s.trim().is_empty() => out.push(s.clone()),
        Value::Array(arr) => arr
            .iter()
            .for_each(|v| collect_command_strings(v, depth + 1, out)),
        Value::Object(map) => {
            for (k, v) in map {
                if matches!(
                    k.as_str(),
                    "command" | "cmd" | "script" | "program" | "args" | "arguments" | "keys" | "code"
                ) {
                    collect_command_strings(v, depth + 1, out);
                }
            }
        }
        _ => {}
    }
}

#[allow(clippy::too_many_arguments)]
pub async fn check_denied_and_hitl(
    ctx: &PluginContext,
    tool_name: &str,
    args: &Value,
    require_hitl_for_high_risk: bool,
    require_approval_tools: &BTreeSet<String>,
    require_approval_on_patch_delete: bool,
    denied_regexes: &[Regex],
    high_risk_regexes: &[Regex],
    hitl_regexes: &[Regex],
    hitl: &dyn HitlApprover,
) -> CoreResult<()> {
    check_denied_and_hitl_with_escalation(
        ctx,
        tool_name,
        args,
        require_hitl_for_high_risk,
        false,
        require_approval_tools,
        require_approval_on_patch_delete,
        denied_regexes,
        high_risk_regexes,
        hitl_regexes,
        hitl,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
pub async fn check_denied_and_hitl_with_escalation(
    ctx: &PluginContext,
    tool_name: &str,
    args: &Value,
    require_hitl_for_high_risk: bool,
    escalate_denied_to_hitl: bool,
    require_approval_tools: &BTreeSet<String>,
    require_approval_on_patch_delete: bool,
    denied_regexes: &[Regex],
    high_risk_regexes: &[Regex],
    hitl_regexes: &[Regex],
    hitl: &dyn HitlApprover,
) -> CoreResult<()> {
    let mut cmds = Vec::new();
    if !denied_regexes.is_empty()
        || (require_hitl_for_high_risk && (!high_risk_regexes.is_empty() || !hitl_regexes.is_empty()))
    {
        collect_command_strings(args, 0, &mut cmds);
    }
    let matched_denied = !denied_regexes.is_empty()
        && cmds
            .iter()
            .any(|c| denied_regexes.iter().any(|re| re.is_match(c)));
    if matched_denied {
        if escalate_denied_to_hitl {
            let resp = hitl
                .request_approval(ApprovalRequest {
                    session_id: ctx.session_id.clone(),
                    agent_id: ctx.agent_id.clone(),
                    tool_name: tool_name.to_owned(),
                    arguments: args.clone(),
                    reason: format!(
                        "High-risk action: command in tool '{tool_name}' matched denied_commands policy — confirm before running"
                    ),
                })
                .await?;
            if !resp.approved {
                let detail = resp
                    .note
                    .unwrap_or_else(|| format!("HITL denied command in tool '{tool_name}'"));
                return Err(CoreError::HookBlocked {
                    stage: HookStage::WrapToolCall,
                    plugin_id: PLUGIN_ID.to_owned(),
                    reason: ensure_policy_block_prefix(&detail),
                });
            }
            return Ok(());
        }
        return Err(CoreError::SafetyViolation(format_harness_policy_block(
            &format!("command in tool '{tool_name}' matched denied_commands policy"),
        )));
    }
    if !require_hitl_for_high_risk {
        return Ok(());
    }

    let matched_high_risk = cmds
            .iter()
            .any(|c| high_risk_regexes.iter().any(|re| re.is_match(c)))
        || (require_approval_on_patch_delete
            && tool_name == "apply_patch"
            && is_apply_patch_deletion(args));
    let matched_standard_hitl = cmds
        .iter()
        .any(|c| hitl_regexes.iter().any(|re| re.is_match(c)));
    if matched_high_risk || matched_standard_hitl || require_approval_tools.contains(tool_name) {
        let resp = hitl
            .request_approval(ApprovalRequest {
                session_id: ctx.session_id.clone(),
                agent_id: ctx.agent_id.clone(),
                tool_name: tool_name.to_owned(),
                arguments: args.clone(),
                reason: if matched_high_risk {
                    format!("High-risk action in tool '{tool_name}' requires HITL approval")
                } else {
                    format!("tool '{tool_name}' requires HITL approval")
                },
            })
            .await?;
        if !resp.approved {
            let detail = resp
                .note
                .unwrap_or_else(|| format!("HITL denied tool '{tool_name}'"));
            return Err(CoreError::HookBlocked {
                stage: HookStage::WrapToolCall,
                plugin_id: PLUGIN_ID.to_owned(),
                reason: ensure_policy_block_prefix(&detail),
            });
        }
    }
    Ok(())
}
