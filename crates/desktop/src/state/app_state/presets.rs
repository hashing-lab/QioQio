use super::*;

impl DesktopStore {
    // --- Developer Panel Event Injectors ---

    fn ensure_active_thread(&mut self) -> ThreadId {
        match self.active_thread_id.clone() {
            Some(id) => id,
            None => self.create_thread(None, Some("Dev Panel Sandbox Thread".into())),
        }
    }

    pub fn inject_thinking_and_markdown(&mut self) {
        let tid = self.ensure_active_thread();
        let model_id = self
            .active_thread()
            .map(|t| t.model_id.clone())
            .unwrap_or_else(|| "claude-sonnet-4-5".into());
        let active_backend = self.active_agent_backend;
        self.timelines.entry(tid).or_default().push(
            TimelineItem::AssistantTurn {
                id: format!("inj-md-{}", &Uuid::new_v4().to_string()[..6]),
                model_id,
                agent_backend: Some(active_backend),
                participant: None,
                task_worktree_id: None,
                thinking: Some(ThinkingBlock {
                    text: "Injected via Developer Panel: verifying pulldown-cmark GFM tables and Tree-sitter syntax tokens.".into(),
                    duration_ms: 1_240,
                    expanded: true,
                    is_active: false,
                }),
                work_log: Vec::new(),
                work_log_collapsed: false,
                markdown: "### Injected Rich Markdown Turn\n\nRendered via **`pulldown-cmark`** + **`tree-sitter`**:\n\n```typescript\nexport async function syncThread(id: string): Promise<number> {\n  const res = await fetch(`/v1/threads/${id}`);\n  return res.status;\n}\n```\n\n- [x] Verified syntax tokens\n- [x] Verified dark/light palette".into(),
                segments: Vec::new(),
                is_streaming: false,
                duration_ms: 1_920,
                tokens_in: 3_100,
                tokens_out: 480,
                cached_tokens: 2_100,
                cost_usd: 0.011,
            },
        );
        self.set_active_status(SessionStatus::Completed);
    }

    pub fn inject_tool_call(&mut self, kind: ToolKind, status: ToolStatus) {
        let tid = self.ensure_active_thread();
        let child_demo = kind == ToolKind::SubAgent;
        let locale = self.active_locale();
        let id_prefix = if child_demo { "inj-tool-child-demo" } else { "inj-tool" };
        let entry = WorkLogEntry {
            id: format!("{id_prefix}-{}", &Uuid::new_v4().to_string()[..6]),
            kind,
            title: if child_demo {
                // Use the same display marker as real delegations, without a session ID.
                "spawn_subagent".to_owned()
            } else {
                format!("Injected {} step", kind.label())
            },
            target: match kind {
                ToolKind::Read => "crates/desktop/src/ui/shell.rs:1-80".into(),
                ToolKind::Search => "rg \"DesktopStore\" crates/desktop".into(),
                ToolKind::Edit => "crates/desktop/src/ui/dev_panel.rs".into(),
                ToolKind::Write => "crates/desktop/src/new_widget.rs".into(),
                ToolKind::Bash => "cargo test -p qioqio-desktop".into(),
                ToolKind::SubAgent => crate::i18n::tr(
                    locale,
                    "Demo: Review a document outline",
                    "演示：审阅文档提纲",
                )
                .into(),
                ToolKind::Blackboard => "auth/strategy".into(),
                ToolKind::Mcp => "mcp://blackboard/write { key: \"status\" }".into(),
            },
            status,
            duration_ms: 340,
            summary: if child_demo {
                crate::i18n::tr(locale, "Read-only demo", "只读演示").into()
            } else {
                format!("{} · injected from Dev Panel", status.label())
            },
            detail_output: if child_demo {
                match status {
                    ToolStatus::Success => crate::i18n::tr(
                        locale,
                        "Reviewed the sample outline. Put the goal before the examples, and give each section a descriptive heading.",
                        "样例提纲审阅完成：把目标放在示例前，每一节加一个能说明内容的小标题。",
                    )
                    .into(),
                    _ => String::new(),
                }
            } else {
                "Synthetic tool output payload for UI state inspection.".into()
            },
            expanded: true,
            diff_stats: matches!(kind, ToolKind::Edit | ToolKind::Write).then_some((16, 4)),
            delegated_agent: (kind == ToolKind::SubAgent).then_some(AgentBackend::AcpClaudeCode),
        };

        let active_backend = self.active_agent_backend;
        let timeline = self.timelines.entry(tid).or_default();
        if let Some(TimelineItem::AssistantTurn {
            work_log,
            work_log_collapsed,
            segments,
            ..
        }) = timeline.last_mut()
        {
            if !segments.is_empty() {
                upsert_work_log_and_segment(work_log, segments, entry);
            } else {
                work_log.push(entry);
            }
            *work_log_collapsed = false;
        } else {
            timeline.push(TimelineItem::AssistantTurn {
                id: format!("inj-wl-{}", &Uuid::new_v4().to_string()[..6]),
                model_id: "claude-sonnet-4-5".into(),
                agent_backend: Some(active_backend),
                participant: None,
                task_worktree_id: None,
                thinking: None,
                work_log: vec![entry],
                work_log_collapsed: false,
                markdown: "Injected work-log turn from Developer Panel.".into(),
                segments: Vec::new(),
                is_streaming: status == ToolStatus::Running && !child_demo,
                duration_ms: 340,
                tokens_in: 1_200,
                tokens_out: 180,
                cached_tokens: 900,
                cost_usd: 0.004,
            });
        }

        if status == ToolStatus::Running && !child_demo {
            self.set_active_status(SessionStatus::RunningTools);
        }
    }

    pub fn inject_approval(&mut self, tier: ApprovalTier) {
        let tid = self.ensure_active_thread();
        let (target, preview, reason) = match tier {
            ApprovalTier::Standard => (
                "cargo fmt --all && cargo clippy --fix".into(),
                "Formats workspace Rust files and applies 2 safe lint fixes.".into(),
                "Standard supervised approval injected via Developer Panel.".into(),
            ),
            ApprovalTier::HighRisk => (
                "git reset --hard origin/main && rm -rf .worktrees/".into(),
                "DESTRUCTIVE: Discards uncommitted changes and removes all worktrees.".into(),
                "High-risk safety guard banner injected via Developer Panel.".into(),
            ),
        };
        self.timelines
            .entry(tid)
            .or_default()
            .push(TimelineItem::ApprovalCard {
                id: format!("inj-appr-{}", &Uuid::new_v4().to_string()[..6]),
                tier,
                tool_name: "bash_pty".into(),
                target,
                preview,
                reason,
                resolution: None,
                participant: None,
            });
        self.set_active_status(SessionStatus::PendingApproval);
    }

    pub fn inject_ask_user(&mut self) {
        let tid = self.ensure_active_thread();
        self.timelines
            .entry(tid)
            .or_default()
            .push(TimelineItem::AskUserCard {
                id: format!("inj-ask-{}", &Uuid::new_v4().to_string()[..6]),
                question: "Which diff renderer density should be the default for code reviews?".into(),
                options: vec![
                    QuestionOption {
                        id: "unified".into(),
                        label: "Unified Inline Diff".into(),
                        description: "Compact single-column view ideal for side panels.".into(),
                    },
                    QuestionOption {
                        id: "split".into(),
                        label: "Side-by-Side Split Diff".into(),
                        description: "Old vs New columns with synchronized line numbers.".into(),
                    },
                ],
                multi_select: false,
                selected_ids: vec!["unified".into()],
                custom_note: String::new(),
                submitted: false,
                participant: None,
            });
        self.set_active_status(SessionStatus::WaitingUserInput);
    }

    pub fn inject_proposed_plan(&mut self) {
        let tid = self.ensure_active_thread();
        self.timelines
            .entry(tid)
            .or_default()
            .push(TimelineItem::ProposedPlanCard {
                id: format!("inj-plan-{}", &Uuid::new_v4().to_string()[..6]),
                title: "Injected Plan: Add Daemon WebSocket Live Bridge".into(),
                markdown: "Connect `qioqio-desktop` to `qioqio-daemon --ws` behind a transport trait so mock and real engines swap cleanly.".into(),
                steps: vec![
                    PlanStep {
                        id: "s1".into(),
                        title: "Define `AgentTransport` trait for mock & live WS".into(),
                        completed: true,
                    },
                    PlanStep {
                        id: "s2".into(),
                        title: "Stream daemon `EventEnvelope` deltas into `DesktopStore`".into(),
                        completed: false,
                    },
                ],
                status: PlanStatus::Pending,
            });
        self.set_active_work_mode(WorkMode::Plan);
        self.set_active_status(SessionStatus::PlanReview);
    }

    pub fn inject_checkpoint_and_diff(&mut self) {
        let tid = self.ensure_active_thread();
        let next_turn = self
            .timelines
            .get(&tid)
            .map(|v| {
                v.iter()
                    .filter(|i| matches!(i, TimelineItem::CheckpointMarker { .. }))
                    .count()
                    + 1
            })
            .unwrap_or(1);

        self.timelines
            .entry(tid.clone())
            .or_default()
            .push(TimelineItem::CheckpointMarker {
                id: format!("inj-cp-{}", &Uuid::new_v4().to_string()[..6]),
                turn_index: next_turn,
                git_ref: format!("refs/qioqio/checkpoints/turn-{next_turn}"),
                files_changed: 3,
                added: 44,
                removed: 9,
                summary: format!("Developer Panel snapshot #{next_turn}"),
            });

        let files = self.diffs.entry(tid.clone()).or_default();
        if files.is_empty() {
            *files = crate::domain::presets::sample_diff_files();
        }
        if let Some(t) = self.threads.iter_mut().find(|t| t.id == tid) {
            t.diff_added = files.iter().map(|f| f.added).sum();
            t.diff_removed = files.iter().map(|f| f.removed).sum();
        }
        self.selected_diff_file_id = files.first().map(|f| f.id.clone());
        self.right_dock_open = true;
        self.right_dock_tab = RightDockTab::Diff;
    }

    pub fn inject_error_banner(&mut self, kind: ErrorKind) {
        let tid = self.ensure_active_thread();
        let (title, detail) = match kind {
            ErrorKind::RateLimit429 => (
                "HTTP 429 Rate Limit Exceeded".into(),
                "Simulated upstream rate limit. Retry or switch provider failover.".into(),
            ),
            ErrorKind::ContextOverflow => (
                "Context Window Overflow (99%)".into(),
                "Run `/compact` or reduce attached files before dispatching next turn.".into(),
            ),
            ErrorKind::SandboxTimeout => (
                "Sandbox Command Timed Out (30s)".into(),
                "Isolated process exceeded execution budget and was terminated cleanly.".into(),
            ),
            ErrorKind::AuthExpired => (
                "Provider Token Expired (401)".into(),
                "Re-authenticate credentials in Settings -> Models.".into(),
            ),
            ErrorKind::ExecutionFailed => (
                "Agent Execution Failed".into(),
                "The underlying harness or external ACP agent exited with an error.".into(),
            ),
        };
        self.timelines
            .entry(tid)
            .or_default()
            .push(TimelineItem::ErrorBanner {
                id: format!("inj-err-{}", &Uuid::new_v4().to_string()[..6]),
                error_kind: kind,
                title,
                detail,
                recoverable: true,
                dismissed: false,
            });
        self.set_active_status(SessionStatus::Error);
    }

    pub fn inject_terminal_burst(&mut self) {
        self.terminal_open = true;
        if let Some(term) = self.terminals.get_mut(self.active_terminal_idx) {
            term.inject_mock_build_burst();
        }
    }

    pub fn run_terminal_command(&mut self, cmd: &str) {
        if let Some(term) = self.terminals.get_mut(self.active_terminal_idx) {
            term.execute_mock_command(cmd);
        }
    }

    pub fn add_terminal_tab(&mut self) {
        self.terminal_tab_counter = self
            .terminal_tab_counter
            .max(self.terminals.len())
            .saturating_add(1);
        let idx = self.terminal_tab_counter;
        let cwd = self
            .active_workdir()
            .unwrap_or_else(|| resolve_terminal_cwd(None))
            .display()
            .to_string();
        let shell = default_shell_name();
        self.terminals.push(EmbeddedTerminal::new(
            format!("term-{idx}"),
            if self.terminals.is_empty() {
                shell
            } else {
                format!("{shell} #{idx}")
            },
            cwd,
        ));
        self.active_terminal_idx = self.terminals.len() - 1;
    }

    pub fn close_terminal_tab(&mut self, idx: usize) {
        if idx >= self.terminals.len() {
            return;
        }
        self.terminals.remove(idx);
        if self.terminals.is_empty() {
            self.terminal_open = false;
            // Keep the initial idle slot for the next open. A fresh ID prevents
            // buffered output from the closed PTY reaching its replacement.
            self.add_terminal_tab();
        } else if idx < self.active_terminal_idx || self.active_terminal_idx >= self.terminals.len() {
            self.active_terminal_idx -= 1;
        }
    }

    pub fn save_config(&mut self) {
        match self.config.save(&self.config_path) {
            Ok(()) => self.push_toast(
                ToastLevel::Success,
                "Saved desktop.toml",
                Some(self.config_path.display().to_string()),
            ),
            Err(err) => self.push_toast(
                ToastLevel::Error,
                "Failed saving TOML config",
                Some(err.to_string()),
            ),
        }
    }

    pub fn reload_config(&mut self) {
        match DesktopConfig::load_or_default(&self.config_path) {
            Ok(cfg) => {
                self.config = cfg;
                self.push_toast(ToastLevel::Info, "Reloaded desktop.toml", None);
            }
            Err(err) => self.push_toast(
                ToastLevel::Error,
                "Failed loading TOML config",
                Some(err.to_string()),
            ),
        }
    }

    pub fn reset_config(&mut self) {
        self.config = DesktopConfig::default();
        self.save_config();
    }

    pub fn reset_database(&mut self) {
        let _ = self.db.reset_all();
        self.refresh_db_stats();
        self.push_toast(
            ToastLevel::Warning,
            "SQLite tables cleared",
            Some("Click Seed Demo DB or pick a preset to repopulate".into()),
        );
    }

    pub fn seed_database(&mut self) {
        let snap = self.current_snapshot();
        let _ = self.db.seed_snapshot(&snap);
        self.refresh_db_stats();
        self.push_toast(
            ToastLevel::Success,
            "Persisted workspace to SQLite (rusqlite)",
            None,
        );
    }
}
