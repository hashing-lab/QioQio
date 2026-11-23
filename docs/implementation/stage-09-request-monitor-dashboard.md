# 阶段 09 实施报告：请求监控详情、用量统计、会话追踪与运维总览

## 1. 目标与核心边界

阶段 09 将 QioQio 的监控与可观测能力收敛成专业的 AI Traffic Inspector，同时严格遵守隐私、真实性与诚实统计红线：

1. **列表轻量化与正文按需加载**：`GET /api/requests` 经 `RequestLog::without_payload()` 强制剥离请求正文、响应正文、`dev` 全量头部与媒体附件，仅在打开详情 Drawer 请求 `GET /api/requests/{id}` 时按需拉取单条详情。
2. **绝不伪造不可观测流量正文**：对 `tunnel`、`passthrough`、`bypass` 等未解密流量，后端 `request_detail` 与前端 `Exchange` / 脱敏导出均明确返回无正文声明，禁止编造内容。
3. **费用核算零猜测**：仅当模型真实现有用量（`usage.is_some()`）且模型目录 `ModelCatalogStore::lookup_price(provider, model)` 存在真实单价时计算 `costEstimate`；缺任一项恒返回 `None`，UI 一律展示 `Unknown`。
4. **敏感凭据默认脱敏**：Header、Query、文本复制、单条摘要复制与列表脱敏 JSONL 导出均通过 `redactHeaderPairs` / `redactQueryString` / `redactTextSecrets` 默认遮蔽 Bearer Token、API Key 与 Cookie。
5. **可追溯会话来源**：优先依据 `Affinity` / `Console Launch` / 协议与 Header 归属会话；无法确定时明确标记为 `local_inferred` 并说明按 `Agent + Host + Model + 30 分钟窗口` 本地推断。

---

## 2. 后端契约与 Daemon 实现

### 2.1 契约扩展（`crates/qioqio-contract/src/api.rs`）

- 新增 `RequestTimelineEvent`（`offsetMs`, `kind`, `detail`）。
- 扩展 `RequestLog`：`protocol`（`sse` / `http` / `ws` / `tunnel`）、`streaming`、`errorCategory`、`costEstimate`、`sessionId`、`sessionSource`、`routingExplanation` 与有序 `events`。
- 扩展 `RequestsQuery` / `RequestsPage`：支持 `from`、`to`、`provider`、`model`、`protocol`、`sort`（`ts_desc` / `ts_asc` / `latency_desc` / `tokens_desc`）以及 `totalMatched`。
- 扩展 `UsageGroupBy::Time`、`UsageBucket`（`pricedRequests` / `unpricedRequests` / `missingUsageRequests`）、`UsageCoverageSummary` 与 `UsageReport`。
- 新增 `SessionSummary`、`SessionsPage`（`GET /api/sessions`）、`SessionDetail`（`GET /api/sessions/{id}`）。

### 2.2 Daemon 请求检索、诚实计费与会话聚合（`crates/qioqio-daemon/src/{requests.rs,control.rs,storage.rs}`）

- **`RequestStore::query_filtered`**：在保留 `sinceId` 游标分页语义的基础上接入时间窗、Provider、模型、协议与多字段关键字检索，并返回 `totalMatched`。
- **`compute_request_cost` & `enrich_request_log`**：对接 `rt.models.lookup_price(...)` 对输入（扣除缓存）、缓存读取、输出 token 进行精确计费；缺少单价或缺少 usage 一律保持 `None`。
- **`usage_with_pricing`**：支持 `Agent` / `Provider` / `Model` / `Endpoint` / `Time`（48 小时内按小时分桶，其余按日分桶），并产出 `UsageCoverageSummary` 如实统计 `observedUsageRequests`、`missingUsageRequests`、`unparsedOrPassthroughRequests`、`pricedRequests` 与 `unpricedRequests`。
- **`list_sessions` & `get_session`**：聚合会话时间窗与按时间正序关联的元数据请求流，`resolve_session_identity` 对无法确定的请求标注 `local_inferred`。
- **有序生命周期事件流**：`build_flow_events` 基于真实阶段时间偏移构建 `request.received` → `route.decided` → `route.fallback` / `middleware.executed` → `upstream.first_event` / `upstream.ttft` → `response.completed` / `request.failed` / `tunnel.closed`。

---

## 3. 前端 Inspector、Monitor、Usage/Sessions 与 Dashboard

### 3.1 脱敏与纯逻辑工具（`app/src/core/{redaction.ts,requestMonitor.ts}`）

- `redactTextSecrets`、`buildRedactedRequestExport`、`formatRedactedExportJsonl`：统一对复制与导出内容遮蔽敏感凭据，并对 `tunnel`/`passthrough`/`bypass` 明确标记 `unobservable_tunnel_or_passthrough`。
- `formatCostHonest`、`parseConversationPayload`、`formatSessionSourceLabel`：严格以 `Unknown` 展示缺失价格费用，解析 OpenAI Chat/Responses 与 Anthropic Messages 对话块，清晰区权威会话来源与 `本地推断`。

### 3.2 7-Tab Request Inspector（`app/src/components/requests/RequestDrawer.tsx`）

- 顶部展示请求 ID、状态、协议与可测量延迟，提供一键 **复制摘要**（脱敏 JSON）。
- **请求/响应**：支持 `全部 / 请求正文 / 响应正文` 过滤与 `对话视图 / JSON 源码` 切换；正文默认折叠；复制经脱敏处理；透传/旁路流明确声明无法观测。
- **路由链**：完整拆解来源身份分级、原始 Endpoint、命中规则与 `PolicyEvaluator` Trace、候选评分排序与过滤原因（`RoutingExplanation`）、Session Affinity 与可追溯来源、Retry/Failover 与 Middleware 轨迹、最终上游链路/Epoch 与状态。
- **耗时**：移除此前猜测性百分比中间节点，仅展示真实可测量的节点（不可测量时如实提示）。
- **用量/费用** / **协议头** / **事件流**：支持缺失 usage/价格诚实展示、脱敏协议头一键复制以及后端有序时间线事件高亮展示。

### 3.3 Request Monitor / Usage / Sessions & Home（`app/src/pages/{Traffic.tsx,Home.tsx}`）

- `Traffic.tsx`：接入服务端过滤、协议列与费用列（缺价显示 `Unknown`）、导出脱敏 JSONL；`用量分析` 支持按 Agent / Provider / 模型 / 时间切换与统计覆盖诚实声明卡片；新增 `会话追踪`（`SessionsTab`）支持会话检索与单会话时间线联动抽屉检视。
- `Home.tsx`：保持无装饰性图表的简洁运营总览布局，使用 `api.usage` 展示真实今日请求、成功率、Token 与费用（`Unknown`）；强化分 Provider 健康状态胶囊；新增可点击直达详情 Drawer 的 **最近错误与告警** 面板。

---

## 4. 自动化验证门禁结果（离线执行，实际观察计数）

### 4.1 Rust 门禁

```text
CARGO_INCREMENTAL=0 RUSTC_WRAPPER= cargo clippy --workspace --all-targets --offline -- -D warnings
-> exit 0 (0 errors)

CARGO_INCREMENTAL=0 RUSTC_WRAPPER= cargo test --workspace --offline
-> exit 0 (合计: 705 passed; 0 failed; 1 ignored)
```

- `qioqio-app`: 7 passed, 0 failed, 0 ignored
- `qioqio-capture`: 25 passed, 0 failed, 1 ignored（`redirector::tests::manual_real_machine_probe`）
- `qioqio-cli`: 16 passed, 0 failed, 0 ignored
- `qioqio-contract`: 36 passed, 0 failed, 0 ignored（含 `stage09_monitor_usage_sessions_dto_serde_roundtrip`）
- `qioqio-core`: 3 passed, 0 failed, 0 ignored
- `qioqio-daemon`: 163 passed, 0 failed, 0 ignored（`lib`: 102 含 `stage09_cost_honesty_usage_coverage_and_session_traceability`，`control_api`: 40 含 `stage09_request_monitor_usage_sessions_privacy_and_cost_honesty`，其余 21 项全过）
- `qioqio-gateway`: 231 passed, 0 failed, 0 ignored
- `qioqio-platform`: 118 passed, 0 failed, 0 ignored
- `qioqio-policy`: 106 passed, 0 failed, 0 ignored

### 4.2 前端门禁

```text
cd /Volumes/data/git/qioqio/app && bun test && ./node_modules/.bin/tsc --noEmit && pnpm build
-> exit 0:
   - bun test: 14 pass, 0 fail (49 expect() calls across 4 files)
   - tsc --noEmit: 0 errors
   - vite build: built in 3.07s
```
