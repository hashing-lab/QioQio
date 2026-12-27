use qioqio_core::JsonlTreeEventLog;
use super::*;

pub struct RestoredSessionState {
    pub active_history: Vec<ChatMessage>,
    pub transcript: Vec<TranscriptEntry>,
    pub metrics: SessionMetrics,
    pub head_event_id: Option<EventId>,
}

pub async fn restore_session_from_log(
    event_log: &dyn EventLog,
    session: &dyn SessionState,
    profile_id: &str,
    role: &str,
    default_model: &str,
) -> Result<RestoredSessionState> {
    let head_event_id = event_log.head().await?;
    let lineage = match &head_event_id {
        Some(hid) => event_log.lineage(hid).await?,
        None => Vec::new(),
    };
    for env in &lineage {
        match &env.payload {
            EventPayload::UserInput { content, .. } | EventPayload::SteeringInject { content, .. } => {
                for line in content.lines().map(str::trim).filter(|l| l.starts_with("[PINNED]")) {
                    session.pin_constraint(line.to_owned()).await?;
                }
            }
            EventPayload::ModelResponse { usage, .. } => {
                session.increment_step().await?;
                session.record_usage(usage).await?;
            }
            EventPayload::CompactionCheckpoint { summary, .. } => {
                // M05 writes this header before the bounded digest. In particular,
                // it contains M02's rules, which were never user input events.
                if let Some((_, constraints)) = summary.split_once("[Pinned Constraints]\n") {
                    for rule in constraints.lines().take_while(|line| !line.is_empty()) {
                        if rule.starts_with("[PINNED]") {
                            session.pin_constraint(rule.to_owned()).await?;
                        }
                    }
                }
            }
            _ => {}
        }
    }
    let pinned = session.pinned_constraints().await;
    Ok(RestoredSessionState {
        active_history: rebuild_messages_from_lineage(&lineage, &pinned),
        transcript: build_transcript_from_lineage(&lineage),
        metrics: compute_lineage_metrics(&lineage, profile_id, role, default_model),
        head_event_id,
    })
}

pub async fn sync_history_after_turn(
    event_log: &dyn EventLog,
    session: &dyn SessionState,
    active_history: &Arc<RwLock<Vec<ChatMessage>>>,
) -> Result<Option<EventId>> {
    let head = event_log.head().await?;
    let lineage = match &head {
        Some(hid) => event_log.lineage(hid).await?,
        None => Vec::new(),
    };
    let pinned = session.pinned_constraints().await;
    *active_history.write().await = rebuild_messages_from_lineage(&lineage, &pinned);
    Ok(head)
}

fn summarize_event_payload(payload: &EventPayload) -> String {
    let preview = |s: &str| -> String {
        let one: String = s.split_whitespace().collect::<Vec<_>>().join(" ");
        let mut out: String = one.chars().take(48).collect();
        if one.chars().count() > 48 { out.push_str("..."); }
        out
    };
    match payload {
        EventPayload::UserInput { content, .. } => format!("user: \"{}\"", preview(content)),
        EventPayload::SteeringInject { content, .. } => format!("steering: \"{}\"", preview(content)),
        EventPayload::ModelRequest { model, .. } => format!("model_req({model})"),
        EventPayload::ModelResponse { content, tool_calls, .. } => {
            if tool_calls.is_empty() { format!("assistant: \"{}\"", preview(content)) }
            else { format!("assistant_tools({})", tool_calls.len()) }
        }
        EventPayload::ToolCall { tool_name, .. } => format!("tool_call({tool_name})"),
        EventPayload::ToolResult { tool_name, output, duration_ms, .. } => {
            format!("tool_result({tool_name}, {}, {duration_ms}ms)", if output.is_error { "err" } else { "ok" })
        }
        EventPayload::HookDecision { plugin_id, decision, .. } => format!("hook({plugin_id}:{decision})"),
        EventPayload::ExternalAgentOutput { executor_id, content, .. } => format!("ext({executor_id}): \"{}\"", preview(content)),
        EventPayload::BlackboardMutation { op, key, .. } => format!("bb({op:?}:{key})"),
        EventPayload::CompactionCheckpoint { .. } => "compaction_checkpoint".to_owned(),
        EventPayload::VerificationResult { verifier, passed, .. } => format!("verify({verifier}:passed={passed})"),
    }
}

pub fn format_event_tree(events: &[EventEnvelope], head: Option<&EventId>) -> String {
    if events.is_empty() {
        return "Event tree is empty (no events recorded yet).".to_owned();
    }
    let by_id: HashMap<&str, &EventEnvelope> = events.iter().map(|e| (e.id.as_str(), e)).collect();
    let mut active_ids: HashSet<&str> = HashSet::new();
    let mut cursor = head.map(EventId::as_str);
    while let Some(id) = cursor {
        if !active_ids.insert(id) { break; }
        cursor = by_id.get(id).and_then(|ev| ev.parent_id.as_ref().map(EventId::as_str));
    }
    let (mut roots, mut children): (Vec<&EventEnvelope>, HashMap<&str, Vec<&EventEnvelope>>) = (Vec::new(), HashMap::new());
    for ev in events {
        match &ev.parent_id {
            Some(pid) if by_id.contains_key(pid.as_str()) => children.entry(pid.as_str()).or_default().push(ev),
            _ => roots.push(ev),
        }
    }
    let mut lines = vec![format!("Event tree ({} events, head={}):", events.len(), head.map(EventId::as_str).unwrap_or("<none>"))];

    #[allow(clippy::too_many_arguments)]
    fn render_node<'a>(
        ev: &'a EventEnvelope, prefix: &str, is_root: bool, is_last: bool,
        head: Option<&EventId>, active_ids: &HashSet<&str>,
        children: &HashMap<&str, Vec<&'a EventEnvelope>>, lines: &mut Vec<String>,
    ) {
        let connector = if is_root { "" } else if is_last { "└─ " } else { "├─ " };
        let marker = if head.is_some_and(|h| h == &ev.id) { " [HEAD]" } else if active_ids.contains(ev.id.as_str()) { " *" } else { "" };
        lines.push(format!("{prefix}{connector}{}{} [{}] {}", ev.id, marker, ev.agent_id, summarize_event_payload(&ev.payload)));
        if let Some(kids) = children.get(ev.id.as_str()) {
            let child_prefix = if is_root { String::new() } else if is_last { format!("{prefix}   ") } else { format!("{prefix}│  ") };
            for (idx, kid) in kids.iter().enumerate() {
                render_node(kid, &child_prefix, false, idx + 1 == kids.len(), head, active_ids, children, lines);
            }
        }
    }

    for (idx, root) in roots.iter().enumerate() {
        render_node(root, "", true, idx + 1 == roots.len(), head, &active_ids, &children, &mut lines);
    }
    lines.join("\n")
}

pub fn resolve_event_id(events: &[EventEnvelope], raw_target: &str) -> Result<EventId> {
    let target = raw_target.trim();
    if target.is_empty() { bail!("event id must not be empty"); }
    if let Some(exact) = events.iter().find(|e| e.id.as_str() == target) {
        return Ok(exact.id.clone());
    }
    if target.len() < 6 {
        bail!("event id '{target}' not found (prefix lookup requires at least 6 characters)");
    }
    let matches: Vec<&EventEnvelope> = events.iter().filter(|e| e.id.as_str().starts_with(target)).collect();
    match matches.len() {
        0 => bail!("event id '{target}' not found in event log"),
        1 => Ok(matches[0].id.clone()),
        n => bail!("ambiguous event id prefix '{target}' matches {n} events; provide a longer prefix"),
    }
}

pub struct RollbackResult {
    pub target_id: EventId,
    pub entries: Vec<TranscriptEntry>,
    pub metrics: SessionMetrics,
}

/// Safe commit boundary for a single completed reasoning/tool step along an active lineage.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct StepCheckpoint {
    pub step: usize,
    pub event_id: EventId,
    pub timestamp: String,
    pub tool_count: usize,
    pub summary: String,
}

/// Enumerates 1-based step checkpoints along an active lineage.
///
/// For each `ModelResponse`, the safe checkpoint event is either the last matching `ToolResult`
/// closing that response's tool batch, or the `ModelResponse` itself if it emitted no tool calls.
/// Rolling back to any returned `event_id` guarantees zero dangling `tool_call_id`s.
pub fn list_step_checkpoints(lineage: &[EventEnvelope]) -> Vec<StepCheckpoint> {
    let mut out = Vec::new();
    let mut step = 0usize;
    for (idx, ev) in lineage.iter().enumerate() {
        let EventPayload::ModelResponse { tool_calls, .. } = &ev.payload else {
            continue;
        };
        step += 1;
        let mut safe_idx = idx;
        if !tool_calls.is_empty() {
            let call_ids: HashSet<&str> = tool_calls.iter().map(|c| c.call_id.as_str()).collect();
            for (j, later) in lineage.iter().enumerate().skip(idx + 1) {
                match &later.payload {
                    EventPayload::ModelResponse { .. } | EventPayload::UserInput { .. } => break,
                    EventPayload::ToolResult { call_id, .. }
                        if call_ids.contains(call_id.as_str()) =>
                    {
                        safe_idx = j;
                    }
                    _ => {}
                }
            }
        }
        let cp = &lineage[safe_idx];
        out.push(StepCheckpoint {
            step,
            event_id: cp.id.clone(),
            timestamp: cp.timestamp.to_rfc3339(),
            tool_count: tool_calls.len(),
            summary: summarize_event_payload(&cp.payload),
        });
    }
    out
}

/// Resolves a checkpoint selector into a concrete [`EventId`]:
/// - `step:<N>` (case-insensitive, 1-based) resolves to the safe end-of-step event along `active_lineage`.
/// - Otherwise resolves exact event ID or unique >=6-char prefix across `all_events`.
pub fn resolve_checkpoint_target(
    all_events: &[EventEnvelope],
    active_lineage: &[EventEnvelope],
    raw_target: &str,
) -> Result<EventId> {
    let target = raw_target.trim();
    if let Some(step_raw) = target
        .strip_prefix("step:")
        .or_else(|| target.strip_prefix("STEP:"))
        .or_else(|| target.strip_prefix("Step:"))
    {
        let step_num: usize = step_raw
            .trim()
            .parse()
            .with_context(|| format!("invalid step checkpoint '{target}'; expected step:<N> with N >= 1"))?;
        if step_num == 0 {
            bail!("invalid step checkpoint '{target}'; step index is 1-based (step:1, step:2, ...)");
        }
        let checkpoints = list_step_checkpoints(active_lineage);
        if let Some(cp) = checkpoints.into_iter().find(|c| c.step == step_num) {
            return Ok(cp.event_id);
        }
        let max_step = list_step_checkpoints(active_lineage).len();
        bail!(
            "step checkpoint '{target}' out of range (active lineage has {max_step} step(s))"
        );
    }
    resolve_event_id(all_events, target)
}

/// Copies the exact ancestor lineage `[root ..= checkpoint_id]` from `src_log` into an empty
/// destination [`JsonlTreeEventLog`], preserving every `EventId`, `parent_id`, timestamp, and
/// payload without mutating the source log.
pub async fn fork_lineage_prefix_to_log(
    src_log: &JsonlTreeEventLog,
    checkpoint_id: &EventId,
    dst_log: &JsonlTreeEventLog,
) -> Result<Vec<EventEnvelope>> {
    if !dst_log.all_events().await?.is_empty() {
        bail!(
            "cannot fork checkpoint '{}' into non-empty event log '{}'; choose a fresh --session-dir or resume in-place",
            checkpoint_id,
            dst_log.path().display()
        );
    }
    let lineage = src_log.lineage(checkpoint_id).await?;
    for ev in &lineage {
        dst_log.append(ev.clone()).await?;
    }
    dst_log.set_head(Some(checkpoint_id.clone())).await?;
    Ok(lineage)
}

pub async fn rollback_session_tree(
    session: &dyn SessionState,
    active_history: &Arc<RwLock<Vec<ChatMessage>>>,
    raw_target: &str,
    profile_id: &str,
    role: &str,
    default_model: &str,
) -> Result<RollbackResult> {
    let all = session.event_log().all_events().await?;
    let active_lineage = match session.event_log().head().await? {
        Some(hid) => session.event_log().lineage(&hid).await?,
        None => Vec::new(),
    };
    let target_id = resolve_checkpoint_target(&all, &active_lineage, raw_target)?;
    let mut rebuilt = TreeRollbackHelper::rollback_and_rebuild_messages(session, &target_id)
        .await
        .with_context(|| format!("rollback event log to '{target_id}'"))?;
    sanitize_unpaired_tool_calls(&mut rebuilt);
    *active_history.write().await = rebuilt;
    let lineage = session.event_log().lineage(&target_id).await?;
    Ok(RollbackResult {
        target_id,
        entries: build_transcript_from_lineage(&lineage),
        metrics: compute_lineage_metrics(&lineage, profile_id, role, default_model),
    })
}
