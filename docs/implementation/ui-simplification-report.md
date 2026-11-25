# QioQio 全应用 UI 简化与信息架构收敛报告

## 1. 基线审计与核心问题

基于 `app/src/App.tsx`、`app/src/pages/`、`app/src/components/`、`app/src/core/` 与实机桌面截图审计，旧版 QioQio 界面存在以下系统性信息过载问题：

- **三层信息平铺**：运行状态、详情配置与底层研发诊断（端口、PID、API 路径、Consumer、Stage 阶段说明、内部字段枚举）同时挤在默认主视图中。
- **跨页与同页重复**：`总览`、`网络与接入`、`设置` 与顶栏同时重复展示 Gateway/代理状态与能力中心入口；`能力中心` 存在冗余总览 Tab 且与插件视图重复渲染中间件/Hooks；`网络与接入` 中 QUIC 面板重复出现。
- **过度包装与高视觉噪点**：普通属性和来源广泛使用 `Chip` 与嵌套 `SectionCard`，请求表格默认展开 12 列并叠加 `Verified` / `Inferred` / `PID` 胶囊。
- **开发者式与自证性文案**：界面与 Toast 中暴露 `Stage 08` / `Stage 12`、`POST /api/...`、`PolicyEvaluator`、`SkillRuntime`、`ToolRuntime`、`PluginHost`、`request_modified=`、`usage.quality=` 及「绝不伪造」「严禁回写」「不注入模拟数据」等研发规范语。

## 2. 信息架构收敛（三层模型与导航整理）

严格落实 **默认界面（第 1 层）→ 详情与配置（第 2 层）→ 高级与诊断（第 3 层）**：

- **顶栏 (`Toolbar.tsx` / `GatewayStatus.tsx`)**：移除页面 `/` 副标题与重复主题切换按钮（归口至 `偏好设置`）；将 3 枚状态胶囊收敛为单一全局状态指示，并保留独立的 `接管系统代理` 开关。
- **侧边栏 (`Sidebar.tsx`)**：移除健康条目总数角标，仅在出现待注册站点/应用、待审批/版本冲突、供应商异常、网络告警或进行中流式请求时提示。
- **总览 (`Home.tsx`)**：收敛为 4 个核心区域：条件式待处理事项横幅（无问题时不占空间）、今日 4 项核心指标（`未知` 费用保留诚实展示）、6 个活跃 Agent 卡片与 8 条最近请求摘要。
- **Agents (`Agents.tsx` / `AgentInspector.tsx` / `AgentDialog.tsx`)**：收敛为 5 列列表；无待确认目标时不占位，有新增发现时折叠于可展开提示条；详情抽屉与编辑弹窗将本地路径、Bundle ID、PID、Instances、Profile 与 BabelTele 移入可折叠的「高级与技术详情」。
- **能力中心 (`Capabilities.tsx`)**：移除冗余 `OverviewView.tsx`；收敛为 5 个主 Tab（`Skills` / `Tools` / `MCP` / `插件` / `活动`），将 `来源`、`使用策略` 与仅在存在未处理冲突时显著高亮的 `冲突处理` 作为次级入口；MCP 连接配置片段收纳进「连接外部 Agent」弹窗；策略视图将覆盖规则折叠为集中管理区。
- **模型供应商 (`Providers.tsx`)**：移除订阅页顶部 RFC/Keychain 长说明卡片与 7 连操作按钮（收敛为 1 个主动作 + `···` 菜单）；Models 表格默认精简为 5 列，将别名、上游模型 ID、上下文窗口与能力开关收进编辑抽屉折叠区。
- **路由规则 (`Routing.tsx`)**：5 个一级 Tab 收敛为 3 个（`规则` / `路由组` / `高级`）；默认回退策略置顶独立呈现；移除表格 `24h 命中` 列并移入规则编辑抽屉；将 Dry-Run、决策解释与 Failover 模拟整合为 `高级 → 路由测试`，与 `意图路由`、`扩展` 同级管理。
- **请求监控与详情抽屉 (`Traffic.tsx` / `RequestDrawer.tsx`)**：请求表格默认仅展示 6 个核心列（支持持久化列选择器按需开启其余 6 列）；次级筛选收纳至「筛选」弹出面板，刷新与脱敏导出收进 `···` 菜单；7-Tab 请求详情抽屉收敛为 `内容` / `路由` / `详情` / `事件` 4 个 Tab（合并正文与协议头，合并概览、用量、耗时与折叠 TLS/JA4 归因）；`用量分析` 仅在存在缺失用量或未定价数据时给出单行提示，并移除插件占位卡片。
- **网络与接入 (`Diagnostics.tsx`)**：收敛为 4 个清晰 Tab（`接入` / `规则` / `诊断` / `高级`）；`诊断` Tab 保留突出的「恢复原始代理」与三路代理冲突仲裁卡片；`高级` Tab 去重 QUIC 块并收纳平台兼容矩阵。
- **偏好设置 (`Settings.tsx`)**：重构为 `常规与外观`（含主题切换与 `--qq-font-scale` 全局字号调节）、`隐私与存储`、默认折叠的 `高级设置` 与 `关于 QioQio` 4 个分组；界面默认隐藏 `meta.consumer` 与 `meta.effectTiming` 胶囊，同时保留内部元数据驱动的「重启生效」统一提示横幅，并移除重复的能力中心汇总卡。

## 3. 公共组件收敛

- `app/src/components/ui/Primitives.tsx`：为 `SectionCard` 增加 `variant="flat"`；为 `EmptyState` 增加 `compact` 变体并取消强制 `description`；增强 `DisclosureSection` 同时支持受控（`open`/`onToggle`）与非受控（`defaultOpen`）模式，新增 `variant="plain"`。
- `app/src/components/ui/StatusIndicator.tsx`：统一健康与停用状态表达（如 `不可用`、`已禁用`）。
- `app/src/components/requests/cells.tsx`：默认隐藏列表行内的 `Verified` / `Inferred` / `PID` 等技术归因标签，仅在冲突、共享碰撞或归因未知时展示精简告警标签。
- **清理死代码组件**：删除零引用旧组件 `AgentDock.tsx` 与 `MacMenuBar.tsx` 及其连带冗余文案。
- **兼容路由与状态迁移 (`hashRouting.ts` / `useQio.ts`)**：保留 `#capabilities/overview`、`#routing/extensions`、`#routing/intent`、`#routing/explain`、`#network/config`、`#network/overview` 等旧版 Hash 与持久化 Tab 别名迁移，确保旧链接与冷启动平滑过渡。

## 4. 全局文案治理与静态扫描

- 新增长期 UI 设计规范 [ui-simplification-guidelines.md](../design/ui-simplification-guidelines.md)，并在 [AGENTS.md](../../AGENTS.md) 建立引用约束。
- 精简 `Toast`、`EmptyState`、`Onboarding.tsx`、`NativeMenuBarPopover.tsx`、`CustomProtocolModal.tsx` 与各页面标题/说明。
- 对 `app/src/pages`、`app/src/components`、`app/src/onboarding` 执行防回流正则扫描（匹配 `Stage [0-9]`、`阶段 0`、`绝不伪造`、`严禁回写`、`不注入模拟`、`不展示模拟`、`POST /api/`、`GET /api/`、`消费者：`、`PolicyEvaluator`、`SkillRuntime`、`ToolRuntime`、`PluginHost`、`request_modified=`、`usage.quality=`）：界面可见区域 **0 命中**（仅 `Onboarding.tsx` 源码注释保留 5 处接口步骤注释）。

## 5. Before / After 视觉对比

以下截图均采集自连接真实 `qioqio-daemon` 的本地桌面窗口：

| 页面 / 视角 | 优化前（Before） | 优化后（After） |
| --- | --- | --- |
| 总览 | ![before-home](assets/ui-simplification/before/01-home.png) | ![after-home](assets/ui-simplification/after/01-home.png) |
| Agents | ![before-agents](assets/ui-simplification/before/02-agents.png) | ![after-agents](assets/ui-simplification/after/02-agents.png) |
| 能力中心 | ![before-capabilities](assets/ui-simplification/before/03-capabilities.png) | ![after-capabilities](assets/ui-simplification/after/03-capabilities.png) |
| 模型供应商 | ![before-providers](assets/ui-simplification/before/04-providers.png) | ![after-providers](assets/ui-simplification/after/04-providers.png) |
| 路由规则 | ![before-routing](assets/ui-simplification/before/05-routing.png) | ![after-routing](assets/ui-simplification/after/05-routing.png) |
| 请求监控 | ![before-traffic](assets/ui-simplification/before/06-traffic.png) | ![after-traffic](assets/ui-simplification/after/06-traffic.png) |
| 请求详情抽屉（4-Tab 收敛） | — | ![after-drawer](assets/ui-simplification/after/06b-traffic-drawer.png) |
| 网络与接入 | ![before-diagnostics](assets/ui-simplification/before/07-diagnostics.png) | ![after-diagnostics](assets/ui-simplification/after/07-diagnostics.png) |
| 诊断与代理恢复（深色态） | — | ![after-recovery](assets/ui-simplification/after/07b-diagnostics-recovery.png) |
| 偏好设置 | ![before-settings](assets/ui-simplification/before/08-settings.png) | ![after-settings](assets/ui-simplification/after/08-settings.png) |
| 偏好设置（全局字号调节） | — | ![after-settings-font](assets/ui-simplification/after/08b-settings-dark.png) |

实机截图检查期间发现并顺手修复了两处细节：`总览` 最近请求表格末尾 `耗时` 列宽由 `78px` 增至 `92px` 并加 `whitespace-nowrap`（避免 `1203.2 s` 换行），以及 `Agents` 列表 `类型与接入` 列加宽至 `195px` 并加 `truncate overflow-hidden whitespace-nowrap`（消除 `Claude Code` 行与下一列文字重叠）。

## 6. 保留的关键能力与安全边界

- **路由与权限语义完整保留**：Agent 策略保持 `Allow / Ask / Deny / Inherit`；Skills / Tools / MCP 与外部 Agent 路径的只读/托管边界不变；Web Agent 注册开关与 HTTPS 内容解析开关继续独立分离；MCP 保留「授权连接 → 启用 → 连接 → 工具权限」四段控制。
- **代理与安全边界完整保留**：紧急恢复原始代理与三路冲突仲裁卡片继续位于 `网络与接入 → 诊断`；系统托盘快速菜单、请求监控右键快捷加入 LLM 注册表及自定义 Web/LLM JSON 协议弹窗导入导出完整保留；费用/额度未知时继续诚实展示 `Unknown` 或 `未知`（绝不伪造 `0` 或免费）；请求正文默认折叠与凭据脱敏逻辑完整保留；全局 `--qq-font-scale` 缩放机制完整保留。

## 7. 验证结果

### 7.1 静态构建、类型与单元测试（最终修改后全量通过）

- **TypeScript 类型检查 (`cd app && npx tsc --noEmit`)**：退出码 0，0 报错。
- **前端单元测试 (`cd app && bun test`)**：19 个测试文件、**71 项测试全部通过**（含更新后的 `tests/hashRouting.test.ts`，以及 `requestMonitor.test.ts`、`catalogFilters.test.ts`、`subscriptionFormatting.test.ts`、`menuBarState.test.ts`、`fontScale.test.ts` 等核心回归测试）。
- **生产前端构建 (`cd app && pnpm run build`)**：2930 个模块打包成功（Vite 7.3.8）。

### 7.2 桌面端实机 GUI 验证

- 通过 `./packaging/dev-app.sh` 启动真实 `qioqio-app`（连接运行中 `qioqio-daemon` PID `22844`，`127.0.0.1:18082`，`apiRevision: 13`）。
- 实机遍历全部 8 个主页面、Capabilities 多 Tab 切换、请求详情 4-Tab 抽屉打开与关闭、`网络与接入` 4 个 Tab 切换、主题浅/深切换及全局字号预设调节，日志无前端异常，并完成上述 Before/After 截图目视核验。

### 7.3 正式应用打包与运行态核验

- 执行 `CARGO_HOME=/Volumes/data/cargo_home CARGO_INCREMENTAL=0 RUSTC_WRAPPER= CARGO_NET_OFFLINE=true ./packaging/build-app.sh`：退出码 0，生成 `/Volumes/data/git/qioqio/target/pack/qioqio-unsigned-dev-aarch64-apple-darwin-20261125-194656/QioQio.app`（`9.87 MiB`），红线扫描全部通过（`VERIFY: PASS`）。
- 核验 `http://127.0.0.1:18082/api/health` 返回 `status: "ok"`，且本机仅存在单一 `qioqio-daemon` 进程（PID `22844`）。

## 8. 后续说明与未包含事项

- 本轮仅修改前端 UI 与设计/验收文档，未修改 Rust 后端（`crates/`）与 API 契约，亦按要求未执行 `git commit`、`git push` 或安装覆盖系统代理配置。
- `app/src/pages/` 仍保留少量长文件，本轮以布局与文案减法为主，未做额外无必要的多文件拆分；后续新增页面或功能应持续遵循 `docs/design/ui-simplification-guidelines.md`。
