//! Apply the desktop simulation stream to the conversation projection.

use super::super::*;

impl DesktopStore {
    pub fn apply_stream_delta(&mut self, delta: MockStreamDelta) {
        match delta {
            MockStreamDelta::ThinkingChunk {
                generation,
                thread_id,
                turn_id,
                chunk,
            } => {
                if generation != self.sim_generation {
                    return;
                }
                if let Some(items) = self.timelines.get_mut(&thread_id) {
                    for item in items.iter_mut().rev() {
                        if let TimelineItem::AssistantTurn {
                            id,
                            thinking,
                            segments,
                            duration_ms,
                            ..
                        } = item
                            && *id == turn_id
                        {
                            let tb = thinking.get_or_insert_with(|| ThinkingBlock {
                                text: String::new(),
                                duration_ms: 0,
                                expanded: true,
                                is_active: true,
                            });
                            tb.text.push_str(&chunk);
                            tb.duration_ms += 450;
                            *duration_ms += 450;
                            upsert_thinking_segment(segments, tb.text.clone(), tb.duration_ms);
                            break;
                        }
                    }
                    auto_collapse_aged_thinking(
                        items,
                        &self.user_toggled_thinking,
                        THINKING_AUTO_COLLAPSE_AFTER_ITEMS,
                    );
                }
            }
            MockStreamDelta::ToolUpdate {
                generation,
                thread_id,
                turn_id,
                entry,
            } => {
                if generation != self.sim_generation {
                    return;
                }
                if let Some(t) = self.threads.iter_mut().find(|t| t.id == thread_id) {
                    t.status = if entry.status == ToolStatus::Running {
                        SessionStatus::RunningTools
                    } else {
                        SessionStatus::Streaming
                    };
                }
                if let Some(items) = self.timelines.get_mut(&thread_id) {
                    for item in items.iter_mut().rev() {
                        if let TimelineItem::AssistantTurn {
                            id,
                            thinking,
                            work_log,
                            segments,
                            ..
                        } = item
                            && *id == turn_id
                        {
                            collapse_active_thinking(thinking, segments, None);
                            upsert_work_log_and_segment(work_log, segments, entry);
                            break;
                        }
                    }
                    auto_collapse_aged_thinking(
                        items,
                        &self.user_toggled_thinking,
                        THINKING_AUTO_COLLAPSE_AFTER_ITEMS,
                    );
                }
            }
            MockStreamDelta::MarkdownChunk {
                generation,
                thread_id,
                turn_id,
                chunk,
            } => {
                if generation != self.sim_generation {
                    return;
                }
                if let Some(items) = self.timelines.get_mut(&thread_id) {
                    for item in items.iter_mut().rev() {
                        if let TimelineItem::AssistantTurn {
                            id,
                            thinking,
                            work_log,
                            work_log_collapsed,
                            markdown,
                            segments,
                            tokens_out,
                            duration_ms,
                            ..
                        } = item
                            && *id == turn_id
                        {
                            collapse_active_thinking(thinking, segments, None);
                            collapse_finished_tool_groups(work_log, work_log_collapsed, segments);
                            markdown.push_str(&chunk);
                            append_markdown_segment(segments, &chunk);
                            *tokens_out += (chunk.len() / 3).max(4) as u64;
                            *duration_ms += 120;
                            break;
                        }
                    }
                    auto_collapse_aged_thinking(
                        items,
                        &self.user_toggled_thinking,
                        THINKING_AUTO_COLLAPSE_AFTER_ITEMS,
                    );
                }
            }
            MockStreamDelta::TerminalBytes { generation, bytes } => {
                if generation != self.sim_generation {
                    return;
                }
                if let Some(term) = self.terminals.get_mut(self.active_terminal_idx) {
                    term.feed_bytes(&bytes);
                    self.terminal_output_seq = self.terminal_output_seq.wrapping_add(1);
                }
            }
            MockStreamDelta::TurnComplete {
                generation,
                thread_id,
                turn_id,
            } => {
                if generation != self.sim_generation {
                    return;
                }
                if let Some(items) = self.timelines.get_mut(&thread_id) {
                    for item in items.iter_mut().rev() {
                        if let TimelineItem::AssistantTurn {
                            id,
                            is_streaming,
                            thinking,
                            work_log,
                            work_log_collapsed,
                            segments,
                            ..
                        } = item
                            && *id == turn_id
                        {
                            *is_streaming = false;
                            finalize_turn_segments(thinking, work_log, work_log_collapsed, segments, ToolStatus::Success);
                            self.active_turn_timings.remove(&turn_id);
                            break;
                        }
                    }
                    auto_collapse_aged_thinking(
                        items,
                        &self.user_toggled_thinking,
                        THINKING_AUTO_COLLAPSE_AFTER_ITEMS,
                    );
                    for item in items.iter_mut() {
                        if let TimelineItem::SessionHandoff { status, .. } = item
                            && *status == HandoffStatus::Pending
                        {
                            *status = HandoffStatus::Delivered;
                        }
                    }
                    let _ = self.db.replace_thread_timeline(&thread_id, items);
                }
                if let Some(t) = self.threads.iter_mut().find(|t| t.id == thread_id) {
                    t.status = SessionStatus::Completed;
                    t.last_activity_ms = Utc::now().timestamp_millis();
                    let _ = self.db.upsert_thread(t);
                }
                self.refresh_db_stats();
            }
        }
    }
}
