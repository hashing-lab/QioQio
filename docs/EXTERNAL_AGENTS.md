# 外部 Agent 接入与排障手册（EXTERNAL_AGENTS）

本文档严格对应 `crates/adapters/src/{acp,generic_cli,blackboard_mcp}.rs`、`crates/cli/src/wiring.rs` 与 `profiles/models/*.toml`。

---

## 一、5 类内置 ACP 外部 Agent 接入配置

`profiles/models/*.toml` 与 `CORE_DEFAULTS_TOML` 已内置 5 类外部 Agent 的 `[acp_templates.*]` 预设。所有外部角色在运行前均会经过 `validate_external_sandbox_policy` 与 `M06` 沙箱供给、任务提示词组装（`make_agent_task` 注入 `roles.<name>.role_prompt`）、共享黑板自动注入以及结束后 `M07` 物理验证门控（包含 `stop_verify_commands` 与非空 `poc_replay_command`）。

| 外部 Agent | 内置 `acp_template` | 预置 `acp_command` & `acp_args` | 常用模型 Profile | 所需 API Key / 登录态 |
|---|---|---|---|---|
| **Claude Code** | `claude_code` | `npx -y @agentclientprotocol/claude-agent-acp` | `claude` | `ANTHROPIC_API_KEY` |
| **Pi-Agent** | `pi_agent` | `pi-acp`（`[]`） | `claude` | 依 `pi-acp` 本机配置 / `ANTHROPIC_API_KEY` |
| **Codex** | `codex` | `npx -y @zed-industries/codex-acp` | `openai-codex` | `OPENAI_API_KEY` |
| **Gemini CLI** | `gemini_cli` | `gemini-cli --acp` | `deepseek-gemini` | `GEMINI_API_KEY`（或本机 Google 登录） |
| **OpenCode** | `opencode` | `opencode acp` | `deepseek-gemini` | 依 `opencode` 配置（如 `DEEPSEEK_API_KEY`） |

### 各 Agent 最小可用 Overlay 示例

> 若在非 Git 目录试跑 `software-dev`（其默认为 `git_worktree`），可在 Overlay 中将 `[sandbox].kind` 改为 `"local"`。

1. **Claude Code**（`claude-acp-overlay.toml`）：
```toml
[roles.worker]
executor = "acp"
acp_template = "claude_code"
model = "claude-sonnet-4-5"

[roles.worker.env]
ANTHROPIC_API_KEY = "${ANTHROPIC_API_KEY:-}"
```

2. **Pi-Agent**（`pi-acp-overlay.toml`）：
```toml
[roles.worker]
executor = "acp"
acp_template = "pi_agent"
model = "claude-sonnet-4-5"
acp_command = "pi-acp"
acp_args = []
```

3. **Codex**（`codex-acp-overlay.toml`）：
```toml
[roles.worker]
executor = "acp"
acp_template = "codex"
model = "gpt-5-codex"

[roles.worker.env]
OPENAI_API_KEY = "${OPENAI_API_KEY:-}"
```

4. **Gemini CLI**（`gemini-acp-overlay.toml`）：
```toml
[roles.worker]
executor = "acp"
acp_template = "gemini_cli"
model = "gemini-2.5-pro"

[roles.worker.env]
GEMINI_API_KEY = "${GEMINI_API_KEY:-}"
```

5. **OpenCode**（`opencode-acp-overlay.toml`）：
```toml
[roles.worker]
executor = "acp"
acp_template = "opencode"
model = "deepseek-chat"

[roles.worker.env]
DEEPSEEK_API_KEY = "${DEEPSEEK_API_KEY:-}"
```

检查装配结果（不启动外部进程）：
```bash
./target/release/qioqio-harness agents \
  --model-profile claude \
  --profile software-dev \
  --profile-overlay claude-acp-overlay.toml \
  --json
```

---

## 二、多角色混合编排与 `generic_cli` 降级接入

### 2.1 原生 + 外部 ACP 混合编排

在 `[scenario].topology` 中设为 `"orchestrator_worker"`、`"blackboard_swarm"` 或 `"group_debate"` 时，CLI 的 `run_hybrid_orchestration` 会按以下流程协作：
1. 若存在 `planner` 角色：先执行 `planner`，将计划结果写入共享黑板 `planner/plan`（`Working` 层、`Fact`）。在 `orchestrator_worker` 拓扑下，当未显式配置 `roles.planner.role_prompt` / `visible_tools` 时，Harness 默认以只读规划模式约束 `planner`（屏蔽 `write`/`hashline_edit`/`apply_patch`/`bash_pty`/`code_mode`/`bb_delete` 并注入只读规划指令），避免越界直接修改文件或与 `worker` 重复劳动。
2. 为 `worker` 认领黑板原子意图锁 `task/worker`（租约取 `m04_state_blackboard.default_lease_secs`），执行外部或原生 `worker`，完成后释放锁并运行 `M07` `stop_verify_commands`。
3. 若配置了外部 `reviewer` 或 Mock 脚本包含 `reviewer`：触发审查阶段（支持 `m08_clean_critic.anonymize_author` 匿名化提交）。

混合编排 Overlay 示例（`hybrid-overlay.toml`）：
```toml
[scenario]
topology = "orchestrator_worker"

[roles.planner]
executor = "native"
model = "claude-sonnet-4-5"
reasoning_effort = "high"

[roles.worker]
executor = "acp"
acp_template = "codex"
model = "gpt-5-codex"

[roles.reviewer]
executor = "native"
model = "gemini-2.5-pro"
reasoning_effort = "high"
```

### 2.2 `generic_cli` 非 ACP 降级接入

对于暂不支持 ACP v1 的 CLI Agent，可使用 `executor = "generic_cli"`（对应 `GenericCliAdapter`）：
```toml
[roles.worker]
executor = "generic_cli"
cli_command = "my-agent-cli"
cli_args = ["--non-interactive", "--prompt", "{prompt}"]
```
- `cli_args` 中的 `{prompt}` 占位符会被替换为完整提示词；同时默认通过 `stdin`（`prompt_via_stdin = true`）写入提示词。
- 子进程 `stdout` / `stderr` 按行转为 `EventPayload::ExternalAgentOutput` 写入统一事件账本，并仍可通过 `$QIOQIO_HARNESS_BIN bb ...` 读写共享黑板。

### 2.3 ACP 权限策略与角色提示词配置（`acp_permission_policy` & `role_prompt`）

`[roles.<name>]` 与 `[acp_templates.<name>]` 均支持配置 `acp_permission_policy`（角色未指定时通过 `resolve_acp` 继承模板，运行时缺省为 `approve_safe_only`），可通过 `qioqio-harness agents --json` 核验每个执行器的最终 `acp_permission_policy` 与已注册 `tools`：

| 策略枚举 | 权限行为 |
|---|---|
| `approve_safe_only`（默认） | 放行只读文件/搜索操作与 `bb_read`/`bb_list`；拒绝文件写入、命令执行及 `bb_write`/`bb_claim`/`bb_release` |
| `approve_safe_and_blackboard` | 专用于 `code-audit` 等只读协作审计：放行只读文件/搜索与全部合法 `bb_*` 黑板工具（`bb_read`/`bb_list`/`bb_write`/`bb_claim_intent`/`bb_release_intent`）；拒绝工作区文件写入与命令执行，且允许在 `writable_paths = []` 的非 Docker 审计场景合法运行 |
| `approve_blackboard_and_workspace` | 放行 `writable_paths` 范围内的工作区读写（工作区根被覆盖时允许工作区命令）及合法 `bb_*` 黑板工具；仍强制执行工作区边界、敏感路径、`denied_commands` 与 `docker.sock` 硬拦截 |
| `delegate_hitl` | 自动放行安全读与 `bb_read`/`bb_list`，先执行硬拦截与写边界校验，再将写文件/命令/`bb_*` 写入/未知请求桥接至 `StdinHitlApprover`（无交互 `stdin` EOF 时 Fail-Closed 拒绝） |
| `deny_all` | 拒绝全部外部 ACP 权限请求 |

### 2.4 ACP `--progress` 实时步骤与 Token 统计

`AcpAgentAdapter`（`crates/adapters/src/acp.rs`）与 `ProgressReporter`（`crates/cli/src/progress.rs`）在收到外部 ACP 事件流时：
- **子步递增与真实工具名/耗时**：在 `SessionUpdate::ToolCall` 登记调用名称与起始时间 `Instant`，在终态 `ToolCallUpdate` 时计算真实 `duration_ms` 并填入 `EventPayload::ToolResult`，避免出现 `step=0/... tool=acp_tool (0ms)`；
- **结构化 Token 汇总**：解析 `UsageUpdate`（含 `_meta` 中的 `input_tokens`/`output_tokens`/`cached_tokens`）与回合结束的 `PromptResponse.usage`（`unstable_end_turn_token_usage`），实时更新 `--progress` 行与最终 `AgentRunOutcome.usage`。

若为角色配置了非空 `roles.<name>.role_prompt`，外部执行器在 `make_agent_task` 中会将其作为 `[Role Instructions (<role>)]\n...` 前置到 `task.prompt`（而 Native 模式由 `RuntimePolicyPlugin::before_model` 注入消息列表，不改变 `static_system_prefix` 缓存前缀）。

---

## 三、自动黑板注入与环境变量传递

当使用 `AcpAgentAdapter` 启动外部 ACP Agent 时，`crates/cli/src/wiring.rs` 与 `crates/adapters/src/acp.rs` 会自动完成以下注入：

1. **ACP `NewSessionRequest.mcpServers` 自动注入**：
   - 注入名为 `"qioqio-blackboard"` 的 `McpServer::Stdio` 条目；
   - 启动命令为当前可执行文件 `std::env::current_exe()`，参数为：
     `bb-mcp --blackboard <bb_path> --backend <jsonl|sqlite> --default-lease-secs <N>`（其中 `<N>` 由 `m04_state_blackboard.default_lease_secs` 传入，默认 `120`）；
   - 该 MCP 子进程附带环境变量：`QIOQIO_BLACKBOARD_PATH`、`QIOQIO_SESSION_ID`、`QIOQIO_AGENT_ID`。
2. **向外部 Agent 子进程自身注入的环境变量**：
   - `QIOQIO_BLACKBOARD_PATH`：共享黑板存储文件路径；
   - `QIOQIO_SESSION_ID`：当前会话 ID；
   - `QIOQIO_AGENT_ID`：当前角色/Agent ID（如 `worker`）；
   - `QIOQIO_HARNESS_BIN`：`qioqio-harness` 可执行文件绝对路径（供不支持 MCP 的工具降级调用 `$QIOQIO_HARNESS_BIN bb`）。
3. **`pi-acp` 隔离 `PI_CODING_AGENT_DIR/mcp.json` 自动注入机制（`mcp_injection_mode`）**：
   - 针对 `pi-acp`（如 v0.0.35）不会将 ACP `NewSessionRequest.mcpServers` 透传给底层 `pi` 的限制，`[acp_templates.<name>]` 与 `[roles.<name>]` 支持配置 `mcp_injection_mode`：
     - `acp_native`（缺省默认值）：仅通过 ACP `NewSessionRequest.mcpServers` 传递；
     - `pi_mcp_json`：置空 ACP `mcpServers`，通过隔离目录 `mcp.json` + `PI_CODING_AGENT_DIR` 注入；
     - `both`（内置 `[acp_templates.pi_agent]` 预设默认为 `"both"`）：同时注入 ACP `mcpServers` 与隔离 `mcp.json`。
   - 启用 `pi_mcp_json` 或 `both` 且存在待注入 MCP Server（且 `supports_mcp_injection = true`）时，`AcpAgentAdapter` 会创建一个受 RAII `Drop` 护卫保护的临时目录（权限 `0700`）：
     1. 若宿主存在 Pi 配置目录（优先读取环境 `PI_CODING_AGENT_DIR`，否则 `$HOME/.pi/agent`），仅以只读软链接镜像 `auth.json`、`settings.json` 等非 MCP 配置（显式跳过宿主 `mcp.json`、`sessions`、`tmp`，绝不修改宿主原目录或打印凭证）；
     2. 在隔离目录写入 `mcp.json`（权限 `0600`），注册 `"qioqio-blackboard"` stdio MCP Server（包含当前二进制路径、`bb-mcp --blackboard ...` 参数与 `QIOQIO_BLACKBOARD_PATH` / `QIOQIO_SESSION_ID` / `QIOQIO_AGENT_ID`）；
     3. 向 `pi-acp` 子进程注入 `PI_CODING_AGENT_DIR=<隔离目录>`，并在执行完成、失败或被取消时自动彻底删除临时目录。

---

## 四、实机联调常见排障

| 现象 / 报错 | 根因排查 | 处理方式 |
|---|---|---|
| `failed to spawn ACP agent` / `No such file or directory` | `acp_command`（如 `pi-acp`、`npx`、`gemini-cli`、`opencode`）不在当前 `PATH` | `which <cmd>` 检查路径；必要时在 Overlay 中填写绝对路径 `acp_command = "/usr/local/bin/pi-acp"` |
| 外部 Agent 提示未认证 / 缺少 API Key | 宿主机环境变量未导出，或仅登录态存放在 `HOME` 目录但被沙箱隔离 | 确认已在当前 Shell `export` 对应 `*_API_KEY` 并配置 `[roles.<r>.env]` 透传；如依赖本地登录缓存，确认 `HOME` 在 `env_allowlist` 中且未被 `denied_paths` 阻断 |
| 外部 Agent 请求写文件/执行命令时被权限拒绝 | `acp_permission_policy` 缺省为 `approve_safe_only`（只放行只读操作与 `bb_read`/`bb_list`）；`approve_safe_and_blackboard` 允许只读操作+全部 `bb_*`；`deny_all` 拒绝全部请求；`delegate_hitl` 在无交互 `stdin` EOF 时 Fail-Closed 拒绝 | 在 `[roles.<name>]` 或 `[acp_templates.<name>]` 中按需设置 `acp_permission_policy`（只读审计可设为 `"approve_safe_and_blackboard"`，读写开发设为 `"approve_blackboard_and_workspace"` 或 `"delegate_hitl"`），并确保写路径位于 `sandbox.writable_paths` |
| `fail-closed: cannot confine external executor ... inside Docker sandbox` | `validate_external_sandbox_policy` 始终禁止外部 `acp` / `generic_cli` 进程套入 `sandbox.kind = "docker"`；`local` / `git_worktree` 下一般要求 `writable_paths` 覆盖工作区根目录，**仅只读外部 ACP 审计模式例外**（`executor = "acp"`、`writable_paths = []` 且显式配置 `acp_permission_policy` 为 `"approve_safe_only"`、`"approve_safe_and_blackboard"` 或 `"deny_all"`） | 写工作区外部角色需配套 `[sandbox]\nkind = "local"` 或 `"git_worktree"` 并保留 `writable_paths = ["."]`；只读外部 ACP 审计角色可将 `writable_paths = []` 与上述只读策略配对使用；`generic_cli` 不适用只读豁免 |
| 验证 `bb-mcp` 本身是否能正常响应 MCP 协议 | 需排查 `bb-mcp` stdio 帧格式或黑板文件权限 | 按下节命令直接单测 `bb-mcp` stdio 握手（支持 `--default-lease-secs <N>` 或 `QIOQIO_DEFAULT_LEASE_SECS`） |

### 独立检查 `bb-mcp` stdio 通信

```bash
printf '%s\n' \
  '{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2024-11-05","capabilities":{},"clientInfo":{"name":"probe","version":"0.1"}}}' \
  | ./target/debug/qioqio-harness bb-mcp --blackboard /tmp/probe-bb.jsonl --backend jsonl --agent-id probe --default-lease-secs 120
```
正常应返回包含 `"serverInfo"` 与 `"capabilities":{"tools":{}}` 的单行 JSON-RPC 响应（所有 `tracing` 日志均走 `stderr`，不会污染 `stdout`）。
