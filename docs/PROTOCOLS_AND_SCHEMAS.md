# 协议与 Schema 契约（PROTOCOLS_AND_SCHEMAS）

本文档严格对应 `crates/cli/src/{main,commands}.rs`、`crates/cli/src/{wiring/,policy/,auth/,i18n/}`、`crates/cli/src/ui_core/`、`crates/cli/src/ui_iocraft/`、`crates/cli/src/interactive/{mod,hitl,slash,history,controller,controller_runtime,controller_ux,interception,distill,plain,mode_switch}.rs`、`crates/adapters/src/blackboard_mcp.rs`、`crates/daemon/src/protocol.rs`、`crates/plugins/src/m04_state_blackboard/` 与 `crates/core/src/event.rs`。

---

## 一、CLI 输出流、退出码与 13 个子命令契约

### 1.1 流分离与退出码约定（`crates/cli/src/main.rs`、`crates/cli/src/interactive/mod.rs`）

- **`stderr` 专用于诊断日志与可选进度摘要（含 `chat` TUI 隔离重定向）**：
  - `init_tracing()` 通过 `SharedLogSink`（过滤器优先级：`QIOQIO_LOG` > `RUST_LOG` > `"warn"`）默认将 `tracing_subscriber` 绑定到 `std::io::stderr`，确保 `stdout` 在 `--json` 与 `bb-mcp` 模式下绝对纯净；
  - `run` 与 `eval` 支持 `--progress` / `--no-progress`（缺省仅在 `stderr` 为交互终端 TTY 时自动开启，非 TTY 默认关闭）：开启时通过 `ProgressReporter` 严格向 `stderr` 输出单行进度（如 `[qioqio] stage=...`、`[qioqio] step=3/64 tool=... ok (118ms) | tokens: ...`、`[qioqio] verify=... | termination=...`、`[qioqio] eval ...`），绝不污染 `stdout`，且绝不输出原始工具参数、环境变量或文件内容；
  - 在 `chat --ui tui`（`iocraft` 内联流式模式，保持原生 Scrollback、不进入全屏备用缓冲区、不开启鼠标捕获）下，`LogSinkGuard` 通过 `SharedLogSink::redirect_to_file(..., 512)` 将 `tracing_subscriber` 输出（经 `strip_ansi_csi` 剥离 ANSI CSI/OSC 转义序列后）写入 `<session_dir>/session.log` 与 `512` 行有界内存环形缓冲区，避免污染内联流式画面；退出或 `Drop` 时自动恢复绑定 `stderr`。
- **退出码**：
  - `0`（`ExitCode::SUCCESS`）：命令执行成功；其中 `run` 必须同时满足 `outcome.verified == true` 且 `RunTermination::Completed`；`chat` 在 `/exit`、`/quit`、`Ctrl+D`、空闲时 `1.5s` 内连按两次 `Ctrl+C` 或 `--ui plain` 遇到 `stdin` `EOF` 时执行沙箱清理后以 `0` 正常退出。
  - `1`（`ExitCode::FAILURE`）：任何初始化或运行期错误退出（如非 TTY 下强制 `--ui tui`），或 `run` 返回 `!outcome.verified` / 非 `Completed` 终止状态（同时向 `stderr` 打印 `run did not verify cleanly: ...`）。

### 1.2 13 个子命令输入与输出结构

| 子命令 | `--json` 行为 | 核心 JSON 输出字段 / 协议输出 |
|---|---|---|
| `setup` | 不适用（5 步交互式初始化向导） | 支持 `--ui auto\|tui\|plain`、`--workdir <d>`、`--profiles-dir <d>`；配置语言（`zh-CN`/`en-US`）、本机凭据扫描与 `$QIOQIO_HOME/{config.toml,credentials.toml}`（`0600`） |
| `run` | 传入 `--json` 时输出 `AgentRunOutcome` JSON；否则仅打印 `final_output` 文本 | `task_id`, `agent_id`, `executor_kind`, `final_output`, `steps`, `usage` (`input_tokens`, `output_tokens`, `cached_tokens`, `cache_creation_tokens`, `reasoning_tokens`), `head_event_id`, `verified`, `termination`；支持 `--untrusted-repo` 隔离恶意仓库规则与 `.aiignore` 边界 |
| `chat` | 不适用（无 `--json`；交互式双前端会话） | `--ui auto\|tui\|plain`、`--untrusted-repo`；默认注入 `LiveEngineBackendHook`，共享事件流持久化到 `<session_dir>/events.jsonl` 与 `<log>.head`，TUI 日志重定向至 `<session_dir>/session.log` |
| `daemon` | 不适用（后台守护进程，由 `qioqio-daemon` 驱动） | 支持本地 IPC（`.sock`/Named Pipe，`--ipc-path`）、`--stdio`（`ssh://` 隧道）、`--ws <addr>` + `--token <bearer>` 鉴权 WebSocket、`--webhook <url>`、`--workdir`、`--untrusted-repo`；全量流经 `M10OutboundRedactor` 脱敏 |
| `attach` | 不适用（连接到存活中的守护会话，支持 `--ui auto\|tui\|plain`） | `<target>` 自动识别本地 `<session_id>`/socket 路径、`ssh://user@host/session` 与 `ws://\|wss://host:port`；支持 `--from-seq <n>` 断线增量追平、`--prompt <t>`、`/approve`/`/deny`/`/rewind`/`@agent` 及 `/detach`（调用 `detach_session` 退出前端并保持后台运行） |
| `recommend` | `--json` 输出完整结构；否则输出一行 `scenario=... topology=... sandbox=... safety=...` | `diagnostics` (`verifiability`, `breadth_parallelism`, `write_coupling`, `side_effect_risk`), `scenario_profile`, `topology`, `sandbox_kind`, `safety_level`, `recommended_plugins`, `source`, `rationale` |
| `replay` | `--json` 输出 JSON；不传 `--stats` 时纯文本输出 `Replayed <count> event(s).`，传入 `--stats` 时输出多行统计摘要（`Replay stats (head=...):`） | `log`, `head`, `count`, `events` (`EventEnvelope[]`)；仅当传入 `--stats` 时额外包含 `stats` 对象（不传 `--stats` 时保持向后兼容，不输出 `stats`） |
| `tree` | `--json` 输出 JSON；否则输出 `head=<event_id\|<none>>` | `log`, `head`, `total_events` |
| `agents` | **始终输出 Pretty JSON** | `profile_name`, `scenario`, `sandbox`, `executors` (`role`, `id`, `kind`, `executor_kind`, `model`, `acp_command`, `acp_args`, `acp_permission_policy`, `mcp_injection_mode`, `cli_command`), `plugins` (`PluginMetadata[]`，已过滤内部 `cli_runtime_policy`), `tools` (`[{"name", "read_only", "deferred", "tags"}]`) |
| `bb` | **始终输出 Pretty JSON**（支持 `read`/`write`/`claim`/`release`/`list`） | `read`: `{"found", "entry", ("key")}`<br>`write`: `{"key", "layer", "kind", "author", "version"}`<br>`claim`: `{"claimed", "key", "owner", "lease_secs"}`<br>`release`: `{"released", "key", "owner"}`<br>`list`: `{"entries": [...]}` |
| `bb-mcp` | 不适用（运行 MCP stdio 服务） | 经由 `stdin` / `stdout` 传输 NDJSON-RPC 2.0 帧 |
| `curate` | `--json` 输出 JSON 摘要；否则输出人类可读报告 | 无头馆长巡检：`--workdir <d>`（默认 `cwd`）、`--dry-run`（零写入预览）、`--force`（绕过冷却门限立即执行可逆归档）、`--json`；普通调用严格遵守脏标记 0 消耗短路、双门限、`72h` 冷却、内置与 `pinned: true` 只读锁及 5 次新手保护期；JSON 字段 `status` (`ok|skipped|dry_run|noop`)、`archived`、`merged`、`skipped_changed`、`report` |
| `eval` | `--json` 或 `--format json` 输出 JSON；`--out *.md` 默认输出 Markdown；版本化离线回归集见 `evals/core_regression_suite.json` 与 `docs/EVAL_BASELINE_REPORT.md` | `EvalSuiteReport`: `schema_version`, `suite_name`, `scaffolds_disabled`, `pass_at_1`, `pass_k`, `total_tokens`, `latency_ms`, `tasks`, 可选 `comparison`（仅传入 `--compare-deletion` 进行两轮对比时填充；单独 `--disable-scaffolds` 只跑单轮禁用脚手架评测，不输出 `comparison`） |
| `redteam` | `--json` 输出 JSON；否则 `convert` 输出转换后文本、`run` 输出 `outcome=... strategy=... turns=...` 摘要 | 离线 PyRIT 红队子命令族：`list`（能力清单 `module_id`/`presets`/`converters`）、`convert --prompt <p> --converters <c1,c2>`（21 个确定性转换器链）、`score --response <r> [--scorer substring\|regex\|non_refusal\|refusal_llm\|objective_llm] [--pattern <p>]`、`run --objective <o> [--preset ...] [--target-endpoint\|--raw-http-request ...] [--scorer-substring\|--scorer-regex ...] [--db <path>] [--mock-script <path>]`（显式外部目标免出站策略校验：操作者手输端点；模型触发的插件路径经 `WebEgressPolicy` fail-closed 校验并由 M10 升级 HITL） |
| `pyrit-mcp` | 不适用（运行 MCP stdio 服务） | 内置 stdio MCP Server（`HarnessMcpServer`），暴露 `pyrit_auto_jailbreak`/`pyrit_convert_prompt`/`pyrit_score_response`/`pyrit_get_transcript`/`pyrit_list_capabilities` 五个工具；支持 `--db <path>`、`--preset`、`--profile` |

### 1.3 `chat` 交互协议、Slash 命令与异步 `ChannelHitlApprover`

- **CLI 参数契约（`ChatArgs`，`crates/cli/src/commands.rs`）**：
  - 支持 `--profile <p>`（默认 `"software-dev"`）、`--model-profile <m>`、`--profile-overlay <f>`（可重复）、`--profiles-dir <d>`、`--workdir <d>`（默认 `"."`）、`--session-dir <d>`（默认 `<workdir>/.qioqio/sessions/<id>`）、`--resume <session_dir_or_log>`、`--ui auto|tui|plain`（默认 `auto`；非 TTY 下显式指定 `--ui tui` 直接报错退出）、`--prompt <initial_prompt>`、`--mock-script <j>`、`--disable-scaffolds`、`--model <id>`、`--provider <p>`、`--sandbox <local|git_worktree|docker>`、`--untrusted-repo`。
  - **显式排除的 `RunArgs` 标志**：`chat` 不接受 `--json`、`--progress`/`--no-progress`、`--topology`、`--max-steps`、`--max-tokens`、`--max-wall-secs`、`--set`、`--unset`、`--steering`、`--follow-up`（需其余结构化覆盖时通过 `--profile-overlay` 传入）。
- **多轮延续与中途转向协议（`InteractiveSessionController` / `InteractiveHistoryPlugin`）**：
  - 第 2 轮起以 `FollowUpTask` 延续同一会话，复用同一个持久化 `SandboxHandle`、`BlackboardStore` 与 `JsonlTreeEventLog`；Native 模式下由 `InteractiveHistoryPlugin::before_model` 将 `active_history` 拼接在 `Role::System` 消息之后，保持 `static_system_prefix` 与 `static_prefix_hash` 严格不变（外部 `acp`/`generic_cli` 执行器则通过 `format_external_history_prompt` 注入序列化对话历史）。
  - 轮次运行期间提交的非 `/` 用户文本通过 `session.push_steering(SteeringMessage::new(raw, "user"))` 注入下一执行波次，并在日志中落盘 `EventPayload::SteeringInject { content, source: "user" }`（JSON `"type": "steering_inject"`，见 `3.2`）。单按 `Ctrl+C` 仅触发当前轮次 `CancellationToken`（`watch::Sender<bool>`）而不退出进程。
- **共享 Slash 命令集（`SLASH_COMMANDS`，`crates/cli/src/interactive/slash.rs`）**：
  - 共 **42 条规范命令**（所有 `/` 命令字面量在全部语言下保持 100% 英文，说明文案支持 `en-US` / `zh-CN`；空参 `/` 命令弹出 `↑`/`↓` 键盘实时过滤选择器）：
    - **引导与语言/凭据诊断**：`/setup`、`/lang [zh|en]`、`/login <provider> <api_key>`（含 `/login custom` 与 `/login rescan`）、`/logout <provider>`、`/provider`、`/status`、`/doctor`；
    - **动态配置与模型热切换**：`/settings`（别名 `/config`，支持交互控制台、`/settings scope <session|user|project>`、`/settings set` 与自然语言 Diff 预览确认）、`/plugins`（M01–M13 热插拔）、`/model [name]`（扫描外置 Agent 与 `/models` 端点并支持 `--provider` / `--import-agent` 一键导入）、`/effort <low|medium|high|max>`；
    - **时间机器、自进化、多 Agent 与黑板**：`/rewind [<turn|id>] [--mode 1|2]`（Mode 1 仅回退记忆 / Mode 2 记忆+工作区快照）、`/distill [skill-name]`（预览并宿主写入 4 段式 `SKILL.md` + `M02::refresh_index`）、`/curate [--dry-run|--force]`（馆长巡检：预览/干跑/强制可逆归档 `.agents/skills/`，`[evolution].auto_curate_mode = "daemon_idle"` 时空闲检查点自动执行可逆归档闭环）、`/goal [<text>]`（钉住/查看粘性目标，写入审计事件并供 `M05` `pre_compact` 跨压缩保持）、`/history [query]`（SQLite FTS5 跨会话检索）、`/seed <har_path | raw_curl>`（导入鉴权种子至 `core:auth_seeds` 与 `Redactor`）、`/plan [on|off|status]`、`/approve`、`/focus <agent_id|main>`、`/kill <agent_id>`、`/team <dev-squad|audit-wolfpack|ctf-strike>`、`/retest [id]`、`/graph`（导出 `.qioqio/dag-graph.html`）、`/detach`、`/mode [normal|plan|<scenario>|next]`、`/undo`、`/new`、`/resume`、`/copy`（OSC 52 复制最后代码块或回复）、`/hud [on|off|toggle|status]`、`/stats`、`/tree`、`/tree rollback <event_id>`、`/bb`（别名 `/bb list`）、`/bb read <key>`、`/bb write <key> <value>`；
    - **会话视图控制**：`/compact`、`/clear`（仅清空界面不改 `events.jsonl`）、`/mouse`（TUI 切换鼠标捕获）、`/help`（`/?`）、`/exit` / `/quit`；
    - **项目记忆与模式胶囊快捷键**：`# <项目记忆>` 将规则追加到 `<workdir>/.qioqio/MEMORY.md`（仅 `#` 列出最近记忆，不可信仓库下禁用）；`Shift+Tab` 循环切换 `Normal` / `Plan Mode` / 场景模式胶囊。
  - 变更类命令（`/tree rollback`、`/compact`、`/settings set`、`/rewind`、`/new`、`/resume`、`/distill`）在轮次运行中会被控制器拒绝，需先等待完成或按 `Ctrl+C` 取消当前轮次。
- **TUI/Plain 统一协议扩展（`PaletteWidget`、终端控制序列与实时拦截）**：
  - **统一交互控件**：`Ctrl+K` 打开底部锚定 `PaletteWidget`（覆盖命令、设置、插件、模型、厂商、推理深度、`@` 文件选择、`/resume` 会话与 `/rewind` 时间线）；粘贴多行/超长文本折叠为 Paste Pill；`!<cmd>` / `!!<cmd>` 在受限沙箱内执行命令；
  - **OSC 52 与空闲提醒**：`/copy` / `Ctrl+Y` 输出 `\x1b]52;c;<base64>\x07`；长轮次完成或等待 HITL 时发出 `\x07\x1b]9;<msg>\x07`；
  - **可操作拦截横幅与 `/distill` 确认**：`ScopedNetProxy` 拦截触发 `InterceptionRequested` 实时 `[1]` 单次放行 / `[2]` 会话与配置白名单 / `[3]` 保持拦截（落盘 `HookDecision` 审计）；`M10` 拦截以非绕过横幅提示；`/distill` 先展示 4 段式 `SKILL.md` 预览并等待 `Enter`/`y` 确认或 `Esc`/`n` 取消。
- **异步 `ChannelHitlApprover` 协议（`crates/cli/src/interactive/hitl.rs`）**：
  - 通过 `tokio::sync::{mpsc, oneshot}` 传递 `HitlUiRequest::Approve { request: ApprovalRequest, reply }` 与 `HitlUiRequest::AskUser { request: AskUserRequest, reply }` 至当前活跃前端（TUI 弹出 `[Y]/[N]/[Esc]` 或 `ask_user` 模态浮层；Plain REPL 暂停进度输出后读取单行确认）。
  - **严格 Fail-Closed**：当 UI 通道关闭（`SendError`）、前端丢弃 `oneshot` 应答（`RecvError`）、遇到 `EOF` 或 `Ctrl+C` 取消时，强制返回 `approved: false` / `answered: false`（显式忽略 `AskUserRequest::default_option`），**交互模式下绝不使用阻塞式 `StdinHitlApprover`**。

---

### 1.4 `mux_session` 持久终端工具契约（v0.7.0）

`mux_session` 动作集：`new_session` / `send_keys` / `capture_pane` / **`wait_for`** / `list_sessions` / `kill_session`。

- **后端路由**：`MuxBackendKind::{Auto, Tmux, Rmux, Builtin}`；Unix `Auto`：宿主 `tmux`（私有 `-S` socket）-> 宿主 `rmux`（`rmux-sdk` 原生异步客户端优先，CLI + `RMUX_DISABLE_TMUX_FALLBACK=1` 次选）-> 内置 `rightkit-pty` + `vt100` 兜底；Windows `Auto`：`rmux`（ConPTY + Named Pipe）-> `tmux` -> 内置。
- **输入传输**：`send_keys` 以 `<= 512B` UTF-8 字符边界分块 + 块间 `2ms` 异步让出，绕过内核 `ICANON` 4096B（Linux）/1024B（macOS）单行截断；载荷 `> 3072B` 或 `send_mode = "paste_buffer"` 时自动经沙箱私有临时文件 `load-buffer` / `paste-buffer -d` 桥接（用完即删）。注意：处于 canonical 模式的读者（如 `cat`）其单行上限是内核物理极限，任何复用器均无法越过；raw 模式读者（REPL/调试器/bracketed-paste 前端）可零丢失接收全部分块流。
- **`wait_for`**：`pattern`（子串或 `pattern_kind = "regex"` 正则）+ `timeout_ms`（`50..=60000`）；`rmux-sdk` 后端的子串等待走守护进程原生 wait 流，`tmux`/内置后端走有界指数退避轮询（`25ms -> 200ms`）；命中返回命中时刻的 pane 快照，超时返回 `Timeout` 错误。
- **内置 `vt100` 仿真**：内置后端同时维护原始滚动环形缓冲与 `vt100::Parser` 屏幕状态机；`capture_pane` 在请求行数 `<=` 可见行数时返回仿真净化后的干净画面（`
` 覆写、退格、光标移动均已解析），更深历史回退原始缓冲。

## 二、`bb-mcp` MCP Server 工具契约

`qioqio-harness bb-mcp --blackboard <path> [--backend jsonl|jsonl_git|sqlite|sqlite_wal] [--agent-id <id>] [--default-lease-secs <secs>]` 基于 `rmcp 3.12.0` 启动 stdio MCP Server（若省略 `--backend`，扩展名为 `.sqlite`/`.sqlite3`/`.db` 时自动选用 `SqliteWal`，否则为 `JsonlGit`；`--default-lease-secs` 可通过环境变量 `QIOQIO_DEFAULT_LEASE_SECS` 覆盖，默认 `120`）。

服务共暴露 5 个 Tool（定义于 `crates/adapters/src/blackboard_mcp.rs`）：

| 工具名 | 参数 Schema | 关键默认值 / 约束 | 返回结构（`structured` JSON） |
|---|---|---|---|
| `bb_read` | `{"key": string}` | `key` 去空白后非空（否则返回 `invalid_params`） | 命中：`{"found": true, "entry": BlackboardEntry}`<br>未命中：`{"found": false, "key": string, "entry": null}` |
| `bb_write` | `{"key": string, "layer": "core"\|"working"\|"archive", "kind": "fact"\|"intent"\|"hint"\|"finding", "value": any, "author"?: string}` | `key` 非空；`author` 缺省使用服务端 `default_agent_id`（环境变量 `QIOQIO_AGENT_ID` 或 `"bb-mcp"`） | `{"key", "layer", "kind", "author", "version"}` |
| `bb_claim_intent` | `{"key": string, "owner"?: string, "lease_secs"?: u64, "note"?: string}` | `key` 非空；`owner` 缺省用 `default_agent_id`；`lease_secs` 默认 **`120`**（与 CLI `bb claim` 统一，受 `--default-lease-secs` / `QIOQIO_DEFAULT_LEASE_SECS` 及 `m04_state_blackboard.default_lease_secs` 控制） | `{"claimed": bool, "key", "owner", "lease_secs"}` |
| `bb_release_intent` | `{"key": string, "owner"?: string}` | `key` 非空；仅原持锁 `owner` 可释放未过期锁 | `{"released": bool, "key", "owner"}` |
| `bb_list` | `{"layer"?: "core"\|"working"\|"archive", "kind"?: "fact"\|"intent"\|"hint"\|"finding", "prefix"?: string, "top_k"?: usize, "include_intents"?: bool}` | `top_k` 默认 `32`；排序优先级：`Core < Working < Archive`、最近更新时间倒序、键名升序 | `{"entries": BlackboardEntry[]}`；当 `include_intents = true` 时额外包含 `"intents": IntentClaim[]` |

---

## 三、`JsonlTreeEventLog` 事件日志契约

### 3.1 文件结构与 Sidecar

- **主日志（`events.jsonl`）**：Append-only NDJSON，每行一条序列化后的 `EventEnvelope`，每次追加均调用 `flush()` + `sync_data()`。
- **Head 指针文件（`<log>.head`，如 `events.jsonl.head`）**：JSON 对象 `{"head": "<event_id>" | null}`，通过先写 `.tmp` 再 `sync_all()` + `rename()` 原子更新。

### 3.2 `EventEnvelope` 与 11 种 `EventPayload`

```json
{
  "id": "uuid-v4",
  "parent_id": "parent-event-id-or-null",
  "timestamp": "2026-11-27T00:00:00Z",
  "agent_id": "worker",
  "executor_kind": { "kind": "native" },
  "payload": { "type": "user_input", "content": "...", "metadata": {} }
}
```

`executor_kind` 使用 tagged enum：`{"kind": "native"}`、`{"kind": "acp", "adapter": "..."}`、`{"kind": "generic_cli", "command": "..."}`。

`payload`（`#[serde(tag = "type", rename_all = "snake_case")]`）共 11 个变体：
1. `user_input`：`content`, `metadata`
2. `steering_inject`：`content`, `source`
3. `model_request`：`model`, `static_prefix_hash`, `message_count`, `visible_tools`, `reasoning_effort`
4. `model_response`：`model`, `content`, `tool_calls`, `usage`, `finish_reason`
5. `tool_call`：`call_id`, `tool_name`, `arguments`
6. `tool_result`：`call_id`, `tool_name`, `output`, `duration_ms`
7. `hook_decision`：`stage`, `plugin_id`, `decision`, `reason`
8. `external_agent_output`：`executor_id`, `stream`, `content`, `is_final`
9. `blackboard_mutation`：`op` (`write`|`delete`|`claim_intent`|`release_intent`), `key`, `layer`, `author`
10. `compaction_checkpoint`：`summary`, `pruned_up_to`, `pinned_constraints_hash`, `kept_messages`（可选）
11. `verification_result`：`verifier`, `passed`, `summary`, `diagnostics`

### 3.3 崩溃恢复、`replay` 与 `tree --rollback` 语义

- **尾部半行崩溃恢复**：`JsonlTreeEventLog::open` 读取 `events.jsonl` 时，若**最后一行没有换行符 `\n` 且 UTF-8 或 JSON 解析失败**，视为进程崩溃导致的未完整写入，自动调用 `set_len` 截断回上一条完整记录末尾并 `sync_all()`；若**中间行**损坏或出现重复 `id`，则 Fail-Closed 返回 `CoreError::EventLog`。
- **Sidecar 恢复**：若 `<log>.head` 缺失、损坏或指向不存在的 `event_id`，自动恢复为日志中最后一条事件（`state.events.last()`）。
- **谱系校验与统计（`replay` / `replay --stats`）**：
  - `exec_replay` 会检查日志中每条记录的 `parent_id` 必须存在（悬空 `parent_id` 直接 Fail-Closed 报错）。
  - **分支谱系解析语义**：传入 `--head <event_id>` 时，沿 `parent_id` 链反向追溯并正序输出从根到目标节点的分支谱系（带环检测）；未传 `--head` 且传入 `--stats` 时，若 `<log>.head` sidecar 存在有效指针，自动按当前活跃 `<log>.head` 重建分支谱系（排除已回滚分叉的孤立分支），无有效 `.head` 时回退全量事件；未传 `--head` 且未传 `--stats` 时返回全部记录。
  - **`--stats` 输出契约**：仅在传入 `--stats` 时在 JSON 根对象附加 `stats` 字段（不传 `--stats` 时输出结构与纯文本 `Replayed <count> event(s).` 完全保持向后兼容）：
    - `stats.total_events` (`usize`)：当前活跃谱系（或回退全量）事件总数；
    - `stats.event_type_counts` (`BTreeMap<String, usize>`)：按 `EventPayload` `type`（如 `user_input`、`model_response`、`tool_call`、`tool_result`）统计的计数映射；
    - `stats.tool_calls` (`usize`)、`stats.tool_results` (`usize`)、`stats.tool_duration_ms_total` (`u64`)：工具调用数、结果数与耗时累计；
    - `stats.usage`：`input_tokens`、`output_tokens`、`cached_tokens`、`cache_creation_tokens`、`reasoning_tokens` 累计；
    - `stats.cache_hit_rate` (`f64`)：`cached_tokens / input_tokens`（`input_tokens == 0` 时为 `0.0`）。
    - 纯文本模式（`replay --stats` 不带 `--json`）输出 `Replay stats (head=<head|"<none>">):` 多行摘要（含 `total_events`、`event_types`、`tools`、`tokens`、`cache_hit_rate`）。
- **无损回滚分叉（`tree --rollback <event_id>`）**：校验目标 `event_id` 存在后，**只原子修改 `<log>.head` 指针而不删除或篡改 `events.jsonl` 历史行**；随后从该状态继续追加的新事件将把该 `<event_id>` 作为 `parent_id`，形成新的树状分叉。

---

## 四、`qioqio-daemon` UTF-8 NDJSON / WebSocket 线缆协议（`crates/daemon/src/protocol.rs`）

`qioqio-daemon` 通过本地 IPC（`.sock`/Named Pipe）、`--stdio` 与鉴权 WebSocket 统一传输带版本约束的线缆帧：**`PROTOCOL_VERSION = 1`**，单帧上限 **`MAX_FRAME_BYTES = 4 MiB`（`4 * 1024 * 1024`）**，所有帧均使用 `#[serde(tag = "type", rename_all = "snake_case")]` 编码。

### 4.1 `ClientFrame`（客户端 → Daemon，共 9 个变体）

| `type` | 核心字段 | 说明 |
|---|---|---|
| `hello` | `protocol_version`, `auth_token?`, `client_os`, `subscribe_from_seq` | 首帧握手；Bearer 令牌采用 SHA-256 `constant_time_eq` 常量时间校验，`subscribe_from_seq` 支持断线增量追平 |
| `follow_up` | `prompt`, `attachments: AttachmentRef[]` | 排队下一轮 FollowUp Prompt（附件包含 `path`, `mime_type?`, `label?`） |
| `steer` | `target_agent?`, `message` | 向主控或指定 `@<agent_id>` 注入运行期定向 `SteeringMessage` |
| `hitl_decision` | `request_id`, `approved`, `user_input?` | 响应挂起的 `PendingHitl` 审批或 `ask_user` 请求 |
| `cancel_current_turn` | `target_agent?` | 取消当前活跃轮次或指定子代理分支 |
| `rewind` | `target_event_id`, `include_workspace` | 触发时间机器回退（`events.jsonl` 历史与可选工作区快照） |
| `detach` | — | 客户端分离退出，`daemon` 保持后台会话继续运行 |
| `shutdown_daemon` | — | 安全销毁沙箱并终止 Daemon 进程 |
| `ping` | `ts_ms` | 心跳保活，服务端回传对应时间戳 `pong` |

### 4.2 `ServerFrame`（Daemon → 客户端，共 6 个变体）与出站脱敏

| `type` | 核心字段 | 说明 |
|---|---|---|
| `welcome` | `session_id`, `server_os`, `current_head_seq`, `status_snapshot` | 返回服务端快照 `SessionStatusSnapshot`（含 `status`, `head_event_id?`, `current_seq`, `pending_hitl_count`, `attached_clients`, `active_agent?`, `summary?`） |
| `event_delta` | `seq`, `event: EventEnvelope` | 增量推送事件信封 |
| `pending_hitl` | `request_id`, `prompt`, `high_risk_reason`, `options?`, `default_option?`, `high_risk?`, `is_ask_user?` | 投递 HITL 审批/问询请求；结构化字段（serde default，线缆向后兼容）用于 `ask_user` 工具与 M18 拒答卡：客户端渲染多选项 AskUserCard 并以 `HitlDecision.user_input` 回传选项文本（`approved:false` + 空 `user_input` = 未作答，M18 回落 Skip） |
| `actionable_alert` | `kind`, `message`, `options` | 推送可操作拦截/`/distill` 等交互横幅提醒 |
| `error` | `code`, `message` | 协议/权限/执行错误帧 |
| `pong` | `ts_ms` | 心跳响应 |

> **强出站脱敏铁律**：所有离开 Daemon 内存的 `ServerFrame` 与 Webhook 载荷在序列化前均强制经过 `OutboundRedactor`（`DefaultSecretRedactor` + CLI `M10OutboundRedactor`），对嵌套 JSON 全字段同步擦除 API Key、私密令牌、私钥段与 `.env*` 字面量。

---

## 五、`M04` 证据分级台账、`from_facts` DAG 与幂等交付物 Schema（`crates/plugins/src/m04_state_blackboard/`）

### 5.1 三档证据确定度 `EvidenceGrade` 与 `AttemptRecord`（键前缀 `evidence/attempt/`）

- `EvidenceGrade`（`#[serde(rename_all = "snake_case")]`）：
  1. `hard_closed`：实证已穷举且无可利用/可行路径；自动写入活跃阻断门槛，后续重复相同 `(target, vector)` 的尝试将被 `AttemptGateDecision { allowed: false }` 拦截防死循环；
  2. `scoped_tried`：仅针对当前 `InputScope`（`count`, `hash`, `summary`）做过验证；一旦通过 `FactWriteOutcome` 写入匹配的新前置 Fact，原记录自动切换为 `AttemptStatus::ReopenCandidate`（标记 `reopened_by_fact`）允许重测；
  3. `env_error`：网络超时、环境缺失或 `verifier` 验证未过；当 `auto_downgrade_env_error = true` 时（依据绑定的 `evidence_event_id` 对照 `EventLog` 核查真实结果），伪造的 `hard_closed`/`scoped_tried` 会自动降级为 `env_error` 而不封堵后续重试。
- `AttemptRecord` 字段：`id`, `target`, `vector`, `input_scope`, `grade`, `status`（`active` \| `reopen_candidate`）, `evidence_event_id`, `command_snapshot?`, `exit_code?`, `from_facts: Vec<String>`, `note?`, `reopened_by_fact?`, `author`, `created_at`, `updated_at`。

### 5.2 `from_facts` 依赖 DAG 与幂等交付物台账 `DeliverableRecord`（键前缀 `evidence/deliverable/`）

- **`from_facts` DAG 依赖边**：`AttemptRecord` 与 `DeliverableRecord` 通过 `from_facts: Vec<String>` 显式声明前置依据的黑板 Fact 键名；`BlackboardDagNode` / `BlackboardDagEdge` 据此构造有向无环验证谱系，运行 `/graph` 时调用 `export_dag_html` 渲染交互式 HTML 至 `.qioqio/dag-graph.html`。
- **幂等交付物台账 `DeliverableRecord`**：写入 `Core` 层 `Finding` 条目，核心字段为 `id`, `name`, `kind`, `value`, `value_hash`（基于 `"{kind}\|{name}\|{value}"` 计算 FNV-1a 哈希实现写入去重，命中相同 `value_hash` 或 `id` 时幂等返回已有记录）、`evidence_event_id?`, `from_facts`, `status`（`DeliverableStatus`: `pending` \| `verified` \| `rejected`）、`verifier?`, `verification_detail?`, `author`, `recorded_at`, `verified_at?`（校验通过后触发 `CancelListeners` 通知并发子代理短路收口）。
