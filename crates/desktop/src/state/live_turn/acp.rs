use super::*;

/// Optional per-model metadata advertised by ACP agents (for example CodeBuddy's
/// `models.availableModels[]._meta` carrying context window tiers & supported reasoning efforts).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AcpChoiceMeta {
    pub default_context_window: Option<u64>,
    pub max_input_tokens: Option<u64>,
    pub context_window_options: Vec<(String, String)>,
    pub effort_options: Vec<String>,
}

/// One selectable value returned by an ACP agent's `session/new` `configOptions`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AcpConfigChoice {
    pub value: String,
    pub label: String,
    pub group: Option<String>,
    pub description: Option<String>,
    pub meta: Option<AcpChoiceMeta>,
}

/// Sanitized dynamic config option advertised by an ACP agent (e.g. `model`, `thought_level`, `mode`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AcpDynamicConfigOption {
    pub id: String,
    pub name: String,
    pub category: Option<String>,
    pub current_value: Option<String>,
    pub choices: Vec<AcpConfigChoice>,
}

fn parse_acp_choice_meta(item: &Value) -> Option<AcpChoiceMeta> {
    let meta = item.get("_meta").and_then(Value::as_object)?;
    let parse_u64 = |v: &Value| {
        v.as_u64()
            .or_else(|| v.as_str().and_then(|s| s.trim().parse::<u64>().ok()))
            .filter(|n| *n > 0)
    };
    let default_context_window = meta.get("defaultContextWindow").and_then(parse_u64);
    let max_input_tokens = meta.get("maxInputTokens").and_then(parse_u64);
    let context_window_options = meta
        .get("contextWindowOptions")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|opt| {
                    let val = opt
                        .get("value")
                        .and_then(|v| {
                            v.as_str()
                                .map(str::to_owned)
                                .or_else(|| v.as_u64().map(|n| n.to_string()))
                        })
                        .filter(|s| !s.is_empty())?;
                    let name = opt
                        .get("name")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .unwrap_or(&val)
                        .to_owned();
                    Some((val, name))
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let effort_options = meta
        .get("effortOptions")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|v| {
                    v.as_str()
                        .or_else(|| v.get("value").and_then(Value::as_str))
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned)
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    if default_context_window.is_none()
        && max_input_tokens.is_none()
        && context_window_options.is_empty()
        && effort_options.is_empty()
    {
        None
    } else {
        Some(AcpChoiceMeta {
            default_context_window,
            max_input_tokens,
            context_window_options,
            effort_options,
        })
    }
}

/// Parses sanitized `sessionConfigOptionDetails` (or raw `configOptions`, with fallback to
/// `models.availableModels`) from an ACP `session/new` capability snapshot.
#[must_use]
pub fn parse_acp_config_options(caps: &Value) -> Vec<AcpDynamicConfigOption> {
    let mut out = Vec::new();
    if let Some(arr) = caps
        .get("sessionConfigOptionDetails")
        .or_else(|| caps.get("configOptions"))
        .and_then(Value::as_array)
    {
        for item in arr {
            let Some(id) = item
                .get("id")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            else {
                continue;
            };
            let name = item
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or(id)
                .to_owned();
            let category = item
                .get("category")
                .and_then(Value::as_str)
                .map(str::to_owned);
            let current_value = item.get("currentValue").and_then(|v| match v {
                Value::String(s) => Some(s.clone()),
                Value::Bool(b) => Some(b.to_string()),
                Value::Number(n) => Some(n.to_string()),
                _ => None,
            });
            let mut choices = Vec::new();
            if let Some(opts) = item.get("options").and_then(Value::as_array) {
                for opt in opts {
                    if let Some(group_opts) = opt.get("options").and_then(Value::as_array) {
                        let group = opt
                            .get("name")
                            .or_else(|| opt.get("group"))
                            .and_then(Value::as_str)
                            .map(str::to_owned);
                        for sub in group_opts {
                            if let Some(val) = sub.get("value").and_then(Value::as_str) {
                                choices.push(AcpConfigChoice {
                                    value: val.to_owned(),
                                    label: sub
                                        .get("name")
                                        .and_then(Value::as_str)
                                        .unwrap_or(val)
                                        .to_owned(),
                                    group: group.clone(),
                                    description: sub
                                        .get("description")
                                        .and_then(Value::as_str)
                                        .map(str::to_owned),
                                    meta: parse_acp_choice_meta(sub),
                                });
                            }
                        }
                    } else if let Some(val) = opt.get("value").and_then(Value::as_str) {
                        choices.push(AcpConfigChoice {
                            value: val.to_owned(),
                            label: opt
                                .get("name")
                                .and_then(Value::as_str)
                                .unwrap_or(val)
                                .to_owned(),
                            group: opt
                                .get("group")
                                .and_then(Value::as_str)
                                .map(str::to_owned),
                            description: opt
                                .get("description")
                                .and_then(Value::as_str)
                                .map(str::to_owned),
                            meta: parse_acp_choice_meta(opt),
                        });
                    }
                }
            }
            out.push(AcpDynamicConfigOption {
                id: id.to_owned(),
                name,
                category,
                current_value,
                choices,
            });
        }
    }

    // Parse `models.availableModels` either to enrich an existing `configOptions[id=model]`
    // with per-model `_meta` (context windows / effort options) or as a fallback model list.
    if let Some(models_obj) = caps.get("models")
        && let Some(avail) = models_obj
            .get("availableModels")
            .and_then(Value::as_array)
    {
        let current_value = models_obj
            .get("currentModelId")
            .and_then(Value::as_str)
            .map(str::to_owned);
        let mut parsed_models = Vec::new();
        for item in avail {
            if let Some(val) = item
                .get("modelId")
                .or_else(|| item.get("id"))
                .or_else(|| item.get("value"))
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            {
                let label = item
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or(val)
                    .to_owned();
                let description = item
                    .get("description")
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                parsed_models.push(AcpConfigChoice {
                    value: val.to_owned(),
                    label,
                    group: None,
                    description,
                    meta: parse_acp_choice_meta(item),
                });
            }
        }
        if let Some(existing) = out.iter_mut().find(|o| {
            (o.category
                .as_deref()
                .is_some_and(|c| c.eq_ignore_ascii_case("model"))
                || o.id.eq_ignore_ascii_case("model"))
                && !o.choices.is_empty()
        }) {
            for choice in &mut existing.choices {
                if choice.meta.is_none()
                    && let Some(found) = parsed_models
                        .iter()
                        .find(|m| m.value.eq_ignore_ascii_case(&choice.value))
                {
                    choice.meta = found.meta.clone();
                }
            }
        } else if !parsed_models.is_empty() {
            out.push(AcpDynamicConfigOption {
                id: "model".to_owned(),
                name: "Model".to_owned(),
                category: Some("model".to_owned()),
                current_value,
                choices: parsed_models,
            });
        }
    }
    out
}

/// Resolves the command + args to launch an ACP backend for a lightweight `session/new` probe.
fn acp_probe_command(backend: AgentBackend) -> Result<(PathBuf, Vec<String>, u64), String> {
    match backend {
        AgentBackend::Native => Err("Native backend does not use ACP probing".to_owned()),
        AgentBackend::AcpClaudeCode => {
            if let Some(bin) = find_tool_binary("claude-agent-acp") {
                Ok((bin, Vec::new(), 12))
            } else if let Some(npx) = find_tool_binary("npx") {
                Ok((
                    npx,
                    vec![
                        "-y".to_owned(),
                        "@agentclientprotocol/claude-agent-acp".to_owned(),
                    ],
                    20,
                ))
            } else {
                Err("claude-agent-acp not found (install via npm or ensure npx is on PATH)".to_owned())
            }
        }
        AgentBackend::AcpCodex => {
            if let Some(bin) = find_tool_binary("codex-acp") {
                Ok((bin, Vec::new(), 12))
            } else if let Some(npx) = find_tool_binary("npx") {
                Ok((
                    npx,
                    vec![
                        "-y".to_owned(),
                        "@agentclientprotocol/codex-acp".to_owned(),
                    ],
                    20,
                ))
            } else {
                Err("codex-acp not found (install via npm or ensure npx is on PATH)".to_owned())
            }
        }
        AgentBackend::AcpAntigravity => {
            let bin = find_tool_binary("agy")
                .ok_or_else(|| "agy CLI not found on PATH".to_owned())?;
            Ok((bin, vec!["acp".to_owned()], 12))
        }
        AgentBackend::AcpZcode => {
            let bin = find_tool_binary("zcode-acp-server")
                .ok_or_else(|| "zcode-acp-server not found on PATH".to_owned())?;
            Ok((bin, Vec::new(), 12))
        }
        AgentBackend::AcpCodeBuddy => {
            let bin = find_tool_binary("codebuddy")
                .ok_or_else(|| "codebuddy CLI not found on PATH".to_owned())?;
            Ok((bin, vec!["--acp".to_owned()], 12))
        }
        AgentBackend::AcpPi => {
            let bin = find_tool_binary("pi-acp")
                .ok_or_else(|| "pi-acp not found on PATH".to_owned())?;
            Ok((bin, Vec::new(), 12))
        }
    }
}

/// Performs a real, lightweight ACP v1 `initialize` + `session/new` handshake over stdio
/// to discover the live models & config options currently offered by `backend`.
/// Terminates the adapter child immediately after receiving the `session/new` response.
pub async fn probe_acp_backend_config_options(
    backend: AgentBackend,
    workdir: &Path,
) -> Result<Vec<AcpDynamicConfigOption>, String> {
    let (bin, args, timeout_secs) = acp_probe_command(backend)?;
    let mut cmd = Command::new(&bin);
    cmd.args(&args)
        .env("PATH", enriched_gui_path())
        .current_dir(workdir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    process::configure_process_group_tokio(&mut cmd);
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("failed spawning {} for ACP model probe: {e}", bin.display()))?;
    let mut pgid_guard = process::ProcessGroupGuard::new(child.id());

    let mut stdin = child
        .stdin
        .take()
        .ok_or_else(|| "ACP probe child missing stdin".to_owned())?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| "ACP probe child missing stdout".to_owned())?;
    let mut reader = BufReader::new(stdout).lines();

    let cwd_str = workdir.to_string_lossy().to_string();
    let probe_fut = async move {
        let init_req = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": 1,
                "clientCapabilities": {},
                "clientInfo": { "name": "qioqio-desktop", "version": env!("CARGO_PKG_VERSION") }
            }
        });
        let mut init_line = serde_json::to_string(&init_req).map_err(|e| e.to_string())?;
        init_line.push('\n');
        stdin
            .write_all(init_line.as_bytes())
            .await
            .map_err(|e| format!("failed writing ACP initialize: {e}"))?;
        stdin
            .flush()
            .await
            .map_err(|e| format!("failed flushing ACP initialize: {e}"))?;

        let mut init_ok = false;
        while let Ok(Some(line)) = reader.next_line().await {
            let trimmed = line.trim();
            if trimmed.is_empty() || !trimmed.starts_with('{') {
                continue;
            }
            let Ok(msg) = serde_json::from_str::<Value>(trimmed) else {
                continue;
            };
            if msg.get("id").and_then(Value::as_i64) == Some(1) {
                if let Some(err) = msg.get("error") {
                    return Err(format!("ACP initialize failed: {err}"));
                }
                init_ok = true;
                break;
            }
        }
        if !init_ok {
            return Err("ACP adapter closed before initialize response".to_owned());
        }

        let new_req = json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "session/new",
            "params": {
                "cwd": cwd_str,
                "mcpServers": []
            }
        });
        let mut new_line = serde_json::to_string(&new_req).map_err(|e| e.to_string())?;
        new_line.push('\n');
        stdin
            .write_all(new_line.as_bytes())
            .await
            .map_err(|e| format!("failed writing ACP session/new: {e}"))?;
        stdin
            .flush()
            .await
            .map_err(|e| format!("failed flushing ACP session/new: {e}"))?;

        while let Ok(Some(line)) = reader.next_line().await {
            let trimmed = line.trim();
            if trimmed.is_empty() || !trimmed.starts_with('{') {
                continue;
            }
            let Ok(msg) = serde_json::from_str::<Value>(trimmed) else {
                continue;
            };
            if msg.get("id").and_then(Value::as_i64) == Some(2) {
                if let Some(err) = msg.get("error") {
                    return Err(format!("ACP session/new failed: {err}"));
                }
                let result = msg.get("result").cloned().unwrap_or(Value::Null);
                return Ok(parse_acp_config_options(&result));
            }
        }
        Err("ACP adapter closed before session/new response".to_owned())
    };

    let res = match tokio::time::timeout(Duration::from_secs(timeout_secs), probe_fut).await {
        Ok(inner) => inner,
        Err(_) => Err(format!(
            "timed out after {timeout_secs}s probing {} ACP models",
            backend.display_name()
        )),
    };
    pgid_guard.kill_now();
    let _ = child.start_kill();
    let _ = tokio::time::timeout(Duration::from_millis(300), child.wait()).await;
    pgid_guard.disarm();
    res
}
