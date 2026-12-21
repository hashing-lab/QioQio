//! Conversation handoff when switching agent backends.

use super::super::*;

impl DesktopStore {
    pub fn cancel_agent_backend_switch(&mut self) {
        self.pending_agent_switch = None;
    }

    /// Compresses a thread's conversation history and active file changes into a structured
    /// handoff prompt suitable for starting a fresh session with a different agent backend.
    #[must_use]
    pub fn build_session_handoff_prompt(
        &self,
        source_thread_id: &str,
        from: AgentBackend,
        to: AgentBackend,
    ) -> String {
        fn compact_text(raw: &str, max_chars: usize) -> String {
            let single_line: String = raw
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ");
            if single_line.chars().count() <= max_chars {
                single_line
            } else {
                let mut s: String = single_line
                    .chars()
                    .take(max_chars.saturating_sub(1))
                    .collect();
                s.push('…');
                s
            }
        }

        let title = self
            .threads
            .iter()
            .find(|t| t.id == source_thread_id)
            .map(|t| t.title.as_str())
            .unwrap_or("Previous session");
        let project_name = self
            .threads
            .iter()
            .find(|t| t.id == source_thread_id)
            .and_then(|t| self.projects.iter().find(|p| p.id == t.project_id))
            .map(|p| p.name.as_str())
            .unwrap_or("workspace");

        let items = self
            .timelines
            .get(source_thread_id)
            .map(Vec::as_slice)
            .unwrap_or(&[]);

        let mut entries: Vec<String> = Vec::new();
        for item in items {
            match item {
                TimelineItem::UserMessage { text, .. } => {
                    let trimmed = compact_text(text, 260);
                    if !trimmed.is_empty() {
                        entries.push(format!("- **User**: {trimmed}"));
                    }
                }
                TimelineItem::SessionHandoff {
                    from_backend,
                    to_backend,
                    source_title,
                    ..
                } => {
                    entries.push(format!(
                        "- **Session Handoff**: {} → {} ({})",
                        from_backend.display_name(),
                        to_backend.display_name(),
                        compact_text(source_title, 80)
                    ));
                }
                TimelineItem::ContextCompaction { summary, .. } => {
                    entries.push(format!(
                        "- **Context Compaction**: {}",
                        compact_text(summary, 240)
                    ));
                }
                TimelineItem::AssistantTurn {
                    markdown, work_log, ..
                } => {
                    let trimmed = compact_text(markdown, 360);
                    let tool_note = if work_log.is_empty() {
                        String::new()
                    } else {
                        let names: Vec<&str> = work_log
                            .iter()
                            .take(4)
                            .map(|w| w.summary.as_str())
                            .collect();
                        format!(" _(tools: {})_", names.join(", "))
                    };
                    if !trimmed.is_empty() || !tool_note.is_empty() {
                        entries.push(format!("- **Assistant**: {trimmed}{tool_note}"));
                    }
                }
                _ => {}
            }
        }

        let condensed_lines = if entries.len() > 10 {
            let omitted = entries.len() - 10;
            let mut out = Vec::with_capacity(11);
            out.extend_from_slice(&entries[..2]);
            out.push(format!("- _(... {omitted} earlier messages compressed ...)_"));
            out.extend_from_slice(&entries[entries.len() - 8..]);
            out
        } else {
            entries
        };

        let diffs = self
            .diffs
            .get(source_thread_id)
            .map(Vec::as_slice)
            .unwrap_or(&[]);

        let mut out = format!(
            "[Session Handoff · Compressed Context: {} → {}]\n\
             Previous Thread: {}\n\
             Workspace: {}\n\n\
             ### Condensed Conversation Summary\n",
            from.display_name(),
            to.display_name(),
            title,
            project_name,
        );
        if condensed_lines.is_empty() {
            out.push_str("- (No text messages captured)\n");
        } else {
            for line in condensed_lines {
                out.push_str(&line);
                out.push('\n');
            }
        }

        if !diffs.is_empty() {
            out.push_str("\n### Modified Files in Previous Session\n");
            for f in diffs.iter().take(10) {
                out.push_str(&format!("- `{}` (+{} -{})\n", f.path, f.added, f.removed));
            }
        }

        out.push_str(&format!(
            "\n---\nContinue seamlessly as {} from this compressed session handoff. Briefly acknowledge the context and proceed with the latest goal.",
            to.display_name()
        ));
        out
    }

    /// Starts an agent-switch handoff turn as a structured `TimelineItem::SessionHandoff`
    /// system event (not a user chat message and not added to composer prompt history).
    pub fn submit_session_handoff(
        &mut self,
        req: &PendingAgentSwitch,
        handoff_prompt: &str,
    ) -> Option<(String, String, String)> {
        let thread_id = self.active_thread_id.clone()?;
        self.set_thread_agent_backend(&thread_id, req.to_backend);
        let model_id = self.effective_turn_model_id(&thread_id, req.to_backend);
        let turn_id = format!("turn-{}", &Uuid::new_v4().to_string()[..8]);
        let timeline = self.timelines.entry(thread_id.clone()).or_default();
        timeline.push(TimelineItem::SessionHandoff {
            id: format!("handoff-{}", &Uuid::new_v4().to_string()[..8]),
            from_backend: req.from_backend,
            to_backend: req.to_backend,
            source_thread_id: req.source_thread_id.clone(),
            source_title: req.source_title.clone(),
            message_count: req.message_count,
            turn_count: req.turn_count,
            payload: handoff_prompt.to_owned(),
            status: HandoffStatus::Pending,
            timestamp: local_hhmm_now(),
            expanded: false,
        });
        timeline.push(TimelineItem::AssistantTurn {
            id: turn_id.clone(),
            model_id,
            agent_backend: Some(req.to_backend),
            participant: None,
            task_worktree_id: None,
            thinking: None,
            work_log: Vec::new(),
            work_log_collapsed: false,
            markdown: String::new(),
            segments: Vec::new(),
            is_streaming: true,
            duration_ms: 0,
            tokens_in: 0,
            tokens_out: 0,
            cached_tokens: 0,
            cost_usd: 0.0,
        });
        self.active_turn_timings
            .insert(turn_id.clone(), ActiveTurnTiming::start_now());
        let _ = self.db.replace_thread_timeline(&thread_id, timeline);

        if let Some(t) = self.threads.iter_mut().find(|t| t.id == thread_id) {
            t.status = SessionStatus::Streaming;
            t.updated_at = "now".to_string();
            t.last_activity_ms = Utc::now().timestamp_millis();
            let _ = self.db.upsert_thread(t);
        }

        self.pending_scroll_to_bottom = true;
        self.timeline_scrolled_up = false;
        self.sim_generation += 1;
        Some((thread_id, turn_id, handoff_prompt.to_owned()))
    }
}
