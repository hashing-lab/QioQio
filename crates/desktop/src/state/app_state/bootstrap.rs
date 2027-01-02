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
            "assets" => PrimaryMode::Assets,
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
            "skill" | "skills" => SettingsTab::Skills,
            "mcp" | "mcp-servers" | "mcp_servers" => SettingsTab::Mcp,
            "extensions" | "integrations" | "agents" => SettingsTab::Extensions,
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
        let mut workspace_storage_error = None;
        let wanted_memory = in_memory_db || config.use_in_memory_db;
        let mut db = if wanted_memory {
            DesktopDb::open_in_memory().expect("in-memory sqlite db")
        } else {
            match DesktopDb::open_file(&db_path) {
                Ok(db) => db,
                Err(err) => {
                    workspace_storage_error = Some(err.to_string());
                    DesktopDb::open_in_memory().expect("in-memory recovery sqlite db")
                }
            }
        };

        let explicit_preset_env = std::env::var("QIOQIO_DESKTOP_PRESET")
            .ok()
            .filter(|v| !v.trim().is_empty());
        let loaded_workspace = match db.load_workspace() {
            Ok(snapshot) => snapshot,
            Err(err) => {
                if !wanted_memory {
                    // Never write a newly initialized workspace over unreadable history.
                    workspace_storage_error = Some(err.to_string());
                    db = DesktopDb::open_in_memory().expect("in-memory recovery sqlite db");
                }
                None
            }
        };
        if let Some(err) = &workspace_storage_error {
            tracing::error!(%err, path = %db_path.display(), "workspace unavailable; recovery mode");
        }
        let snapshot = match loaded_workspace {
            Some(mut loaded) => {
                // On cold startup against a persisted on-disk DB, no local streaming subprocesses
                // are running yet; settle any stale `is_streaming: true` turns left by a previous
                // interrupted run, mark those threads `resume_pending = true` so the user (or
                // auto-resume) can continue seamlessly, and keep placeholders until `events.jsonl`
                // reconciliation hydrates any unpersisted steps.
                if !wanted_memory && explicit_preset_env.is_none() {
                    let mut interrupted_tids = std::collections::HashSet::<String>::new();
                    for (tid, items) in &mut loaded.timelines {
                        let mut changed = false;
                        for item in items.iter_mut() {
                            if let TimelineItem::AssistantTurn {
                                is_streaming,
                                thinking,
                                work_log,
                                work_log_collapsed,
                                segments,
                                ..
                            } = item
                                && *is_streaming
                            {
                                interrupted_tids.insert(tid.clone());
                                *is_streaming = false;
                                if let Some(tb) = thinking.as_mut() {
                                    tb.is_active = false;
                                }
                                for seg in segments.iter_mut() {
                                    if let TurnSegment::Thinking(tb) = seg {
                                        tb.is_active = false;
                                    }
                                }
                                for entry in work_log.iter_mut() {
                                    if entry.status == ToolStatus::Running {
                                        entry.status = ToolStatus::Failed;
                                        if entry.summary.trim().is_empty() {
                                            entry.summary = "Interrupted by restart".to_owned();
                                        }
                                    }
                                }
                                collapse_finished_tool_groups(work_log, work_log_collapsed, segments);
                                changed = true;
                            } else if let TimelineItem::ApprovalCard { id, resolution, .. } = item
                                && resolution.is_none()
                                && (id.starts_with("local-hitl-") || id.starts_with("room-hitl-"))
                            {
                                interrupted_tids.insert(tid.clone());
                                *resolution = Some(ApprovalDecision::Deny);
                                changed = true;
                            } else if let TimelineItem::AskUserCard { id, submitted, .. } = item
                                && !*submitted
                                && (id.starts_with("local-hitl-") || id.starts_with("room-hitl-"))
                            {
                                interrupted_tids.insert(tid.clone());
                                *submitted = true;
                                changed = true;
                            }
                        }
                        if changed {
                            let _ = db.replace_thread_timeline(tid, items);
                        }
                    }
                    for thread in &mut loaded.threads {
                        if thread.status.is_active_work() || interrupted_tids.contains(&thread.id) {
                            thread.status = SessionStatus::Idle;
                            thread.resume_pending = true;
                            let _ = db.upsert_thread(thread);
                        }
                    }
                }
                loaded
            }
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
        let initial_summary_mode = config.summary_panel_mode;
        let desktop_client_id = format!("desktop-{}", &Uuid::new_v4().to_string()[..8]);

        let http_client = AgentHttpClient::new(config.mock_network_latency_ms);
        if let Some(gw_cfg) = config.resolve_gateway_endpoint() {
            http_client.configure_gateway(Some(gw_cfg));
        }
        let schedule_gateway = http_client.gateway_config();
        let schedule_endpoint = schedule_gateway.as_ref().map(|cfg| cfg.base_url.trim_end_matches('/'));
        let initial_scheduled_tasks = db.load_owned_schedules(schedule_endpoint, false).unwrap_or_default();
        let local_schedule_runs = if schedule_endpoint.is_none() {
            db.load_local_schedule_runs().unwrap_or_default()
        } else {
            Vec::new()
        };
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
            .unwrap_or(config.default_agent_backend);

        let web_profile = {
            let mut profile = config.web_profile_config(config.web_viewer.default_incognito);
            profile.profile_dir = config_path
                .parent()
                .map(|p| p.join("web-profile"))
                .unwrap_or_else(DesktopConfig::web_profile_dir);
            profile
        };
        let web_runtime =
            crate::infra::web_viewer::WebViewerRuntime::new(runtime.handle().clone(), web_profile);

        let speech_settings_handle =
            Arc::new(std::sync::RwLock::new(config.speech.clone()));
        let speech_recognizer =
            crate::infra::speech::DispatchSpeechRecognizer::new(speech_settings_handle.clone());
        let mut store = Self {
            runtime,
            diff_view_mode: config.diff_view_mode,
            current_preset: config.default_preset,
            config,
            config_path,
            db,
            workspace_storage_error,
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
            schedule_local_recent_runs: local_schedule_runs,
            schedule_review_links: HashMap::new(),
            review_line: None,
            schedule_history_endpoint: None,
            schedule_history: ScheduleHistoryViewState::default(),
            schedule_notices: ScheduleNoticeState::default(),
            schedule_daemon_confirmed: false,
            schedule_receipts_waiting: 0,
            schedule_claim_in_flight: false,
            schedule_receipts_in_flight: false,
            schedule_offline_sync_in_flight: false,
            schedule_mutations_in_flight: std::collections::HashSet::new(),
            conv_schedule_nl_gen: HashMap::new(),
            schedule_run_endpoints: HashMap::new(),
            active_schedule_turns: HashMap::new(),
            offline_dirty_schedule_ids: std::collections::HashSet::new(),
            schedule_guided_threads: std::collections::HashSet::new(),
            summary_expand: SummaryPanelExpandState::default(),
            summary_prev_mode: initial_summary_mode,
            summary_anim_generation: 0,
            schedule_capture_workspace_scroll: false,
            schedule_page: SchedulePage::List,
            schedule_editor_return_to_workspace: false,
            schedule_advanced_open: false,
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
            sidebar_open: true,
            sidebar_search_open: false,
            dev_mock_mode: DesktopConfig::dev_mock_enabled(),
            sidebar_view_mode: SidebarViewMode::Workbench,
            sidebar_project_filter: None,
            inactive_sidebar: Default::default(),
            expanded_project_lists: std::collections::HashSet::new(),
            pinned_group_open: true,
            recent_group_open: true,
            inbox_group_open: true,
            resolved_group_open: true,
            archived_group_open: false,
            sidebar_search: String::new(),
            sidebar_selection: Default::default(),
            sidebar_filter: SidebarFilter::All,
            settled_shelf_open: true,
            nav_history: initial_history,
            nav_index: 0,
            page_nav_stack: Vec::new(),
            right_dock_open,
            right_dock_tab,
            right_tabs: Default::default(),
            diff_review_expanded: false,
            blackboard_expanded: false,
            fact_cloud_expanded: false,
            child_review_expanded: false,
            blackboard_ui: BlackboardUiState::default(),
            research_expanded: false,
            research_ui: ResearchUiState::default(),
            web_expanded: false,
            web_tabs: HashMap::new(),
            live_views: HashMap::new(),
            dismissed_live_view_urls: HashMap::new(),
            live_view_probe_in_flight: false,
            last_live_view_probe_ms: 0,
            session_live_views_mtime_ms: HashMap::new(),
            auto_opened_web_urls: HashMap::new(),
            auto_opened_live_view_tabs: HashMap::new(),
            web_lru_live_order: Vec::new(),
            web_live_frames: HashMap::new(),
            web_viewport_bounds: None,
            web_runtime,
            draft_research_tier: ResearchTier::Off,
            focused_event_id: None,
            dev_panel_tab: DevPanelTab::Presets,
            terminal_open: snapshot.open_terminal,
            diff_scope: DiffScope::Uncommitted,
            selected_diff_file_id,
            focused_timeline_item_id: None,
            active_timeline_dot_idx: None,
            focused_outline_anchor_key: None,
            active_outline_heading_idx: None,
            timeline_scrolled_up: false,
            pending_scroll_to_bottom: false,
            pending_smooth_scroll_to_bottom: false,
            pending_smooth_scroll_target_y: None,
            pending_smooth_terminal_scroll_to_bottom: false,
            pending_restore_scroll_y: None,
            thread_search: ThreadSearchState::default(),
            model_picker_focus_index: None,
            command_palette_open: false,
            command_palette_query: String::new(),
            command_palette_selected: 0,
            settings_tab: initial_settings_tab,
            settings_search_query: String::new(),
            skills_search_query: String::new(),
            mcp_search_query: String::new(),
            capabilities_ui: CapabilitiesUiState::default(),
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
            onboarding_import_projects: true,
            model_picker_open: false,
            context_popover_open: false,
            speech_popover_open: false,
            speech_settings_handle,
            speech_recognizer,
            speech_download: None,
            speech_download_cancel: None,
            speech_recording_started_at: None,
            speech_partial_preview: String::new(),
            speech_pre_record_draft: None,
            speech_model_revision: 0,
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
            workspace_files_source: None,
            session_touched_files: Vec::new(),
            session_touched_files_source: None,
            file_tree_search: String::new(),
            file_tree_search_mode: FileTreeSearchMode::Name,
            file_tree_expanded_dirs: std::collections::HashSet::new(),
            file_tree_focus_dir: None,
            expanded_resolved_approvals: std::collections::HashSet::new(),
            expanded_submitted_ask_users: std::collections::HashSet::new(),
            pending_dock_collapsed: false,
            pending_dock_selected_id: None,
            session_changes_collapsed: std::collections::HashSet::new(),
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
            feedback_modal: FeedbackModalState::default(),
            submitted_feedback: Vec::new(),
            worktree_op_in_flight: false,
            recent_git_commits: Vec::new(),
            prompt_history: Vec::new(),
            prompt_history_cursor: None,
            prompt_history_draft: None,
            composer_next_suggestions: HashMap::new(),
            composer_suggestion_generation: 0,
            composer_suggestion_in_flight: HashMap::new(),
            thread_title_generation: 0,
            thread_title_in_flight: HashMap::new(),
            thread_rename: None,
            active_agent_backend: initial_active_backend,
            thread_backends: initial_thread_backends,
            pending_agent_switch: None,
            pending_undo_confirm: None,
            rewind_in_flight: std::collections::HashSet::new(),
            pending_restored_composer_prompt: None,
            room_msg_feed_seqs: HashMap::new(),
            pending_room_rewinds: HashMap::new(),
            local_acp_backends: probe_local_acp_backends(),
            acp_config_options: HashMap::new(),
            acp_probe_in_flight: std::collections::HashSet::new(),
            acp_probe_errors: HashMap::new(),
            disable_auto_acp_probe: false,
            mock_feedback_capture: false,
            toasts: Vec::new(),
            sim_generation: 1,
            sim_paused: false,
            dev_inject_tool_kind: ToolKind::Bash,
            dev_inject_tool_status: ToolStatus::Success,
            last_http_probe: None,
            last_http_error: None,
            last_db_stats,
            pending_clear_git_commit_input: false,
            pending_extension_pair_id: None,
            config_reset_gen: 0,
            active_harness_bridge: None,
            active_harness_bridge_gen: 0,
            active_mission_snapshot: None,
            cloud_worker_tasks: Vec::new(),
            mission_alert_keys: std::collections::HashSet::new(),
            last_mission_control_frame: None,
            mission_steer_input: None,
            children: Default::default(),
            local_sessions: HashMap::new(),
            last_streaming_persist_at: HashMap::new(),
            local_approvals: HashMap::new(),
            local_session_status: HashMap::new(),
            thread_context_breakdown: HashMap::new(),
            thread_acp_context_window: HashMap::new(),
            local_blackboard: HashMap::new(),
            remote_blackboard_snapshots: HashMap::new(),
            remote_session_events: HashMap::new(),
            remote_session_info: HashMap::new(),
            remote_file_preview_loading: None,
            local_background_jobs: HashMap::new(),
            background_job_outputs: HashMap::new(),
            room_member_runtime: HashMap::new(),
            private_room_turns: HashMap::new(),
            room_turn_members: HashMap::new(),
            cancelled_room_turns: HashSet::new(),
            selected_room_inspector: None,
            room_next_isolation: RoomTaskIsolation::Shared,
            room_member_modal: None,
            remote_workspace: crate::state::remote_workspace::RemoteWorkspacePool::default(),
            remote_ssh_modal: crate::state::remote_workspace::RemoteSshModalState::default(),
            desktop_remote_hub: None,
            remote_access_modal_open: false,
            remote_hub_advanced_open: false,
            active_turn_timings: HashMap::new(),
            user_toggled_thinking: HashSet::new(),
            expanded_process_folds: HashSet::new(),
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
            provider_probe_revision: 0,
            provider_key_origin: None,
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
            live_research_extension_status: None,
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
            high_risk_denial_enter_guard: false,
            runtime_consistency: None,
            runtime_consistency_checking: false,
            runtime_consistency_repairing: false,
            runtime_consistency_silent_upgrading: false,
            runtime_consistency_auto_attempted_sig: None,
            runtime_consistency_last_error: None,
            runtime_consistency_dismissed_sig: None,
            runtime_consistency_details_open: false,
            resolved_harness_bin_override: None,
            fact_cloud: FactCloudExplorerState::default(),
            assets: AssetSpaceState::default(),
        };
        store.deduplicate_empty_draft_threads();
        store.hydrate_projects_from_profile_toml();
        if !in_memory_db && !store.config.use_in_memory_db && store.workspace_storage_error.is_none() {
            store.reconcile_phantom_legacy_worktrees();
            store.refresh_persisted_thread_context_limits();
            store.reconcile_all_persisted_threads_from_runtime();
            store.prune_empty_settled_assistant_placeholders();
        }
        store.restore_lazy_web_tabs_from_db();
        store.restore_live_views_from_db();
        store.restore_room_private_turns_from_db(!wanted_memory && explicit_preset_env.is_none());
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
            let locale = store.active_locale();
            store.create_thread(None, Some(tr(locale, "New thread", "新建对话").to_owned()));
        }
        if std::env::var("QIOQIO_DESKTOP_DEMO_TOASTS")
            .is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "on"))
        {
            let locale = store.active_locale();
            store.push_toast(
                ToastLevel::Success,
                tr(locale, "Saved desktop.toml", "已保存 desktop.toml"),
                Some("~/.qioqio/desktop/desktop.toml".to_owned()),
            );
            store.push_toast(
                ToastLevel::Warning,
                tr(locale, "Rate limit approaching", "即将触发速率限制"),
                Some(
                    tr(
                        locale,
                        "Upstream quota at 84% for this window.",
                        "当前周期的上游配额已使用 84%。",
                    )
                    .to_owned(),
                ),
            );
            store.push_toast(
                ToastLevel::Error,
                tr(locale, "Provider connection failed", "供应商连接失败"),
                Some(
                    tr(
                        locale,
                        "Endpoint returned HTTP 401. Check your API key in OS keychain.",
                        "服务端点返回 HTTP 401，请检查系统密钥链中的 API Key。",
                    )
                    .to_owned(),
                ),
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
            store.active_agent_backend = AgentBackend::AcpCodex;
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
                    target_member_handles: Vec::new(),
                },
            );
            store.timelines.entry(new_tid).or_default().push(
                TimelineItem::AssistantTurn {
                    id: "a-handoff-followup".into(),
                    model_id: "gpt-5.3-codex".into(),
                    agent_backend: Some(AgentBackend::AcpCodex),
                    participant: None,
                    task_worktree_id: None,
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
        if store.http_client.gateway_config().is_none() {
            store.calibrate_local_missed_schedules(Utc::now().timestamp_millis());
            store.refresh_local_schedule_history();
        }
        store.schedule_review_links = store.db.load_schedule_review_links().unwrap_or_default();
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


}

mod workspace_actions;

mod session_files;
