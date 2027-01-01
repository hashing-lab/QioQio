use std::collections::HashMap;

use qioqio_core::{CoreResult, EventPayload, PluginContext, StopContext, ToolCallId};
use serde_json::Value;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VerificationEvidence {
    pub label: String,
    pub passed: bool,
    pub detail: String,
}

pub fn claims_verification_pass(text: &str) -> bool {
    const PASS_PHRASES: &[&str] = &[
        "all tests pass",
        "all tests passed",
        "tests pass",
        "tests passed",
        "test suite passed",
        "test suite passes",
        "tests are passing",
        "all unit tests pass",
        "all unit tests passed",
        "cargo test passed",
        "pytest passed",
        "jest passed",
        "vitest passed",
        "forge test passed",
        "go test passed",
        "all checks passed",
        "all checks pass",
        "checks passed",
        "build and tests passed",
        "verification passed",
        "verification succeeded",
        "verified that all tests",
        "测试已通过",
        "测试通过",
        "测试全部通过",
        "全部测试通过",
        "验证通过",
        "所有检查通过",
    ];

    const NEGATION_MARKERS: &[&str] = &[
        "fail",
        "failing",
        "failed",
        "did not pass",
        "didn't pass",
        "not pass",
        "not passed",
        "unable to",
        "cannot ",
        "can't ",
        "couldn't",
        "could not",
        "not run",
        "not executed",
        "unverified",
        "skipped",
        "未通过",
        "没有通过",
        "不通过",
        "失败",
        "无法",
        "没有运行",
    ];

    let normalized = text.to_ascii_lowercase();
    for clause in normalized.split(['.', '!', '?', '\n', ';', '。', '！', '？', '；']) {
        let trimmed = clause.trim();
        if trimmed.is_empty() {
            continue;
        }
        let has_pass = PASS_PHRASES.iter().any(|p| trimmed.contains(p));
        if has_pass && !NEGATION_MARKERS.iter().any(|n| trimmed.contains(n)) {
            return true;
        }
    }
    false
}

pub fn is_verification_command(cmd: &str) -> bool {
    let lower = cmd.to_ascii_lowercase();
    const VERIF_CMDS: &[&str] = &[
        "cargo test",
        "cargo check",
        "cargo clippy",
        "pytest",
        "py.test",
        "python -m unittest",
        "python3 -m unittest",
        "jest",
        "vitest",
        "npm test",
        "npm run test",
        "pnpm test",
        "yarn test",
        "bun test",
        "forge test",
        "go test",
        "mvn test",
        "gradle test",
        "rspec",
        "phpunit",
        "ctest",
        "dotnet test",
    ];
    VERIF_CMDS.iter().any(|pat| lower.contains(pat))
}

fn code_mode_invokes_verification(args: &Value) -> bool {
    if let Some(steps) = args.get("steps").and_then(Value::as_array) {
        for step in steps {
            let tool = step.get("tool").and_then(Value::as_str).unwrap_or("");
            if tool == "deterministic_verify" {
                return true;
            }
            if matches!(tool, "bash_pty" | "mux_session")
                && let Some(cmd) = step
                    .get("args")
                    .and_then(|a| a.get("command"))
                    .and_then(Value::as_str)
                && is_verification_command(cmd)
            {
                return true;
            }
        }
    }
    if let Some(script) = args.get("script").and_then(Value::as_str)
        && (script.contains("deterministic_verify") || is_verification_command(script))
    {
        return true;
    }
    false
}

fn evaluate_code_mode_verification(
    output: &qioqio_core::ToolOutput,
    require_non_empty_output: bool,
) -> VerificationEvidence {
    let trimmed = output.content.trim();
    if output.is_error {
        return VerificationEvidence {
            label: "code_mode".to_owned(),
            passed: false,
            detail: "code_mode verification execution returned is_error=true".to_owned(),
        };
    }
    if require_non_empty_output && trimmed.is_empty() {
        return VerificationEvidence {
            label: "code_mode".to_owned(),
            passed: false,
            detail: "code_mode verification produced empty output".to_owned(),
        };
    }
    if let Ok(Value::Object(map)) = serde_json::from_str::<Value>(trimmed)
        && let Some(Value::Array(results)) = map.get("results")
    {
        for step_res in results {
            let step_tool = step_res.get("tool").and_then(Value::as_str).unwrap_or("");
            if matches!(step_tool, "bash_pty" | "mux_session" | "deterministic_verify") {
                let step_err = step_res
                    .get("is_error")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let step_empty = step_res
                    .get("output_preview")
                    .and_then(Value::as_str)
                    .is_some_and(|s| s.trim().is_empty());
                if step_err {
                    return VerificationEvidence {
                        label: format!("code_mode:{step_tool}"),
                        passed: false,
                        detail: format!("step '{step_tool}' reported is_error=true"),
                    };
                }
                if require_non_empty_output && step_empty {
                    return VerificationEvidence {
                        label: format!("code_mode:{step_tool}"),
                        passed: false,
                        detail: format!("step '{step_tool}' produced empty output"),
                    };
                }
            }
        }
    }
    VerificationEvidence {
        label: "code_mode".to_owned(),
        passed: true,
        detail: "code_mode verification step succeeded".to_owned(),
    }
}

pub async fn audit_stop_lineage(
    ctx: &PluginContext,
    stop_ctx: &StopContext,
    require_non_empty_output: bool,
) -> CoreResult<Option<String>> {
    let Some(last_resp) = &stop_ctx.last_response else {
        return Ok(None);
    };
    if !claims_verification_pass(last_resp) {
        return Ok(None);
    }

    let head_id = match &stop_ctx.last_head_event_id {
        Some(id) => Some(id.clone()),
        None => ctx.event_log.head().await?,
    };
    let Some(head_id) = head_id else {
        return Ok(Some(
            "response claims verification/tests passed, but no verification command was executed in the event log".to_owned(),
        ));
    };

    let lineage = ctx.event_log.lineage(&head_id).await?;
    let mut tool_calls: HashMap<ToolCallId, Value> = HashMap::new();
    let mut latest_verif: Option<VerificationEvidence> = None;

    for env in &lineage {
        match &env.payload {
            EventPayload::ToolCall {
                call_id, arguments, ..
            } => {
                tool_calls.insert(call_id.clone(), arguments.clone());
            }
            EventPayload::ToolResult {
                call_id,
                tool_name,
                output,
                ..
            } => {
                let args = tool_calls.get(call_id);
                if matches!(tool_name.as_str(), "bash_pty" | "mux_session") {
                    let cmd = args
                        .and_then(|a| a.get("command"))
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    if is_verification_command(cmd) {
                        let exit_code = output.metadata.get("exit_code").and_then(Value::as_i64);
                        let timed_out = output
                            .metadata
                            .get("timed_out")
                            .and_then(Value::as_bool)
                            .unwrap_or(false);
                        let non_empty = !output.content.trim().is_empty();
                        let exit_ok = exit_code.is_none_or(|c| c == 0);
                        let passed = !output.is_error
                            && !timed_out
                            && exit_ok
                            && (!require_non_empty_output || non_empty);
                        let detail = if timed_out {
                            format!("command '{cmd}' timed out")
                        } else if !exit_ok {
                            format!(
                                "command '{cmd}' exited with code {}",
                                exit_code.unwrap_or(-1)
                            )
                        } else if output.is_error {
                            format!("command '{cmd}' returned is_error=true")
                        } else if require_non_empty_output && !non_empty {
                            format!("command '{cmd}' produced empty output")
                        } else {
                            format!("command '{cmd}' passed with exit code 0")
                        };
                        latest_verif = Some(VerificationEvidence {
                            label: tool_name.clone(),
                            passed,
                            detail,
                        });
                    }
                } else if matches!(tool_name.as_str(), "code_mode" | "code_mode_batch") {
                    if args.is_some_and(code_mode_invokes_verification) {
                        latest_verif = Some(evaluate_code_mode_verification(
                            output,
                            require_non_empty_output,
                        ));
                    }
                } else if tool_name == "deterministic_verify" {
                    let non_empty = !output.content.trim().is_empty();
                    let passed = !output.is_error && (!require_non_empty_output || non_empty);
                    let detail = if output.is_error {
                        "deterministic_verify returned is_error=true".to_owned()
                    } else if require_non_empty_output && !non_empty {
                        "deterministic_verify produced empty output".to_owned()
                    } else {
                        "deterministic_verify passed".to_owned()
                    };
                    latest_verif = Some(VerificationEvidence {
                        label: tool_name.clone(),
                        passed,
                        detail,
                    });
                }
            }
            EventPayload::VerificationResult {
                verifier,
                passed,
                summary,
                ..
            } => {
                if verifier == "m08_clean_critic" || verifier.contains("clean_critic") {
                    continue;
                }
                let non_empty = !summary.trim().is_empty();
                let ok = *passed && (!require_non_empty_output || non_empty);
                latest_verif = Some(VerificationEvidence {
                    label: verifier.clone(),
                    passed: ok,
                    detail: if ok {
                        summary.clone()
                    } else if summary.trim().is_empty() {
                        format!("verifier '{verifier}' produced empty summary")
                    } else {
                        summary.clone()
                    },
                });
            }
            _ => {}
        }
    }

    match latest_verif {
        None => Ok(Some(
            "response claims verification/tests passed, but no verification command was executed in the event lineage".to_owned(),
        )),
        Some(ev) if !ev.passed => Ok(Some(format!(
            "response claims verification/tests passed, but latest verification ({}) failed: {}",
            ev.label, ev.detail
        ))),
        Some(_) => Ok(None),
    }
}
