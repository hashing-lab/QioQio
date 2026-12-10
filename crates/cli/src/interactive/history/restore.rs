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

pub async fn rollback_session_tree(
    session: &dyn SessionState,
    active_history: &Arc<RwLock<Vec<ChatMessage>>>,
    raw_target: &str,
    profile_id: &str,
    role: &str,
    default_model: &str,
) -> Result<RollbackResult> {
    let all = session.event_log().all_events().await?;
    let target_id = resolve_event_id(&all, raw_target)?;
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
