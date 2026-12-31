//! Developer Panel interactive feature showcases, modern timeline card injectors, and
//! floating overlay triggers (strictly opt-in developer actions; never runs on live startup).

use std::path::PathBuf;

use chrono::{Local, Utc};
use uuid::Uuid;

use super::assets::PendingLargeAssetImport;
use super::{
    DesktopStore, FeedbackCategory, PendingAgentSwitch, PendingUndoConfirm, UndoChangedFile,
};
use crate::domain::*;
use crate::i18n::{Locale, tr};
use crate::infra::service::AgentBackend;
use crate::state::PrimaryMode;

#[derive(Clone, Copy, Debug)]
enum ShowcasePngKind {
    Topology,
    Metrics,
}

impl DesktopStore {
    fn ensure_showcase_thread(&mut self) -> ThreadId {
        match self.active_thread_id.clone() {
            Some(id) => id,
            None => self.create_thread(None, Some("Dev Panel Sandbox Thread".into())),
        }
    }

    fn showcase_asset_dir() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("qioqio-dev-showcases-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        dir
    }

    fn write_showcase_png(filename: &str, kind: ShowcasePngKind) -> PathBuf {
        let path = Self::showcase_asset_dir().join(filename);
        if !path.is_file() {
            let bytes = render_dev_showcase_png(kind);
            let _ = std::fs::write(&path, bytes);
        }
        path
    }

    fn keep_dev_panel_open_if_active(&mut self, was_dev_open: bool) {
        if was_dev_open && self.is_dev_mode() {
            self.activate_dock_item(super::right_tabs::DockItem::Tool(RightDockTab::DevPanel));
        }
    }

    /// Opens the requested Right Dock tool tab on the active thread and records it in the dock strip.
    pub fn open_right_dock_tab(&mut self, tab: RightDockTab) {
        self.activate_dock_item(super::right_tabs::DockItem::Tool(tab));
    }

    /// Loads an interactive 3-agent Room (`@lead`, `@coder`, `@reviewer`) with `@mention` badges,
    /// interleaved group replies, live member status pills, and pre-populated private DM history.
    pub fn load_multi_agent_room_showcase(&mut self) {
        let keep_dev = self.right_dock_open && self.right_dock_tab == RightDockTab::DevPanel;
        let locale = self.active_locale();
        let title = tr(
            locale,
            "Dev Showcase · Dev Squad Room",
            "效果演示 · 研发小队多 Agent 群聊",
        )
        .to_owned();
        let tid = self
            .threads
            .iter()
            .find(|t| t.id == "dev-showcase-room")
            .map(|t| t.id.clone())
            .unwrap_or_else(|| {
                let created = self.create_thread(None, Some(title.clone()));
                let _ = self.db.delete_thread(&created);
                if let Some(t) = self.threads.iter_mut().find(|t| t.id == created) {
                    t.id = "dev-showcase-room".to_owned();
                }
                if self.active_thread_id.as_deref() == Some(created.as_str()) {
                    self.active_thread_id = Some("dev-showcase-room".to_owned());
                }
                if let Some(items) = self.timelines.remove(&created) {
                    self.timelines.insert("dev-showcase-room".to_owned(), items);
                }
                "dev-showcase-room".to_owned()
            });

        let members = BuiltInTeamPreset::find("dev-squad")
            .map(|p| p.members)
            .unwrap_or_default();
        let room_cfg = RoomConfig {
            participants: members,
            default_target_member_id: Some("member-lead".to_owned()),
            task_worktrees: Vec::new(),
        };
        let lead_tag = room_cfg.participant_tag("member-lead");
        let coder_tag = room_cfg.participant_tag("member-coder");
        let reviewer_tag = room_cfg.participant_tag("member-reviewer");

        if let Some(thread) = self.threads.iter_mut().find(|t| t.id == tid) {
            thread.title = title;
            thread.room_config = Some(room_cfg);
            thread.scenario_id = Some("software-dev".to_owned());
            thread.status = SessionStatus::RunningTools;
            thread.diff_added = 48;
            thread.diff_removed = 11;
            thread.archived = false;
            thread.unread = false;
        }

        let now_hm = Local::now().format("%H:%M").to_string();
        let timeline = vec![
            TimelineItem::UserMessage {
                id: "dev-room-u1".into(),
                text: tr(
                    locale,
                    "@lead @coder @reviewer Investigate token refresh race condition and verify thread safety before merging.",
                    "@lead @coder @reviewer 请协作排查 Token 续期竞态问题，完成修复后做只读安全复核。",
                )
                .into(),
                chips: vec![ContextChip {
                    id: "dev-room-chip-1".into(),
                    kind: ContextChipKind::File,
                    label: "oauth_refresh.rs".into(),
                    detail: "crates/gateway-daemon/src/oauth_refresh.rs".into(),
                }],
                timestamp: now_hm.clone(),
                target_member_handles: vec!["lead".into(), "coder".into(), "reviewer".into()],
            },
            TimelineItem::AssistantTurn {
                id: "dev-room-a1".into(),
                model_id: "claude-sonnet-4-5".into(),
                agent_backend: Some(AgentBackend::Native),
                participant: lead_tag,
                task_worktree_id: None,
                thinking: Some(ThinkingBlock {
                    text: tr(
                        locale,
                        "Split into singleflight lock implementation (@coder) and read-only concurrency review (@reviewer).",
                        "将任务拆分为两步：@coder 实现 singleflight 续期互斥锁，@reviewer 做只读并发边界审查。",
                    )
                    .into(),
                    duration_ms: 820,
                    expanded: false,
                    is_active: false,
                }),
                work_log: Vec::new(),
                work_log_collapsed: false,
                markdown: tr(
                    locale,
                    "### Squad Plan\n\n1. **@coder** — Guard concurrent refresh calls per `account_id` with a Tokio `Mutex` singleflight map.\n2. **@reviewer** — Audit lock ordering & expiration margin in read-only mode.",
                    "### 协作分工\n\n1. **@coder** — 为每个 `account_id` 增加 Tokio singleflight 互斥保护，避免并发重复刷新。\n2. **@reviewer** — 只读复核锁粒度、过期缓冲窗口与错误回退路径。",
                )
                .into(),
                segments: Vec::new(),
                is_streaming: false,
                duration_ms: 1_180,
                tokens_in: 2_420,
                tokens_out: 210,
                cached_tokens: 1_800,
                cost_usd: 0.008,
            },
            TimelineItem::AssistantTurn {
                id: "dev-room-a2".into(),
                model_id: "claude-sonnet-4-5".into(),
                agent_backend: Some(AgentBackend::Native),
                participant: coder_tag,
                task_worktree_id: None,
                thinking: None,
                work_log: vec![
                    WorkLogEntry {
                        id: "dev-room-wl-1".into(),
                        kind: ToolKind::Edit,
                        title: "edit_file".into(),
                        target: "crates/gateway-daemon/src/oauth_refresh.rs".into(),
                        status: ToolStatus::Success,
                        duration_ms: 210,
                        summary: "+38 -9".into(),
                        detail_output: "Added per-account singleflight refresh gate.".into(),
                        expanded: false,
                        diff_stats: Some((38, 9)),
                        delegated_agent: None,
                    },
                    WorkLogEntry {
                        id: "dev-room-wl-2".into(),
                        kind: ToolKind::Bash,
                        title: "bash".into(),
                        target: "cargo test -p qioqio-gateway-daemon oauth_refresh".into(),
                        status: ToolStatus::Success,
                        duration_ms: 1_450,
                        summary: "14 passed, 0 failed".into(),
                        detail_output: "test oauth_refresh::concurrent_singleflight ... ok".into(),
                        expanded: false,
                        diff_stats: None,
                        delegated_agent: None,
                    },
                ],
                work_log_collapsed: true,
                markdown: tr(
                    locale,
                    "Implemented singleflight refresh coalescing and added a 16-task contention unit test:\n\n```rust\nlet guard = self.refresh_locks.lock_account(account_id).await;\nif !token.needs_refresh(now) {\n    return Ok(token);\n}\n```",
                    "已完成按账号维度的 singleflight 续期合并，并补充了 16 协程并发争用单测：\n\n```rust\nlet guard = self.refresh_locks.lock_account(account_id).await;\nif !token.needs_refresh(now) {\n    return Ok(token);\n}\n```",
                )
                .into(),
                segments: Vec::new(),
                is_streaming: false,
                duration_ms: 2_310,
                tokens_in: 4_860,
                tokens_out: 390,
                cached_tokens: 3_100,
                cost_usd: 0.015,
            },
            TimelineItem::AssistantTurn {
                id: "dev-room-a3".into(),
                model_id: "claude-sonnet-4-5".into(),
                agent_backend: Some(AgentBackend::Native),
                participant: reviewer_tag,
                task_worktree_id: None,
                thinking: None,
                work_log: vec![WorkLogEntry {
                    id: "dev-room-wl-3".into(),
                    kind: ToolKind::Read,
                    title: "read_file".into(),
                    target: "crates/gateway-daemon/src/oauth_refresh.rs:1-140".into(),
                    status: ToolStatus::Success,
                    duration_ms: 95,
                    summary: "Read-only audit".into(),
                    detail_output: "Verified lock drop before HTTP retry backoff.".into(),
                    expanded: false,
                    diff_stats: None,
                    delegated_agent: None,
                }],
                work_log_collapsed: true,
                markdown: tr(
                    locale,
                    "### Read-Only Audit Summary\n\n| Check | Result | Note |\n| :--- | :---: | :--- |\n| Lock held across retry sleep | Pass | Guard dropped cleanly |\n| Stale refresh token leak | Pass | Redacted in tracing spans |\n| Edge clock skew (`±60s`) | Pass | Covered by unit test |",
                    "### 只读安全复核结论\n\n| 检查项 | 结果 | 说明 |\n| :--- | :---: | :--- |\n| 重试退避期间是否持锁 | 通过 | 已在重试前释放 Guard |\n| 刷新令牌日志脱敏 | 通过 | Tracing 字段已完整脱敏 |\n| 时钟偏移边界（`±60s`） | 通过 | 已覆盖并发单测 |",
                )
                .into(),
                segments: Vec::new(),
                is_streaming: false,
                duration_ms: 1_540,
                tokens_in: 3_920,
                tokens_out: 270,
                cached_tokens: 2_800,
                cost_usd: 0.012,
            },
        ];
        self.timelines.insert(tid.clone(), timeline);

        // Populate rich runtime member statuses & private DM drawer history for @coder
        self.room_member_runtime.insert(
            (tid.clone(), "member-lead".into()),
            MemberRuntimeView {
                state: RoomMemberState::Idle,
                active_tool: None,
                active_turn_id: None,
                draft_steer: String::new(),
                recent_tools: Vec::new(),
                private_turns: Vec::new(),
            },
        );
        self.room_member_runtime.insert(
            (tid.clone(), "member-coder".into()),
            MemberRuntimeView {
                state: RoomMemberState::RunningTools,
                active_tool: Some("cargo test -p qioqio-gateway-daemon".into()),
                active_turn_id: Some("dev-room-a2".into()),
                draft_steer: String::new(),
                recent_tools: vec![WorkLogEntry {
                    id: "dev-room-priv-tool".into(),
                    kind: ToolKind::Bash,
                    title: "bash".into(),
                    target: "cargo clippy -p qioqio-gateway-daemon --all-targets".into(),
                    status: ToolStatus::Running,
                    duration_ms: 620,
                    summary: "Checking lints".into(),
                    detail_output: String::new(),
                    expanded: false,
                    diff_stats: None,
                    delegated_agent: None,
                }],
                private_turns: vec![MemberPrivateTurn {
                    id: "dev-dm-1".into(),
                    request_id: "dev-dm-req-1".into(),
                    user_prompt: tr(
                        locale,
                        "Keep the lock map bounded so inactive accounts are evicted.",
                        "记得给锁表加容量清理，避免长期运行后不活跃账号残留。",
                    )
                    .into(),
                    is_steer_note: true,
                    model_id: "claude-sonnet-4-5".into(),
                    thinking: tr(
                        locale,
                        "Using Weak<Mutex<()>> entries in HashMap automatically reclaims idle locks.",
                        "使用 HashMap<String, Weak<Mutex<()>>> 可在最后一个引用释放后自动回收空闲锁。",
                    )
                    .into(),
                    thinking_active: false,
                    thinking_expanded: false,
                    thinking_duration_ms: 410,
                    tools: Vec::new(),
                    work_log_collapsed: false,
                    markdown: tr(
                        locale,
                        "Switched to `Weak<tokio::sync::Mutex<()>>` with periodic prune so memory stays O(active_accounts).",
                        "已切换为 `Weak<tokio::sync::Mutex<()>>` 并附带空闲清理，内存占用保持 O(活跃账号数)。",
                    )
                    .into(),
                    segments: Vec::new(),
                    is_streaming: false,
                    duration_ms: 680,
                    tokens_in: 1_120,
                    tokens_out: 140,
                    error: None,
                    timestamp: now_hm,
                }],
            },
        );
        self.room_member_runtime.insert(
            (tid.clone(), "member-reviewer".into()),
            MemberRuntimeView {
                state: RoomMemberState::Thinking,
                active_tool: Some("read_file".into()),
                active_turn_id: Some("dev-room-a3".into()),
                draft_steer: String::new(),
                recent_tools: Vec::new(),
                private_turns: Vec::new(),
            },
        );

        if let Some(thread) = self.threads.iter().find(|t| t.id == tid)
            && let Some(items) = self.timelines.get(&tid)
        {
            let _ = self.db.commit_thread_and_timeline(thread, items);
        }
        self.primary_mode = PrimaryMode::Workspace;
        self.select_thread(&tid);
        self.keep_dev_panel_open_if_active(keep_dev);
        self.pending_scroll_to_bottom = true;
        self.push_toast(
            ToastLevel::Info,
            tr(
                locale,
                "Loaded Multi-Agent Room Showcase",
                "已载入多 Agent 群聊协作效果演示",
            ),
            Some(
                tr(
                    locale,
                    "Click @coder in the top member strip to inspect its private DM & live tools.",
                    "点击顶部成员条中的 @coder 可查看独立工具流与私聊纠偏抽屉。",
                )
                .into(),
            ),
        );
    }

    /// Loads the Multi-Agent Room showcase and opens `@coder`'s Right Dock Member Inspector.
    pub fn open_room_showcase_inspector(&mut self) {
        self.load_multi_agent_room_showcase();
        self.open_room_member_inspector("member-coder");
    }

    /// Loads a dedicated Persistent Scheduled Thread showcase displaying the `[Scheduled · ...]`
    /// accent badge, collapsed patrol tools, auto-compaction card, and bound `ScheduledTask`.
    pub fn load_persistent_schedule_showcase(&mut self) {
        let keep_dev = self.right_dock_open && self.right_dock_tab == RightDockTab::DevPanel;
        let locale = self.active_locale();
        let sched_title = tr(
            locale,
            "Daily Dependency & CI Patrol",
            "每日依赖与构建巡检",
        )
        .to_owned();
        let tid = self
            .threads
            .iter()
            .find(|t| t.id == "dev-showcase-schedule-thread")
            .map(|t| t.id.clone())
            .unwrap_or_else(|| {
                let created = self.create_thread(None, Some(sched_title.clone()));
                let _ = self.db.delete_thread(&created);
                if let Some(t) = self.threads.iter_mut().find(|t| t.id == created) {
                    t.id = "dev-showcase-schedule-thread".to_owned();
                }
                if self.active_thread_id.as_deref() == Some(created.as_str()) {
                    self.active_thread_id = Some("dev-showcase-schedule-thread".to_owned());
                }
                if let Some(items) = self.timelines.remove(&created) {
                    self.timelines
                        .insert("dev-showcase-schedule-thread".to_owned(), items);
                }
                "dev-showcase-schedule-thread".to_owned()
            });

        if let Some(t) = self.threads.iter_mut().find(|t| t.id == tid) {
            t.title = sched_title.clone();
            t.scenario_id = Some("code-audit".to_owned());
            t.status = SessionStatus::Completed;
            t.context_used_tokens = 24_800;
            t.context_limit_tokens = 200_000;
            t.active_context_tokens_est = Some(24_800);
            t.archived = false;
            t.unread = false;
        }

        let now_ms = Utc::now().timestamp_millis();
        let ts_label = Local::now().format("%Y-%m-%d %H:%M").to_string();
        let hm = Local::now().format("%H:%M").to_string();
        let schedule_id = "dev-showcase-sched-daily".to_owned();

        let task = ScheduledTask {
            id: schedule_id.clone(),
            project_id: self
                .active_project()
                .map(|p| p.id.clone())
                .unwrap_or_default(),
            project_root: self
                .active_project()
                .map(|p| p.root_path.clone()),
            thread_id: Some(tid.clone()),
            session_dir: None,
            session_mode: Some(ScheduleSessionMode::ReuseThread),
            title: sched_title.clone(),
            prompt: tr(
                locale,
                "Check Cargo.lock advisories and yesterday's failed CI tests; report only newly introduced regressions.",
                "检查 Cargo.lock 安全通告与昨日失败单测，仅汇报新增风险项。",
            )
            .into(),
            trigger: ScheduleTrigger::Cron {
                expr: "0 9 * * 1-5".into(),
            },
            work_mode: ScheduleWorkMode::Act,
            enabled: true,
            tz_offset_secs: super::local_tz_offset_secs(),
            next_run_at_ms: Some(now_ms + 3_600_000 * 12),
            last_run_at_ms: Some(now_ms - 180_000),
            active_run_id: None,
            last_status: ScheduleRunStatus::Succeeded,
            last_error: None,
            run_count: 14,
            max_runs: None,
            model: Some("claude-sonnet-4-5".into()),
            provider: None,
            profile: Some("code-audit".into()),
            executor: Some("native".into()),
            max_retries: 1,
            retry_count: 0,
            retry_backoff_secs: Some(60),
            webhook_url: None,
            created_at_ms: now_ms - 86_400_000 * 14,
            updated_at_ms: now_ms - 180_000,
        };
        self.upsert_local_schedule(task);
        self.schedule_local_recent_runs
            .retain(|r| r.schedule_id != schedule_id);
        self.schedule_local_recent_runs.insert(
            0,
            ScheduleRunRecord {
                id: "dev-sched-run-14".into(),
                schedule_id: schedule_id.clone(),
                started_at_ms: now_ms - 210_000,
                finished_at_ms: Some(now_ms - 180_000),
                status: ScheduleRunStatus::Succeeded,
                executor: "native".into(),
                trigger_origin: Some(qioqio_contract::ScheduleRunOrigin::Timer),
                summary: Some(
                    tr(
                        locale,
                        "14th patrol succeeded: 0 new CVEs, auto-compacted context from 148k -> 19k tokens.",
                        "第 14 次巡检完成：无新增高危依赖，自动压缩上下文 148k → 19k tokens。",
                    )
                    .into(),
                ),
                error: None,
            },
        );

        let timeline = vec![
            TimelineItem::ContextCompaction {
                id: "dev-sched-compact-1".into(),
                checkpoint_event_id: "evt-dev-compact-13".into(),
                summary: tr(
                    locale,
                    "Auto-compacted prior 13 scheduled patrol turns before run #14. Retained open baseline findings: `ring` pinned on 0.17.x, flaky timeout in `ws_reconnect` resolved on commit 9f2a1d.",
                    "第 14 次触发前自动压缩了前 13 轮巡检记录。保留基线结论：`ring` 锁定在 0.17.x，`ws_reconnect` 偶发超时已于 9f2a1d 修复。",
                )
                .into(),
                before_messages: 34,
                after_messages: 6,
                before_estimated_tokens: Some(148_200),
                after_estimated_tokens: Some(19_400),
                timestamp: hm.clone(),
                expanded: true,
            },
            TimelineItem::UserMessage {
                id: "dev-sched-u1".into(),
                text: format!(
                    "[Scheduled · {ts_label} · {sched_title}]\n{}",
                    tr(
                        locale,
                        "Check Cargo.lock advisories and yesterday's failed CI tests; report only newly introduced regressions.",
                        "检查 Cargo.lock 安全通告与昨日失败单测，仅汇报新增风险项。",
                    )
                ),
                chips: Vec::new(),
                timestamp: hm,
                target_member_handles: Vec::new(),
            },
            TimelineItem::AssistantTurn {
                id: "dev-sched-a1".into(),
                model_id: "claude-sonnet-4-5".into(),
                agent_backend: Some(AgentBackend::Native),
                participant: None,
                task_worktree_id: None,
                thinking: None,
                work_log: vec![
                    WorkLogEntry {
                        id: "dev-sched-wl-1".into(),
                        kind: ToolKind::Bash,
                        title: "bash".into(),
                        target: "cargo audit --quiet".into(),
                        status: ToolStatus::Success,
                        duration_ms: 880,
                        summary: "0 critical advisories".into(),
                        detail_output: "Loaded advisory DB (0 vulnerabilities found).".into(),
                        expanded: false,
                        diff_stats: None,
                        delegated_agent: None,
                    },
                    WorkLogEntry {
                        id: "dev-sched-wl-2".into(),
                        kind: ToolKind::Search,
                        title: "search".into(),
                        target: "rg \"FAILED\" target/ci-last-run.log".into(),
                        status: ToolStatus::Success,
                        duration_ms: 140,
                        summary: "No new regressions".into(),
                        detail_output: "0 matches.".into(),
                        expanded: false,
                        diff_stats: None,
                        delegated_agent: None,
                    },
                ],
                work_log_collapsed: true,
                markdown: tr(
                    locale,
                    "### Patrol #14 — All Clear\n\n- **Dependencies**: 0 new advisories vs Run #13 baseline\n- **CI Suites**: All 427 workspace tests passed\n- **Context Health**: Auto-compacted prior history (`148k -> 19k` tokens)",
                    "### 第 14 次巡检结果 — 状态正常\n\n- **依赖安全**：对比第 13 次基线无新增漏洞通告\n- **CI 回归**：工作区 427 项单测全部通过\n- **上下文健康度**：已完成触发前自动压缩（`148k → 19k` tokens）",
                )
                .into(),
                segments: Vec::new(),
                is_streaming: false,
                duration_ms: 1_940,
                tokens_in: 22_400,
                tokens_out: 240,
                cached_tokens: 18_100,
                cost_usd: 0.014,
            },
        ];
        self.timelines.insert(tid.clone(), timeline);
        if let Some(thread) = self.threads.iter().find(|t| t.id == tid)
            && let Some(items) = self.timelines.get(&tid)
        {
            let _ = self.db.commit_thread_and_timeline(thread, items);
        }
        self.primary_mode = PrimaryMode::Workspace;
        self.select_thread(&tid);
        self.keep_dev_panel_open_if_active(keep_dev);
        self.pending_scroll_to_bottom = true;
        self.push_toast(
            ToastLevel::Success,
            tr(
                locale,
                "Loaded Persistent Schedule & Compaction Showcase",
                "已载入持久定时任务与自动压缩效果演示",
            ),
            None,
        );
    }

    /// Opens a guided conversational schedule-creation thread with a pre-rendered review card.
    pub fn open_nl_schedule_editor_showcase(&mut self) {
        let keep_dev = self.right_dock_open && self.right_dock_tab == RightDockTab::DevPanel;
        self.start_conversational_schedule_creation();
        self.keep_dev_panel_open_if_active(keep_dev);
        let locale = self.active_locale();
        let tid = self.ensure_showcase_thread();
        let draft = ScheduleProposalDraft {
            title: tr(
                locale,
                "Weekday Morning CI & Advisory Patrol",
                "工作日早间 CI 与依赖安全巡检",
            )
            .into(),
            prompt: tr(
                locale,
                "Check latest main CI workflow results and Cargo.lock advisories; report only new failures or vulnerabilities.",
                "检查主分支最新 CI 状态与 Cargo.lock 依赖安全通告，仅汇报新增失败或高危漏洞。",
            )
            .into(),
            trigger_kind: "cron".into(),
            trigger_expr: "30 9 * * 1-5".into(),
            work_mode: WorkMode::Act,
            reuse_current_thread: true,
            max_runs: None,
        };
        let items = self.timelines.entry(tid.clone()).or_default();
        items.push(TimelineItem::UserMessage {
            id: format!("dev-sched-prop-u-{}", &Uuid::new_v4().simple().to_string()[..6]),
            text: tr(
                locale,
                "Every weekday at 09:30 check main branch CI and Cargo.lock advisories, only report anomalies.",
                "每个工作日早上 9:30 帮我检查主分支 CI 与 Cargo.lock 依赖安全，只汇报新增异常。",
            )
            .into(),
            chips: Vec::new(),
            timestamp: Local::now().format("%H:%M").to_string(),
            target_member_handles: Vec::new(),
        });
        self.push_schedule_proposal_card(&tid, draft, false);
        self.push_toast(
            ToastLevel::Info,
            tr(
                locale,
                "Opened Conversational Schedule Proposal Showcase",
                "已打开对话式定时计划审核卡片演示",
            ),
            None,
        );
    }

    /// Injects a `[Scheduled · ...]` trigger-badged turn into the active thread.
    pub fn inject_scheduled_turn(&mut self) {
        let tid = self.ensure_showcase_thread();
        let locale = self.active_locale();
        let ts_label = Local::now().format("%Y-%m-%d %H:%M").to_string();
        let hm = Local::now().format("%H:%M").to_string();
        let title = tr(locale, "Hourly Health Patrol", "每小时健康巡检");
        let body = tr(
            locale,
            "Verify daemon latency, active worktrees, and disk headroom.",
            "检查后台守护进程延迟、活跃 Worktree 与磁盘余量。",
        );
        let id_suffix = Uuid::new_v4().simple().to_string()[..6].to_owned();
        let timeline = self.timelines.entry(tid).or_default();
        timeline.push(TimelineItem::UserMessage {
            id: format!("inj-sched-u-{id_suffix}"),
            text: format!("[Scheduled · {ts_label} · {title}]\n{body}"),
            chips: Vec::new(),
            timestamp: hm,
            target_member_handles: Vec::new(),
        });
        timeline.push(TimelineItem::AssistantTurn {
            id: format!("inj-sched-a-{id_suffix}"),
            model_id: "claude-sonnet-4-5".into(),
            agent_backend: Some(self.active_agent_backend),
            participant: None,
            task_worktree_id: None,
            thinking: None,
            work_log: Vec::new(),
            work_log_collapsed: false,
            markdown: tr(
                locale,
                "**Patrol Complete** — Daemon p50 `14ms`, 0 stale worktrees, `48.2 GiB` free.",
                "**巡检完成** — 守护进程 p50 `14ms`，无残留 Worktree，剩余磁盘 `48.2 GiB`。",
            )
            .into(),
            segments: Vec::new(),
            is_streaming: false,
            duration_ms: 820,
            tokens_in: 1_840,
            tokens_out: 96,
            cached_tokens: 1_200,
            cost_usd: 0.004,
        });
        self.primary_mode = PrimaryMode::Workspace;
        self.pending_scroll_to_bottom = true;
    }

    /// Injects an expandable `ContextCompaction` timeline card into the active thread.
    pub fn inject_context_compaction(&mut self) {
        let tid = self.ensure_showcase_thread();
        let locale = self.active_locale();
        let id_suffix = Uuid::new_v4().simple().to_string()[..6].to_owned();
        self.timelines
            .entry(tid)
            .or_default()
            .push(TimelineItem::ContextCompaction {
                id: format!("inj-compact-{id_suffix}"),
                checkpoint_event_id: format!("evt-compact-{id_suffix}"),
                summary: tr(
                    locale,
                    "Condensed 28 earlier conversation turns into a structured working memory checkpoint while preserving all modified file paths, failing test names, and user constraints.",
                    "已将前 28 轮历史对话压缩为结构化工作记忆检查点，完整保留已改动文件路径、失败单测名与用户约束条件。",
                )
                .into(),
                before_messages: 28,
                after_messages: 5,
                before_estimated_tokens: Some(132_400),
                after_estimated_tokens: Some(18_900),
                timestamp: Local::now().format("%H:%M").to_string(),
                expanded: true,
            });
        self.set_context_usage_percent(18);
        self.primary_mode = PrimaryMode::Workspace;
        self.pending_scroll_to_bottom = true;
    }

    /// Injects an expandable `SessionHandoff` runtime switch card into the active thread.
    pub fn inject_session_handoff(&mut self) {
        let tid = self.ensure_showcase_thread();
        let locale = self.active_locale();
        let source_title = self
            .active_thread()
            .map(|t| t.title.clone())
            .unwrap_or_else(|| "Workspace Thread".into());
        let id_suffix = Uuid::new_v4().simple().to_string()[..6].to_owned();
        self.timelines
            .entry(tid.clone())
            .or_default()
            .push(TimelineItem::SessionHandoff {
                id: format!("inj-handoff-{id_suffix}"),
                from_backend: AgentBackend::Native,
                to_backend: AgentBackend::AcpClaudeCode,
                source_thread_id: tid,
                source_title,
                message_count: 16,
                turn_count: 8,
                payload: tr(
                    locale,
                    "## Handoff Brief\n- Active branch: `main`\n- Pending goal: Finish GPUI motion verification & run clippy\n- Key files: `crates/desktop/src/ui/dev_panel.rs`",
                    "## 会话交接摘要\n- 当前分支：`main`\n- 待完成目标：验证 GPUI 动效并执行 clippy 检查\n- 关键文件：`crates/desktop/src/ui/dev_panel.rs`",
                )
                .into(),
                status: HandoffStatus::Delivered,
                timestamp: Local::now().format("%H:%M").to_string(),
                expanded: true,
            });
        self.primary_mode = PrimaryMode::Workspace;
        self.pending_scroll_to_bottom = true;
    }

    /// Generates two crisp local PNG diagrams and injects both a User image attachment thumbnail
    /// and an Assistant inline Markdown + `screenshot` tool card clickable into the pure Lightbox.
    pub fn inject_inline_screenshot_showcase(&mut self) {
        let tid = self.ensure_showcase_thread();
        let locale = self.active_locale();
        let topo_path = Self::write_showcase_png("dev-showcase-topology.png", ShowcasePngKind::Topology);
        let metrics_path = Self::write_showcase_png("dev-showcase-metrics.png", ShowcasePngKind::Metrics);
        let topo_str = topo_path.display().to_string();
        let metrics_str = metrics_path.display().to_string();
        let hm = Local::now().format("%H:%M").to_string();
        let id_suffix = Uuid::new_v4().simple().to_string()[..6].to_owned();

        let timeline = self.timelines.entry(tid).or_default();
        timeline.push(TimelineItem::UserMessage {
            id: format!("inj-img-u-{id_suffix}"),
            text: tr(
                locale,
                "Review this architecture diagram and capture the live telemetry snapshot.",
                "帮我看下这张架构拓扑截图，并截取当前实时指标快照。",
            )
            .into(),
            chips: vec![ContextChip {
                id: format!("inj-img-chip-{id_suffix}"),
                kind: ContextChipKind::Image,
                label: "dev-showcase-topology.png".into(),
                detail: topo_str.clone(),
            }],
            timestamp: hm,
            target_member_handles: Vec::new(),
        });
        timeline.push(TimelineItem::AssistantTurn {
            id: format!("inj-img-a-{id_suffix}"),
            model_id: "claude-sonnet-4-5".into(),
            agent_backend: Some(self.active_agent_backend),
            participant: None,
            task_worktree_id: None,
            thinking: None,
            work_log: vec![WorkLogEntry {
                id: format!("inj-img-tool-{id_suffix}"),
                kind: ToolKind::Mcp,
                title: "screenshot".into(),
                target: "window · Telemetry Dashboard".into(),
                status: ToolStatus::Success,
                duration_ms: 190,
                summary: "320x180 PNG captured".into(),
                detail_output: serde_json::json!({
                    "ok": true,
                    "path": metrics_str,
                    "mime_type": "image/png",
                    "width": 320,
                    "height": 180,
                    "mode": "window",
                    "caption": tr(locale, "Captured Telemetry Snapshot", "实时指标窗口截图"),
                })
                .to_string(),
                expanded: false,
                diff_stats: None,
                delegated_agent: None,
            }],
            work_log_collapsed: true,
            markdown: format!(
                "{}\n\n![{}]({topo_str})",
                tr(
                    locale,
                    "Inline architecture preview (click any thumbnail or card to open the native pure-image Lightbox):",
                    "内联架构预览（点击任意缩略图或图片卡片即可打开原生纯图灯箱）：",
                ),
                tr(locale, "Runtime Topology Diagram", "运行时拓扑示意图"),
            ),
            segments: Vec::new(),
            is_streaming: false,
            duration_ms: 1_120,
            tokens_in: 2_100,
            tokens_out: 185,
            cached_tokens: 1_400,
            cost_usd: 0.006,
        });
        self.primary_mode = PrimaryMode::Workspace;
        self.pending_scroll_to_bottom = true;
    }

    /// Injects 2 realistic follow-up items into the Composer Queue Tray and sets busy status.
    pub fn inject_queued_messages(&mut self) {
        let tid = self.ensure_showcase_thread();
        let locale = self.active_locale();
        let hm = Local::now().format("%H:%M").to_string();
        let suffix = Uuid::new_v4().simple().to_string()[..5].to_owned();
        let queue = self.queued_messages.entry(tid).or_default();
        queue.push(QueuedMessage {
            id: format!("dev-q1-{suffix}"),
            text: tr(
                locale,
                "Run `cargo clippy --all-targets -- -D warnings` once this turn completes",
                "当前回合完成后执行 `cargo clippy --all-targets -- -D warnings`",
            )
            .into(),
            created_at: hm.clone(),
            chips: Vec::new(),
            schedule_id: None,
            schedule_run_id: None,
            work_mode_override: None,
        });
        queue.push(QueuedMessage {
            id: format!("dev-q2-{suffix}"),
            text: tr(
                locale,
                "Summarize changed files and prepare a concise release changelog",
                "整理本次改动文件列表并输出简洁变更说明",
            )
            .into(),
            created_at: hm,
            chips: Vec::new(),
            schedule_id: None,
            schedule_run_id: None,
            work_mode_override: Some(WorkMode::Plan),
        });
        if self
            .active_thread()
            .is_some_and(|t| matches!(t.status, SessionStatus::Idle | SessionStatus::Completed))
        {
            self.set_active_status(SessionStatus::Streaming);
        }
        self.primary_mode = PrimaryMode::Workspace;
    }

    /// Injects a single `ParticipantTag`-attributed reply cycling through all 6 accent slots.
    pub fn inject_multi_agent_reply(&mut self) {
        let tid = self.ensure_showcase_thread();
        let locale = self.active_locale();
        let existing_count = self
            .timelines
            .get(&tid)
            .map(|items| {
                items
                    .iter()
                    .filter(|i| {
                        matches!(
                            i,
                            TimelineItem::AssistantTurn {
                                participant: Some(_),
                                ..
                            }
                        )
                    })
                    .count()
            })
            .unwrap_or(0);
        let roster = [
            ("lead", "Lead"),
            ("coder", "Coder"),
            ("reviewer", "Reviewer"),
            ("architect", "Architect"),
            ("security", "Security"),
            ("ops", "Ops"),
        ];
        let slot = (existing_count % roster.len()) as u8;
        let (handle, display_name) = roster[slot as usize];
        let id_suffix = Uuid::new_v4().simple().to_string()[..6].to_owned();
        self.timelines
            .entry(tid)
            .or_default()
            .push(TimelineItem::AssistantTurn {
                id: format!("inj-agent-{handle}-{id_suffix}"),
                model_id: "claude-sonnet-4-5".into(),
                agent_backend: Some(AgentBackend::Native),
                participant: Some(ParticipantTag {
                    member_id: format!("member-{handle}"),
                    handle: handle.into(),
                    display_name: display_name.into(),
                    accent_slot: slot,
                }),
                task_worktree_id: None,
                thinking: None,
                work_log: Vec::new(),
                work_log_collapsed: false,
                markdown: match locale {
                    Locale::ZhCn => format!(
                        "**@{handle}**（色槽 #{slot}）已同步上下文并完成当前检查项，等待下一位协作成员接力。"
                    ),
                    Locale::EnUs => format!(
                        "**@{handle}** (accent slot #{slot}) synced context and completed the assigned check."
                    ),
                },
                segments: Vec::new(),
                is_streaming: false,
                duration_ms: 640,
                tokens_in: 1_520,
                tokens_out: 110,
                cached_tokens: 1_000,
                cost_usd: 0.004,
            });
        self.primary_mode = PrimaryMode::Workspace;
        self.pending_scroll_to_bottom = true;
    }

    /// Populates or updates sidebar showcase threads across Running, Waiting, Error, and Diff
    /// states so GPU-composited breathing status dots and sidebar counters light up simultaneously.
    pub fn inject_sidebar_status_variety(&mut self) {
        let locale = self.active_locale();
        let active_before = self.active_thread_id.clone();
        let specs = [
            (
                "dev-dot-running",
                tr(locale, "Live · Refactor GPUI Motion", "运行中 · 重构 GPUI 动效系统"),
                SessionStatus::RunningTools,
                24usize,
                6usize,
                false,
            ),
            (
                "dev-dot-waiting",
                tr(locale, "Needs Approval · DB Migration", "待审批 · 数据库迁移脚本"),
                SessionStatus::PendingApproval,
                88usize,
                14usize,
                true,
            ),
            (
                "dev-dot-error",
                tr(locale, "Failed · Upstream 429 Retry", "失败 · 上游限流 429 重试"),
                SessionStatus::Error,
                0usize,
                0usize,
                true,
            ),
        ];

        for (id, title, status, added, removed, unread) in specs {
            if let Some(existing) = self.threads.iter_mut().find(|t| t.id == id) {
                existing.title = title.to_owned();
                existing.status = status;
                existing.diff_added = added;
                existing.diff_removed = removed;
                existing.unread = unread;
                existing.archived = false;
            } else {
                let created = self.create_thread(None, Some(title.to_owned()));
                let _ = self.db.delete_thread(&created);
                if let Some(t) = self.threads.iter_mut().find(|t| t.id == created) {
                    t.id = id.to_owned();
                    t.status = status;
                    t.diff_added = added;
                    t.diff_removed = removed;
                    t.unread = unread;
                    let _ = self.db.upsert_thread(t);
                }
                if let Some(items) = self.timelines.remove(&created) {
                    self.timelines.insert(id.to_owned(), items);
                }
            }
        }
        if let Some(prev) = active_before {
            self.active_thread_id = Some(prev);
        }
        self.sidebar_open = true;
        self.push_toast(
            ToastLevel::Info,
            tr(
                locale,
                "Lit up sidebar breathing status dots (Running / Waiting / Error)",
                "已点亮侧边栏全状态呼吸灯（运行中 / 待审批 / 异常）",
            ),
            None,
        );
    }

    /// Opens the Feedback modal pre-seeded with bilingual draft text and a real PNG screenshot chip.
    pub fn open_feedback_modal_showcase(&mut self) {
        let locale = self.active_locale();
        let png = Self::write_showcase_png("dev-showcase-feedback.png", ShowcasePngKind::Metrics);
        self.feedback_modal.category = FeedbackCategory::UxPolish;
        self.feedback_modal.attachments.clear();
        self.open_feedback_modal(Some(tr(
            locale,
            "Sample feedback opened from Developer Panel with a real local PNG screenshot attached.",
            "由开发者面板打开的反馈弹窗示例，已附带真实本地 PNG 截图预览。",
        )));
        self.add_feedback_attachments(&[png], true);
    }

    /// Opens the pure-image Lightbox overlay displaying a freshly generated local PNG diagram.
    pub fn open_image_lightbox_showcase(&mut self) {
        let png = Self::write_showcase_png("dev-showcase-topology.png", ShowcasePngKind::Topology);
        self.open_attachment_preview(
            ContextChip {
                id: "dev-lightbox-img".into(),
                kind: ContextChipKind::Image,
                label: "Runtime Topology Diagram.png".into(),
                detail: png.display().to_string(),
            },
            None,
        );
    }

    /// Opens the >10 MiB Large File Import modal (Copy vs ExternalRef Link choice).
    pub fn open_large_asset_import_modal_showcase(&mut self) {
        self.assets.pending_large_import = Some(PendingLargeAssetImport {
            scope: qioqio_assets::AssetScope::Project,
            files: vec![
                (
                    PathBuf::from("/tmp/qioqio-demo-capture.pcapng"),
                    42 * 1024 * 1024,
                ),
                (
                    PathBuf::from("/tmp/qioqio-demo-weights.gguf"),
                    128 * 1024 * 1024,
                ),
            ],
        });
    }

    /// Opens the Agent Runtime Switch Handoff confirmation dialog.
    pub fn open_agent_switch_modal_showcase(&mut self) {
        let tid = self.ensure_showcase_thread();
        let locale = self.active_locale();
        let source_title = self
            .active_thread()
            .map(|t| t.title.clone())
            .unwrap_or_else(|| "Workspace Thread".into());
        self.pending_agent_switch = Some(PendingAgentSwitch {
            from_backend: AgentBackend::Native,
            to_backend: AgentBackend::AcpClaudeCode,
            source_thread_id: tid,
            source_title,
            message_count: 14,
            turn_count: 7,
            preview_summary: tr(
                locale,
                "Carries forward 7 completed turns, current branch state, and open verification checklist into a fresh ACP Claude Code session.",
                "将携带最近 7 轮摘要、当前 Git 分支状态与待验证清单，创建全新的 ACP Claude Code 交接会话。",
            )
            .into(),
        });
    }

    /// Opens the Undo-to-Checkpoint confirmation dialog with realistic changed-file diff counts.
    pub fn open_undo_confirm_modal_showcase(&mut self) {
        let tid = self.ensure_showcase_thread();
        let locale = self.active_locale();
        self.pending_undo_confirm = Some(PendingUndoConfirm {
            thread_id: tid,
            msg_id: "dev-undo-msg".into(),
            prompt_preview: tr(
                locale,
                "Refactor timeline scrolling physics and update animation curves",
                "重构时间线滚动阻尼与动效曲线参数",
            )
            .into(),
            attachment_count: 2,
            checkpoint_turn: Some(4),
            checkpoint_git_ref: Some("refs/qioqio/checkpoints/turn-4".into()),
            changed_files: vec![
                UndoChangedFile {
                    path: "crates/desktop/src/ui/motion.rs".into(),
                    added: 46,
                    removed: 12,
                },
                UndoChangedFile {
                    path: "crates/desktop/src/ui/dev_panel/showcases.rs".into(),
                    added: 128,
                    removed: 0,
                },
            ],
            revert_files: true,
            has_acp_context: false,
            has_worktrees_in_range: false,
        });
    }
}

/// Generates a crisp 320x180 pure-Rust PNG illustration for Dev Panel image/lightbox showcases.
fn render_dev_showcase_png(kind: ShowcasePngKind) -> Vec<u8> {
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

    let (w, h) = (320u32, 180u32);
    let mut raw = Vec::with_capacity(((1 + w * 4) * h) as usize);
    for y in 0..h {
        raw.push(0);
        for x in 0..w {
            let rgba: [u8; 4] = match kind {
                ShowcasePngKind::Topology => {
                    let is_header = y < 28;
                    let dot_r = (14..22).contains(&x) && (10..18).contains(&y);
                    let dot_y = (28..36).contains(&x) && (10..18).contains(&y);
                    let dot_g = (42..50).contains(&x) && (10..18).contains(&y);
                    let node1 = (24..96).contains(&x) && (56..126).contains(&y);
                    let node2 = (124..196).contains(&x) && (56..126).contains(&y);
                    let node3 = (224..296).contains(&x) && (56..126).contains(&y);
                    let rail = ((96..124).contains(&x) || (196..224).contains(&x))
                        && (88..94).contains(&y);
                    let footer = (24..296).contains(&x) && (146..158).contains(&y);
                    let grid = (x % 24 == 0 || y % 24 == 0) && y >= 28;
                    if dot_r {
                        [0xE0, 0x6C, 0x75, 0xFF]
                    } else if dot_y {
                        [0xE5, 0xC0, 0x7B, 0xFF]
                    } else if dot_g {
                        [0x98, 0xC3, 0x79, 0xFF]
                    } else if is_header {
                        [0x22, 0x26, 0x30, 0xFF]
                    } else if node1 {
                        if y < 66 { [0x58, 0xA6, 0xFF, 0xFF] } else { [0x24, 0x3B, 0x55, 0xFF] }
                    } else if node2 {
                        if y < 66 { [0x3F, 0xB9, 0x50, 0xFF] } else { [0x21, 0x42, 0x36, 0xFF] }
                    } else if node3 {
                        if y < 66 { [0xD2, 0x99, 0x22, 0xFF] } else { [0x4B, 0x36, 0x1E, 0xFF] }
                    } else if rail {
                        [0x79, 0xC0, 0xFF, 0xFF]
                    } else if footer {
                        if x < 210 { [0x38, 0x8B, 0xFD, 0xFF] } else { [0x2D, 0x33, 0x3B, 0xFF] }
                    } else if grid {
                        [0x1E, 0x22, 0x2B, 0xFF]
                    } else {
                        [0x14, 0x17, 0x1F, 0xFF]
                    }
                }
                ShowcasePngKind::Metrics => {
                    let is_header = y < 26;
                    let bar1 = (32..72).contains(&x) && (72..152).contains(&y);
                    let bar2 = (92..132).contains(&x) && (48..152).contains(&y);
                    let bar3 = (152..192).contains(&x) && (88..152).contains(&y);
                    let bar4 = (212..252).contains(&x) && (58..152).contains(&y);
                    let bar5 = (268..296).contains(&x) && (98..152).contains(&y);
                    let baseline = (24..300).contains(&x) && (152..155).contains(&y);
                    let grid = y >= 26 && y % 28 == 0 && (24..300).contains(&x);
                    if is_header {
                        [0x24, 0x1F, 0x2F, 0xFF]
                    } else if bar1 {
                        [0x58, 0xA6, 0xFF, 0xFF]
                    } else if bar2 {
                        [0x3F, 0xB9, 0x50, 0xFF]
                    } else if bar3 {
                        [0xBC, 0x8C, 0xFF, 0xFF]
                    } else if bar4 {
                        [0xF0, 0x88, 0x3E, 0xFF]
                    } else if bar5 {
                        [0x39, 0xC5, 0xCF, 0xFF]
                    } else if baseline {
                        [0x6E, 0x76, 0x81, 0xFF]
                    } else if grid {
                        [0x22, 0x26, 0x32, 0xFF]
                    } else {
                        [0x15, 0x18, 0x21, 0xFF]
                    }
                }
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
