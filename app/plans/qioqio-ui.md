# QioQio UI 重设计 — 交互式原型实施计划

## 0. 目标与交付物

在这个空的 React 19 + Vite 8 + Tailwind v4 脚手架里，做出一个**可交互的 QioQio macOS 桌面工具原型**，全部使用模拟数据：

1. **Make 实时预览**：React 应用（`src/`）。
2. **单文件 HTML**：仓库根目录的 `qioqio-prototype.html`，由 `pnpm build:prototype` 生成，JS/CSS 全部内联，不依赖网络、字体 CDN 或路由，`file://` 下可直接打开。
3. **设计说明**：仓库根目录的 `DESIGN.md`（中文），通过 `?raw` 导入，并在原型内的“设计说明”页渲染。两边**来自同一份内容**。
4. 界面语言：中文界面，技术术语保留英文（Gateway、Provider、Agent、Endpoint、Token）。
5. 对比基线：brief 里描述的方案（首页横向 Dock 图标 + 右键菜单 + 点击后打开侧边策略面板）。没有其他现有设计可参考。

验收标准：第 9 节列出的 7 个核心任务都能在原型里实际操作完成；支持浅色/深色；窄窗口（约 760px）到宽窗口（1600px 以上）都能正常使用；单文件 HTML 离线可用。

---

## 1. 设计立场（回答 brief 第 9 节的 9 个问题）

以下结论同样写进 DESIGN.md，并展开说明理由。

1. **Dock 的位置**：放在首页内容区最上方，紧贴窗口工具栏下面。它是首页的主角，Gateway 状态则收进工具栏。
2. **横向图标是不是最佳方案？** 在 Agent 数量 ≤ 约 10 个时，它适合“认出并选中”。但它有两个问题：难以按名字查找，状态信息密度低。因此保留横向 Dock，同时补三样东西：
   - Dock 右端的**搜索/筛选框**（⌘K 也能调出）；
   - 每个图标下方显示**策略标签**，策略不需要打开面板就能看到；
   - **“全部 Agent”入口**，进入表格形式的完整管理页。
3. **点击 Agent 后**：在右侧打开**固定 Inspector 面板**（类似 Xcode、Finder 的“显示简介”），不用 Popover。理由有三：
   - 编辑策略要选模型、Provider、备用 Provider，Popover 容易被误关；
   - 面板常驻，用户能确认“已保存、已生效”；
   - 不会挡住下方的最近活动。
   
   窗口宽度小于 1080px 时，Inspector 改为浮层抽屉。
4. **右键菜单和 ··· 按钮**：共用**同一份菜单定义**（`buildAgentMenu(agent)`），分别渲染为 ContextMenu 和 Menu。菜单第一组是策略单选（当前项打勾），这样常见切换不用打开面板。
5. **Agent 很多时**：
   - 分组：置顶 | 活跃 | 其他，组之间用细分隔线隔开（参照 macOS Dock 的分隔线）；
   - 水平滚动，两侧有渐隐遮罩和翻页按钮；
   - 搜索框可即时过滤；
   - 可以“从 Dock 隐藏”，被隐藏的 Agent 仍在完整管理页里；
   - “未知来源”图块和“+”始终固定在最右端，不随滚动移出视野。
6. **三种状态分开显示，用三个不同的视觉通道**：
   - **进程**：图标正下方的小圆点，与 macOS Dock 的运行指示点含义一致。有点表示运行中，没有点表示未运行。
   - **流量**：图标右上角的徽标。最近 60 秒内有请求时，显示蓝色数字和一圈轻微的脉冲环；1 小时内有请求时为灰色数字；没有可观测流量时不显示。
   - **路由策略**：名称下方的一行文字标签，例如“→ sonnet-4.5”“继承默认”“保持原模型”“透传”“已绕过”。覆盖了默认策略时加浅色底。
   - 发现来源（已安装应用 / CLI / 手动添加）和归因可信度显示在悬停卡片和 Inspector 中。
7. **Gateway 控制区**：只占工具栏的一行（约 52px）。左侧是总开关“接管”，右侧并排三个状态胶囊：Gateway、系统代理、网络，每个都有独立的点和文字。点击胶囊会打开详情 Popover，里面有“诊断”和“恢复原始代理”。
   - 出现异常时，在工具栏下方插入一条**异常横幅**，带有恢复按钮。
   - 窄窗口下三个胶囊合并为一个，但内部保留三个独立的点，不会退化成一个绿灯。
8. **请求活动与网络状态**：
   - 首页下半部分是紧凑的最近请求表（实时追加，可暂停）。选中 Agent 后，表格可以切换为“仅此 Agent”。
   - 网络状态只出现在工具栏胶囊和异常横幅里，首页**不放 KPI 卡片**，只在表格底部放一行摘要（“今日 1,284 次 · 错误率 0.8% · 查看用量 →”）。
9. **既简单又有足够的高级控制**：
   - 首页的快捷策略只是路由规则列表中“Agent 规则”的一个视图；
   - Inspector 里提供“在路由规则中查看”入口；
   - 如果有更高优先级的规则覆盖了该 Agent，Inspector 会显示警告。
   - 高级能力全部放在独立页面，用“列表 + 抽屉”方式编辑。

### 关键概念：保持原模型 / 透传 / 绕过（brief 4.3 要求区分）

每个策略在选择器里都显示一组**三项能力**：经过 Gateway / 解析请求 / 改写模型。

| 策略 | 经过 Gateway | 解析请求（记录模型和 Token） | 改写模型/Provider |
|---|---|---|---|
| 继承默认 | 取决于默认策略 | 取决于默认策略 | 取决于默认策略 |
| 指定模型 | ✓ | ✓ | ✓（目标模型、Provider、可选备用） |
| 保持原模型 | ✓ | ✓ | ✗（发往原始上游） |
| 透传（隧道直通） | ✓ | ✗（不解密，只记录连接元数据：主机、字节数、时长） | ✗ |
| 绕过 Gateway | ✗（不进入 Gateway，请求记录中不再出现） | ✗ | ✗ |

“绕过”能不能用，取决于 Agent 的**接入方式**：
- **CLI + 环境变量接入**：可以直接绕过（不再注入 `HTTPS_PROXY` 或 Base URL）。
- **系统代理接入的应用**：系统代理无法按进程设置例外，所以这个选项禁用，并说明原因，同时提供两个替代：“改用透传”，或“按域名加入绕过列表 →”（跳到 Agent 与接入页的绕过列表）。

### 策略生效闭环

- 修改后**立即保存**。Inspector 底部状态行显示“✓ 已保存 14:02:31 · 对新请求生效 · 2 个进行中的请求按原策略完成”。
- 同时弹出 Toast，带“撤销”。
- 模拟器产生该 Agent 的下一个请求时，状态行更新为“✓ 已验证：14:02:40 的请求已命中新策略”，并可以点击查看这条请求。

---

## 2. 信息架构

窗口结构：模拟 macOS 菜单栏（24px）→ 窗口（交通灯 + 统一工具栏）→ 左侧 Source List 侧边栏 + 内容区（+ Inspector）。

侧边栏（快捷键 ⌘1–⌘7）：
1. **控制中心**（首页）
2. **请求记录**：分为“请求 | 用量”两个标签
3. **路由规则**
4. **模型与上游**
5. **Agent 与接入**
6. **网络诊断**：异常时显示红/橙色标记
7. **设置**：⌘, 也能打开

侧边栏底部另有：
- 分隔线以下的 **设计说明** 入口；
- **原型演示** 菜单，标明“仅原型”，用来切换场景（见第 6 节）。

全局元素：
- ⌘K 快速跳转，可搜索 Agent、页面，或直接切换策略；
- Toast；
- 共享的请求详情抽屉；
- 首次启动引导（Sheet 形式）。

---

## 3. 技术方案

### 依赖（安装时用 `pnpm add` 取最新版本）
- `@base-ui/react`：shadcn/ui 的 Base UI 版本底座，用其中的 Menu、ContextMenu、Popover、Dialog、Select、Switch、Tabs、Tooltip、ScrollArea 等。组件以 shadcn 风格封装在 `src/components/ui/`。如果包名或某个 API 和预期不同，以安装后包内的类型定义为准。
- `lucide-react`：图标。
- `zustand`：状态管理。
- `@tanstack/react-table`：请求记录表。
- `clsx`：拼接 class。
- dev 依赖 `vite-plugin-singlefile`：生成单文件 HTML。如果它和 Vite 8/rolldown 不兼容，就在 `vite.prototype.config.ts` 中写一个约 30 行的自定义 `generateBundle` 插件，把入口 chunk 和 CSS 内联进 `index.html`（设置 `cssCodeSplit: false`、`assetsInlineLimit` 设为很大、关闭代码分割、不使用动态 import）。
- **有意不引入**：
  - **ECharts**：会让单文件体积增加约 1MB。用量页改用手写的轻量 SVG 柱状图，DESIGN.md 里注明正式版会用 ECharts。
  - **TanStack Query**：模拟数据不需要。DESIGN.md 里说明，正式版用 Query 管理 daemon IPC 的数据，用 Zustand 管理本地 UI 状态。

### 构建
- 新增 `vite.prototype.config.ts`：只包含 react、tailwindcss、singlefile 三个插件，不使用 figma 插件，`base: './'`，输出目录 `dist-prototype/`。
- 在 `package.json` 中加入脚本 `"build:prototype": "vite build --config vite.prototype.config.ts && node -e \"require('fs').copyFileSync('dist-prototype/index.html','qioqio-prototype.html')\""`。
- 把 `dist-prototype/` 加入 `.gitignore`。`qioqio-prototype.html` 需要提交。
- 不使用路由库。页面导航放在 Zustand 状态里，并同步到 `location.hash`（失败时忽略），这样 `file://` 下也能正常工作。
- 现有的 `vite.config.ts` 保持不变。

### 主题与视觉规范（`src/index.css`）
- 顺序：先 `@import 'tailwindcss';`，再写 `@custom-variant dark (&:where(.dark, .dark *));`，然后用 `@theme` 定义 CSS 变量 token。
- 颜色参照 macOS 系统色：
  - accent `#007AFF` / 深色 `#0A84FF`
  - green `#34C759` / `#30D158`
  - orange `#FF9500` / `#FF9F0A`
  - red `#FF3B30` / `#FF453A`
- 表面层级：window、sidebar（半透明 + `backdrop-blur`）、content、raised、separator。浅色和深色各一套。
- 字体：`-apple-system, BlinkMacSystemFont, "SF Pro Text", "PingFang SC", "Helvetica Neue", system-ui`，等宽字体用 `ui-monospace, "SF Mono", Menlo`。基础字号 13px（macOS 标准），次要文字 11–12px。
- 控件高度 22/28px，圆角 6px，窗口圆角 12px。
- 动画 120–180ms ease-out，遵守 `prefers-reduced-motion`。
- 主题选项：跟随系统（默认，监听 `matchMedia`）/ 浅色 / 深色。在设置页和工具栏都能快速切换。
- 全局元素样式放在 `@layer base` 里。

### 响应式断点
| 宽度 | 侧边栏 | Inspector | Dock | 工具栏状态 |
|---|---|---|---|---|
| ≥1280 | 220px，带文字 | 固定 340px | 图标 56px | 三个独立胶囊 |
| 1080–1280 | 只显示图标，56px | 固定 320px | 56px | 三个胶囊（只显示短文字） |
| 760–1080 | 隐藏，通过工具栏按钮呼出浮层 | 右侧浮层抽屉 | 图标 44px | 合并为一个胶囊，内含三个点 |

最近请求表在窄宽度下按优先级隐藏列：先隐藏 Provider，再隐藏延迟。

### 无障碍与键盘
- Dock 使用 `role="toolbar"` 和 roving tabindex：←/→ 移动，Enter/Space 选中，Shift+F10 或 ContextMenu 键打开菜单，P 置顶。
- 所有图标按钮都有 aria-label 和 Tooltip。
- 状态不只靠颜色区分，每种状态都有对应文字或图形。

---

## 4. 文件结构

```
DESIGN.md                       设计说明（中文，也用于原型内渲染）
qioqio-prototype.html           构建产物（提交到仓库）
vite.prototype.config.ts
src/
  main.tsx, App.tsx, index.css
  data/types.ts                 Agent / Strategy / Rule / Provider / Model / Request / DiagEvent 类型
  data/mock.ts                  种子数据
  lib/routing.ts                resolveRoute()、策略元数据（标签、能力三项）、规则匹配
  lib/simulator.ts              请求生成器（基于 resolveRoute）
  lib/format.ts                 时间、延迟、Token 格式化
  lib/markdown.tsx              极简 Markdown 渲染（标题、段落、列表、表格、粗体、行内代码、代码块）
  store/useQio.ts               Zustand：全部状态、操作、模拟定时器
  components/ui/                button, switch, select, menu(+context-menu), popover, dialog/sheet,
                                drawer, tabs/segmented, badge, tooltip, toast, input, kbd, status-dot
  components/shell/             MacMenuBar, MenuBarExtra（菜单栏下拉）, Window, Toolbar, Sidebar,
                                GatewayStatus（胶囊 + Popover）, IncidentBanner, ClosedWindowView,
                                CommandPalette, DemoMenu
  components/agents/            AgentIcon（SVG 图块）, AgentDock, DockTile, agentMenu.ts（共享菜单定义）,
                                AgentMenu（渲染为 Context/Dropdown）, AgentInspector, StrategyPicker,
                                CapabilityRow, AddAgentDialog
  components/requests/          RecentRequests, RequestTable, RequestDrawer
  pages/                        Home, Traffic, Routing, Providers, Agents, Diagnostics, Settings, DesignNotes
  onboarding/Onboarding.tsx
```

---

## 5. 数据模型与核心逻辑

```ts
type Strategy =
  | { kind: 'inherit' }
  | { kind: 'route'; model: string; provider: string; fallbackProvider?: string }
  | { kind: 'keep' }
  | { kind: 'passthrough' }      // 隧道直通，不解密
  | { kind: 'bypass' };          // 不进入 Gateway

type Agent = {
  id; name; kind: 'app' | 'cli' | 'custom' | 'unknown';
  discovery: 'installed-app' | 'cli-found' | 'manual' | 'unattributed';
  path: string;                         // /Applications/Cursor.app 或 ~/.local/bin/claude
  access: 'system-proxy' | 'env-proxy'; // 决定“绕过”是否可用
  process: { running: boolean; pids: number[]; lastSeen?: number };
  traffic: { last60s: number; lastHour: number; lastRequestAt?: number };
  attribution: 'high' | 'medium' | 'unknown'; // 归因方式：进程签名 / 端点+UA 启发式 / 无法确认
  pinned: boolean; hiddenFromDock: boolean;
};

type Rule = {
  id; name; enabled: boolean; priority: number;   // 单一有序列表
  origin: 'agent' | 'custom' | 'default';          // 'agent' = 首页快捷策略写入的规则
  match: { app?: string; endpoint?: string; model?: string; process?: string }; // 条件之间为 AND，支持 * 通配
  action: Strategy;
  hits24h: number; lastHitAt?: number;
};
```

- **只有一套规则系统**：
  - 首页修改某个 Agent 的策略 = upsert 一条 `origin:'agent', match:{app:id}` 的规则；
  - 选“继承默认”= 删除这条规则；
  - 默认策略是固定在列表最后的 `origin:'default'` 规则。
  - 路由规则页编辑的也是同一个数组，所以两边自然保持同步。
- **resolveRoute(req, rules)**：取第一条已启用、且全部条件都匹配的规则，把它的动作作用到请求上，返回 `{ rule, action, actualModel, provider }`。规则页的“模拟匹配”工具和模拟器都调用这个函数。
- **覆盖警告**：如果有一条优先级更高的 custom 规则，其 `app` 为空或等于该 Agent，Inspector 会提示“规则「Opus 降级到 Sonnet」优先级更高，会覆盖匹配 claude-opus-* 的请求”。
- **模拟器**：Gateway 运行时，每 2.5–5 秒为某个正在运行的 Agent 生成一个请求，偶尔生成“未知来源”的请求。
  - 请求有 `streaming → ok / error` 的生命周期，持续 1–6 秒；
  - 路由结果在请求**开始时就确定**，所以进行中的请求不受策略修改影响；
  - 透传类请求只记录主机名、字节数和时长，模型显示为“—（未解析）”；
  - 绕过的 Agent 不产生请求记录，只增加连接计数；
  - 以上同时用来更新 Agent 的流量计数；
  - 最近请求表可以“暂停实时”。
- **种子数据**：
  - Agent：
    - Claude Code（CLI，运行中，有流量，置顶）
    - Codex（CLI，运行中，有流量）
    - Cursor（应用，运行中，过去 1 小时没有流量）
    - Gemini CLI（CLI，未运行，2 小时前用过）
    - OpenCode（CLI，已发现，从未运行）
    - Aider（CLI，未运行）
    - Windsurf（应用，已安装，未运行）
    - Zed（应用，运行中，归因可信度中）
    - 未知来源：python3 PID 8812、node PID 3301
  - Provider：Anthropic、OpenAI、OpenRouter、DeepSeek、Ollama（本地）
  - 模型和别名若干
  - 约 6 条规则
  - 约 40 条历史请求
  - 诊断事件和自动修复记录
- **持久化**：把策略、规则、置顶状态和主题写入 `localStorage`（失败时忽略）。“原型演示”菜单里提供“重置演示数据”。

### Agent 图标
不复制商标 logo，用 SVG 自绘“联想式”应用图块（macOS 圆角方形，带渐变和高光）：
- Claude Code：暖橙底 + 放射星芒
- Codex：黑底 + 白色环结
- Cursor：深灰底 + 立方光标
- Gemini：蓝紫渐变 + 四角星
- Zed、Windsurf：各自配色的抽象标记
- OpenCode、Aider、自定义 CLI：统一的终端风格图块（深色底 + `>_` + 首字母）
- 未知来源：虚线描边图块 + “?”
- 添加：虚线图块 + “+”

DESIGN.md 中说明：正式版用 `NSWorkspace` 读取 .app 的真实图标，CLI 在有品牌图标时使用品牌图标。

---

## 6. 页面与交互详细规格

### 6.1 模拟 macOS 外壳
- **顶部菜单栏**：左侧是苹果标志和“QioQio 文件 编辑 窗口 帮助”；右侧是 QioQio 状态图标（随状态变化：正常、暂停、异常）和时钟。
- **菜单栏下拉（MenuBarExtra）**，内容依次为：
  - Gateway、系统代理、网络三行状态；
  - “接管”开关；
  - 最近 3 条请求；
  - 打开主控制台；
  - 检查网络状态（运行检查，并显示结果）；
  - 恢复原始代理配置；
  - 退出 QioQio（确认框说明：将停止 Gateway，并把系统代理恢复为备份配置）。
- **交通灯**：
  - 红色：关闭窗口。显示“桌面”空状态，提示“窗口已关闭，Gateway 仍在后台运行（菜单栏可用）”，接着依次显示“打开主控制台”、“接管”开关和最近请求滚动条。实际行为取决于设置项“关闭窗口行为”。
  - 黄色：缩小，和红色效果相同。
  - 绿色：在全宽和居中窗口之间切换。
- 宽屏下窗口四周留边距，带阴影；小屏下窗口铺满。

### 6.2 工具栏（Gateway 控制区）
- **左侧**：侧边栏开关和页面标题。
- **中部/右侧**：
  - **接管开关**：
    - 开启：先显示约 1 秒“启动中…”，再依次完成三步：备份代理、写入系统代理、检查网络；
    - 关闭：立即停止，Toast 提示“已停止接管，系统代理已恢复为 Wi‑Fi 原始配置”。
  - **三个胶囊**：
    - Gateway：“运行中 · 127.0.0.1:7890 · 3h12m” / “已停止” / “端口冲突”
    - 系统代理：“已接管 · Wi‑Fi、Ethernet” / “未接管” / “被外部修改”
    - 网络：“正常 · 上游 4/5 健康” / “降级 · OpenRouter 超时” / “离线”
  - 每个胶囊的 Popover 显示详情行，并带“打开网络诊断”按钮；系统代理胶囊的 Popover 另有“恢复原始代理”。
- **最右侧**：⌘K 搜索按钮、主题切换、设置齿轮。
- **异常横幅**（位于工具栏下方，所有页面可见）：示例文案“系统代理在 14:05 被其他程序修改。QioQio 未覆盖你的新设置。”，按钮依次为【查看差异】【重新接管】【保持现状】。横幅文案和按钮随场景变化。

### 6.3 控制中心（首页）
纵向布局：
- **Agent Dock 区**：
  - 标题行：“Agent”，后面是计数“8 个已发现 · 3 个运行中”；右侧依次是搜索框、“全部 Agent →”按钮和视图选项。
  - Dock 本体，位于圆角浅底容器中：
    - 每个 DockTile 的结构：图标 → 运行点 → 名称（单行截断）→ 策略标签；
    - 选中态：图块底部有 accent 色浅底和 2px 描边，名称加粗；
    - 悬停：显示 ··· 按钮（位于图块右上，和流量徽标错开），并在 0.5 秒后弹出悬停卡片，内容为来源、路径、进程、流量、归因；
    - 选中的图块始终显示 ···；
    - 置顶组：用户可以通过菜单置顶。不做拖拽排序，避免复杂度，在 DESIGN.md 中说明。
- **下半部分：最近请求**：
  - 列：时间、应用（图标 + 名称）、原始模型、实际模型（发生改写时用 → 表示，改写处高亮）、Provider、状态（流式中 / 成功 / 错误码）、延迟；
  - 表格上方：“全部 / 仅 Claude Code”分段控件和“暂停实时”按钮；
  - 表格底部：摘要行；
  - 点击行打开请求详情抽屉。
- **右侧：Agent Inspector**：
  - **头部**：大图标、名称、来源标签、路径（等宽字体，可复制）、···。
  - **状态三行**，每行有独立的图标和文字：
    - 进程：运行中 · PID 4121 等 2 个进程
    - 流量：最近 60 秒 3 次 · 最后请求 14:02:40
    - 识别：进程签名匹配 · 可信度高
  - **路由策略（StrategyPicker）**：5 个单选行，每行显示名称、一句说明和能力三项图标。
    - 继承默认：显示“当前默认：保持原模型”；
    - 指定模型：展开后有三个 Select——目标模型（按 Provider 分组，显示别名）、Provider（自动带出，也可以改）、备用 Provider（可选）——外加一条兼容性说明“仅改写兼容协议请求（Anthropic Messages / OpenAI Chat）”；
    - 绕过：条件不满足时禁用，并给出原因和替代方案。
  - **覆盖警告**（有冲突时显示）。
  - **状态行**：已保存 / 已验证，并显示“规则 #3 · 在路由规则中查看 →”。
  - **底部链接**：查看此 Agent 的请求记录、编辑 Agent。
- **未知来源图块的 Inspector**：列出未归因的进程和请求来源，例如“python3 · PID 8812 · 37 次请求 → api.openai.com”。
  - 可以给“所有未知来源”设一个策略（写入 `match:{app:'unknown'}` 规则）；
  - 也可以“为 python3 创建 Agent”。
- **添加 Agent 对话框**：名称、类型（应用 / CLI）、路径（模拟的“选择…”按钮）、识别规则（Bundle ID / 可执行文件名 / 进程参数包含）。添加后图块进入 Dock 并被选中。

### 6.4 Agent 菜单（右键和 ··· 共用）
```
路由策略
  ○ 继承默认（保持原模型）
  ● 指定模型 ▸  claude-sonnet-4.5 · Anthropic   ← 子菜单：最近用过的 4 个模型 + “选择其他模型…”（打开 Inspector）
  ○ 保持原模型
  ○ 透传（不解密）
  ○ 绕过 Gateway            （不可用时置灰并显示原因）
───
置顶 / 取消置顶
查看请求记录
在路由规则中查看
───
编辑 Agent…
从 Dock 隐藏
```
在菜单里切换策略也会立即保存，弹出 Toast，并同步到 Inspector。

### 6.5 请求记录（请求 | 用量）
- **请求**：
  - 工具栏：搜索（应用、模型、主机）；筛选下拉，包括应用、模型、Provider、状态（成功 / 错误 / 流式中 / 透传）；“仅改写过的请求”开关；实时/暂停开关；“正文未保存”隐私徽标。
  - TanStack Table 列：时间、应用、Endpoint、原始模型 → 实际模型、Provider、命中规则、状态、延迟、TTFT、Token（输入/输出）。支持排序。
- **请求详情抽屉**（全局共享），分 4 个标签：
  - Overview：时间线条，依次为接收、路由、上游连接、首 Token、完成；
  - Routing：逐条显示规则评估过程，标出命中项；如果备用 Provider 被触发，单独说明；
  - Usage：输入/输出/缓存 Token，以及按 Provider 单价估算的成本；
  - Diagnostics：错误原因、上游状态码、重试记录、TLS 解析状态。
  
  请求正文区域显示“默认不保存正文。可在设置 › 隐私中临时开启调试捕获”。
- **用量**：时间范围分段（今天 / 7 天 / 30 天），按 Agent 堆叠的 SVG 柱状图，以及“Agent × 模型”Token 表。

### 6.6 路由规则
- 顶部是默认策略行：“所有未匹配请求 → [StrategyPicker 紧凑版]”。
- 规则有序列表，列为：拖拽柄、上下移动按钮、#优先级、名称（agent 规则带图标和“来自控制中心”标签）、匹配条件标签、动作、24h 命中数和最后命中时间、启用开关、···。
- 顶部有“新建规则”按钮。
- 编辑抽屉：
  - 名称；
  - 匹配条件（应用、进程、Endpoint、原始模型，条件之间为 AND，支持 `*`）；
  - 动作，复用 StrategyPicker；
  - 底部“模拟匹配”：输入应用、模型和 Endpoint，即时显示命中哪条规则以及最终结果。
- 页头说明：“控制中心的 Agent 策略就是这里的 Agent 规则。”

### 6.7 模型与上游
- 主从布局：
  - **左侧** Provider 列表：健康点、名称、协议、p50 延迟、错误率；
  - **右侧**详情：
    - Base URL；
    - 协议（Anthropic Messages / OpenAI Chat / OpenAI Responses / Gemini / OpenAI 兼容）；
    - API Key（显示“已存储于 macOS 钥匙串 · 更新于 …”，提供【替换】【移除】，从不显示明文）；
    - 健康卡片：延迟迷你折线（SVG）、错误率、最后检查时间；
    - 模型表：模型 ID、别名、上下文长度、启用开关，可添加别名；
    - 【测试连通性】：模拟约 1.2 秒，然后显示成功（含延迟）或失败（含原因）。
- 添加 Provider 对话框：从预设模板选择，或选“自定义 OpenAI 兼容”。

### 6.8 Agent 与接入
- 页头横幅：“Agent 列表用于识别和设置策略，**不是**接管白名单。所有经过 Gateway 的请求都会按规则处理。”
- 4 个标签：
  - **Agent**：表格，列为图标、名称、来源、路径、接入方式、进程状态、识别方式和可信度、策略、置顶、Dock 显示，外加“重新扫描”按钮和“添加 Agent”。
  - **未知来源**：进程名、PID、请求数、目标主机。操作有：创建 Agent、归入已有 Agent、忽略。
  - **Endpoint 白名单**：Gateway 会解析的 LLM 主机，列为主机、协议、启用开关，支持添加。
  - **绕过列表**：不经过 Gateway 的域名或 CIDR，写入系统代理例外。说明“适用于证书固定、不兼容协议的应用”，并预置 `*.apple.com`、`*.icloud.com`、`localhost`。

### 6.9 网络诊断
- **状态总览**，每行都有状态和说明：
  - Gateway 进程（PID、端口、运行时长、daemon 独立于窗口）；
  - 系统代理：每个网络服务（Wi‑Fi、Ethernet）的“当前值 / 期望值”对比；
  - 原始配置备份：保存时间、内容摘要，可展开查看完整快照；
  - HTTPS 解析证书：已信任 / 未信任；
  - 上游健康：5 个 Provider。
- **【运行检查】**：依次检查端口监听、代理写入一致性、DNS、上游 TLS、测试请求，逐项显示转圈 → ✓ / ⚠。
- **最近故障**：时间线。
- **自动修复记录**：例如“14:03 检测到 Gateway 无响应 → 已自动临时恢复系统代理 → 14:03:20 Gateway 重启后重新接管”。
- **恢复区**：
  - 醒目的【恢复原始代理配置】按钮，确认对话框里显示差异（当前 → 恢复后），按网络服务列出；
  - 外部修改冲突场景下给出三个选项：
    1. 保留新设置并停止接管（推荐）；
    2. 基于新设置重新接管（更新备份）；
    3. 恢复到旧备份。
  
  对应 brief 5.5 第 4 条：不直接覆盖用户的新设置。
- **说明卡**：系统代理接管的局限，包括证书固定、不遵循系统代理的应用、非 HTTP 协议；以及无法解析时会安全透传。

### 6.10 设置
采用 macOS 系统设置风格：分组卡片，左侧标签、右侧控件。
- **通用**：开机启动、关闭窗口时（隐藏到菜单栏 / 退出并恢复代理）、外观、菜单栏图标。
- **网络**：接入方式（系统代理 / 仅 CLI 环境变量）、监听端口、监听地址（仅 127.0.0.1，不可编辑并说明原因）、HTTPS 解析证书管理。
- **隐私与日志**：保存请求正文（默认关闭，可开启 24 小时调试捕获）、日志保留天数、脱敏 API Key 和 Authorization。
- **高级**：默认折叠，包含上游超时、重试次数、最大并发、遥测（关闭）。
- **配置**：导出（模拟下载 JSON，不含密钥）、导入、重新运行首次引导。

所有设置都要真正生效：
- 关闭窗口行为决定红色交通灯的效果；
- 外观决定主题；
- 接入方式决定各 Agent 的 access 和“绕过”是否可用；
- 端口显示在 Gateway 胶囊上；
- 保存正文开关决定请求详情的提示文案。

### 6.11 首次启动引导（Sheet）
左侧是 7 步列表，右侧是内容，底部有【上一步】【继续】，每步可跳过的地方标明。
1. **检查 macOS 环境**：版本、网络服务、权限（模拟逐项打勾）。
2. **检查 Gateway 和端口**：daemon 已安装、7890 端口可用。模拟冲突时可以“自动改为 7891”。
3. **选择接入方式**：
   - 系统代理（推荐）：同时提示安装并信任本地证书才能解析 HTTPS；
   - 仅 CLI 环境变量。
   
   这一步**明确说明局限**：证书固定、不遵循系统代理、不兼容协议的应用会被透传或无法被接管。
4. **保存原始系统代理配置**：展示快照内容，并说明恢复方式。
5. **配置第一个 Provider**：从预设中选择，填写 API Key，提示“将存入钥匙串”。
6. **执行测试请求**：显示“请求 → Gateway → Provider”的动画时间线和结果。
7. **启用 Gateway**：总结已完成的配置，点击【启用接管】，然后进入控制中心。

引导在以下情况下出现：首次访问（`localStorage` 中没有标记，自动弹出，右上角可关闭）、演示菜单触发、设置中触发。

### 6.12 原型演示菜单（侧边栏底部，标注“仅原型”）
场景切换：
- 一切正常；
- 上游 Provider 故障（OpenRouter 超时，网络胶囊显示降级，相关请求出错，自动切到备用 Provider）；
- 系统代理被外部修改（冲突横幅）；
- Gateway 无响应（自动修复流程演示）；
- Gateway 已停止。

其他操作：首次启动引导、模拟“新发现 Agent”（Dock 中出现新图块和提示）、重置演示数据。

---

## 7. DESIGN.md 内容大纲（中文）
1. 产品定位与核心使用场景（打开 → 找 Agent → 切策略 → 确认生效 → 看请求 → 故障恢复）
2. 信息架构图（文字树）和导航原则
3. 首页布局与理由，包括 Gateway 控制区为什么只占一行
4. Agent Dock 交互规范：状态三通道、排序、分组、滚动、搜索、键盘操作、悬停卡片、添加流程
5. 右键菜单和 ··· 的统一方式；Inspector 与 Popover 的取舍
6. 策略模型：五种策略、能力三项表、绕过可用条件、单一规则系统与优先级、生效闭环
7. Agent 发现与归因：五种发现状态、可信度、未知来源
8. 各页面布局要点
9. 菜单栏和窗口关闭行为；首次引导
10. 系统代理安全：备份、恢复、外部修改冲突、无法解析时透传
11. 设计取舍与潜在问题，包括：
    - Dock 不支持拖拽排序；
    - 系统代理无法按进程绕过；
    - 归因不可靠时的误判；
    - HTTPS 解析需要信任证书带来的信任成本；
    - 规则优先级覆盖可能让人困惑；
    - 首页实时表格的性能；
    - 窄窗口下 Inspector 变为抽屉后的可发现性；
    - 原型用 SVG 代替 ECharts，以及未使用 TanStack Query。
12. **与现有 Agent Dock 方案的对比**（基线为 brief 描述的方案），分“改进 / 牺牲 / 为什么更好”三栏，至少包括：
    - 状态拆成三个视觉通道；
    - 策略标签直接显示在 Dock 上；
    - 菜单定义统一并带策略单选；
    - 搜索、分组、固定尾部图块；
    - “生效已验证”闭环；
    - 透传和绕过按能力区分，并根据接入方式决定是否可用；
    - 首页快捷策略就是路由规则；
    - 状态分开显示，异常时显示横幅。
    
    牺牲的部分：图标更小、Dock 不能拖拽排序、Inspector 占用横向空间、窄屏下多一次点击、首页不展示统计。

---

## 8. 实施步骤
1. `pnpm add @base-ui/react lucide-react zustand @tanstack/react-table clsx`，`pnpm add -D vite-plugin-singlefile`。安装后阅读 `@base-ui/react` 的导出和类型，确认 Menu、ContextMenu、Popover、Dialog、Select、Switch、Tabs、Tooltip 的 API。
2. 写 `index.css` 中的主题 token 和 base 样式，以及 `components/ui/` 的基础组件。
3. 写 `types.ts`、`mock.ts`、`routing.ts`、`simulator.ts`、`useQio.ts`，先跑通状态和规则逻辑。
4. 外壳：菜单栏、窗口、工具栏、侧边栏、状态胶囊、横幅、关闭窗口视图、⌘K、Toast、演示菜单。
5. 首页：Dock（含菜单、悬停卡片、键盘操作、滚动）、Inspector、StrategyPicker、最近请求、请求详情抽屉、添加 Agent。
6. 其余页面：请求记录与用量、路由规则、模型与上游、Agent 与接入、网络诊断、设置。
7. 首次引导。
8. DESIGN.md、`markdown.tsx`、设计说明页。
9. `vite.prototype.config.ts`、`build:prototype` 脚本、`.gitignore`，生成 `qioqio-prototype.html`。
10. 用 `pnpm format` 格式化。

## 9. 验证
- `pnpm build` 和 `pnpm build:prototype` 都能成功；`npx tsc --noEmit -p .`（如果 tsconfig 支持）没有类型错误。
- 用 Make 预览浏览器工具（user_preview_*）逐项走查，并截图检查浅色/深色和 3 个断点：
  1. 打开 → Dock 可见，按“运行且有流量 → 最近使用 → 其他”排序；
  2. 搜索 “gem” 能过滤出 Gemini CLI；按键盘 ←/→ 能移动选择；
  3. 点击 Claude Code 后 Inspector 打开；改为指定模型 gpt-5 · OpenAI 后显示“已保存”，随后显示“已验证”，最近请求中出现对应的改写；
  4. 右键 Codex → 选“保持原模型”，Toast 出现、撤销可用；用 ··· 打开的菜单与右键菜单内容相同；
  5. Cursor（系统代理接入）的“绕过”项禁用，并显示原因和替代方案；
  6. 路由规则页能看到首页写入的 Agent 规则，在这里修改后回到首页同步更新；“模拟匹配”结果正确；
  7. 切换到“系统代理被外部修改”场景：横幅出现，诊断页出现三个选项，恢复确认框显示差异；
  8. 点击红色交通灯显示后台运行视图，能从菜单栏重新打开；
  9. 首次引导 7 步能走完；
  10. 设置项真实生效（主题、关闭行为、接入方式、端口）。
- 用 `file://` 打开 `qioqio-prototype.html`（可在无头浏览器中，或检查产物里没有外部 URL 和 `src=` 资源引用），确认离线可运行。

## 10. 范围之外
不做真实后端、Tauri 集成、真实的系统代理或钥匙串操作；不做 AI 自动选模型；不做可视化编排；不保存 Prompt；不做 Dock 拖拽排序。
