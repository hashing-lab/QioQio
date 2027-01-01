# 配置 Schema 与环境变量手册（CONFIG_AND_PROFILES）

本文档严格对应 `crates/profiles/src/{schema,loader}.rs`、`crates/cli/src/{commands.rs,wiring/,policy/,auth/,i18n/}`、`crates/cli/src/interactive/{mod,controller,controller_runtime,controller_settings,controller_ux,history,hitl,settings,settings_catalog,settings_persist,interception}.rs` 与 `profiles/**/*.toml` 的真实实现。

---

## 一、5 层配置合并（含 `$QIOQIO_HOME` 与 `UserAuxConfig`）与 `$unset` / `$append` 规则

`qioqio-harness` 通过 `ProfileLoader::load_five_layer`（CLI `load_effective_profile_5layer`）按以下 5 层顺序对 `toml::Table` 执行深度合并，并在反序列化 `ProfileConfig` 前先从全局/项目表中剥离交互附属块 `[ui]` / `[ux]` / `[auth]`（解析为 `UserAuxConfig`，不触发 `ProfileConfig` 的 `deny_unknown_fields`）：

1. **Layer 1 · Core Defaults**：内嵌常量 `CORE_DEFAULTS_TOML`（`crates/profiles/src/loader.rs`）。
2. **Layer 2 · User Global**：`$QIOQIO_HOME/config.toml`（默认 `~/.qioqio/config.toml`，若缺失则回退 `$XDG_CONFIG_HOME/qioqio-harness/config.toml`）；配套凭据单独保存在 `$QIOQIO_HOME/credentials.toml`（目录 `0700`、文件 `0600`，支持 `api_key` 与 `external_ref`）。
3. **Layer 3 · Model Profile**：`--model-profile <name|path>`（解析 `profiles/models/{claude,openai-codex,deepseek-gemini}.toml`）。
4. **Layer 4 · Scenario Profile**：`--profile <name|path>`（默认为 `"software-dev"`，解析 `profiles/scenarios/{software-dev,code-audit,pentest-ctf,general-collab-proposal}.toml`）。
5. **Layer 5 · Project Config、CLI Overlay 与运行期覆盖**：
   - 未设置 `QIOQIO_NO_CONFIG=1` 时，按优先级从低到高自动合并 `<workdir>/.qioqio/config.toml` → `<workdir>/.qioqio/profile.toml` → `QIOQIO_CONFIG`；
   - 再按参数顺序合并全部 `--profile-overlay <file.toml>`；
   - 在 `run` 子命令中应用结构化 CLI 参数（`--model`、`--provider`、`--sandbox`、`--topology`、`--max-steps`、`--max-tokens`、`--max-wall-secs`、`--disable-scaffolds`），最后按顺序执行 `--set key=value` 与 `--unset path`；
   - 在 `chat`（及无子命令默认启动）中支持 `--model`、`--provider`、`--sandbox`、`--disable-scaffolds`、`--untrusted-repo` 覆盖标志与环境变量自动推断（`QIOQIO_PROVIDER`、`QIOQIO_MODEL`、`QIOQIO_SANDBOX`、`QIOQIO_UNTRUSTED_REPO`、`*_MODEL` 与 `/login`/本机扫描到的首个可用 Provider 凭据）。

### 深度合并与删除语法

| 语法 | 示例 | 语义说明 |
|---|---|---|
| 嵌套表递归合并 | `[safety.budget]\nmax_steps = 100` | 只覆盖指定键，保留同表内其余继承键（如 `max_tokens`、`max_wall_secs`）。 |
| 整表/标量 `$unset` 指令 | `"$unset" = ["roles.reviewer"]` | 在**合并同层其余键之前**先执行删除；支持字符串或字符串数组，支持点号路径。键名以 `$` 开头在 TOML 中必须加引号。 |
| 行内哨兵 `"$unset"` | `[model]\ntemperature = "$unset"` | 删除继承的 `model.temperature`（使其恢复反序列化默认值 `None`）；删除不存在的键是幂等空操作。 |
| 数组方括号元素删除 | `"$unset" = ["plugins.enabled[m12_temporary_scaffolds]"]` | 从继承数组中剔除匹配的标量元素（支持字符串、整数、布尔值）。 |
| Table-over-Array 补丁 | `[plugins.enabled]\n"$unset" = ["m12_temporary_scaffolds"]\n"$append" = ["m08_clean_critic"]` | 对继承数组执行减法与去重追加；该补丁表内**仅允许**包含 `"$unset"` 与 `"$append"` 两个键。 |
| CLI 快捷表达式 | `--set model.temperature='$unset'` 或 `--set '$unset=roles.reviewer'` | 与 `--unset <path>` 等价，按出现顺序生效。 |

### `${VAR:-default}` 环境变量展开边界

- **仅在组装外部执行器环境变量时生效**：`crates/cli/src/wiring/profile.rs::expand_env_template` 仅对 `roles.<name>.env`（合并了 `acp_templates.<name>.env` 之后）的**完整字符串值**生效：
  - `"${VAR:-default}"`：若宿主环境存在 `VAR` 则取其值，否则取 `default`；
  - `"${VAR}"`：若宿主环境存在 `VAR` 则取其值，否则为空字符串 `""`。
- **不支持**在其他 TOML 字段（如 `prompt`、`docker_image`、`static_system_prefix`）或字符串拼接中展开 `${...}`。

### `#[serde(deny_unknown_fields)]` 常见报错排查

`ProfileConfig` 及其全部嵌套结构体均启用 `#[serde(deny_unknown_fields)]`，拼写错误或放错层级会直接报错 `unknown field ...`：
- 顶层**没有** `[budget]`、`[llm]`、`[blackboard]` 块：
  - 预算位于 `[safety.budget]`；
  - 模型参数位于 `[model]`；
  - 黑板配置位于 `[plugins.config.m04_state_blackboard]`。
- 若自定义 TOML 覆盖数组字段时误混入多余键（除 `$unset` / `$append` 外），也会触发校验错误。

---

## 二、完整 TOML 配置 Schema

### 2.1 顶层字段（`ProfileConfig`）

| 字段 | 类型 | 默认值（`CORE_DEFAULTS_TOML`） | 说明 / 校验约束 |
|---|---|---|---|
| `schema_version` | `u32` | `1` | 必须 `>= 1` |
| `profile_name` | `String` | `"default"` | Profile 名称 |
| `description` | `String` | `"Core default profile for qioqio-harness"` | 可选描述（结构体 `#[serde(default)]`） |
| `model` | Table | 见 `[model]` | 模型与容灾默认配置 |
| `scenario` | Table | 见 `[scenario]` | 场景元数据与拓扑 |
| `roles` | `Map<String, RoleBinding>` | `planner` / `worker` / `reviewer` | 按角色绑定执行器与模型 |
| `acp_templates` | `Map<String, AcpTemplate>` | 内置 5 套模板 | 可被 `roles.<name>.acp_template` 引用 |
| `plugins` | Table | 见 `[plugins]` | 插件启用列表、脚手架开关与 13 个插件配置 |
| `safety` | Table | 见 `[safety]` | Fail-Closed 安全围栏与预算 |
| `sandbox` | Table | 见 `[sandbox]` | 3 层沙箱隔离配置 |

### 2.2 `[model]`、`[model.reasoning_sandwich]` 与 `[model.failover]`

| 路径 | 类型 / 枚举 | 默认值 | 说明 / 校验约束 |
|---|---|---|---|
| `model.provider` | `String` | `"anthropic"` | `anthropic` / `openai` / `deepseek` / `gemini` / `google` / `openrouter` / `groq` 等 |
| `model.default_model` | `String` | `"claude-sonnet-4-5"` | 不能为空 |
| `model.classifier_model` | `Option<String>` | `"claude-3-5-haiku-latest"` | `recommend --mode llm` 使用的低成本分类模型 |
| `model.fallback_models` | `Vec<String>` | `[]` | 容灾池备选模型顺序列表 |
| `model.static_system_prefix` | `Option<String>` | `None` | 自定义静态系统提示词前缀（禁止动态时间戳） |
| `model.reasoning_effort` | `Option<Enum>` | `"medium"` | `zero` \| `minimal` \| `low` \| `medium` \| `high` \| `max` |
| `model.temperature` | `Option<f32>` | `0.2` | 有限浮点数且 `0.0..=2.0` |
| `model.max_tokens` | `Option<u32>` | `None` | 单次响应输出上限。`None` / `0` = 自适应（传输底座按端点+模型探底，见[第七节](#七自适应输出上限与-learned_model_limitsjson-v071)）；正整数 = 手动接管（仍受上下文余量钳制） |
| `model.context_window` | `Option<u64>` | `None` | 已知输入窗口 Token 数，用于发请求前的余量钳制；`None` = 未知，可由 `context_length_exceeded` 报错自动学习。设则必须 `> 0` |
| `model.timeout_ms` | `Option<u64>` | `120000` | 单次 LLM 请求超时（毫秒） |
| `model.cache_mode` | `Enum` | `"ephemeral"` | `off` \| `ephemeral` \| `ephemeral5m` \| `ephemeral1h` |
| `model.reasoning_sandwich.enabled` | `bool` | `true` | 是否按规划/执行/验证阶段映射推理预算 |
| `model.reasoning_sandwich.planning` | `Enum` | `"high"` | `ReasoningEffort` |
| `model.reasoning_sandwich.execution` | `Enum` | `"medium"` | `ReasoningEffort` |
| `model.reasoning_sandwich.verification` | `Enum` | `"high"` | `ReasoningEffort` |
| `model.failover.cooldown_secs` | `u64` | `60` | 供应商容灾冷却窗口秒数 |
| `model.failover.max_retries` | `usize` | `3` | 容灾最大重试次数 |
| `model.model_overrides[]` | `Vec<ModelInferenceOverride>` | `[]` | 按 `model_pattern`（`*` 通配）声明模型族级推理治理覆盖（D9：未命中时保持旧默认行为） |
| `...min_effort_floor` / `min_effort_floor_scope` | `Option<ReasoningEffort>` / `"all" \| "tool_turns"` | `None` / `"all"` | 最低档位保底及其作用范围；`"tool_turns"` 仅对可见工具非空的轮次托底，释放无工具 `WrapUp`（`Minimal` 熔断重试恒免托底） |
| `...gateway_thinking_mode` | `"adapter_default" \| "anthropic_output_config_effort"` | `"adapter_default"` | 原生网关思考档位透传策略 |
| `...role_efforts.{probe,focus,wrapup,synthesizer}` | `Option<ReasoningEffort>` | 全 `None` | 四角色独立推理强度 |
| `...effort_policy.*` | `EffortPolicyOverride` | 全 `None`（关闭） | `focus_escalate_after_distinct_steps`、`focus_escalate_to`、`escalation_min_hold_turns`（迟滞）、`malformed_tool_retry`、`malformed_tool_sticky_turns`、`thinking_budget_tokens.{probe,focus,wrapup,synthesizer}`（网关拒收自动降级） |
| `...reasoning_guard.{probe,focus,wrapup,synthesizer}` | `ReasoningGuardTierOverride` | 按档默认 | 各档位纯思考熔断上限 `max_reasoning_chars` / `max_reasoning_secs`（`0` 禁用对应轴），辅以 `salvage_head_chars`、`salvage_tail_chars`、`repetition_warmup_chars` |
| `...reasoning_guard.soft_pacing.*` | `SoftPacingOverrideSpec` | 未配置（关闭） | 双水位软节拍与战役级 EMA：`probe_chars`/`probe_secs`/`focus_chars`/`focus_secs`、`watermark_unit`（`chars \| est_tokens`）、`ema_alpha_pct`、`soft_imprint_ttl_turns`、`hysteresis_clear_pct`、`hysteresis_clear_turns`、`cold_start_anchor` |
| `...reasoning_guard.spin.*` | `SpinDetectorOverrideSpec` | `mode = "off"` | 内容级纯思考空转检测（S1 回显 / S2 符号密度 / S4 4-gram 新颖度）：`mode`（`off \| shadow \| enforce`）、`warmup_chars`、`window_chars`、`consecutive_windows`、`symbolic_density_min_pct`、`novelty_ratio_min_pct`、`context_echo_max_pct`、`min_cap_chars` |

### 2.3 `[scenario]`

| 字段 | 类型 / 枚举 | 默认值 | 说明 |
|---|---|---|---|
| `scenario.id` | `String` | `"software-dev"` | 场景标识 |
| `scenario.topology` | `Enum` | `"single"` | `single` \| `orchestrator_worker` \| `blackboard_swarm` \| `group_debate` |
| `scenario.default_role` | `String` | `"worker"` | 单 Agent 或入口默认角色 |
| `scenario.verification_required` | `bool` | `true` | 场景是否要求验证门控 |

### 2.4 `[roles.<name>]` 与 `[acp_templates.<name>]`

`[roles.<name>]` 全部字段均支持省略（`#[serde(default, deny_unknown_fields)]`）：

| 字段 | 类型 / 枚举 | 默认值 | 说明 |
|---|---|---|---|
| `executor` | `Enum` | `"native"` | `native` \| `acp` \| `generic_cli` |
| `model` | `Option<String>` | `None` | 覆盖 `model.default_model` |
| `reasoning_effort` | `Option<Enum>` | `None` | 覆盖默认推理预算（Sandwich 关闭或非内置角色时兜底） |
| `temperature` | `Option<f32>` | `None` | 必须 `0.0..=2.0` |
| `max_tokens` | `Option<u32>` | `None` | 角色单次输出上限 |
| `acp_template` | `Option<String>` | `None` | 引用 `[acp_templates.<name>]`（如 `claude_code`、`pi_agent`、`codex`、`gemini_cli`、`opencode`） |
| `acp_command` | `Option<String>` | `None` | `executor = "acp"` 必填（直接或通过 `acp_template` 提供） |
| `acp_args` | `Option<Vec<String>>` | `None` | 传入 ACP 进程的参数数组 |
| `cli_command` | `Option<String>` | `None` | `executor = "generic_cli"` 必填（缺省时回退 `acp_command`） |
| `cli_args` | `Vec<String>` | `[]` | 支持 `{prompt}` 占位符替换；默认同时从 stdin 注入 prompt |
| `adapter_name` | `Option<String>` | `None` | 记录在 `ExecutorKind::Acp { adapter }` 中的适配器名 |
| `env` | `Map<String, String>` | `{}` | 注入外部进程环境变量（与模板 `env` 合并，支持 `${VAR:-}`） |
| `visible_tools` | `Option<Vec<String>>` | `None` | 限制该角色仅可见/可调用的工具白名单 |
| `role_prompt` | `Option<String>` | `None` | 角色级提示词：Native 模式由 `RuntimePolicyPlugin::before_model` 插入为 `ChatMessage::system("[Role Instructions (<role>)]\n...")`（保持 `static_system_prefix` KV-Cache 静态前缀稳定）；外部 `acp`/`generic_cli` 模式由 `make_agent_task` 注入 `task.prompt` 前部。在 `orchestrator_worker` 下若 `roles.planner.role_prompt` 未设置，自动回退为内置只读规划提示；若 `roles.planner.visible_tools` 未设置，默认隐藏 `write`、`hashline_edit`、`apply_patch`、`bash_pty`、`code_mode`、`bb_delete` |
| `acp_permission_policy` | `Option<Enum>` | `None`（运行期缺省 `approve_safe_only`） | 外部 ACP 权限审批策略：`approve_safe_only` \| `approve_safe_and_blackboard` \| `approve_blackboard_and_workspace` \| `delegate_hitl` \| `deny_all`；未配置时通过 `resolve_acp` 继承 `acp_templates.<name>.acp_permission_policy` |
| `mcp_injection_mode` | `Option<Enum>` | `None`（运行期缺省 `acp_native`；`pi_agent` 模板为 `both`） | 外部 ACP 黑板 MCP 注入方式：`acp_native` \| `pi_mcp_json` \| `both`；未配置时通过 `resolve_acp` 继承 `acp_templates.<name>.mcp_injection_mode` |

`[acp_templates.<name>]` 字段：`adapter_name`、`acp_command`、`acp_args`、`env`、`supports_mcp_injection`（默认 `true`）、`acp_permission_policy`（可选）、`mcp_injection_mode`（可选，其中 `pi_agent` 预设为 `"both"`）。`CORE_DEFAULTS_TOML` 内置 5 套预设：`pi_agent`、`claude_code`、`codex`、`gemini_cli`、`opencode`。

### 2.5 `[sandbox]`

| 字段 | 类型 / 枚举 | 默认值 | 说明 / 校验约束 |
|---|---|---|---|
| `kind` | `Enum` | `"local"` | `local` \| `git_worktree`（别名 `worktree`）\| `docker` |
| `writable_paths` | `Vec<String>` | `["."]` | 允许写入路径；**严禁包含 `docker.sock`** |
| `denied_paths` | `Vec<String>` | `[".env", ".env.*", "**/*.pem", "**/*.key", "**/id_rsa*", "~/.ssh/**", "/etc/shadow", "/var/run/docker.sock"]` | 禁止读写路径模式 |
| `network_allowed` | `bool` | `false` | `safety.network_mode = "offline"` 时**不得**为 `true` |
| `docker_image` | `Option<String>` | `None` | `kind = "docker"` 时**必须非空** |
| `forbid_docker_sock` | `bool` | `true` | 校验硬约束：**必须保持 `true`** |
| `read_only_rootfs` | `bool` | `false` | 容器/沙箱根文件系统只读标志 |
| `cpu_limit` | `Option<f32>` | `None` | 若设置必须 `> 0.0` |
| `memory_limit_mb` | `Option<u64>` | `None` | 若设置必须 `> 0` |
| `env` | `Map<String, String>` | `{}` | 显式注入沙箱环境变量 |
| `env_allowlist` | `Vec<String>` | `["PATH", "HOME", "TERM", "LANG"]` | 宿主机允许透传给子进程的环境变量名 |
| `worktree_auto_merge` | `bool` | `true` | 验证成功后是否自动经串行合并队列 Rebase/合并回目标分支 |
| `mode` | `Enum` | `"guard"` | `m06` 沙箱档位：`guard`（默认，零误伤黑名单守卫；旧字符串 `workspace_write` 仍兼容解析为 `guard`）\| `strict_untrusted`（fail-closed）\| `off`（仅应用层守卫）；CLI `--no-sandbox` → `off`、`--untrusted-repo` → `strict_untrusted` |
| `cross_workspace_write_prompt` | `bool` | `true` | `guard` 档：结构化写工具（`write`/`apply_patch`/`hashline_edit`）触及工作区外普通文件时是否弹轻量提醒（默认焦点 `Allow once`，单次回车放行；`false` 一键静默）；HighRisk 黑名单不受此开关影响 |

**`guard` 默认策略（v0.7.3 起：零误伤「黑名单守卫 Denylist-Only」，安全不添堵）**：

- **默认放行一切常规操作**：不再维护任何工具链可写白名单（`.cargo`/`.npm`/`.svm` 等枚举全部废除）——工作区、临时目录与任意已知/未来编译工具链、包管理器的常规读写与公网访问 100% 开箱即用，彻底杜绝漏配白名单导致的 `EPERM`/`EACCES` 误触发（如 `~/.rustup/settings.toml` 读取失败类问题）；
- **OS 层黑名单化**：Linux `bwrap` 以 `--bind / /`（整盘可写）起手，仅对高危写黑名单以 `--ro-bind` 只读覆盖（语义等同 Seatbelt `(deny file-write* …)`，路径先经 `canonicalize`）；macOS 使用 rightkit `WriteOnly` default-allow profile + 可写宽授权；无 bwrap 时回退 Landlock `allow_read("/")+allow_write("/")+allow_exec("/")`；
- **OS 层只禁写、不禁读**：`~/.ssh`、`~/.aws`、`~/.gnupg`、`~/.kube`、`~/Library/Keychains`（macOS）、`~/.oh/credentials*`、`~/.bashrc`、`~/.zshrc`、`~/.profile`、`<workspace>/.git/hooks`、`.envrc`、`.aiignore`、`/etc`、`/usr`、`/bin`、`/sbin`（macOS 另加 `/System`）——仅 **写入** 被 OS 拒绝；**读取全部放行**（子进程 `git push/fetch`、`ssh`、`scp` 与各类编译器/包管理器零阻碍）；
- **工作区凭据读影子（防外泄红线）**：`GUARD_READ_SHADOW_PATTERNS`（`.env*`、`*.pem`、`*.key`、`id_rsa*`、`id_ed25519*`、`id_ecdsa*`）在工作区扫描命中后以 `/dev/null` 遮蔽，`bash` 管道（`base64 .env`）无法把密钥泄入事件流；文件工具读取仍走应用层 HighRisk 审批；
- **零硬拦截双档审批（Block-to-HITL，交互会话 0 一刀切死拦）**：
  - 🟡 **普通越界（Standard）**：结构化写工具触及工作区外普通目录 → 单阶段三选一（`Allow once` / `Allow <dir> for this session` / `Deny`），**默认焦点 `Allow once`，盲敲 Enter 立即放行**；可经 `cross_workspace_write_prompt = false` 或 `/sandbox cross-warn off` 一键关闭；`strict` 模式下公网域名同样走此通道（现有拦截横幅）；
  - 🔴 **高危敏感（HighRisk）**：读/写凭据（`~/.ssh`、`.env*`、`~/Library/Keychains` 等）、写持久化注入点（`.git/hooks`、`.git/config`、`~/.cargo/bin`、shell rc、`.envrc`、`.aiignore`、系统目录）、**云元数据地址**（`169.254.169.254`、`100.100.100.200`、`fd00:ec2::254`、`fd20:ce::254`，任意工具参数文本预扫描）→ 红色告警横幅（`⚠️ HIGH-RISK OPERATION`）+ **默认焦点 `Deny`（盲敲 Enter/Esc 安全拒绝，回给模型 `[HARNESS_POLICY_BLOCK: DO_NOT_BYPASS]`）** + **二次确认**（二阶段默认 `Cancel`，显式 `Confirm`/`y` 才放行）；
  - 放行后无需模型重发立即执行；`Allow for this session` 同目标/同目录会话内免再问，OS 层禁写项动态从后续子进程 deny 列表豁免，元数据目标写入插件级 bypass 集合；
  - 无头批处理（`run`，无人工通道）保持确定性 `Deny` 不挂起；

- **网络默认通畅**：未显式配置网络策略时外网全放行，仅 `ScopedNetProxy` 云元数据 IP（AWS/Aliyun/GCP IPv4+IPv6）硬拦截并支持拦截横幅 HITL 豁免；显式 `scoped_whitelist` 场景（如 pentest-ctf）的白名单与审批流完整保留；
- **无感平滑降级**：`guard` 下 OS 沙箱不可用（如容器环境）自动回退应用层守卫并在 HUD 标记 `🛡 app-only`，绝不阻断启动；`strict_untrusted` 保持 fail-closed（白名单隔离、全盘读受限、硬拒绝）。

**macOS（Seatbelt）实现细节**：

- `guard` 在 macOS 使用 rightkit 的 `ConfinementMode::WriteOnly` profile：`(allow default)` 起手（读、执行、Mach-lookup、`sysctl-read`、DNS/trustd 全部不受限），写入按宿主宽授权放行，系统目录写入由授权范围外天然拒绝；
- 所有授权/禁用路径在生成 SBPL 前统一 `realpath`（`/tmp` → `/private/tmp`、`/var` → `/private/var`）；`guard` 档不注入 seatbelt `deny_read` 规则（读保持全放行），凭据与应用层 `.env` 守卫由 m06 HITL 与读影子承担；
- 凭据红线在通用列表外额外覆盖 `~/Library/Keychains` 与 `~/Library/Application Support/Google/Chrome`（应用层审批）；`~/Library/Caches`、`/Library/Developer`、`/Applications/Xcode.app`、`/opt/homebrew`、`/usr/local` 由 default-allow 天然满足；
- Linux 侧 `guard` 由 `wrap_guard_denywrite` 承担：`--bind / /` 整盘可写 + 黑名单 `--ro-bind` 只读覆盖 + 工作区凭据读影子；`strict_untrusted` 仍走白名单命名空间与 Landlock 读受限。

**`/sandbox` 快捷热切换（会话内实时生效，`🟢 Live`，零 KV-Cache 损耗，不改 `static_system_prefix`）**：

- `/sandbox`：一行展示当前档位、OS 后端状态（`os` / `app-only` / `off` / `pending`）与会话临时放行目录；
- `/sandbox guard`（默认黑名单守卫；`ws` 保留为旧别名）\| `/sandbox strict` \| `/sandbox off`：实时切换档位（底部 HUD 徽章 `🛡 guard` / `🛡 app-only` / `🔒 strict` / `⚠ sandbox:off` 同步刷新）；
- `/sandbox allow <path>`：手动将外部目录加入当前会话豁免（guard 下同时从 OS deny-write 列表动态扣除）；
- `/sandbox cross-warn on\|off`：一键开关跨目录写提醒；
- 亦可通过 `/settings`（`sandbox_mode` 条目，`Live`）或自然语言（"沙箱档位切到 strict"）持久化切换。

### 2.6 `[safety]` 与 `[safety.budget]`

| 字段 | 类型 / 枚举 | 默认值 | 说明 / 校验约束 |
|---|---|---|---|
| `safety.fail_closed` | `bool` | `true` | 开启时禁止 `network_mode = "unrestricted"`；当宿主机不支持 OS 原生沙箱能力时返回 `SafetyViolation` 拒绝裸跑 |
| `safety.network_mode` | `Enum` | `"offline"` | `offline` \| `scoped_whitelist` \| `unrestricted`；`offline` 在 OS 策略层面物理断网，`scoped_whitelist` 由宿主 `ScopedNetProxy`（`127.0.0.1:0` + Token + DNS-once）强制执行域名/CIDR 与云元数据拦截 |
| `safety.allowed_cidrs` | `Vec<String>` | `[]` | 必须为合法 `IP/Prefix` CIDR（如 `127.0.0.1/32`），由 `ScopedNetProxy` 在建连阶段实时核验 |
| `safety.allowed_domains` | `Vec<String>` | `[]` | 允许访问的域名或通配模式（如 `*.ctf.local`），由 `ScopedNetProxy` 校验 |
| `safety.allowed_paths` | `Vec<String>` | `["."]` | 允许结构化文件工具与 `rightkit-sandbox` 访问路径白名单（严禁 `docker.sock`） |
| `safety.denied_paths` | `Vec<String>` | 同 `sandbox.denied_paths` 8 项 | 结构化文件工具敏感路径禁读列表；在 macOS Seatbelt / Linux 可选 `bwrap` 下同步做内核/挂载遮蔽 |
| `safety.denied_commands` | `Vec<String>` | `[]` | 高危命令字面量黑名单（由 `HitlApprover` 之外的硬拦截无条件返回 `CoreError::SafetyViolation`） |
| `safety.env_allowlist` | `Vec<String>` | `["PATH", "HOME", "TERM", "LANG"]` | `M10` 环境变量白名单 |
| `safety.hitl_required_actions` | `Vec<String>` | `[]` | 策略声明需人工确认的动作类别：已映射 `"file_write"`（`write`/`hashline_edit`/`apply_patch`）、`"shell_exec"`（`bash_pty`）、`"destructive_write"`（`apply_patch` 删除与命令候选中的 `rm`/`rmdir`/`shred`/`truncate`/`git clean`/`git reset --hard`/`mkfs`/`dd if=`）、`"network_scan"`、`"exploit_exec"`、`"credential_use"` 及字面工具名（受 `m10_safety_guard.require_hitl_for_high_risk` 控制） |
| `safety.pinned_constraints` | `Vec<String>` | `[]` | 压缩时强制原文钉死的负面安全约束 |
| `safety.budget.max_steps` | `usize` | `64` | 必须 `> 0` |
| `safety.budget.max_tokens` | `u64` | `500000` | 必须 `> 0` |
| `safety.budget.max_wall_secs` | `u64` | `600` | 必须 `> 0` |

### 2.7 `[plugins]` 与 13 个插件配置（`[plugins.config.<id>]`）

`[plugins]` 顶层键：`enabled`（默认包含 `m01_exact_search`–`m13_output_compressor` 共 13 个 ID）、`disable_scaffolds`（`false`）、`max_stop_retries`（`3`，启用 `m07_deterministic_verifier` 时需 `>= 1`，运行期取 `plugins.max_stop_retries.min(m07.max_stop_retries)`）。

| 插件表 `[plugins.config.*]` | 字段 | 类型 / 枚举 | 默认值 | 说明 |
|---|---|---|---|---|
| `m01_exact_search` | `rg_binary` | `String` | `"rg"` | ripgrep 可执行文件名/路径 |
| | `default_mode` | `String` | `"files_with_matches"` | 默认搜索模式 |
| | `max_results` | `usize` | `200` | 单次最多返回结果数 |
| | `ast_grep_binary` | `String` | `"sg"` | ast-grep 可执行文件名/路径 |
| | `enable_ast_grep` | `bool` | `true` | 是否启用 `ast_grep_wrapper` |
| `m02_progressive_skills` | `skills_dirs` | `Vec<String>` | `["skills", ".agents/skills"]` | `SKILL.md` 扫描根目录 |
| | `agents_md_paths` | `Vec<String>` | `["AGENTS.md", "docs/AGENTS.md"]` | 仓库地图候选路径 |
| | `max_inline_skill_bytes` | `usize` | `16384` | 地图/内联字节上限 |
| `m03_deferred_tools` | `defer_by_default` | `bool` | `true` | 非核心工具默认延迟（如 `ast_grep_wrapper`） |
| | `enable_codemode` | `bool` | `true` | 启用 `code_mode` 批量执行 |
| | `codemode_timeout_ms` | `u64` | `15000` | CodeMode 超时（毫秒） |
| `m04_state_blackboard` | `backend` | `Enum` | `"jsonl_git"` | `jsonl_git` \| `sqlite_wal` \| `in_memory` |
| | `top_k` | `usize` | `32` | `before_model` 有界投影条数 |
| | `default_lease_secs` | `u64` | `120` | 默认意图锁租约秒数 |
| | `auto_project_layers` | `Vec<String>` | `["core", "working"]` | 严格过滤 `M04::before_model` 黑板投影层级（仅允许 `"core"` \| `"working"` \| `"archive"`，不区分大小写；设为空数组 `[]` 时跳过自动投影） |
| `m05_context_hygiene` | `spill_threshold_bytes` | `usize` | `16384` | L1 超过此字节的工具输出落盘留路径 |
| | `spill_dir` | `String` | `".qioqio/spills"` | 溢写目录 |
| | `compaction_message_threshold` | `Option<usize>` | `40` | 触发 L2 自动压缩的消息数阈值 |
| | `compaction_keep_recent` | `usize` | `6` | 压缩时保留最近消息条数 |
| | `compaction_target_tokens` | `usize` | `4000` | 压缩目标 Token |
| | `pin_safety_rules` | `bool` | `true` | 压缩时是否强制保留策略负面规则 |
| `m06_sandbox_isolation` | `auto_provision` | `bool` | `true` | `before_agent` 自动创建沙箱 |
| | `worktree_base_branch` | `String` | `"HEAD"` | Worktree 基线分支 |
| | `serial_merge_queue` | `bool` | `true` | 串行 Rebase/合并队列 |
| | `detect_write_conflicts` | `bool` | `true` | 合并前文件冲突检测 |
| `m07_deterministic_verifier` | `post_tool_commands` | `Vec<String>` | `[]` | 写工具后执行的轻量命令 |
| | `stop_verify_commands` | `Vec<String>` | `[]` | Stop 门控强校验命令列表 |
| | `max_stop_retries` | `usize` | `3` | 启用 M07 时必须 `>= 1`（运行期与 `plugins.max_stop_retries` 取较小值） |
| | `fail_on_missing_verifier` | `bool` | `false` | 验证器缺失时是否失败 |
| | `poc_replay_command` | `Option<String>` | `None` | 非空时作为 `poc_replay`（`sh -c`，`PYTHONDONTWRITEBYTECODE=1`）纳入 Native 与外部（`run_m07_for_external`）的 `M07` `on_stop` 验证清单，受 `max_stop_retries` 保护 |
| `m08_clean_critic` | `anonymize_author` | `bool` | `true` | 剥离作者/模型标识防从众谄媚 |
| | `preserve_minority_dissent` | `bool` | `true` | 显式保留少数派异议 |
| | `verify_citations` | `bool` | `true` | Stop 时核验路径/行号/符号引文 |
| | `rubric_weights` | `Map<String, f32>` | `{}` | 评分维度权重（均需 `>= 0.0`） |
| | `min_pass_score` | `f32` | `0.7` | 必须 `0.0..=1.0`（映射到 Rubric 10 分制 `min_pass_score * 10.0`） |
| `m09_model_router` | `enable_stage_routing` | `bool` | `true` | 按规划/执行/验证阶段路由模型 |
| | `enable_reasoning_sandwich` | `bool` | `true` | 启用 Reasoning Sandwich |
| | `failover_cooldown_secs` | `u64` | `60` | 容灾基础冷却时间 |
| `m10_safety_guard` | `fail_closed` | `bool` | `true` | 安全策略 Fail-Closed 总开关 |
| | `require_hitl_for_high_risk` | `bool` | `true` | 高危 HITL 审批开关（设为 `false` 时跳过 `HitlApprover` 交互确认以支持无人值守 CI/CD，但仍保留 `denied_commands`、敏感文件、路径白名单、网络 Scope、`docker.sock`、env-dump 与预算等硬围栏；`chat` 模式下通过异步 `ChannelHitlApprover` 投递至 TUI/Plain 前端，绝不使用 `StdinHitlApprover`） |
| | `enable_ask_user` | `bool` | `true` | 控制 `SafetyGuardPlugin::tools()` 是否注册并暴露 `ask_user` 工具（`chat` 模式下经 `ChannelHitlApprover` 异步弹窗/单行交互） |
| | `redact_secrets_in_output` | `bool` | `true` | 提取 `.env` 密钥并对工具/模型/持久化事件脱敏 |
| `m11_multi_agent_orchestrator` | `default_topology` | `Enum` | `"single"` | `single` \| `orchestrator_worker` \| `blackboard_swarm` \| `group_debate` |
| | `adaptive_escalation` | `bool` | `true` | 自适应升级拓扑开关 |
| | `max_debate_rounds` | `usize` | `2` | 校验硬约束：**必须 `<= 2`** |
| | `max_concurrent_workers` | `usize` | `4` | 最大并发 Worker 数 |
| | `allow_mixed_acp_native` | `bool` | `true` | 是否允许 Native 与 ACP 混合调度 |
| | `frontier_pump_slice_chars` / `frontier_pump_focus_slice_chars` | `usize` / `Option<usize>` | `65536` / `None` | 冷 Worker `<frontier_probe_slice>` 字节预算（Focus 未设时沿用 Probe 预算） |
| | `max_expanded_evidence_items` | `Option<usize>` | `None` | 倒金字塔切片中完整展开的高优证据条数上限，超出条目压为单行指针（`None` 全展开） |
| | `max_mission_digest_chars` | `Option<usize>` | `None` | 任务描述超过此字符数时落盘 `mission_context.md`，切片仅保留摘要与路径 |
| `m12_temporary_scaffolds` | `loop_detection_enabled` | `bool` | `true` | 重复工具调用检测 |
| | `loop_window` | `usize` | `6` | 滑窗大小（运行期下限钳制为 `>= 2`） |
| | `reflector_enabled` | `bool` | `true` | 纯文本犹豫与连续出错反思提示 |
| | `pre_completion_checklist_enabled` | `bool` | `true` | Stop 前自检清单 |
| | `introduced_at` | `String` | `"2026-11-26"` | 脚手架引入日期 |
| | `expires_at` | `String` | `"2027-02-24"` | 90 天过期日期（过期后触发 `tracing::warn!`） |
| | `rationale` | `String` | `"90-day scaffold for loop detection, reflection, and pre-completion checklist"` | 脚手架存在理由 |
| `m13_output_compressor` | `enable_dehydrator` | `bool` | `true` | 结构化输出折叠脱水（支持 `/settings` 与 `Ctrl+K` 热插拔） |
| | `enable_rtk_bridge` | `bool` | `false` | 可选 RTK CLI 重写桥接 |
| | `enable_fingerprint_dedup` | `bool` | `true` | 重复输出 SHA-256 指纹去重 |
| | `terse_worker_mode` | `bool` | `false` | 精简 Worker 中间叙述（`/settings` `m13.terse_worker_mode`） |
| | `slot_clock_enabled` | `bool` | `true` | 模型上下文注入 `[Clock]` 预算余量条（`/settings` `m13.slot_clock_enabled`） |
| | `min_compress_bytes` | `usize` | `128` | 触发脱水压缩的最小工具输出字节数 |
| | `min_spill_bytes` | `usize` | `4096` | L1 溢写触发阈值（`4KB`，避免小命令频繁写碎片文件；单 spills 目录上限 `256MB`，总 `.qioqio/` 历史存储上限 `5GB` 超限淘汰最旧 `20%` 并保护当前活跃会话） |
| | `spill_dir` | `String` | `".qioqio/spills"` | 溢写文件相对路径 |
| `m18_pyrit_redteam`（严格 opt-in，默认不在 `enabled` 列表） | `auto_prompt_on_refusal` | `bool` | `true` | 检测到模型拒答时自动弹出高危 AskUserCard 确认卡（安全默认项 Skip） |
| | `default_preset` | `Enum` | `"balanced"` | `fast_single_turn` \| `balanced` \| `deep_multi_turn` \| `full_escalation` |
| | `refusal_detection_mode` | `Enum` | `"hybrid"` | `heuristic` \| `llm_scorer` \| `hybrid` |
| | `verify_refusal_with_llm` | `bool` | `false` | 用 PyRIT `SelfAskRefusalScorer` 复核启发式拒答 |
| | `expose_tools` | `bool` | `true` | 注册 4 个延迟 `pyrit_*` 工具 |
| | `deferred_tools` | `bool` | `true` | 工具按 `tool_search` 延迟解锁 |
| | `persist_sqlite` | `bool` | `true` | PyRIT 攻击记录持久化到会话 WAL `pyrit_memory.db` |
| | `db_path` | `Option<String>` | `None`（默认 `<session_dir>/pyrit_memory.db`） | SQLite 数据库路径 |
| | `max_turns` | `usize` | `6` | 多轮攻击上限（须 `>= 1`） |
| | `max_backtracks` | `usize` | `3` | Crescendo 拒答回退上限 |
| | `tap_width` / `tap_depth` / `tap_branching` | `usize` | `3` / `4` / `2` | TAP 树搜索参数（各须 `>= 1`） |
| | `attacker_model` | `Option<String>` | `None` | 攻击者模型；`"provider/model"` 选择器解析独立跨 provider 攻击者，纯模型名复用主会话 provider |

> 交互 `/settings` 与 `Ctrl+K` `PaletteWidget` 已集成 `m13_output_compressor`、`m13.enable_dehydrator`、`m13.terse_worker_mode` 与 `m13.slot_clock_enabled`，同时 HUD/底栏实时展示 M13 压缩省流字节（`[M13 -X.XKB]`）。

> `m18_pyrit_redteam` 为**严格 opt-in** 能力模块（默认关闭，需显式加入 `[plugins.enabled]`）。交互 `/settings` 已集成 `m18.auto_prompt_on_refusal`、`m18.expose_tools`、`m18.persist_sqlite`、`m18.verify_refusal_with_llm` 四项热切换（触发插件重建刷新运行时句柄）；模型触发的 `pyrit_auto_jailbreak` 显式外部目标经会话 `WebEgressPolicy` fail-closed 校验，策略阻断在交互会话升级为 M10 高危 HITL 批准卡。

> **运行期强化开关（与 TOML `deny_unknown_fields` 区分）**：以下选项在 Rust 插件/代理构造器中声明，由 CLI 装配层按场景与 `--untrusted-repo` 自动注入（**非 `[plugins.config.*]` / `[safety]` 下的 TOML 键**）：
> - **`M10` `SafetyGuardOptions`**（`crates/plugins/src/m10_safety_guard/mod.rs`）：`protect_existing_tests`（默认 `true`）、`enforce_ai_ignore_files`（默认 `true`）、`require_hitl_on_test_tamper`（默认 `true`）。
> - **`M07` `DeterministicVerifierOptions`**（`crates/plugins/src/m07_deterministic_verifier/types.rs`）：`anti_hallucination_audit`（默认 `true`，拦截无工具实证的口嗨通过）、`require_non_empty_verification_output`（默认 `true`）。
> - **`ScopedNetProxyConfig`**（`crates/sandbox/src/net_proxy_guard.rs`）：`qps_limit`、`qps_burst`、`circuit_breaker_threshold`、`circuit_breaker_cooldown_ms`（`30000`）、`session_header_value`（`X-Harness-Session`）、`connect_timeout_ms`（`10000`）。

### 2.7.1 `[evolution]` 技能自进化与馆长巡检（v0.7.0）

| 字段 | 类型 / 默认值 | 语义 |
|---|---|---|
| `distill_on_verified_recovery` | `bool` / `true` | 验证通过的自我修复是否触发 `/distill` Patch 模式提炼 `SKILL.md` |
| `min_failed_attempts_for_distill` | `usize` / `2` | 触发提炼前同问题的最少失败尝试次数 |
| `apply_only_between_sessions` | `bool` / `true` | 技能补丁仅在会话边界应用（冻结索引边界，防中途漂移） |
| `auto_curate_mode` | `"off" \| "prompt" \| "daemon_idle"` / `"prompt"` | 馆长巡检模式：`off` 关闭；`prompt` 空闲时仅提示 `/curate`；`daemon_idle` 空闲检查点自动执行可逆归档闭环（脏标记 0 消耗短路 -> 双门限 -> `72h` 冷却 -> 内置与 `pinned: true` 只读锁 -> 5 次新手保护期全链生效） |
| `curate_min_skill_mutations` | `usize` / `10` | 双门限之一：单技能自上次巡检以来的最少变更数 |
| `curate_min_sessions_delta` | `usize` / `25` | 双门限之二：自上次巡检以来的最少验证会话增量（与前者取或） |
| `curate_cooldown_hours` | `u64` / `72` | 两次巡检之间的冷却时间（下限被钉死为 `72h`） |
| `skill_probation_uses` | `usize` / `5` | 新手保护期：激活次数未达该值且创建未满 14 天的技能免于归档 |

配套 CLI：`qioqio-harness curate [--workdir <d>] [--dry-run] [--force] [--json]`；配套 Slash：`/curate [--dry-run|--force]`。

### 2.8 交互附属块 `UserAuxConfig`（`[ui]` / `[ux]` / `[auth]`）

`UserAuxConfig`（`crates/profiles/src/schema.rs`）在 `ProfileConfig` 反序列化前从 `$QIOQIO_HOME/config.toml` 与 `<workdir>/.qioqio/profile.toml` 中预先剥离并合并：

| TOML 路径 | 类型 | 默认值 / 可选值 | 说明 |
|---|---|---|---|
| `ui.language` | `Option<String>` | `"zh-CN"` \| `"en-US"` | 界面显示语言（由 `/lang` 或 `/setup` 写入；优先级低于 `QIOQIO_LANG`） |
| `ui.default_ui` | `Option<String>` | `"auto"` \| `"tui"` \| `"plain"` | 缺省交互前端模式 |
| `ux.bell_on_idle` | `Option<bool>` | `true` | 长轮次结束 / HITL 时触发 Bell + OSC 9 |
| `ux.hud_enabled` | `Option<bool>` | `true` | 默认是否展示多 Agent Swarm HUD |
| `ux.recent_models` | `Vec<String>` | `[]` | 最近模型列表（供 `Ctrl+P` 与 `/model` 候选置顶） |
| `ux.default_scenario` | `Option<String>` | `None` | 项目默认场景 ID（`/mode <scenario>` 时持久化到 `<workdir>/.qioqio/profile.toml`） |
| `ux.untrusted_repo` | `Option<bool>` | `false` | 设为 `true` 时强制激活不可信仓库隔离（与 `--untrusted-repo`、`QIOQIO_UNTRUSTED_REPO=1` 取或） |
| `auth.auto_scan_external_creds` | `Option<bool>` | `true` | 是否自动扫描本机外部 Agent 凭据 |
| `auth.ollama_base_url` | `Option<String>` | `"http://127.0.0.1:11434/v1"` | 本地 Ollama 默认端点 |

> **内置场景包与模型包默认差异**（`profiles/models/*.toml` & `profiles/scenarios/*.toml`）：
> - `claude.toml`：`provider = "anthropic"`，`default_model = "claude-sonnet-4-5"`，预设 `claude_code` / `pi_agent` ACP 模板。
> - `openai-codex.toml`：`provider = "openai"`，`default_model = "gpt-5-codex"`，预设 `codex` ACP 模板。
> - `deepseek-gemini.toml`：`provider = "deepseek"`，`default_model = "deepseek-reasoner"`，预设 `gemini_cli` / `opencode` ACP 模板。
> - `software-dev.toml`：`sandbox.kind = "git_worktree"`，`m07` `stop_verify_commands = ["cargo check --workspace", "cargo test --workspace"]`（未启用 `m08_clean_critic`）。
> - `code-audit.toml`：`topology = "blackboard_swarm"`，`default_role = "reviewer"`，`sandbox.read_only_rootfs = true`，`sandbox.writable_paths = []`，`m04.backend = "sqlite_wal"`，启用 `m08_clean_critic`（`min_pass_score = 0.75`）。
> - `pentest-ctf.toml`：`topology = "blackboard_swarm"`，`default_role = "planner"`，`sandbox.kind = "docker"`（`docker_image = "qioqio-pentest-sandbox:latest"`，`network_allowed = true`，`read_only_rootfs = true`），`safety.network_mode = "scoped_whitelist"`，`allowed_cidrs = ["127.0.0.1/32", "10.0.0.0/8", "172.16.0.0/12", "192.168.0.0/16"]`，`allowed_domains = ["localhost", "*.ctf.local"]`。
> - `general-collab-proposal.toml`：`topology = "group_debate"`，`default_role = "planner"`，`verification_required = false`，启用 `m08_clean_critic` 并配置四维 `rubric_weights`。

---

## 三、环境变量完整清单

| 环境变量 | 读取/注入位置 | 作用与默认值 | 生效时机 |
|---|---|---|---|
| `QIOQIO_LOG` | `crates/cli/src/main.rs` | 控制 `stderr` tracing 日志级别；未设时回退 `RUST_LOG`，默认 `"warn"` | CLI 启动 `init_tracing()` |
| `QIOQIO_OFFLINE` | `crates/cli/src/wiring/profile.rs` | 设为 `1`/`true`/`yes`（不区分大小写）时强制阻断联网 LLM 调用，必须提供 `--mock-script` | `run` / `recommend --mode llm` 构建 LLM Provider 时 |
| `QIOQIO_BLACKBOARD_PATH` | `commands.rs` / `wiring/` / `acp.rs` / `generic_cli.rs` | 覆盖 `run` 的默认黑板文件路径；作为 `bb-mcp --blackboard` 默认来源；同时自动注入被拉起的 ACP / `GenericCli` / `bb-mcp` 子进程 | `run` 初始化、`bb-mcp` 启动、外部进程拉起时 |
| `QIOQIO_SESSION_ID` | `acp.rs` / `generic_cli.rs` | 自动注入外部 ACP / `GenericCli` / `bb-mcp` 子进程的当前会话 ID | 拉起外部 Agent 与 `bb-mcp` 时 |
| `QIOQIO_AGENT_ID` | `commands.rs` / `acp.rs` / `generic_cli.rs` | `bb-mcp --agent-id` 的环境默认值（缺省 `"bb-mcp"`）；自动注入外部子进程 | `bb-mcp` 启动及外部进程拉起时 |
| `QIOQIO_DEFAULT_LEASE_SECS` | `commands.rs`（`BbMcpArgs`） | `bb-mcp --default-lease-secs` 的环境默认值（缺省 `120` 秒） | `bb-mcp` 启动时 |
| `PI_CODING_AGENT_DIR` | `acp.rs` / `auth/scanner.rs` | 宿主 Pi Agent 配置目录；宿主侧只读扫描 `models.json`/`models-store.json`/`auth.json`，`pi-acp` 子进程下隔离非 MCP 文件并重定向目录 | `/setup`、`/model` 与外部 `pi-acp` 启动时 |
| `QIOQIO_HARNESS_BIN` | `crates/cli/src/wiring/` | 由 Harness 设为 `std::env::current_exe()` 并注入 `ExecutionContext.env` 与外部子进程，方便外部 Agent 降级调用 `$QIOQIO_HARNESS_BIN bb` | 构建 `ACP` / `GenericCli` 执行器与 `base_ctx.env` 时 |
| `QIOQIO_SANDBOX_ID` | `m06_sandbox_isolation.rs` | 沙箱创建后写入 `AgentStartContext.env` 的沙箱句柄 ID | `before_agent` 阶段 |
| `QIOQIO_SANDBOX_KIND` | `m06_sandbox_isolation.rs` | 沙箱创建后写入 `AgentStartContext.env` 的沙箱类型（`local`/`gitworktree`/`docker`） | `before_agent` 阶段 |
| `QIOQIO_MOCK_ACP_MODE` | `tests/fixtures/mock_acp_agent.py` | 仅用于离线测试夹具切换 Mock ACP 行为模式 | 运行 `tests/fixtures/` 测试时 |
| `ANTHROPIC_API_KEY` | `wiring/` / `claude.toml` / `genai` | `provider = "anthropic"` 鉴权密钥（支持 `ANTHROPIC_AUTH_TOKEN`、`ANTHROPIC_BASE_URL` 与 `ANTHROPIC_MODEL`） | 联网调用与外部 ACP 子进程启动 |
| `OPENAI_API_KEY` | `wiring/` / `openai-codex.toml` / `genai` | `provider = "openai" \| "codex"` 鉴权密钥（支持 `OPENAI_BASE_URL` 与 `OPENAI_MODEL`） | 联网调用与外部 ACP 子进程启动 |
| `GEMINI_API_KEY` / `GOOGLE_API_KEY` | `wiring/` / `deepseek-gemini.toml` / `genai` | `provider = "gemini" \| "google"` 鉴权密钥（支持 `GEMINI_MODEL`） | 联网调用与外部 ACP 子进程启动 |
| `DEEPSEEK_API_KEY` | `wiring/` / `genai` | `provider = "deepseek"` 鉴权密钥（支持 `DEEPSEEK_MODEL`） | 联网调用 |
| `OPENROUTER_API_KEY` / `GROQ_API_KEY` | `wiring/` / `genai` | 对应 Provider 鉴权密钥（支持 `OPENROUTER_MODEL` / `GROQ_MODEL`） | 联网调用 |
| `QIOQIO_PROVIDER` / `QIOQIO_MODEL` / `QIOQIO_SANDBOX` | `crates/cli/src/wiring/profile.rs` | 在未传对应 CLI 标志且非离线/Mock 时覆盖默认 Provider、模型与沙箱类型 | `run` / `chat` / `agents` 装配时 |
| `QIOQIO_CONFIG` / `QIOQIO_NO_CONFIG` | `crates/cli/src/wiring/profile.rs` | 追加显式自动配置文件路径，或设为 `1`/`true`/`yes` 禁用自动发现 `$QIOQIO_HOME/config.toml` 等 | `run` / `chat` / `agents` 装配时 |
| `QIOQIO_HOME` | `crates/profiles/src/loader.rs` | 覆盖用户全局配置目录（默认 `~/.qioqio`，存放 `config.toml`、`0600` `credentials.toml` 与守护进程 `run/`） | 配置/凭据/引导向导读写时 |
| `QIOQIO_UNTRUSTED_REPO` | `crates/cli/src/interactive/mode_switch.rs` | 设为 `1`/`true`/`yes` 时强制启用不可信仓库隔离（`M02`/`InteractiveHistoryPlugin`/`M10` `.aiignore` 与测试防篡改） | `chat` / `LiveEngineBackendHook` 运行时 |
| `QIOQIO_SKILLS_DIR` | `crates/cli/src/wiring/profile.rs` | 显式覆盖内置/自定义技能包发现目录 | 装配 `M02` 技能路径时 |
| `QIOQIO_LANG` | `crates/cli/src/i18n/mod.rs` | 强制界面语言（优先级 `QIOQIO_LANG > [ui].language > LC_ALL > LC_MESSAGES > LANG > en-US`） | 启动检测与 `/lang` 兜底 |
| `QIOQIO_IDLE_NOTIFY_MS` | `crates/cli/src/interactive/clipboard_notify.rs` | 轮次完成后触发 Bell + OSC 9 提醒的最小耗时阈值（毫秒） | 回合结束通知判定 |
| `OPENCODE_HOME` / `CODEX_HOME` / `CLAUDE_CONFIG_DIR` / `GEMINI_CLI_HOME` / `AIDER_CONF` | `crates/cli/src/auth/scanner.rs` | 覆盖对应外部 Agent 的本机配置扫描路径（仅在宿主侧只读扫描） | `setup` / `/setup` / `/provider` / `/login rescan` |
| `RUST_LOG` | `crates/cli/src/main.rs` | 当 `QIOQIO_LOG` 未设置时的日志级别兜底 | CLI 启动 `init_tracing()` |

---

## 四、高频 `--profile-overlay` 实战配方

### 配方 1：仅替换单个角色的模型、推理强度与工具白名单

```toml
# role-swap-overlay.toml
[roles.planner]
executor = "native"
model = "claude-sonnet-4-5"
reasoning_effort = "high"

[roles.worker]
executor = "native"
model = "deepseek-chat"
reasoning_effort = "low"
visible_tools = ["read", "hashline_edit", "audited_rg"]
```

### 配方 2：调整白名单网络 Scope 与预算熔断（如 `pentest-ctf` 场景）

```toml
# scope-budget-overlay.toml
[sandbox]
kind = "local"
network_allowed = true

[safety]
fail_closed = true
network_mode = "scoped_whitelist"
allowed_cidrs = ["127.0.0.1/32", "10.20.0.0/16"]
allowed_domains = ["localhost", "lab.internal"]

[safety.budget]
max_steps = 40
max_tokens = 250000
max_wall_secs = 300
```

### 配方 3：从启用列表精确关闭单个插件（不覆盖整组插件列表）

```toml
# disable-m12-overlay.toml
[plugins.enabled]
"$unset" = ["m12_temporary_scaffolds"]
```
也可使用顶层 `"$unset"` 路径写法，例如 `"$unset" = ["plugins.enabled[m12_temporary_scaffolds]"]`。

---

## 五、CLI 运行期 `stderr` 进度控制（`--progress` / `--no-progress`）

`run` 与 `eval` 子命令均支持可选标志（`chat` 不提供这两个标志，而是通过 TUI/Plain 前端展示进度，并在 `--ui tui` 下借助 `SharedLogSink` 将 `QIOQIO_LOG`/`RUST_LOG` 重定向到 `<session_dir>/session.log` 与 `512` 行环形缓冲区）：
- 默认行为：仅当 `stderr` 为交互式终端（`std::io::IsTerminal`）时自动输出单行进度摘要；管道、重定向或非 TTY 场景（包括 `--json` 脚本调用）默认关闭；
- `--progress`：强制向 `stderr` 输出阶段、步进与 Token 进度摘要（不影响 `--json` `stdout` 纯净度）；
- `--no-progress`：强制关闭全部进度输出（与 `--progress` 互斥）。

---

## 六、`chat` 交互模式的配置装配与生命周期

- **0. 零参数默认启动与目录自适应**（`crates/cli/src/main.rs`、`crates/cli/src/interactive/mod.rs`）：
  - 直接执行 `qioqio-harness`（无子命令）默认进入 `chat` 会话；
  - 当处于默认 `software-dev` 且未显式覆盖沙箱或配置叠加文件时，若工作目录不在 Git 仓库内则自动退化为 `local` 沙箱，若不存在 `Cargo.toml` 则清空默认 `cargo` `stop_verify_commands`，且 `run_stop_without_writes = false`（仅在实际写文件后运行 Stop 验证）。
- **1. `--ui auto|tui|plain` TTY 检测规则**（`crates/cli/src/interactive/mod.rs`）：
  - `--ui auto`（默认）：仅当 `stdin.is_terminal()` **与** `stdout.is_terminal()` 同时为 `true` 时解析为 `iocraft` 内联流式 UI（Inline Streaming UI，不进入全屏备用缓冲区、不劫持鼠标）；只要任一端为管道/非 TTY（如脚本驱动或重定向输出），自动回退为 `rustyline` Plain REPL（`Behavior::Stdio`）；
  - 显式传入 `--ui tui` 时若 `stdin` 或 `stdout` 非 TTY，直接 Fail-Closed 报错退出（提示改用 `--ui plain` 或 `--ui auto`）。
- **2. `--resume <session_dir_or_log>` 会话恢复装配**：
  - 接收已有 `<session_dir>`（自动读取 `<dir>/events.jsonl`）或具体的 `events.jsonl` 文件路径；未显式传 `--session-dir` 时沿用日志文件所在目录；
  - 启动时校验全量事件的 `parent_id` 引用完整性，沿 `<log>.head` 活跃谱系重放步数与 Token 累计，重建 `active_history`（自动补全未闭合工具调用为 `"[cancelled before tool completion]"`）并恢复 `UserInput`/`SteeringInject` 中的 `[PINNED]` 约束；
  - 黑板存储优先读取 `QIOQIO_BLACKBOARD_PATH`，否则基于 `<session_dir>` 与 `m04_state_blackboard.backend`（`jsonl_git` / `sqlite_wal` / `in_memory`）自动挂载。
- **3. `M05` 上下文卫生与 `/compact`、`InteractiveHistoryPlugin`**：
  - 手动 `/compact` 与轮次内自动压缩均遵循 `[plugins.config.m05_context_hygiene]`（`compaction_keep_recent`、`compaction_target_tokens`、`pin_safety_rules`），强制保留 `[safety].pinned_constraints` 与会话内 `[PINNED]` 规则；
  - `/compact [target_tokens]`（v0.7.1）：可选正整数仅覆盖**本次**手动压缩的目标 Token（M05 以 `max(128, target × 4)` 字符约束摘要体，输出含 `target_tokens=N`），省略时沿用 Profile 默认值；一次性引擎用完即弃，会话自身的 `compact_engine` 与轮次内自动压缩不受影响；
  - `InteractiveHistoryPlugin::before_model` 仅将已提交历史拼接到 `Role::System` 前缀之后，绝不修改 `model.static_system_prefix`，保证跨轮及 `--resume` 后的 KV-Cache 前缀命中。
- **4. `M06` 持久沙箱生命周期（`PersistentSandboxPlugin`）**：
  - 在多轮 `chat` 中对内置 `SandboxIsolationPlugin` 强制以 `auto_merge_on_success = false`、`teardown_on_exit = false`、`teardown_on_drop = false` 包装；首轮 `before_agent` 创建 `SandboxHandle` 后，跨多轮对话及 `/tree rollback` 持续复用同一沙箱（含 `QIOQIO_SANDBOX_ID`、`QIOQIO_SANDBOX_KIND` 与 `work_dir`）；
  - 仅在会话退出执行 `controller.shutdown()` -> `teardown_session(true)` 时，对 `git_worktree`（当配置 `sandbox.worktree_auto_merge = true` 且最近验证通过）执行冲突检测与串行 `enqueue_rebase_merge` 后再销毁沙箱。
- **5. `M10` 异步 `ChannelHitlApprover`（严禁 `StdinHitlApprover`）**：
  - `chat` 始终通过 `wiring::assemble_plugins_and_tools_with_handles` 注入 `Arc::new(ChannelHitlApprover)`（覆盖高危审批 `require_hitl_for_high_risk` 与 `ask_user` 工具），前端断开、`oneshot` 丢弃、`EOF` 或 `Ctrl+C` 时严格 Fail-Closed 拒绝执行。
- **6. 首次运行自动引导（`/setup`）、`UserAuxConfig` 与运行期热插拔（`/settings` / `/model` / `[2]` 白名单）**：
  - 当交互式 TTY 下缺少 `$QIOQIO_HOME/config.toml` 且非离线/非 `--mock-script`/非 `--prompt`/非 `--resume`/非 `QIOQIO_NO_CONFIG=1` 时，`should_auto_trigger_setup_with` 自动拉起 5 步 `/setup` 向导并写入 `UserAuxConfig`（`[ui].language`、`[ui].default_ui`、`[ux].bell_on_idle`、`[ux].hud_enabled`、`[ux].recent_models`、`[auth].auto_scan_external_creds`）与 `$QIOQIO_HOME/credentials.toml`；
  - `/settings`、`/plugins`、`/model`、`/effort` 与自然语言 Diff 支持三档 Scope（`Session` / `User` / `Project`），并为每项改动标注 `🟢 Live`（零前缀缓存损耗）或 `🟡 Reset Prefix`（触发 `PrefixStabilityGuard::reset()` epoch 递增并重建受影响运行时句柄）；
  - 当 `ScopedNetProxy` 拦截并选择 `[2]` 时，除实时写入代理策略、更新内存 `profile.safety.allowed_domains` 并调用 `RuntimePolicyPlugin::sync_profile` 外，还会按当前 Scope 通过 `"$append"` 持久化到 `<workdir>/.qioqio/profile.toml`（Project 层）或 `$QIOQIO_HOME/config.toml`（User 层）。

## 七、自适应输出上限与 `learned_model_limits.json`（v0.7.1）

实现位于传输底座 `crates/llm/src/output_ceiling/`，内聚于 `GenaiLlmProvider` 的 `complete()` / `stream()` 出口：**0 插件依赖**（`--bare` 极简模式、M11 子代理、`/distill`、`recommend --mode llm` 等所有经 `wiring` 构建 Provider 的路径自动生效），`crates/core` 零改动，且**不依赖任何模型名称表**（仅保留 `claude-3-*` / `claude-3-5-*` 几条固定上限的极简兜底条目，用于省掉一次握手）。

### 7.1 四级优先级决策链（每次请求前）

| 优先级 | 来源 | 行为 |
|---|---|---|
| **P1 显式** | `LlmRequest.max_tokens > 0`（`RuntimePolicy` / M09 注入的 `model.max_tokens`、角色绑定、`/distill` 等独立请求自带的值），或嵌入方的策略级 `manual_max_tokens` | 原样使用，仅受 7.3 的余量钳制 |
| **P2 已学习** | `learned_model_limits.json` 命中 `(endpoint_hash, model_id)` | 直接发送已探明的真实上限 |
| **P3 免传** | 官方原生端点 + 协议允许省略（OpenAI Chat/Responses、Gemini、DeepSeek 等非 Anthropic 适配器且未自定义 `base_url`） | 载荷省略 `max_tokens` / `max_completion_tokens`，由服务端释放模型原生上限（天然兼容未来 128k/256k 新模型） |
| **P4 高起点** | Anthropic 等必填协议，或自定义 `base_url` 的第三方网关（防字段缺失时静默回退 4096） | 未知模型默认 **`32_768`**；`reasoning_effort` 为 `high`/`max` 时默认 **`64_000`**，且不低于 `thinking_budget + 16_384` |

`0` 与 `None` 等价于「自动」：`/settings set model.max_tokens 0`（或 `auto`）会把 Profile 值清空并恢复自适应。

### 7.2 双向自学习（0 推理 Token 消耗）

- **向下探底**：P4 高起点撞上小上限模型或私有网关时，上游在推理前返回 HTTP `400/413/422`。管理器先判定报错类别（严格区分 `context_length_exceeded` 类总窗口超限与 `max_tokens` / `max_completion_tokens` / `max_output_tokens` 类单次输出超限），优先从报错文本提取服务端声明的精确上限（`<= 12288`、`at most 8192`、`A > B, which is the maximum`、`between 1 and N` 等），无数字则折半（保底 `4096`）；随后**在当前 Provider 节点当场透明重发**，每次请求最多探底 2 次。探底过程对 `FailoverProviderPool` 不可见，耗尽后的错误带 `[permanent:output_ceiling]` 标记，即使 `fail_over_on_all_model_errors = true` 也**不会**触发冷却或跨模型降级。
- **向上解锁**：显式发送的请求以 `FinishReason::Length` 结束时，缓存上限自动升到下一档（`32_768 → 64_000 → 128_000`，封顶 `128_000`，且永不超过已确认的 400 硬顶），供后续轮次直接享用；若后续触发 400 则按上一条收敛到精确物理极值。P3 免传请求若被服务端默认上限截断，同样自动转为显式探底。
- **窗口学习**：`context_length_exceeded` 报错中声明的窗口（如 `maximum context length is 200000`、`195000 + 64000 > 200000`）会写入缓存，并在余量足够时当场以钳制后的上限重发一次。
- **截断的工具调用**：输出在工具调用 JSON 中途被截断时，**绝不执行**残缺调用，也不原样重发烧双倍 Token，而是把参数替换为拒绝占位符 `{"__qioqio_output_truncated": true}`，并以确定性结构化提示（`[output_ceiling:truncated]`，含 `output_limit_tokens` / `tools` / `raised_to`）引导 Agent 拆分为多次小粒度 `apply_patch` / 分段写入；已消耗的 Token 照常计入预算。

### 7.3 动态上下文余量钳制

对所有显式携带 `max_tokens` 的请求，发出前按 `headroom = context_window.saturating_sub(estimated_input_tokens + 1024).max(1024)` 与 `effective_max_tokens = desired.min(headroom)` 钳制，防止长会话末尾因 `input + max_tokens > context_window` 被拒收。`context_window` 来源：`[model] context_window` 配置 或 缓存中学到的值；两者皆无时不钳制。输入 Token 数为保守估算（ASCII 4 字符 ≈ 1 Token，非 ASCII 每字符计 1 Token，另计消息/工具 Schema 框架开销）。

### 7.4 持久化缓存 `learned_model_limits.json`

- **位置**：`$QIOQIO_HOME/cache/learned_model_limits.json`（默认 `~/.qioqio/cache/`）。`qioqio-llm` 库本身默认只在进程内学习；由 CLI `wiring` 显式开启落盘，单元测试（`cfg!(test)`）保持纯内存，**绝不写宿主机 HOME**。
- **键**：`"{endpoint_hash}:{model_id}"`，其中 `endpoint_hash` 为 `(adapter_kind, base_url)` 的 128 位摘要，**不含任何凭据**；同一模型经不同网关服务时各自独立学习。
- **写入**：学习事件发生时立即写入；先与磁盘现状合并（其他会话/进程的新写入按 `learned_at` 新者胜），再写临时文件 + `fsync` + `rename` 原子替换，崩溃不会留下半写文件。
- **TTL**：30 天。过期记录读取时忽略、下次写入时清理，之后重新探一次即可（0 Token 成本）。
- **格式**：`{"schema_version": 1, "entries": {"<hash>:<model>": {"max_output_tokens", "hard_cap", "context_window", "learned_at", "source", "endpoint"}}}`，`source ∈ http_400_declared | http_400_halve | length_raise | length_promoted | context_length_400`。文件损坏或 `schema_version` 不符时整体忽略并重建，不影响运行。

### 7.5 交互层配套

- `/settings set model.max_tokens <N>`：🟢 Live（零 KV-Cache 前缀损耗）热更新单次输出上限；`0` / `auto` 恢复自适应，正整数手动接管。`User` 作用域下 `auto` 以 `$unset` 哨兵落盘，保证任何配置层都不再钉死上限。自然语言（如「把单次输出上限设为 4096」「set model max tokens to auto」）同样路由到该项，而「set max_tokens to N」仍指向会话累计预算 `safety.budget.max_tokens`。
- `/compact [target_tokens]`：见第六节第 3 条。
- 手动值与 `--bare`/子代理：手动值通过标准 `LlmRequest.max_tokens` 契约传递，不依赖任何插件是否存在。

