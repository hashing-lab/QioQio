//! Persist compaction cards and reconcile session lineage projections.

mod owner;

use crate::i18n::tr;

use super::super::*;

impl DesktopStore {
    /// Idempotently inserts or updates a `TimelineItem::ContextCompaction` card keyed by full
    /// `checkpoint_event_id`. Returns `true` when a new card was inserted, `false` when updated
    /// in place (preventing duplicates across Daemon replays, retries, and reconciliations).
    ///
    /// Never places a compaction card underneath an actively streaming `AssistantTurn` (otherwise
    /// auto-scrolling pins the compaction card below the live stream cursor above the composer).
    pub(in crate::state::app_state) fn upsert_compaction_card_in_slice(
        items: &mut Vec<TimelineItem>,
        card: TimelineItem,
    ) -> bool {
        Self::upsert_compaction_card_with_placement(items, card, false)
    }

    pub(in crate::state::app_state) fn upsert_compaction_card_with_placement(
        items: &mut Vec<TimelineItem>,
        card: TimelineItem,
        place_before_trailing_turn: bool,
    ) -> bool {
        let TimelineItem::ContextCompaction {
            id: new_id,
            checkpoint_event_id: new_ckpt,
            summary: new_summary,
            before_messages: new_before_msgs,
            after_messages: new_after_msgs,
            before_estimated_tokens: new_before_toks,
            after_estimated_tokens: new_after_toks,
            timestamp: new_ts,
            expanded: new_expanded,
        } = card
        else {
            items.push(card);
            return true;
        };

        let trailing_turn_anchor = |slice: &[TimelineItem]| -> Option<usize> {
            let last_turn_idx = slice
                .iter()
                .rposition(|it| matches!(it, TimelineItem::AssistantTurn { .. }))?;
            let is_streaming = matches!(
                &slice[last_turn_idx],
                TimelineItem::AssistantTurn {
                    is_streaming: true,
                    ..
                }
            );
            (is_streaming || place_before_trailing_turn).then_some(last_turn_idx)
        };

        if let Some(existing_idx) = items.iter().position(|item| {
            matches!(
                item,
                TimelineItem::ContextCompaction {
                    checkpoint_event_id,
                    ..
                } if *checkpoint_event_id == new_ckpt
            )
        }) {
            if let TimelineItem::ContextCompaction {
                id,
                summary,
                before_messages,
                after_messages,
                before_estimated_tokens,
                after_estimated_tokens,
                ..
            } = &mut items[existing_idx]
            {
                *id = new_id;
                if summary.trim().is_empty() && !new_summary.trim().is_empty() {
                    *summary = new_summary;
                }
                if *before_messages == 0 && new_before_msgs > 0 {
                    *before_messages = new_before_msgs;
                }
                if *after_messages == 0 && new_after_msgs > 0 {
                    *after_messages = new_after_msgs;
                }
                if before_estimated_tokens.is_none() && new_before_toks.is_some() {
                    *before_estimated_tokens = new_before_toks;
                }
                if after_estimated_tokens.is_none() && new_after_toks.is_some() {
                    *after_estimated_tokens = new_after_toks;
                }
            }
            if let Some(turn_idx) = trailing_turn_anchor(items)
                && existing_idx > turn_idx
            {
                let moved = items.remove(existing_idx);
                items.insert(turn_idx, moved);
            }
            return false;
        }

        let new_card = TimelineItem::ContextCompaction {
            id: new_id,
            checkpoint_event_id: new_ckpt,
            summary: new_summary,
            before_messages: new_before_msgs,
            after_messages: new_after_msgs,
            before_estimated_tokens: new_before_toks,
            after_estimated_tokens: new_after_toks,
            timestamp: new_ts,
            expanded: new_expanded,
        };
        if let Some(turn_idx) = trailing_turn_anchor(items) {
            items.insert(turn_idx, new_card);
        } else {
            items.push(new_card);
        }
        true
    }

    /// Reconciles Desktop's SQLite projection for `thread_id` against the authoritative active
    /// lineage in `<session_dir>/events.jsonl` (read-only).
    ///
    /// - Backfills committed `CompactionCheckpoint` cards missed due to prior DB write errors or
    ///   external CLI/daemon compaction.
    /// - Drops off-branch `ContextCompaction` cards if `.head` was rolled back before them.
    /// - NEVER modifies or removes original `UserMessage` / `AssistantTurn` / attachment /
    ///   checkpoint records.
    pub fn reconcile_thread_projection_from_runtime(&mut self, thread_id: &str) -> bool {
        let session_dir = self.thread_session_dir(thread_id);
        self.reconcile_thread_projection_from_session_dir(thread_id, &session_dir)
    }

    pub fn reconcile_thread_projection_from_session_dir(
        &mut self,
        thread_id: &str,
        session_dir: &std::path::Path,
    ) -> bool {
        let Some(prev_thread) = self.threads.iter().find(|t| t.id == thread_id).cloned() else {
            return false;
        };
        // Multi-agent rooms store shared history in `room_feed.jsonl` and per-member logs under
        // `members/<id>/events.jsonl`; never let a stale legacy root `events.jsonl` overwrite
        // participant attributions or resurrect deleted Room messages.
        if prev_thread.is_multi_agent_room() {
            return false;
        }
        let Some(proj) = read_session_lineage_projection(&self.runtime, session_dir) else {
            return false;
        };
        let prev_timeline = self.timelines.get(thread_id).cloned().unwrap_or_default();

        let active_ckpt_ids: std::collections::HashSet<&str> = proj
            .compactions
            .iter()
            .map(|c| c.checkpoint_event_id.as_str())
            .collect();

        let mut next_timeline = Vec::with_capacity(prev_timeline.len() + proj.compactions.len());
        let mut seen_ckpts: std::collections::HashSet<String> = std::collections::HashSet::new();
        for item in &prev_timeline {
            if let TimelineItem::ContextCompaction {
                checkpoint_event_id,
                ..
            } = item
            {
                if !active_ckpt_ids.contains(checkpoint_event_id.as_str()) {
                    continue;
                }
                if !seen_ckpts.insert(checkpoint_event_id.clone()) {
                    continue;
                }
            }
            next_timeline.push(item.clone());
        }

        let mut next_thread = prev_thread.clone();

        // 1. Hydrate missing or crash-truncated assistant turns for already-persisted UserMessages
        //    from authoritative `events.jsonl` lineage (fixes restarts where SQLite had an empty
        //    or stale streaming placeholder while `events.jsonl` captured real tool/model steps).
        let is_locally_active = self.local_sessions.contains_key(thread_id);
        let mut matched_proj_turn_indices: std::collections::HashSet<usize> =
            std::collections::HashSet::new();
        if !is_locally_active && !proj.turns.is_empty() {
            let user_positions: Vec<(usize, String)> = next_timeline
                .iter()
                .enumerate()
                .filter_map(|(idx, item)| match item {
                    TimelineItem::UserMessage { text, .. } => Some((idx, text.trim().to_owned())),
                    _ => None,
                })
                .collect();
            let mut cursor_proj = 0usize;
            let mut inserted_offset = 0usize;
            for (pos_i, (orig_u_idx, user_text)) in user_positions.iter().enumerate() {
                let u_idx = orig_u_idx + inserted_offset;
                let next_u_idx = user_positions
                    .get(pos_i + 1)
                    .map_or(next_timeline.len(), |(next_orig, _)| next_orig + inserted_offset);
                let found_proj = proj
                    .turns
                    .iter()
                    .enumerate()
                    .skip(cursor_proj)
                    .find(|(_, pt)| user_prompt_matches_projected(user_text, &pt.user_text))
                    .map(|(pi, _)| pi);
                let Some(mut proj_idx) = found_proj else {
                    continue;
                };
                matched_proj_turn_indices.insert(proj_idx);
                // When an unanswered prompt was retried in-place (without duplicating the
                // UserMessage bubble), `events.jsonl` holds the interrupted empty UserInput
                // immediately followed by the identical retried UserInput with real output.
                if !proj.turns[proj_idx].has_assistant_content()
                    && let Some(next_pt) = proj.turns.get(proj_idx + 1)
                    && next_pt.has_assistant_content()
                    && user_prompt_matches_projected(user_text, &next_pt.user_text)
                    && user_positions
                        .get(pos_i + 1)
                        .is_none_or(|(_, next_u_text)| {
                            !user_prompt_matches_projected(next_u_text, &next_pt.user_text)
                        })
                {
                    proj_idx += 1;
                    matched_proj_turn_indices.insert(proj_idx);
                }
                cursor_proj = proj_idx + 1;
                let proj_turn = &proj.turns[proj_idx];
                if !proj_turn.has_assistant_content() {
                    continue;
                }
                let existing_asst_idx = next_timeline[u_idx + 1..next_u_idx]
                    .iter()
                    .position(|item| matches!(item, TimelineItem::AssistantTurn { .. }))
                    .map(|rel| u_idx + 1 + rel);
                match existing_asst_idx {
                    None => {
                        let recovered = build_assistant_turn_from_projected(
                            proj_turn,
                            format!("rec-a-{}", proj_turn.user_event_id),
                            &next_thread.model_id,
                            next_thread.agent_backend,
                        );
                        next_timeline.insert(u_idx + 1, recovered);
                        inserted_offset += 1;
                        if proj_turn.last_timestamp_ms > next_thread.last_activity_ms {
                            next_thread.last_activity_ms = proj_turn.last_timestamp_ms;
                            next_thread.updated_at = proj_turn.last_timestamp_hhmm.clone();
                        }
                    }
                    Some(asst_idx) => {
                        let needs_hydrate = match &next_timeline[asst_idx] {
                            TimelineItem::AssistantTurn {
                                is_streaming,
                                thinking,
                                work_log,
                                markdown,
                                ..
                            } if !*is_streaming => {
                                let db_empty = markdown.trim().is_empty()
                                    && work_log.is_empty()
                                    && thinking
                                        .as_ref()
                                        .is_none_or(|tb| tb.text.trim().is_empty());
                                let proj_has_more_tools = proj_turn.tools.len() > work_log.len();
                                let proj_has_more_md = proj_turn.assistant_markdown.trim().len()
                                    > markdown.trim().len().saturating_add(32);
                                db_empty || proj_has_more_tools || proj_has_more_md
                            }
                            _ => false,
                        };
                        if needs_hydrate {
                            let (orig_id, orig_model, orig_backend, t_in, t_out, t_cached, cost) =
                                match &next_timeline[asst_idx] {
                                    TimelineItem::AssistantTurn {
                                        id,
                                        model_id,
                                        agent_backend,
                                        tokens_in,
                                        tokens_out,
                                        cached_tokens,
                                        cost_usd,
                                        ..
                                    } => (
                                        id.clone(),
                                        model_id.clone(),
                                        agent_backend.unwrap_or(next_thread.agent_backend),
                                        *tokens_in,
                                        *tokens_out,
                                        *cached_tokens,
                                        *cost_usd,
                                    ),
                                    _ => unreachable!(),
                                };
                            let mut rebuilt = build_assistant_turn_from_projected(
                                proj_turn,
                                orig_id,
                                if orig_model.trim().is_empty() {
                                    &next_thread.model_id
                                } else {
                                    &orig_model
                                },
                                orig_backend,
                            );
                            if let TimelineItem::AssistantTurn {
                                tokens_in,
                                tokens_out,
                                cached_tokens,
                                cost_usd,
                                ..
                            } = &mut rebuilt
                            {
                                *tokens_in = t_in;
                                *tokens_out = t_out;
                                *cached_tokens = t_cached;
                                *cost_usd = cost;
                            }
                            next_timeline[asst_idx] = rebuilt;
                            if proj_turn.last_timestamp_ms > next_thread.last_activity_ms {
                                next_thread.last_activity_ms = proj_turn.last_timestamp_ms;
                                next_thread.updated_at = proj_turn.last_timestamp_hhmm.clone();
                            }
                        }
                    }
                }
            }
        }

        // 2. Backfill external/background turns written to `events.jsonl` while Desktop was offline
        //    (e.g. `qioqiod` headless scheduled runs), strictly preserving existing timeline items.
        let existing_user_count = next_timeline
            .iter()
            .filter(|item| matches!(item, TimelineItem::UserMessage { .. }))
            .count();
        let existing_ids: std::collections::HashSet<String> = next_timeline
            .iter()
            .map(|item| item.id().to_owned())
            .collect();
        let watermark_pos = prev_thread
            .synced_event_head_id
            .as_deref()
            .and_then(|wm| proj.lineage_event_ids.iter().position(|eid| eid == wm));
        let event_pos: std::collections::HashMap<&str, usize> = proj
            .lineage_event_ids
            .iter()
            .enumerate()
            .map(|(i, eid)| (eid.as_str(), i))
            .collect();

        let turns_to_backfill: Vec<&crate::state::live_turn::SessionProjectedTurn> =
            if proj.turns.len() <= existing_user_count {
                Vec::new()
            } else if let Some(wm_idx) = watermark_pos {
                proj.turns
                    .iter()
                    .enumerate()
                    .filter(|(pi, turn)| {
                        !matched_proj_turn_indices.contains(pi)
                            && turn.has_assistant_content()
                            && event_pos
                                .get(turn.user_event_id.as_str())
                                .is_some_and(|&pos| pos > wm_idx)
                    })
                    .map(|(_, turn)| turn)
                    .collect()
            } else if prev_thread.synced_event_head_id.is_none() {
                proj.turns
                    .iter()
                    .enumerate()
                    .filter(|(pi, turn)| {
                        !matched_proj_turn_indices.contains(pi) && turn.has_assistant_content()
                    })
                    .map(|(_, turn)| turn)
                    .collect()
            } else {
                // Watermark was rolled back off the active lineage; do not duplicate prior turns.
                Vec::new()
            };

        let mut backfilled_any = false;
        for turn in turns_to_backfill {
            let user_item_id = format!("ext-u-{}", turn.user_event_id);
            let asst_item_id = format!("ext-a-{}", turn.user_event_id);
            if existing_ids.contains(&user_item_id) || existing_ids.contains(&asst_item_id) {
                continue;
            }
            next_timeline.push(TimelineItem::UserMessage {
                id: user_item_id,
                text: turn.user_text.clone(),
                chips: Vec::new(),
                timestamp: turn.user_timestamp.clone(),
                target_member_handles: Vec::new(),
            });
            next_timeline.push(build_assistant_turn_from_projected(
                turn,
                asst_item_id,
                &next_thread.model_id,
                next_thread.agent_backend,
            ));
            if turn.last_timestamp_ms > next_thread.last_activity_ms {
                next_thread.last_activity_ms = turn.last_timestamp_ms;
                next_thread.updated_at = turn.last_timestamp_hhmm.clone();
            }
            backfilled_any = true;
        }
        if backfilled_any && self.active_thread_id.as_deref() != Some(thread_id) {
            next_thread.unread = true;
        }
        if !is_locally_active
            && proj.tail_interrupted_in_flight
            && prev_thread.synced_event_head_id != proj.head_event_id
        {
            next_thread.resume_pending = true;
        }
        if proj.head_event_id.is_some() {
            next_thread.synced_event_head_id = proj.head_event_id.clone();
        }

        for rec in &proj.compactions {
            let card = TimelineItem::ContextCompaction {
                id: format!("compact-{}", rec.checkpoint_event_id),
                checkpoint_event_id: rec.checkpoint_event_id.clone(),
                summary: rec.summary.clone(),
                before_messages: rec.before_messages,
                after_messages: rec.after_messages,
                before_estimated_tokens: rec.before_estimated_tokens,
                after_estimated_tokens: rec.after_estimated_tokens,
                timestamp: rec.timestamp.clone(),
                expanded: false,
            };
            Self::upsert_compaction_card_with_placement(
                &mut next_timeline,
                card,
                rec.has_following_activity,
            );
        }

        if let Some(est) = proj.active_context_tokens_est {
            next_thread.active_context_tokens_est = Some(est);
            next_thread.context_used_tokens = est;
        }
        if let Some(lim) = proj.reported_context_limit_tokens
            && lim > 0
        {
            next_thread.context_limit_tokens = lim;
        }
        if !proj.usage_by_category.is_empty() {
            self.thread_context_breakdown
                .insert(thread_id.to_owned(), proj.usage_by_category.clone());
        }
        if let Some(req_in) = proj.last_request_input_tokens {
            next_thread.last_input_tokens = Some(req_in);
        }
        if let Some(turn_in) = proj.last_turn_input_tokens {
            next_thread.last_turn_input_tokens = Some(turn_in);
        }
        if let Some(ref pending_req) = next_thread.pending_compaction_request_id
            && proj
                .compactions
                .iter()
                .any(|c| c.request_id.as_deref() == Some(pending_req.as_str()))
        {
            next_thread.pending_compaction_request_id = None;
        }

        let timeline_changed = next_timeline != prev_timeline;
        let thread_changed = next_thread != prev_thread;
        if !timeline_changed && !thread_changed {
            self.unpersisted_compaction_projections.remove(thread_id);
            return false;
        }

        if let Err(err) = self.db.commit_thread_and_timeline(&next_thread, &next_timeline) {
            tracing::warn!(
                thread_id,
                error = %err,
                "failed committing runtime projection reconciliation to sqlite"
            );
            return false;
        }
        self.unpersisted_compaction_projections.remove(thread_id);
        self.timelines.insert(thread_id.to_owned(), next_timeline);
        if let Some(t) = self.threads.iter_mut().find(|t| t.id == thread_id) {
            *t = next_thread;
        }
        self.refresh_db_stats();
        true
    }

    /// Recomputes known catalog context window limits for persisted threads whose limit was
    /// cleared during legacy schema migration (leaving unknown models at `0` / `Unknown`).
    pub fn refresh_persisted_thread_context_limits(&mut self) {
        let updates: Vec<(usize, u64)> = self
            .threads
            .iter()
            .enumerate()
            .filter_map(|(idx, t)| {
                if t.context_limit_tokens == 0 {
                    let known = self.known_model_context_limit(&t.model_id);
                    (known > 0).then_some((idx, known))
                } else {
                    None
                }
            })
            .collect();
        for (idx, lim) in updates {
            if let Some(t) = self.threads.get_mut(idx) {
                t.context_limit_tokens = lim;
                let clone = t.clone();
                let _ = self.db.upsert_thread(&clone);
            }
        }
    }

    pub fn reconcile_all_persisted_threads_from_runtime(&mut self) {
        let tids: Vec<String> = self.threads.iter().map(|t| t.id.clone()).collect();
        for tid in tids {
            self.reconcile_thread_projection_from_runtime(&tid);
        }
    }

    /// Removes non-streaming empty `AssistantTurn` placeholders that remained empty even after
    /// `events.jsonl` runtime reconciliation (i.e. neither SQLite nor the event log had output).
    pub fn prune_empty_settled_assistant_placeholders(&mut self) {
        let tids: Vec<String> = self.timelines.keys().cloned().collect();
        for tid in tids {
            if self.local_sessions.contains_key(&tid) {
                continue;
            }
            let Some(items) = self.timelines.get_mut(&tid) else {
                continue;
            };
            let before = items.len();
            items.retain(|item| match item {
                TimelineItem::AssistantTurn {
                    is_streaming: false,
                    thinking,
                    work_log,
                    markdown,
                    ..
                } => {
                    !markdown.trim().is_empty()
                        || !work_log.is_empty()
                        || thinking
                            .as_ref()
                            .is_some_and(|tb| !tb.text.trim().is_empty())
                }
                _ => true,
            });
            if items.len() != before {
                let _ = self.db.replace_thread_timeline(&tid, items);
            }
        }
    }

    pub(crate) fn apply_compaction_outcome(
        &mut self,
        tid: &str,
        res: Result<HarnessCompactOutcome, CompactionInvokeError>,
    ) {
        self.compaction_in_flight = None;
        let locale = self.active_locale();
        match res {
            Ok(out) if out.compacted => {
                let ckpt_id = out
                    .checkpoint_event_id
                    .unwrap_or_else(|| Uuid::new_v4().to_string());
                let summary = out.summary.unwrap_or_else(|| {
                    format!(
                        "Compacted active context from {} to {} messages.",
                        out.before_messages, out.after_messages
                    )
                });
                let card = TimelineItem::ContextCompaction {
                    id: format!("compact-{ckpt_id}"),
                    checkpoint_event_id: ckpt_id,
                    summary,
                    before_messages: out.before_messages,
                    after_messages: out.after_messages,
                    before_estimated_tokens: Some(out.before_estimated_tokens),
                    after_estimated_tokens: Some(out.after_estimated_tokens),
                    timestamp: local_hhmm_now(),
                    expanded: false,
                };
                let prev_thread = self.threads.iter().find(|t| t.id == tid).cloned();
                let prev_timeline = self.timelines.get(tid).cloned();
                let items = self.timelines.entry(tid.to_owned()).or_default();
                let inserted_new = Self::upsert_compaction_card_in_slice(items, card);
                let persist_res = if let Some(t) = self.threads.iter_mut().find(|t| t.id == tid) {
                    t.active_context_tokens_est = Some(out.after_estimated_tokens);
                    t.pending_compaction_request_id = None;
                    t.updated_at = "just now".to_string();
                    t.last_activity_ms = Utc::now().timestamp_millis();
                    let clone = t.clone();
                    let items_slice = self.timelines.get(tid).map(Vec::as_slice).unwrap_or(&[]);
                    self.db.commit_thread_and_timeline(&clone, items_slice)
                } else if let Some(items) = self.timelines.get(tid) {
                    self.db.replace_thread_timeline(tid, items)
                } else {
                    Ok(())
                };
                if let Err(err) = persist_res {
                    match prev_timeline {
                        Some(prev) => {
                            self.timelines.insert(tid.to_owned(), prev);
                        }
                        None => {
                            self.timelines.remove(tid);
                        }
                    }
                    if let (Some(prev), Some(t)) =
                        (prev_thread, self.threads.iter_mut().find(|t| t.id == tid))
                    {
                        *t = prev;
                    }
                    self.push_toast(
                        ToastLevel::Error,
                        tr(
                            locale,
                            "Runtime compaction committed, but saving Desktop view failed; reopen or retry to resync",
                            "运行时压缩已提交，但保存桌面视图失败；重开会话或重试后将自动同步",
                        ),
                        Some(err.to_string()),
                    );
                } else {
                    let _ = inserted_new;
                    self.unpersisted_compaction_projections.remove(tid);
                    self.refresh_db_stats();
                }
            }
            Ok(out) => {
                if let Some(t) = self.threads.iter_mut().find(|t| t.id == tid)
                    && t.pending_compaction_request_id.is_some()
                {
                    t.pending_compaction_request_id = None;
                    let clone = t.clone();
                    let _ = self.db.upsert_thread(&clone);
                }
                self.push_toast(
                    ToastLevel::Warning,
                    out.reason.unwrap_or_else(|| {
                        tr(locale, "Nothing to compact.", "当前无可压缩的上下文。")
                            .to_owned()
                    }),
                    None,
                );
            }
            Err(CompactionInvokeError::DefinitiveRejection(err)) => {
                let pending_req = self
                    .threads
                    .iter()
                    .find(|t| t.id == tid)
                    .and_then(|t| t.pending_compaction_request_id.clone());
                let session_dir = self.thread_session_dir(tid);
                if let Some(ref req) = pending_req
                    && let Some(proj) =
                        read_session_lineage_projection(&self.runtime, &session_dir)
                    && proj
                        .compactions
                        .iter()
                        .any(|c| c.request_id.as_deref() == Some(req.as_str()))
                {
                    self.reconcile_thread_projection_from_session_dir(tid, &session_dir);
                    return;
                }
                if let Some(t) = self.threads.iter_mut().find(|t| t.id == tid)
                    && t.pending_compaction_request_id.is_some()
                {
                    t.pending_compaction_request_id = None;
                    let clone = t.clone();
                    let _ = self.db.upsert_thread(&clone);
                }
                self.push_toast(
                    ToastLevel::Error,
                    tr(locale, "Context compaction failed", "上下文压缩失败"),
                    Some(err),
                );
            }
            Err(CompactionInvokeError::UnknownOutcome(err)) => {
                // Outcome could not be confirmed (e.g. lost stdout, signal kill, channel drop);
                // retain `pending_compaction_request_id` so retry/reopen reconciles idempotently.
                self.push_toast(
                    ToastLevel::Error,
                    tr(
                        locale,
                        "Context compaction outcome unconfirmed; retry /compact to reconcile safely",
                        "上下文压缩结果未确认，重试 /compact 将复用请求 ID 安全对账",
                    ),
                    Some(err),
                );
            }
        }
    }
}

fn user_prompt_matches_projected(timeline_user_text: &str, projected_user_text: &str) -> bool {
    let a = timeline_user_text.trim();
    let b = projected_user_text.trim();
    if a.is_empty() || b.is_empty() {
        return a == b;
    }
    if a == b || b.ends_with(a) || b.contains(a) || a.contains(b) {
        return true;
    }
    if ((a == "续跑中断的任务" || a == "继续从断点完成未结束的任务")
        && b.contains("因桌面端重启而中断"))
        || ((a == "Resume interrupted task"
            || a == "Continue from where the task was interrupted")
            && b.contains("interrupted by a Desktop restart"))
    {
        return true;
    }
    let a_head: String = a.chars().take(64).collect();
    let b_head: String = b.chars().take(64).collect();
    a_head == b_head
}

fn build_assistant_turn_from_projected(
    turn: &crate::state::live_turn::SessionProjectedTurn,
    asst_item_id: String,
    fallback_model_id: &str,
    agent_backend: AgentBackend,
) -> TimelineItem {
    use crate::state::live_turn::SessionProjectedSegment;

    let thinking = turn.thinking_text.as_ref().map(|text| ThinkingBlock {
        text: text.clone(),
        duration_ms: 0,
        expanded: false,
        is_active: false,
    });
    let mut work_log: Vec<WorkLogEntry> = Vec::with_capacity(turn.tools.len());
    let mut entry_id_by_call_id: std::collections::HashMap<String, String> =
        std::collections::HashMap::with_capacity(turn.tools.len());
    for tool in &turn.tools {
        let entry_id = format!("ext-tool-{}", tool.call_id);
        let status = if !tool.has_result || tool.is_error {
            ToolStatus::Failed
        } else {
            ToolStatus::Success
        };
        let summary = if !tool.has_result && tool.summary.trim().is_empty() {
            "Interrupted before completion".to_owned()
        } else {
            tool.summary.clone()
        };
        entry_id_by_call_id.insert(tool.call_id.clone(), entry_id.clone());
        work_log.push(WorkLogEntry {
            id: entry_id,
            kind: tool.kind,
            status,
            title: tool.tool_name.clone(),
            target: tool.target.clone(),
            duration_ms: tool.duration_ms,
            summary,
            detail_output: tool.detail_output.clone(),
            expanded: false,
            diff_stats: None,
            delegated_agent: None,
        });
    }

    let mut segments: Vec<TurnSegment> = Vec::new();
    let mut tg_seq = 0usize;
    let mut md_seq = 0usize;
    if !turn.segments.is_empty() {
        for seg in &turn.segments {
            match seg {
                SessionProjectedSegment::Thinking(text) => {
                    segments.push(TurnSegment::Thinking(ThinkingBlock {
                        text: text.clone(),
                        duration_ms: 0,
                        expanded: false,
                        is_active: false,
                    }));
                }
                SessionProjectedSegment::ToolCall(call_id) => {
                    let Some(entry_id) = entry_id_by_call_id.get(call_id) else {
                        continue;
                    };
                    if let Some(TurnSegment::ToolGroup { entry_ids, .. }) = segments.last_mut() {
                        if !entry_ids.contains(entry_id) {
                            entry_ids.push(entry_id.clone());
                        }
                    } else {
                        tg_seq += 1;
                        segments.push(TurnSegment::ToolGroup {
                            id: format!("ext-tg-{}-{tg_seq}", turn.user_event_id),
                            entry_ids: vec![entry_id.clone()],
                            collapsed: true,
                        });
                    }
                }
                SessionProjectedSegment::Markdown(text) => {
                    if let Some(TurnSegment::Markdown { text: prev, .. }) = segments.last_mut() {
                        if !prev.is_empty() {
                            prev.push_str("\n\n");
                        }
                        prev.push_str(text);
                    } else {
                        md_seq += 1;
                        segments.push(TurnSegment::Markdown {
                            id: format!("ext-md-{}-{md_seq}", turn.user_event_id),
                            text: text.clone(),
                        });
                    }
                }
            }
        }
    } else {
        if let Some(ref tb) = thinking {
            segments.push(TurnSegment::Thinking(tb.clone()));
        }
        if !work_log.is_empty() {
            segments.push(TurnSegment::ToolGroup {
                id: format!("ext-tg-{}", turn.user_event_id),
                entry_ids: work_log.iter().map(|e| e.id.clone()).collect(),
                collapsed: true,
            });
        }
        if !turn.assistant_markdown.is_empty() {
            segments.push(TurnSegment::Markdown {
                id: format!("ext-md-{}", turn.user_event_id),
                text: turn.assistant_markdown.clone(),
            });
        }
    }

    TimelineItem::AssistantTurn {
        id: asst_item_id,
        model_id: turn
            .model_id
            .clone()
            .filter(|m| !m.trim().is_empty())
            .unwrap_or_else(|| fallback_model_id.to_owned()),
        agent_backend: Some(agent_backend),
        participant: None,
        task_worktree_id: None,
        thinking,
        work_log,
        work_log_collapsed: true,
        segments,
        markdown: turn.assistant_markdown.clone(),
        is_streaming: false,
        duration_ms: turn
            .last_timestamp_ms
            .saturating_sub(turn.user_timestamp_ms)
            .max(0) as u64,
        tokens_in: 0,
        tokens_out: 0,
        cached_tokens: 0,
        cost_usd: 0.0,
    }
}
