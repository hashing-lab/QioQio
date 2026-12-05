# Stage 01 — QioQio 下一版 UI 信息架构渐进迁移报告

> **实施日期**：2026-11-24  
> **基准 Prompt**：`prompts/01_UI_MIGRATION.md` + `docs/implementation/COMPETITIVE_ROADMAP.md`

---

## 1. 页面 ↔ Store / Control API / SSE 映射表

| 顶级导航（Hash / 快捷键） | 页面组件 | Store 状态与 Actions（`useQio.ts`） | Control API 端点 | SSE 刷新事件（`serverSync.ts`） |
|---|---|---|---|---|
| **总览** (`#home` / `#overview`, `⌘1`) | `app/src/pages/Home.tsx` | `runtime`, `proxy`, `agents`, `providers`, `requests`, `restoreProxy`, `selectAgent`, `openRequest` | `GET /api/status`, `/api/proxy/current|backup`, `/api/requests`, `/api/providers` | `request.*`, `agent.seen`, `proxy.*`, `health.changed`, `recovery.phase` |
| **Agents** (`#agents`, `⌘2`) | `app/src/pages/Agents.tsx` + `AgentInspector.tsx` | `agents`, `unknown`, `launchSessions`, `apiCapabilities`, `setAgentStrategy`, `createAgentFromUnknown`, `ignoreUnknown`, `launchStart`, `launchStop` | `GET /api/discovery` (501), `GET /api/agents/unknown` (501), `GET/POST /api/launch` (501), `PATCH /api/applications/{id}` (501) | `agent.seen`, `launch.updated` |
| **请求监控** (`#traffic` / `#requests`, `⌘3`) | `app/src/pages/Traffic.tsx` + `RequestDrawer.tsx` | `trafficTab`, `requests`, `requestDetail`, `pausedAt`, `openRequest`, `setPaused` | `GET /api/requests?modelOnly=true`, `GET /api/requests/{id}`, `GET /api/usage`, `PUT/DELETE /api/fingerprints/bindings*` | `request.started`, `request.completed` |
| **路由规则** (`#routing`, `⌘4`) | `app/src/pages/Routing.tsx` | `rules`, `models`, `providers`, `saveRule`, `deleteRule`, `reorderRule`, `setDefaultAction` | `GET/POST/PATCH/DELETE /api/rules*` (501), `POST /api/rules/dry-run` (已接线) | `health.changed` |
| **模型供应商** (`#providers`, `⌘5`) | `app/src/pages/Providers.tsx` (`Providers` \| `Models` \| `Subscriptions`) | `providersTab`, `providers`, `models`, `addProvider`, `updateProvider`, `setProviderKey`, `removeProviderKey`, `testProvider`, `updateModel` | `GET /api/providers` (已接线), `POST/PATCH/DELETE /api/providers*` (501), `GET/PATCH /api/models/catalog` (501) | `health.changed` |
| **网络与接入** (`#diagnostics` / `#network`, `⌘6`) | `app/src/pages/Diagnostics.tsx` (`接入总览` \| `接入配置` \| `Endpoint 与 Bypass` \| `诊断与恢复`) | `networkTab`, `runtime`, `proxy`, `ingress`, `endpoints`, `bypass`, `checks`, `events`, `setIngressMode`, `setPorts`, `setHosts`, `runChecks`, `restoreProxy`, `resolveConflict` | `GET /api/status`, `/api/recovery`, `/api/ingress`, `GET/POST /api/diagnostics/checks`, `GET /api/diagnostics/events`, `GET/PATCH /api/fingerprints/*`, `PATCH /api/config`, `GET/PUT /api/endpoints` (501), `GET/PUT /api/bypass` (501) | `proxy.*`, `health.changed`, `recovery.phase` |
| **偏好设置** (`#settings`, `⌘7` / `⌘,`) | `app/src/pages/Settings.tsx` | `settings`, `connection`, `updateSettings`, `setBabelTeleOptions`, `clearBabelTele` | `GET/PATCH /api/settings`, `GET /api/storage`, `POST /api/storage/clear-*`, `GET/PATCH /api/experimental/babeltele`, `POST /api/shutdown` | `health.changed` |

---

## 2. 改动文件、复用组件与移除/重组说明

### 2.1 新增与迁入模块（无额外外部 npm 依赖）
- **核心纯逻辑与单测**（参考 `/Volumes/data/git/QioQio-UI/src/core/`，彻底剔除虚假本地扫描与模拟数据）：
  - `app/src/core/catalogFilters.ts` + `app/tests/catalogFilters.test.ts`：Model 目录搜索、筛选、分页与价格缺省显示 `Unknown`。
  - `app/src/core/providerImporters.ts` + `app/tests/providerImporters.test.ts`：纯本地 JSON 解析器（CPA / sub2api / Codex auth.json / 通用 Provider JSON）与密钥掩码，剔除了 `QioQio-UI` 中硬编码 `magpie.ai` / `cc-switch` 的假扫描器。
  - `app/src/core/redaction.ts` + `app/tests/redaction.test.ts`：展示层 `redactHeaderPairs` / `redactQueryString` 兜底脱敏。
- **下一版视觉基元**：
  - `app/src/components/ui/Primitives.tsx`（`SectionCard`, `StatPill`, `SearchInput`, `EmptyState`, `LoadingSkeletonRows`, `DisclosureSection`, `NotImplementedBanner`）。
  - `app/src/components/ui/StatusIndicator.tsx`（统一圆点+标签健康指示器）。
  - `app/src/index.css`：引入中性浅/深色背景色板、细分割线与平滑 Drawer/Pop 动画，保留全部 `--qq-*` token 兼容 `@base-ui/react`。

### 2.2 改造页面与保留的既有真实能力
- **Shell 与 Store**（`app/src/App.tsx`, `Sidebar.tsx`, `Toolbar.tsx`, `CommandPalette.tsx`, `useQio.ts`, `serverSync.ts`）：
  - 7 项主导航，支持侧边栏折叠与 `#overview` / `#requests` / `#network` Hash 别名；`DesignNotes` 仍严格隔离在 `DEMO_MODE` 下。
  - `serverSync.ts` 的 `swallow()` 现在记录每个端点的 `apiCapabilities[label]`（`"ok" | "not_implemented" | "error"`），让页面能够区分「真为空」与「后端返回 501 尚未接线」。
- **Pages & Drawer**：
  - `Home.tsx`：精简总览（真实状态条、4 项真实指标卡、活跃 Agent、系统网络/Provider 健康、最近请求），无装饰性趋势图与 `DEMO_TODAY_BASELINE`。
  - `Agents.tsx`：主表格聚焦名称/类型与接入/身份等级（`已验证身份` / `启发式推断` / `未知来源`）/策略/最近活动/接管开关；未知应用发现与 Console Launch 均收进可折叠 `DisclosureSection`。
  - `Traffic.tsx` + `RequestDrawer.tsx`：保留 `modelOnly` 开关、`sinceId` 游标分页、`/api/usage`、BabelTele、JA3/JA4/归因融合与手工 JA4 绑定；抽屉升级为 **7 Tab Inspector**（概览 / 请求响应 / 路由链 / 耗时 / 用量费用 / 协议头 / 事件流），正文默认折叠按需展开。
  - `Providers.tsx`：拆分为 `Providers` \| `Models` \| `Subscriptions` 三个 Tab，新增 JSON 批量导入抽屉，`Subscriptions` 如实显示未接通空态。
  - `Diagnostics.tsx`：承接原分散在 `Agents` 的 `Endpoint` 与 `Bypass`、分散在 `Settings` 的 `接入模式`、`端口配置` 以及 `TLS 指纹画像与 Egress Profile`（收敛到 `诊断与恢复` 页底部的折叠高级区）。
  - `Settings.tsx`：聚焦常规、外观、隐私/日志存储（保留 `/api/storage*` 真实清理）、保留字段说明、实验性 BabelTele 折叠区与服务控制。

### 2.3 遗留与待后续阶段后端打通的能力
- `app/src/data/mock.ts`、`app/src/lib/simulator.ts` 与 `app/src/lib/demo/*` 保持原样隔离在 `VITE_DEMO_MODE=1` 条件下，未进入生产构建。
- 后端当前返回 `501 not_implemented` 的端点（`/api/discovery`, `/api/applications/*`, `/api/agents/unknown*`, `/api/launch*`, `/api/rules*`, `/api/endpoints*`, `/api/bypass*`, `/api/providers` 写/Key/Test, `/api/models*`, `/api/ingress/{mode}`, 生产态 `system_proxy_backend`）将在 Stages `02`–`08` 逐步补齐真实后端实现。

---

## 3. 验证门禁结果

- `cd /Volumes/data/git/qioqio/app && bun test`：**10 passed, 0 failed**（`tests/{catalogFilters,providerImporters,redaction}.test.ts`）。
- `cd /Volumes/data/git/qioqio/app && ./node_modules/.bin/tsc --noEmit`：**通过（0 errors）**。
- `pnpm --dir /Volumes/data/git/qioqio/app build`：**通过**；生产构建产物经检查不含 `mockData` 或 `gateway.magpie.ai`。
- `RUSTC_WRAPPER= cargo test --workspace --offline`：**639 passed, 0 failed, 1 ignored**（Rust 侧未发生回归）。
