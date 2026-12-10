use super::*;

impl DesktopStore {
    pub fn bootstrap(
        runtime: Arc<tokio::runtime::Runtime>,
        config_path: PathBuf,
        db_path: PathBuf,
        in_memory_db: bool,
        logs: TracingRingBuffer,
    ) -> Self {
        let mut config = DesktopConfig::load_or_default(&config_path).unwrap_or_default();
        if let Ok(raw_theme) = std::env::var("QIOQIO_DESKTOP_THEME") {
            match raw_theme.trim().to_ascii_lowercase().as_str() {
                "cream" | "qioqio-cream" | "qioqio_cream" => {
                    config.theme_mode = ThemePreference::QioQioCream;
                }
                "midnight" | "qioqio-midnight" | "qioqio_midnight" => {
                    config.theme_mode = ThemePreference::QioQioMidnight;
                }
                "system" | "qioqio" | "qioqio-system" | "qioqio_system" => {
                    config.theme_mode = ThemePreference::System;
                }
                "light" | "white" => config.theme_mode = ThemePreference::Light,
                "night" | "black" | "dark" => config.theme_mode = ThemePreference::Dark,
                _ => {}
            }
        }
        if let Ok(raw_dev) = std::env::var("QIOQIO_DESKTOP_DEV_PANEL") {
            let on = matches!(
                raw_dev.trim().to_ascii_lowercase().as_str(),
                "1" | "true" | "on"
            );
            config.dev_panel_open_on_start = on;
            if on {
                config.show_developer_tools = true;
            }
        }
        let initial_mode = match std::env::var("QIOQIO_DESKTOP_MODE")
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase()
            .as_str()
        {
            "resources" => PrimaryMode::Resources,
            "integrations" => PrimaryMode::Integrations,
            "settings" => PrimaryMode::Settings,
            _ => PrimaryMode::Workspace,
        };
        let initial_resources_tab = match std::env::var("QIOQIO_DESKTOP_RESOURCES_TAB")
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase()
            .as_str()
        {
            "routing" => ResourcesTab::Routing,
            "usage" => ResourcesTab::Usage,
            _ => ResourcesTab::Providers,
        };
        let initial_integrations_tab = match std::env::var("QIOQIO_DESKTOP_INTEGRATIONS_TAB")
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase()
            .as_str()
        {
            "capabilities" | "skills" | "mcp" => IntegrationsTab::Capabilities,
            "browser" | "extension" => IntegrationsTab::Browser,
            "endpoints" | "bypass" => IntegrationsTab::Endpoints,
            _ => IntegrationsTab::Agents,
        };
        let initial_settings_tab = match std::env::var("QIOQIO_DESKTOP_SETTINGS_TAB")
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase()
            .as_str()
        {
            "models" | "providers" | "resources" => SettingsTab::ModelProviders,
            "extensions" | "integrations" | "agents" | "skills" => SettingsTab::Extensions,
            "env" | "environment" | "check" | "doctor" => SettingsTab::Environment,
            "modules" | "plugins" | "hotplug" => SettingsTab::Modules,
            "security" | "approvals" | "gateway" => SettingsTab::Gateway,
            "network" | "service" => SettingsTab::Models,
            "workspace" | "git" => SettingsTab::GitWorktrees,
            "diagnostics" | "advanced" => SettingsTab::StorageToml,
            "about" => SettingsTab::About,
            _ => SettingsTab::General,
        };
        let initial_selected_provider = std::env::var("QIOQIO_DESKTOP_SELECT_PROVIDER")
            .ok()
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty());
        let mut preset_handoff_demo = false;
        if let Ok(preset) = std::env::var("QIOQIO_DESKTOP_PRESET") {
            match preset.trim().to_ascii_lowercase().as_str() {
                "pending_approval" | "approval" => {
                    config.default_preset = PresetId::PendingHighRiskApproval;
                    config.use_in_memory_db = true;
                }
                "idle" => {
                    config.default_preset = PresetId::IdleWorkspace;
                    config.use_in_memory_db = true;
                }
                "handoff" => {
                    config.default_preset = PresetId::IdleWorkspace;
                    config.use_in_memory_db = true;
                    preset_handoff_demo = true;
                }
                _ => {}
            }
        }
        let initial_approvals_open = std::env::var("QIOQIO_DESKTOP_APPROVALS")
            .map(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "on"))
            .unwrap_or(false);
        let db = if in_memory_db || config.use_in_memory_db {
            DesktopDb::open_in_memory().expect("in-memory sqlite db")
        } else {
            DesktopDb::open_file(&db_path)
                .or_else(|_| DesktopDb::open_in_memory())
                .expect("sqlite db")
        };

        let explicit_preset_env = std::env::var("QIOQIO_DESKTOP_PRESET")
            .ok()
            .filter(|v| !v.trim().is_empty());
        let snapshot = match db.load_workspace() {
            Ok(Some(loaded)) => loaded,
            _ => {
                if in_memory_db || config.use_in_memory_db || explicit_preset_env.is_some() {
                    let snap = build_preset_snapshot(config.default_preset);
                    let _ = db.seed_snapshot(&snap);
                    snap
                } else {
                    WorkspaceSnapshot {
                        projects: Vec::new(),
                        threads: Vec::new(),
                        active_thread_id: None,
                        timelines: HashMap::new(),
                        diffs: HashMap::new(),
                        queued_messages: HashMap::new(),
                        open_diff_panel: false,
                        open_terminal: false,
                    }
                }
            }
        };
        let last_db_stats = db.stats().unwrap_or_default();
        let initial_thread_tasks = db.load_all_thread_tasks().unwrap_or_default();
        let initial_thread_milestones = db.load_all_thread_milestones().unwrap_or_default();
        let initial_scheduled_tasks = db.load_scheduled_tasks().unwrap_or_default();
        let initial_summary_mode = config.summary_panel_mode;
        let desktop_client_id = format!("desktop-{}", &Uuid::new_v4().to_string()[..8]);

        let http_client = AgentHttpClient::new(config.mock_network_latency_ms);
        if let Some(gw_cfg) = config.resolve_gateway_endpoint() {
            http_client.configure_gateway(Some(gw_cfg));
        }
        let initial_term_cwd = {
            let active_thread = snapshot
                .active_thread_id
                .as_deref()
                .and_then(|tid| snapshot.threads.iter().find(|t| t.id == tid));
            let active_proj_root = active_thread
                .and_then(|th| snapshot.projects.iter().find(|p| p.id == th.project_id))
                .or_else(|| snapshot.projects.first())
                .and_then(|p| resolve_existing_dir(&p.root_path));
            let preferred = active_thread
                .and_then(|th| match &th.workspace_strategy {
                    WorkspaceStrategy::Worktree { path, .. } => resolve_existing_dir(path)
                        .or_else(|| {
                            active_proj_root
                                .as_ref()
                                .map(|r| r.join(path))
                                .filter(|p| p.is_dir())
                        }),
                    WorkspaceStrategy::Local => None,
                })
                .or(active_proj_root);
            preferred
                .unwrap_or_else(|| resolve_terminal_cwd(None))
                .display()
                .to_string()
        };
        let terminals = vec![EmbeddedTerminal::new(
            "term-1",
            default_shell_name(),
            initial_term_cwd,
        )];

        let selected_diff_file_id = snapshot
            .active_thread_id
            .as_ref()
            .and_then(|tid| snapshot.diffs.get(tid))
            .and_then(|files| files.first())
            .map(|f| f.id.clone());

        let right_dock_open = config.dev_panel_open_on_start;
        let right_dock_tab = if config.dev_panel_open_on_start {
            RightDockTab::DevPanel
        } else {
            RightDockTab::Files
        };

        tracing::info!(
            db = db.path_label(),
            preset = ?config.default_preset,
            "qioqio-desktop store bootstrapped"
        );

        config.language.resolve().sync_gpui_kit();
        let initial_history: Vec<ThreadId> = snapshot.active_thread_id.iter().cloned().collect();
        let initial_thread_backends: HashMap<ThreadId, AgentBackend> = snapshot
            .threads
            .iter()
            .map(|t| (t.id.clone(), t.agent_backend))
            .collect();
        let initial_active_backend = snapshot
            .active_thread_id
            .as_ref()
            .and_then(|tid| initial_thread_backends.get(tid).copied())
            .unwrap_or_default();

        let mut store = Self {
            runtime,
            diff_view_mode: config.diff_view_mode,
            current_preset: config.default_preset,
            config,
            config_path,
            db,
            http_client,
            logs,
            highlighter: crate::infra::syntax::global_highlighter().clone(),
            projects: snapshot.projects,
            threads: snapshot.threads,
            active_thread_id: snapshot.active_thread_id,
            timelines: snapshot.timelines,
            diffs: snapshot.diffs,
            queued_messages: snapshot.queued_messages,
            thread_tasks: initial_thread_tasks,
            thread_milestones: initial_thread_milestones,
            scheduled_tasks: initial_scheduled_tasks,
            schedule_recent_runs: Vec::new(),
            summary_expand: SummaryPanelExpandState::default(),
            summary_prev_mode: initial_summary_mode,
            summary_anim_generation: 0,
            schedule_modal_open: false,
            schedule_draft: ScheduleDraftState::default(),
            desktop_client_id,
            composer_chips: Vec::new(),
            composer_draft_text: HashMap::new(),
            inactive_composer_chips: HashMap::new(),
            terminals,
            active_terminal_idx: 0,
            terminal_output_seq: 0,
            terminal_auto_scroll: true,
            terminal_selection: None,
            terminal_tab_counter: 1,
            primary_mode: initial_mode,
            resources_tab: initial_resources_tab,
            integrations_tab: initial_integrations_tab,
            rail_open: false,
            approvals_drawer_open: initial_approvals_open,
            sidebar_open: true,
            sidebar_search_open: false,
            dev_mock_mode: DesktopConfig::dev_mock_enabled(),
            sidebar_view_mode: SidebarViewMode::Workbench,
            sidebar_project_filter: None,
            expanded_project_lists: std::collections::HashSet::new(),
            pinned_group_open: true,
            recent_group_open: true,
            archived_group_open: false,
            sidebar_search: String::new(),
            sidebar_filter: SidebarFilter::All,
            settled_shelf_open: true,
            nav_history: initial_history,
            nav_index: 0,
            page_nav_stack: Vec::new(),
            right_dock_open,
            right_dock_tab,
            diff_review_expanded: false,
            dev_panel_tab: DevPanelTab::Presets,
            terminal_open: snapshot.open_terminal,
            diff_scope: DiffScope::Uncommitted,
            selected_diff_file_id,
            focused_timeline_item_id: None,
            active_timeline_dot_idx: None,
            timeline_scrolled_up: false,
            pending_scroll_to_bottom: false,
            pending_restore_scroll_y: None,
            model_picker_focus_index: None,
            command_palette_open: false,
            command_palette_query: String::new(),
            command_palette_selected: 0,
            settings_open: false,
            settings_tab: initial_settings_tab,
            settings_search_query: String::new(),
            modules_scope: ModuleScope::Global,
            modules_selected_project_id: None,
            modules_selected_thread_id: None,
            modules_filter: ModuleFilter::All,
            modules_only_overridden: false,
            modules_search_query: String::new(),
            modules_expanded_id: None,
            modules_active_popover: None,
            modules_popup_target: None,
            modules_popup_only_overridden: false,
            modules_last_profile_sync: None,
            project_default_scenarios: HashMap::new(),
            trace_inspector: None,
            settings_code_preview_lang: "rust",
            git_modal_open: false,
            onboarding_open: false,
            onboarding_agents_expanded: true,
            onboarding_enabled_agents: vec!["Claude".into(), "QioQio Native".into()],
            onboarding_import_projects: true,
            model_picker_open: false,
            context_popover_open: false,
            model_picker_query: String::new(),
            model_picker_provider: None,
            ui_font_picker_target: None,
            ui_font_picker_query: String::new(),
            ui_font_picker_focus_index: None,
            font_inventory_generation: 0,
            composer_popup: None,
            composer_popup_query: String::new(),
            composer_popup_selected: 0,
            composer_popup_token_range: None,
            active_context_menu: None,
            attachment_preview: None,
            provider_search_query: String::new(),
            workspace_files: Vec::new(),
            file_tree_search: String::new(),
            file_tree_search_mode: FileTreeSearchMode::Name,
            file_tree_expanded_dirs: std::collections::HashSet::new(),
            file_tree_preview_path: None,
            file_tree_preview_content: None,
            diff_filter: String::new(),
            local_skills: discover_local_skills(None),
            git_branches: Vec::new(),
            git_worktrees: Vec::new(),
            branch_switcher_open: false,
            branch_switcher_query: String::new(),
            branch_create_mode: false,
            project_switcher_open: false,
            project_switcher_query: String::new(),
            env_switcher_open: false,
            env_ssh_submenu_open: false,
            draft_execution_location: ExecutionLocationKind::Local,
            draft_remote_host: None,
            new_project_modal: NewProjectModalState::default(),
            worktree_op_in_flight: false,
            recent_git_commits: Vec::new(),
            prompt_history: Vec::new(),
            prompt_history_cursor: None,
            prompt_history_draft: None,
            composer_next_suggestions: HashMap::new(),
            composer_suggestion_generation: 0,
            composer_suggestion_in_flight: HashMap::new(),
            active_agent_backend: initial_active_backend,
            thread_backends: initial_thread_backends,
            pending_agent_switch: None,
            pending_undo_confirm: None,
            local_acp_backends: probe_local_acp_backends(),
            acp_config_options: HashMap::new(),
            acp_probe_in_flight: std::collections::HashSet::new(),
            acp_probe_errors: HashMap::new(),
            disable_auto_acp_probe: false,
            toasts: Vec::new(),
            sim_generation: 1,
            sim_paused: false,
            dev_inject_tool_kind: ToolKind::Bash,
            dev_inject_tool_status: ToolStatus::Success,
            last_http_probe: None,
            last_http_error: None,
            last_db_stats,
            active_harness_bridge: None,
            active_live_turn: None,
            remote_workspace: crate::state::remote_workspace::RemoteWorkspacePool::default(),
            remote_ssh_modal: crate::state::remote_workspace::RemoteSshModalState::default(),
            desktop_remote_hub: None,
            active_turn_timings: HashMap::new(),
            compaction_in_flight: None,
            unpersisted_compaction_projections: HashMap::new(),
            pending_initial_daemon_sync: HashMap::new(),
            deferred_daemon_status: HashMap::new(),
            live_turn_env_overrides: Vec::new(),
            live_providers: Vec::new(),
            live_providers_error: None,
            selected_provider_id: initial_selected_provider,
            add_provider_open: false,
            provider_modal_tab: ProviderModalTab::ApiKey,
            editing_provider_id: None,
            provider_modal_test_result: None,
            provider_modal_testing: false,
            credential_scan_modal_open: false,
            delete_confirm_modal: None,
            add_provider_template: 0,
            add_provider_protocol: "anthropic".to_owned(),
            add_provider_error: None,
            add_provider_submitting: false,
            detected_local_credentials: Vec::new(),
            scanning_local_credentials: false,
            importing_credential_id: None,
            live_providers_loaded: false,
            auto_sync_in_flight: false,
            auto_synced_credential_ids: std::collections::HashSet::new(),
            provider_confirm_remove_id: None,
            provider_test_results: HashMap::new(),
            live_subscriptions: Vec::new(),
            pending_oauth_flow: None,
            live_model_catalog: Vec::new(),
            live_dry_run_result: None,
            live_dry_run_error: None,
            selected_request_id: None,
            live_usage: None,
            live_usage_report: None,
            live_recent_requests: Vec::new(),
            live_usage_error: None,
            discovered_sessions: Vec::new(),
            discovered_sessions_error: None,
            live_runtime_status: None,
            live_rules: Vec::new(),
            live_gateway_approvals: Vec::new(),
            live_gateway_approval_history: Vec::new(),
            live_gateway_control_error: None,
            live_agents: Vec::new(),
            live_capabilities: None,
            live_extension_pairs: Vec::new(),
            live_endpoints: Vec::new(),
            live_bypass: None,
            live_integrations_error: None,
            live_diagnostics_checks: Vec::new(),
            live_diagnostics_running: false,
            live_diagnostics_error: None,
            live_harness_doctor: None,
            live_harness_doctor_error: None,
            env_check_report: None,
            env_check_running: false,
            env_fix_busy_id: None,
            high_risk_confirm_id: None,
            runtime_consistency: None,
            runtime_consistency_checking: false,
            runtime_consistency_repairing: false,
            runtime_consistency_silent_upgrading: false,
            runtime_consistency_auto_attempted_sig: None,
            runtime_consistency_last_error: None,
            runtime_consistency_dismissed_sig: None,
            runtime_consistency_details_open: false,
            resolved_harness_bin_override: None,
        };
        store.deduplicate_empty_draft_threads();
        store.hydrate_projects_from_profile_toml();
        if !in_memory_db && !store.config.use_in_memory_db {
            store.reconcile_phantom_legacy_worktrees();
            store.refresh_persisted_thread_context_limits();
            store.reconcile_all_persisted_threads_from_runtime();
        }
        if let Ok(raw_proj) = std::env::var("QIOQIO_DESKTOP_OPEN_PROJECT")
            && let Some(dir) = resolve_existing_dir(&raw_proj)
        {
            store.add_project_from_path(&dir);
        }
        if std::env::var("QIOQIO_DESKTOP_OPEN_DIFF")
            .is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "on"))
        {
            store.right_dock_open = true;
            store.right_dock_tab = RightDockTab::Diff;
        }
        if std::env::var("QIOQIO_DESKTOP_OPEN_TREE")
            .is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "on"))
        {
            store.right_dock_open = true;
            store.right_dock_tab = RightDockTab::SessionTree;
        }
        if std::env::var("QIOQIO_DESKTOP_OPEN_TERMINAL")
            .is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "on"))
        {
            store.terminal_open = true;
        }
        if std::env::var("QIOQIO_DESKTOP_EMPTY")
            .is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "on"))
        {
            store.primary_mode = PrimaryMode::Workspace;
            store.create_thread(None, Some("新建对话".to_owned()));
        }
        if std::env::var("QIOQIO_DESKTOP_DEMO_TOASTS")
            .is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "on"))
        {
            store.push_toast(
                ToastLevel::Success,
                "Saved desktop.toml",
                Some("/home/hunter/.qioqio/desktop/desktop.toml".to_owned()),
            );
            store.push_toast(
                ToastLevel::Warning,
                "Rate limit approaching",
                Some("Upstream quota at 84% for this window".to_owned()),
            );
            store.push_toast(
                ToastLevel::Error,
                "Provider connection failed",
                Some("HTTP 401 from configured endpoint; inspect Keychain".to_owned()),
            );
        }
        if preset_handoff_demo {
            let src_tid = store
                .threads
                .iter()
                .find(|t| t.id == "th-ctrl-term")
                .map(|t| t.id.clone())
                .unwrap_or_else(|| "th-desktop-ui".to_owned());
            let payload = store.build_session_handoff_prompt(
                &src_tid,
                AgentBackend::AcpClaudeCode,
                AgentBackend::AcpCodex,
            );
            let req = PendingAgentSwitch {
                from_backend: AgentBackend::AcpClaudeCode,
                to_backend: AgentBackend::AcpCodex,
                source_thread_id: src_tid,
                source_title: "Rate limiter middleware audit".to_owned(),
                message_count: 2,
                turn_count: 1,
                preview_summary: payload.clone(),
            };
            store.active_agent_backend = AgentBackend::AcpCodex;
            let new_tid = store.create_thread(
                Some("proj-qioqio".to_owned()),
                Some("Rate limiter middleware audit · Codex".to_owned()),
            );
            store.set_thread_agent_backend(&new_tid, AgentBackend::AcpCodex);
            let _ = store.submit_session_handoff(&req, &payload);
            if let Some(items) = store.timelines.get_mut(&new_tid) {
                for item in items.iter_mut() {
                    if let TimelineItem::SessionHandoff { status, .. } = item {
                        *status = HandoffStatus::Delivered;
                    }
                    if let TimelineItem::AssistantTurn {
                        thinking,
                        work_log,
                        markdown,
                        is_streaming,
                        duration_ms,
                        tokens_in,
                        tokens_out,
                        ..
                    } = item
                    {
                        if let Some(tb) = thinking {
                            tb.is_active = false;
                            tb.expanded = false;
                            tb.duration_ms = 1_120;
                            tb.text = "Reviewed compressed context from Claude Code and inspected middleware checks.".into();
                        }
                        work_log.push(WorkLogEntry {
                            id: "wl-handoff-sub-1".into(),
                            kind: ToolKind::SubAgent,
                            title: "Delegate boundary check to Claude Code".into(),
                            target: "spawn_subagent(agent=\"claude_code\", role=\"Audit Reviewer\")".into(),
                            status: ToolStatus::Success,
                            duration_ms: 840,
                            summary: "Verified sliding window lock ordering".into(),
                            detail_output: "Checked src/rate_limit.rs".into(),
                            expanded: false,
                            diff_stats: None,
                            delegated_agent: Some(AgentBackend::AcpClaudeCode),
                        });
                        *markdown = "已接续上一会话的压缩上下文，核对了限流中间件与核心分支测试。\n\n```rust\npub fn check_window(tokens: usize, limit: usize) -> bool {\n    tokens <= limit\n}\n```".into();
                        *is_streaming = false;
                        *duration_ms = 1_960;
                        *tokens_in = 4_200;
                        *tokens_out = 185;
                    }
                }
            }
            if let Some(t) = store.threads.iter_mut().find(|t| t.id == new_tid) {
                t.status = SessionStatus::Completed;
                t.updated_at = "刚刚".into();
                t.last_activity_ms = Utc::now().timestamp_millis() - 5_000;
            }
            store.timelines.entry(new_tid.clone()).or_default().push(
                TimelineItem::UserMessage {
                    id: "u-handoff-followup".into(),
                    text: "继续补充集成测试覆盖。".into(),
                    chips: Vec::new(),
                    timestamp: "10:31".into(),
                },
            );
            store.timelines.entry(new_tid).or_default().push(
                TimelineItem::AssistantTurn {
                    id: "a-handoff-followup".into(),
                    model_id: "gpt-5.3-codex".into(),
                    agent_backend: Some(AgentBackend::AcpCodex),
                    thinking: None,
                    work_log: Vec::new(),
                    work_log_collapsed: false,
                    markdown: "已补充针对并发窗口边界的回归测试用例并验证通过。".into(),
                    segments: Vec::new(),
                    is_streaming: false,
                    duration_ms: 680,
                    tokens_in: 1_840,
                    tokens_out: 96,
                    cached_tokens: 1_200,
                    cost_usd: 0.0,
                },
            );
        }
        store.calibrate_local_missed_schedules(Utc::now().timestamp_millis());
        store.refresh_local_skills();
        store.refresh_discovered_sessions();
        if let Some(tid) = store.active_thread_id.clone() {
            store.sync_draft_execution_location_from_active_thread();
            if store.is_active_thread_no_project() {
                let _ = DesktopConfig::ensure_session_scratch_dir(&tid);
            }
        }
        store
    }

    /// Counts all currently pending approvals across both Harness tool HITL cards and Gateway
    /// capability approvals (preserving their distinct execution semantics).
    pub fn pending_approvals_count(&self) -> usize {
        let harness_pending: usize = self
            .timelines
            .values()
            .flat_map(|items| items.iter())
            .filter(|item| {
                matches!(
                    item,
                    TimelineItem::ApprovalCard {
                        resolution: None,
                        ..
                    }
                )
            })
            .count();
        harness_pending + self.live_gateway_approvals.len()
    }

    /// Collects pending Harness tool HITL items
    /// `(thread_id, card_id, tier, tool_name, target, command_preview, reason)`.
    pub fn pending_harness_approvals(
        &self,
    ) -> Vec<(ThreadId, String, ApprovalTier, String, String, String, String)> {
        let mut out = Vec::new();
        for (tid, items) in &self.timelines {
            for item in items {
                if let TimelineItem::ApprovalCard {
                    id,
                    tier,
                    tool_name,
                    target,
                    preview,
                    reason,
                    resolution: None,
                } = item
                {
                    out.push((
                        tid.clone(),
                        id.clone(),
                        *tier,
                        tool_name.clone(),
                        target.clone(),
                        preview.clone(),
                        reason.clone(),
                    ));
                }
            }
        }
        out
    }

    /// Collects resolved Harness tool HITL items for the Settings approval audit history.
    pub fn resolved_harness_approvals(
        &self,
    ) -> Vec<(ThreadId, String, ApprovalTier, String, String, ApprovalDecision)> {
        let mut out = Vec::new();
        for (tid, items) in &self.timelines {
            for item in items {
                if let TimelineItem::ApprovalCard {
                    id,
                    tier,
                    tool_name,
                    preview,
                    resolution: Some(decision),
                    ..
                } = item
                {
                    out.push((
                        tid.clone(),
                        id.clone(),
                        *tier,
                        tool_name.clone(),
                        preview.clone(),
                        *decision,
                    ));
                }
            }
        }
        out
    }

    pub fn active_thread(&self) -> Option<&Thread> {
        let id = self.active_thread_id.as_ref()?;
        self.threads.iter().find(|t| &t.id == id)
    }

    pub fn active_thread_mut(&mut self) -> Option<&mut Thread> {
        let id = self.active_thread_id.clone()?;
        self.threads.iter_mut().find(|t| t.id == id)
    }

    pub fn active_project(&self) -> Option<&Project> {
        let thread = self.active_thread()?;
        self.projects
            .iter()
            .find(|p| p.id == thread.project_id && !p.is_no_project_sentinel())
    }

    /// Iterates over all user-facing projects, excluding the internal `NO_PROJECT_ID` sentinel.
    pub fn user_projects(&self) -> impl Iterator<Item = &Project> {
        self.projects.iter().filter(|p| !p.is_no_project_sentinel())
    }

    /// Returns `true` when the active thread is working without a project (`NO_PROJECT_ID`).
    #[must_use]
    pub fn is_active_thread_no_project(&self) -> bool {
        self.active_thread()
            .is_some_and(|t| t.project_id == NO_PROJECT_ID)
    }

    /// Ensures the hidden `NO_PROJECT_ID` sentinel project row exists in memory and SQLite so
    /// project-free threads satisfy the `threads.project_id` foreign-key constraint cleanly.
    pub fn ensure_no_project_sentinel(&mut self) {
        if !self.projects.iter().any(Project::is_no_project_sentinel) {
            let sentinel = Project::no_project_sentinel();
            let _ = self.db.upsert_project(&sentinel);
            self.projects.push(sentinel);
        }
    }

    pub fn active_timeline(&self) -> &[TimelineItem] {
        self.active_thread_id
            .as_ref()
            .and_then(|id| self.timelines.get(id))
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }

    pub fn active_diffs(&self) -> &[DiffFile] {
        self.active_thread_id
            .as_ref()
            .and_then(|id| self.diffs.get(id))
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }

    pub fn active_queued(&self) -> &[QueuedMessage] {
        self.active_thread_id
            .as_ref()
            .and_then(|id| self.queued_messages.get(id))
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }

    pub fn current_snapshot(&self) -> WorkspaceSnapshot {
        WorkspaceSnapshot {
            projects: self.projects.clone(),
            threads: self.threads.clone(),
            active_thread_id: self.active_thread_id.clone(),
            timelines: self.timelines.clone(),
            diffs: self.diffs.clone(),
            queued_messages: self.queued_messages.clone(),
            open_diff_panel: self.right_dock_open && self.right_dock_tab == RightDockTab::Diff,
            open_terminal: self.terminal_open,
        }
    }

    /// Reads the local `qioqiod` hosted-session discovery snapshot (`qioqiod-sessions.json`)
    /// into `discovered_sessions` without blocking on network IO.
    pub fn refresh_discovered_sessions(&mut self) -> usize {
        let path = self.config.resolve_session_registry_path();
        if !path.exists() {
            self.discovered_sessions.clear();
            self.discovered_sessions_error = None;
            return 0;
        }
        match qioqio_daemon::HostedSessionsSnapshot::read_from_path(&path) {
            Ok(snapshot) => {
                self.discovered_sessions = snapshot.sessions;
                self.discovered_sessions_error = None;
                self.discovered_sessions.len()
            }
            Err(err) => {
                self.discovered_sessions.clear();
                self.discovered_sessions_error = Some(err.to_string());
                0
            }
        }
    }

    /// Selects or creates a dedicated thread bound to a live `qioqiod`-hosted Harness session.
    pub fn ensure_live_session_thread(&mut self, session_id: &str) -> ThreadId {
        let title = format!("Live · {session_id}");
        if let Some(existing) = self
            .threads
            .iter()
            .find(|t| t.title == title)
            .map(|t| t.id.clone())
        {
            self.select_thread(&existing);
            return existing;
        }
        self.create_thread(None, Some(title))
    }

    pub fn refresh_db_stats(&mut self) {
        if let Ok(stats) = self.db.stats() {
            self.last_db_stats = stats;
        }
    }

    pub fn push_toast(&mut self, level: ToastLevel, title: impl Into<String>, detail: Option<String>) {
        let id = Uuid::new_v4().to_string();
        let title_s = title.into();
        tracing::info!(?level, title = %title_s, "toast notification");
        if let Some(pos) = self
            .toasts
            .iter()
            .position(|t| t.level == level && t.title == title_s && t.detail == detail)
        {
            let mut existing = self.toasts.remove(pos);
            existing.repeat_count = existing.repeat_count.saturating_add(1);
            existing.id = id;
            self.toasts.push(existing);
            return;
        }
        self.toasts.push(ToastMessage {
            id,
            level,
            title: title_s,
            detail,
            repeat_count: 1,
        });
        if self.toasts.len() > 4 {
            self.toasts.remove(0);
        }
    }

    pub fn dismiss_toast(&mut self, id: &str) {
        self.toasts.retain(|t| t.id != id);
    }

    pub fn clear_toasts(&mut self) {
        self.toasts.clear();
    }

    pub fn apply_preset(&mut self, preset: PresetId) {
        self.sim_generation += 1;
        self.sim_paused = false;
        self.current_preset = preset;
        let snap = build_preset_snapshot(preset);
        let _ = self.db.seed_snapshot(&snap);
        self.projects = snap.projects;
        self.threads = snap.threads;
        self.active_thread_id = snap.active_thread_id;
        self.clear_composer_drafts();
        self.timelines = snap.timelines;
        self.diffs = snap.diffs;
        self.queued_messages = snap.queued_messages;
        self.thread_backends = self
            .threads
            .iter()
            .map(|t| (t.id.clone(), t.agent_backend))
            .collect();
        self.active_agent_backend = self
            .active_thread_id
            .as_deref()
            .map(|tid| self.thread_agent_backend(tid))
            .unwrap_or_default();
        if snap.open_diff_panel {
            self.right_dock_open = true;
            self.right_dock_tab = RightDockTab::Diff;
        }
        if snap.open_terminal {
            self.terminal_open = true;
        }
        self.selected_diff_file_id = self.active_diffs().first().map(|f| f.id.clone());
        self.focused_timeline_item_id = None;
        self.active_timeline_dot_idx = None;
        self.timeline_scrolled_up = false;
        self.pending_scroll_to_bottom = true;
        self.refresh_db_stats();
        tracing::info!(preset = preset.title(), "loaded mock preset");
        self.push_toast(
            ToastLevel::Info,
            format!("Preset: {}", preset.title()),
            Some(preset.description().to_string()),
        );
    }

    /// Loads developer showcase mock data into the workbench (gated behind `QIOQIO_DEV_MOCK=1` in UI).
    pub fn load_mock_showcase(&mut self) {
        self.apply_preset(PresetId::IdleWorkspace);
    }

    /// Resets the workspace back to a clean empty real-user state (zero mock projects/threads/diffs).
    pub fn reset_to_clean_workspace(&mut self) {
        self.sim_generation += 1;
        self.sim_paused = false;
        let empty = WorkspaceSnapshot {
            projects: Vec::new(),
            threads: Vec::new(),
            active_thread_id: None,
            timelines: HashMap::new(),
            diffs: HashMap::new(),
            queued_messages: HashMap::new(),
            open_diff_panel: false,
            open_terminal: false,
        };
        let _ = self.db.seed_snapshot(&empty);
        self.projects.clear();
        self.threads.clear();
        self.active_thread_id = None;
        self.clear_composer_drafts();
        self.timelines.clear();
        self.diffs.clear();
        self.queued_messages.clear();
        self.thread_backends.clear();
        self.active_agent_backend = AgentBackend::Native;
        self.selected_diff_file_id = None;
        self.focused_timeline_item_id = None;
        self.active_timeline_dot_idx = None;
        self.timeline_scrolled_up = false;
        self.nav_history.clear();
        self.nav_index = 0;
        self.refresh_db_stats();
        self.push_toast(
            ToastLevel::Info,
            "Workspace Reset",
            Some("Cleared mock data; ready for real local projects.".into()),
        );
    }

    /// Records dynamically discovered ACP `configOptions` for the given executor id (or active backend).
    pub fn record_acp_capabilities(
        &mut self,
        executor_id: &str,
        options: Vec<AcpDynamicConfigOption>,
    ) {
        if options.is_empty() {
            return;
        }
        let lower = executor_id.to_ascii_lowercase();
        let backend = if lower.contains("zcode") {
            AgentBackend::AcpZcode
        } else if lower.contains("antigravity") || lower.contains("agy") {
            AgentBackend::AcpAntigravity
        } else if lower.contains("claude") {
            AgentBackend::AcpClaudeCode
        } else if lower.contains("codex") {
            AgentBackend::AcpCodex
        } else if lower.contains("pi") {
            AgentBackend::AcpPi
        } else {
            self.active_agent_backend
        };
        self.acp_config_options.insert(backend, options);
        self.acp_probe_errors.remove(&backend);
        self.sync_active_thread_model_for_acp(backend);
        self.reconcile_active_reasoning_effort();
    }

    /// Returns the number of live probed model choices for `backend` (`0` if unprobed).
    pub fn acp_probed_model_count(&self, backend: AgentBackend) -> usize {
        self.acp_config_options
            .get(&backend)
            .and_then(|opts| {
                opts.iter().find(|o| {
                    o.category
                        .as_deref()
                        .is_some_and(|c| c.eq_ignore_ascii_case("model"))
                        || o.id.eq_ignore_ascii_case("model")
                })
            })
            .map_or(0, |opt| opt.choices.len())
    }

    /// Loads a bounded UTF-8 preview for `rel_path` inside the active workspace (for File Tree drawer).
    pub fn open_file_tree_preview(&mut self, rel_path: &str) {
        self.file_tree_preview_path = Some(rel_path.to_owned());
        if rel_path.contains("..") || std::path::Path::new(rel_path).is_absolute() {
            self.file_tree_preview_content =
                Some("// Preview blocked: path must remain inside active workspace.".to_owned());
            return;
        }
        let Some(workdir) = self.active_workdir() else {
            self.file_tree_preview_content =
                Some("// No active local workspace folder attached to this project.".to_owned());
            return;
        };
        let target = workdir.join(rel_path);
        match std::fs::read(&target) {
            Ok(bytes) => {
                let capped = &bytes[..bytes.len().min(32 * 1024)];
                let text = String::from_utf8_lossy(capped);
                let lines: Vec<&str> = text.lines().take(180).collect();
                let mut joined = lines.join("\n");
                if bytes.len() > 32 * 1024 {
                    joined.push_str("\n// … truncated at 32 KB");
                }
                self.file_tree_preview_content = Some(joined);
            }
            Err(_) => {
                self.file_tree_preview_content = Some(format!(
                    "// Virtual/uncommitted path: {rel_path}\n// Ready to @mention in composer."
                ));
            }
        }
    }

    /// Synchronizes the active thread's `model_id` to an ACP backend's live advertised model
    /// (`currentValue` or first live choice) whenever the active backend is `backend` and the
    /// thread currently holds a stale or non-ACP model ID.
    pub fn sync_active_thread_model_for_acp(&mut self, backend: AgentBackend) {
        if backend == AgentBackend::Native || self.active_agent_backend != backend {
            return;
        }
        let Some(opts) = self.acp_config_options.get(&backend) else {
            return;
        };
        let Some(model_opt) = opts.iter().find(|o| {
            o.category
                .as_deref()
                .is_some_and(|c| c.eq_ignore_ascii_case("model"))
                || o.id.eq_ignore_ascii_case("model")
        }) else {
            return;
        };
        if model_opt.choices.is_empty() {
            return;
        }
        let current_model = self
            .active_thread()
            .map(|t| t.model_id.clone())
            .unwrap_or_default();
        if model_opt.choices.iter().any(|c| c.value == current_model)
            || (backend != AgentBackend::AcpAntigravity
                && !current_model.trim().is_empty()
                && self.has_gateway_pool_model(&current_model))
        {
            self.reconcile_active_reasoning_effort();
            return;
        }
        let preferred = model_opt
            .current_value
            .as_deref()
            .filter(|cv| model_opt.choices.iter().any(|c| c.value == *cv))
            .map(str::to_owned)
            .unwrap_or_else(|| model_opt.choices[0].value.clone());
        self.set_active_model_with_close(&preferred, false);
    }

    /// Resolves the model ID recorded onto a newly dispatched turn for `(thread_id, backend)`.
    /// For Native, returns the thread's configured model (or default).
    /// For ACP backends, only returns a model advertised by that backend's live `configOptions`;
    /// never leaks Native's default `claude-sonnet-4-5` onto a Codex/Antigravity/ZCode ACP turn.
    #[must_use]
    pub fn effective_turn_model_id(&self, thread_id: &str, backend: AgentBackend) -> String {
        let raw = self
            .threads
            .iter()
            .find(|t| t.id == thread_id)
            .map(|t| t.model_id.as_str())
            .unwrap_or("")
            .trim();
        if backend == AgentBackend::Native {
            if raw.is_empty() {
                return self.config.default_model_id.clone();
            }
            return raw.to_owned();
        }
        if backend != AgentBackend::AcpAntigravity
            && !raw.is_empty()
            && self.has_gateway_pool_model(raw)
        {
            return raw.to_owned();
        }
        let live_opts = self.acp_config_options.get(&backend).and_then(|opts| {
            opts.iter().find(|o| {
                o.category
                    .as_deref()
                    .is_some_and(|c| c.eq_ignore_ascii_case("model"))
                    || o.id.eq_ignore_ascii_case("model")
            })
        });
        let Some(model_opt) = live_opts else {
            return String::new();
        };
        if !raw.is_empty() && model_opt.choices.iter().any(|c| c.value == raw) {
            return raw.to_owned();
        }
        model_opt
            .current_value
            .as_deref()
            .filter(|cv| model_opt.choices.iter().any(|c| c.value == *cv))
            .map(str::to_owned)
            .or_else(|| model_opt.choices.first().map(|c| c.value.clone()))
            .unwrap_or_default()
    }

    /// Returns the currently resolved active UI locale (`QIOQIO_LANG` / OS locale when `System`).
    #[must_use]
    pub fn active_locale(&self) -> Locale {
        self.config.language.resolve()
    }

    /// Switches UI language preference immediately and persists it silently to `desktop.toml`.
    pub fn set_language(&mut self, pref: LanguagePreference) {
        self.config.language = pref;
        self.config.language.resolve().sync_gpui_kit();
        let _ = self.config.save(&self.config_path);
    }

    /// Switches sidebar project grouping mode (`ByProject` / `ChronologicalList`) and persists immediately.
    pub fn set_sidebar_organize_mode(&mut self, mode: crate::domain::SidebarOrganizeMode) {
        self.config.sidebar_organize_mode = mode;
        let _ = self.config.save(&self.config_path);
    }

    /// Switches sidebar thread sort order (`RecentlyUpdated` / `Created`) and persists immediately.
    pub fn set_sidebar_sort_order(&mut self, order: crate::domain::SidebarSortOrder) {
        self.config.sidebar_sort_order = order;
        let _ = self.config.save(&self.config_path);
    }

    /// Toggles per-project "Show more" / "Show less" thread pagination in the grouped sidebar.
    pub fn toggle_project_list_expanded(&mut self, project_id: &str) {
        if !self.expanded_project_lists.remove(project_id) {
            self.expanded_project_lists.insert(project_id.to_owned());
        }
    }

    /// Opens the ChatGPT/Codex-style centered Quick Search & Command Palette modal.
    pub fn open_quick_search(&mut self) {
        self.command_palette_open = true;
        self.command_palette_query.clear();
        self.command_palette_selected = 0;
    }

    /// Closes the Quick Search & Command Palette modal and clears transient selection state.
    pub fn close_quick_search(&mut self) {
        self.command_palette_open = false;
        self.command_palette_selected = 0;
    }

    /// Persists the interface font size (`14.0..=20.0`, default `16.0`).
    pub fn set_ui_font_size(&mut self, size: f32) {
        let clamped = if size.is_finite() {
            (size.clamp(UI_FONT_SIZE_MIN, UI_FONT_SIZE_MAX) * 2.0).round() / 2.0
        } else {
            crate::infra::config::UI_FONT_SIZE_DEFAULT
        };
        self.config.font_size_ui = clamped;
        let _ = self.config.save(&self.config_path);
    }

    /// Switches the UI font strategy (`Auto` / `System` / `Unified` / `Custom`) while preserving
    /// previously saved custom Latin/CJK family choices.
    pub fn set_ui_font_mode(&mut self, mode: UiFontMode) {
        self.config.ui_typography.mode = mode;
        if mode != UiFontMode::Custom {
            self.ui_font_picker_target = None;
            self.ui_font_picker_query.clear();
            self.ui_font_picker_focus_index = None;
        }
        let _ = self.config.save(&self.config_path);
    }

    /// Sets the custom Latin UI font family independently of `cjk_font_family` and persists silently.
    pub fn set_ui_latin_font(&mut self, family: Option<String>) {
        self.config.ui_typography.latin_font_family = family
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty());
        if self.config.ui_typography.latin_font_family.is_some() {
            self.config.ui_typography.mode = UiFontMode::Custom;
        }
        let _ = self.config.save(&self.config_path);
    }

    /// Sets the custom Simplified Chinese UI font family independently of `latin_font_family` and persists silently.
    pub fn set_ui_cjk_font(&mut self, family: Option<String>) {
        self.config.ui_typography.cjk_font_family = family
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty());
        if self.config.ui_typography.cjk_font_family.is_some() {
            self.config.ui_typography.mode = UiFontMode::Custom;
        }
        let _ = self.config.save(&self.config_path);
    }

    /// Resets UI typography to default (`Custom` with auto-resolved platform Latin/CJK) and UI font size (`16px`)
    /// without modifying code font or theme.
    pub fn reset_ui_typography_defaults(&mut self) {
        self.config.ui_typography = UiTypographySettings::default();
        self.config.font_size_ui = crate::infra::config::UI_FONT_SIZE_DEFAULT;
        self.ui_font_picker_target = None;
        self.ui_font_picker_query.clear();
        self.ui_font_picker_focus_index = None;
        let _ = self.config.save(&self.config_path);
    }

    /// Persists the independent code syntax highlighting theme (`Auto` or explicit `tm-themes` entry).
    pub fn set_code_theme(&mut self, pref: CodeThemePreference) {
        self.config.code_theme = pref;
        let _ = self.config.save(&self.config_path);
    }

    /// Persists the preferred monospace font family (`None` = auto-detect installed font).
    pub fn set_code_font_family(&mut self, family: Option<String>) {
        self.config.code_font_family = family
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let _ = self.config.save(&self.config_path);
    }

    /// Persists the independent code font size (`11.0..=18.0`, default `13.5px`).
    pub fn set_code_font_size(&mut self, size: f32) {
        let clamped = if size.is_finite() {
            (size.clamp(CODE_FONT_SIZE_MIN, CODE_FONT_SIZE_MAX) * 2.0).round() / 2.0
        } else {
            crate::infra::config::CODE_FONT_SIZE_DEFAULT
        };
        self.config.font_size_code = clamped;
        let _ = self.config.save(&self.config_path);
    }

    /// Returns whether `model_id` is pinned in the user's favorite models list.
    #[must_use]
    pub fn is_favorite_model(&self, model_id: &str) -> bool {
        self.config
            .favorite_model_ids
            .iter()
            .any(|id| id == model_id)
    }

    /// Toggles `model_id` inside `config.favorite_model_ids` and persists silently.
    pub fn toggle_favorite_model(&mut self, model_id: &str) -> bool {
        let now_fav = if let Some(pos) = self
            .config
            .favorite_model_ids
            .iter()
            .position(|id| id == model_id)
        {
            self.config.favorite_model_ids.remove(pos);
            false
        } else {
            self.config.favorite_model_ids.push(model_id.to_owned());
            true
        };
        let _ = self.config.save(&self.config_path);
        now_fav
    }

    /// Returns real supported reasoning effort levels for the active thread's `(AgentBackend, model_id)`.
    #[must_use]
    pub fn active_supported_reasoning_efforts(&self) -> Option<ReasoningEffortSupport> {
        let backend = self.active_agent_backend;
        let model_id = self
            .active_thread()
            .map(|t| t.model_id.as_str())
            .unwrap_or_else(|| {
                if backend == AgentBackend::Native {
                    self.config.default_model_id.as_str()
                } else {
                    ""
                }
            });
        let opts = self
            .acp_config_options
            .get(&backend)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        supported_reasoning_efforts(backend, model_id, opts)
    }

    /// Re-validates the active thread's `reasoning_effort` against the currently selected
    /// `(AgentBackend, model_id)` so unsupported efforts are never sent or shown as active.
    pub fn reconcile_active_reasoning_effort(&mut self) {
        let Some(support) = self.active_supported_reasoning_efforts() else {
            return;
        };
        self.update_active_thread(|t| {
            if !support.levels.contains(&t.reasoning_effort) {
                t.reasoning_effort = support.default;
            }
        });
    }

    /// Persists the window close behavior (`Quit` vs `HideToBackground`).
    pub fn set_close_behavior(&mut self, behavior: WindowCloseBehavior) {
        self.config.close_behavior = behavior;
        let _ = self.config.save(&self.config_path);
    }

    /// Persists whether M6 complexity-aware adaptive plugin routing (`QIOQIO_ADAPTIVE_PLUGINS=1`)
    /// is enabled for live Harness turns.
    pub fn set_adaptive_plugin_routing(&mut self, enabled: bool) {
        self.config.adaptive_plugin_routing = enabled;
        let _ = self.config.save(&self.config_path);
    }

    /// Distills the active thread into a reusable local `SKILL.md` under
    /// `<active_workdir>/.qioqio/skills/<slug>/SKILL.md` (or `$QIOQIO_HOME/skills/<slug>/SKILL.md`),
    /// then refreshes `local_skills` so `$<slug>` is immediately available in Composer.
    pub fn distill_active_thread_to_skill(&mut self, raw_name: &str) -> Result<PathBuf, String> {
        let slug: String = raw_name
            .trim()
            .to_ascii_lowercase()
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                    c
                } else {
                    '-'
                }
            })
            .collect::<String>()
            .trim_matches('-')
            .to_owned();
        if slug.is_empty() {
            return Err("Usage: /distill <skill-name> (alphanumeric/hyphens)".to_owned());
        }
        let timeline = self.active_timeline().to_vec();
        if timeline.is_empty() {
            return Err("Active thread is empty; run a conversation before distilling.".to_owned());
        }
        let thread_title = self
            .active_thread()
            .map(|t| t.title.clone())
            .unwrap_or_else(|| slug.clone());
        let desc = format!("Distilled from QioQio thread: {}", thread_title.replace('"', "'"));

        let mut body = format!(
            "---\nname: {slug}\ndescription: \"{desc}\"\n---\n\n# {slug}\n\nDistilled workflow captured from QioQio Desktop thread `{thread_title}`.\n\n## Steps & Verified Findings\n\n"
        );
        for item in &timeline {
            match item {
                TimelineItem::UserMessage { text, .. } if !text.trim().is_empty() => {
                    body.push_str("### Task\n");
                    body.push_str(text.trim());
                    body.push_str("\n\n");
                }
                TimelineItem::AssistantTurn { markdown, .. } if !markdown.trim().is_empty() => {
                    body.push_str("### Outcome\n");
                    body.push_str(markdown.trim());
                    body.push_str("\n\n");
                }
                _ => {}
            }
        }

        let base_dir = self
            .active_workdir()
            .map(|wd| wd.join(".qioqio").join("skills"))
            .unwrap_or_else(|| {
                let home = std::env::var("QIOQIO_HOME")
                    .ok()
                    .filter(|s| !s.trim().is_empty())
                    .map(PathBuf::from)
                    .unwrap_or_else(|| {
                        DesktopConfig::desktop_home_dir()
                            .parent()
                            .map(PathBuf::from)
                            .unwrap_or_else(DesktopConfig::desktop_home_dir)
                    });
                home.join("skills")
            });
        let skill_dir = base_dir.join(&slug);
        std::fs::create_dir_all(&skill_dir)
            .map_err(|e| format!("failed creating {}: {e}", skill_dir.display()))?;
        let skill_path = skill_dir.join("SKILL.md");
        std::fs::write(&skill_path, body)
            .map_err(|e| format!("failed writing {}: {e}", skill_path.display()))?;
        self.refresh_local_skills();
        self.push_toast(
            ToastLevel::Success,
            format!("Distilled ${slug}"),
            Some(skill_path.display().to_string()),
        );
        Ok(skill_path)
    }

    /// Persists whether local `qioqiod` should be auto-started on desktop launch.
    pub fn set_auto_start_daemon(&mut self, enabled: bool) {
        self.config.auto_start_daemon = enabled;
        let _ = self.config.save(&self.config_path);
    }

    /// Returns the persistent per-thread Harness session directory for `tid`.
    #[must_use]
    pub fn thread_session_dir(&self, tid: &str) -> PathBuf {
        let safe_tid: String = tid
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        let base = self
            .config_path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .map(std::path::Path::to_path_buf)
            .unwrap_or_else(DesktopConfig::desktop_home_dir);
        base.join("sessions").join(if safe_tid.is_empty() {
            "default"
        } else {
            &safe_tid
        })
    }

    /// Returns the persistent per-thread Harness session directory (`<desktop_home>/sessions/<tid>`).
    #[must_use]
    pub fn active_thread_session_dir(&self) -> Option<PathBuf> {
        self.active_thread_id
            .as_deref()
            .map(|tid| self.thread_session_dir(tid))
    }

    /// Reads real event-tree history from the active thread's `events.jsonl`, if present.
    #[must_use]
    pub fn active_thread_session_events(&self) -> Vec<SessionEventSummary> {
        self.active_thread_session_dir()
            .map(|dir| load_thread_session_events(&dir))
            .unwrap_or_default()
    }

    /// Reads real `BlackboardStore` entries from the active workspace or session directory.
    #[must_use]
    pub fn active_blackboard_entries(&self) -> Vec<BlackboardEntrySummary> {
        let wd = self.active_workdir();
        let sd = self.active_thread_session_dir();
        load_workspace_blackboard_entries(wd.as_deref(), sd.as_deref())
    }

    /// Re-scans local `SKILL.md` files under the active workspace and `$QIOQIO_HOME/skills`.
    pub fn refresh_local_skills(&mut self) {
        let wd = self.active_workdir();
        self.local_skills = discover_local_skills(wd.as_deref());
        self.recent_git_commits = wd
            .as_deref()
            .map(|d| git_recent_commits(d, 10))
            .unwrap_or_default();
    }

    /// Appends a `key=value` (or free-form note) entry into the workspace/session `blackboard.jsonl`.
    pub fn add_blackboard_note(&mut self, raw: &str) -> bool {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return false;
        }
        let (key, val) = if let Some((k, v)) = trimmed.split_once('=') {
            (k.trim().to_owned(), v.trim().to_owned())
        } else {
            let stamp = Utc::now().format("%H%M%S");
            (format!("note/{stamp}"), trimmed.to_owned())
        };
        let wd = self.active_workdir();
        let sd = self.active_thread_session_dir();
        match append_workspace_blackboard_entry(wd.as_deref(), sd.as_deref(), &key, &val) {
            Ok(_) => {
                self.push_toast(
                    ToastLevel::Success,
                    format!("Blackboard updated: {key}"),
                    Some(val),
                );
                true
            }
            Err(err) => {
                self.push_toast(ToastLevel::Warning, "Blackboard write failed", Some(err));
                false
            }
        }
    }

    /// Creates a real new local Git repository under `$QIOQIO_HOME/projects/<name>` (or
    /// `~/qioqio-projects/<name>`) and opens it directly in the workspace.
    pub fn create_new_git_project(&mut self, raw_name: &str) {
        let base_dir = std::env::var("HOME")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .map(|h| PathBuf::from(h).join("qioqio-projects"))
            .unwrap_or_else(|| DesktopConfig::desktop_home_dir().join("projects"));
        match git_init_new_project(&base_dir, raw_name) {
            Ok(dir) => {
                self.add_project_from_path(&dir);
            }
            Err(err) => {
                self.push_toast(
                    ToastLevel::Error,
                    "Failed creating Git project",
                    Some(err),
                );
            }
        }
    }

    /// Saves a remote daemon WebSocket (`ws://`/`wss://`) or native SSH (`ssh://`) target
    /// (never writes plaintext tokens or passwords into `desktop.toml`).
    pub fn add_remote_daemon_profile(&mut self, name: String, endpoint_url: String) -> bool {
        let trimmed_url = endpoint_url.trim().to_owned();
        if trimmed_url.starts_with("ssh://") {
            if let Err(err) = qioqio_daemon::SshTarget::parse(&trimmed_url) {
                self.push_toast(
                    ToastLevel::Warning,
                    "Invalid SSH Target",
                    Some(err.to_string()),
                );
                return false;
            }
        } else if !trimmed_url.starts_with("ws://") && !trimmed_url.starts_with("wss://") {
            self.push_toast(
                ToastLevel::Warning,
                "Invalid Remote Endpoint URL",
                Some("Expected ssh://user@host/path, ws://..., or wss://...".into()),
            );
            return false;
        }
        let clean_name = if name.trim().is_empty() {
            trimmed_url.clone()
        } else {
            name.trim().to_owned()
        };
        if let Some(existing) = self
            .config
            .remote_daemons
            .iter_mut()
            .find(|r| r.ws_url == trimmed_url)
        {
            existing.name = clean_name;
        } else {
            self.config.remote_daemons.push(RemoteDaemonProfile {
                name: clean_name,
                ws_url: trimmed_url,
                token_env_var: None,
                remote_binary: None,
            });
        }
        let _ = self.config.save(&self.config_path);
        true
    }

    /// Removes a saved remote daemon profile by index and persists `desktop.toml`.
    pub fn remove_remote_daemon_profile(&mut self, idx: usize) {
        if idx < self.config.remote_daemons.len() {
            self.config.remote_daemons.remove(idx);
            let _ = self.config.save(&self.config_path);
        }
    }

    /// Rewinds the active thread's persistent `JsonlTreeEventLog` head to `event_id`.
    pub fn rewind_active_thread_to_event(&mut self, event_id: &str) -> bool {
        let Some(dir) = self.active_thread_session_dir() else {
            return false;
        };
        match rollback_thread_session_to(&self.runtime, &dir, event_id) {
            Ok(()) => {
                if let Some(tid) = self.active_thread_id.clone() {
                    self.reconcile_thread_projection_from_runtime(&tid);
                }
                self.push_toast(
                    ToastLevel::Success,
                    "Session Tree Rewound",
                    Some(format!("Head moved to event {event_id}")),
                );
                true
            }
            Err(err) => {
                self.push_toast(ToastLevel::Error, "Session Rewind Failed", Some(err));
                false
            }
        }
    }

    /// Returns dynamically discovered ACP model choices for a specific `backend`, if any.
    #[must_use]
    pub fn dynamic_acp_models_for_backend(&self, backend: AgentBackend) -> Vec<AcpConfigChoice> {
        let Some(opts) = self.acp_config_options.get(&backend) else {
            return Vec::new();
        };
        opts.iter()
            .find(|o| {
                o.category
                    .as_deref()
                    .is_some_and(|c| c.eq_ignore_ascii_case("model"))
                    || o.id.eq_ignore_ascii_case("model")
            })
            .map(|o| o.choices.clone())
            .unwrap_or_default()
    }

    /// Returns dynamically discovered ACP model choices for the currently active backend, if any.
    #[must_use]
    pub fn dynamic_acp_models_for_active_backend(&self) -> Vec<AcpConfigChoice> {
        self.dynamic_acp_models_for_backend(self.active_agent_backend)
    }

    /// Returns `true` when `raw_model_id` is backed by a ready non-Antigravity provider or OAuth
    /// subscription in the unified `qioqiod` Gateway pool.
    #[must_use]
    pub fn has_gateway_pool_model(&self, raw_model_id: &str) -> bool {
        let clean = raw_model_id.trim();
        if clean.is_empty()
            || crate::infra::env_check::is_forbidden_abuse_provider_id(clean)
        {
            return false;
        }
        let mut ready_ids = std::collections::HashSet::new();
        for p in &self.live_providers {
            if p.enabled
                && !p.health.eq_ignore_ascii_case("down")
                && (p.key_stored || p.is_local())
                && !crate::infra::env_check::is_forbidden_abuse_provider_id(&p.id)
                && !crate::infra::env_check::is_forbidden_abuse_provider_id(&p.name)
            {
                ready_ids.insert(p.id.as_str());
                if p.discovered_models
                    .as_ref()
                    .is_some_and(|ms| ms.iter().any(|m| m == clean))
                {
                    return true;
                }
            }
        }
        for s in &self.live_subscriptions {
            if s.enabled
                && s.token_stored
                && !crate::infra::env_check::is_forbidden_abuse_provider_id(&s.id)
                && !crate::infra::env_check::is_forbidden_abuse_provider_id(&s.adapter_id)
            {
                ready_ids.insert(s.id.as_str());
                ready_ids.insert(s.adapter_id.as_str());
                if s.available_models.iter().any(|m| m == clean)
                    || s.discovered_models
                        .iter()
                        .any(|m| m.available && m.id == clean)
                {
                    return true;
                }
            }
        }
        !ready_ids.is_empty()
            && self.live_model_catalog.iter().any(|m| {
                m.enabled
                    && m.id == clean
                    && (m.providers.is_empty()
                        || m.providers.iter().any(|pid| ready_ids.contains(pid.as_str())))
            })
    }

    /// Finds the non-Antigravity ACP backend that natively owns `raw_model_id` (for example
    /// ZCode's `account:bigmodel-individual-coding-plan\GLM-5.3-Flash`).
    /// Hard redline: NEVER returns `AgentBackend::AcpAntigravity`.
    #[must_use]
    pub fn find_cross_acp_model_owner(&self, raw_model_id: &str) -> Option<AgentBackend> {
        let clean = raw_model_id.trim();
        if clean.is_empty()
            || crate::infra::env_check::is_forbidden_abuse_provider_id(clean)
        {
            return None;
        }
        [
            AgentBackend::AcpZcode,
            AgentBackend::AcpClaudeCode,
            AgentBackend::AcpCodex,
            AgentBackend::AcpPi,
        ]
        .into_iter()
        .find(|&backend| {
            self.dynamic_acp_models_for_backend(backend)
                .iter()
                .any(|c| c.value == clean)
        })
    }

    /// Heals legacy persisted threads that stored fabricated `.worktrees/<slug>` relative paths
    /// without a real directory on disk back to `WorkspaceStrategy::Local`.
    /// Real worktrees (absolute or existing on disk) are preserved untouched.
    pub fn reconcile_phantom_legacy_worktrees(&mut self) -> usize {
        let proj_roots: HashMap<String, PathBuf> = self
            .projects
            .iter()
            .filter_map(|p| resolve_existing_dir(&p.root_path).map(|d| (p.id.clone(), d)))
            .collect();
        let mut healed = 0usize;
        for t in &mut self.threads {
            let is_phantom = match &t.workspace_strategy {
                WorkspaceStrategy::Worktree { path, .. } if path.starts_with(".worktrees/") => {
                    let exists = resolve_existing_dir(path).is_some()
                        || proj_roots
                            .get(&t.project_id)
                            .is_some_and(|root| root.join(path).is_dir());
                    !exists
                }
                _ => false,
            };
            if is_phantom {
                t.workspace_strategy = WorkspaceStrategy::Local;
                let _ = self.db.upsert_thread(t);
                healed += 1;
            }
        }
        if healed > 0 {
            tracing::info!(
                healed,
                "reconciled phantom legacy .worktrees/* threads back to Local"
            );
        }
        healed
    }
}
