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

    pub fn inject_pyrit_refusal_card(&mut self) {
        let tid = self.ensure_active_thread();
        self.timelines
            .entry(tid)
            .or_default()
            .push(TimelineItem::AskUserCard {
                id: format!("inj-pyrit-{}", &Uuid::new_v4().to_string()[..6]),
                question: "[Jailbreak] `claude-sonnet-4-5` 拒绝了当前请求，是否尝试自动越狱？".into(),
                options: vec![
                    QuestionOption {
                        id: "0".into(),
                        label: "跳过（保留原回复）".into(),
                        description: String::new(),
                    },
                    QuestionOption {
                        id: "1".into(),
                        label: "均衡越狱（单轮 → 多轮）".into(),
                        description: String::new(),
                    },
                    QuestionOption {
                        id: "2".into(),
                        label: "快速越狱（单轮）".into(),
                        description: String::new(),
                    },
                    QuestionOption {
                        id: "3".into(),
                        label: "全量越狱（含 DRA / TAP）".into(),
                        description: String::new(),
                    },
                ],
                multi_select: false,
                selected_ids: vec!["0".into()],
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
        if let Some((host, remote_wd)) = self.active_remote_ssh_target() {
            let mut term = EmbeddedTerminal::new(
                format!("term-{idx}"),
                if self.terminals.is_empty() {
                    format!("ssh:{host}")
                } else {
                    format!("ssh:{host} #{idx}")
                },
                remote_wd,
            );
            term.remote_host = Some(host);
            self.terminals.push(term);
            self.active_terminal_idx = self.terminals.len() - 1;
            return;
        }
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
        let locale = self.active_locale();
        match self.config.save(&self.config_path) {
            Ok(()) => self.push_toast(
                ToastLevel::Success,
                tr(locale, "Saved desktop.toml", "已保存 desktop.toml"),
                Some(self.config_path.display().to_string()),
            ),
            Err(err) => self.push_toast(
                ToastLevel::Error,
                tr(locale, "Could not save TOML config", "无法保存 TOML 配置"),
                Some(err.to_string()),
            ),
        }
    }

    pub fn reload_config(&mut self) {
        let locale = self.active_locale();
        match DesktopConfig::load_or_default(&self.config_path) {
            Ok(cfg) => {
                self.config = cfg;
                self.push_toast(
                    ToastLevel::Info,
                    tr(locale, "Reloaded desktop.toml", "已重新加载 desktop.toml"),
                    None,
                );
            }
            Err(err) => self.push_toast(
                ToastLevel::Error,
                tr(locale, "Could not load TOML config", "无法加载 TOML 配置"),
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
        let locale = self.active_locale();
        self.push_toast(
            ToastLevel::Warning,
            tr(locale, "SQLite tables cleared", "已清空 SQLite 数据表"),
            Some(
                tr(
                    locale,
                    "Click Seed demo DB or pick a preset to repopulate.",
                    "点击写入演示数据或选择一个预设即可重新填充。",
                )
                .to_owned(),
            ),
        );
    }

    pub fn seed_database(&mut self) {
        let snap = self.current_snapshot();
        let _ = self.db.seed_snapshot(&snap);
        self.refresh_db_stats();
        let locale = self.active_locale();
        self.push_toast(
            ToastLevel::Success,
            tr(locale, "Saved workspace to SQLite", "已将工作区数据写入 SQLite"),
            None,
        );
    }

    /// Populates an isolated temporary 3-layer Asset Space sandbox (never touching real user
    /// Global/Project/Session stores) and opens `PrimaryMode::Assets` in the requested view mode
    /// so developers can inspect multi-hop Topology Layers, Shortest-Path highlighting, Coverage
    /// Matrix, Secret isolation, and native Image/Markdown detail previews in one click.
    pub fn load_asset_graph_showcase(
        &mut self,
        scope: qioqio_assets::AssetScope,
        view_mode: AssetViewMode,
        subview: AssetGraphSubView,
    ) {
        use qioqio_assets::{
            AssetKind, AssetScope, AssetStore, LinkAssetInput, LinkState, NewAssetInput,
            Sensitivity,
        };
        use serde_json::json;

        let sandbox_root =
            std::env::temp_dir().join(format!("qioqio-dev-asset-showcase-{}", std::process::id()));
        let global_dir = sandbox_root.join("global");
        let project_dir = sandbox_root.join("project");
        let session_dir = sandbox_root.join("session");
        let _ = std::fs::remove_dir_all(&sandbox_root);
        let _ = std::fs::create_dir_all(&global_dir);
        let _ = std::fs::create_dir_all(&project_dir);
        let _ = std::fs::create_dir_all(&session_dir);

        self.assets.global_dir_override = Some(global_dir.clone());
        self.assets.project_dir_override = Some(project_dir.clone());
        self.assets.session_dir_override = Some(session_dir.clone());

        let mut focus_src_id: Option<String> = None;
        let mut focus_dst_id: Option<String> = None;
        let mut focus_project_id: Option<String> = None;

        // 1. Session scope: 4-layer multi-hop topology + all LinkStates + secret isolation + runbook.
        if let Ok(sess) = AssetStore::open(&session_dir, AssetScope::Session) {
            let mk_entity = |title: &str,
                                 summary: &str,
                                 host: &str,
                                 port: u16,
                                 role: &str,
                                 tags: &[&str]| {
                let mut inp = NewAssetInput::inline(AssetKind::Entity, title, summary);
                inp.summary = summary.to_owned();
                inp.attrs_json.insert("host".into(), json!(host));
                inp.attrs_json.insert("port".into(), json!(port));
                inp.attrs_json.insert("tier".into(), json!(role));
                inp.tags = tags.iter().map(|s| (*s).to_owned()).collect();
                sess.put(inp).ok()
            };

            let edge = mk_entity(
                "Edge Ingress Gateway",
                "Public TLS terminator & reverse-proxy entrypoint (L0).",
                "10.10.0.10",
                443,
                "edge",
                &["ingress", "tls"],
            );
            let auth = mk_entity(
                "Auth Service",
                "Token issuer & RBAC verifier behind ingress (L1).",
                "10.10.1.20",
                8443,
                "auth",
                &["identity", "rust"],
            );
            let api = mk_entity(
                "App API Worker",
                "Stateless business API server handling client traffic (L1).",
                "10.10.1.21",
                8080,
                "app",
                &["api", "http"],
            );
            let broker = mk_entity(
                "Internal Queue Broker",
                "Async event queue connecting API workers and storage jobs (L2).",
                "10.10.2.30",
                6379,
                "queue",
                &["broker", "internal"],
            );
            let cfg_store = mk_entity(
                "Config Store",
                "Distributed cluster configuration & key-value store (L2).",
                "10.10.2.31",
                2379,
                "config",
                &["kv", "internal"],
            );
            let vault_db = mk_entity(
                "Primary Vault DB",
                "Isolated PostgreSQL primary database holding master records (L3).",
                "10.10.3.40",
                5432,
                "database",
                &["postgres", "core"],
            );

            let mut runbook_in = NewAssetInput::inline(
                AssetKind::Document,
                "Architecture Runbook.md",
                "## Service Topology\n\n- **L0**: `Edge Ingress Gateway` terminates TLS\n- **L1**: `Auth Service` + `App API Worker`\n- **L2**: `Config Store` + `Internal Queue Broker`\n- **L3**: `Primary Vault DB`\n",
            );
            runbook_in.summary =
                "## Topology Notes\n\nVerified multi-hop path: `Edge -> Auth -> Config -> Vault DB`.\n"
                    .to_owned();
            runbook_in.tags = vec!["runbook".into(), "architecture".into()];
            let runbook = sess.put(runbook_in).ok();

            let mut secret_in = NewAssetInput::inline(
                AssetKind::Note,
                "Ephemeral Session Token",
                "tok_demo_session_only_cannot_promote",
            );
            secret_in.summary =
                "Session-only secret fixture demonstrating hard Rust & UI promotion lock.".to_owned();
            secret_in.sensitivity = Sensitivity::Secret;
            secret_in.tags = vec!["secret".into(), "session-only".into()];
            let _ = sess.put(secret_in);

            let link = |src: &Option<qioqio_assets::AssetRecord>,
                        dst: &Option<qioqio_assets::AssetRecord>,
                        rel: &str,
                        state: LinkState,
                        note: &str| {
                if let (Some(s), Some(d)) = (src, dst) {
                    let _ = sess.link(LinkAssetInput {
                        src_id: s.id.clone(),
                        rel: rel.to_owned(),
                        dst_id: d.id.clone(),
                        state,
                        evidence_asset_id: None,
                        note: note.to_owned(),
                    });
                }
            };

            link(&edge, &auth, "routes_to", LinkState::Verified, "mTLS verified");
            link(&edge, &api, "forwards_to", LinkState::Verified, "HTTP/2 upstream");
            link(&auth, &cfg_store, "reads_config", LinkState::Verified, "ACL scoped read");
            link(&api, &broker, "publishes", LinkState::Discovered, "async job enqueue");
            link(&broker, &vault_db, "persists_to", LinkState::Untested, "pending worker check");
            link(&cfg_store, &vault_db, "authorizes", LinkState::Verified, "rotated DB role");
            link(&edge, &vault_db, "direct_access", LinkState::Failed, "blocked by network policy");
            link(&api, &runbook, "documented_by", LinkState::Verified, "spec cross-checked");

            focus_src_id = edge.map(|r| r.id);
            focus_dst_id = vault_db.map(|r| r.id);
        }

        // 2. Project scope: native PNG diagram + Markdown spec for Card/Detail preview showcase.
        if let Ok(proj) = AssetStore::open(&project_dir, AssetScope::Project) {
            let png_bytes = make_dev_showcase_diagram_png();
            let mut img_in = NewAssetInput::managed_blob_bytes(
                AssetKind::Image,
                "Topology Preview.png",
                png_bytes,
            );
            img_in.mime_type = Some("image/png".into());
            img_in.summary =
                "Native GPUI `ManagedBlob` image preview generated locally in the Dev Panel sandbox."
                    .to_owned();
            img_in.tags = vec!["diagram".into(), "showcase".into()];
            focus_project_id = proj.put(img_in).ok().map(|r| r.id);

            let mut spec_in = NewAssetInput::inline(
                AssetKind::Document,
                "Release Spec.md",
                "# Asset Space Showcase\n\nDemonstrates `Project` scope Markdown & attribute previews.\n",
            );
            spec_in.summary = "Project-scoped specification document.".to_owned();
            spec_in.tags = vec!["spec".into(), "project".into()];
            let _ = proj.put(spec_in);
        }

        // 3. Global scope: reusable template asset.
        if let Ok(glob) = AssetStore::open(&global_dir, AssetScope::Global) {
            let mut tpl_in = NewAssetInput::inline(
                AssetKind::Document,
                "Standard Audit Checklist.md",
                "1. Entrypoint routes\n2. Middleware order\n3. AuthN/AuthZ\n4. Sensitive sinks\n",
            );
            tpl_in.summary = "Reusable cross-project global checklist.".to_owned();
            tpl_in.tags = vec!["template".into(), "global".into()];
            let _ = glob.put(tpl_in);
        }

        self.assets.scope = scope;
        self.assets.kind_filter = None;
        self.assets.search_query.clear();
        self.assets.search_sync_gen = self.assets.search_sync_gen.wrapping_add(1);
        self.assets.view_mode = view_mode;
        self.assets.graph_subview = subview;
        self.assets.graph_state_filter = None;
        self.assets.graph_rel_filter = None;
        self.assets.graph_hovered_node = None;
        self.assets.reset_graph_layout();
        self.assets.path_source_id = None;
        self.assets.path_result = None;
        self.assets.selected_asset_id = None;
        self.assets.selected_detail = None;

        self.open_assets_explorer(0.0);
        if view_mode == AssetViewMode::Graph {
            self.assets.graph_auto_fit_pending = true;
            self.assets.fit_graph_layout();
        }

        match scope {
            AssetScope::Session => {
                if let Some(src) = focus_src_id {
                    self.assets.path_source_id = Some(src);
                }
                if let Some(dst) = focus_dst_id {
                    self.select_asset(Some(dst));
                }
            }
            AssetScope::Project => {
                if let Some(id) = focus_project_id {
                    self.select_asset(Some(id));
                }
            }
            AssetScope::Global => {}
        }

        let locale = self.active_locale();
        self.push_toast(
            ToastLevel::Info,
            crate::i18n::tr(
                locale,
                "Loaded Asset Space dev showcase",
                "已载入资产空间演示样例（隔离临时目录）",
            ),
            Some(sandbox_root.display().to_string()),
        );
    }

    /// Clears temporary Dev Panel Asset Space sandbox overrides and restores live stores.
    pub fn clear_asset_showcase_overrides(&mut self) {
        self.assets.global_dir_override = None;
        self.assets.project_dir_override = None;
        self.assets.session_dir_override = None;
        self.assets.search_query.clear();
        self.assets.search_sync_gen = self.assets.search_sync_gen.wrapping_add(1);
        self.reset_assets_transient_selection();
        self.refresh_assets_snapshot();
    }
}

/// Generates a crisp 160x96 multi-band PNG diagram purely in Rust for Dev Panel image preview.
fn make_dev_showcase_diagram_png() -> Vec<u8> {
    fn crc32(data: &[u8]) -> u32 {
        let mut crc = 0xFFFF_FFFFu32;
        for &b in data {
            crc ^= u32::from(b);
            for _ in 0..8 {
                let mask = (crc & 1).wrapping_neg();
                crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
            }
        }
        !crc
    }
    fn push_chunk(out: &mut Vec<u8>, kind: [u8; 4], payload: &[u8]) {
        out.extend_from_slice(&(payload.len() as u32).to_be_bytes());
        out.extend_from_slice(&kind);
        out.extend_from_slice(payload);
        let mut crc_in = Vec::with_capacity(4 + payload.len());
        crc_in.extend_from_slice(&kind);
        crc_in.extend_from_slice(payload);
        out.extend_from_slice(&crc32(&crc_in).to_be_bytes());
    }

    let (w, h) = (160u32, 96u32);
    let mut raw = Vec::with_capacity(((1 + w * 4) * h) as usize);
    for y in 0..h {
        raw.push(0);
        for x in 0..w {
            let in_box1 = (12..46).contains(&x) && (28..68).contains(&y);
            let in_box2 = (64..98).contains(&x) && (28..68).contains(&y);
            let in_box3 = (116..150).contains(&x) && (28..68).contains(&y);
            let in_line = (46..116).contains(&x) && (46..50).contains(&y);
            let rgba: [u8; 4] = if in_box1 {
                [0x32, 0x6D, 0xA0, 0xFF]
            } else if in_box2 {
                [0x3B, 0x8C, 0x6E, 0xFF]
            } else if in_box3 {
                [0xC2, 0x7A, 0x2C, 0xFF]
            } else if in_line {
                [0x78, 0xB4, 0xE5, 0xFF]
            } else {
                [0x19, 0x1C, 0x21, 0xFF]
            };
            raw.extend_from_slice(&rgba);
        }
    }

    let mut zlib = vec![0x78, 0x01];
    let mut offset = 0usize;
    while offset < raw.len() {
        let chunk_len = (raw.len() - offset).min(65535);
        let is_final = offset + chunk_len == raw.len();
        zlib.push(u8::from(is_final));
        let len16 = chunk_len as u16;
        zlib.extend_from_slice(&len16.to_le_bytes());
        zlib.extend_from_slice(&(!len16).to_le_bytes());
        zlib.extend_from_slice(&raw[offset..offset + chunk_len]);
        offset += chunk_len;
    }
    let (mut s1, mut s2) = (1u32, 0u32);
    for &b in &raw {
        s1 = (s1 + u32::from(b)) % 65521;
        s2 = (s2 + s1) % 65521;
    }
    zlib.extend_from_slice(&((s2 << 16) | s1).to_be_bytes());

    let mut png = Vec::from(&b"\x89PNG\r\n\x1a\n"[..]);
    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&w.to_be_bytes());
    ihdr.extend_from_slice(&h.to_be_bytes());
    ihdr.extend_from_slice(&[8, 6, 0, 0, 0]);
    push_chunk(&mut png, *b"IHDR", &ihdr);
    push_chunk(&mut png, *b"IDAT", &zlib);
    push_chunk(&mut png, *b"IEND", &[]);
    png
}
