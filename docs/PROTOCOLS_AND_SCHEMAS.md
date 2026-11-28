# 协议与 Schema 契约（PROTOCOLS_AND_SCHEMAS）

本文档严格对应 `crates/cli/src/{main,commands,wiring}.rs`、`crates/adapters/src/blackboard_mcp.rs` 与 `crates/core/src/event.rs`。

---

## 一、CLI 输出流、退出码与 8 个子命令 JSON 契约

### 1.1 流分离与退出码约定（`crates/cli/src/main.rs`）

- **`stderr` 专用于诊断日志与可选进度摘要**：
  - `init_tracing()` 强制将 `tracing_subscriber` 绑定到 `std::io::stderr`（过滤器优先级：`QIOQIO_LOG` > `RUST_LOG` > `"warn"`），确保 `stdout` 在 `--json` 与 `bb-mcp` 模式下绝对纯净；
  - `run` 与 `eval` 支持 `--progress` / `--no-progress`（缺省仅在 `stderr` 为交互终端 TTY 时自动开启，非 TTY 默认关闭）：开启时通过 `ProgressReporter` 严格向 `stderr` 输出单行进度（如 `[qioqio] stage=...`、`[qioqio] step=3/64 tool=... ok (118ms) | tokens: ...`、`[qioqio] verify=... | termination=...`、`[qioqio] eval ...`），绝不污染 `stdout`，且绝不输出原始工具参数、环境变量或文件内容。
- **退出码**：
  - `0`（`ExitCode::SUCCESS`）：命令执行成功；其中 `run` 必须同时满足 `outcome.verified == true` 且 `RunTermination::Completed`。
  - `1`（`ExitCode::FAILURE`）：任何错误退出，或 `run` 返回 `!outcome.verified` / 非 `Completed` 终止状态（同时向 `stderr` 打印 `run did not verify cleanly: ...`）。

### 1.2 8 个子命令输入与输出结构

| 子命令 | `--json` 行为 | 核心 JSON 输出字段 |
|---|---|---|
| `run` | 传入 `--json` 时输出 `AgentRunOutcome` JSON；否则仅打印 `final_output` 文本 | `task_id`, `agent_id`, `executor_kind`, `final_output`, `steps`, `usage` (`input_tokens`, `output_tokens`, `cached_tokens`, `cache_creation_tokens`, `reasoning_tokens`), `head_event_id`, `verified`, `termination` (`{"kind":"completed"\|"max_stop_retries_exceeded"\|"budget_exceeded"\|"cancelled"\|"blocked", ...}`) |
| `recommend` | `--json` 输出完整结构；否则输出一行 `scenario=... topology=... sandbox=... safety=...` | `diagnostics` (`verifiability`, `breadth_parallelism`, `write_coupling`, `side_effect_risk`), `scenario_profile`, `topology`, `sandbox_kind`, `safety_level`, `recommended_plugins`, `source`, `rationale` |
| `replay` | `--json` 输出 JSON；不传 `--stats` 时纯文本输出 `Replayed <count> event(s).`，传入 `--stats` 时输出多行统计摘要（`Replay stats (head=...):`） | `log`, `head`, `count`, `events` (`EventEnvelope[]`)；仅当传入 `--stats` 时额外包含 `stats` 对象（不传 `--stats` 时保持向后兼容，不输出 `stats`） |
| `tree` | `--json` 输出 JSON；否则输出 `head=<event_id\|<none>>` | `log`, `head`, `total_events` |
| `agents` | **始终输出 Pretty JSON** | `profile_name`, `scenario`, `sandbox`, `executors` (`role`, `id`, `kind`, `executor_kind`, `model`, `acp_command`, `acp_args`, `acp_permission_policy`, `mcp_injection_mode`, `cli_command`), `plugins` (`PluginMetadata[]`，已过滤内部 `cli_runtime_policy`), `tools` (`[{"name", "read_only", "deferred", "tags"}]`) |
| `bb` | **始终输出 Pretty JSON**（支持 `read`/`write`/`claim`/`release`/`list`） | `read`: `{"found", "entry", ("key")}`<br>`write`: `{"key", "layer", "kind", "author", "version"}`<br>`claim`: `{"claimed", "key", "owner", "lease_secs"}`<br>`release`: `{"released", "key", "owner"}`<br>`list`: `{"entries": [...]}` |
| `bb-mcp` | 不适用（运行 MCP stdio 服务） | 经由 `stdin` / `stdout` 传输 NDJSON-RPC 2.0 帧 |
| `eval` | `--json` 或 `--format json` 输出 JSON；`--out *.md` 默认输出 Markdown；版本化离线回归集见 `evals/core_regression_suite.json` 与 `docs/EVAL_BASELINE_REPORT.md` | `EvalSuiteReport`: `schema_version`, `suite_name`, `scaffolds_disabled`, `pass_at_1`, `pass_k`, `total_tokens`, `latency_ms`, `tasks`, 可选 `comparison`（仅传入 `--compare-deletion` 进行两轮对比时填充；单独 `--disable-scaffolds` 只跑单轮禁用脚手架评测，不输出 `comparison`） |

---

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
