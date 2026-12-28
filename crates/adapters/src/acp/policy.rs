use std::path::Path;

use agent_client_protocol::v1::schema::{
    ContentBlock, PermissionOptionKind, RequestPermissionOutcome, RequestPermissionRequest,
    SelectedPermissionOutcome, ToolKind,
};
use globset::GlobSet;

use super::candidates::collect_acp_candidate_paths;
use super::paths::{
    build_high_risk_regexes, build_sensitive_globset, canonicalize_with_nonexistent_tail,
    collect_acp_command_strings, is_acp_env_dump_command, lexical_normalize_path,
    resolve_acp_candidate_path,
};
use super::safety::{
    bb_tool_identity, collect_value_strings, contains_docker_sock, contains_keyword_tokens,
    has_shell_metacharacters, is_safe_permission_request, raw_input_has_command_keys,
    tokenize_alnum_lower, validate_blackboard_request,
};
use super::types::{
    AcpPermissionDecision, AcpPermissionOption, AcpPermissionOptionKind, AcpPermissionPolicy,
    AcpPermissionRequest, AcpWorkspacePolicyConfig,
};

pub(super) fn extract_content_text(block: &ContentBlock) -> String {
    match block {
        ContentBlock::Text(t) => t.text.clone(),
        ContentBlock::ResourceLink(link) => format!("[resource_link: {}]", link.uri),
        ContentBlock::Resource(res) => match &res.resource {
            agent_client_protocol::v1::schema::EmbeddedResourceResource::TextResourceContents(
                txt,
            ) => txt.text.clone(),
            agent_client_protocol::v1::schema::EmbeddedResourceResource::BlobResourceContents(
                blob,
            ) => format!("[blob_resource: {}]", blob.uri),
            _ => "[resource]".to_owned(),
        },
        ContentBlock::Image(img) => format!("[image: {}]", img.mime_type),
        ContentBlock::Audio(aud) => format!("[audio: {}]", aud.mime_type),
        _ => String::new(),
    }
}

pub(super) fn tool_kind_to_str(kind: ToolKind) -> String {
    match kind {
        ToolKind::Read => "read",
        ToolKind::Edit => "edit",
        ToolKind::Delete => "delete",
        ToolKind::Move => "move",
        ToolKind::Search => "search",
        ToolKind::Execute => "execute",
        ToolKind::Think => "think",
        ToolKind::Fetch => "fetch",
        ToolKind::SwitchMode => "switch_mode",
        _ => "other",
    }
    .to_owned()
}

pub(super) fn to_permission_view(req: &RequestPermissionRequest) -> AcpPermissionRequest {
    let options = req
        .options
        .iter()
        .map(|opt| AcpPermissionOption {
            option_id: opt.option_id.to_string(),
            name: opt.name.clone(),
            kind: match opt.kind {
                PermissionOptionKind::AllowOnce => AcpPermissionOptionKind::AllowOnce,
                PermissionOptionKind::AllowAlways => AcpPermissionOptionKind::AllowAlways,
                PermissionOptionKind::RejectOnce => AcpPermissionOptionKind::RejectOnce,
                PermissionOptionKind::RejectAlways => AcpPermissionOptionKind::RejectAlways,
                _ => AcpPermissionOptionKind::Other,
            },
        })
        .collect();

    let tool_kind = req.tool_call.fields.kind.map(tool_kind_to_str);
    let locations = req
        .tool_call
        .fields
        .locations
        .as_ref()
        .map(|locs| locs.iter().map(|loc| loc.path.clone()).collect())
        .unwrap_or_default();

    let meta_tool_name = req
        .tool_call
        .meta
        .as_ref()
        .and_then(|m| {
            m.get("codebuddy.ai/toolName")
                .or_else(|| m.get("toolName"))
                .or_else(|| m.get("tool_name"))
        })
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let raw_inner_tool_name = req
        .tool_call
        .fields
        .raw_input
        .as_ref()
        .and_then(serde_json::Value::as_object)
        .and_then(|m| m.get("toolName").or_else(|| m.get("tool_name")))
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let resolved_tool_name = req
        .tool_call
        .fields
        .name
        .clone()
        .filter(|s| !s.trim().is_empty())
        .or(meta_tool_name)
        .or(raw_inner_tool_name);
    let resolved_title = req
        .tool_call
        .fields
        .title
        .clone()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| resolved_tool_name.clone())
        .unwrap_or_default();

    AcpPermissionRequest {
        session_id: req.session_id.to_string(),
        tool_call_id: req.tool_call.tool_call_id.to_string(),
        title: resolved_title,
        tool_name: resolved_tool_name,
        tool_kind,
        locations,
        raw_input: req.tool_call.fields.raw_input.clone(),
        options,
    }
}

fn path_matches_sensitive_glob(
    raw: &str,
    canon: &Path,
    workspace_root: &Path,
    globset: &GlobSet,
) -> bool {
    let raw_path = Path::new(raw);
    let norm = lexical_normalize_path(raw_path);
    let rel_canon = canon.strip_prefix(workspace_root).ok();
    globset.is_match(raw_path)
        || globset.is_match(&norm)
        || globset.is_match(canon)
        || rel_canon.is_some_and(|rel| globset.is_match(rel))
        || raw_path.file_name().is_some_and(|n| globset.is_match(n))
        || canon.file_name().is_some_and(|n| globset.is_match(n))
}

fn evaluate_workspace_policy(
    cfg: &AcpWorkspacePolicyConfig,
    view: &AcpPermissionRequest,
) -> AcpPermissionDecision {
    let sensitive_globset = match build_sensitive_globset(&cfg.sensitive_globs) {
        Ok(gs) => gs,
        Err(reason) => return AcpPermissionDecision::Deny { reason },
    };
    let high_risk_regexes = match build_high_risk_regexes(&cfg.high_risk_command_patterns) {
        Ok(rs) => rs,
        Err(reason) => return AcpPermissionDecision::Deny { reason },
    };

    if bb_tool_identity(view).is_some() {
        return match validate_blackboard_request(view, &high_risk_regexes) {
            Ok(()) => AcpPermissionDecision::Approve {
                prefer_always: false,
            },
            Err(reason) => AcpPermissionDecision::Deny { reason },
        };
    }

    if contains_docker_sock(view) {
        return AcpPermissionDecision::Deny {
            reason: format!(
                "fail-closed ApproveBlackboardAndWorkspace denied docker.sock access in '{}'",
                view.title
            ),
        };
    }

    if is_acp_env_dump_command(view) {
        return AcpPermissionDecision::Deny {
            reason: format!(
                "fail-closed ApproveBlackboardAndWorkspace denied env-dump command in '{}'",
                view.title
            ),
        };
    }

    let mut check_strings = vec![view.title.clone()];
    if let Some(name) = &view.tool_name {
        check_strings.push(name.clone());
    }
    if let Some(raw) = &view.raw_input {
        collect_value_strings(raw, &mut check_strings);
        collect_acp_command_strings(raw, 0, &mut check_strings);
    }
    for s in &check_strings {
        if high_risk_regexes.iter().any(|re| re.is_match(s)) {
            return AcpPermissionDecision::Deny {
                reason: format!(
                    "fail-closed ApproveBlackboardAndWorkspace denied high-risk command pattern in '{}'",
                    view.title
                ),
            };
        }
    }

    let canon_ws = match canonicalize_with_nonexistent_tail(&cfg.workspace_root) {
        Ok(ws) => ws,
        Err(err) => {
            return AcpPermissionDecision::Deny {
                reason: format!("fail-closed invalid workspace_root: {err}"),
            };
        }
    };

    let mut allowed_roots = vec![canon_ws.clone()];
    for p in &cfg.allowed_paths {
        let joined = if p.is_absolute() {
            p.clone()
        } else {
            cfg.workspace_root.join(p)
        };
        if let Ok(canon) = canonicalize_with_nonexistent_tail(&joined) {
            allowed_roots.push(canon);
        }
    }

    let mut writable_roots = Vec::new();
    for p in &cfg.writable_paths {
        let joined = if p.is_absolute() {
            p.clone()
        } else {
            cfg.workspace_root.join(p)
        };
        if let Ok(canon) = canonicalize_with_nonexistent_tail(&joined) {
            writable_roots.push(canon);
        }
    }

    let candidate_paths = collect_acp_candidate_paths(view, &canon_ws, &sensitive_globset);
    let mut resolved_paths = Vec::with_capacity(candidate_paths.len());
    for raw in &candidate_paths {
        let canon = match resolve_acp_candidate_path(raw, &canon_ws) {
            Ok(c) => c,
            Err(err) => {
                return AcpPermissionDecision::Deny {
                    reason: format!(
                        "fail-closed ApproveBlackboardAndWorkspace could not resolve path '{raw}': {err}"
                    ),
                };
            }
        };
        if path_matches_sensitive_glob(raw, &canon, &canon_ws, &sensitive_globset) {
            return AcpPermissionDecision::Deny {
                reason: format!(
                    "fail-closed ApproveBlackboardAndWorkspace denied sensitive path '{raw}'"
                ),
            };
        }
        if !allowed_roots.iter().any(|root| canon.starts_with(root)) {
            return AcpPermissionDecision::Deny {
                reason: format!(
                    "fail-closed ApproveBlackboardAndWorkspace denied out-of-scope path '{raw}'"
                ),
            };
        }
        resolved_paths.push((raw.clone(), canon));
    }

    let haystack = format!(
        "{} {}",
        view.tool_name.as_deref().unwrap_or(""),
        view.title
    );
    let tokens = tokenize_alnum_lower(&haystack);
    let tok_refs: Vec<&str> = tokens.iter().map(String::as_str).collect();

    let is_exec = view.tool_kind.as_deref() == Some("execute")
        || has_shell_metacharacters(&view.title)
        || view
            .tool_name
            .as_deref()
            .is_some_and(has_shell_metacharacters)
        || raw_input_has_command_keys(view.raw_input.as_ref())
        || ["exec", "bash", "shell", "command", "run", "bash_pty", "zsh", "env", "printenv", "environ"]
            .iter()
            .any(|kw| contains_keyword_tokens(&tok_refs, kw));
    let is_write = matches!(
        view.tool_kind.as_deref(),
        Some("edit" | "delete" | "move")
    ) || [
        "write",
        "edit",
        "delete",
        "remove",
        "rm",
        "patch",
        "apply_patch",
        "hashline_edit",
        "create",
        "mkdir",
        "chmod",
        "chown",
        "mv",
        "cp",
    ]
    .iter()
    .any(|kw| contains_keyword_tokens(&tok_refs, kw));
    let is_read = !is_exec && !is_write && is_safe_permission_request(view);

    if matches!(view.tool_kind.as_deref(), Some("read" | "search"))
        && (raw_input_has_command_keys(view.raw_input.as_ref())
            || has_shell_metacharacters(&view.title)
            || view
                .tool_name
                .as_deref()
                .is_some_and(has_shell_metacharacters))
    {
        return AcpPermissionDecision::Deny {
            reason: format!(
                "fail-closed ApproveBlackboardAndWorkspace denied command/shell payload in read-labeled request '{}'",
                view.title
            ),
        };
    }

    if is_exec {
        if !cfg.allow_workspace_commands || writable_roots.is_empty() {
            return AcpPermissionDecision::Deny {
                reason: format!(
                    "fail-closed ApproveBlackboardAndWorkspace denied command execution '{}'",
                    view.title
                ),
            };
        }
        return AcpPermissionDecision::Approve {
            prefer_always: false,
        };
    }

    if is_write {
        if writable_roots.is_empty() || resolved_paths.is_empty() {
            return AcpPermissionDecision::Deny {
                reason: format!(
                    "fail-closed ApproveBlackboardAndWorkspace denied write without writable target '{}'",
                    view.title
                ),
            };
        }
        if resolved_paths.iter().all(|(_, canon)| {
            canon.starts_with(&canon_ws) && writable_roots.iter().any(|wp| canon.starts_with(wp))
        }) {
            return AcpPermissionDecision::Approve {
                prefer_always: false,
            };
        }
        return AcpPermissionDecision::Deny {
            reason: format!(
                "fail-closed ApproveBlackboardAndWorkspace denied write outside writable_paths '{}'",
                view.title
            ),
        };
    }

    if is_read {
        return AcpPermissionDecision::Approve {
            prefer_always: false,
        };
    }

    AcpPermissionDecision::Deny {
        reason: format!(
            "fail-closed ApproveBlackboardAndWorkspace denied unclassified request '{}'",
            view.title
        ),
    }
}

pub(super) fn resolve_permission_outcome(
    req: &RequestPermissionRequest,
    decision: &AcpPermissionDecision,
) -> (RequestPermissionOutcome, &'static str, Option<String>) {
    match decision {
        AcpPermissionDecision::Approve { prefer_always } => {
            let preferred_order = if *prefer_always {
                [
                    PermissionOptionKind::AllowAlways,
                    PermissionOptionKind::AllowOnce,
                ]
            } else {
                [
                    PermissionOptionKind::AllowOnce,
                    PermissionOptionKind::AllowAlways,
                ]
            };
            let selected = preferred_order.iter().find_map(|kind| {
                req.options
                    .iter()
                    .find(|opt| opt.kind == *kind)
                    .map(|opt| opt.option_id.clone())
            });
            match selected {
                Some(option_id) => (
                    RequestPermissionOutcome::Selected(SelectedPermissionOutcome::new(option_id)),
                    "allow",
                    None,
                ),
                None => (
                    RequestPermissionOutcome::Cancelled,
                    "deny",
                    Some("fail-closed: no allow option offered by agent".to_owned()),
                ),
            }
        }
        AcpPermissionDecision::SelectOption(opt_id) => {
            if let Some(opt) = req
                .options
                .iter()
                .find(|o| o.option_id.0.as_ref() == opt_id.as_str())
            {
                let decision_label = match opt.kind {
                    PermissionOptionKind::AllowOnce | PermissionOptionKind::AllowAlways => "allow",
                    _ => "deny",
                };
                (
                    RequestPermissionOutcome::Selected(SelectedPermissionOutcome::new(
                        opt.option_id.clone(),
                    )),
                    decision_label,
                    None,
                )
            } else {
                (
                    RequestPermissionOutcome::Cancelled,
                    "deny",
                    Some(format!("fail-closed: selected option '{opt_id}' not found")),
                )
            }
        }
        AcpPermissionDecision::Deny { reason } => {
            let reject = [
                PermissionOptionKind::RejectOnce,
                PermissionOptionKind::RejectAlways,
            ]
            .iter()
            .find_map(|kind| {
                req.options
                    .iter()
                    .find(|opt| opt.kind == *kind)
                    .map(|opt| opt.option_id.clone())
            });
            let outcome = match reject {
                Some(option_id) => {
                    RequestPermissionOutcome::Selected(SelectedPermissionOutcome::new(option_id))
                }
                None => RequestPermissionOutcome::Cancelled,
            };
            (outcome, "deny", Some(reason.clone()))
        }
    }
}

pub(super) fn evaluate_sync_policy(
    policy: &AcpPermissionPolicy,
    view: &AcpPermissionRequest,
) -> AcpPermissionDecision {
    match policy {
        AcpPermissionPolicy::ApproveAll => AcpPermissionDecision::Approve {
            prefer_always: false,
        },
        AcpPermissionPolicy::ApproveSafeOnly => {
            if is_safe_permission_request(view) {
                AcpPermissionDecision::Approve {
                    prefer_always: false,
                }
            } else {
                AcpPermissionDecision::Deny {
                    reason: format!(
                        "fail-closed policy ApproveSafeOnly denied '{}'",
                        view.title
                    ),
                }
            }
        }
        AcpPermissionPolicy::ApproveSafeAndBlackboard => {
            if bb_tool_identity(view).is_some() {
                match validate_blackboard_request(view, &[]) {
                    Ok(()) => AcpPermissionDecision::Approve {
                        prefer_always: false,
                    },
                    Err(reason) => AcpPermissionDecision::Deny { reason },
                }
            } else if is_safe_permission_request(view) {
                AcpPermissionDecision::Approve {
                    prefer_always: false,
                }
            } else {
                AcpPermissionDecision::Deny {
                    reason: format!(
                        "fail-closed policy ApproveSafeAndBlackboard denied '{}'",
                        view.title
                    ),
                }
            }
        }
        AcpPermissionPolicy::ApproveBlackboardAndWorkspace(cfg) => {
            evaluate_workspace_policy(cfg, view)
        }
        AcpPermissionPolicy::DenyAll => AcpPermissionDecision::Deny {
            reason: format!("policy DenyAll denied '{}'", view.title),
        },
        AcpPermissionPolicy::Custom(cb) => cb(view),
        AcpPermissionPolicy::AsyncCustom(_) => AcpPermissionDecision::Deny {
            reason: "internal error: async policy routed synchronously".to_owned(),
        },
    }
}

