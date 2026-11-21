# 阶段 7 — UI 接入真实 Daemon 与 Runtime Event Pipeline

交付文档（08_STAGE_7 F）：按实施小节追加，记录每个 UI 页面已接入的 API 与未接入项。
本轮按「基建 → 页面」两步实施，本文档随每步追加。

---

## 第一步：UI 基建（typed API client / SSE 通道 / store 重构 / Demo 隔离）

> 范围：仅 `app/src/{lib,store,data,types,App.tsx}`；未改 `src/pages/`、`src/onboarding/`
> 与任何组件文件（页面接入由下一步完成，本步为页面保持可编译提供兼容适配层）。
> 后端 `macos-agent-router-mvp/` 由并行轨道实施，本步零改动。

### 1. 契约层（`app/src/lib/api/`）

| 文件 | 内容 |
|---|---|
| `schema.ts` | canonical 类型 UI 单一来源（00-api-contract.md §0）：12 个 canonical 类型（RuntimeStatus 分项健康 / IngressMode 四模式 / Agent.ingressSources / LaunchSession / 五策略 / 有序 Rule / Endpoint / BypassRule / Provider(keyStored 布尔)/Model / RequestLog(trace+usage.quality) / Diagnostic/RecoveryEvent / RuntimeEvent envelope）+ PortsConfig（默认值镜像 00-port-map.md §1/§3，`DEFAULT_PORTS` 仅作不可达时的展示兜底）+ ProxySnapshot（system_proxy.py Snapshot.to_dict 同形）+ PolicyDecision/dry-run |
| `bridge.ts` | 18082 认证桥注入点（00-port-map.md §4）：宿主经 `window.__QIOQIO_BRIDGE__` 注入 `{controlPort, token, fetch?, eventStream?}`；token 只进内存、以 `Authorization: Bearer` 附加；支持 UDS/Tauri command 自定义传输；无桥时裸 fetch（daemon 侧按契约只放行 GET /api/health）。UI 仍不直连 18082 的最终收敛在 Tauri 装配步 |
| `client.ts` | 统一 typed client：`ApiError{kind: network/timeout/http/contract/aborted/invalid_response, status, code, detail}`；超时（默认 10s，AbortController）；取消（外部 signal）；重试仅幂等 GET（网络/超时/502/503/504，≤2 次退避）；契约版本校验（显式 ≠1 拒绝）；409 原样透出 `{error, detail}`。覆盖契约 §3.1–§3.13 全部端点（含 onboarding/gateway test-request） |
| `sse.ts` | `RuntimeEventChannel`：fetch 流解析 SSE（EventSource 无法带鉴权头），`event: runtime` 帧 → `RuntimeEvent`；心跳 45s 超时断流重连；`Last-Event-ID` 续传；1s→15s 抖动退避；在线/离线感知 |
| `adapters.ts` | canonical → 原型 view-model 兼容映射（见 §4） |

### 2. 数据流（`app/src/store/`）

- `serverSync.ts`（新增）：REST 拉取 + SSE 失效重取。`refreshAll()` 并行拉 status/discovery/unknown/rules/providers/models/endpoints/bypass/requests/events/launch/settings；`connectRuntime()` 把 RuntimeEvent 按类型精准失效（request.* → requests；agent.seen → discovery；launch.updated → launch+discovery；proxy.* → status+events；health.changed → status+providers；recovery.phase → status+events），250ms 批合并；SSE 断线退化为 8s 轻轮询 + 60s 全量；`pausedAt` 时冻结 requests 刷新（页面「暂停实时」）。「已保存→已验证」闭环由 `request.completed` 事件 payload（requestId/ruleId/ruleName/agentId）兑现 commit，payload 缺失时保守放弃，不伪造验证。
- `useQio.ts`（重写）：单一 store 分两层——serverState 缓存（agents/rules/requests/settings/runtime/ingress/launchSessions/checks/派生 gateway+proxy 等）只由 serverSync 与 API 动作回包写入；uiState（page/selection/inspector/filters/paused/toasts/drawer/tabs/commits/recentModels）为纯 UI 暂态。原 `tick()` 删除；所有业务动作改走 typed API（下表）；生产 `scenario` 恒 `"normal"`。`agentRuleId/agentStrategy/actionLabel` 等纯展示 helper 保留。
- `selectors.ts`：三状态胶囊改由 RuntimeStatus 分项派生——gateway→`runtime.gateway`+`ports.gateway`、proxy→`runtime.systemProxy`、network→`runtime.upstream`/`runtime.internet` 分开判定；`hasIncident` 覆盖外部修改/Internet 不可达。

### 3. 动作 → API 映射（生产分支；Demo 分支见 §5）

| 动作 | API | 备注 |
|---|---|---|
| setAgentStrategy | PATCH /api/applications/{id} `{strategy}` | inherit 合法 canonical 值；成功后 refreshRules+refreshDiscovery；Toast 撤销走真实 re-PATCH |
| togglePin / setHidden / updateAgent(改名) | PATCH /api/applications/{id} `{pinned\|hiddenFromDock\|name}` | ⚠契约外追加字段（§3.3 只定义 `{strategy}`），已在 client 注释标注待后端确认 |
| addAgent / removeAgent | 无契约端点 | 如实 Toast「后端暂不支持」，不伪装成功（契约 §3.3 缺口） |
| createAgentFromUnknown / ignoreUnknown | POST /api/agents/unknown/{id}/convert\|ignore | |
| setTakeover(true/false) | POST /api/takeover / POST /api/proxy/restore | |
| restoreProxy / retakeProxy | POST /api/proxy/restore / retake | |
| resolveConflict | POST /api/proxy/conflict/resolve | |
| updateRule/saveRule/deleteRule/moveRule/reorderRule/setDefaultAction | PATCH·POST·DELETE /api/rules*，顺序写走 POST /api/rules/reorder | 写后 refreshRules；`inherit` 语义（删 Agent 规则）经 PATCH `{strategy:{kind:"inherit"}}` |
| updateSettings | PATCH /api/settings；**legacy `port` → PATCH /api/config ports.frontend**（409 冲突如实报错并提示 7890 属 Clash 上游）；**legacy `accessMode` → PATCH /api/ingress/system_proxy** | 兼容拦截见 §4 |
| setIngressMode（新增动作）/ setPorts（新增动作） | PATCH /api/ingress/{mode} / PATCH /api/config ports | network_extension 只读（ARCH §3） |
| Provider CRUD / testProvider / updateModel / setHosts | POST·PATCH·DELETE /api/providers*、POST /api/providers/{id}/test、PATCH /api/models/catalog、PUT /api/endpoints、PUT /api/bypass | Key 输入后的 `PUT /api/providers/{id}/key` 端点在 client 已备，页面接入步接线 |
| runChecks | POST /api/diagnostics/checks | 真实结果映射 CheckItem；随后 refreshStatus+refreshEvents |
| openRequest | GET /api/requests/{id} | 抽屉详情真实 trace/usage |
| setWindow("quit") | POST /api/shutdown | |
| finishOnboarding | POST /api/takeover | Onboarding 步骤真实化属下一步 |

### 4. 页面兼容适配层（本步不改页面，页面保持可编译）

- `data/types.ts`：view-model 类型保留；标 ⚠deprecated 的 `Agent.access`、`Agent.weight`、`Settings.accessMode`、`Settings.port` 由 adapters 派生；新增 canonical 透传字段（`stableKey/ingressSources/strategyOverride`、RequestLog 的 `usage/requestModified/launchSessionId/method/endpointId`、Settings 的 `ports/ingress`）。**7890 默认值全仓删除**（原 `DEFAULT_SETTINGS.port=7890` 所在 mock.ts 不再被生产路径 import；deprecated `port` 由 `ports.frontend`(18080) 派生）。
- adapters 派生规则：`access="system-proxy"` ⇐ ingressSources 含 system_proxy；`"env-proxy"` ⇐ 含 cli_wrapper/console_launch；空 ingressSources → `agentAccess` 返回 `none`（页面显示「未接入」）。`attribution high/medium/unknown` ⇐ authoritative/best_effort/unknown。RequestLog 的 `app/processLabel/endpoint/action/final/latency/…` 由 canonical `agentId/agentLabel/host/strategy/status` 等映射；数值无数据填 0/空数组，不编造样本（`Provider.latency=[]`）。
- Endpoint/Bypass：canonical Endpoint/BypassRule ⇄ UI `HostEntry` 双向转换（PUT 时基于 canonical 快照无损重建，global host 与 app 规则不丢失）。
- `lib/routing.ts`：`agentAccess/bypassAvailability` 改按 ingressSources 判定（无 canonical 数据回退旧字段）；`resolveRoute`（前端第二套规则引擎）标注**仅 Demo**，生产规则评估一律 `POST /api/rules/dry-run`（client 已备，页面接入步接线）；`defaultRule` 空规则时回退 `keep` 兜底规则（防冷启动崩溃，默认策略=keep 符合 ARCH §9）。

### 5. Demo / 模拟器隔离（08_STAGE_7 B）

- `lib/demo/demoMode.ts`：`DEMO_MODE = import.meta.env.VITE_DEMO_MODE === "1"`（构建期常量）+ `DemoImpl` 插槽。
- `lib/demo/demoRuntime.ts`（仅 demo 动态 import）：mock.ts 种子、simulator.ts 定时请求、假 takeover/检查/provider 测试/场景切换全部集中于此；生产 store 分支零引用。演示接管展示用真实 Frontend 默认端口 18080，**7890 不再以任何形式出现**。
- App.tsx 装配：`DEMO_MODE` 才 `import("@/lib/demo/demoRuntime")` 并启动 1s 模拟 tick + 琥珀横幅；生产改为 `connectRuntime()`（SSE+REST）+ 1s UI 时钟（仅驱动相对时间渲染）。生产连接未建立时显示真实状态条「后台服务未运行或不可达/正在重连（不显示模拟数据）」+ 重试按钮。DesignNotes（原型演示入口）生产重定向回首页；Sidebar 的演示调试菜单（组件文件不在本步范围）动作在生产为如实 no-op Toast。
- 实测（本机 dev server 5173 + `VITE_DEMO_MODE=1` build preview 4173）：生产模式无模拟数据、连接条真实反映 SSE 断线；demo 模式横幅+模拟器正常。

### 6. localStorage 收敛（00-ui-migration-map.md §2.4）

- persist key `qioqio-prototype-v1`（持久化 rules/settings/models/endpoints/bypass/agentPrefs/customAgents）废弃；`cleanupLegacyPersist()` 在启动时清除历史残留（实测：手工种植该 key 后刷新即被移除）。
- 新 key `qioqio-ui-v2` 的 `partialize` 仅 `{page, agentsTab, trafficTab, onboarded}`（实测存储内容一致）。Provider Key/代理快照/规则等权威数据不入浏览器存储（本就只由 daemon 持有）。

### 7. 已验证 / 未验证

已执行（本步实际运行）：

1. `pnpm -C app exec tsc --noEmit` → 通过（exit 0，含 pages/onboarding 全量编译）。
2. `pnpm -C app exec vite build`（生产，无 VITE_DEMO_MODE）→ exit 0；`grep -c "seedRequests|makeRequest|simulator|seedAgents|seedRules|seedUnknown|NEW_AGENT_TEMPLATE|conflictProxy|demoRuntime|startDemo|takeoverProxy" dist/assets/*.js` → **0 命中**。
3. `VITE_DEMO_MODE=1 vite build` → exit 0，产出独立 demoRuntime chunk。
4. 运行时烟测（隔离 mock daemon on 127.0.0.1:18082 + dev server）：页面渲染 canonical 数据（Dock 3 Agent、策略标签、Inspector 显示 ingressSources 派生接入方式与 attribution）；`setAgentStrategy` 实际发出 `PATCH /api/applications/app-1`（daemon 侧 200）并触发 rules/discovery 重取；SSE 不可达时连接条如实显示并可重试；localStorage 新旧 key 行为符合 §6。
5. 生产 bundle 符号复查（routing 修复后重建）→ 0 命中。

未验证 / 留给后续（下一步页面接入 + 后端就绪后）：

- 未对拍真实 Rust daemon（本步无可用后端 listener；mock daemon 为隔离测试替身，CORS 放开头仅供纯浏览器开发，Tauri 环境应走桥）。
- SSE 增量事件仅验证「断线→重连→轮询兜底」路径；`Last-Event-ID` 续传、事件精准失效、commit 验证闭环需真实 daemon 事件流。
- 契约测试（TS schema ↔ Rust api.rs 逐字段对拍、dry-run 三方一致）属阶段 7 验收，未在本步执行。
- UI 八页的逐页 API 接线、Onboarding 真实化、TanStack Table 增量更新、DesignNotes/Sidebar 生产隐藏的视觉清理，由下一步完成；本步页面仍读兼容字段。
- `addAgent/removeAgent`、`pinned/hiddenFromDock/name` PATCH 字段、`PUT /api/providers/{id}/key` 等待契约/后端确认。

### 8. 本步改动文件

- 新增：`app/src/lib/api/{schema,bridge,client,sse,adapters}.ts`、`app/src/lib/demo/{demoMode,demoRuntime}.ts`、`app/src/store/serverSync.ts`
- 重写：`app/src/store/useQio.ts`、`app/src/store/selectors.ts`、`app/src/data/types.ts`、`app/src/App.tsx`
- 修改：`app/src/lib/routing.ts`（ingress 判定 + resolveRoute 标注 demo-only + defaultRule 兜底）
- 未动：`app/src/pages/*`、`app/src/onboarding/*`、`app/src/components/*`、`app/src/data/mock.ts`、`app/src/lib/simulator.ts`（后两者仅被 demoRuntime 引用）、后端全部文件

---

---

## 第二步：UI 页面接入（八页 + 7 步 Onboarding 全部接真实 API）

> 范围：`app/src/pages/*`、`app/src/onboarding/Onboarding.tsx`、`app/src/components/{shell,agents,requests}/*`
> 以及页面所需的最小 lib/store 改动（见 §2）。后端 `macos-agent-router-mvp/` 零改动。
> 验证方式：`tsc --noEmit`、生产/demo 双构建 + bundle 符号检查、隔离 mock daemon（127.0.0.1:18082 测试替身，非真实后端）+ 浏览器全页烟测。

### 1. 每页面 → API 接线结果

| 页面 | 已接入（实测发出过的请求） | 说明 |
|---|---|---|
| 控制中心 Home | GET /api/status·/discovery·/requests；SSE /api/events；PATCH /api/applications/{id} `{strategy}`（Dock/Inspector/右键菜单同一入口）；「已保存→已验证」等待真实 request.completed 事件 payload 兑现，缺失则保守显示「等待下一个请求验证」，不伪造验证 | 三胶囊数据源改为 RuntimeStatus 分项（gateway/frontend/systemProxy/upstream/internet 各自独立）；Agent Dock 空/断连态如实显示「后台服务未连接，尚未加载已发现的 Agent」；最近请求「今日 N 次（已拉取 M 条）」为真实统计 |
| 请求记录 Traffic | GET /api/requests?limit=200&agentId&status&modifiedOnly&q（实测发出 `modifiedOnly=true` 与裸查询）；游标分页 nextSinceId +「加载更多」；GET /api/requests/{id}（抽屉详情）；GET /api/usage?from&to&groupBy=agent | 应用/状态/仅改写/搜索为服务端过滤（模型/Provider 为结果集内二级过滤，页面如实标注）；usage 总量以后端聚合为准并标注来源，直方图与 Agent×模型表基于已拉取的真实请求日志本地汇总（页面注明）；失败时如实降级并提示 |
| RequestDrawer | （随 /api/requests/{id}） | passthrough/tunnel 请求以「连接元数据 · 未解密」独立版块呈现（主机/方法/字节/时长/出口状态），不显示模型与 Token；LLM 请求版块显示 usage.quality（上游上报 vs 估算 usage.quality=estimated 均标注）与 request_modified；TLS 行不再宣称「TLS 1.3 / 有效期」，重试行不再编造次数 |
| 路由规则 Routing | POST /api/rules/dry-run（实测 `{"host":"api.anthropic.com","port":443,"ingressMode":"system_proxy"}`）；POST/PATCH/DELETE /api/rules*；POST /api/rules/reorder | 前端第二套规则引擎 resolveRoute 从生产路径删除（仅 demoRuntime 保留，bundle 检查 0 命中）；模拟匹配改为调后端唯一 PolicyEvaluator，展示 decision/strategy/phase/endpointId/reason/逐条 trace；默认规则行无后端数据时回退 keep 兜底（ARCH §9） |
| 模型与上游 Providers | POST /api/providers；PUT /api/providers/{id}/key（实测写入，keyStored 只读展示不回显）；DELETE /api/providers/{id}/key；POST /api/providers/{id}/test（实测「连接成功 · 480 ms」）；DELETE /api/providers/{id}；PATCH /api/models/catalog | 新建 Provider 不再预填 p50/延迟序列/health 假样本（health=unknown、latency=[]、p50=0 显示「未测试/—」）；延迟序列空时显示「暂无延迟序列（后端未上报）」；Key 输入提交后立即从 UI 内存丢弃 |
| Agent 与接入 Agents | GET /api/discovery·/agents/unknown；POST /api/agents/unknown/{id}/convert·ignore；GET/PATCH /api/ingress/{mode}（实测 PATCH console_launch）；GET /api/launch；POST /api/launch；POST /api/launch/{id}/stop（实测）；PATCH /api/applications/{id} pinned/hiddenFromDock/name | 「重新扫描」改为真实 refreshDiscovery+refreshUnknown（不再编造「214 个应用」结果）；接入列按 ingressSources 多源显示（系统代理/Shell 集成/控制台启动，可并存）；新增「接入方式（可并存）」四开关卡片（network_extension 只读）与「Console Launch」卡片（动态池端口显示、启动/停止） |
| 网络诊断 Diagnostics | POST /api/diagnostics/checks（实测）；GET /api/diagnostics/events；GET /api/proxy/current·backup；POST /api/proxy/restore·retake·conflict/resolve | 删除假 PID 5012、假「3 个网络服务」、假「Wi‑Fi → 127.0.0.1:7897」、「有效期至 2027-03」；pid/服务数/冲突服务名改读 RuntimeStatus 与真实快照；「Internet 可达」单列一行（与上游健康、配置恢复分开，ARCH §8）；快照缺失时如实显示不可用并给指引；检查为后端真实执行，断连时禁用 |
| 设置 Settings | PATCH /api/settings；PATCH /api/config（ports 分项，mitm/control 只读展示）；PATCH /api/ingress/{mode} | `accessMode` 单选删除 → 四接入方式独立开关；单一「监听端口」表单删除 → PortsConfig 分项编辑（frontend/gateway/socks/launchPool/upstream 可编辑，mitm=18081/control=18082 只读展示，监听地址固定 127.0.0.1）；upstream 单独一栏并注明「7890 属 Clash 上游，不是 QioQio 监听端口」 |
| Onboarding（7 步） | POST /api/onboarding/env-check（实测）；GET /api/daemon/health（实测）；POST /api/onboarding/backup（实测）；POST /api/onboarding/provider（实测）；POST /api/gateway/test-request（实测「首 Token 512 ms」）；finish → POST /api/takeover | 每步动画由真实检查结果驱动（无 setTimeout 假进度）；步骤 1 展示五个服务端口分项（HTTP Frontend/SOCKS/MITM/Gateway/Control，无 7890 端口选择器）；步骤 2 接入方式为多选 toggles（PATCH 实时生效，network_extension 只读）；步骤 3「快照已保存」仅在 backup 200 后显示真实 snapshotPath；步骤 4 Key 随 POST 交后端写 Keychain 后立即丢弃；步骤 6 摘要全部真实（启用中的接入方式/端口/备份路径/Provider/daemon 发现的 Agent 数）；完成提示「所有 Agent 默认保持原模型（keep）」 |

Shell 组件：IncidentBanner 冲突详情改为真实 current/backup 差异（无快照时退回服务名列表），并新增「最新 error 级诊断事件」兜底；GatewayStatus 详情读 RuntimeStatus 分项（frontend 与 gateway 分开、真实 PID/端口/备份时间）；TakeoverSwitch 语义改为「系统代理指向 QioQio」（CLI-only 时 Gateway 可在运行），断连时禁用并提示；RecentRequests/AgentDock 空态区分「未连接 / Gateway 未运行 / 无请求」；Sidebar 生产构建隐藏「设计说明/原型演示」入口（仅 VITE_DEMO_MODE=1 显示）。

### 2. 本步最小 lib/store 改动（页面所需）

- `store/useQio.ts`：新增 `requestsVersion`（serverSync 拉取成功自增，供请求记录页感知后台更新）；新增动作 `setProviderKey`/`removeProviderKey`（PUT/DELETE key）、`removeProvider`（DELETE）、`launchStart`/`launchStop`（Console Launch）；`openRequest` 详情合并改经 `requestFromCanonical`（原先直接 spread canonical 会覆盖 view-model 字段）。全部动作保留 demoImpl 分支。
- `store/serverSync.ts`：`refreshRequests` 自增 requestsVersion；`refreshAll` 补上 `refreshIngress()`（基建步遗漏，导致接入开关卡片空数据）。
- `lib/api/bridge.ts`：修复 SSE 通道两个实质缺陷——(1) `buildRequest` 对绝对 URL 再拼 origin 导致 `/http://127.0.0.1:18082/api/events` 双重前缀，SSE 永远 404；(2) SSE fetch 带 `Cache-Control`（非 CORS safelisted）触发 preflight，daemon 未放行该头时 SSE 连不上。修复后 SSE 正常建立（生产路径必须项）。
- `lib/routing.ts`：新增 `agentIngressText()`（ingressSources 多源展示）；`resolveRoute` 保持 demo-only。
- `components/shell/Sidebar.tsx`、`MacMenuBar.tsx`：footer 端口改 `ports.frontend`/分项显示（不再出现单一模糊 `settings.port`）。

### 3. 已执行验证（本步实际运行）

1. `pnpm -C app exec tsc --noEmit` → exit 0。
2. `pnpm -C app exec vite build`（生产，无 VITE_DEMO_MODE）→ exit 0；`grep -c "seedRequests|seedAgents|seedRules|seedUnknown|NEW_AGENT_TEMPLATE|conflictProxy|demoRuntime|startDemo|takeoverProxy|ORIGINAL_PROXY|resolveRoute|seedEvents|DEFAULT_SETTINGS"` → **0 命中**；假数据标记（PID 5012/检查了 214/+1180/有效期至 2027）→ 0 命中；7890 仅存在于两处说明文案（Clash 上游提示），非端口配置。
3. `VITE_DEMO_MODE=1 vite build` → exit 0，demo chunk 正常产出。
4. 运行时烟测（隔离 mock daemon 测试替身 on 127.0.0.1:18082，CORS 仅供纯浏览器开发 + vite dev server，结束后已停止）：
   - 首页：Dock 渲染 daemon 真实发现的 2 个 Agent、策略标签来自真实规则；Inspector 显示 PID/归因/ingressSources；切换「指定模型」实际发出 `PATCH /api/applications/app-aaa {"strategy":{"kind":"route",...}}`，规则与发现重取，CommitLine「已保存 · 对新请求生效 · 等待下一个请求验证」。
   - SSE：修复 bridge 双重前缀后 `/api/events` 正常建立，重连横幅消失，接管开关恢复可用。
   - 请求记录：服务端查询（含 modifiedOnly=true 实测）、游标加载入口、用量页实测 `GET /api/usage?from&to&groupBy=agent` 并标注「后端 /api/usage 聚合」。
   - 路由规则：`POST /api/rules/dry-run` 实测，抽屉内显示 decision/phase/trace。
   - Providers：`PUT /api/providers/anthropic/key` 实测；连通性测试实测；列表空态与「未测试」如实显示。
   - Agent 与接入：`POST /api/launch`、`POST /api/launch/{id}/stop`、`PATCH /api/ingress/console_launch` 实测；四开关 + network_extension 只读。
   - 网络诊断：`POST /api/diagnostics/checks` 实测；无假 PID/假冲突文案；Internet 可达独立行。
   - Onboarding：env-check/daemon health/backup/provider/test-request 五个端点实测；「快照已保存到 ~/Library/.../proxy-snapshot.json」为 backup 200 后的真实路径；摘要页数据全真实；完成提示默认 keep。

### 4. 未验证 / 留给验收（如实声明）

- **未对拍真实 Rust daemon**（本轮无可用产品后端 listener）：全部运行时验证基于隔离 mock daemon 测试替身（契约形状按 00-api-contract.md §3 造）；真实后端就绪后需按 §1 表逐页复验，特别是 usage 聚合形状、requests 游标、SSE 事件 payload（request.completed 兑现「已验证」闭环依赖 payload 字段）。
- **对话框关闭动画在本测试浏览器中不卸载 DOM**（Base UI v1.9：关闭后元素保留 data-closed 且可见）。该行为在未改动的 Routing 抽屉（Drawer 组件）上同样复现，且 Onboarding 的 Dialog 装配与 git HEAD 逐字一致——判定为原型既有/环境相关行为，非本步回归；状态机本身正确（onboarded 持久化、重开逻辑、规则编辑器状态均正常）。需在 Tauri WebView 中人工确认视觉卸载。
- TanStack Table 的按 ID 增量更新未做（请求记录页为游标整页刷新 + 行级 key；全表重渲染优化属性能项）。
- `PATCH /api/applications/{id}` 的 `pinned/hiddenFromDock/name` 扩展字段、`PUT /api/providers/{id}/key` 的真实 Keychain 写入、`addAgent/removeAgent` 契约缺口，沿用第一步声明，待后端确认。
- 契约对拍测试（TS schema ↔ Rust api.rs）、SSE 断线续传（Last-Event-ID）、外部修改事件必达：属阶段 7 验收测试，未在本步执行。

---

---

## 第三步：前后端集成联调（本轮，StageOutcome 汇报步）

> 范围：后端 `macos-agent-router-mvp/`（补齐 UI 所需端点 + 事件管线）与 UI 侧两处类型修正。
> 验证方式：隔离配置真实启动 MVP daemon（loopback、token、绝不 takeover、不碰用户进程），
> 按 `app/src/lib/api/client.ts` 的每个方法对拍实际响应（方法/路径/字段名/类型/契约版本），
> 并对 SSE 事件通道做端到端验证。**双门禁（后端完整套件 + UI 构建）由外部脚本统一复验**，
> 本步只运行针对性测试。

### 1. 后端本轮新增（`router/stage7.py` 新模块 + `router/control.py` 接线）

UI typed client（第一步已交付）所定义、但 MVP daemon 缺失的端点，本轮全部补齐：

| 端点 | 实现 | 说明 |
|---|---|---|
| `GET /api/events`（SSE，§3.12） | `RuntimeEventBus`：单调 `evt-<n>` 环形缓冲 + 订阅队列；`event: runtime` 帧、`id:` 续传、`retry: 3000`、15s `: ping` 心跳、`?types=` 过滤；token 门禁复用 `_gate` | UI `RuntimeEventChannel`（sse.ts）逐字段对拍通过（含 Last-Event-ID 重放与心跳） |
| `GET /api/requests`、`GET /api/requests/{id}`（§3.9） | `GatewayLogWatcher` 尾随 mock gateway 的 metadata-only JSONL（`gateway/store.py` ALLOWED_KEYS 保证无正文/凭证）→ canonical RequestLog（ts 为 unix ms；usage.quality 原样透出 estimated/upstream） | limit/sinceId/agentId/endpointId/status/modifiedOnly/q 全部服务端执行；id 幂等去重（重启不重放旧请求） |
| `GET /api/usage`（§3.9） | `RequestStore.usage()` 服务端聚合 from/to/groupBy=agent\|endpoint\|provider\|model → buckets | **无 price 表 → 不输出 costEstimate**（不编造成本） |
| `GET /api/diagnostics/events`（§3.10） | `DiagnosticStore` 环形缓冲；来源：真实 gateway 错误记录、网络状态迁移、恢复日志阶段迁移、启动时 journal 现状 | limit/level 过滤 |
| `POST /api/diagnostics/checks`（§3.10） | 复用 `supervisor.doctor()` 真实探测（端口占用/依赖/journal/系统代理可读/upstream/internet），映射 `{id,ok,level,title,detail}` | checks 子集参数支持 |
| `GET/PATCH /api/settings`（§3.11） | `SettingsStore`：`app_support/settings.json`（0600 atomic）；`launchAtLogin` 写 config.json；ports 反映 daemon **运行时实际端口**（CLI 覆盖 config 时如实显示） | 枚举校验（closeBehavior/appearance），未知字段 400 |
| `GET /api/ingress`、`PATCH /api/ingress/{mode}`（§3.2/§1.2） | intent 持久化 + active 真实判定：system_proxy=runtime phase、cli_wrapper=shim 实际安装（shim_status）、console_launch=活动会话、network_extension 恒只读（PATCH → 409 not_available） | system_proxy enabled=true 走真实 takeover 事务（本轮**从未调用**，见 §5 NOT TESTED） |
| `GET/PATCH /api/models/catalog`（§3.8） | 首次从 allowed_models 诚实初始化（label=id、context=""、不编造）；PATCH 同步写回 allowed_models（gateway 路由同源） | |
| `POST /api/onboarding/env-check`（§3.13） | macOS 版本/networksetup 可用性/当前代理（helper 未建时诚实报错不阻塞）/五端口实时冲突 | |
| `GET /api/daemon/health`（§3.13） | runtime_status + 五服务端口实时 `conflicts`（additive） | |
| `POST /api/onboarding/backup`（§3.13） | 真实 `manager.snapshot()` → Recovery Journal → 立即置 `restored` 终态（backup 语义，绝不触发 restore 写回）；helper 未建 → 503 helper_not_built | 两条路径均实测（§3） |
| `POST /api/onboarding/provider`（§3.13） | providers.upsert + 可选 key 直入 KeyStore（不落盘/不回显）→ 201 provider 视图（keyStored=true 实测） | |
| `POST /api/gateway/test-request`（§3.13） | 真实探测**本地 mock gateway** `/v1/chat/completions`（loopback，绝不触碰真实 Provider），返回 `{ok,ttftMs,marker}` | 实测 ok=true |
| `GET /api/bypass`、`PUT /api/bypass`（§3.6） | `BypassPolicy.bypass_snapshot()`（确定性 id）/ `set_bypass_config()`（enabled=false 行删除语义；apps 走 overrides 层 canonical→legacy 映射） | POST/PATCH/DELETE /api/bypass/{id} 未实现（UI 页面未用，见 §5） |
| `GET /api/applications/{id}`（§3.3） | discovery.get 包装 | |

### 2. 漂移修复（端点已存在但形状不符，逐项）

| 漂移 | 修复方向 | 位置 |
|---|---|---|
| `/api/status` 把 canonical RuntimeStatus 嵌在 `runtime` 键下，UI/契约 §3.1 要求顶层；且 legacy 顶层 `upstream`（字符串）与 canonical `upstream`（对象）同名冲突 | 后端：canonical 字段提升到顶层（gateway/frontend/socks/mitm/systemProxy/internet/watchdog/phase），legacy 字符串保留为 `upstreamUrl`，legacy 键 state/children/health/network/journal 全保留 | `router/control.py` `_handle_get` |
| `/api/rules` 规则缺 `hits24h`（UI Rule 必需） | 后端：`hits24h: 0`（MVP 无命中计数器，诚实 0） | `router/policy.py` `RoutingRule.to_dict` + control.py default 规则 |
| `POST /api/rules/reorder` 不接受 UI 发来的含 `default` 的全序（400） | 后端：丢弃合成 id `default` 再 reorder（default 恒最后，§3.7） | `router/control.py` |
| `GET /api/endpoints` 缺 `version`、endpoint 缺 `custom`（§1.7/§3.5） | 后端：snapshot 加 `version:1` + `custom`（builtin id 集合判定） | `router/endpoints.py` `snapshot()` |
| `POST /api/launch` 响应缺 `descendants`（§1.4） | 后端：创建时补 `[]`（monitor 持续更新） | `router/launch.py` |
| `GET /api/recovery` 缺 `events`（UI RecoverySnapshot） | 后端：从 journal 现状生成单条真实 phase 事件（additive） | `router/control.py` |
| `POST /api/takeover` dryRun 响应缺 `conflicts`/`preview`（UI TakeoverResult） | 后端：实时端口冲突检测 + 应用预览（additive，不改变原 `services`） | `router/control.py` `_takeover` |
| `POST /api/providers/{id}/test` 返回 `checkedAt` 为浮点秒、失败时 `latencyMs:null`（UI 类型为 ISO 字符串/可选） | 后端：ISO 字符串；失败时省略 latencyMs | `router/control.py` |
| `/api/config` 顶层 `upstream` 为字符串且缺 `ingress`（UI AppConfig） | 后端：`upstream:{url}` + `upstreamUrl` legacy + `ingress` 视图 | `router/control.py` `_config_payload` |
| UI `LegacyHealth.checked_at: string` 与 legacy 端点实际浮点秒不符 | 前端：类型改 `number`（legacy 端点形状不动） | `app/src/lib/api/schema.ts` |

### 3. 契约对拍结果（隔离 daemon 实测）

启动方式（全程隔离，绝不触碰系统代理/用户进程）：

```
AGENT_ROUTER_RUNTIME=/tmp/qioqio-stage7/runtime \
QIOQIO_APP_SUPPORT=/tmp/qioqio-stage7/appsupport \
AGENT_ROUTER_CONFIG_DIR=/tmp/qioqio-stage7/config \
.venv/bin/python -m router.control serve \
  --proxy-port 28080 --mitm-port 28081 --gateway-port 28787 \
  --control-port 28082 --socks-port 28883 \
  --no-takeover --no-startup-probe --upstream none
```

- **`GET /api/health` 匿名放行、其余全部 401**（无 token 实测）；`lsof` 确认 28080/28081/28082/28787 全部只绑 127.0.0.1。
- 对拍脚本逐方法镜像 `app/src/lib/api/client.ts`（方法/路径/查询/请求体），断言 `schema.ts` 字段名/类型/`contractVersion:1`/`X-QioQio-Contract:1`：**255/255 PASS**（含 provider key 204、settings 400 负例、ingress network_extension 409、onboarding backup 两条路径、usage 聚合、shutdown 202 → 进程退出）。
- 覆盖端点：§3.1 health/status/config/PATCH config；§3.2 ingress×3/takeover(dryRun 未执行正式，见 §5)；§3.3 discovery/applications/{id}/agents/unknown 依赖端点（convert/ignore 端点为既有实现，已有 test_stage6 用例）；§3.4 launch 全生命周期（running→exited 实测、stop 实测）；§3.5 endpoints；§3.6 bypass GET/PUT；§3.7 rules CRUD+reorder+dry-run；§3.8 providers CRUD+key 204+test+catalog；§3.9 requests/requests/{id}/usage；§3.10 checks/events/recovery；§3.11 settings GET/PATCH(+400 负例)；§3.13 env-check/daemon health/backup(503 与 200 两路径)/provider/gateway test-request。
- mock 流量：直接 POST 本地 mock gateway `/v1/chat/completions`（X-Mock-* 头），**零真实 Provider/外部上游调用**（upstream=none）。

### 4. 事件通道端到端验证（§D/§E，5 类事件全覆盖）

**SSE 实流验证：49/49 PASS**（对隔离 daemon 真实 SSE 连接，raw socket 按sse.ts 解析规则逐帧校验）：

| 事件类型 | 触发方式（全部真实可观测） | 验证点 |
|---|---|---|
| `launch.updated`（agent launched/exited） | `POST /api/launch` 启动 `/bin/sleep 4`，真实 monitor 记录 `session.launched`/`session.exited` → `_on_launch_event` 映射（原类型保留在 `payload.launchEvent`） | running 与 exited 两次事件均到达；envelope §1.12 全字段（id/at/source=launch/observation=observed/scope=session/launchSessionId） |
| `request.completed` | mock 流量经 mock gateway 落盘 → `GatewayLogWatcher` 尾随 JSONL | payload requestId/ruleId/status/model/provider；metadata-only 断言（无 prompt 正文/凭证）；evidence 指向 gateway 日志 |
| `route.selected` | 同上（记录含 `selected_rule_id` 时发布） | payload ruleId/strategy/decision |
| `agent.seen` | 经 **frontend 数据平面**代理一条 loopback 请求到本地测试服务器（curl -x 127.0.0.1:28080 → 127.0.0.1:28999），真实 `discovery.observe`（socket_attribution/best_effort）落盘 → watcher 发布 | agentId=`app-` 前缀；source=control |
| `health.changed` / `proxy.external_change` / `recovery.phase` | 无法在隔离环境安全地真实触发（需真实 takeover 或真实网络迁移）→ `tests/test_stage7_events.py` 进程内 harness：`HealthWatcher` + 真实 bus/journal 文件迁移（外部修改检测输入），`check_network` 探针替换为状态序列（真实探针每次 `/api/status` 都在执行，见 contract sweep internet 字段） | 状态迁移事件 + `proxy.external_change` 必达 + DiagnosticStore incident；16/16 PASS |

通道行为：`Last-Event-ID` 断线重放（严格只补新事件）、`?types=` 过滤（其它类型零泄漏）、15s 心跳（`sse.ts` 45s 看门狗阈值内）、`retry: 3000`。UI 侧 `serverSync.connectRuntime()` 的事件→精准失效映射（serverSync.ts:213-244）按本轮实测的事件类型逐项对上：request.* → requests 刷新+commit 兑现；launch.updated → launch+discovery；agent.seen → discovery；proxy.* → status+events；health.changed → status+providers；recovery.phase → status+events。

### 5. UI 无 mock fallback 复核（生产/Demo 隔离）

- 生产 store 初始态全部空数组 + `connection:"connecting"`，无任何 seed（`useQio.ts:236-289` 逐行读）。
- `localStorage` partialize 仅 `{page,agentsTab,trafficTab,onboarded}`（useQio.ts:992-999）；业务实体不入浏览器存储。
- mock.ts/simulator.ts 仅被 `lib/demo/demoRuntime.ts` import（全仓 grep 0 处生产引用）。
- 生产构建 `vite build`：单 chunk 793kB，`grep seedRequests/makeRequest/demoRuntime/VITE_DEMO_MODE/DEFAULT_SETTINGS/seedAgents/takeoverProxy/conflictProxy` → **全部 0 命中**；无 demo chunk 产出（动态 import 被静态消除）。
- 阳性对照：`VITE_DEMO_MODE=1 vite build` → demoRuntime chunk 正常出现（门限两个方向都工作）；随后已重建生产构建复原 dist。
- 所有 store 动作生产分支直接走 `api.*`（useQio.ts 全量读过）；`demoImpl()` 在 DEMO_MODE=false 恒 null；刷新失败由 `swallow()` 记 warn 并保持空态/离线条，绝不回填假数据（serverSync.ts:35-45）。

### 6. 安全与隔离声明

- 本轮 daemon 全部：loopback 绑定（lsof 实测）、capability token 门禁（匿名 401 实测）、`--no-takeover`（services-only）、`--upstream none`、隔离 runtime/config/app-support 目录（/tmp/qioqio-stage7，已清理）。**未执行任何真实 takeover/restore/retake/conflict 写回；未安装/信任/删除任何证书**（MITM CA 仅生成于隔离 runtime 目录，从未进入系统信任链）；测试进程（daemon/mock gateway/mitmdump/launch 的 sleep）全部已停止。
- 事故与恢复：首轮对拍因未设 `AGENT_ROUTER_CONFIG_DIR`，`PUT /api/bypass`/catalog PATCH 写到了仓库 `config/policy.json`/`config/models.json` 并新建 `config/providers.json`。经 git diff 比对确认这些文件本轮之前与 HEAD 一致后，已 `git checkout -- config/` + 删除 providers.json **完全复原**；此后所有运行强制 `AGENT_ROUTER_CONFIG_DIR` 隔离并复验 REPO-CLEAN。⚠️ 遗留风险（非本轮引入）：MVP 默认把可写配置放在仓库 `config/`（`config_dir()` 无 env 覆盖时），产品化（Rust daemon / config.json）需收敛，已在 §7 列出。

### 7. 未接入项 / NOT TESTED（如实清单 + 人工验收步骤）

| 项 | 状态 | 人工验收 |
|---|---|---|
| `PATCH /api/ingress/system_proxy {enabled:true}`（真实 takeover）与 `enabled:false`（真实 restore） | 端点已实现，**本轮禁止执行** | 在受控机器点设置页「系统代理」开关，验证网络可恢复；或运行既有 stage-5 冲突用例 |
| `POST /api/takeover {dryRun:false}` / `/api/proxy/restore` / `retake` / `conflict/resolve` 正式路径 | 同上（dryRun 的 conflicts/preview 形状已实现但未实测——需 scproxy helper） | 沿用 stage-5 验收流程 |
| Tauri 宿主桥注入（`window.__QIOQIO_BRIDGE__`） | **修复轮（UI-API-1）已实现**：`lib.rs::bridge_init_script()` 读 0600 token + config.json control 端口，`initialization_script` 页面脚本前注入；daemon 侧放行「跨站 Sec-Fetch-Site + 有效 token」。WebView 内对真实 daemon 的连通/SSE 复验仍属 #26/#27 人工项（本轮未实机起壳，不宣称 PASS） | 启动 daemon 后打开 Tauri 壳，确认 Agent/规则页有真实数据；随后按 §3 脚本复验 SSE |
| `POST/PATCH/DELETE /api/bypass/{id}` 单条 CRUD | 未实现（UI 页面仅用 GET/PUT 全量） | UI 需要单条编辑时补齐 |
| `addAgent/removeAgent` | 契约缺口（§3.3 无端点），UI 如实 Toast「后端暂不支持」 | 契约确认后补端点 |
| Request Drawer 完整 `trace` | gateway JSONL 不含逐条 evaluator trace（§3.9 说明「含完整 trace」为产品版要求），MVP 抽屉 trace 区为空（不伪造）；策略快照可见于 dry-run | 需要时让 gateway 把 trace 加入 ALLOWED_KEYS 记录 |
| `health.changed` / `proxy.external_change` 的**线上**触发 | 进程内 harness 已验（16/16）；线上需真实网络迁移或真实外部修改 | 拔网线/手动改系统代理后观察诊断页与横幅 |
| `GET /api/events` 的 `types` 参数与 UI 订阅的组合过滤 | 后端实现并实测过滤零泄漏；UI 当前订阅全量类型 | — |
| SSE 在 Tauri WebView 内的 behavior（EventSource vs fetch 流） | 本轮以 wire 协议对拍（sse.ts 解析规则逐条一致）；WebView 内运行待 Tauri 桥 | Tauri 装配后复验 |
| 双门禁（后端完整 pytest 套件 + `tsc && vite build`） | **由外部脚本统一复验**，本轮只跑了针对性子集（详见上方各节命令） | 外部复验结果为准 |

本轮针对性测试命令与结果（非全量套件）：
- `pytest tests/test_stage7_events.py tests/test_control.py tests/test_rules_api.py tests/test_launch_api.py tests/test_launch.py tests/test_endpoints_policy.py tests/test_adapter_capabilities.py tests/test_policy_evaluator.py tests/test_providers.py tests/test_session_entry.py tests/test_proxy_conflict_api.py tests/test_control_security.py tests/test_daemon_config.py -q` → 全部通过（16+61+93 项次，无失败）。
- `/tmp/qioqio-stage7/contract_check.py` → 255/255；`/tmp/qioqio-stage7/sse_e2e.py` → 49/49。
- `tsc --noEmit`（app）→ exit 0；`vite build`（生产/demo 双构建 + bundle 符号扫描）→ §5 结果。

### 8. 本步改动文件

后端（`macos-agent-router-mvp/`）：
- 新增 `router/stage7.py`（事件总线/请求目录/诊断环/设置存储/ingress 视图/模型目录/探测）、`tests/test_stage7_events.py`（16 用例）。
- 修改 `router/control.py`（新端点接线 + status 顶层化 + dryRun 冲突预览 + provider test 响应 + watcher 生命周期）、`router/policy.py`（hits24h + bypass 视图/写回）、`router/endpoints.py`（version/custom）、`router/launch.py`（descendants 初值）。

前端（`app/`）：
- `src/lib/api/schema.ts`（LegacyHealth.checked_at → number，对齐 legacy 端点实测形状）。

未动：页面/组件/桥接层（第二步已交付的接线全部复用）；gateway 数据面、frontend、discovery 逻辑零改动（仅只读消费）。
