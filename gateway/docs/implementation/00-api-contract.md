# 00 — API 契约与 canonical 类型（Stage 0）

本契约在现有 MVP Control API（`macos-agent-router-mvp/router/control.py`，`/api/*` 风格，JSON over loopback HTTP）之上**增量扩展**，不改既有 URL 语义。产品实现为 Rust daemon（阶段 1 起），UI 通过安全桥接（本地 token，见 00-port-map.md §4）访问，禁止 UI 直连无认证端口。

## 0. 版本策略

- **契约版本（contractVersion）：1**。每个 JSON 响应体顶层带 `contractVersion: 1`；同时响应带 HTTP 头 `X-QioQio-Contract: 1`。
- 现有 MVP 端点（§3.1 标注 legacy 的）保持原响应形状不变，仅在响应体**追加** `contractVersion` 字段（向后兼容的加法）。
- 破坏性变更必须升版本并新增 URL（旧 URL 保留一个过渡期）。
- 权威 schema：`app/src/lib/api/schema.ts` 导出全部类型的 TS 定义（UI 单一来源）；daemon 侧在 `crates/qioqio-core/src/api.rs` 用 serde 定义同名结构。两侧字段名、可空性、枚举值必须一致，由契约测试（阶段 7）逐字段对拍。
- 错误统一：`{ "error": string, "detail"?: string, "contractVersion": 1 }`，HTTP 400/404/409/500；409 专用于端口冲突/外部变更等状态冲突。

## 1. canonical 类型

### 1.1 RuntimeStatus — 运行时各组件独立状态

```ts
type HealthState = "ok" | "degraded" | "down" | "disabled";

type RuntimeStatus = {
  contractVersion: 1;
  gateway:   { state: HealthState; port: number; pid?: number };
  frontend:  { state: HealthState; port: number; pid?: number };   // HTTP 18080
  socks:     { state: HealthState; port: number; pid?: number };   // SOCKS5 18083（未实现前恒 disabled）
  mitm:      { state: HealthState; port: number; pid?: number };   // 内部 18081，不出现在普通 UI
  systemProxy: { state: HealthState; services: string[]; externalChange?: boolean };
  upstream:  { state: HealthState; url?: string };                 // Clash/直连
  internet:  { state: HealthState };
  watchdog:  { state: HealthState; pid?: number };
  phase: "stopped" | "services_only" | "applied" | "active" | "stopping" | "restored" | "failed" | "external_change";
};
```

来源：现有 `supervisor.status()`（orchestrator.py:549-576）已有 children/health/network/activeProxy/journal；本类型拆分为独立组件状态（ARCH §8「分别显示」）。`phase` 对齐 Recovery Journal 的 phase 字段（recovery.py:111-126）。

### 1.2 IngressMode — 接入方式（可并存，非单选）

```ts
type IngressMode = "system_proxy" | "cli_wrapper" | "console_launch" | "network_extension";

type IngressState = {
  mode: IngressMode;
  enabled: boolean;          // 用户意图
  active: boolean;           // 运行时实际生效
  detail?: string;           // 如 system proxy 未接管原因
};
```

UI 的 `Agent.access: "system-proxy"|"env-proxy"`（types.ts:25）与 `Settings.accessMode`（types.ts:170）废弃；Agent 侧用 `ingressSources: IngressMode[]` 表示该 Agent 实际经过的入口（可多个），全局侧用 `IngressState[]`。兼容映射见 00-ui-migration-map.md §2。

### 1.3 Agent / Application

```ts
type AttributionConfidence = "authoritative" | "best_effort" | "unknown";

type Agent = {
  id: string;                       // = applicationId："app-" + sha1(stableKey)[:16]（discovery.py:33-34）
  stableKey: string;                // launch:|signing:|bundle:|exec:|pid: 前缀（policy.py:43-59）
  name: string;
  kind: "app" | "cli" | "custom" | "unknown";
  path: string;                     // executablePath
  bundleId?: string;
  signingIdentifier?: string;
  running: boolean;
  pids: number[];
  ingressSources: IngressMode[];    // 取代 access 二值
  attribution: { source: "console_launch" | "network_extension_audit_token" | "socket_attribution" | "manual" | "unknown";
                 confidence: AttributionConfidence };
  pinned: boolean;
  hiddenFromDock: boolean;
  lastSeenAt?: number;
  lastUsedAt?: number;
  strategyOverride: StrategyKind | "inherit";   // 见 §2；legacy: policy.json overrides
  endpoint?: string; apiPath?: string; nativeModels?: string[];  // 观测信息，只读
};
```

现有 `GET /api/discovery` 返回记录含 applicationId/stableKey/source/confidence（discovery.py:61-79），为本类型的子集；新增字段为加法。

### 1.4 LaunchSession

```ts
type LaunchSession = {
  id: string;                       // launchSessionId
  rootPid: number;
  processStartTime?: number;
  executable: string;
  name: string;
  cwd?: string;
  args?: string[];                  // 已脱敏（launch.py SENSITIVE_ARG_NAMES）
  proxyPort: number;                // 动态池分配的 loopback 端口
  status: "running" | "exited" | "stopped";
  descendants: number[];
  source: "console_launch" | "cli_wrapper";
  confidence: AttributionConfidence; // console_launch → authoritative（launch.py:323-324）
  startedAt: string; stoppedAt?: string;
};
```

字段逐一对应现有会话记录（launch.py:310-328），视为已实现的 legacy 形状，canonical 化不加破坏性改名。

### 1.5 Strategy — 五策略（保留 UI 语义，ARCH §5）

```ts
type StrategyKind = "inherit" | "route" | "keep" | "passthrough" | "bypass";
type Strategy =
  | { kind: "inherit" }
  | { kind: "route"; model: string; provider: string; fallbackProvider?: string }
  | { kind: "keep" }
  | { kind: "passthrough" }
  | { kind: "bypass" };
```

与 `app/src/data/types.ts:1-8` 完全一致。后端 legacy 词表映射（PolicyEvaluator 同时输出两套名称，迁移期兼容）：

| canonical | MVP legacy（policy.py POLICIES / Decision.reason） | 后端行为 |
|---|---|---|
| `keep` | （新）known endpoint → gateway 不改写 | 进 Gateway、解析并记录 model/usage，保持原模型与原 Provider。**首次接入默认策略 = keep**（ARCH §9） |
| `route` | `gateway` + model_selection 改写 | 进 Gateway 并按规则改写 model/Provider，可选 fallback |
| `passthrough` | Decision("passthrough", …)（unknown_endpoint 等路径） | 仍经 Frontend/控制链，记录连接元数据事件；不 MITM、不解析、不改写 |
| `bypass` | `global_bypass` / `endpoint_bypass` / `application_bypass_all` | 入口层完全绕过，不进 QioQio，不出现在普通请求记录（System Proxy 入口下应用级 bypass 受限，见 ARCH §5 说明） |
| `inherit` | `inherit` | UI 选择态：删除 Agent 覆盖，落到默认规则（默认规则策略 = keep） |

MVP 旧词 `bypass_llm`（已知 LLM endpoint 绕过）映射为 Agent 级 `bypass` 的受限形态，迁移期保留读取，新写入一律用 canonical 值。

### 1.6 Rule — 有序规则

```ts
type RuleMatch = { app?: string; endpoint?: string; model?: string; process?: string };
type Rule = {
  id: string;
  name: string;
  enabled: boolean;
  origin: "agent" | "custom" | "default";     // 与 UI types.ts:48 一致
  order: number;                              // 显式顺序；default 规则固定最后
  match: RuleMatch;
  action: Exclude<Strategy, { kind: "inherit" }>;  // RuleAction，与 UI RuleAction 一致
  hits24h: number; lastHitAt?: number; updatedAt?: number;
};
```

「首页快捷策略」= 对该 Agent upsert 一条 `origin=agent` 规则；`inherit` = 删除该规则（ARCH §6）。请求开始时冻结策略快照，策略更新只影响新请求。

### 1.7 Endpoint

```ts
type Endpoint = {
  id: string; provider?: string;
  hosts: string[]; ports: number[]; protocols: ("https" | "websocket")[];
  adapter: string;                          // openai_responses | openai_chat | anthropic | …
  routes: { path: string; methods: string[]; protocols: string[] }[];
  enabled: boolean; custom: boolean;        // custom=false 为内置（endpoints.json 5 内置）
};
```

与 `config/endpoints.json`（version 1，本轮已读）同形；canonical 化追加 `enabled/custom`。热更新沿用文件 + mtime 重载（endpoints.py 现行为）。

### 1.8 BypassRule

```ts
type BypassRule = {
  id: string;
  scope: "global" | "app" | "endpoint";
  host?: string;                // global/endpoint：fnmatch 通配
  paths?: string[];             // endpoint 可选；TLS 终止后才能匹配（ARCH §2.4）
  appStableKey?: string;        // scope=app
  policy: "bypass" | "keep" | "route";   // scope=app 时可用策略
  enabled: boolean;
  reason?: string;
};
```

对应现有 `policy.json` 的 `global_bypass_hosts` / `bypass_endpoints{host,paths}` / `applications`（policy.py:173-194）+ 运行时 overrides（policy.py:271-285）。canonical 化为统一 CRUD；磁盘格式迁移期双写。

### 1.9 Provider / Model

```ts
type Provider = {
  id: string; name: string; baseUrl: string;
  protocol: "anthropic" | "openai-chat" | "openai-responses" | "gemini" | "openai-compat";
  hosts: string[];
  keyStored: boolean;           // 只报布尔，永不回显 Key（ARCH §10）
  keyUpdatedAt?: number;
  local?: boolean; enabled: boolean;
  health: "ok" | "degraded" | "down" | "unknown";
  p50?: number; errRate?: number; lastCheckAt?: number;
  price?: [number, number];
};
type Model = {
  id: string; label: string; alias?: string; context: string;
  providers: string[]; enabled: boolean;
};
```

现有 `GET/PUT /api/models`（model_selection.py：default/endpoints/applications/sessions/allowed_models，version 1）承载模型选择配置，保留为独立配置存储（prompt C 允许）；Provider 元数据为新表。UI `Provider.keyStored` 语义已兼容。

### 1.10 RequestLog

```ts
type RequestLog = {
  id: string; ts: number; endAt?: number;
  agentId?: string; agentLabel: string;        // 来源（稳定身份 + 展示名）
  launchSessionId?: string;
  endpointId?: string; host: string; path: string; method?: string;
  originalModel: string | null; actualModel: string | null;
  provider: string;
  strategy: Exclude<StrategyKind, "inherit">;
  ruleId?: string; ruleName?: string;
  trace: { ruleId: string; name: string; matched: boolean; note: string }[];  // 唯一 PolicyEvaluator 输出
  status: "streaming" | "ok" | "error" | "tunnel";
  code?: number; latency?: number; ttft?: number;
  usage?: { tokensIn: number; tokensOut: number; cached: number; quality: "upstream" | "estimated"; method?: string };
  bytes?: number; error?: string;
  fallback?: { from: string; to: string; reason: string };
  requestModified: boolean;
  // —— 以下三个字段 JSON 缺席语义；只在单条详情 GET /api/requests/{id} 出现 ——
  requestBody?: string;                      // storeBodies（默认开，64KiB 截断）/ devMode（不截断）
  responseBody?: string;
  dev?: {                                    // settings.devMode 开启时出现（2026-11-23）
    reason: string; detail: string;          // 决策原因 / 网关说明
    modelSource: string; adapter: string;
    connectionId: string; listener: string;  // "frontend" | "mitm"
    streaming: boolean; firstEventMs?: number;
    bytesToUpstream: number; bytesToClient: number;
    query?: string;                          // 请求行 query（不含 ?；凭据参数值掩码）
    upstreamUrl: string;                     // 实际发往上游的 URL（route 后指向 provider）
    requestHeaders: { name: string; value: string }[];          // 客户端 → 网关（原始）
    upstreamRequestHeaders: { name: string; value: string }[];  // 网关 → 上游（改写/注入/清洗后）
    responseHeaders: { name: string; value: string }[];         // 上游 → 网关（端到端头）
  };
};
```

正文边界（2026-11-23 用户决策两次修订）：`storeBodies` 默认 `true`，请求/响应
正文随记录保留（daemon 内存 ring，重启清空；不写盘）；`devMode` 开启时正文
不截断并附 `dev`。**头部与 query 里的凭据值**（Authorization / API Key /
Cookie / token / `api_key=` 等）在 settings `redact`（默认 `true`）下替换为
可辨认指纹（`Bearer sk-a…7890`）；`redact=false` 时原样保留。正文本身即对话
内容，不做凭据扫描（用户要看到的就是完整 prompt 与响应）。tunnel 行恒无
`requestBody`/`responseBody`/`dev`（CONNECT 隧道未解密）。UI `RequestLog`
镜像见 `app/src/lib/api/schema.ts`。

### 1.11 DiagnosticEvent / RecoveryEvent

```ts
type DiagnosticEvent = {
  id: string; at: number;
  level: "info" | "warn" | "error" | "ok";
  kind: "incident" | "repair";
  title: string; detail?: string;
  component?: "gateway" | "frontend" | "socks" | "systemProxy" | "upstream" | "internet" | "watchdog";
};
type RecoveryEvent = {
  id: string; at: number;
  phase: "prepared" | "applied" | "active" | "stopping" | "restored" | "failed" | "external_change";
  journalPath: string;
  detail?: string;
};
```

DiagnosticEvent 与 UI `DiagEvent`（types.ts:144-151）一致。RecoveryEvent 来源：Recovery Journal phase 迁移 + orchestrator start/stop 事件。

### 1.12 RuntimeEvent — 事件流与未来 Context Intelligence 基础（ARCH §12）

```ts
type RuntimeEvent = {
  id: string; at: number;
  type: string;               // "request.started" | "request.completed" | "agent.seen" | "launch.updated"
                              // | "proxy.changed" | "proxy.external_change" | "health.changed" | "recovery.phase" | …
  source: "frontend" | "gateway" | "mitm" | "watchdog" | "control" | "launch";
  launchSessionId?: string; requestId?: string; agentId?: string;
  evidence?: { kind: string; ref: string }[];   // 证据引用（日志行/flow id），不嵌正文
  observation: "observed" | "inferred";
  confidence?: AttributionConfidence;
  scope: "connection" | "request" | "session" | "system";
  payload?: Record<string, unknown>;            // 元数据；禁止 prompt/密钥
};
```

## 2. 唯一 PolicyEvaluator

- **单一实现、单一输出**：`evaluate(input) → { decision, strategy, reason, phase, endpointId, appPolicyLegacy, trace[] }`。输入：`AppIdentity(stableKey 等)`、`IngressContext(mode, launchSessionId?)`、连接信息（host/port/authority）、可选 `EndpointMatch`（TLS 后）、冻结的规则快照（Rules + BypassRules + Endpoints + 模型选择配置）。
- **评估顺序**（对齐 MVP 已验证优先级，policy.py:289-316/:318-367，并用 canonical 语义扩展）：
  1. pre-TLS hard bypass gate（global bypass host / 显式 endpoint bypass；ARCH §6 允许保留，但输出同一 trace 并标注来源）
  2. Agent 级 `bypass`（仅在该 Agent 的入口可实现时；System Proxy 入口下应用级 bypass 禁用并给出原因，ARCH §5）
  3. 有序规则逐条匹配（origin=custom 按 order，origin=agent 按身份，default 最后）
  4. 未命中 → default 规则 → **keep**（首次接入默认；ARCH §9）
  5. unknown endpoint / unsupported adapter / unsupported WS → passthrough（安全透传优先，ARCH §7）
- `pre_tls` 与 `request` 两阶段共用同一 evaluator 与同一 trace；trace 随 RequestLog 与 dry-run 返回。
- 现有 `BypassPolicy.pre_tls/request`、`model_selection`、`endpoints` 作为**输入提供者**保留独立存储，但不再允许各处自行产生最终决策（ARCH §6「不得两套冲突决策器」）。前端 `app/src/lib/routing.ts:47-70` 的第二套规则引擎在迁移中删除，改为 `POST /api/rules/dry-run`。

## 3. 端点全集

基座：`http://127.0.0.1:{controlPort=18082}`，仅 loopback；UI/外部调用必须携带本地 token（Header `Authorization: Bearer <token>`；token 注入方式见 00-port-map.md §4）。所有响应含 `contractVersion`。

### 3.1 系统 / 状态 / 配置

| 方法/路径 | 请求 | 响应 | 版本/状态 |
|---|---|---|---|
| GET /api/health | — | `{status:"ok"\|"degraded", service, pid, checked_at, summary}` | legacy（control.py:89-101），加 contractVersion |
| GET /api/status | — | RuntimeStatus（canonical 字段为追加；legacy 键 state/children/health/network/journal 保留） | 扩展 |
| GET /api/config | — | `{ports: PortsConfig, upstream, ingress: IngressState[], launchAtLogin, …}`（PortsConfig 见 00-port-map.md §3） | 新 |
| PATCH /api/config | 局部字段 | 更新后 Config；端口变更走 409 若冲突或需重启 `{error:"restart_required"}` | 新 |
| POST /api/shutdown | — | 202 `{status:"shutting_down"}` | legacy（control.py:214-217） |

### 3.2 接入 / 系统代理

| 方法/路径 | 请求 | 响应 | 版本/状态 |
|---|---|---|---|
| GET /api/ingress | — | `IngressState[]` | 新 |
| PATCH /api/ingress/{mode} | `{enabled:boolean}` | 单模式独立启停（互不强制） | 新 |
| POST /api/takeover | `{dryRun?:boolean}` | dryRun → 冲突/预览检查结果；正式 → RuntimeStatus.systemProxy | 新（实现复用 system_proxy.py snapshot→journal→apply→verify） |
| POST /api/proxy/restore | — | `{restored:boolean, network}` | 新（复用 orchestrator.stop 恢复路径） |
| POST /api/proxy/retake | — | 接管失败重试 | 新 |
| GET /api/proxy/current | — | 当前系统代理活动状态（scproxy/networksetup 只读） | 新 |
| GET /api/proxy/backup | — | 最近快照（Snapshot.to_dict 形状，system_proxy.py:96-111） | 新 |
| POST /api/proxy/conflict/resolve | `{action:"keep-user"\|"retake"\|"restore-backup"}` | 处理 external_change | 新 |

### 3.3 Agent / 发现 / 应用

| 方法/路径 | 请求 | 响应 | 版本/状态 |
|---|---|---|---|
| GET /api/discovery | — | `{applications: Agent[]}`（legacy 形状保留，追加 canonical 字段） | 扩展（control.py:105-110） |
| GET /api/applications/{id} | — | Agent | 新 |
| PATCH /api/applications/{id} | `{strategy}`（canonical）；迁移期接受 `{policy:"inherit"\|"bypass_llm"\|"bypass_all"}` 并映射 | `{application}` | 扩展（control.py:134-157；写 overrides 层） |
| GET /api/agents/unknown | — | `UnknownProcess[]`（UI types.ts:124-133 同形：process/pid/path/requests/hosts/lastSeenAt/ignored） | 新 |
| POST /api/agents/unknown/{id}/ignore | — | `{ok:true}` | 新 |
| POST /api/agents/unknown/{id}/convert | `{name?, kind?}` | Agent（转正为 manual Agent） | 新 |

### 3.4 Launch Session

| 方法/路径 | 请求 | 响应 | 版本/状态 |
|---|---|---|---|
| GET /api/launch | — | `{sessions: LaunchSession[]}` | legacy（control.py:117-119） |
| GET /api/launch/{id} | — | LaunchSession；404 not_found | legacy（control.py:120-127） |
| POST /api/launch | `{executable,args?,cwd?,environment?,name?}` | 201 LaunchSession（每会话分配动态 loopback 代理端口） | legacy（control.py:186-205） |
| POST /api/launch/{id}/stop | — | LaunchSession(status=stopped) | legacy（control.py:206-213） |

### 3.5 Endpoint Registry

| 方法/路径 | 请求 | 响应 | 版本/状态 |
|---|---|---|---|
| GET /api/endpoints | — | `{endpoints: Endpoint[], version:1}` | legacy（control.py:111-113） |
| PUT /api/endpoints | `{endpoints:[…]}` 全量写 | snapshot | legacy（control.py:159-170） |
| POST /api/endpoints | 单个 Endpoint | 201 Endpoint | 新 |
| PATCH /api/endpoints/{id} | 局部（enabled/hosts/routes…） | Endpoint | 新 |
| DELETE /api/endpoints/{id} | — | custom 可删；builtin → 409 | 新 |

### 3.6 Bypass Rules

| 方法/路径 | 请求 | 响应 | 版本/状态 |
|---|---|---|---|
| GET /api/bypass | — | `{global:[host], endpoints:BypassRule[], apps:BypassRule[]}` | 新 |
| PUT /api/bypass | 全量写（同上形状） | snapshot | 新 |
| POST /api/bypass | BypassRule | 201 | 新 |
| PATCH /api/bypass/{id} / DELETE /api/bypass/{id} | — | 单条 | 新 |

### 3.7 有序路由规则 + dry-run

| 方法/路径 | 请求 | 响应 | 版本/状态 |
|---|---|---|---|
| GET /api/rules | — | `{rules: Rule[]}`（按 order 升序，default 最后） | 新 |
| POST /api/rules | Rule（不含 order → 追加到 default 之前） | 201 Rule | 新 |
| PATCH /api/rules/{id} | 局部（name/match/action/enabled） | Rule | 新 |
| DELETE /api/rules/{id} | — | origin=agent 删除 = UI「inherit」语义 | 新 |
| POST /api/rules/reorder | `{ids:[…]} ` 全序 | `{rules}` | 新 |
| POST /api/rules/dry-run | `{appStableKey?, host, port, path?, method?, ingressMode}` | `{decision, strategy, reason, phase, endpointId, trace[]}`（无副作用） | 新 |
| GET /api/policy | — | evaluator 输入快照 + 各配置文件版本号（一致性/调试用） | 新 |

### 3.8 Provider / Model

| 方法/路径 | 请求 | 响应 | 版本/状态 |
|---|---|---|---|
| GET /api/models | — | 现有 model_selection snapshot（version 1） | legacy（control.py:114-116） |
| PUT /api/models | 全量（default/endpoints/applications/sessions/allowed_models） | snapshot | legacy（control.py:171-180） |
| GET /api/providers | — | `{providers: Provider[]}`（无 Key） | 新 |
| POST /api/providers | Provider（不含 key） | 201 Provider | 新 |
| PATCH /api/providers/{id} | 局部 | Provider | 新 |
| DELETE /api/providers/{id} | — | `{ok:true}` | 新 |
| PUT /api/providers/{id}/key | `{key:string}` | 204；写 macOS Keychain，不落盘、不回显、不进日志 | 新 |
| DELETE /api/providers/{id}/key | — | 204 | 新 |
| POST /api/providers/{id}/test | `{model?}` | `{ok, latencyMs?, error?, checkedAt}`（Mock Provider/隔离上游可测） | 新 |
| GET /api/models/catalog / PATCH /api/models/catalog | Model[] 启用/别名 | Model 目录 | 新 |

### 3.9 Requests / Usage

| 方法/路径 | 请求 | 响应 | 版本/状态 |
|---|---|---|---|
| GET /api/requests | query：`limit,sinceId,agentId,endpointId,status,modifiedOnly,q` | `{requests: RequestLog[], nextSinceId?}`——**列表只含元数据**（`requestBody`/`responseBody`/`dev` 恒缺席） | 新 |
| GET /api/requests/{id} | — | RequestLog 完整记录（trace/usage + 正文 + `dev`；UI 抽屉打开时拉取） | 新 |
| GET /api/usage | query：`from,to,groupBy=agent\|endpoint\|provider\|model` | 后端聚合 `{buckets:[{key,tokensIn,tokensOut,cached,requests,errors,costEstimate?}]}` | 新 |

### 3.10 Diagnostics

| 方法/路径 | 请求 | 响应 | 版本/状态 |
|---|---|---|---|
| POST /api/diagnostics/checks | `{checks?:string[]}` | `{results:[{id,ok,level,title,detail}]}`（端口冲突/上游可达/系统代理指向/Internet，全部真实执行） | 新 |
| GET /api/diagnostics/events | query：`limit,level` | `DiagnosticEvent[]` | 新 |
| GET /api/recovery | — | Recovery Journal 当前内容 + RecoveryEvent[] | 新 |

### 3.11 Settings

| 方法/路径 | 请求 | 响应 | 版本/状态 |
|---|---|---|---|
| GET /api/settings | — | `{launchAtLogin, closeBehavior, appearance, menubarIcon, ingress: IngressState[], ports: PortsConfig, storeBodies, logRetention, redact, devMode, timeout, retries, concurrency, telemetry, httpsInspection}` | 新 |

> **storeBodies / devMode / redact（2026-11-23 用户决策修订）**
> - `storeBodies`（默认 `true`）：记录附带 `requestBody`/`responseBody`
>   （UTF-8，64KiB/侧，截断带 `…[truncated at N bytes]` 标记）。`false` 回到
>   纯元数据。
> - `devMode`（默认 `false`）：**开发模式，保留所有字段**——恒蕴含正文捕获
>   且不截断（64MiB/侧内存护栏），并附 `dev`（query / 三组头部 / 实际上游
>   URL + 默认映射省略的元数据，见 §1.10）。501/502 失败行同样带完整请求。
> - `redact`（默认 `true`）：只作用于 `devMode` 记录里头部/query 的凭据**值**
>   （指纹化）；`false` 时原样保留。默认模式不采集头部，本开关无作用对象。
> - 正文与 `dev` 只在 daemon 内存（ring 2048 条，重启清空），不写盘。
> - 三个开关都是 gateway **启动快照**：PATCH 后下次 daemon 启动生效。
> - CLI：`qioqio-cli settings set --store-bodies b --dev-mode b --redact b`。
| PATCH /api/settings | 局部；**无** `accessMode`、**无** 单一 `port` 字段 | Settings | 新 |

运行参数生效语义（t-settings-wire，2026-11-23，daemon 如实实现）：
`timeout` 已接线 gateway `upstream_connect`（supervisor `derive_timeouts`
派生：`clamp(1..=10)`，仅收紧方向生效、不放宽；默认 30 → 历史默认 10s，
`head`/`mitm_handshake` 恒 15s）。gateway config 是**启动快照**——PATCH 的
timeout 改动只做持久化 + 回显，**下次 daemon 启动才生效（无热重载）**。
`storeBodies`/`devMode`/`redact` 同为启动快照（见上）。
`retries`/`concurrency`/`telemetry` 为保留字段（接受并持久化/回显，运行时
无消费者；telemetry 恒无遥测出口，值不影响行为）。

### 3.12 事件流

| 方法/路径 | 请求 | 响应 | 版本/状态 |
|---|---|---|---|
| GET /api/events | `Accept: text/event-stream`；query：`types` 过滤 | SSE；每事件 `event: runtime\ndata: <RuntimeEvent>`；心跳 15s；断线用 `Last-Event-ID` 续传 | 新（SSE 优先；Tauri 侧经桥接转发） |

### 3.13 Onboarding（支持 7 步引导真实化）

| 方法/路径 | 请求 | 响应 |
|---|---|---|
| POST /api/onboarding/env-check | — | `{macOS, networksetup 可用, 现有代理/PAC 状态, 冲突端口[]}` |
| GET /api/daemon/health | — | RuntimeStatus（含端口冲突检测） |
| POST /api/onboarding/backup | — | `{snapshotPath}`（真实写 Recovery Journal + 快照，替换 Onboarding.tsx:259-261 假声明） |
| POST /api/onboarding/provider | Provider + key | Provider（key 入 Keychain） |
| POST /api/gateway/test-request | `{model?}` | `{ok, ttftMs, marker}`（真实走 Gateway 的探测请求） |

## 4. 契约测试要求（后续阶段验收）

1. 契约对拍：TS `schema.ts` 与 Rust `api.rs` 对每个 canonical 类型逐字段 JSON 往返一致。
2. PolicyEvaluator 一致性：同一输入下，`pre_tls` 与 `request` 决策组合 + `rules/dry-run` 输出三方一致；MVP `tests/test_endpoints_policy.py` 语义用例平移为 Rust 测试。
3. legacy 兼容：`GET /api/status`、`GET /api/discovery`、`PATCH /api/applications/{id}` 的旧字段在新实现中不缺省。
4. 事件流：SSE 断线续传 + `proxy.external_change` 事件必达。
