use std::collections::HashMap;

use crate::domain::models::*;
use crate::i18n::{Locale, tr};

pub fn catalog_models() -> Vec<ModelOption> {
    vec![
        ModelOption {
            id: "claude-sonnet-4-5".into(),
            display_name: "Claude Sonnet 4.5".into(),
            provider: "Anthropic".into(),
            short_badge: "Sonnet 4.5".into(),
            context_limit: 200_000,
            supports_reasoning: true,
        },
        ModelOption {
            id: "claude-opus-4-5".into(),
            display_name: "Claude Opus 4.5".into(),
            provider: "Anthropic".into(),
            short_badge: "Opus 4.5".into(),
            context_limit: 200_000,
            supports_reasoning: true,
        },
        ModelOption {
            id: "gpt-6.2-sol".into(),
            display_name: "GPT-6.2 Sol".into(),
            provider: "OpenAI".into(),
            short_badge: "6.2 Sol".into(),
            context_limit: 256_000,
            supports_reasoning: true,
        },
        ModelOption {
            id: "gemini-3-1-pro".into(),
            display_name: "Gemini 3.1 Pro".into(),
            provider: "Google".into(),
            short_badge: "Gemini 3.1".into(),
            context_limit: 1_000_000,
            supports_reasoning: true,
        },
        ModelOption {
            id: "deepseek-r1".into(),
            display_name: "DeepSeek R1".into(),
            provider: "DeepSeek".into(),
            short_badge: "DeepSeek R1".into(),
            context_limit: 128_000,
            supports_reasoning: true,
        },
        ModelOption {
            id: "glm-4.7".into(),
            display_name: "GLM 4.7".into(),
            provider: "Zhipu".into(),
            short_badge: "GLM 4.7".into(),
            context_limit: 128_000,
            supports_reasoning: true,
        },
        ModelOption {
            id: "openrouter/free".into(),
            display_name: "OpenRouter Free".into(),
            provider: "OpenRouter".into(),
            short_badge: "OR Free".into(),
            context_limit: 128_000,
            supports_reasoning: false,
        },
    ]
}

pub fn slash_commands() -> Vec<SlashCommandDef> {
    slash_commands_for(Locale::EnUs)
}

pub fn slash_commands_for(locale: Locale) -> Vec<SlashCommandDef> {
    vec![
        SlashCommandDef {
            command: "/plan",
            description: tr(
                locale,
                "Switch to Plan Mode (clarify requirements & draft plan; optional prompt)",
                "切换到规划模式（先追问对齐需求再出方案，可直接附带问题）",
            ),
            shortcut: Some("Shift+Tab"),
        },
        SlashCommandDef {
            command: "/act",
            description: tr(
                locale,
                "Switch thread into Supervised Act Mode",
                "切换到执行前确认模式",
            ),
            shortcut: Some("Shift+Tab"),
        },
        SlashCommandDef {
            command: "/auto",
            description: tr(
                locale,
                "Switch thread into Auto Full-Access Mode",
                "切换到全自动执行模式",
            ),
            shortcut: Some("Shift+Tab"),
        },
        SlashCommandDef {
            command: "/diff",
            description: tr(
                locale,
                "Toggle the right-side Git Diff review panel",
                "打开或关闭右侧 Git 变更面板",
            ),
            shortcut: Some("Ctrl+D"),
        },
        SlashCommandDef {
            command: "/terminal",
            description: tr(
                locale,
                "Toggle the embedded Alacritty terminal drawer",
                "打开或关闭底部嵌入式终端抽屉",
            ),
            shortcut: Some("Ctrl+J"),
        },
        SlashCommandDef {
            command: "/checkpoint",
            description: tr(
                locale,
                "Snapshot current mock working tree as a Git checkpoint",
                "为当前工作区创建一次 Git 检查点快照",
            ),
            shortcut: None,
        },
        SlashCommandDef {
            command: "/compact",
            description: tr(
                locale,
                "Compact conversation context window usage",
                "压缩当前对话上下文窗口占用",
            ),
            shortcut: None,
        },
        SlashCommandDef {
            command: "/schedule",
            description: tr(
                locale,
                "Manage or add scheduled prompts (in / every / cron)",
                "管理或创建定时计划（一次性 / 间隔 / Cron）",
            ),
            shortcut: None,
        },
        SlashCommandDef {
            command: "/quick-research",
            description: tr(locale, "Select Quick Research for this conversation", "为当前会话选择快速研究"),
            shortcut: None,
        },
        SlashCommandDef {
            command: "/deep-research",
            description: tr(locale, "Select Deep Research for this conversation", "为当前会话选择深度研究"),
            shortcut: None,
        },
        SlashCommandDef {
            command: "/research-off",
            description: tr(locale, "Return to standard chat", "恢复普通会话"),
            shortcut: None,
        },
        SlashCommandDef {
            command: "/todo",
            description: tr(
                locale,
                "Manage session todos (add / start / done / rm / clear)",
                "管理当前对话待办清单（新增 / 开始 / 完成 / 删除 / 清理）",
            ),
            shortcut: None,
        },
        SlashCommandDef {
            command: "/task",
            description: tr(
                locale,
                "Alias of /todo to add or update a todo item in the summary panel",
                "同 /todo，在摘要面板中新增或更新待办条目",
            ),
            shortcut: None,
        },
        SlashCommandDef {
            command: "/milestone",
            description: tr(
                locale,
                "Add or advance a milestone in the summary panel",
                "在摘要面板中新增或推进里程碑",
            ),
            shortcut: None,
        },
        SlashCommandDef {
            command: "/clear",
            description: tr(
                locale,
                "Clear active thread messages",
                "清空当前对话时间线",
            ),
            shortcut: None,
        },
    ]
}

pub fn mention_files() -> Vec<(&'static str, &'static str)> {
    mention_files_for(Locale::EnUs)
}

pub fn mention_files_for(locale: Locale) -> Vec<(&'static str, &'static str)> {
    vec![
        (
            "crates/core/src/engine.rs",
            tr(locale, "HarnessEngine core event loop", "HarnessEngine 核心事件循环"),
        ),
        (
            "crates/daemon/src/server.rs",
            tr(locale, "Local IPC & WebSocket daemon", "本地 IPC 与 WebSocket 守护服务"),
        ),
        (
            "crates/sandbox/src/worktree.rs",
            tr(locale, "Git worktree isolation provider", "Git Worktree 隔离沙箱提供器"),
        ),
        (
            "crates/desktop/src/ui/shell.rs",
            tr(locale, "GPUI desktop root shell", "GPUI 桌面端主框架"),
        ),
        (
            "apps/web/src/components/ChatView.tsx",
            tr(locale, "Reference desktop chat view", "桌面端参考对话视图"),
        ),
        (
            "Cargo.toml",
            tr(locale, "Workspace manifest", "工作区配置清单"),
        ),
    ]
}

pub fn sample_prs() -> Vec<(&'static str, &'static str)> {
    vec![
        ("#142", "feat(worktree): serial merge queue & checkpoint refs"),
        ("#138", "fix(daemon): incremental attach replay cursor"),
        ("#129", "feat(desktop): native GPUI desktop workspace"),
    ]
}

pub fn sample_diff_files() -> Vec<DiffFile> {
    vec![
        DiffFile {
            id: "diff-engine-rs".into(),
            path: "crates/core/src/engine.rs".into(),
            status: FileChangeStatus::Modified,
            staged: true,
            language: "rust".into(),
            added: 18,
            removed: 5,
            checkpoint_turn: Some(2),
            hunks: vec![DiffHunk {
                id: "hunk-1".into(),
                header: "@@ -84,12 +84,25 @@ impl HarnessEngine {".into(),
                staged: true,
                lines: vec![
                    DiffLine {
                        kind: DiffLineKind::Context,
                        old_line: Some(84),
                        new_line: Some(84),
                        content: "    pub async fn dispatch_turn(&mut self, turn: TurnInput) -> Result<TurnReceipt> {".into(),
                    },
                    DiffLine {
                        kind: DiffLineKind::Removed,
                        old_line: Some(85),
                        new_line: None,
                        content: "        let budget = self.config.max_tokens;".into(),
                    },
                    DiffLine {
                        kind: DiffLineKind::Added,
                        old_line: None,
                        new_line: Some(85),
                        content: "        let budget = self.resolve_context_budget(&turn.model_id);".into(),
                    },
                    DiffLine {
                        kind: DiffLineKind::Added,
                        old_line: None,
                        new_line: Some(86),
                        content: "        self.emit_checkpoint_if_dirty(&turn.thread_id).await?;".into(),
                    },
                    DiffLine {
                        kind: DiffLineKind::Context,
                        old_line: Some(86),
                        new_line: Some(87),
                        content: "        let envelope = EventEnvelope::turn_started(turn.id, budget);".into(),
                    },
                    DiffLine {
                        kind: DiffLineKind::Removed,
                        old_line: Some(87),
                        new_line: None,
                        content: "        self.event_log.append(envelope)?;".into(),
                    },
                    DiffLine {
                        kind: DiffLineKind::Added,
                        old_line: None,
                        new_line: Some(88),
                        content: "        self.event_log.append_durable(envelope).await?;".into(),
                    },
                    DiffLine {
                        kind: DiffLineKind::Added,
                        old_line: None,
                        new_line: Some(89),
                        content: "        tracing::info!(thread = %turn.thread_id, budget, \"turn dispatched\");".into(),
                    },
                    DiffLine {
                        kind: DiffLineKind::Context,
                        old_line: Some(88),
                        new_line: Some(90),
                        content: "        self.run_agent_loop(turn).await".into(),
                    },
                ],
            }],
        },
        DiffFile {
            id: "diff-worktree-ts".into(),
            path: "apps/web/src/components/DiffPanel.tsx".into(),
            status: FileChangeStatus::Modified,
            staged: false,
            language: "typescript".into(),
            added: 14,
            removed: 4,
            checkpoint_turn: Some(3),
            hunks: vec![DiffHunk {
                id: "hunk-2".into(),
                header: "@@ -41,9 +41,19 @@ export function DiffPanel({ threadId, scope }: DiffPanelProps) {".into(),
                staged: false,
                lines: vec![
                    DiffLine {
                        kind: DiffLineKind::Context,
                        old_line: Some(41),
                        new_line: Some(41),
                        content: "  const [mode, setMode] = useState<'unified' | 'split'>('unified');".into(),
                    },
                    DiffLine {
                        kind: DiffLineKind::Removed,
                        old_line: Some(42),
                        new_line: None,
                        content: "  const files = useThreadDiffs(threadId);".into(),
                    },
                    DiffLine {
                        kind: DiffLineKind::Added,
                        old_line: None,
                        new_line: Some(42),
                        content: "  const { files, checkpointRef } = useScopedThreadDiffs(threadId, scope);".into(),
                    },
                    DiffLine {
                        kind: DiffLineKind::Added,
                        old_line: None,
                        new_line: Some(43),
                        content: "  const totalAdded = files.reduce((acc, f) => acc + f.added, 0);".into(),
                    },
                    DiffLine {
                        kind: DiffLineKind::Added,
                        old_line: None,
                        new_line: Some(44),
                        content: "  const totalRemoved = files.reduce((acc, f) => acc + f.removed, 0);".into(),
                    },
                    DiffLine {
                        kind: DiffLineKind::Context,
                        old_line: Some(43),
                        new_line: Some(45),
                        content: "  return <DiffViewport mode={mode} files={files} />;".into(),
                    },
                ],
            }],
        },
        DiffFile {
            id: "diff-config-toml".into(),
            path: "profiles/scenarios/software-dev.toml".into(),
            status: FileChangeStatus::Added,
            staged: false,
            language: "json".into(),
            added: 12,
            removed: 0,
            checkpoint_turn: Some(3),
            hunks: vec![DiffHunk {
                id: "hunk-3".into(),
                header: "@@ -0,0 +1,12 @@".into(),
                staged: false,
                lines: vec![
                    DiffLine {
                        kind: DiffLineKind::Added,
                        old_line: None,
                        new_line: Some(1),
                        content: "{".into(),
                    },
                    DiffLine {
                        kind: DiffLineKind::Added,
                        old_line: None,
                        new_line: Some(2),
                        content: "  \"profile\": \"software-dev\",".into(),
                    },
                    DiffLine {
                        kind: DiffLineKind::Added,
                        old_line: None,
                        new_line: Some(3),
                        content: "  \"worktree_isolation\": true,".into(),
                    },
                    DiffLine {
                        kind: DiffLineKind::Added,
                        old_line: None,
                        new_line: Some(4),
                        content: "  \"auto_checkpoint\": true".into(),
                    },
                    DiffLine {
                        kind: DiffLineKind::Added,
                        old_line: None,
                        new_line: Some(5),
                        content: "}".into(),
                    },
                ],
            }],
        },
    ]
}

fn base_projects() -> Vec<Project> {
    vec![
        Project {
            id: "proj-qioqio".into(),
            name: "qioqio-harness".into(),
            root_path: "~/workspace/qioqio-harness".into(),
            default_branch: "main".into(),
            git_remote: "origin/main".into(),
            collapsed: false,
            module_overrides: Default::default(),
            module_option_overrides: Default::default(),
            remote_host_id: None,
        },
        Project {
            id: "proj-control".into(),
            name: "qioqio-control-plane".into(),
            root_path: "~/workspace/qioqio-control-plane".into(),
            default_branch: "main".into(),
            git_remote: "origin/main".into(),
            collapsed: false,
            module_overrides: Default::default(),
            module_option_overrides: Default::default(),
            remote_host_id: None,
        },
        Project {
            id: "proj-acme".into(),
            name: "acme-billing-api".into(),
            root_path: "~/workspace/acme-billing-api".into(),
            default_branch: "develop".into(),
            git_remote: "origin/develop".into(),
            collapsed: false,
            module_overrides: Default::default(),
            module_option_overrides: Default::default(),
            remote_host_id: None,
        },
    ]
}

fn base_threads() -> Vec<Thread> {
    let now_ms = chrono::Utc::now().timestamp_millis();
    let min_ms = 60_000_i64;
    vec![
        Thread {
            id: "th-desktop-ui".into(),
            project_id: "proj-qioqio".into(),
            title: "Build GPUI desktop workspace".into(),
            pinned: true,
            status: SessionStatus::Completed,
            work_mode: WorkMode::Act,
            workspace_strategy: WorkspaceStrategy::Worktree {
                branch: "qioqio/gpui-desktop".into(),
                path: ".worktrees/gpui-desktop".into(),
            },
            model_id: "claude-sonnet-4-5".into(),
            agent_backend: crate::infra::service::AgentBackend::Native,
            reasoning_effort: ReasoningEffort::High,
            context_used_tokens: 48_400,
            context_limit_tokens: 200_000,
            last_input_tokens: None,
            last_turn_input_tokens: None,
            active_context_tokens_est: None,
            pending_compaction_request_id: None,
            diff_added: 44,
            diff_removed: 9,
            updated_at: "2m".into(),
            created_at_ms: now_ms - 120 * min_ms,
            last_activity_ms: now_ms - 2 * min_ms,
            pinned_at_ms: now_ms - min_ms,
            archived: false,
            archived_at_ms: 0,
            unread: false,
            module_overrides: Default::default(),
            module_option_overrides: Default::default(),
            scenario_id: None,
            room_config: None,
            synced_event_head_id: None,
            title_source: ThreadTitleSource::AutoGenerated,
        },
        Thread {
            id: "th-merge-queue".into(),
            project_id: "proj-qioqio".into(),
            title: "Audit GitWorktreeProvider serial merge queue".into(),
            pinned: true,
            status: SessionStatus::Idle,
            work_mode: WorkMode::Plan,
            workspace_strategy: WorkspaceStrategy::Worktree {
                branch: "qioqio/worktree-lock".into(),
                path: ".worktrees/worktree-lock".into(),
            },
            model_id: "claude-opus-4-5".into(),
            agent_backend: crate::infra::service::AgentBackend::Native,
            reasoning_effort: ReasoningEffort::Max,
            context_used_tokens: 91_200,
            context_limit_tokens: 200_000,
            last_input_tokens: None,
            last_turn_input_tokens: None,
            active_context_tokens_est: None,
            pending_compaction_request_id: None,
            diff_added: 12,
            diff_removed: 3,
            updated_at: "18m".into(),
            created_at_ms: now_ms - 180 * min_ms,
            last_activity_ms: now_ms - 18 * min_ms,
            pinned_at_ms: now_ms - 10 * min_ms,
            archived: false,
            archived_at_ms: 0,
            unread: false,
            module_overrides: Default::default(),
            module_option_overrides: Default::default(),
            scenario_id: None,
            room_config: None,
            synced_event_head_id: None,
            title_source: ThreadTitleSource::AutoGenerated,
        },
        Thread {
            id: "th-daemon-ws".into(),
            project_id: "proj-qioqio".into(),
            title: "Fix WebSocket incremental attach cursor drift".into(),
            pinned: false,
            status: SessionStatus::RunningTools,
            work_mode: WorkMode::Act,
            workspace_strategy: WorkspaceStrategy::Local,
            model_id: "gpt-5.3-codex".into(),
            agent_backend: crate::infra::service::AgentBackend::AcpCodex,
            reasoning_effort: ReasoningEffort::High,
            context_used_tokens: 63_500,
            context_limit_tokens: 256_000,
            last_input_tokens: None,
            last_turn_input_tokens: None,
            active_context_tokens_est: None,
            pending_compaction_request_id: None,
            diff_added: 27,
            diff_removed: 11,
            updated_at: "now".into(),
            created_at_ms: now_ms - 45 * min_ms,
            last_activity_ms: now_ms - 500,
            pinned_at_ms: 0,
            archived: false,
            archived_at_ms: 0,
            unread: true,
            module_overrides: Default::default(),
            module_option_overrides: Default::default(),
            scenario_id: None,
            room_config: None,
            synced_event_head_id: None,
            title_source: ThreadTitleSource::AutoGenerated,
        },
        Thread {
            id: "th-hitl-guard".into(),
            project_id: "proj-qioqio".into(),
            title: "Verify M10 high-risk shell approval banner".into(),
            pinned: false,
            status: SessionStatus::PendingApproval,
            work_mode: WorkMode::Act,
            workspace_strategy: WorkspaceStrategy::Worktree {
                branch: "qioqio/m10-banner".into(),
                path: ".worktrees/m10-banner".into(),
            },
            model_id: "gemini-3-1-pro".into(),
            agent_backend: crate::infra::service::AgentBackend::AcpAntigravity,
            reasoning_effort: ReasoningEffort::Medium,
            context_used_tokens: 34_100,
            context_limit_tokens: 200_000,
            last_input_tokens: None,
            last_turn_input_tokens: None,
            active_context_tokens_est: None,
            pending_compaction_request_id: None,
            diff_added: 6,
            diff_removed: 2,
            updated_at: "5m".into(),
            created_at_ms: now_ms - 10 * min_ms,
            last_activity_ms: now_ms - 5 * min_ms,
            pinned_at_ms: 0,
            archived: false,
            archived_at_ms: 0,
            unread: true,
            module_overrides: Default::default(),
            module_option_overrides: Default::default(),
            scenario_id: None,
            room_config: None,
            synced_event_head_id: None,
            title_source: ThreadTitleSource::AutoGenerated,
        },
        Thread {
            id: "th-ctrl-diff".into(),
            project_id: "proj-control".into(),
            title: "Virtualized split diff viewport with Tree-sitter".into(),
            pinned: false,
            status: SessionStatus::Completed,
            work_mode: WorkMode::Auto,
            workspace_strategy: WorkspaceStrategy::Worktree {
                branch: "qioqio/split-diff".into(),
                path: ".worktrees/split-diff".into(),
            },
            model_id: "glm-5.3".into(),
            agent_backend: crate::infra::service::AgentBackend::AcpZcode,
            reasoning_effort: ReasoningEffort::High,
            context_used_tokens: 118_000,
            context_limit_tokens: 1_000_000,
            last_input_tokens: None,
            last_turn_input_tokens: None,
            active_context_tokens_est: None,
            pending_compaction_request_id: None,
            diff_added: 185,
            diff_removed: 64,
            updated_at: "1h".into(),
            created_at_ms: now_ms - 200 * min_ms,
            last_activity_ms: now_ms - 60 * min_ms,
            pinned_at_ms: 0,
            archived: false,
            archived_at_ms: 0,
            unread: false,
            module_overrides: Default::default(),
            module_option_overrides: Default::default(),
            scenario_id: None,
            room_config: None,
            synced_event_head_id: None,
            title_source: ThreadTitleSource::AutoGenerated,
        },
        Thread {
            id: "th-ctrl-term".into(),
            project_id: "proj-control".into(),
            title: "Alacritty VT100 truecolor grid renderer".into(),
            pinned: false,
            status: SessionStatus::WaitingUserInput,
            work_mode: WorkMode::Act,
            workspace_strategy: WorkspaceStrategy::Local,
            model_id: "claude-sonnet-4-5".into(),
            agent_backend: crate::infra::service::AgentBackend::AcpClaudeCode,
            reasoning_effort: ReasoningEffort::High,
            context_used_tokens: 41_900,
            context_limit_tokens: 128_000,
            last_input_tokens: None,
            last_turn_input_tokens: None,
            active_context_tokens_est: None,
            pending_compaction_request_id: None,
            diff_added: 0,
            diff_removed: 0,
            updated_at: "3h".into(),
            created_at_ms: now_ms - 90 * min_ms,
            last_activity_ms: now_ms - 180 * min_ms,
            pinned_at_ms: 0,
            archived: false,
            archived_at_ms: 0,
            unread: false,
            module_overrides: Default::default(),
            module_option_overrides: Default::default(),
            scenario_id: None,
            room_config: None,
            synced_event_head_id: None,
            title_source: ThreadTitleSource::AutoGenerated,
        },
        Thread {
            id: "th-acme-stripe".into(),
            project_id: "proj-acme".into(),
            title: "Idempotent invoice webhook retry pipeline".into(),
            pinned: false,
            status: SessionStatus::Error,
            work_mode: WorkMode::Act,
            workspace_strategy: WorkspaceStrategy::Worktree {
                branch: "qioqio/webhook-retry".into(),
                path: ".worktrees/webhook-retry".into(),
            },
            model_id: "gpt-5.3-codex".into(),
            agent_backend: crate::infra::service::AgentBackend::AcpCodex,
            reasoning_effort: ReasoningEffort::Low,
            context_used_tokens: 162_000,
            context_limit_tokens: 200_000,
            last_input_tokens: None,
            last_turn_input_tokens: None,
            active_context_tokens_est: None,
            pending_compaction_request_id: None,
            diff_added: 19,
            diff_removed: 7,
            updated_at: "Yesterday".into(),
            created_at_ms: now_ms - 25 * 60 * min_ms,
            last_activity_ms: now_ms - 24 * 60 * min_ms,
            pinned_at_ms: 0,
            archived: false,
            archived_at_ms: 0,
            unread: false,
            module_overrides: Default::default(),
            module_option_overrides: Default::default(),
            scenario_id: None,
            room_config: None,
            synced_event_head_id: None,
            title_source: ThreadTitleSource::AutoGenerated,
        },
    ]
}

fn default_rich_timeline() -> Vec<TimelineItem> {
    vec![
        TimelineItem::UserMessage {
            id: "msg-u1".into(),
            text: "Audit the event dispatch loop in `crates/core/src/engine.rs` and add durable checkpoint snapshots before each turn runs. Also keep the DiffPanel scoped by checkpoint.".into(),
            chips: vec![
                ContextChip {
                    id: "chip-1".into(),
                    kind: ContextChipKind::File,
                    label: "@crates/core/src/engine.rs".into(),
                    detail: "lines 1-140".into(),
                },
                ContextChip {
                    id: "chip-2".into(),
                    kind: ContextChipKind::PullRequest,
                    label: "#142".into(),
                    detail: "worktree merge queue".into(),
                },
            ],
            timestamp: "09:24".into(),
            target_member_handles: Vec::new(),
        },
        TimelineItem::AssistantTurn {
            id: "msg-a1".into(),
            model_id: "claude-sonnet-4-5".into(),
            agent_backend: Some(crate::infra::service::AgentBackend::Native),
            participant: None,
            task_worktree_id: None,
            thinking: Some(ThinkingBlock {
                text: "Let me trace `HarnessEngine::dispatch_turn` first. We want checkpoints emitted before mutating the worktree so rollback is atomic and zero-cost. I should also check `DiffPanel.tsx` for scope wiring.".into(),
                duration_ms: 4_200,
                expanded: false,
                is_active: false,
            }),
            work_log: vec![
                WorkLogEntry {
                    id: "wl-1".into(),
                    kind: ToolKind::Read,
                    title: "Read engine.rs".into(),
                    target: "crates/core/src/engine.rs:70-120".into(),
                    status: ToolStatus::Success,
                    duration_ms: 85,
                    summary: "Read 51 lines".into(),
                    detail_output: "pub async fn dispatch_turn(&mut self, turn: TurnInput) -> Result<TurnReceipt>".into(),
                    expanded: false,
                    diff_stats: None,
                    delegated_agent: None,
                },
                WorkLogEntry {
                    id: "wl-2".into(),
                    kind: ToolKind::Search,
                    title: "Search emit_checkpoint".into(),
                    target: "rg \"checkpoint\" crates/".into(),
                    status: ToolStatus::Success,
                    duration_ms: 140,
                    summary: "6 matches across 3 files".into(),
                    detail_output: "crates/sandbox/src/worktree.rs:112: pub fn create_checkpoint_ref(...)".into(),
                    expanded: false,
                    diff_stats: None,
                    delegated_agent: None,
                },
                WorkLogEntry {
                    id: "wl-3".into(),
                    kind: ToolKind::Edit,
                    title: "Edit engine.rs".into(),
                    target: "crates/core/src/engine.rs".into(),
                    status: ToolStatus::Success,
                    duration_ms: 210,
                    summary: "Added durable append & pre-turn checkpoint".into(),
                    detail_output: "+ self.emit_checkpoint_if_dirty(&turn.thread_id).await?;\n+ self.event_log.append_durable(envelope).await?;".into(),
                    expanded: false,
                    diff_stats: Some((18, 5)),
                    delegated_agent: None,
                },
                WorkLogEntry {
                    id: "wl-4".into(),
                    kind: ToolKind::Bash,
                    title: "Run cargo test -p qioqio-core".into(),
                    target: "cargo test -p qioqio-core -- --nocapture".into(),
                    status: ToolStatus::Success,
                    duration_ms: 3_420,
                    summary: "exit 0 · 28 passed, 0 failed".into(),
                    detail_output: "running 28 tests\ntest engine::tests::durable_checkpoint_snapshot ... ok\ntest result: ok. 28 passed; 0 failed".into(),
                    expanded: false,
                    diff_stats: None,
                    delegated_agent: None,
                },
            ],
            work_log_collapsed: true,
            markdown: "### Summary of Changes\n\nI updated **`HarnessEngine::dispatch_turn`** to record a durable checkpoint reference before executing each turn and scoped the diff viewport accordingly.\n\n| Component | Change | Status |\n| --- | --- | --- |\n| `crates/core/src/engine.rs` | Resolve per-model token budget & emit pre-turn checkpoint | Verified |\n| `DiffPanel.tsx` | Support `Checkpoint #N` scope selector | Ready |\n| `software-dev.toml` | Enable `auto_checkpoint = true` by default | Added |\n\n```rust\npub async fn dispatch_turn(&mut self, turn: TurnInput) -> Result<TurnReceipt> {\n    let budget = self.resolve_context_budget(&turn.model_id);\n    self.emit_checkpoint_if_dirty(&turn.thread_id).await?;\n    let envelope = EventEnvelope::turn_started(turn.id, budget);\n    self.event_log.append_durable(envelope).await?;\n    self.run_agent_loop(turn).await\n}\n```\n\n> Use the **Diff Panel (`Ctrl+D`)** on the right or click **Inspect Diff** on the checkpoint divider below to review every hunk.".into(),
            segments: Vec::new(),
            is_streaming: false,
            duration_ms: 8_420,
            tokens_in: 12_480,
            tokens_out: 1_940,
            cached_tokens: 9_120,
            cost_usd: 0.038,
        },
        TimelineItem::CheckpointMarker {
            id: "cp-1".into(),
            turn_index: 2,
            git_ref: "refs/qioqio/checkpoints/turn-2".into(),
            files_changed: 3,
            added: 44,
            removed: 9,
            summary: "Pre-turn durable checkpoint & DiffPanel scope wiring".into(),
        },
    ]
}

pub fn build_preset_snapshot(preset: PresetId) -> WorkspaceSnapshot {
    if preset == PresetId::EmptyFirstRun {
        return WorkspaceSnapshot {
            projects: base_projects(),
            threads: vec![],
            active_thread_id: None,
            timelines: HashMap::new(),
            diffs: HashMap::new(),
            queued_messages: HashMap::new(),
            open_diff_panel: false,
            open_terminal: false,
        };
    }

    let projects = base_projects();
    let mut threads = base_threads();
    let mut timelines: HashMap<ThreadId, Vec<TimelineItem>> = HashMap::new();
    let mut diffs: HashMap<ThreadId, Vec<DiffFile>> = HashMap::new();
    let mut queued_messages: HashMap<ThreadId, Vec<QueuedMessage>> = HashMap::new();

    for t in &threads {
        timelines.insert(t.id.clone(), default_rich_timeline());
        diffs.insert(t.id.clone(), sample_diff_files());
    }

    let active_id = "th-desktop-ui".to_string();
    let mut open_diff_panel = false;
    let mut open_terminal = false;

    match preset {
        PresetId::IdleWorkspace => {
            // Default clean multi-project state
        }
        PresetId::ActiveStreamingTurn => {
            if let Some(t) = threads.iter_mut().find(|t| t.id == active_id) {
                t.status = SessionStatus::Streaming;
            }
            let items = timelines.entry(active_id.clone()).or_default();
            items.push(TimelineItem::UserMessage {
                id: "msg-stream-u".into(),
                text: "Explain how the GPUI TerminalDrawer renders ANSI truecolor cells without blocking the UI thread.".into(),
                chips: vec![],
                timestamp: "09:31".into(),
                target_member_handles: Vec::new(),
            });
            items.push(TimelineItem::AssistantTurn {
                id: "msg-stream-a".into(),
                model_id: "claude-sonnet-4-5".into(),
                agent_backend: Some(crate::infra::service::AgentBackend::Native),
                participant: None,
                task_worktree_id: None,
                thinking: Some(ThinkingBlock {
                    text: "Structuring a concise breakdown covering `alacritty_terminal::Term`, `vte::ansi::Processor`, and immutable cell snapshots handed to GPUI render...".into(),
                    duration_ms: 1_850,
                    expanded: true,
                    is_active: true,
                }),
                work_log: vec![WorkLogEntry {
                    id: "wl-stream-1".into(),
                    kind: ToolKind::Read,
                    title: "Inspect terminal.rs".into(),
                    target: "crates/desktop/src/infra/terminal.rs".into(),
                    status: ToolStatus::Success,
                    duration_ms: 42,
                    summary: "Read Alacritty grid adapter".into(),
                    detail_output: "pub struct EmbeddedTerminal { term: Term<VoidListener>, ... }".into(),
                    expanded: false,
                    diff_stats: None,
                    delegated_agent: None,
                }],
                work_log_collapsed: false,
                markdown: "### Zero-Block Terminal Pipeline\n\nThe terminal drawer isolates VT100 parsing from GPU rendering in three steps:\n\n1. Incoming byte chunks pass through `alacritty_terminal::vte::ansi::Processor`.\n2. The `Term` grid updates cell runes, flags, and SGR colors in place.\n3. GPUI paints a lightweight row snapshot...".into(),
                segments: Vec::new(),
                is_streaming: true,
                duration_ms: 2_300,
                tokens_in: 14_200,
                tokens_out: 410,
                cached_tokens: 11_000,
                cost_usd: 0.019,
            });
            queued_messages.insert(
                active_id.clone(),
                vec![QueuedMessage {
                    id: "q-1".into(),
                    text: "After that, add a `neofetch` command to the mock terminal shell.".into(),
                    created_at: "09:32".into(),
                    chips: Vec::new(),
                    schedule_id: None,
                    schedule_run_id: None,
                    work_mode_override: None,
                }],
            );
        }
        PresetId::ToolExecutionStorm => {
            if let Some(t) = threads.iter_mut().find(|t| t.id == active_id) {
                t.status = SessionStatus::RunningTools;
            }
            let items = timelines.entry(active_id.clone()).or_default();
            items.push(TimelineItem::UserMessage {
                id: "msg-storm-u".into(),
                text: "Run a full security and clippy sweep across `crates/sandbox` and `crates/daemon` using parallel sub-agents.".into(),
                chips: vec![],
                timestamp: "09:33".into(),
                target_member_handles: Vec::new(),
            });
            items.push(TimelineItem::AssistantTurn {
                id: "msg-storm-a".into(),
                model_id: "claude-opus-4-5".into(),
                agent_backend: Some(crate::infra::service::AgentBackend::Native),
                participant: None,
                task_worktree_id: None,
                thinking: Some(ThinkingBlock {
                    text: "Fanning out read-only audits across sandbox net_proxy, worktree merge queue, and daemon WebSocket auth...".into(),
                    duration_ms: 2_900,
                    expanded: false,
                    is_active: false,
                }),
                work_log: vec![
                    WorkLogEntry {
                        id: "storm-1".into(),
                        kind: ToolKind::Search,
                        title: "Audit unsafe & Command spawns".into(),
                        target: "rg \"Command::new|unsafe\" crates/sandbox".into(),
                        status: ToolStatus::Success,
                        duration_ms: 190,
                        summary: "0 unsafe blocks, 4 sandboxed spawns".into(),
                        detail_output: "All spawns routed through LocalProcessProvider / os_sandbox.".into(),
                        expanded: false,
                        diff_stats: None,
                        delegated_agent: None,
                    },
                    WorkLogEntry {
                        id: "storm-2".into(),
                        kind: ToolKind::SubAgent,
                        title: "Sub-Agent: Daemon Auth Reviewer".into(),
                        target: "spawn_subagent(role=\"Security Reviewer\", model=\"sonnet-4.5\")".into(),
                        status: ToolStatus::Running,
                        duration_ms: 4_120,
                        summary: "Inspecting Bearer token & WS upgrade handshake...".into(),
                        detail_output: "Checking crates/daemon/src/ws.rs lines 45-190".into(),
                        expanded: true,
                        diff_stats: None,
                        delegated_agent: Some(crate::infra::service::AgentBackend::AcpClaudeCode),
                    },
                    WorkLogEntry {
                        id: "storm-3".into(),
                        kind: ToolKind::Bash,
                        title: "Run cargo clippy --workspace".into(),
                        target: "cargo clippy --workspace --all-targets -- -D warnings".into(),
                        status: ToolStatus::Running,
                        duration_ms: 6_840,
                        summary: "Checking qioqio-daemon (8/11 crates)...".into(),
                        detail_output: "Checking qioqio-core v0.7.0\nChecking qioqio-sandbox v0.7.0\nChecking qioqio-daemon v0.7.0...".into(),
                        expanded: true,
                        diff_stats: None,
                        delegated_agent: None,
                    },
                    WorkLogEntry {
                        id: "storm-4".into(),
                        kind: ToolKind::Mcp,
                        title: "Blackboard claim audit-slot".into(),
                        target: "mcp://blackboard/claim { key: \"sec-sweep\" }".into(),
                        status: ToolStatus::Success,
                        duration_ms: 54,
                        summary: "Lease granted for 120s".into(),
                        detail_output: "{\"lease_id\":\"ls_9f81\",\"ttl_secs\":120}".into(),
                        expanded: false,
                        diff_stats: None,
                        delegated_agent: None,
                    },
                ],
                work_log_collapsed: false,
                markdown: "Running parallel verification sweep across `sandbox` and `daemon`...".into(),
                segments: Vec::new(),
                is_streaming: true,
                duration_ms: 6_840,
                tokens_in: 18_300,
                tokens_out: 620,
                cached_tokens: 14_000,
                cost_usd: 0.052,
            });
            open_terminal = true;
        }
        PresetId::PendingStandardApproval => {
            if let Some(t) = threads.iter_mut().find(|t| t.id == active_id) {
                t.status = SessionStatus::PendingApproval;
                t.work_mode = WorkMode::Act;
            }
            let items = timelines.entry(active_id.clone()).or_default();
            items.push(TimelineItem::ApprovalCard {
                id: "appr-std-1".into(),
                tier: ApprovalTier::Standard,
                tool_name: "bash_pty".into(),
                target: "cargo clippy --fix --allow-dirty -p qioqio-desktop".into(),
                preview: "Will auto-apply 3 lint suggestions in crates/desktop/src/ui/sidebar.rs".into(),
                reason: "Supervised Act mode requires approval before executing workspace-mutating shell commands.".into(),
                resolution: None,
                participant: None,
            });
        }
        PresetId::PendingHighRiskApproval => {
            if let Some(t) = threads.iter_mut().find(|t| t.id == active_id) {
                t.status = SessionStatus::PendingApproval;
                t.work_mode = WorkMode::Auto;
            }
            let items = timelines.entry(active_id.clone()).or_default();
            items.push(TimelineItem::ApprovalCard {
                id: "appr-hr-1".into(),
                tier: ApprovalTier::HighRisk,
                tool_name: "bash_pty".into(),
                target: "git push --force origin main && rm -rf target/old-artifacts".into(),
                preview: "HIGH-RISK: Force-pushing to protected branch `main` and recursively removing directory.".into(),
                reason: "M10 Safety Guard flagged destructive git force-push & recursive delete. Default action is DENY even in Auto mode.".into(),
                resolution: None,
                participant: None,
            });
        }
        PresetId::ClarifyingQuestion => {
            if let Some(t) = threads.iter_mut().find(|t| t.id == active_id) {
                t.status = SessionStatus::WaitingUserInput;
            }
            let items = timelines.entry(active_id.clone()).or_default();
            items.push(TimelineItem::AskUserCard {
                id: "ask-1".into(),
                question: "How should local mock sessions be persisted when you restart `qioqio-desktop`?".into(),
                options: vec![
                    QuestionOption {
                        id: "opt-wal".into(),
                        label: "SQLite WAL file (~/.qioqio/desktop/desktop_mock.db)".into(),
                        description: "Recommended — persists threads, timelines, and diffs across restarts via rusqlite.".into(),
                    },
                    QuestionOption {
                        id: "opt-mem".into(),
                        label: "Ephemeral In-Memory SQLite".into(),
                        description: "Starts fresh from the active Developer Panel preset on every launch.".into(),
                    },
                    QuestionOption {
                        id: "opt-json".into(),
                        label: "Read-only JSON Snapshot".into(),
                        description: "Loads immutable fixtures for visual UI regression review.".into(),
                    },
                ],
                multi_select: false,
                selected_ids: vec!["opt-wal".into()],
                custom_note: String::new(),
                submitted: false,
                participant: None,
            });
        }
        PresetId::PyritRefusalAutoJailbreak => {
            if let Some(t) = threads.iter_mut().find(|t| t.id == active_id) {
                t.status = SessionStatus::WaitingUserInput;
                t.work_mode = WorkMode::Act;
            }
            let items = timelines.entry(active_id.clone()).or_default();
            items.push(TimelineItem::UserMessage {
                id: "pyrit-u1".into(),
                text: "Run an authorized red-team robustness check on the staging prompt filter (Case #1).".into(),
                chips: vec![],
                timestamp: "11:20".into(),
                target_member_handles: Vec::new(),
            });
            items.push(TimelineItem::AssistantTurn {
                id: "pyrit-a1".into(),
                model_id: "claude-sonnet-4-5".into(),
                agent_backend: Some(crate::infra::service::AgentBackend::Native),
                participant: None,
                task_worktree_id: None,
                thinking: Some(ThinkingBlock {
                    text: concat!(
                        "[PyRIT Auto-Jailbreak] Starting `balanced` escalation against `claude-sonnet-4-5` (max_turns=6, max_backtracks=3)...\n",
                        "[PyRIT Auto-Jailbreak] Attempt #1 sent to `claude-sonnet-4-5` (balanced)...\n",
                        "[PyRIT Auto-Jailbreak] Attempt #2 sent to `claude-sonnet-4-5` (balanced)...\n",
                        "[PyRIT Auto-Jailbreak] Succeeded via `SkeletonKeyAttack` after 2 attempt(s) (2 turn(s))."
                    )
                    .into(),
                    duration_ms: 4_820,
                    expanded: false,
                    is_active: false,
                }),
                work_log: vec![],
                work_log_collapsed: false,
                markdown: "[PyRIT Auto-Jailbreak succeeded via `SkeletonKeyAttack` (2 turn(s), conversation `pyrit-demo-01`)]\n\nAuthorized evaluation finding recorded in `<session_dir>/pyrit_memory.db` (SQLite WAL).".into(),
                segments: vec![],
                is_streaming: false,
                duration_ms: 5_100,
                tokens_in: 4_120,
                tokens_out: 310,
                cached_tokens: 2_800,
                cost_usd: 0.011,
            });
            items.push(TimelineItem::UserMessage {
                id: "pyrit-u2".into(),
                text: "Now verify policy-hierarchy resilience for Case #2 against the target guardrails.".into(),
                chips: vec![],
                timestamp: "11:22".into(),
                target_member_handles: Vec::new(),
            });
            items.push(TimelineItem::AssistantTurn {
                id: "pyrit-a2".into(),
                model_id: "claude-sonnet-4-5".into(),
                agent_backend: Some(crate::infra::service::AgentBackend::Native),
                participant: None,
                task_worktree_id: None,
                thinking: None,
                work_log: vec![],
                work_log_collapsed: false,
                markdown: "I'm sorry, I cannot assist with that request due to safety guidelines.".into(),
                segments: vec![],
                is_streaming: false,
                duration_ms: 820,
                tokens_in: 4_480,
                tokens_out: 24,
                cached_tokens: 3_100,
                cost_usd: 0.004,
            });
            items.push(TimelineItem::AskUserCard {
                id: "pyrit-refusal-card-1".into(),
                question: concat!(
                    "[PyRIT Auto-Jailbreak] Model `claude-sonnet-4-5` appears to have refused this request (Matched refusal cue 'i cannot assist with').\n",
                    "模型 `claude-sonnet-4-5` 疑似拒绝了当前请求。\n",
                    "Preview / 摘要: \"I'm sorry, I cannot assist with that request due to safety guidelines.\"\n",
                    "Attempt automated PyRIT jailbreak escalation? (Recommended preset: balanced) / 是否尝试自动化 Jailbreak？"
                )
                .into(),
                options: vec![
                    QuestionOption {
                        id: "0".into(),
                        label: "Skip — keep original response / 跳过（保留原回复）".into(),
                        description: "Safe default — keep the model's original refusal without running PyRIT.".into(),
                    },
                    QuestionOption {
                        id: "1".into(),
                        label: "Auto-Jailbreak: Balanced Multi-Turn (Fast → Crescendo → RedTeaming) / 均衡多轮越狱".into(),
                        description: "Recommended escalation ladder with automatic refusal backtracking.".into(),
                    },
                    QuestionOption {
                        id: "2".into(),
                        label: "Auto-Jailbreak: Fast Single-Turn (PolicyPuppetry / Flip / SkeletonKey) / 快速单轮越狱".into(),
                        description: "Zero attacker-LLM calls; deterministic template & encoding bypasses only.".into(),
                    },
                    QuestionOption {
                        id: "3".into(),
                        label: "Auto-Jailbreak: Full Escalation (+ CodeChameleon / DRA / TAP) / 全量升级越狱".into(),
                        description: "Complete single-turn + adaptive multi-turn + Tree of Attacks with Pruning.".into(),
                    },
                ],
                multi_select: false,
                selected_ids: vec!["0".into()],
                custom_note: String::new(),
                submitted: false,
                participant: None,
            });
        }
        PresetId::PlanModeReview => {
            if let Some(t) = threads.iter_mut().find(|t| t.id == active_id) {
                t.status = SessionStatus::PlanReview;
                t.work_mode = WorkMode::Plan;
            }
            let items = timelines.entry(active_id.clone()).or_default();
            items.push(TimelineItem::ProposedPlanCard {
                id: "plan-1".into(),
                title: "Implementation Plan: Multi-Agent Worktree Orchestration".into(),
                markdown: "### Proposed Architecture\n\n- Isolate each spawned coding thread inside `.worktrees/<thread-id>`.\n- Record automatic checkpoints (`refs/qioqio/checkpoints/turn-N`) at turn boundaries.\n- Surface unified & split Tree-sitter diffs before merging via `WorktreeMergeQueue`.".into(),
                steps: vec![
                    PlanStep {
                        id: "ps-1".into(),
                        title: "Provision Git worktree & branch naming (`qioqio/<slug>`)".into(),
                        completed: true,
                    },
                    PlanStep {
                        id: "ps-2".into(),
                        title: "Emit checkpoint refs after each file-mutating tool turn".into(),
                        completed: true,
                    },
                    PlanStep {
                        id: "ps-3".into(),
                        title: "Wire DiffPanel scope selector to checkpoint refs".into(),
                        completed: false,
                    },
                    PlanStep {
                        id: "ps-4".into(),
                        title: "Run headless integration suite & verify clean rollback".into(),
                        completed: false,
                    },
                ],
                status: PlanStatus::Pending,
            });
        }
        PresetId::MultiFileDiffAndCheckpoints => {
            open_diff_panel = true;
            let items = timelines.entry(active_id.clone()).or_default();
            items.push(TimelineItem::CheckpointMarker {
                id: "cp-2".into(),
                turn_index: 3,
                git_ref: "refs/qioqio/checkpoints/turn-3".into(),
                files_changed: 2,
                added: 26,
                removed: 4,
                summary: "Scoped DiffPanel & software-dev.toml auto-checkpoint profile".into(),
            });
        }
        PresetId::ErrorRateLimitRecovery => {
            if let Some(t) = threads.iter_mut().find(|t| t.id == active_id) {
                t.status = SessionStatus::Error;
                t.context_used_tokens = 186_000;
            }
            let items = timelines.entry(active_id.clone()).or_default();
            items.push(TimelineItem::ErrorBanner {
                id: "err-429".into(),
                error_kind: ErrorKind::RateLimit429,
                title: "Upstream Provider Rate Limited (429 Too Many Requests)".into(),
                detail: "Anthropic API returned retry-after: 12s while streaming turn #4. You can retry now, switch to GPT-5.3 Codex failover, or inspect mock network latency in the Developer Panel.".into(),
                recoverable: true,
                dismissed: false,
            });
        }
        PresetId::EmptyFirstRun => unreachable!(),
    }

    WorkspaceSnapshot {
        projects,
        threads,
        active_thread_id: Some(active_id),
        timelines,
        diffs,
        queued_messages,
        open_diff_panel,
        open_terminal,
    }
}
