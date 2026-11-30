# 扩展指南：编写 `SKILL.md` 与内置 `HarnessPlugin`（EXTENDING）

---

## Part A · 编写 `SKILL.md` 技能包（面向使用者）

`M02`（`m02_progressive_skills`）实现了**无向量库三阶段渐进披露**与多生态项目规则投影，源码位于模块化目录 `crates/plugins/src/m02_progressive_skills/`（`mod.rs`、`rules.rs`、`tool.rs`）。

### 1. 扫描路径、多生态规则兼容与限制

- **技能目录扫描顺序**：先扫描 `work_dir`（如当前 worktree），再扫描 `workspace_root`（去重），默认相对路径为 `skills` 与 `.agents/skills`（可通过 `[plugins.config.m02_progressive_skills].skills_dirs` 修改），`assembly.rs` 还会自动追加仓库内置只读技能包路径（`skills/smart-contract-audit/SKILL.md` 与 `skills/ctf-pentest/SKILL.md`）。
- **交互终端规则与动态子代理原语**：工具链挂载 `mux_session` 持久复用终端时，`M02::before_agent` 会在静态前缀自动注入 `INTERACTIVE_TERMINAL_RULE`；`M11` 同步注册 `spawn_subagent`（连接 `FailoverProviderPool` 429 降级信号）供按需派生上下文隔离的 `static_search`/`compile_exec` 子代理。
- **跳过目录**：递归扫描时跳过 `.git`、`target`、`node_modules`；默认最多索引 `64` 个 `SKILL.md`（`max_index_skills`）。
- **多生态项目规则与路径 Glob 懒注入（`rules.rs` / `crates/tools/src/rule_globs.rs`）**：
  - **受信模式下主规则链**：按 `ECOSYSTEM_RULE_PRIORITY`（`AGENTS.md` → `AGENTS.override.md` → `CLAUDE.md` → `.claude/CLAUDE.md` → `GEMINI.md` → `CONVENTIONS.md` → `.qioqio/MEMORY.md`）在 `DEFAULT_ECOSYSTEM_RULES_BUDGET_BYTES`（`4096` 字节）及 `max_agents_md_lines` / `max_inline_skill_bytes` 预算内汇总注入上下文；
  - **路径 Glob 懒注入**：自动读取 `.cursor/rules/*.mdc` 与 `.claude/rules/*.md`，解析 Frontmatter 的 `globs`/`paths` 与 `alwaysApply`/`always_apply`；`alwaysApply` 随主规则进入，其余按文件工具实际读写路径命中匹配后再动态懒注入；
  - **不可信仓库隔离**：在 `--untrusted-repo`、`QIOQIO_UNTRUSTED_REPO=1`、`[ux].untrusted_repo = true` 及 `code-audit`/`pentest-ctf` 默认隔离态下，全面屏蔽工作区 `AGENTS.md`、`CLAUDE.md`、`GEMINI.md`、`CONVENTIONS.md`、`.cursor/rules`、`.claude/rules` 与 `.qioqio/MEMORY.md`，仅保留内置只读 `skills/`。

### 1.5 技能防锈与只读锁（v0.7.0 馆长机制）

- **`pinned: true`**：在 frontmatter 中声明即进入物理只读锁——`/distill` 永不修补、`/curate` 永不归档/合并该技能；仓库内置技能（`skills/`）同样天然只读。
- **`/curate [--dry-run|--force]` 与 `qioqio-harness curate`**：基于胜率/僵尸/冗余三准则的可逆巡检；归档一律是原样搬移到 `.agents/skills/.archive/<YYYYMMDD-HHMMSS>/`，并在 `.agents/skills/CURATOR_REPORT.md` 留痕；`[evolution].auto_curate_mode = "daemon_idle"` 时空闲检查点自动闭环（详见 `docs/CONFIG_AND_PROFILES.md` §2.7.1）。
- **遥测**：技能激活/验证写入 `$QIOQIO_HOME/skill_stats.json`，是双门限与冷却判定的唯一数据源。

### 2. `SKILL.md` YAML Frontmatter 规范

文件必须以 `---` 开头和闭合的 YAML Frontmatter，字段对应 `SkillFrontmatter`：

| 字段 | 必填 | 类型 | 说明 |
|---|---|---|---|
| `name` | 是 | `String` | 唯一技能名，**不能为空**，作为 Stage 2/3 调用 `skill_load` 的主键 |
| `description` | 是 | `String` | 简短能力描述，Stage 1 索引会直接展示给模型 |
| `tags` | 否 | `Vec<String>` | 检索标签，Stage 1 索引会以 `[tags: ...]` 形式展示 |
| `triggers` | 否 | `Vec<String>` | 触发提示词列表 |
| `appendices` | 否 | `Map<String, PathBuf>` | 显式声明附录键名到技能目录内相对路径的映射 |

> **自动附录发现**：即使未在 `appendices` 显式列出，技能目录下的 `references/*` 与 `appendices/*` 普通文件也会被自动索引为 `references/<文件名>` / `appendices/<文件名>` 键。

### 3. 三阶段渐进披露与附带确定性脚本

1. **Stage 1（索引投影）**：`before_agent` 扫描索引；`before_model` 仅向模型注入 `- <name>: <description> [tags: ...]` 轻量索引（**不加载正文**，节省上下文）。
2. **Stage 2（按需正文）**：模型调用工具 `skill_load(name="<name>", section="body")` 获取 `SKILL.md` 正文与可用附录键列表。
3. **Stage 3（按需附录与脚本）**：模型调用 `skill_load(name="<name>", section="appendix", appendix_name="<key>")` 读取参考手册；`SkillLoadTool` 会做 `canonicalize` + 路径逃逸校验，严禁 `..` 或符号链接越出技能目录。
   - 若技能包含确定性脚本（如 `scripts/verify.sh`），建议放在该技能目录的 `scripts/` 子目录下，在 Stage 2 正文中明确写出调用命令与参数，由模型通过 `bash_pty` 执行（确保脚本受工作区沙箱和 M10 安全检查约束）。

### 4. 完整 `SKILL.md` 示例

目录结构：
```text
.agents/skills/rust-workspace-check/
├── SKILL.md
├── references/
│   └── lint-rules.md
└── scripts/
    └── check-all.sh
```

`.agents/skills/rust-workspace-check/SKILL.md`：
```markdown
---
name: rust-workspace-check
description: Run deterministic Rust workspace check, clippy, and unit test verification before completion.
tags: [rust, verification, clippy]
triggers: [cargo check, clippy, verify build]
appendices:
  checklist: references/lint-rules.md
---

# Rust Workspace Verification Workflow

1. 先按需读取附录 `checklist` 确认零警告要求：
   `skill_load(name="rust-workspace-check", section="appendix", appendix_name="checklist")`
2. 通过 `bash_pty` 运行确定性检查脚本：
   `bash .agents/skills/rust-workspace-check/scripts/check-all.sh`
3. 若出现编译或 Clippy 错误，修复后重跑，禁止跳过失败项直接结束。
```

### 5. `/distill [skill-name]`（`ACE-Lite` 交互式技能自进化）

在 `qioqio-harness chat` 中，当单轮任务先经历工具报错或 `M07` 验证重试（`ToolResult { is_error: true }` / `VerificationResult { passed: false }` / `HookDecision::Retry`），随后自我修复并通过确定性验证（`outcome.verified == true`）时：
- **非侵入式提示 Toast**：控制器自动给出双语提示，建议执行 `/distill [skill-name]` 沉淀可复用经验。
- **宿主侧隔离蒸馏（`crates/cli/src/interactive/distill.rs`）**：
  - 仅在宿主控制器中读取当前 `events.jsonl` 活跃谱系（对比失败/重试步骤与最终成功/验证步骤），严禁在沙箱子进程内写技能；
  - 全部文本经 `SecretRedactor` 脱敏为 `[REDACTED]` 后生成标准 4 段式 `SKILL.md`（含合法 `SkillFrontmatter` YAML 与 `## When to Use`、`## Procedure`、`## Pitfalls`、`## Verification` 四个章节）；在离线/Mock 环境下使用确定性模板蒸馏，仅在联网且无 `--mock-script` 时可选调用活跃 LLM 润色（仍经 `SecretRedactor` 双向脱敏与 `parse_skill_md` 校验）；
  - `<skill-name>` 严格校验为单级安全目录名 `[A-Za-z0-9_-]+`（拒绝 `.`、`..`、`/`、`\` 与软链逃逸；省略时自动生成安全 slug）；
  - 预览并等待用户显式确认（`Enter`/`y` 写入，已存在同名文件时给出覆盖警告；`Esc`/`n` 取消不落盘）；
  - 写入 `<workdir>/.agents/skills/<skill-name>/SKILL.md` 后，立即调用 `ProgressiveSkillsPlugin::refresh_index(workspace_root, work_dir)`，确保**同一会话的下一轮**即可通过 `skill_load(name="<skill-name>", section="body")` 立即加载。

---

## Part B · 开发内置 `HarnessPlugin`（面向开发者）

### 1. 架构红线

- **严禁 `cdylib`**：所有内置插件在 `crates/plugins`（`qioqio-plugins`）中以静态编译的异步 Trait 实现。
- **严禁 SDK 泄漏入 `crates/core`**：`qioqio-core` 仅依赖 8 个基础库（`async-trait`、`chrono`、`serde`、`serde_json`、`thiserror`、`tokio`、`tracing`、`uuid`）。严禁把 `genai`、`agent-client-protocol`、`rmcp`、`rusqlite`、`toml` 等第三方类型暴露到 `crates/core` 公开签名中。

### 2. 6 阶段洋葱式生命周期钩子（`crates/core/src/plugin.rs`）

`HarnessPlugin` 提供 8 个异步钩子方法，由 `PluginManager` 调度：

| 阶段 | 执行顺序 | 阻断 / 控制语义 | 典型职责 |
|---|---|---|---|
| `before_agent` | 按挂载顺序串行（短路） | 返回 `Block` / `Retry` 立即终止初始化（Fail-Closed） | 沙箱创建、技能扫描、环境变量与凭据清洗 |
| `before_model` | 按挂载顺序串行（短路） | 返回 `Block` / `Retry` 中断本轮模型调用 | 上下文投影（黑板 Top-k、技能索引）、`visible_tool_mask` 更新 |
| `wrap_model_call` | 洋葱中间件（FIFO 进入，LIFO 退出） | 可改写 `LlmRequest`（如模型路由、Reasoning 参数）或拦截重试 | 异构路由、Reasoning Sandwich、容灾重试 |
| `after_model` | 按挂载顺序串行（短路） | 返回 `Retry` 注入反馈并重跑模型；`Block` 直接终止 | 响应脱敏、Reflector 防犹豫检测 |
| `wrap_tool_call` | 洋葱中间件（FIFO 进入，LIFO 退出） | 可在 `next.call(call)` 前拒绝对话，或在返回后瘦身/脱敏 `ToolOutput` | Scope 防火墙、敏感路径禁读、HITL 审批、L1 大输出落盘 |
| `pre_compact` | 按挂载顺序串行（短路） | `PluginManager` 强制在返回后**原文恢复全部初始 `pinned_constraints`** | 策略钉死式压缩摘要生成 |
| `on_stop` | 按挂载顺序串行（汇总） | `Block` 立即阻断；任一返回 `Retry` 会合并反馈，超过 `max_stop_retries` 则转为 `StopVerdict::RetryLimitExceeded` | 确定性命令验证、Clean Critic 审查、PreCompletionChecklist |
| `after_agent` | 按挂载顺序串行（全部执行） | 即使某插件报错，仍会继续执行后续插件的清理钩子，最后返回首个错误 | Worktree 自动合并、沙箱销毁、状态清理 |

`HookDecision` 变体：`HookDecision::Continue`、`HookDecision::Block { reason }`、`HookDecision::Retry { feedback }`。

### 3. 声明 `Durability` 与可逆卸载规范

每个插件必须在 `PluginMetadata.durability` 明确分级：
```rust
Durability::Substrate // 持久底座（如沙箱、安全围栏、精确搜索）
Durability::Capability // 场景能力（如黑板/上下文卫生/Clean Critic/多 Agent 编排）
Durability::Scaffold {
    introduced_at: "2026-11-26".to_owned(),
    expires_at: "2027-02-24".to_owned(),
    rationale: "...".to_owned(),
}
```

**可逆注册（`PluginManager`）要求**：
1. 插件提供的工具必须通过 `HarnessPlugin::tools(&self)` 返回，由 `PluginManager::mount` 自动调用 `registry.register_for_plugin(meta.id, tool)` 绑定归属（若任一工具名冲突，`mount` 会回滚该插件已注册的工具）。
2. 调用 `PluginManager::unmount(plugin_id, &mut registry)` 或 `unload_scaffolds(&mut registry)` 时，系统会自动注销该插件名下全部工具并移除钩子。
3. **Scaffold 插件额外纪律**（参考 `M12`）：不要注册持久工具，也不要调用 `session.pin_constraint(...)`，确保 `--disable-scaffolds` 时零状态残留。

### 4. 新增内置插件注册清单

若新增插件 `m14_example`：
1. 在 `crates/plugins/src/m14_example.rs`（或子目录 `crates/plugins/src/m14_example/mod.rs`）实现 `HarnessPlugin`，并在 `crates/plugins/src/lib.rs` 导出。
2. 在 `crates/profiles/src/schema.rs`：
   - 将 `"m14_example"` 加入 `KNOWN_PLUGIN_IDS`（若为 `Scaffold`，同步加入 `SCAFFOLD_PLUGIN_IDS`）；
   - 在 `PluginConfigs` 增加 `pub m14_example: M14ExampleConfig`（带 `#[serde(deny_unknown_fields)]`）。
3. 在 `crates/profiles/src/loader.rs` 的 `CORE_DEFAULTS_TOML` 中添加 `[plugins.config.m14_example]` 默认块（及视需要加入 `plugins.enabled`）。
4. 在 `crates/cli/src/wiring/assembly.rs` 的 `assemble_plugins_and_tools_with_handles` `match plugin_id.as_str()` 分支中完成配置映射与 `pm.mount(...)`；如需支持交互式热插拔与双语文案，同步在 `crates/cli/src/interactive/settings_catalog.rs` 与 `crates/cli/src/i18n/{mod,en_us,zh_cn}.rs` 注册条目（`MessageCatalog` / `TextKey`）。
5. 为插件编写单元测试及 `PluginManager::unmount` 可逆卸载测试。
