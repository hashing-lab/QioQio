# Cyber 场景演进、跑分机制评估与收口方案研究

> **记录日期**：2026-12-30  
> **范围**：`qioqio-harness`（`profiles/scenarios/cyber*.toml`、`skills/cyber*`、`crates/cli/src/wiring/`、`crates/plugins/src/m16_asset_space` & `m17_radix_control`）及兄弟跑分仓库 `../qioqio-bench`（`Dockerfile.{tsec,arena}`、`tsec/tsec_pkg/`、`run-{tsec,arena}.sh`）。

---

## 一、安全跑分默认运行方式与场景路由机制

### 1.1 各安全跑分模式的默认编排与场景映射

| 跑分模式 | 启动入口 / 默认配置 | 顶层调度 (`TSEC_COMMANDER_ARCH`) | 单题驱动 (`TSEC_DRIVER_MODE`) | 实际进入的场景 Profile |
|---|---|---|---|---|
| **TSecBench（主力默认）** | `../qioqio-bench/run-tsec.sh`、`Dockerfile.tsec` | `legacy`（确定性 Python `TsecOrchestrator`，零顶层 Commander LLM 开销，默认 3 容器并发） | **`radix`**（Radix v2 单会话 + M17 控制面） | 固定 **`cyber-radix`** |
| **Cyber Arena** | `../qioqio-bench/run-arena.sh`、`Dockerfile.arena` | `legacy` + `TSEC_COMMANDER_MODE=hybrid` + `TSEC_AI_ENV_LEASE=1` | **`session_hybrid`**（长会话混合，跨轮 `--resume`，连续 0-flag 达阈值自动 Clean-Slate） | 固定 **`cyber-session`** |
| **可选：Agent Commander** | `TSEC_COMMANDER_ARCH=agent_mcp` | 顶层常驻 1 个 `cyber-commander` Agent 经 MCP 控制租约与题队列 | 异步 Worker 子代理 | 顶层 **`cyber-commander`**；逐题 Worker 固定继承 `cyber-session` + `cyber-container` |
| **主仓 Solidity 合约审计跑分** | `evals/suites/{dev_split,heldout_split}.json` | `qioqio-harness eval` | 单任务分片 | 全套 10 题固定 **`code-audit`** + `evals/overlays/solidity_audit.toml` |

### 1.2 场景是否按题变化或自动切换？
- **结论**：整场跑分统一固定进入同一个场景 Profile，**既不是每题不同，也不会在运行中自动切换场景**。
- **依据**：
  1. 编排器 `resolve_effective_profile()` 仅根据 `TSEC_DRIVER_MODE` / `TSEC_PROFILE` 映射，不依赖题目内容、分类或描述；
  2. 所有无头跑分场景（`cyber-radix`、`cyber-session`、`cyber-commander`）均在 `plugins.disabled_tools` 中显式禁用 `switch_scenario`；
  3. 题目差异化适配发生在**场景内部**四层：
     - **执行车道（Lane）**：按平台字段自动分流 `online` / `local` / `lazy_online` / 离线解耦 `offline`+`replay`；
     - **单题预算与目标参数**：按 `flag_count` 动态注入 `m17_radix_control.target_goals`、`--max-steps`、`--max-wall-secs`、Stage2/Yield 超时及隔离写入库 `m15_fact_cloud.write_vault=engagement/bench/<题号>`；
     - **内部状态推进**：`cyber-radix` 内由 M17 Radix Control 自动跟踪 4-D `(surface, vantage)` 条件观测并按停滞推进 `stage1_fast` → `stage2` → 异步 Advisor / Yield，并在多 Flag 或多跳内网下按需派生最多 3 个共享状态的 depth-2 子代理；
     - **按需知识加载**：`infer_challenge_kind()` 仅用于筛选跨题蒸馏笔记（`distilled_notes`），解题过程中靠 `kb-search`、`fact_search`、`asset_search` 及按需 `skill_load(name="cyber-container", section="appendix", ...)` 适配具体题型。

---

## 二、跑分方式与真实产品体验的差距评估（关于“允许自动切一次场景”）

### 2.1 确实存在的两层“脱离”
1. **产品真实入口脱节**：Desktop / CLI `chat` 用户默认从 `minimal` 启动，依靠 `Turn-0.5`（`evaluate_turn05`）或模型调用 `switch_scenario` 自动分流到 `cyber` / `zero-day-audit` / `code-audit` / `software-dev`；而跑分直接绕过入口路由，硬编码进跑分特供配置 `cyber-radix`，导致真实入口的路由质量与场景协同难以被跑分覆盖。
2. **混合题型分布脱节**：综合安全工作同时包含黑盒渗透/内网横向、白盒大仓库 0day 审计、以及漏洞修复与回归验证。`cyber-radix` 偏向黑盒/目标驱动（`extractor_mode = "cyber"`、关闭 `ast-grep`），对大规模纯白盒源码审计不如 `zero-day-audit`（`ast-grep` + `diff_seed` + M17 `Coverage` 覆盖率驱动）契合。

### 2.2 为什么不能直接放开现有 `switch_scenario`？
在无头 `qioqio-harness run` 模式下直接开放现有 `switch_scenario` 存在 4 个架构陷阱：
1. **沙箱/写权限/网络自锁**：无头 `apply_scenario_overlay_preserving_prefix` 直接套用原始场景 TOML——切到 `code-audit` 会立刻变成只读、断网、HITL 阻断写/Shell；切到原生 `cyber` 会变成嵌套 Docker；切到 `zero-day-audit` 会丢失 `/opt`、`/usr/share/wordlists` 与容器免审策略。
2. **半切换问题**：非 Desktop hosted 的 `minimal` 仅预挂载部分 standby 插件，未预挂载 `m17_radix_control` / `m16_asset_space` / `m08_clean_critic`，且热切换不改外层 `driver`、`static_system_prefix` 或 M17 `extractor_mode`/`objective_mode`。
3. **权限等级锁反向拦截**：`scenario_restriction_rank` 将 `cyber` 定为最高级 `3`，从 `cyber` 切向 `zero-day-audit`（`2`）或 `software-dev`（`1`）会触发降级审批拦截。
4. **逃生舱噪音**：若不限制切换窗口，模型在后半程卡壳时可能乱切场景，污染轨迹与归因。

### 2.3 未来落地“允许切一次场景”的前置条件与双轨建议
- **前置改造**：
  1. 将外层容器运行约束（`sandbox.mode=off`、可写 `.`/`/tmp`、可读 `/opt`、无 HITL）与“工作流场景策略”彻底解耦为持久化 **container overlay**；
  2. 将切换约束为**早期窗口（前 3~5 步内）最多调用 1 次 `switch_scenario` 并立即锁定**，目标收窄到容器化安全工作子集（`cyber` / `zero-day-audit` / `software-dev`），并确保 M16/M17/M01 在切换后完整激活。
- **双轨评测体系**：
  - **Track 1（固定场景基线 / Oracle Routing）**：保留固定 `cyber-radix`，低噪音衡量底层解题引擎与模型能力上限；
  - **Track 2（真实入口 / Product E2E）**：从 `minimal` + 容器约束起步并允许早期 1 次切场景，量化 **Routing Gap**（真实入口 vs 人工指定场景的分差）。

---

## 三、历代 `cyber` 场景代际谱系、互补性与淘汰决策

### 3.1 四代演进与定位

| 场景 Profile | 所属代际 | 核心架构与特点 | 处置结论 |
|---|---|---|---|
| `cyber-container.toml` | **第 1 代（已淘汰）** | 最早期容器化 `FrontierDriver` + `M14` + `FrontierPump` 原型；无 `model_overrides` 思考护栏、无 Supervisor、无 50%/512k 压缩、无工具精简、旧 6KB 投影、`max_steps=128`。 | **已删除**（仅删场景 TOML；**保留 `skills/cyber-container/`** 领域钢印与 8 本专题手册供复用）。 |
| `cyber-tsecbench.toml` | **第 1.5 代（已淘汰）** | 第 1 代 TSecBench 专用 `FrontierDriver` + `M14` + `FrontierPump` 多槽冷切方案；在多轮长链实战中易触发冷 Worker 假证伪（见 `docs/ANTI_FALSE_DISPROOF_CASEBOOK.md`），已被 `cyber-radix` 全面取代并停更。 | **已删除**（旧编排器中的历史默认名自动兼容映射到 `cyber-radix` / `cyber-session` / `cyber`）。 |
| `cyber.toml` | **规范入口（待换芯）** | `CANONICAL_SCENARIOS` 唯一对外 `"cyber"` 名称，宿主机 CLI/Desktop 规范入口，但内部仍沿用旧 `Frontier` 配置（Desktop 运行时已强行覆盖其拓扑/FrontierPump）。 | **保留文件名**，后续计划用现代 Radix 内核重写并保留宿主机沙箱边界。 |
| `cyber-session.toml` | **第 2 代（过渡主力）** | 单会话 `SessionDriver` + 跨轮 `--resume events.jsonl` + 强制注入 `cyber-session` & `cyber-container`（30+ 领域钢印与 8 本附录）+ 512k 压缩。目前为 Cyber Arena（`session_hybrid`）与 `cyber-commander` Worker 默认配置。 | **暂保留**，待 Arena 与 Commander Worker 验证迁移至加强版 `cyber-radix` 后再收口。 |
| `cyber-commander.toml` | **战役调度层** | 顶层多题 LLM 调度器（`TSEC_COMMANDER_ARCH=agent_mcp`），经 MCP 管理题队列、容器租约与并发 Worker。与单题解题场景正交。 | **按需保留**（仅 `agent_mcp` 实验/模式使用；默认调度仍为确定性 `legacy`）。 |
| `cyber-radix.toml` | **第 3 代（当前主力）** | 单会话 `SessionDriver` + 7KB 极简前缀 + `M17 Radix Control`（0ms 被动信号提取 + 4-D `(surface, vantage)` 条件观测 + 5 类 `ReopenTrigger` + 异步 Advisor + 滑动进展 Yield）+ `M16 Asset Space` + `M15 Fact Cloud` + 反过度思考（`effort_downshift` + S5 `backtrack_churn`）+ depth-2 共享状态子代理。 | **核心主力，持续补强**。 |

### 3.2 第 2 代 (`cyber-session`) 与第 3 代 (`cyber-radix`) 的互补分析
- **历史互补（已吸收）**：早期第 1 代 `Frontier`（广度并行/无历史翻案）与第 2 代 `Session`（单链直穿/连续上下文）的互补空间，已基本被第 3 代 `cyber-radix` 吞并——Radix 用极简前缀兼顾单链快打，用 M17 4-D 状态机、`radix_state.json` 跨重排队结构化记忆（保留 `replayer:` 立足点脚本与 `primary` 主机别名抗 IP 轮转）、55 分钟多 Flag 硬上限和 3 路共享状态子代理专门攻克复杂内网长链路。
- **当前残余互补与本轮补强项**：
  1. **M16 多跳资产空间（已补入 `cyber-radix`）**：原本 M17 停滞/重读提示已经要求模型写入 `M16 (asset_write)`，但 `cyber-radix.toml` 未默认启用 `m16_asset_space`。补齐后，M17 在压缩/暂停/结束时自动通过 `AssetSyncProvider` 将前沿面、已验证资产与非敏感身份同步进 M16；depth-2 子代理自动共享同一 Session Asset Space；跨重排队保留 `session/assets/`，并在多阶段 Flag 里程碑触发轻量 `cyber_radix_stage_asset_checkpoint` 钢印记录内网主机/凭据/跳板图谱。
  2. **按需领域手册（已补入 `cyber-radix`）**：保持 `cyber-radix` 极简静态前缀不变，允许在遇到专项题型或卡壳时按需通过 `skill_load(name="cyber-container", section="appendix", appendix_name="...")` 加载 8 本领域专题附录（Web/Pwn/Crypto/内网横向/云安全等）。
  3. **平台可控的联网检索开关（已修复并显式化）**：此前 `cyber-radix.toml` 在 `disabled_tools` 里硬禁了 `web_search`/`web_fetch` 且设置 `web_research.enabled = false`，导致在允许网关侧联网的平台（`TSEC_OFFLINE=0`）也无法开启，并与 `skills/cyber-radix/SKILL.md` 冲突。现改为：
     - `cyber-radix.toml` 移除 `disabled_tools` 中的 `web_search`/`web_fetch`（仍禁用 `browser_research`），保留 `plugins.config.web_research.enabled = false` 作为**严格离线平台的默认 fail-closed 保护**；
     - `qioqio-harness run` / `chat` 新增显式开关 `--web-research` / `--no-web-research` 及环境变量 `QIOQIO_WEB_RESEARCH=1|0`（优先级：CLI 显式开关 > `--set` > `QIOQIO_WEB_RESEARCH` / `QIOQIO_OFFLINE=1` > Profile 默认）；
     - `qioqio-bench` 新增 `TSEC_WEB_RESEARCH`（默认跟随 `not TSEC_OFFLINE`），并在 `round_stream.py` / `agent_commander_runner.py` 每次启动时显式传入 `--set plugins.config.web_research.enabled=true|false`，确保严格禁网平台（如 Cyber Arena, `TSEC_OFFLINE=1`）彻底不注册任何联网工具，而允许平台（如 TSecBench, `TSEC_OFFLINE=0`）按需启用。
  4. **跨轮续接策略差异（继续观察）**：`cyber-session` 跨轮默认 `--resume events.jsonl` 保留完整原对话，适合强连续推演单链题；`cyber-radix` 跨重排队归档 `events.jsonl` 并由 `radix_state.json` + `session/assets/` + `foothold.py` 干净重启，更抗长程上下文腐烂。
