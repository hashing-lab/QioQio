use std::path::Path;
use std::sync::Arc;

use qioqio_adapters::{
    AcpPermissionDecision, AcpPermissionRequest, is_safe_permission_request,
};
use qioqio_core::{AgentId, SessionId};
use qioqio_plugins::m10_safety_guard::{ApprovalRequest, HitlApprover};
use serde_json::{Value, json};

use crate::policy::{extract_patch_target_paths, policy_path_within_writable};
use super::acp_guard::{AcpGuardCheckError, AcpPolicyGuard};
use super::acp_scan::acp_collect_structured_paths;

impl AcpPolicyGuard {
    fn collect_recursive_patch_paths(
        val: &Value,
        tool_is_patch: bool,
        depth: usize,
        out: &mut Vec<String>,
    ) {
        if depth > 32 {
            return;
        }
        match val {
            Value::Array(arr) => {
                for item in arr {
                    Self::collect_recursive_patch_paths(item, tool_is_patch, depth + 1, out);
                }
            }
            Value::Object(map) => {
                for (k, v) in map {
                    let norm = Self::normalize_json_key(k);
                    if (matches!(norm.as_str(), "patch" | "diff")
                        || (tool_is_patch && norm == "content"))
                        && let Some(patch_str) = v.as_str()
                    {
                        out.extend(extract_patch_target_paths(patch_str, 1));
                    } else {
                        Self::collect_recursive_patch_paths(v, tool_is_patch, depth + 1, out);
                    }
                }
            }
            _ => {}
        }
    }

    fn collect_acp_supplemental_paths(
        &self,
        val: &Value,
        _tool_name: &str,
        depth: usize,
        key_ctx: &str,
        out: &mut Vec<String>,
    ) {
        if depth > 32 {
            out.push("..".to_owned());
            return;
        }
        match val {
            Value::String(s) => {
                let trimmed = s.trim();
                if trimmed.is_empty() {
                    return;
                }
                match key_ctx {
                    "uri" => {
                        let embedded = Self::extract_embedded_file_uris(trimmed);
                        if !embedded.is_empty() {
                            out.extend(embedded);
                        } else if Self::is_file_uri_str(trimmed) || !trimmed.contains("://") {
                            out.push(trimmed.to_owned());
                        }
                    }
                    "expanded_path" => {
                        out.push(trimmed.to_owned());
                        out.extend(Self::extract_embedded_file_uris(trimmed));
                    }
                    "url" => {
                        out.extend(Self::extract_embedded_file_uris(trimmed));
                        let p = Path::new(trimmed);
                        if Self::is_file_uri_str(trimmed)
                            || trimmed.contains("..")
                            || trimmed.starts_with('/')
                            || trimmed.starts_with("~/")
                            || trimmed.starts_with("./")
                            || trimmed.starts_with(".\\")
                            || self.sensitive_globset.is_match(p)
                            || self
                                .sensitive_globset
                                .is_match(p.file_name().unwrap_or_default())
                            || Self::relative_path_hits_symlink(&self.effective_root, trimmed)
                        {
                            out.push(trimmed.to_owned());
                        }
                    }
                    "command" => {
                        for tok in trimmed.split_whitespace() {
                            out.extend(Self::extract_embedded_file_uris(tok));
                            if Self::is_file_uri_str(tok)
                                || Self::relative_path_hits_symlink(&self.effective_root, tok)
                            {
                                out.push(tok.to_owned());
                                continue;
                            }
                            if let Some((lhs, rhs)) = tok.split_once('=')
                                && !lhs.contains(['/', '\\', '?', '#'])
                            {
                                let rhs_trim = rhs.trim();
                                if Self::is_file_uri_str(rhs_trim)
                                    || Self::relative_path_hits_symlink(
                                        &self.effective_root,
                                        rhs_trim,
                                    )
                                {
                                    out.push(rhs_trim.to_owned());
                                }
                            }
                        }
                    }
                    "prose" => {}
                    _ => {
                        out.extend(Self::extract_embedded_file_uris(trimmed));
                        if Self::is_file_uri_str(trimmed) {
                            out.push(trimmed.to_owned());
                        } else if let Some((lhs, rhs)) = trimmed.split_once('=')
                            && !lhs.contains(['/', '\\', '?', '#'])
                        {
                            let rhs_trim = rhs.trim();
                            let p = Path::new(rhs_trim);
                            if Self::is_file_uri_str(rhs_trim)
                                || Self::relative_path_hits_symlink(
                                    &self.effective_root,
                                    rhs_trim,
                                )
                                || self.sensitive_globset.is_match(p)
                                || self
                                    .sensitive_globset
                                    .is_match(p.file_name().unwrap_or_default())
                            {
                                out.push(rhs_trim.to_owned());
                            }
                        } else if !trimmed.contains("://")
                            && Self::relative_path_hits_symlink(&self.effective_root, trimmed)
                        {
                            out.push(trimmed.to_owned());
                        }
                    }
                }
            }
            Value::Array(arr) => {
                let elem_ctx = match key_ctx {
                    "root" => "other",
                    other => other,
                };
                for item in arr {
                    self.collect_acp_supplemental_paths(item, _tool_name, depth + 1, elem_ctx, out);
                }
            }
            Value::Object(map) => {
                let mut cmd_strings = Vec::new();
                Self::collect_command_strings(val, depth, &mut cmd_strings);
                for cmd_str in cmd_strings {
                    Self::push_filtered_paths(
                        acp_collect_structured_paths(&json!({ "command": cmd_str })),
                        out,
                    );
                }
                for (k, v) in map {
                    let norm = Self::normalize_json_key(k);
                    let child_ctx = if Self::is_acp_command_key(&norm) {
                        "command"
                    } else if matches!(norm.as_str(), "uri" | "uris") {
                        "uri"
                    } else if matches!(norm.as_str(), "url" | "urls") {
                        "url"
                    } else if Self::is_acp_expanded_path_key(&norm) {
                        "expanded_path"
                    } else if Self::is_acp_prose_or_meta_key(&norm) {
                        "prose"
                    } else {
                        "other"
                    };
                    self.collect_acp_supplemental_paths(v, _tool_name, depth + 1, child_ctx, out);
                }
            }
            _ => {}
        }
    }

    /// Returns true when a non-command `view.title` path token (e.g. Antigravity's display label
    /// `File ../../data/git/repo/AUDIT_REPORT.md` computed relative to `$HOME`) is merely a
    /// parent-relative display alias for a path already present in `locations` or `raw_input`.
    fn is_redundant_relative_title_alias(
        &self,
        cand: &str,
        structured_canons: &[std::path::PathBuf],
    ) -> bool {
        let mut rest = cand.trim();
        let mut stripped_parent = false;
        while let Some(after) = rest.strip_prefix("../").or_else(|| rest.strip_prefix("..\\")) {
            stripped_parent = true;
            rest = after;
        }
        if !stripped_parent || rest.is_empty() || rest.contains("..") {
            return false;
        }
        let abs_candidate = format!("/{rest}");
        if self
            .resolve_candidate_path(&abs_candidate)
            .is_ok_and(|canon| structured_canons.iter().any(|known| known == &canon))
        {
            return true;
        }
        // Also match sibling-relative display paths (e.g. `../repo/sub/file.md`) when `rest`
        // has at least two path components and matches the exact trailing components of a
        // canonicalized structured path already present in `locations` / `raw_input`.
        let suffix = Path::new(rest);
        suffix.components().count() >= 2
            && structured_canons.iter().any(|known| known.ends_with(suffix))
    }

    pub(super) fn extract_candidate_paths(
        &self,
        view: &AcpPermissionRequest,
        is_cmd: bool,
        is_bb: bool,
    ) -> Vec<String> {
        let mut out = Vec::new();
        for loc in &view.locations {
            let s = loc.to_string_lossy().trim().to_owned();
            if !s.is_empty() {
                out.extend(Self::extract_embedded_file_uris(&s));
                out.push(s);
            }
        }
        if is_bb {
            return out;
        }

        let tool_name = view.tool_name.as_deref().unwrap_or("");
        let tool_is_patch = tool_name.to_ascii_lowercase().contains("patch")
            || view.title.to_ascii_lowercase().contains("patch");
        if let Some(raw) = &view.raw_input {
            match raw {
                Value::Object(_) => {
                    Self::push_filtered_paths(acp_collect_structured_paths(raw), &mut out);
                    self.collect_acp_supplemental_paths(raw, tool_name, 0, "root", &mut out);
                    Self::collect_recursive_patch_paths(raw, tool_is_patch, 0, &mut out);
                }
                Value::String(s) => {
                    Self::push_filtered_paths(
                        acp_collect_structured_paths(&json!({ "command": s })),
                        &mut out,
                    );
                    out.extend(Self::extract_embedded_file_uris(s));
                }
                Value::Array(_) => {
                    let wrapped = json!({ "args": raw });
                    Self::push_filtered_paths(acp_collect_structured_paths(&wrapped), &mut out);
                    self.collect_acp_supplemental_paths(&wrapped, tool_name, 0, "root", &mut out);
                    Self::collect_recursive_patch_paths(&wrapped, tool_is_patch, 0, &mut out);
                }
                _ => {}
            }
        }

        let structured_canons: Vec<std::path::PathBuf> = if !is_cmd && !out.is_empty() {
            out.iter()
                .filter_map(|raw| self.resolve_candidate_path(raw).ok())
                .collect()
        } else {
            Vec::new()
        };
        let mut title_paths = Vec::new();
        Self::push_filtered_paths(
            acp_collect_structured_paths(&json!({ "command": view.title })),
            &mut title_paths,
        );
        for cand in title_paths {
            if !is_cmd
                && !structured_canons.is_empty()
                && self.is_redundant_relative_title_alias(&cand, &structured_canons)
            {
                continue;
            }
            out.push(cand);
        }
        out.extend(Self::extract_embedded_file_uris(&view.title));
        out
    }

    pub(super) fn evaluate_safe_only(&self, view: &AcpPermissionRequest) -> AcpPermissionDecision {
        if Self::harness_control_tool_identity(view).is_some() {
            if Self::is_harness_memory_write_tool(view) {
                return AcpPermissionDecision::Deny {
                    reason: format!(
                        "fail-closed policy ApproveSafeOnly denied harness memory mutation '{}'",
                        view.title
                    ),
                };
            }
            return match self.validate_harness_control_request(view) {
                Ok(()) => AcpPermissionDecision::Approve {
                    prefer_always: false,
                },
                Err(reason) => AcpPermissionDecision::Deny { reason },
            };
        }
        if let Some(is_ro) = Self::bb_tool_identity(view) {
            if !is_ro {
                return AcpPermissionDecision::Deny {
                    reason: format!(
                        "fail-closed policy ApproveSafeOnly denied blackboard mutation '{}'",
                        view.title
                    ),
                };
            }
            return match self.validate_bb_request(view) {
                Ok(()) => AcpPermissionDecision::Approve {
                    prefer_always: false,
                },
                Err(reason) => AcpPermissionDecision::Deny { reason },
            };
        }

        let (is_bb, _, is_cmd, is_write, _) = self.classify_request(view);
        if is_write {
            return AcpPermissionDecision::Deny {
                reason: format!(
                    "fail-closed policy ApproveSafeOnly denied write request '{}'",
                    view.title
                ),
            };
        }
        let is_pure_web = Self::is_pure_web_fetch_or_search(view);
        if is_cmd
            || Self::raw_input_has_command_payload(view.raw_input.as_ref())
            || (!is_pure_web && Self::has_shell_metacharacters(&view.title))
            || view
                .tool_name
                .as_deref()
                .is_some_and(Self::has_shell_metacharacters)
        {
            return AcpPermissionDecision::Deny {
                reason: format!(
                    "fail-closed policy ApproveSafeOnly denied command/shell payload '{}'",
                    view.title
                ),
            };
        }
        if !is_pure_web && self.matches_regexes(&self.high_risk_regexes, view) {
            return AcpPermissionDecision::Deny {
                reason: format!(
                    "fail-closed policy ApproveSafeOnly denied high-risk command '{}'",
                    view.title
                ),
            };
        }
        if let Err(reason) = self.check_m10_hard_blocks_for(view, is_cmd, is_write, is_bb) {
            return AcpPermissionDecision::Deny { reason };
        }
        if is_safe_permission_request(view) || self.is_safe_web_fetch(view) {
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

    pub(super) fn evaluate_safe_and_blackboard(&self, view: &AcpPermissionRequest) -> AcpPermissionDecision {
        if Self::harness_control_tool_identity(view).is_some() {
            return match self.validate_harness_control_request(view) {
                Ok(()) => AcpPermissionDecision::Approve {
                    prefer_always: false,
                },
                Err(reason) => AcpPermissionDecision::Deny { reason },
            };
        }
        if Self::bb_tool_identity(view).is_some() {
            return match self.validate_bb_request(view) {
                Ok(()) => AcpPermissionDecision::Approve {
                    prefer_always: false,
                },
                Err(reason) => AcpPermissionDecision::Deny { reason },
            };
        }
        self.evaluate_safe_only(view)
    }

    pub(super) fn evaluate_blackboard_and_workspace(
        &self,
        view: &AcpPermissionRequest,
    ) -> AcpPermissionDecision {
        if Self::harness_control_tool_identity(view).is_some() {
            return match self.validate_harness_control_request(view) {
                Ok(()) => AcpPermissionDecision::Approve {
                    prefer_always: false,
                },
                Err(reason) => AcpPermissionDecision::Deny { reason },
            };
        }
        if Self::bb_tool_identity(view).is_some() {
            return match self.validate_bb_request(view) {
                Ok(()) => AcpPermissionDecision::Approve {
                    prefer_always: false,
                },
                Err(reason) => AcpPermissionDecision::Deny { reason },
            };
        }

        let (is_bb, _, is_cmd, is_write, is_read) = self.classify_request(view);
        if matches!(view.tool_kind.as_deref(), Some("read" | "search"))
            && (Self::raw_input_has_command_payload(view.raw_input.as_ref())
                || Self::has_shell_metacharacters(&view.title)
                || view
                    .tool_name
                    .as_deref()
                    .is_some_and(Self::has_shell_metacharacters))
        {
            return AcpPermissionDecision::Deny {
                reason: format!(
                    "fail-closed ApproveBlackboardAndWorkspace denied command/shell payload in read-labeled request '{}'",
                    view.title
                ),
            };
        }
        let paths = match self.check_m10_hard_blocks_for(view, is_cmd, is_write, is_bb) {
            Ok(p) => p,
            Err(reason) => return AcpPermissionDecision::Deny { reason },
        };

        if !Self::is_pure_web_fetch_or_search(view)
            && self.matches_regexes(&self.high_risk_regexes, view)
        {
            return AcpPermissionDecision::Deny {
                reason: format!(
                    "fail-closed ApproveBlackboardAndWorkspace denied high-risk command '{}'",
                    view.title
                ),
            };
        }

        if is_cmd {
            if !self.covers_ws {
                return AcpPermissionDecision::Deny {
                    reason: format!(
                        "fail-closed ApproveBlackboardAndWorkspace denied command without full workspace writable_paths '{}'",
                        view.title
                    ),
                };
            }
            return AcpPermissionDecision::Approve {
                prefer_always: false,
            };
        }

        if is_write {
            if self.resolved_writable.is_empty() || paths.is_empty() {
                return AcpPermissionDecision::Deny {
                    reason: format!(
                        "fail-closed ApproveBlackboardAndWorkspace denied write without writable target '{}'",
                        view.title
                    ),
                };
            }
            if paths.iter().all(|raw| {
                policy_path_within_writable(
                    raw,
                    &self.effective_root,
                    &self.effective_root,
                    &self.resolved_writable,
                )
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

        if is_read || self.is_safe_web_fetch(view) {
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

    pub(super) async fn evaluate_delegate_hitl(
        &self,
        view: AcpPermissionRequest,
        role_name: &str,
        session_id: &SessionId,
        hitl: &Arc<dyn HitlApprover>,
    ) -> AcpPermissionDecision {
        let mut high_risk_hitl_reason: Option<String> = None;
        if Self::harness_control_tool_identity(&view).is_some() {
            match self.validate_harness_control_request(&view) {
                Ok(()) => {
                    return AcpPermissionDecision::Approve {
                        prefer_always: false,
                    };
                }
                Err(reason) if self.escalate_soft_blocks_to_hitl => {
                    high_risk_hitl_reason = Some(format!(
                        "High-risk action: ACP role '{role_name}' requests guarded harness tool ({reason})"
                    ));
                }
                Err(reason) => return AcpPermissionDecision::Deny { reason },
            }
        } else if let Some(is_ro) = Self::bb_tool_identity(&view) {
            match self.validate_bb_request(&view) {
                Ok(()) if is_ro => {
                    return AcpPermissionDecision::Approve {
                        prefer_always: false,
                    };
                }
                Ok(()) => {}
                Err(reason) if self.escalate_soft_blocks_to_hitl => {
                    high_risk_hitl_reason = Some(format!(
                        "High-risk action: ACP role '{role_name}' requests guarded blackboard tool ({reason})"
                    ));
                }
                Err(reason) => return AcpPermissionDecision::Deny { reason },
            }
        } else {
            let enforce_m10 = self.m10_enabled || !self.is_permissive_sandbox;
            if matches!(view.tool_kind.as_deref(), Some("read" | "search"))
                && (Self::raw_input_has_command_payload(view.raw_input.as_ref())
                    || Self::has_shell_metacharacters(&view.title)
                    || view
                        .tool_name
                        .as_deref()
                        .is_some_and(Self::has_shell_metacharacters))
            {
                let msg = format!(
                    "fail-closed DelegateHitl blocked command/shell payload in read-labeled request '{}'",
                    view.title
                );
                if self.escalate_soft_blocks_to_hitl {
                    high_risk_hitl_reason.get_or_insert_with(|| {
                        format!(
                            "High-risk action: ACP role '{role_name}' requests guarded operation ({msg})"
                        )
                    });
                } else {
                    return AcpPermissionDecision::Deny { reason: msg };
                }
            }

            let (is_bb, is_bb_read_only, is_cmd, is_write, is_read) =
                self.classify_request(&view);
            let paths = match self.check_m10_guards_for(&view, is_cmd, is_write, is_bb) {
                Ok(p) => p,
                Err(AcpGuardCheckError::HardBlock(reason)) => {
                    return AcpPermissionDecision::Deny { reason };
                }
                Err(AcpGuardCheckError::SoftEscalate(soft_reason)) => {
                    high_risk_hitl_reason.get_or_insert_with(|| {
                        format!(
                            "High-risk action: ACP role '{role_name}' requests guarded operation ({soft_reason})"
                        )
                    });
                    self.extract_candidate_paths(&view, is_cmd, is_bb)
                }
            };

            if enforce_m10
                && !Self::is_pure_web_fetch_or_search(&view)
                && self.matches_regexes(&self.high_risk_regexes, &view)
            {
                if self.escalate_soft_blocks_to_hitl {
                    if self.m10_require_hitl_for_high_risk {
                        high_risk_hitl_reason.get_or_insert_with(|| {
                            format!(
                                "High-risk action: ACP role '{role_name}' requests high-risk command '{}'",
                                view.title
                            )
                        });
                    }
                } else {
                    return AcpPermissionDecision::Deny {
                        reason: format!(
                            "fail-closed DelegateHitl blocked high-risk command '{}'",
                            view.title
                        ),
                    };
                }
            }

            if is_write {
                if self.resolved_writable.is_empty() {
                    let msg = format!(
                        "fail-closed DelegateHitl blocked write in read-only sandbox '{}'",
                        view.title
                    );
                    if self.escalate_soft_blocks_to_hitl {
                        high_risk_hitl_reason.get_or_insert_with(|| {
                            format!(
                                "High-risk action: ACP role '{role_name}' requests write in read-only sandbox '{}'",
                                view.title
                            )
                        });
                    } else {
                        return AcpPermissionDecision::Deny { reason: msg };
                    }
                } else if !self.covers_ws && paths.is_empty() {
                    let msg = format!(
                        "fail-closed DelegateHitl blocked write without target path under partial writable_paths '{}'",
                        view.title
                    );
                    if self.escalate_soft_blocks_to_hitl {
                        high_risk_hitl_reason.get_or_insert_with(|| {
                            format!(
                                "High-risk action: ACP role '{role_name}' requests write without target path '{}'",
                                view.title
                            )
                        });
                    } else {
                        return AcpPermissionDecision::Deny { reason: msg };
                    }
                } else if enforce_m10
                    && !paths.is_empty()
                    && !paths.iter().all(|raw| {
                        policy_path_within_writable(
                            raw,
                            &self.effective_root,
                            &self.effective_root,
                            &self.resolved_writable,
                        )
                    })
                {
                    if self.escalate_soft_blocks_to_hitl {
                        high_risk_hitl_reason.get_or_insert_with(|| {
                            format!(
                                "High-risk action: ACP role '{role_name}' requests write outside workspace '{}'",
                                view.title
                            )
                        });
                    } else {
                        return AcpPermissionDecision::Deny {
                            reason: format!(
                                "fail-closed DelegateHitl blocked write outside writable_paths '{}'",
                                view.title
                            ),
                        };
                    }
                }
            }

            if high_risk_hitl_reason.is_none()
                && ((is_read
                    && (!is_bb || is_bb_read_only)
                    && !is_cmd
                    && !Self::raw_input_has_command_payload(view.raw_input.as_ref())
                    && !Self::has_shell_metacharacters(&view.title)
                    && !view
                        .tool_name
                        .as_deref()
                        .is_some_and(Self::has_shell_metacharacters)
                    && view.is_safe_read_only())
                    || (!is_bb && self.is_safe_web_fetch(&view)))
            {
                return AcpPermissionDecision::Approve {
                    prefer_always: false,
                };
            }
        }

        let req = ApprovalRequest {
            session_id: session_id.clone(),
            agent_id: AgentId::from_string(role_name),
            tool_name: view
                .tool_name
                .clone()
                .unwrap_or_else(|| view.title.clone()),
            arguments: json!({
                "title": view.title,
                "tool_kind": view.tool_kind,
                "locations": view.locations,
                "raw_input": view.raw_input,
            }),
            reason: high_risk_hitl_reason.unwrap_or_else(|| {
                format!(
                    "ACP role '{role_name}' requests permission for '{}'",
                    view.title
                )
            }),
        };
        match hitl.request_approval(req).await {
            Ok(resp) if resp.approved => AcpPermissionDecision::Approve {
                prefer_always: false,
            },
            Ok(resp) => AcpPermissionDecision::Deny {
                reason: resp.note.unwrap_or_else(|| {
                    format!("HITL denied ACP permission for '{}'", view.title)
                }),
            },
            Err(err) => AcpPermissionDecision::Deny {
                reason: format!("fail-closed HITL error for '{}': {err}", view.title),
            },
        }
    }
}
