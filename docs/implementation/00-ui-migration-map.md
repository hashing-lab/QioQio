# 00 — UI 迁移图（Stage 0）

原则（prompt D / ARCH §11）：**保留现有视觉与页面结构，不重做 UI**。八个页面 + 7 步 Onboarding + Agent Dock/Inspector/策略菜单/请求抽屉/状态胶囊/诊断恢复流程全部保留；变的是数据来源与少数数据模型字段。当前事实：八个页面数据 100% 来自 `useQio` mock store（「UI 审计」grep 证实 `app/src` 中 fetch/invoke/@tauri-apps/api 为 0 处），迁移即「mock → Daemon API」。

前置依赖：00-api-contract.md（端点与类型）、00-port-map.md §4（安全桥接）。UI 一律经 typed client（Tauri command 桥或 UDS/token 桥）访问，禁止直连 18082。

## 1. 每页面 → API 映射

| 页面/组件 | 现状（证据） | 目标 API（契约 §3 编号） | 迁移要点 |
|---|---|---|---|
| **控制中心 Home**（pages/Home.tsx + AgentDock/Inspector/GatewayStatus/RecentRequests） | `useQio()` 取 agents/rules/requests/gateway/proxy；`App.tsx:60-63` 每 1s tick 假实时、假「已验证」 | GET /api/status；GET /api/discovery；GET /api/requests?limit；SSE /api/events；PATCH /api/applications/{id}（Dock 快捷策略）；POST /api/rules/dry-run 语义由后端验证 | tick 删除，改 SSE 驱动；「已验证」徽标用真实 RequestLog.trace；三胶囊（gateway/proxy/network）改读 RuntimeStatus 分项 |
| **请求记录 Traffic**（pages/Traffic.tsx + requests/*） | seedRequests + tick 生成假请求；Usage 页内前端聚合 | GET /api/requests（分页/过滤/搜索/仅改写）；GET /api/requests/{id}（抽屉真实 trace/usage）；GET /api/usage（后端聚合） | TanStack Table 保留；usage 聚合移到后端；`usage.quality` 标记估算 |
| **路由规则 Routing**（pages/Routing.tsx） | seedRules；**前端第二套规则引擎** `lib/routing.ts:47-70` resolveRoute 模拟匹配 | GET/POST/PATCH/DELETE /api/rules；POST /api/rules/reorder；POST /api/rules/dry-run | 删除 `lib/routing.ts` 规则引擎（保留纯展示 helper）；首页快捷策略与规则页共用同一 /api/rules 数据（ARCH §6）；模拟匹配按钮改调 dry-run |
| **模型与上游 Providers**（pages/Providers.tsx） | PROVIDERS/MODELS mock + testProvider 假 1.2s setTimeout（useQio.ts:770-794） | GET/POST/PATCH/DELETE /api/providers；PUT/DELETE /api/providers/{id}/key（Keychain）；POST /api/providers/{id}/test；GET/PATCH /api/models(+catalog) | Key 输入后立即提交、不存 state/localStorage、不回显；测试结果用真实连通性 |
| **Agent 与接入 Agents**（pages/Agents.tsx） | seedAgents/seedUnknown/ENDPOINTS/BYPASS mock | GET /api/discovery；GET /api/agents/unknown + ignore/convert；GET/PUT /api/endpoints；GET/PUT/POST/PATCH/DELETE /api/bypass；POST /api/launch + stop（会话列表） | Agent.access → ingressSources（见 §2.1）；「接入」页从单选改为四个 IngressMode 独立开关（GET/PATCH /api/ingress） |
| **网络诊断 Diagnostics**（pages/Diagnostics.tsx） | seedEvents + runChecks 编造 7 项结果（useQio.ts:799-892）；restoreProxy/resolveConflict 假动作 | POST /api/diagnostics/checks；GET /api/diagnostics/events；GET /api/proxy/current\|backup；POST /api/proxy/restore\|retake；POST /api/proxy/conflict/resolve；GET /api/recovery | 全部改为真实执行；恢复失败+仍指向本机时禁用「停止服务」（orchestrator.py:534-545 语义透传到 UI） |
| **设置 Settings**（pages/Settings.tsx） | DEFAULT_SETTINGS + 单端口表单（:147-173）+ accessMode 单选（:137-145）+ resetDemo | GET/PATCH /api/settings；GET/PATCH /api/config（PortsConfig 分项）；POST /api/takeover | 删 accessMode/port 字段；端口改分项编辑（00-port-map.md §6）；storeBodies/redact 等真实生效 |
| **Onboarding**（onboarding/Onboarding.tsx，7 步） | 全程 setTimeout 假检查（:33-43 useChecks、:332 硬编码 TTFT 612ms）；第 4 步假备份声明（:259-261）；finish 写本地 settings+假 takeover（:108-112） | POST /api/onboarding/env-check；GET /api/daemon/health；POST /api/onboarding/backup；POST /api/onboarding/provider(+key)；POST /api/gateway/test-request；POST /api/takeover | 步骤动画保留但由真实检查结果驱动；「快照已保存」仅在 backup 200 后显示真实路径；默认策略 keep，不诱导改写 |
| **DesignNotes**（App.tsx:53 注册，DESIGN.md?raw 静态渲染） | 原型演示入口 | — | 生产构建隐藏（08_STAGE_7 B）；仅 dev/demo 模式可达 |
| **演示横幅**（App.tsx:172） | 琥珀色 Demo 横幅已存在 | — | 保留并绑定显式 Demo 模式状态（见 §2.3） |

Shell 组件：Sidebar/Toolbar 去 TrafficLights 后残留空 div（UI 审计）可顺手清理；Toasts/CommandPalette/Inspector 为 UI 暂态，保留 Zustand 管理。

## 2. 必改项（prompt D 逐条）

### 2.1 多接入并存（替换 accessMode/access 二值）

- `types.ts:170` `Settings.accessMode: "system"|"cli"` 删除 → `ingress: IngressState[]`（四模式各自 enabled/active，00-api-contract.md §1.2）。
- `types.ts:25` `Agent.access: "system-proxy"|"env-proxy"` → `ingressSources: IngressMode[]`；兼容映射（过渡期，避免一次性破坏全部组件）：`access="system-proxy" ⇒ ingressSources 含 system_proxy`；`access="env-proxy" ⇒ 含 cli_wrapper|console_launch`（selectors.ts:80、GatewayStatus.tsx:208 等依赖方随迁）。
- `lib/routing.ts:189-192` agentAccess 返回 "none" 的逻辑改为按 ingressSources 判定。
- Onboarding ModeCard 单选（Onboarding.tsx:71,109）→ 多选 toggles。
- 语义不变量：接入方式互不排斥；`network_extension` 本轮只读展示（ARCH §3 不重实现）。

### 2.2 服务端口配置（替换单一 port）

- `mock.ts:588` `DEFAULT_SETTINGS.port=7890`、`Onboarding.tsx:72` `useState(7890)`、`:197` 选项 7890/7891/8899、`Settings.tsx:147-173` 单端口表单全部删除。
- `mock.ts:526-533` takeoverProxy 写 `127.0.0.1:{port}` → 调 POST /api/takeover；`:539` 冲突方 7897 改为真实冲突检测。
- 端口编辑按 00-port-map.md §3 PortsConfig 分项：frontend/gateway/socks/launchPool 可编辑，mitm 只读，upstream（含 7890）单独「上游」一栏。

### 2.3 mock / simulator 隔离到显式 Demo 模式

- `data/mock.ts`（596 行种子数据）、`lib/simulator.ts`（186 行假流量）、`useQio.ts` 的 tick/假验证/假检查（:297-357、:504-1013）不得进入生产路径。
- 落地方式：`import.meta.env.VITE_DEMO_MODE === "1"` 且用户显式开启时才注册模拟器与横幅；生产构建（无该变量）下这些模块 tree-shake 掉，store 只做「服务器状态缓存 + UI 暂态」。Demo 模式仅供 UI 开发与截图，不写任何真实配置。
- 判收：生产 bundle 中 `grep` 不到 simulator/mock 符号；应用冷启动无 SSE 时显示「未连接」而非假数据。

### 2.4 localStorage 限制（替换权威持久化）

- 现状：`useQio.ts:1027-1066` persist（key=qioqio-prototype-v1）持久化 rules/settings/models/endpoints/bypass/recentModels/agentPrefs/customAgents；App.tsx:66-72 还做跨窗口 storage 同步。
- 迁移后 localStorage 仅允许：UI 暂态（页面选择、Inspector 打开态、筛选器、Toast 偏好、onboarding「稍后再说」）。
- **禁止**存：代理快照、Provider Key（任何形式）、Daemon 配置、规则/Endpoint/Bypass 权威数据、真实运行状态——一律以 Daemon 为唯一事实源（GET 拉取 + SSE 更新）。`keyStored` 布尔展示可来自 Provider 元数据（API 返回），不本地推断。
- 权威快照唯一落点：Recovery Journal（`~/Library/Application Support/QioQio/`，0600，journal 写盘先于系统代理写入——ARCH §8，MVP 已验证 recovery.py:111-126 + config.py:75-90）。

## 3. 数据流与状态层目标形状

```
Tauri WebView (React 19 + Zustand)
  ├─ serverState: useQuery/useSWR 风格缓存（GET 拉取 + SSE /api/events 失效重取）
  │     RuntimeStatus / Agent[] / Rule[] / Endpoint[] / BypassRule[] / Provider[] / RequestLog[] / Settings
  ├─ uiState（Zustand，可入 localStorage）: page, inspectorId, filters, toasts, commandPalette
  └─ actions → typed client（桥接）→ Control API；乐观更新仅限 UI 暂态，权威以 SSE/回包为准
```

- Zustand 保留：页面选择、Inspector、筛选、Toast、CommandPalette（prompt D 明确允许）。
- Zustand 移除：一切业务实体（agents/rules/settings/models/endpoints/bypass/requests）作为权威来源的角色。

## 4. 风险与依赖

1. 桥接先行：SSE 经 UDS/token 桥转发到 WebView，需要阶段 1 的 daemon 就绪；在此之前 UI 侧可先落类型与 client 骨架（schema.ts 对拍 00-api-contract.md §0）。
2. 迁移顺序建议：Settings/端口（小）→ Agents/发现 → Routing/dry-run → Home/SSE → Traffic/usage → Providers/Keychain → Diagnostics/恢复 → Onboarding 真实化（每步保留 UI 结构回滚点）。
3. 策略语义回归：迁移后用契约测试（00-api-contract.md §4）+ dry-run 对拍，确保首页快捷策略与 Routing 页是同一份数据、`inherit` 即删除 Agent 规则、默认 keep。
4. 不做的事：不改视觉稿、不引入新 UI 框架、不实现 network_extension 新通道、不做自动模型选择（ARCH §10/§12 边界）。
