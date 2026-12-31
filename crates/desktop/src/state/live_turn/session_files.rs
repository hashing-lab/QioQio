use super::*;

/// Compact summary of an event in the persistent Harness session log.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionEventSummary {
    pub event_id: String,
    pub parent_id: Option<String>,
    pub kind: String,
    pub preview: String,
    pub is_head: bool,
    pub depth: usize,
}

/// Reads a thread's real `events.jsonl` event log into compact UI-ready summaries
/// (single source of truth per Contract D12), annotated with active `HEAD` and branch depth.
#[must_use]
pub fn load_thread_session_events(session_dir: &Path) -> Vec<SessionEventSummary> {
    let raw_log_path = session_dir.join("events.jsonl");
    let log_path =
        qioqio_core::canonical_event_log_path(&raw_log_path, false).unwrap_or(raw_log_path);
    let Ok(raw) = std::fs::read_to_string(&log_path) else {
        return Vec::new();
    };
    let head_path = {
        let mut os = log_path.as_os_str().to_os_string();
        os.push(".head");
        PathBuf::from(os)
    };
    let has_head_sidecar = head_path.exists();
    let sidecar_head: Option<String> = if has_head_sidecar {
        std::fs::read_to_string(&head_path)
            .ok()
            .and_then(|s| serde_json::from_str::<Value>(&s).ok())
            .and_then(|v| v.get("head").and_then(Value::as_str).map(str::to_owned))
    } else {
        None
    };
    parse_session_events_jsonl(&raw, has_head_sidecar, sidecar_head.as_deref())
}

/// Parses an `events.jsonl` string (either from local disk or fetched from a remote SSH host)
/// into compact UI-ready event tree summaries.
#[must_use]
pub fn parse_session_events_jsonl(
    raw: &str,
    has_head_sidecar: bool,
    sidecar_head: Option<&str>,
) -> Vec<SessionEventSummary> {
    let mut parent_of: std::collections::HashMap<String, Option<String>> =
        std::collections::HashMap::new();
    let mut children_count: std::collections::HashMap<String, usize> =
        std::collections::HashMap::new();
    let mut last_event_id: Option<String> = None;
    let mut out = Vec::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(env) = serde_json::from_str::<qioqio_core::EventEnvelope>(trimmed) else {
            continue;
        };
        let eid = env.id.as_str().to_owned();
        let pid = env.parent_id.map(|p| p.as_str().to_owned());
        if let Some(ref p) = pid {
            *children_count.entry(p.clone()).or_insert(0) += 1;
        }
        parent_of.insert(eid.clone(), pid.clone());
        last_event_id = Some(eid.clone());
        let (kind, preview) = match &env.payload {
            qioqio_core::EventPayload::UserInput { content, .. } => {
                ("user", truncate_preview(content, 72))
            }
            qioqio_core::EventPayload::ModelResponse { content, .. } => {
                ("assistant", truncate_preview(content, 72))
            }
            qioqio_core::EventPayload::ToolCall { tool_name, .. } => {
                ("tool_call", tool_name.clone())
            }
            qioqio_core::EventPayload::ToolResult { tool_name, .. } => {
                ("tool_result", tool_name.clone())
            }
            qioqio_core::EventPayload::ExternalAgentOutput {
                stream,
                content,
                is_final: true,
                ..
            } if stream == "stdout" => ("acp_reply", truncate_preview(content, 72)),
            _ => continue,
        };
        // Compute branch fork depth (increments only when an ancestor has >1 children)
        let mut branch_depth = 0usize;
        let mut cur = pid.clone();
        let mut hops = 0usize;
        while let Some(p) = cur {
            if children_count.get(&p).copied().unwrap_or(0) > 1 {
                branch_depth += 1;
            }
            cur = parent_of.get(&p).cloned().flatten();
            hops += 1;
            if hops > 64 {
                break;
            }
        }
        out.push(SessionEventSummary {
            event_id: eid,
            parent_id: pid,
            kind: kind.to_owned(),
            preview,
            is_head: false,
            depth: branch_depth,
        });
    }
    let resolved_head = if has_head_sidecar {
        sidecar_head.map(str::to_owned)
    } else {
        last_event_id
    };
    if let Some(ref head_id) = resolved_head {
        for item in &mut out {
            if item.event_id == *head_id {
                item.is_head = true;
            }
        }
    }
    out
}

fn truncate_preview(raw: &str, max_chars: usize) -> String {
    let single: String = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut chars = single.chars();
    let head: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{head}…")
    } else {
        head
    }
}

/// Rolls back a thread's `JsonlTreeEventLog` head pointer to `target_event_id` so subsequent
/// `--resume` turns branch cleanly from that checkpoint.
pub fn rollback_thread_session_to(
    rt: &tokio::runtime::Runtime,
    session_dir: &Path,
    target_event_id: &str,
) -> Result<(), String> {
    rollback_thread_session_head(rt, session_dir, Some(target_event_id))
}

/// Rolls back a thread's `JsonlTreeEventLog` head pointer to `target_event_id` (`None` resets
/// `.head` to an empty session before Turn 1 without deleting append-only `events.jsonl`).
pub fn rollback_thread_session_head(
    rt: &tokio::runtime::Runtime,
    session_dir: &Path,
    target_event_id: Option<&str>,
) -> Result<(), String> {
    let log_path = session_dir.join("events.jsonl");
    if !log_path.is_file() {
        return Err(format!("No events.jsonl at {}", log_path.display()));
    }
    let log = qioqio_core::JsonlTreeEventLog::open_exclusive(
        &log_path,
        qioqio_core::SessionOwnerInfo::current("desktop-rollback", None),
    )
    .map_err(|e| format!("open event log failed: {e}"))?;
    let target = target_event_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| qioqio_core::EventId::from_string(s.to_owned()));
    rt.block_on(async { qioqio_core::EventLog::set_head(&log, target).await })
        .map_err(|e| format!("rollback failed: {e}"))
}

/// True single-session rollback before a specific user message (`client_msg_id`), waiting up to
/// `wait_lock_timeout` for a cancelling `qioqio-harness` subprocess to release `events.jsonl.lock`.
///
/// - `Ok(Some(Some(prev_id)))` -> `.head` moved to `prev_id`.
/// - `Ok(Some(None))` -> `.head` moved to `None` (empty session before Turn 1).
/// - `Ok(None)` -> target message was not persisted on disk yet; no `.head` change required.
pub async fn rollback_single_session_before_user_message(
    session_dir: &Path,
    client_msg_id: &str,
    user_ordinal: usize,
    prompt_text: &str,
    wait_lock_timeout: Duration,
) -> Result<Option<Option<String>>, String> {
    let log_path = session_dir.join("events.jsonl");
    if !log_path.is_file() {
        return Ok(None);
    }

    let deadline = tokio::time::Instant::now() + wait_lock_timeout;
    let log = loop {
        match qioqio_core::JsonlTreeEventLog::open_exclusive(
            &log_path,
            qioqio_core::SessionOwnerInfo::current("desktop-undo", None),
        ) {
            Ok(log) => break log,
            Err(err) => {
                if tokio::time::Instant::now() >= deadline {
                    return Err(format!("open event log failed: {err}"));
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        }
    };

    let lineage = match qioqio_core::EventLog::head(&log)
        .await
        .map_err(|e| format!("read event head failed: {e}"))?
    {
        Some(hid) => qioqio_core::EventLog::lineage(&log, &hid)
            .await
            .map_err(|e| format!("read event lineage failed: {e}"))?,
        None => Vec::new(),
    };

    let Some(target_head) = qioqio_daemon::room_rewind::resolve_single_session_rollback_head(
        &lineage,
        client_msg_id,
        user_ordinal,
        prompt_text,
    ) else {
        return Ok(None);
    };

    qioqio_core::EventLog::set_head(&log, target_head.clone())
        .await
        .map_err(|e| format!("rollback event head failed: {e}"))?;

    Ok(Some(target_head.map(|id| id.as_str().to_owned())))
}

/// Compact summary of one entry read from a local `BlackboardStore` (`blackboard.jsonl`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BlackboardEntrySummary {
    pub key: String,
    pub owner: String,
    pub status: String,
    pub kind: Option<qioqio_core::BlackboardEntryKind>,
    pub preview: String,
}

/// Reads real blackboard entries from `<session_dir>/blackboard.{sqlite,jsonl}` or
/// `<workdir>/.qioqio/blackboard.{sqlite,jsonl}` (matching `resolve_existing_blackboard_store`).
#[must_use]
pub fn load_workspace_blackboard_entries(
    workdir: Option<&Path>,
    session_dir: Option<&Path>,
) -> Vec<BlackboardEntrySummary> {
    let Some((backend, path)) =
        crate::state::blackboard::resolve_existing_blackboard_store(workdir, session_dir)
    else {
        return Vec::new();
    };
    if backend == crate::state::blackboard::BlackboardBackendKind::SqliteWal {
        return load_sqlite_blackboard_summaries(&path);
    }
    let Some(raw) = std::fs::read_to_string(&path).ok() else {
        return Vec::new();
    };
    let mut by_key: std::collections::BTreeMap<String, BlackboardEntrySummary> =
        std::collections::BTreeMap::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if !trimmed.starts_with('{') {
            continue;
        }
        let Ok(val) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
        if val.get("op").and_then(Value::as_str) == Some("delete") {
            if let Some(key) = val.get("key").and_then(Value::as_str) {
                by_key.remove(key);
            }
            continue;
        }
        let val = match val.get("op").and_then(Value::as_str) {
            Some("write") => val.get("entry").unwrap_or(&Value::Null),
            Some(_) => continue,
            None => &val, // Older Desktop note records
        };
        let Some(key) = val.get("key").and_then(Value::as_str).filter(|s| !s.is_empty()) else {
            continue;
        };
        let owner = val
            .get("owner")
            .or_else(|| val.get("author"))
            .or_else(|| val.get("claimed_by"))
            .and_then(Value::as_str)
            .unwrap_or("shared")
            .to_owned();
        let status = val
            .get("status")
            .or_else(|| val.get("layer"))
            .and_then(Value::as_str)
            .unwrap_or("active")
            .to_owned();
        let content_raw = val
            .get("value")
            .or_else(|| val.get("content"))
            .map(|v| match v {
                Value::String(s) => s.clone(),
                other => other.to_string(),
            })
            .unwrap_or_default();
        by_key.insert(
            key.to_owned(),
            BlackboardEntrySummary {
                key: key.to_owned(),
                owner,
                status,
                kind: val.get("kind").and_then(|kind| serde_json::from_value(kind.clone()).ok()),
                preview: truncate_preview(&content_raw, 80),
            },
        );
    }
    by_key.into_values().collect()
}

fn load_sqlite_blackboard_summaries(path: &Path) -> Vec<BlackboardEntrySummary> {
    let Ok(conn) = rusqlite::Connection::open_with_flags(
        path,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
    ) else {
        return Vec::new();
    };
    let _ = conn.busy_timeout(Duration::from_millis(150));
    let Ok(mut stmt) = conn.prepare(
        "SELECT key, layer, kind, value_json, author FROM bb_entries ORDER BY layer_rank ASC, updated_at_micros DESC, key ASC",
    ) else {
        return Vec::new();
    };
    let Ok(rows) = stmt.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
            row.get::<_, String>(3)?,
            row.get::<_, String>(4)?,
        ))
    }) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for row in rows.flatten() {
        let (key, layer, kind_str, value_json, author) = row;
        if key.trim().is_empty() {
            continue;
        }
        let kind = serde_json::from_str::<qioqio_core::BlackboardEntryKind>(&kind_str)
            .or_else(|_| {
                serde_json::from_value::<qioqio_core::BlackboardEntryKind>(Value::String(
                    kind_str.clone(),
                ))
            })
            .ok();
        let content_raw = match serde_json::from_str::<Value>(&value_json) {
            Ok(Value::String(s)) => s,
            Ok(other) => other.to_string(),
            Err(_) => value_json,
        };
        out.push(BlackboardEntrySummary {
            key,
            owner: if author.trim().is_empty() {
                "shared".to_owned()
            } else {
                author
            },
            status: if layer.trim().is_empty() {
                "active".to_owned()
            } else {
                layer
            },
            kind,
            preview: truncate_preview(&content_raw, 80),
        });
    }
    out
}

/// Snapshot parsed from `qioqio-harness doctor --json`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HarnessDoctorSnapshot {
    pub auth_authority: String,
    pub registered_providers: u64,
    pub daemon_status: String,
    pub hosted_session_count: u64,
    pub acp_ready_count: usize,
    pub acp_total_count: usize,
    pub acp_summary: String,
}

/// Runs `qioqio-harness doctor --json` and parses its structured diagnostic snapshot.
pub fn run_harness_doctor_blocking() -> Result<HarnessDoctorSnapshot, String> {
    let bin = find_qioqio_harness_bin()
        .ok_or_else(|| "qioqio-harness binary not found on PATH or next to desktop".to_owned())?;
    let mut cmd = std::process::Command::new(&bin);
    cmd.env("PATH", enriched_gui_path())
        .args(["doctor", "--json"]);
    let out = process::run_command_output_bounded(&mut cmd, Duration::from_secs(15)).map_err(
        |err| match err {
            process::BoundedCommandError::Spawn(e) => {
                format!("failed launching {}: {e}", bin.display())
            }
            process::BoundedCommandError::TimedOut(t) => {
                format!("qioqio-harness doctor timed out after {}s", t.as_secs())
            }
            process::BoundedCommandError::Io(e) => {
                format!("failed waiting on {}: {e}", bin.display())
            }
        },
    )?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(if stderr.is_empty() {
            "qioqio-harness doctor exited with failure".to_owned()
        } else {
            stderr
        });
    }
    let val: Value = serde_json::from_slice(&out.stdout)
        .map_err(|e| format!("invalid doctor JSON output: {e}"))?;
    let auth_authority = val
        .pointer("/auth/authority")
        .and_then(Value::as_str)
        .unwrap_or("unknown")
        .to_owned();
    let registered_providers = val
        .pointer("/auth/registered_providers")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let daemon_status = val
        .pointer("/daemon/status")
        .and_then(Value::as_str)
        .unwrap_or("unknown")
        .to_owned();
    let hosted_session_count = val
        .pointer("/daemon/hosted_session_count")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let adapters = val
        .pointer("/acp/adapters")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let acp_total_count = adapters.len();
    let mut ready_names = Vec::new();
    for item in &adapters {
        if item.get("on_path").and_then(Value::as_bool) == Some(true)
            && let Some(b) = item.get("binary").and_then(Value::as_str)
        {
            ready_names.push(b.to_owned());
        }
    }
    let acp_ready_count = ready_names.len();
    let acp_summary = if ready_names.is_empty() {
        "No ACP binaries on PATH".to_owned()
    } else {
        ready_names.join(", ")
    };
    Ok(HarnessDoctorSnapshot {
        auth_authority,
        registered_providers,
        daemon_status,
        hosted_session_count,
        acp_ready_count,
        acp_total_count,
        acp_summary,
    })
}
