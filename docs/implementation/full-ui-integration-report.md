# QioQio Full Application UI Integration & Functional Completion 交付报告

> 生成时间：2026-11-24  
> 目标：完成 QioQio 全应用（含全局壳层、现有业务模块、Settings 与本轮新增 Capability Center）的全面审计、路由与数据接线、交互闭环、跨页面状态联动、本地 Agent 自动发现修复与工程回归验证。  
> 提交策略：遵循协作约束，所有改动保留在工作区，**未执行 `git commit` 或 `git push`**，且未覆盖仓库中已有未提交改动。

---

## 1. 全项目页面和模块清单

| 分类 | 模块 / 页面 | 主要源码文件 | 子页签 / Hash 路由（[hashRouting.ts](file:///Volumes/data/git/qioqio/app/src/core/hashRouting.ts)） | 核心定位 |
| --- | --- | --- | --- | --- |
| 全局壳层 | Root Shell & Router | [App.tsx](file:///Volumes/data/git/qioqio/app/src/App.tsx) | `parseAppHash` / `buildAppHash` + `popstate` + `document.title` | 主路由容器、键盘快捷键、SSE 同步协调 |
| 全局壳层 | Sidebar 导航栏 | [Sidebar.tsx](file:///Volumes/data/git/qioqio/app/src/components/shell/Sidebar.tsx) | 8 个一级入口 + 冲突徽标 | 全局页面导航与网关/代理核心状态概览 |
| 全局壳层 | Toolbar 工具栏 | [Toolbar.tsx](file:///Volumes/data/git/qioqio/app/src/components/shell/Toolbar.tsx) | 连接态 / 代理接管切换 / 搜索入口 / Settings 激活态 | 全局操作栏与系统代理开关 |
| 全局壳层 | Command Palette | [CommandPalette.tsx](file:///Volumes/data/git/qioqio/app/src/components/shell/CommandPalette.tsx) | 支持一级页面与二级子页签直达、代理切换、重扫 | `⌘K` 全局命令面板 |
| 全局壳层 | MacMenuBar & IncidentBanner | [MacMenuBar.tsx](file:///Volumes/data/git/qioqio/app/src/components/shell/MacMenuBar.tsx), [IncidentBanner.tsx](file:///Volumes/data/git/qioqio/app/src/components/shell/IncidentBanner.tsx) | `#diagnostics/logs`, `#diagnostics/network`, `#providers`, `#routing` | 菜单栏状态同步与异常横幅深链接 |
| 一级页面 1 | Dashboard（Home） | [Home.tsx](file:///Volumes/data/git/qioqio/app/src/pages/Home.tsx) | `#home` | 全局状态概览、Provider 健康快览、Capability 摘要、活跃 Agent、异常跳转 |
| 一级页面 2 | Agents | [Agents.tsx](file:///Volumes/data/git/qioqio/app/src/pages/Agents.tsx), [AgentInspector.tsx](file:///Volumes/data/git/qioqio/app/src/components/agents/AgentInspector.tsx), [AgentDialog.tsx](file:///Volumes/data/git/qioqio/app/src/components/agents/AgentDialog.tsx) | `#agents` / `#agents/all` / `#agents/active` / `#agents/profiles` | 本地已发现与自定义 Agent 管理、CLI 启动、关联策略详情、Profile 管理 |
| 一级页面 3 | Providers / Models / Subscriptions | [Providers.tsx](file:///Volumes/data/git/qioqio/app/src/pages/Providers.tsx) | `#providers` / `#providers/providers` / `#providers/models` / `#providers/subscriptions` | API Provider、Model Registry、订阅凭证统一管理 |
| 一级页面 4 | Routing & Governance | [Routing.tsx](file:///Volumes/data/git/qioqio/app/src/pages/Routing.tsx) | `#routing` / `#routing/rules` / `#routing/middleware` / `#routing/hooks` | 默认策略、路由规则、Middleware 与 Hooks 管道管理 |
| 一级页面 5 | Traffic（Sessions / Usage / Requests） | [Traffic.tsx](file:///Volumes/data/git/qioqio/app/src/pages/Traffic.tsx) | `#traffic` / `#traffic/sessions` / `#traffic/usage` / `#traffic/requests` | 实时会话归因、Token/请求用量统计、请求级流量检视 |
| 一级页面 6 | Diagnostics（网络与诊断） | [Diagnostics.tsx](file:///Volumes/data/git/qioqio/app/src/pages/Diagnostics.tsx) | `#diagnostics` / `#diagnostics/network` / `#diagnostics/proxy` / `#diagnostics/ingress` / `#diagnostics/hosts` / `#diagnostics/config` / `#diagnostics/logs` | 系统代理、端口、Egress 指纹、Hosts、只读受限接口与运行日志 |
| 一级页面 7 | Capability Center（本轮完整接入） | [Capabilities.tsx](file:///Volumes/data/git/qioqio/app/src/pages/Capabilities.tsx), [app/src/components/capabilities/](file:///Volumes/data/git/qioqio/app/src/components/capabilities/OverviewView.tsx) | `#capabilities` + `overview`/`skills`/`tools`/`mcp`/`sources`/`conflicts`/`policies`/`plugins`/`activity` | Skills、Tools、MCP Servers、Agent Sources、去重冲突、5 级策略、插件/扩展、活动审计 |
| 一级页面 8 | Settings | [Settings.tsx](file:///Volumes/data/git/qioqio/app/src/pages/Settings.tsx), [settingsMeta.ts](file:///Volumes/data/git/qioqio/app/src/core/settingsMeta.ts) | `#settings` | 系统/网关/采集/上下文压缩设置、生效时机声明、重启提示、安全导出与清理 |

---

## 2. 每个模块的 UI 接线完成情况

- **全局壳层（[App.tsx](file:///Volumes/data/git/qioqio/app/src/App.tsx), [Sidebar.tsx](file:///Volumes/data/git/qioqio/app/src/components/shell/Sidebar.tsx), [Toolbar.tsx](file:///Volumes/data/git/qioqio/app/src/components/shell/Toolbar.tsx), [CommandPalette.tsx](file:///Volumes/data/git/qioqio/app/src/components/shell/CommandPalette.tsx), [MacMenuBar.tsx](file:///Volumes/data/git/qioqio/app/src/components/shell/MacMenuBar.tsx), [IncidentBanner.tsx](file:///Volumes/data/git/qioqio/app/src/components/shell/IncidentBanner.tsx)）**
  - 完成双向 Hash 路由接线（`history.pushState`、`popstate` 回退/前进、刷新恢复与标签级 `document.title` 同步），兼容历史/旧路由枚举（持久化 `"extensions"` 自动归一化到 `"plugins"`）。
  - 统一 `proxy.status` 接管状态字段判断（修复 Toolbar、CommandPalette、MacMenuBar 之间代理开关口径不一致问题）；Sidebar 为 Capability Center 增加实时冲突数量角标；Toolbar 增加 Settings 按钮激活态；CommandPalette 新增子页签直达与全量能力重扫入口；IncidentBanner 每条异常可点击跳转对应诊断/配置页面。

- **Dashboard（[Home.tsx](file:///Volumes/data/git/qioqio/app/src/pages/Home.tsx)）**
  - 新增 Capability Center 摘要卡（展示 QioQio / Claude Code / Pi / Codex 来源统计、冲突/技能概览与快捷重扫/打开能力中心入口）。
  - 为活跃 Agent 列表补充手动 Refresh；Provider 健康卡片点击后设置 `focusProviderId` 并跳转至 `#providers/providers`；存在故障 Provider 或网关异常时，横幅和快捷动作直接跳转到对应页面。

- **Agents 管理（[Agents.tsx](file:///Volumes/data/git/qioqio/app/src/pages/Agents.tsx), [AgentInspector.tsx](file:///Volumes/data/git/qioqio/app/src/components/agents/AgentInspector.tsx), [AgentDialog.tsx](file:///Volumes/data/git/qioqio/app/src/components/agents/AgentDialog.tsx)）**
  - 新增状态筛选、排序、隐藏系统默认/恢复全部隐藏、行内 `···` 操作菜单与删除二次确认。
  - Rescan 按钮同步触发 Daemon `/api/discovery` 与 `scanCapabilities()`；CLI 快捷启动增加常用 CLI 预设；`AgentInspector` 修复「打开设置」跳转到 `diagnostics/config`，并新增「关联能力与策略」卡片（支持跳转至 Capability Center 并聚焦该 Agent）及 Profile 删除确认。
  - `AddAgentDialog` 将原本虚假的路径选择器替换为诚实应用模板（`Claude Code`、`Pi`、`Codex`、`Cursor`）并正确透传 `bundleId` 给 Daemon。

- **Providers / Models / Subscriptions（[Providers.tsx](file:///Volumes/data/git/qioqio/app/src/pages/Providers.tsx)）**
  - 支持从 Home 跳入并定位 `focusProviderId`；Provider 列表支持搜索与健康状态筛选，编辑器支持 Name/Base URL 显式保存、HTTP(S) 格式校验与「查看关联模型」直达。
  - 模型管理收敛为统一的 `ModelFormSheet`（新建/编辑合一）、支持排序与删除二次确认；订阅管理支持搜索、筛选、删除确认与凭证说明提示。

- **Routing & Governance（[Routing.tsx](file:///Volumes/data/git/qioqio/app/src/pages/Routing.tsx)）**
  - 页签状态提升至 `useQio.routingTab`，与 `#routing/<subtab>` 双向同步；清除 DefaultRow 中硬编码的 `"mock-fast"` / `"mock"` 假默认值，统一展示真实规则状态。
  - 规则列表支持搜索、筛选、删除确认，并校验禁用或缺失的 Provider / Model（在列表与编辑时给出明确告警）；候选模型由原生文本框改为规范 `Select`；Middleware 与 Hook 收敛为统一的 `MiddlewareFormSheet` 与 `HookFormSheet`，Hook URL 强制校验 loopback 地址。

- **Traffic（[Traffic.tsx](file:///Volumes/data/git/qioqio/app/src/pages/Traffic.tsx)）**
  - 修复 `SessionsTab` 中 `loadList` 将 `selectedId` 放入依赖导致的重复请求闭环；为 `UsageTab` 增加自动刷新与手动 Refresh；为 `RequestsTab` 增加重连重载、「重置筛选」与按 `trafficApp` 上下文同步筛选。

- **Diagnostics（[Diagnostics.tsx](file:///Volumes/data/git/qioqio/app/src/pages/Diagnostics.tsx)）**
  - 修复 `FingerprintAndEgressPanel` 因 `preset` 依赖导致的重载循环。
  - 严格区分后端能力边界：`ingress` 与 `HostListSection` 遇到后端 HTTP `501` 明确进入诚实只读提示状态，不伪造保存成功；`PortRow`、`LaunchPoolInput`、`UpstreamInput` 加入即时格式/端口校验；`NetworkOverviewTab` 补充系统代理接管/恢复/自检快捷按钮；`NetworkDiagnosticsTab` 增加 Refresh 与日志级别筛选。

- **Capability Center（[Capabilities.tsx](file:///Volumes/data/git/qioqio/app/src/pages/Capabilities.tsx), `app/src/components/capabilities/*.tsx`）**
  - 接入全部 9 个页签视图，统一 Loading / Error / Empty / Fallback 状态栏、顶部冲突角标与全局 Rescan。详细见第 7 节。

- **Settings（[Settings.tsx](file:///Volumes/data/git/qioqio/app/src/pages/Settings.tsx), [settingsMeta.ts](file:///Volumes/data/git/qioqio/app/src/core/settingsMeta.ts)）**
  - 为所有配置项展示元数据（配置模型、默认值、实际消费者、生效时机与是否需重启）；支持断连保护、重启提示条、全量存储清空二次确认、恢复默认设置二次确认、零密钥配置导出与 Shutdown 反馈。详细见第 6 节。

---

## 3. 真实 API 接入情况

1. **Control API 完整接线（[client.ts](file:///Volumes/data/git/qioqio/app/src/lib/api/client.ts), [useQio.ts](file:///Volumes/data/git/qioqio/app/src/store/useQio.ts), [serverSync.ts](file:///Volumes/data/git/qioqio/app/src/store/serverSync.ts)）**
   - 现有核心业务模块（Gateway/Health、Discovery/Applications、Providers/Models/Subscriptions、Routing Rules/Middleware/Hooks、Traffic Sessions/Usage/Requests、Network/Ports/Proxy/Diagnostics、Plugins/Extensions/External MCP、Settings/Storage/Shutdown）均直接通过 `apiRequest` 与 Daemon Control API 通信，并订阅 SSE `RuntimeEvent` 实时刷新。
   - **本轮新增/补全真实后端接口**：
     - `GET /api/capabilities/snapshot`（`api.capabilitiesSnapshot`）：获取包含扫描结果与持久治理状态的完整 Capability Center 快照；若尚未扫描则在后端按需执行一次只读扫描。
     - `POST /api/capabilities/scan`（`api.scanCapabilities`）：触发 QioQio、Claude Code、Pi、Codex 的实时只读扫描并广播 SSE `capabilities.updated`。
     - `PUT /api/capabilities/governance`（`api.putCapabilitiesGovernance`）：原子持久化技能/工具/MCP Server/MCP Tool 开关、5 级策略、冲突决议、忽略项与审计事件到 `<home>/config/capabilities.json`（权限 `0600`），并广播 SSE `capabilities.updated`。
     - `POST /api/storage/clear`（`api.clearAllStorage()`）：已接入 Settings 的高危操作确认流程。
2. **本地 Agent 自动发现修复（[agents.rs](file:///Volumes/data/git/qioqio/crates/qioqio-daemon/src/agents.rs)）**
   - 修复从 macOS launchd / Tauri 最小化 `PATH` 启动时找不到 CLI 的问题：新增 `build_augmented_search_paths`（补充 `/opt/homebrew/bin`、`/usr/local/bin`、`~/.bun/bin`、`~/.npm-global/bin`、`~/.cargo/bin`、`~/.local/bin`、`nvm`/`fnm`/`volta`/`asdf`/`mise` 目录等）、`find_real_binary_in_dirs`（排除 QioQio 自身 shim 避免自匹配）、`$HOME/Applications` 扫描，以及 `detect_cli_config_dir`（如 `~/.claude`、`~/.pi`、`~/.codex` 目录保底识别），新增 `scan_local_installations_with_home` 并通过单元测试与真实环境验证，**在最小 `PATH` 下可稳定扫描发现本机 `Claude Code` 与 `Pi CLI`**（同时发现 `Codex CLI`、`ChatGPT`、`Gemini CLI`、`OpenCode`、`Zed`）。

---

## 4. Mock 功能清单（与真实状态严格隔离）

| 模块 | 位置 | 触发条件 | 诚实标识与边界 |
| --- | --- | --- | --- |
| Capability Center Mock Service | [mockService.ts](file:///Volumes/data/git/qioqio/app/src/lib/capabilities/mockService.ts), [service.ts](file:///Volumes/data/git/qioqio/app/src/lib/capabilities/service.ts) | **仅当**显式处于 `DEMO_MODE` 或后端返回 HTTP `404` / `501`（如旧版 Daemon 未升级能力路由）时启用降级样本 | 页面顶部显式显示数据源状态标识（真实 Daemon vs 本地示例降级模式），不将 Mock 降级结果伪装成真实写入 Daemon |
| Diagnostics 只读受限项 | [Diagnostics.tsx](file:///Volumes/data/git/qioqio/app/src/pages/Diagnostics.tsx) | `ingress` 与 `HostListSection` 遇到 Daemon 返回 `501` | UI 明确降级为只读说明状态并禁用虚假编辑保存按钮 |
| Settings 无运行时消费者项 | [settingsMeta.ts](file:///Volumes/data/git/qioqio/app/src/core/settingsMeta.ts), [Settings.tsx](file:///Volumes/data/git/qioqio/app/src/pages/Settings.tsx) | `menubarIcon`（原生托盘未接线）与 `launchAtLogin`（需外部 launchd 脚本配合） | 使用独立中性/告警角标明确标注「仅偏好 · 原生托盘未接线」与「写入配置 · 需外部 launchd」，避免误导用户认为已实时生效 |

---

## 5. 跨模块状态联动情况

通过统一 Zustand Store（[useQio.ts](file:///Volumes/data/git/qioqio/app/src/store/useQio.ts)）与 SSE 事件调度（[serverSync.ts](file:///Volumes/data/git/qioqio/app/src/store/serverSync.ts)）消除页面间重复状态源：

- **Providers 变更 → Models / Routing 同步**：Provider 启停、增删改或健康切换会刷新 Providers、Models 与 Routing 状态；Home Provider 芯片点击与 `focusProviderId` 直接联动 `#providers/providers`。
- **Models 变更 → Routing 同步**：Model 启停、权重或状态变更后刷新 Routing 列表与候选检查，Rule 列表中若引用的 Model/Provider 被禁用或删除则即时告警。
- **Subscriptions 变更 → Models / Routing 同步**：订阅凭据更新/刷新后联动刷新 Models 与 Routing 状态。
- **Agents ↔ Capability Center 联动**：Agents 页面 Rescan 同步扫描 `capabilities`；`AgentInspector` 中「关联能力与策略」卡片展示该 Agent 在 Capability Center 中的来源状态并可携带 `focusCapabilityAgent` 直接跳入 `#capabilities/sources` 或 `#capabilities/policies`。
- **Plugins / MCP ↔ Capabilities 同步**：Plugin 启停/配置及 External MCP 操作会刷新 Extensions 与 Capabilities 快照；SSE `plugins.updated` 与 `capabilities.updated` 均触发 Capability Center 重建与工具状态重新聚合。
- **Gateway / System Proxy 全壳层一致**：[selectors.ts](file:///Volumes/data/git/qioqio/app/src/store/selectors.ts) 统一 `gatewayStatus` / `proxyStatus` / `networkStatus` / `hasIncident` 口径，确保 Home、Toolbar、CommandPalette、MacMenuBar 与 Diagnostics 状态一致。

---

## 6. Settings 接线情况

| 设置键 (`key`) | 配置名称 | 默认值 (`defaultDisplay`) | 实际消费者 (`consumer`) | 生效时机 (`effectTiming`) | 需重启 | UI 接线与状态 |
| --- | --- | --- | --- | --- | --- | --- |
| `launchAtLogin` | 登录时启动 | `true` | `config.json`（需配合 launchd 启动脚本读取） | 写入配置 · 需外部 launchd | 否 | 已接入读写与诚实说明徽标 |
| `closeBehavior` | 关闭窗口时 | `hide` | Tauri 桌面壳 (`app/src-tauri`) | 实时生效 | 否 | 已接入读写与生效标识 |
| `appearance` | 主题外观 | `system` | 前端 UI `useDarkMode` 立即应用 | 实时生效 | 否 | 已接入即时主题切换 |
| `menubarIcon` | 菜单栏图标 | `true` | `config.json` 偏好字段（Tauri 原生系统托盘尚未接线） | 仅偏好 · 原生托盘未接线 | 否 | 明确标为「未接线偏好」，防误导 |
| `httpsInspection` | HTTPS MITM 解析 | `true` | Gateway TLS Acceptor & PolicyEvaluator | 重启 Daemon 生效 | 是 | 已接入并在变更后触发重启提醒 |
| `storeBodies` | 保存请求正文 | `false` | RequestStore 正文采集管道 | 重启 Daemon 生效 | 是 | 已接入并在变更后触发重启提醒 |
| `devMode` | 开发模式 | `false` | RequestStore & Gateway 全量头采集 | 重启 Daemon 生效 | 是 | 已接入并在变更后触发重启提醒 |
| `redact` | 脱敏 Authorization 与 API Key | `true` | 日志落盘脱敏与导出脱敏器 | 重启 Daemon 生效 | 是 | 已接入并在变更后触发重启提醒 |
| `logRetention` | 日志保留天数 | `7 天` | RequestStore 后台过期清理任务 | 实时生效 | 否 | 已接入参数校验与实时保存 |
| `logStorageLimitMb` | 日志磁盘空间上限 | `5120 MB (5 GB)` | RequestStore CAS 磁盘配额回收器 | 实时生效 | 否 | 已接入参数校验与实时保存 |
| `timeout` | 上游连接等待上限 | `120 秒` | Gateway 上游 TCP `connectTimeout`（后端收紧 `1-10s`） | 重启 Daemon 生效 | 是 | 已接入并在变更后触发重启提醒 |
| `retries` | 预发送建连重试次数 | `1 次` | Gateway TCP 建连瞬断重试（已发送请求体不重试） | 重启 Daemon 生效 | 是 | 已接入并在变更后触发重启提醒 |
| `concurrency` | 网关最大并发请求数 | `16 并发` | Gateway 在途请求信号量 | 重启 Daemon 生效 | 是 | 已接入并在变更后触发重启提醒 |
| `babelTele` | BabelTele 上下文压缩引擎 | `关闭 / deterministic` | Gateway 热切换 Context Compressor | 实时热生效 | 否 | 已接入热更新状态反馈 |

**其他收口**：新增离线修改拦截（Daemon 断连时明确阻止并提示）、重启生效变更检测横幅、零密钥 `exportConfig()` 导出、带二次确认的「恢复默认设置」与「清空所有本地存储 (`api.clearAllStorage()`)」、以及带 Toast 反馈的安全退出动作。

---

## 7. Capability Center 完成情况

1. **后端只读扫描与持久化引擎（[capabilities.rs](file:///Volumes/data/git/qioqio/crates/qioqio-daemon/src/capabilities.rs), [paths.rs](file:///Volumes/data/git/qioqio/crates/qioqio-daemon/src/paths.rs), [control.rs](file:///Volumes/data/git/qioqio/crates/qioqio-daemon/src/control.rs)）**
   - 只读扫描 QioQio (`<home>/skills` & 自有配置)、Claude Code (`~/.claude` & `~/.claude.json`)、Pi (`~/.pi`)、Codex (`~/.codex`)，**绝不修改外部 Agent 原始配置文件**。
   - 对 MCP 配置严格仅提取 `envKeys` 键名列表，**不读取或回传任何环境变量密钥值**。
   - 自动计算 SHA-256 精确去重（`exactDuplicates`）、同名不同内容版本冲突（`conflicts`）及基于词元 Jaccard 相似度的候选聚合（`similarCandidates`）。
   - 治理状态以原子写入 + `0600` 权限持久化至 `<home>/config/capabilities.json`。
2. **前端 9 页签完整产品闭环（[Capabilities.tsx](file:///Volumes/data/git/qioqio/app/src/pages/Capabilities.tsx) 与 `app/src/components/capabilities/*.tsx`）**
   - **Overview**（[OverviewView.tsx](file:///Volumes/data/git/qioqio/app/src/components/capabilities/OverviewView.tsx)）：Skills / Tools / MCP Servers / Agent Sources / 重复与冲突统计（全部源自统一快照与选择器）+ 最近活动摘要 + 快捷跳转。
   - **Skills**（[SkillsView.tsx](file:///Volumes/data/git/qioqio/app/src/components/capabilities/SkillsView.tsx)）：QioQio 自有与 Claude Code / Pi / Codex 外部发现 Skills，来源/冲突徽标、启用开关、策略摘要与只读 `SKILL.md` 内容抽屉预览。
   - **Tools**（[ToolsView.tsx](file:///Volumes/data/git/qioqio/app/src/components/capabilities/ToolsView.tsx)）：统一聚合并按来源展示（Native / Plugin / MCP / External），支持参数 Schema 抽屉检视、启用/禁用开关与策略关联。
   - **MCP Servers**（[McpServersView.tsx](file:///Volumes/data/git/qioqio/app/src/components/capabilities/McpServersView.tsx)）：自有 MCP Server 完整 CRUD（校验拒绝显式敏感密钥值）+ 外部发现 MCP Server 只读标记、Server 级与 Tool 级独立开关、环境变量 `envKeys` 安全展示与手动重扫。
   - **Agent Sources**（[AgentSourcesView.tsx](file:///Volumes/data/git/qioqio/app/src/components/capabilities/AgentSourcesView.tsx)）：QioQio / Claude Code / Pi / Codex 发现状态、Skill & MCP 扫描计数、配置目录定位与单个/全局手动重扫。
   - **Deduplication & Conflict Resolution**（[ConflictsView.tsx](file:///Volumes/data/git/qioqio/app/src/components/capabilities/ConflictsView.tsx)）：精确重复组自动归并展示、同名冲突行级 Diff 对比（`computeLineDiff` LCS 算法）、选定规范版本或保留多版本处理、相似候选归并/忽略与决议记录。
   - **Capability Policies**（[PoliciesView.tsx](file:///Volumes/data/git/qioqio/app/src/components/capabilities/PoliciesView.tsx)）：严格按需求实现 5 层治理策略——**Global / Website / Agent Client / MCP Server / MCP Tool**，明确**不提供 Session 级人工策略管理**，并即时持久化到 Daemon。
   - **Plugins & Extensions**（[PluginsExtensionsView.tsx](file:///Volumes/data/git/qioqio/app/src/components/capabilities/PluginsExtensionsView.tsx)）：统一纳管内置/外部 Plugin 与 Extension 的启停、配置抽屉与生命周期历史抽屉（由原独立页面平滑收敛至 Capability Center）。
   - **Activity**（[ActivityView.tsx](file:///Volumes/data/git/qioqio/app/src/components/capabilities/ActivityView.tsx)）：记录能力发现、开关切换、冲突处理、策略变更等治理活动流，支持按类型筛选与清空。

---

## 8. 测试与构建结果

以下检查均在本轮最终代码修改完成后实际运行并直接观察通过：

1. **前端单元测试**：`(cd app && bun test)`
   - **结果**：`38 pass, 0 fail, 145 expect() calls`，共运行 10 个测试文件（含本轮新增的 [hashRouting.test.ts](file:///Volumes/data/git/qioqio/app/tests/hashRouting.test.ts) 5 条用例与 [capabilitiesSelectors.test.ts](file:///Volumes/data/git/qioqio/app/tests/capabilitiesSelectors.test.ts) 4 条用例）。
2. **前端 TypeScript 类型检查与生产构建**：`pnpm --dir app run build`（即 `tsc && vite build`）
   - **结果**：退出码 `0`，`2636 modules transformed`，产物 `dist/index.html (0.39 kB)`、`dist/assets/index-EVLux43j.css (78.57 kB)`、`dist/assets/window-DAasovpq.js (16.29 kB)`、`dist/assets/index-Py-azL_p.js (1,078.77 kB)`。
   - **注**：[package.json](file:///Volumes/data/git/qioqio/app/package.json) 中未配置独立的 ESLint 脚本，严格静态类型与语法检查通过 `tsc` 执行。
3. **Rust Workspace 全量离线测试**：`RUSTC_WRAPPER= cargo test --workspace --offline`
   - **结果**：退出码 `0`，全 Workspace 9 个 Crate **0 失败**：
     - `qioqio-app`：`9 passed; 0 failed`
     - `qioqio-capture`：`25 passed; 0 failed; 1 ignored`（`manual_real_machine_probe`，需实机 Redirector.app）
     - `qioqio-cli`：lib `8 passed; 0 failed`，`tests/cli.rs` `8 passed; 0 failed`
     - `qioqio-contract`：`36 passed; 0 failed`
     - `qioqio-core`：`3 passed; 0 failed`
     - `qioqio-daemon`：lib `107 passed; 0 failed`（含 `agents::tests::scan_discovers_claude_and_pi_even_with_minimal_launchd_path` 与 `capabilities::tests::scans_claude_pi_codex_dedups_detects_conflicts_and_strips_env_values`）；集成测试全部通过：`cli_end_to_end (1)`, `control_api (41)`, `quic_runtime (2)`, `settings_timeout_wire (2)`, `spawn_binary (3)`, `stage10_acceptance (2)`, `stage11_attribution_bench (2)`, `subscription_adapters (5)`, `system_proxy_production (7)`, `takeover_recovery (11)`, `upstream_scutil_wire (4)`
     - `qioqio-gateway`：lib `150 passed; 0 failed`；集成测试全部通过：`babeltele_gateway (12)`, `gateway_proxy (31)`, `ingress_fingerprint (3)`, `middleware_hooks (1)`, `network_compatibility (3)`, `quic_relay (6)`, `streaming_llm_ws (26)`, `wreq_egress_adapter (5)`, `wreq_egress_poc (4)`
     - `qioqio-platform`：lib `89 passed; 0 failed; 2 ignored`（`manual_isolated_ca_probe`、`manual_isolated_keychain_crud_probe` 两个人工 macOS 探针默认 ignored）；`proxy_transaction (34)`
     - `qioqio-policy`：lib `80 passed; 0 failed`；`evaluator_semantics (13)`, `golden_fixtures (13)`
4. **Rust 全工作区 Clippy 门禁**：`RUSTC_WRAPPER= cargo clippy --workspace --all-targets --offline -- -D warnings`
   - **结果**：退出码 `0`，0 warnings，0 errors。
5. **隔离本地实机 Daemon 端到端验证**：
   - 编译 `./target/debug/qioqio-daemon` 后，使用临时 `QIOQIO_HOME`、独立端口段（`frontend: 18980`, `mitm: 18981`, `control: 18982`, `socks: 18983`, `gateway: 18987`）以及**剥离至 macOS launchd 最小环境 `PATH=/usr/bin:/bin:/usr/sbin:/sbin`** 启动独立守护进程（全程未干扰用户正在运行的 `PID 42779` 守护进程）。
   - `GET /api/discovery`：**扫描发现 7 个本地 Agent 应用**：`ChatGPT`、`Claude Code`、`Codex CLI`、`Gemini CLI`、`OpenCode`、`Pi CLI`、`Zed`。
   - `GET /api/capabilities/snapshot` & `POST /api/capabilities/scan`：实时只读扫描出 4 个来源——`qioqio`（1 skill, 0 MCP）、`claude-code`（56 skills, 11 MCPs）、`pi`（49 skills, 0 MCP）、`codex`（17 skills, 1 MCP）；合计 **123 skills、20 tools、12 MCP servers、49 exactDuplicates、2 conflicts、1 similarCandidates**，且 **`rawEnvLeaks: []`**（仅暴露 `envKeys`，零私钥泄漏）。
   - `PUT /api/capabilities/governance`：返回 HTTP `200`，生成并持久化 `<tmp_home>/config/capabilities.json`，随后 `GET /api/capabilities/snapshot` 验证 `defaultMcpPolicy = "ask"` 与活动日志追加均已持久生效。
   - 验证结束后通过 `POST /api/shutdown`（HTTP `202`）干净退出临时 Daemon（退出码 `0`）、删除临时目录，并确认用户原 `PID 42779` 守护进程存活未受任何影响。

---

## 9. 未完成事项及原因

1. **ESLint 独立检查**：前端工程 [package.json](file:///Volumes/data/git/qioqio/app/package.json) 当前未配置 ESLint，因此依赖 `tsc` 严格编译检查 + Vite 构建 + `bun test` 验证；后续如需团队统一 Lint 规则可按需引入 ESLint 配置。
2. **针对运行中 Tauri GUI 窗口的自动化点按回归**：为严格遵守「不干扰用户本机运行态 Daemon 与已打开 GUI 窗口」约束，端到端真实接口校验采用临时 `QIOQIO_HOME` 隔离 Daemon 完成，未使用 UI 自动化工具操作用户当前桌面窗口。
3. **macOS 实机系统级探针默认跳过**：`qioqio-capture` 与 `qioqio-platform` 中共有 3 个 `#[ignore]` 人工探针（涉及系统 CA、登录 Keychain 与 Redirector.app），在标准离线测试套件中按仓库约定保持跳过。
4. **工作区未提交状态**：按用户明确要求未执行 `git commit` / `git push`，仓库中既有 Stage 11 等先于本轮的未提交改动均原样保留。

---

## 10. 后续需要后端支持的功能

1. **Capability Policies 运行时网关强制执行钩子**：当前 `CapabilityGovernanceState`（Global / Website / Agent Client / MCP Server / MCP Tool）已由 Control API 持久化并下发至前端，下一步可在 Gateway 请求管线 / Agent Tool 调用拦截层消费该策略快照以实现运行时自动放行/拦截/询问。
2. **外部 MCP Server 动态 Schema 探测与运行态健康检查**：当前 `claude-code` / `codex` 发现的外部 MCP 配置严格保持只读静态解析；若需展示实时连通性、动态 Tools/Resources/Prompts 列表，建议由 Daemon 按需受控探测（避免前端直接越权拉起子进程）。
3. **Settings 残留纯偏好项原生消费者**：为 `menubarIcon`（Tauri macOS Tray 初始化与响应）与 `launchAtLogin`（与 macOS ServiceManagement / launchd plist 注册同步）补充原生运行态消费者。
4. **只读 `501` 诊断端点的写接口补齐**：如后续产品允许直接编辑 `ingress` 与 `HostList`（当前返回 `501` 且前端已做只读保护），可在 Daemon Control API 补齐对应写接口并解除前端只读锁定。

---

## Git Diff 摘要

- **全仓库当前工作区变更（含仓库原有未提交 Stage 11 等改动）**：`78 files changed, 8259 insertions(+), 2628 deletions(-)`（另有未跟踪文件 `.github/`、`.plist`、Stage 11 适配层/文档/测试及本轮新增文件）。
- **本轮修改的既有核心文件（31 个文件，`4800 insertions(+), 1429 deletions(-)`，其中部分后端文件叠加既有未提交改动）**：
  - **Frontend Shell & Core**：[App.tsx](file:///Volumes/data/git/qioqio/app/src/App.tsx), [Sidebar.tsx](file:///Volumes/data/git/qioqio/app/src/components/shell/Sidebar.tsx), [Toolbar.tsx](file:///Volumes/data/git/qioqio/app/src/components/shell/Toolbar.tsx), [CommandPalette.tsx](file:///Volumes/data/git/qioqio/app/src/components/shell/CommandPalette.tsx), [IncidentBanner.tsx](file:///Volumes/data/git/qioqio/app/src/components/shell/IncidentBanner.tsx), [MacMenuBar.tsx](file:///Volumes/data/git/qioqio/app/src/components/shell/MacMenuBar.tsx), [layout.ts](file:///Volumes/data/git/qioqio/app/src/components/shell/layout.ts), [Primitives.tsx](file:///Volumes/data/git/qioqio/app/src/components/ui/Primitives.tsx), [controls.tsx](file:///Volumes/data/git/qioqio/app/src/components/ui/controls.tsx), [index.css](file:///Volumes/data/git/qioqio/app/src/index.css)
  - **Frontend State & API**：[useQio.ts](file:///Volumes/data/git/qioqio/app/src/store/useQio.ts), [serverSync.ts](file:///Volumes/data/git/qioqio/app/src/store/serverSync.ts), [client.ts](file:///Volumes/data/git/qioqio/app/src/lib/api/client.ts), [schema.ts](file:///Volumes/data/git/qioqio/app/src/lib/api/schema.ts), [bridge.ts](file:///Volumes/data/git/qioqio/app/src/lib/api/bridge.ts), [types.ts](file:///Volumes/data/git/qioqio/app/src/data/types.ts)
  - **Frontend Pages & Agent Components**：[Home.tsx](file:///Volumes/data/git/qioqio/app/src/pages/Home.tsx), [Agents.tsx](file:///Volumes/data/git/qioqio/app/src/pages/Agents.tsx), [AgentInspector.tsx](file:///Volumes/data/git/qioqio/app/src/components/agents/AgentInspector.tsx), [AgentDialog.tsx](file:///Volumes/data/git/qioqio/app/src/components/agents/AgentDialog.tsx), [Providers.tsx](file:///Volumes/data/git/qioqio/app/src/pages/Providers.tsx), [Routing.tsx](file:///Volumes/data/git/qioqio/app/src/pages/Routing.tsx), [Traffic.tsx](file:///Volumes/data/git/qioqio/app/src/pages/Traffic.tsx), [Diagnostics.tsx](file:///Volumes/data/git/qioqio/app/src/pages/Diagnostics.tsx), [Settings.tsx](file:///Volumes/data/git/qioqio/app/src/pages/Settings.tsx)
  - **Daemon Rust Backend & Integration Tests**：[agents.rs](file:///Volumes/data/git/qioqio/crates/qioqio-daemon/src/agents.rs), [paths.rs](file:///Volumes/data/git/qioqio/crates/qioqio-daemon/src/paths.rs), [lib.rs](file:///Volumes/data/git/qioqio/crates/qioqio-daemon/src/lib.rs), [supervisor.rs](file:///Volumes/data/git/qioqio/crates/qioqio-daemon/src/supervisor.rs), [control.rs](file:///Volumes/data/git/qioqio/crates/qioqio-daemon/src/control.rs), [control_api.rs](file:///Volumes/data/git/qioqio/crates/qioqio-daemon/tests/control_api.rs)
- **本轮新增文件（19 个核心源码与测试文件，合计 6,116 行 + 本交付报告）**：
  - [hashRouting.ts](file:///Volumes/data/git/qioqio/app/src/core/hashRouting.ts) (93 行), [settingsMeta.ts](file:///Volumes/data/git/qioqio/app/src/core/settingsMeta.ts) (138 行)
  - `app/src/lib/capabilities/`: [types.ts](file:///Volumes/data/git/qioqio/app/src/lib/capabilities/types.ts) (225 行), [selectors.ts](file:///Volumes/data/git/qioqio/app/src/lib/capabilities/selectors.ts) (264 行), [service.ts](file:///Volumes/data/git/qioqio/app/src/lib/capabilities/service.ts) (88 行), [mockService.ts](file:///Volumes/data/git/qioqio/app/src/lib/capabilities/mockService.ts) (327 行)
  - `app/src/components/capabilities/`: [OverviewView.tsx](file:///Volumes/data/git/qioqio/app/src/components/capabilities/OverviewView.tsx) (279 行), [SkillsView.tsx](file:///Volumes/data/git/qioqio/app/src/components/capabilities/SkillsView.tsx) (249 行), [ToolsView.tsx](file:///Volumes/data/git/qioqio/app/src/components/capabilities/ToolsView.tsx) (194 行), [McpServersView.tsx](file:///Volumes/data/git/qioqio/app/src/components/capabilities/McpServersView.tsx) (446 行), [AgentSourcesView.tsx](file:///Volumes/data/git/qioqio/app/src/components/capabilities/AgentSourcesView.tsx) (125 行), [ConflictsView.tsx](file:///Volumes/data/git/qioqio/app/src/components/capabilities/ConflictsView.tsx) (299 行), [PoliciesView.tsx](file:///Volumes/data/git/qioqio/app/src/components/capabilities/PoliciesView.tsx) (572 行), [PluginsExtensionsView.tsx](file:///Volumes/data/git/qioqio/app/src/components/capabilities/PluginsExtensionsView.tsx) (451 行), [ActivityView.tsx](file:///Volumes/data/git/qioqio/app/src/components/capabilities/ActivityView.tsx) (110 行)
  - [Capabilities.tsx](file:///Volumes/data/git/qioqio/app/src/pages/Capabilities.tsx) (127 行)
  - [hashRouting.test.ts](file:///Volumes/data/git/qioqio/app/tests/hashRouting.test.ts) (53 行), [capabilitiesSelectors.test.ts](file:///Volumes/data/git/qioqio/app/tests/capabilitiesSelectors.test.ts) (295 行)
  - [capabilities.rs](file:///Volumes/data/git/qioqio/crates/qioqio-daemon/src/capabilities.rs) (1,781 行)
  - 本交付报告：[full-ui-integration-report.md](file:///Volumes/data/git/qioqio/docs/implementation/full-ui-integration-report.md)
