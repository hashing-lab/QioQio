# Desktop 模块对账与修复清单

原本正常 ✅　孤岛或漏接已修复 🔧

## 共享装配器

| 项目 | 排查前 | 修复与定位 |
| --- | --- | --- |
| 原生会话入口 | 🔧 Desktop 走 **chat --print**，stdin 关闭。它和交互 CLI 共用插件装配函数，但绕过了交互控制器、权限握手和用户输入解析。 | 本地 Desktop 通过双向 NDJSON 使用 **chat --ui desktop-stdio**。它与交互 CLI 共用五层配置加载、InteractiveSessionController 和插件装配器。[CLI 入口](../crates/cli/src/interactive/mod.rs#L194) · [会话启动](../crates/cli/src/interactive/controller_spawn.rs#L81) · [装配器](../crates/cli/src/wiring/assembly.rs#L136) |
| 会话所有权 | 🔧 Desktop 保存的场景 ID 兼作下一轮的 --profile，UI 可以先于宿主显示切换成功。 | 宿主持有规范化事件日志锁。场景、用户锁和显式读授权随会话持久化。每个子进程恢复同一逻辑会话，Desktop 从回执更新徽章并在子进程退出后执行排队输入。[宿主状态](../crates/cli/src/interactive/hosted_state.rs#L22) · [协议](../crates/daemon/src/local_session.rs#L18) · [Desktop 子进程](../crates/desktop/src/state/live_turn/runner.rs#L71) |
| KV cache | ✅ 原生模型构建已使用 PrefixStabilityGuard。 | Desktop 预挂静态工具目录。场景、权限、技能和终端提示通过工具掩码或动态消息生效。对等性测试比较了同一会话跨场景及跨子进程的请求前缀哈希。[装配顺序](../crates/cli/src/wiring/assembly.rs#L265) · [动态策略](../crates/cli/src/policy/runtime_policy.rs#L300) · [前缀守卫](../crates/cli/src/wiring/llm.rs#L237) |

## M01–M13

下表中的「已修复」指本地原生 Desktop 路径。六个场景共用一组注册入口，活跃模块以宿主回执为准。

| 模块 | 排查前 | 结果与定位 |
| --- | --- | --- |
| M01 精确搜索 | 🔧 基础 audited_rg 可用，专业搜索工具随初始装配配置变化。 | 一次注册搜索工具，按场景控制 AST 工具可见性。[assembly.rs](../crates/cli/src/wiring/assembly.rs#L298) |
| M02 渐进技能 | 🔧 已有技能插件，Desktop 附件芯片没有统一激活标记，场景切换可能保留工作区技能的解锁状态。 | 芯片和原始输入交给同一激活器，复用 force_enable、SHA256、unlock_tools 和 forbid_cmd_regex。隔离时重扫目录并剔除已离开目录的技能契约。[输入转换](../crates/desktop/src/state/app_state/composer_and_handoff/submission.rs#L136) · [技能钩子](../crates/plugins/src/m02_progressive_skills/mod.rs#L504) |
| M03 延迟工具 | 🔧 切出 minimal 后，延迟工具插件可能没有实际挂载。 | 工具搜索与策略读取同一注册表。模块启停和工具解锁通过动态掩码实施。[assembly.rs](../crates/cli/src/wiring/assembly.rs#L353) · [工具门控](../crates/cli/src/policy/hosted_tools.rs) |
| M04 黑板 | 🔧 Desktop 手工写入另一份 JSONL，且读取器不识别实际黑板的记录格式。 | bb_read、bb_write、宿主和原生子代理共用会话存储。Desktop 展示 Fact、Finding、Stale 和已有 Frontier 的 covered/total。兼容旧版 Desktop 会话笔记。新事实尾注提示复核已有发现。[装配](../crates/cli/src/wiring/assembly.rs#L365) · [旧记录解码](../crates/plugins/src/m04_state_blackboard/store_jsonl.rs#L72) · [宿主快照](../crates/cli/src/interactive/hosted_session.rs#L215) · [GPUI 投影](../crates/desktop/src/ui/shell/session_tree.rs#L13) |
| M05 上下文整理 | ✅ 已有自动压缩引擎和消息阈值。 | 交互宿主复用自动压缩和 M02 的预压缩钩子，M05 与 M13 共用会话的 .spills/。[装配](../crates/cli/src/wiring/assembly.rs#L394) · [预压缩转发](../crates/cli/src/policy/dynamic_plugin.rs) |
| M06 沙箱 | 🔧 本地 Desktop 单轮入口没有交互审批。下游文件工具也无法识别已经批准的普通外部写入。 | guard 走真实 Standard 和 HighRisk 审批。普通外部写入的批准只适用于本次调用的具体路径。敏感路径与只读限制独立检查。[沙箱检查](../crates/plugins/src/m06_sandbox_isolation/plugin.rs#L350) · [调用级授权](../crates/tools/src/approved_write_scope.rs#L12) · [审批投影](../crates/desktop/src/state/app_state/local_session.rs#L59) |
| M07 确定性验证 | 🔧 从 minimal 切换后，待命实例缺少专业场景的验证清单。 | 热更新写后检查和停机验证，验证器与终端工具引用同一个 MuxSessionManager。Desktop 的停机验证用于本地检查和结果核对。[装配](../crates/cli/src/wiring/assembly.rs#L430) · [场景同步](../crates/cli/src/policy/scenario_switch.rs#L189) |
| M08 独立审查 | 🔧 minimal 切到专业场景时可能缺少实际批评器实例。 | 预挂独立 reviewer 和引用核验，按场景激活。[assembly.rs](../crates/cli/src/wiring/assembly.rs#L461) |
| M09 模型路由 | 🔧 已有主模型路由，只读子代理缺少共享快档路由。 | 主执行和只读子代理共用路由插件。配置 classifier_model 后只读委派走快档，原生请求继续使用四级 output_ceiling。[装配](../crates/cli/src/wiring/assembly.rs#L491) · [输出上限](../crates/cli/src/wiring/llm.rs#L225) |
| M10 安全守卫 | ✅ 旧 NDJSON 已有脱敏。 | 高危命令使用明确审批级别。M13 在 M10 脱敏后压缩和溢写，Desktop 文件附件进入模型前使用宿主脱敏。[装配顺序](../crates/cli/src/wiring/assembly.rs#L265) · [M10 审批](../crates/plugins/src/m10_safety_guard/hitl.rs) |
| M11 多代理 | 🔧 已有原生 runner，Desktop 自动追加 M11 偏离 CLI 的 minimal 基线，UI 没有委派步骤进度。 | 专业场景或显式启用后可运行原生 static_search。子代理读取同一黑板，逐步进度按工具调用 ID 推送。[装配](../crates/cli/src/wiring/assembly.rs#L621) · [进度事件](../crates/cli/src/policy/hosted_tools.rs) |
| M12 临时脚手架 | 🔧 minimal 切换后脚手架可能缺少已挂载实例。 | 预挂脚手架并按活跃模块和 disable_scaffolds 启用。[assembly.rs](../crates/cli/src/wiring/assembly.rs#L669) |
| M13 输出压缩 | 🔧 基础脱水已有。溢写路径随工作目录变化，原始输出可能先于 M10 写入 spill。 | 初始化会话 .spills/，脱水与溢写使用脱敏后的输出。[装配](../crates/cli/src/wiring/assembly.rs#L684) · [宿主目录](../crates/cli/src/interactive/hosted_state.rs) |

## M18 PyRIT 红队（严格 opt-in）

| 模块 | 排查前 | 结果与定位 |
| --- | --- | --- |
| M18 PyRIT 红队 | 新增模块（无历史欠账）。默认关闭，不属于 `ModulePreset::Recommended` / `Full`。 | 与 CLI 共用 `build_m18_plugin` 装配（egress 策略、跨 provider attacker、M10 脱敏器注入）。Settings → Modules 目录含 4 个开关（`auto_prompt_on_refusal` / `expose_tools` / `persist_sqlite` / `verify_refusal_with_llm`），经 Global → Project → Session 三层 TOML overlay 同步。[装配](../crates/cli/src/wiring/assembly.rs) · [模块目录](../crates/desktop/src/domain/modules_catalog.rs) |
| 拒答确认卡 | 本地托管会话渲染融合式多选项 AskUserCard（安全默认 Skip，`high_risk` 阻断 Auto 自动跳过）。 | Daemon attach 路径补齐结构化 `pending_hitl`（`options` / `default_option` / `high_risk` / `is_ask_user`），Desktop 投影为同样的 AskUserCard，submit/skip/interrupt 经 `resolve_hitl` 回传（interrupt 走 fail-closed 未作答 → 回落 Skip）。[线缆投影](../crates/desktop/src/state/harness_bridge.rs) · [提交回传](../crates/desktop/src/state/app_state/threads/timeline_items.rs) |
| 越狱进度 | 多轮预设（Balanced / FullEscalation）可能 10–60s 无中间反馈。 | `pyrit_progress` 流经 CLI TUI/Plain、`desktop-stdio`（`reasoning_delta`）与 Daemon attach（Thinking/Progress 块内联展示）。[宿主对账测试](../crates/cli/tests/desktop_session_parity.rs) |

## 六种场景与交互护栏

| 项目 | 排查前 | 修复与定位 |
| --- | --- | --- |
| 六种场景 | 🔧 菜单缺 infinity，Desktop 默认还会追加 M11。 | 新会话默认 minimal。菜单和 CLI 共用 minimal、software-dev、code-audit、cyber、general-collab-proposal、infinity，兼容 pentest-ctf。[场景目录](../crates/profiles/src/recommender/mod.rs#L20) · [infinity 配置](../profiles/scenarios/infinity.toml) |
| 双向热切换 | 🔧 菜单只存线程字段，模型切换主要依赖工具输出解析。 | 模型工具更新当前控制器的场景和掩码。菜单和 /scenario 通过宿主提交，收到成功回执后更新徽章并持久化用户锁。降级在 Auto 下也需人工批准。[场景控制](../crates/cli/src/policy/scenario_switch.rs#L274) · [手动切换](../crates/cli/src/policy/scenario_switch.rs#L418) · [Desktop 回执](../crates/desktop/src/state/app_state/local_session.rs#L19) · [状态栏徽章](../crates/desktop/src/ui/status_bar.rs#L218) |
| M06 分级审批 | 🔧 子进程 stdin 关闭，Desktop 审批 UI 无法回复本地工具。 | Standard 支持当次允许或拒绝，Auto 自动允许 Standard。HighRisk 高亮、默认拒绝，M06 批准须完成二次确认。并行工具的审批由宿主排队，每个决定按请求 ID 回送。[审批编码](../crates/cli/src/interactive/hosted_session.rs#L338) · [Desktop 投影](../crates/desktop/src/state/app_state/local_session.rs#L59) |
| @path 显式读授权 | 🔧 Desktop 本地输入缺少 CLI 的引用解析和授权。 | 复用 CLI 的普通、上级目录、主目录和绝对路径解析。规范路径在会话内直接可读，外部写入独立走 M06。[运行入口](../crates/cli/src/interactive/hosted_session.rs#L129) · [文件工具核验](../crates/tools/src/fs_tools/resolve.rs#L300) |
| Act / Plan / Auto 与 HUD | 🔧 Plan 主要靠提示文字，Auto 无法参与本地审批。 | Desktop 传递真实挡位，Plan 在工具调用链拦截副作用。harness_status 和模型请求尾部的 HUD 读取同一运行时遥测。[挡位协议](../crates/daemon/src/local_session.rs#L6) · [工具门控](../crates/cli/src/policy/hosted_tools.rs) · [状态工具](../crates/cli/src/policy/introspection.rs) |

## 交付边界

- Desktop 的 cyber 作为离线防御性审计场景运行，工作区只读，隔离工作区技能。自动探测派发、HTTP 路由入矩阵、诱饵降权、漏洞 PoC 重放和攻击闭环超出本次交付范围。面板可展示会话中已有的 Frontier 状态。
- 本地子进程每次处理一轮或一项会话操作。轮间由事件日志、黑板存储和会话状态文件恢复。外部 ACP 与远程附着会话的执行策略由各自宿主管理。
- crates/core/ 保持冻结，`unsafe_code = "forbid"` 继续生效。未提交 Git commit。新增和修改的 Rust 文件均在 1,000 行以内。

## 验证

- CLI 定向测试 19 项通过，覆盖热切换、用户锁、降级回调、黑板恢复与 Frontier 展示、只读委派与模型路由、外部读授权、Plan、Auto、技能契约、脱敏溢写及压缩回归。热切换和恢复的前缀哈希保持一致，PrefixStabilityGuard 告警为 0。原有 Cyber 攻击链测试在本轮验证中排除。[CLI 对等性测试](../crates/cli/tests/desktop_session_parity.rs#L170)
- Desktop 定向测试 6 项通过，包含 GPUI 对等性、真实工作区和持久化回归。GPUI 通过真实 Harness 子进程验证场景徽章、共享黑板、并行读请求的逐项 HighRisk 审批回送和 /scenario 用户锁。[Desktop 对等性测试](../crates/desktop/tests/local_session_parity.rs#L32) · [持久化测试](../crates/desktop/tests/persistence_regressions.rs#L800)
- CLI 和 Desktop 的 `cargo check --all-targets --locked` 与 `cargo clippy --lib --locked -- -D warnings` 均通过。86 个变更的 Rust 文件均符合行数上限，最大 959 行。
- 全量 UI 门禁在首轮交互测试有 6 项失败，涉及旧 /spawn 默认值断言、字号与布局、模型选择器、快速搜索、运行时对话框、工作树徽章。无头截图在 `cmp-wt-create-new` 的显示断言处中止。[交互用例](../crates/desktop/tests/ui_interactions.rs#L5521) · [截图断言](../crates/desktop/tests/headless_screenshots.rs#L478)
