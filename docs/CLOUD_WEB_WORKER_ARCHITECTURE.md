# Cloud Web Worker 架构设计文档（`docs/CLOUD_WEB_WORKER_ARCHITECTURE.md`）

> 状态：**Design Draft（待审阅确认）**  
> 目标：在不破坏 `qioqio-core` 冻结微内核与本地安全边界的前提下，将具备**定时任务、MCP 连接、Skill 能力、外网访问与专属云电脑**的第三方网页 AI 个人助理，以**后台异步、反向拉取式云端 Worker** 的形态纳入 QioQio 协作体系。

---

## 1. 背景与已锁定的设计决策

现有 `qioqio-harness` 的执行器模型（`crates/core/src/types.rs`）仅包含 `Native`、`Acp`、`GenericCli` 三类本地进程执行器；而现有浏览器研究桥（`browser_research` / `web_ai_query`）面向的是普通网页聊天站的单轮只读问答（硬超时 `90s`、不走 MCP、无文件通道）。

相比纯 DOM 自动化，具备**外网 + MCP + Skill + 定时任务 + 云电脑**的网页个人助理适合采用**控制面反转（Pull-based MCP Worker）**架构：由云端助理主动连接 QioQio 的专用任务 Broker MCP 领单、在云电脑中自主执行长耗时任务、通过短期 HTTPS 通道收发大文件，并将结果写回 QioQio 黑板与隔离产物库。

### 已确认的核心决策矩阵

| 决策维度 | 锁定结论 |
|---|---|
| **核心定位** | **后台定时 / 事件驱动的异步云端节点**：不阻塞当前前台对话，配合任务池、共享黑板与 `schedules` 异步流转成果 |
| **MCP 传输与鉴权** | **通用兼容模式**：同时支持 **Streamable HTTP** 与 **Legacy SSE**；支持 `Authorization: Bearer <token>` 与可选路径 Token 兜底；不做重型 OAuth 2.1 |
| **托管与网络拓扑** | **本地优先 + 可独立部署的解耦架构**：核心做成独立模块/crate，既可嵌入本机 `qioqiod`（配合 Cloudflare Tunnel / Tailscale Funnel / frp 暴露），也可单二进制部署到公网 VPS 支持本机合盖/离线期间云端 7×24 领单交作业 |
| **能力暴露与安全边界** | **最小权限隔离**：仅暴露任务队列、任务作用域隔离黑板与短期文件直传票据；**彻底零暴露**本机文件系统、Git、Shell 或本机其他 MCP 工具；输入显式打包下发，回传结果标 `untrusted` 并落盘隔离区 |
| **QioQio 侧交互入口** | **CLI 子命令 + 本地异步工具双入口**：非阻塞派单/查状态/取结果（兼容 `schedules` 定期入队），完成后自动落盘并写入带 `untrusted` 标记的黑板与快照 |
| **文件与产物传输** | **双向大文件直传对称支持**：`QioQio → 云电脑` 提供短期只读下载链接；`云电脑 → QioQio` 提供短期单次上传链接（供云电脑 `curl`/Python 直传几十 MB 级附件并校验 SHA-256） |
| **触发与唤醒机制** | **云端定时轮询兜底 + 复用 Chrome 扩展低延迟唤醒**：定时任务保障离线可靠；本机浏览器在线时扩展可向配置的目标站点发送固定唤醒语后立即返回 `nudged`，长任务仍全走云电脑 + MCP |
| **多节点与站点治理** | **多 Worker 注册表 + 通用唤醒配置**：每个云端助理拥有独立 `worker_id`、独立可吊销 Token、能力标签 `tags`、以及任意合规 `wakeup_url` / 唤醒语 / 可选 DOM 选择器 |
| **合规红线** | 全链路硬禁 Antigravity（`antigravity` / `agy`）；浏览器唤醒绝不绕过 CAPTCHA / Turnstile / PoW / 登录墙，遇风控立即暂停上报 `human_action_required` |

---

## 2. 总体系统架构

```mermaid
flowchart LR
    subgraph Local["本地 QioQio 环境"]
        CLI["qioqio-harness worker / schedule"]
        Tools["本地异步工具<br/>cloud_worker_*"]
        BB["共享黑板 & 隔离产物区<br/>(untrusted provenance)"]
        Qioqiod["qioqiod (Unified Daemon)"]
        Ext["Chrome 扩展<br/>(worker_wakeup 轻唤醒)"]
    end

    subgraph Broker["qioqio-cloud-worker (可嵌入 qioqiod 或独立 VPS 部署)"]
        AdminAPI["Admin Sync API<br/>(仅本机 / 管理 Token)"]
        McpHTTP["Public Worker MCP<br/>Streamable HTTP + Legacy SSE"]
        FileHTTP["Artifact Transfer HTTP<br/>短期下载 GET / 流式上传 PUT"]
        DB[("SQLite WAL<br/>workers / tasks / leases / artifacts")]
    end

    subgraph Cloud["第三方网页 AI 个人助理 (云电脑)"]
        Cron["云端定时任务<br/>(周期兜底)"]
        Skill["qioqio-worker SKILL.md<br/>(标准领单/执行/交作业 SOP)"]
        VM["专属云电脑<br/>(外网 / 浏览器 / Python / curl)"]
    end

    CLI --> AdminAPI
    Tools --> AdminAPI
    AdminAPI <--> DB
    AdminAPI -.->|"结果回流 / 同步"| BB
    Qioqiod -->|"入队触发轻唤醒 (可选)"| Ext
    Ext -.->|"仅发送固定唤醒语"| Cloud

    Cron --> Skill
    Skill <-->|"MCP (HTTPS + Scoped Token)"| McpHTTP
    McpHTTP <--> DB
    VM <-->|"curl / Python 双向大文件"| FileHTTP
    FileHTTP <--> DB
```

### 两种运行模式（同一套核心代码）

1. **模式 A：本地优先嵌入模式（默认）**
   - `qioqio-cloud-worker` 作为独立路由挂在 `qioqiod` 的**独立专用监听端口**（例如 `127.0.0.1:18086`，由 `PortsConfig` 统一管理），**严禁与本机全量 Control API `127.0.0.1:18082`（含 `/api/mcp` 本机工具池）共用公网暴露入口**。
   - 用户只需用 `cloudflared tunnel` / `tailscale funnel` / `frp` 将 `127.0.0.1:18086` 映射为 HTTPS 公网域名，即可供云端助理接入。
   - 任务结果落盘到本地 `$QIOQIO_HOME/cloud-workers/` 并即时回流到目标工作区黑板。

2. **模式 B：独立公网 VPS 部署模式（本机离线容忍）**
   - 复用 `infra/relay/` 的 Caddy + systemd / Docker 部署范式，通过独立子命令启动：
     `qioqio-harness worker broker-serve --bind 127.0.0.1:18086 --data-dir /var/lib/qioqio-worker-broker --public-base-url https://worker.example.com`
   - 本地 QioQio 配置 `cloud_worker.broker_url = "https://worker.example.com"` 与独立的 `admin_token`（与云端 `worker_token` 彻底分离）。
   - 本机合盖休眠时，云端助理照常定时领单、在云电脑干活、上传大文件、提交结果；本机上线后由 `qioqio-harness worker sync`（或 `qioqiod` 后台轮询）自动拉取已完成任务与产物到本地隔离区并写入黑板。

---

## 3. 模块划分与 Crate 边界

严格遵守仓库零泄漏依赖 DAG 与文件规模规范（单文件目标 `100–500` 行，绝不改动冻结的 `crates/core`）：

| 位置 | 职责 | 依赖关系 |
|---|---|---|
| `crates/cloud-worker/`（新 crate，`version.workspace = true`） | 独立可复用核心：领域模型、SQLite WAL 存储、租约状态机、Worker Token 鉴权、Streamable HTTP + Legacy SSE MCP 处理器、双向短期文件传输路由、Admin API 客户端与同步器 | 仅依赖 `tokio`/`rusqlite`/`serde`/`sha2`/`uuid`/`http`/`hyper` 等通用基础 crate；**零 UI / 零 `qioqio-core` 重耦合** |
| `crates/tools/src/cloud_worker/` | 本地 Agent 异步工具集：`cloud_worker_enqueue`、`cloud_worker_status`、`cloud_worker_collect`、`cloud_worker_cancel` | 依赖 `qioqio-core` + `qioqio-cloud-worker`（HTTP client） |
| `crates/cli/src/commands/worker.rs` + `crates/cli/src/wiring/worker_cmd.rs` | CLI 子命令 `qioqio-harness worker ...`（注册、吊销、派单、查询、拉取、同步、导出 `SKILL.md`、启动独立 Broker） | 复用 `qioqio-cloud-worker` |
| `crates/qioqiod/` + `gateway/crates/qioqio-daemon/` | 1) 在 `qioqiod` 可选挂载本地隔离端口的 Worker Broker；2) 在 `ExtensionResearchBroker` 增加轻量 `worker_wakeup` 任务类型与校验 | 复用 `research_guard.rs` 的 URL 与 Antigravity 红线守卫 |
| `gateway/extension/lib/research.js` + `background.js` | 实现 `executeWorkerWakeup`：复用/新建非激活 Tab、检查风控/登录态、填入固定唤醒语并提交、立即返回 `nudged` | 不改动普通用户手动会话 tab，不绕过任何验证码 |
| `skills-general/qioqio-worker/SKILL.md`（及 CLI 生成模板） | 可直接导入第三方网页个人助理的标准 Worker 技能模板 | 纯 Markdown 指导文档 |

---

## 4. 核心数据模型与状态机（SQLite WAL）

所有持久化状态存于单库 `cloud-worker.db`（WAL 模式，`foreign_keys = ON`，抢单使用 `BEGIN IMMEDIATE` 保证多云端实例并发互斥）。

### 4.1 表结构概要

1. **`workers`（多云端助理注册表）**
   - `worker_id` (PK, e.g. `manus-research-1`)
   - `display_name`, `enabled` (bool)
   - `token_hash` (`SHA-256(worker_token)`，明文仅创建/轮换时展示一次，绝不落盘明文)
   - `token_prefix`（前 8 位便于识别与吊销）
   - `tags_json`（能力标签数组，如 `["web-research", "cloud-vm", "browser-ops"]`）
   - `wakeup_config_json`（可选：`url`、`prompt`、`input_selector`、`submit_selector`、`cooldown_secs`）
   - `last_seen_at`, `created_at`, `revoked_at`

2. **`tasks`（异步任务主表）**
   - `task_id` (PK, e.g. `cwt_<uuid>`)
   - `title`, `prompt`（显式下发的任务指令）
   - `context_json`（显式打包的结构化输入参数，不含隐式本机路径）
   - `target_worker_id`（可选：指定某助理；为空时按 `required_tags_json` 匹配抢单）
   - `required_tags_json`
   - `priority` (i32), `status` (`queued | claimed | running | completed | failed | cancelled | dead_letter`)
   - `attempt`, `max_attempts`（默认 `3`）
   - `claimed_by_worker_id`, `claim_token`（每次认领生成的随机租约令牌，防旧租约乱写）
   - `lease_expires_at`（默认 15 分钟，支持心跳续期）
   - `progress_pct`, `progress_note`
   - `result_markdown`, `result_json`, `citations_json`, `error_message`
   - `local_sync_state` (`pending | synced`)、关联 `session_id` / `blackboard_key_prefix`
   - `created_at`, `updated_at`, `completed_at`

3. **`task_kv`（任务作用域隔离黑板）**
   - `(task_id, key)` (PK), `layer` (`working | archive`), `kind` (`fact | finding | hint`), `value_json`, `author_worker_id`, `updated_at`
   - 强约束：云端 Worker **只能**读写当前自己已有效持有租约的 `task_id` 作用域内键值，无法越权枚举其他任务或本机黑板。

4. **`artifacts`（双向文件元数据）**
   - `artifact_id` (PK), `task_id` (FK), `direction` (`input | output`)
   - `filename`（严格净化：仅 basename，禁止 `..`、路径分隔符与控制字符）
   - `content_type`, `size_bytes`, `sha256`
   - `storage_rel_path`（位于独立隔离目录 `artifacts/<task_id>/<direction>/<artifact_id>_<safe_name>`）
   - `status` (`pending_upload | ready | expired`)
   - `created_at`

5. **`transfer_tickets`（短期单次/只读文件传输票据）**
   - `ticket_id` (PK), `token_hash` (`SHA-256(ticket_secret)`)
   - `artifact_id` (FK), `task_id` (FK), `worker_id`
   - `op` (`download | upload`), `max_bytes`, `expected_sha256`
   - `expires_at`（默认 15 分钟，支持 `task_heartbeat` 续签新票据）
   - `used_at`（上传票据单次生效；下载票据在 TTL 内可断点/重试拉取）

### 4.2 任务状态机与容错语义

```mermaid
stateDiagram-v2
    [*] --> queued: enqueue
    queued --> claimed: task_claim (原子租约)
    claimed --> running: task_heartbeat / artifact_init
    running --> running: task_heartbeat (续租)
    claimed --> completed: task_submit (幂等)
    running --> completed: task_submit (幂等)
    claimed --> queued: 租约过期且 attempt < max_attempts
    running --> queued: 租约过期且 attempt < max_attempts
    claimed --> dead_letter: 租约过期且 attempt >= max_attempts
    running --> dead_letter: 租约过期且 attempt >= max_attempts
    claimed --> failed: task_fail (可设 retryable=true 重排)
    running --> failed: task_fail
    queued --> cancelled: local cancel
    claimed --> cancelled: local cancel (下次心跳感知终止)
    running --> cancelled: local cancel (下次心跳感知终止)
```

- **幂等提交**：同一 `(task_id, claim_token)` 重复调用 `task_submit` 返回成功并保持终态不变，防止弱网重试导致报错。
- **防并发踩踏**：所有写操作（`task_heartbeat` / `task_kv_put` / `task_artifact_upload_init` / `task_submit` / `task_fail`）均强制校验 `worker_id + claim_token` 且任务未过期、未取消。

---

## 5. 协议设计：双传输 MCP + 双向文件 HTTPS 通道

### 5.1 公网端路由与鉴权（独立于本机 Control API）

| 路径 | 方法 | 传输 / 用途 | 鉴权方式 |
|---|---|---|---|
| `/mcp` | `POST`, `DELETE` | **Streamable HTTP MCP**（JSON-RPC 2.0，`Mcp-Session-Id`） | `Authorization: Bearer <worker_token>` |
| `/w/{worker_token}/mcp` | `POST`, `DELETE` | Streamable HTTP MCP（无 Header 客户端兜底，可选开关，默认按 Worker 显式开启） | 路径 Token（常量时间比对；反向代理与日志强制打码） |
| `/sse` | `GET` | **Legacy SSE MCP**（下发 `event: endpoint` 指向带 `session_id` 的 `/messages`） | `Authorization: Bearer <worker_token>` |
| `/messages` | `POST` | Legacy SSE JSON-RPC 上行端点（`?session_id=...`） | 同上（校验 session 所属 `worker_id`） |
| `/w/{worker_token}/sse` | `GET` | Legacy SSE MCP（路径 Token 兜底，下发的 `/w/{token}/messages?session_id=...` 自动沿用鉴权） | 路径 Token |
| `/w/{worker_token}/messages` | `POST` | Legacy SSE 上行（路径 Token 兜底） | 路径 Token |
| `/artifacts/download/{ticket_id}` | `GET` | 云电脑下行拉取输入资料包（支持 `Range` 与 `Content-Disposition`） | `Authorization: Bearer <ticket_token>` 或 `?t=<ticket_token>`（短 TTL 15min） |
| `/artifacts/upload/{ticket_id}` | `PUT` | 云电脑流式上行提交大文件产物（边收边算 SHA-256，超限立即断开 `413`） | `Authorization: Bearer <ticket_token>` 或 `?t=<ticket_token>`（短 TTL、单次生效） |
| `/health` | `GET` | 最小健康检查（仅返回 `{"ok":true}`，不泄露版本/队列/Worker 信息） | 无 |

> **安全红线**：
> - `worker_token` 使用 256-bit CSPRNG 生成（如 `qqw_<base64url>`），服务端只存 SHA-256 哈希；
> - 路径 Token 模式默认关闭，仅当某网页助理不支持自定义 HTTP Header 时由用户为该 Worker 显式启用，并在日志/tracing 层统一脱敏 `/w/<redacted>/...`；
> - Admin API（`/admin/v1/*`）仅监听本机或在 VPS 模式下使用独立的 `admin_token` 鉴权，与 `worker_token` 权限完全隔离。

### 5.2 暴露给云端 Worker 的 MCP 工具集（严格 7 个最小工具）

| MCP 工具名 | 作用 | 关键入参 | 关键返回 |
|---|---|---|---|
| `worker_whoami` | 自检身份与能力标签 | 无 | `worker_id`, `tags`, `pending_count`, `server_time_utc` |
| `task_claim` | 原子认领 1 个匹配的待办任务 | `preferred_tags?`, `lease_secs?`（上限 3600） | `task`（含 `task_id`, `claim_token`, `prompt`, `context`, `lease_expires_at`, **`input_artifacts[]` 含短期下载 URL 与 SHA-256**），无任务时返回 `task: null` |
| `task_heartbeat` | 续租、汇报阶段进度、检测是否已被本地取消 | `task_id`, `claim_token`, `progress_pct?`, `note?`, `extend_lease_secs?` | `lease_expires_at`, `cancelled: bool`（若为 `true`，Skill 指示云电脑立即收尾停止） |
| `task_kv_get` / `task_kv_put` | 读写当前 `task_id` 隔离作用域内的键值/发现 | `task_id`, `claim_token`, `key`, `kind?`, `value?` | 作用域内条目（供长任务跨步暂存中间结论，同步回本机时打 `untrusted` 标记） |
| `task_artifact_upload_init` | 为云电脑上的大文件产物申请短期上传票据 | `task_id`, `claim_token`, `filename`, `size_bytes`, `sha256`, `content_type?` | `artifact_id`, `upload_url`, `upload_token`, `expires_at`, `curl_example`（若超出单件/任务限额直接拒绝） |
| `task_submit` | 幂等提交最终结构化成果与已就绪产物列表 | `task_id`, `claim_token`, `summary_markdown`, `structured_result?`, `citations?`, `artifact_ids?` | `status: "completed"`, `verified_artifacts[]`（校验引用的 `artifact_id` 均已完成上传与哈希匹配） |
| `task_fail` | 主动报告任务无法完成（如目标站点需人工登录/信息缺失） | `task_id`, `claim_token`, `reason`, `retryable?` | `status: "queued" | "failed"` |

### 5.3 双向大文件流转流程（云电脑友好设计）

- **下行（QioQio → 云电脑）**：
  1. 本地用户或 Agent 派单时指定 `--attach ./spec.tar.gz`（大小受限，默认单文件 `<= 100 MiB`，单任务总计 `<= 256 MiB`，可配置）。
  2. Broker 校验并计算 SHA-256 后存入隔离目录。
  3. 云端助理调用 `task_claim` 时，服务端为每个输入文件动态签发 15 分钟有效的只读下载票据。
  4. 云电脑执行 `curl -fL -H "Authorization: Bearer <t>" "<url>" -o "<safe_name>"` 并核对 `sha256sum`。
- **上行（云电脑 → QioQio）**：
  1. 云电脑生成大文件（如报告压缩包、数据表、脚本补丁）后计算本地 `sha256sum` 与字节数。
  2. 云端助理调 MCP `task_artifact_upload_init` 换取单次 `PUT` 票据（15 分钟有效）。
  3. 云电脑执行 `curl -f -X PUT --data-binary "@file" -H "Authorization: Bearer <t>" "<upload_url>"`。
  4. 服务端流式写入临时文件、实时计数防磁盘打满、收完比对 `expected_sha256` 成功后原子重命名并置 `status = ready`。
  5. 云端助理调 `task_submit` 引用 `artifact_id`，完成闭环。

---

## 6. 唤醒机制：定时轮询兜底 + Chrome 扩展低延迟唤醒

### 6.1 两层互补策略
1. **底层可靠兜底（云端定时任务）**：
   - 在网页助理中配置定时任务（如每 5~15 分钟运行一次 `qioqio-worker` Skill）。
   - 无待办任务时 `task_claim` 一次轻量 RPC 即返回 `task: null` 并立刻结束，消耗极低；即使本机浏览器未开或电脑休眠（VPS 模式），云端任务流仍持续运行。
2. **本机在线低延迟唤醒（复用 Chrome 扩展）**：
   - 复用现有 `ExtensionResearchBroker`（`gateway/crates/qioqio-daemon/src/research_broker.rs`）与扩展长轮询通道，新增一种极轻任务类型 `kind = "worker_wakeup"`。
   - **唤醒协议（与 `web_ai_query` 关键差异）**：
     - 入参：`worker_id`、`wakeup_url`、`wakeup_prompt`（例如 `"请执行 qioqio-worker 技能，检查并认领待处理任务。"`）、可选 `input_selector` / `submit_selector`、`timeout_ms`（默认 `15s`）。
     - 扩展执行步骤：
       1. 校验 `wakeup_url` 必须通过 `check_target_url`（硬禁 `antigravity`/`agy`、内网/loopback/云元数据、高敏邮箱/网银/云控制台域名）；
       2. 在专用 `"QioQio Workers"` 标签组里打开或复用该 `worker_id` 的后台标签页（绝不干扰用户前台正常聊天标签）；
       3. 检测 CAPTCHA / Turnstile / PoW / 登录墙 —— **若触发则立即停止并上报 `status: "human_action_required"`，绝不自动绕过**；
       4. 优先用用户配置的 `input_selector`/`submit_selector`，否则用通用可见 `textarea` / `[contenteditable="true"]` 探测输入并触发提交；
       5. 确认消息已发出后**立刻返回 `status: "nudged"`**（不等待模型回复、不抓 DOM 文本、不受 90s 超时限制）。
     - 防抖冷却：每个 `worker_id` 配置最小唤醒冷却时间（默认 `60s`），短时间连入多条任务只唤醒一次，且若该 Worker 最近 30 秒内已有活跃 `task_claim` / `task_heartbeat`，自动跳过唤醒。

---

## 7. QioQio 侧集成：CLI、本地异步工具、黑板与 Schedules

### 7.1 CLI 子命令：`qioqio-harness worker`
- `worker add <worker_id> [--name ...] [--tags ...] [--wakeup-url ...] [--wakeup-prompt ...] [--allow-path-token]`：注册 Worker 并一次性输出明文 Token、MCP URL（Streamable HTTP & SSE）与定制好的 `SKILL.md` 片段。
- `worker list [--json]` / `worker revoke <worker_id>` / `worker rotate-token <worker_id>`。
- `worker enqueue --title <t> --prompt <p> [--worker <id> | --tags <a,b>] [--attach <path>...] [--wakeup] [--json]`：入队并立即返回 `task_id`。
- `worker status [<task_id>] [--json]` / `worker cancel <task_id>` / `worker wakeup <worker_id>`。
- `worker collect <task_id> [--out-dir <dir>] [--write-blackboard <bb_path>] [--json]`：查看结果、核验 SHA-256 并导出隔离产物、回写黑板。
- `worker sync`：在 VPS 模式下从远端 Broker 拉取已完成任务与产物并落盘到本地。
- `worker broker-serve --bind <addr> --data-dir <dir> [--public-base-url <url>]`：独立启动公网/本地 Broker 服务。

### 7.2 本地 Agent 异步工具（`crates/tools/src/cloud_worker/`）
面向 Native / ACP 本地主 Agent，注册 4 个领域无关的异步工具（零改动 `qioqio-core`）：
- `cloud_worker_enqueue`：非阻塞派单（可指定 `worker_id` 或 `tags`、附带已授权工作区内文件打包、选择是否触发扩展唤醒），立即返回 `task_id`。
- `cloud_worker_status`：查询单个任务或队列状态、进度心跳、是否已完成或遇人工风控。
- `cloud_worker_collect`：读取已完成任务的结构化结果、引用链接与隔离产物路径（文本正文自动经 `wrap_untrusted_source("cloud_web_worker", worker_id, ...)` 包裹，提醒主 Agent 视为不可信外部输入；二进制/大文件仅返回本地隔离路径与校验和，绝不自动覆盖工作区文件）。
- `cloud_worker_cancel`：取消排队中或运行中的任务（云端下次心跳即感知停止）。

### 7.3 与黑板及 `schedules` 联动
- **共享黑板自动回流**：当任务状态变为 `completed`（或 `worker sync` 拉回）且配置了目标黑板时，自动写入：
  - `cloud_worker/<task_id>/summary`（`Working` 层、`Finding`，附带 `provenance = "untrusted:cloud_web_worker:<worker_id>"`、`citations`、`artifact_manifest`）；
  - 任务内 `task_kv` 条目映射至 `cloud_worker/<task_id>/kv/<key>`（同样标记不可信来源）。
- **与 `qioqio-harness schedule` 联动**：本地定时日程可在 prompt 中调用 `cloud_worker_enqueue` 派单，或定期调用 `cloud_worker_collect` 汇总云端助理过去一周期产出并生成本地审阅报告。

---

## 8. 云端助理 `qioqio-worker` Skill 模板约定

仓库将提供标准模板 `skills-general/qioqio-worker/SKILL.md`（并支持 `worker export-skill <worker_id>` 生成带当前 Worker 偏好的版本），核心 SOP 约束如下：
1. **领单**：调用 MCP `task_claim`；若返回 `task: null`，直接礼貌结束本轮，不产生冗余动作。
2. **拉取输入**：若 `input_artifacts` 非空，在云电脑独立临时工作目录中下载并验证 `sha256`。
3. **执行与心跳**：每 2~3 分钟（或每完成一个阶段）调用 `task_heartbeat` 汇报进度并续租；若返回 `cancelled: true`，立即中止并清理临时文件。
4. **交付产物**：
   - 大文件先计算 `sha256` 与字节数，调 `task_artifact_upload_init` 再 `PUT` 上传；
   - 最后调 `task_submit` 写回清晰 Markdown 摘要、结构化 JSON、原始来源 URL（`citations`）以及 `artifact_ids`。
5. **异常处理**：遇到权限缺失、目标网页需人工登录或不可恢复错误时，调用 `task_fail` 明确说明原因与 `retryable` 标志，严禁伪造结果。

---

## 9. 安全与合规清单

1. **权限硬隔离**：
   - Worker Broker MCP 监听独立端口/路径，**永不复用**本机 Control API `/api/mcp`；
   - 云端 Worker Token 与 Admin Token、扩展配对 Token 严格分域隔离，均支持单节点即时吊销与轮换。
2. **文件与存储防护**：
   - 上传/下载强制字节上限（默认单文件 `<= 100 MiB`、单任务 `<= 256 MiB`、总磁盘配额可配），流式校验防 OOM；
   - 文件名白名单净化 + 独立隔离目录（位于工作区外），禁止路径穿越与符号链接逃逸；
   - 上传票据单次有效且短 TTL（15 分钟），下载票据绑定 `task_id + worker_id + TTL`。
3. **Prompt Injection 防护**：
   - 云端回传的 `summary_markdown`、`task_kv`、引用片段在进入本地主 Agent 上下文前全部包裹 untrusted 边界标签；
   - 云端产出的代码补丁或脚本不会自动应用到工作区，必须经本地 Agent 审查与本地验证门控（M07 / 测试）后由本地工具受控落地。
4. **合规红线（Antigravity & Anti-Bot）**：
   - 复用 `research_guard.rs` 硬禁任何 `antigravity` / `agy` 标识或主机；
   - 扩展唤醒逻辑保留完整挑战检测，遇登录墙/CAPTCHA/Turnstile/PoW 严格返回 `human_action_required` 并停止操作。

---

## 10. 分阶段实施路线与验证门禁

### Phase 1：独立核心与双部署服务（`crates/cloud-worker/`）
- 实现 SQLite WAL 存储、多 Worker 注册表与 Token 鉴权、任务租约状态机。
- 实现双传输 MCP Server（Streamable HTTP `/mcp` + Legacy SSE `/sse` & `/messages` + 可选 `/w/<token>/*`）。
- 实现双向短期 HTTPS 文件传输端点（`GET /artifacts/download/{ticket_id}`、`PUT /artifacts/upload/{ticket_id}`）与流式 SHA-256 校验。
- 离线单测/集成测试：并发抢单互斥、租约过期重排、幂等提交、Streamable HTTP & SSE 双协议握手、大文件上传下载及篡改哈希拒绝、Token 吊销拒绝。

### Phase 2：QioQio 接入、CLI 与异步工具
- `qioqiod` 可选挂载本地隔离端口的 Worker Broker；提供 `qioqio-harness worker ...` 全套子命令（含独立 `broker-serve` 与 VPS `sync`）。
- 在 `crates/tools/src/cloud_worker/` 实现 4 个异步工具并接入 Profile 开关（默认 opt-in）。
- 实现完成后回流共享黑板（带 `untrusted` 标记）与隔离产物快照。
- 提供 `skills-general/qioqio-worker/SKILL.md` 及 `infra/relay/` 同构 VPS 部署示例（Caddyfile / systemd）。
- 离线端到端测试：用 Python/Rust Mock 云端 MCP Client 完整跑通“派单含附件 → `task_claim` → 下载校验 → `task_heartbeat` → `PUT` 上传大产物 → `task_submit` → 本地 `collect` & 黑板落盘”。

### Phase 3：Chrome 扩展低延迟唤醒
- 扩展 `ExtensionResearchBroker` 与 `gateway/extension/lib/research.js` 支持 `worker_wakeup`（通用选择器探测 + 可选自定义选择器 + 冷却防抖）。
- 补齐 `gateway/extension/tests/research.test.mjs` 与 `gateway/crates/qioqio-daemon/tests/research_broker_api.rs` 离线用例：验证正常 `nudged`、Antigravity 硬禁、内网/高敏域名拦截、CAPTCHA/登录墙返回 `human_action_required`。

### Phase 4（后续迭代）：Desktop UI 可视化
- 在 Desktop `Settings → Extensions` 下新增 **Cloud Workers** 配置页（注册/吊销 Worker、一键复制 MCP URL 与 `SKILL.md`、配置唤醒 URL 与冷却时间）。
- 在工作区侧边栏/工具视图提供异步云端任务队列状态与隔离产物预览入口（严格遵循原生 GPUI 与现有主题规范）。
