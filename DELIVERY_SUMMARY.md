# qioqio-harness 交付总结（DELIVERY SUMMARY）

> [!NOTE]
> 本文档为项目首版交付里程碑的历史归档记录；日常使用、完整配置 Schema、离线评测 SOP、安全运维与外部 Agent 接入请优先查阅 [README.md](README.md) 与 [`docs/`](docs/) 目录。

> **工作区**：`/data/git/qioqio-harness`（Rust 2024 Workspace，9-Crate 零泄漏架构）
> **单二进制入口**：`qioqio-harness`（包名 `qioqio-cli`，`crates/cli`）
> **交付状态**：全部 9 个 Workspace Crates、4 层 Profile 体系、E2E 测试固件与架构交付文档均已完成并在离线确定性环境下全量验证通过。

---

## 一、工程目录结构与模块完成状态

| 目录 / Crate | 核心文件清单 | 职责与实现内容 | 完成状态 |
|---|---|---|---|
| **`crates/core` (`qioqio-core`)** | `src/{lib,types,error,model,event,session,tool,plugin,executor,blackboard,sandbox,engine}.rs` | 核心 Domain/Port Trait、`LlmProvider`、`Tool`/`ToolRegistry`、`HarnessPlugin`/`PluginManager`、`AgentExecutor`/`ExecutorRegistry`、`BlackboardStore`、`SandboxProvider`、`HarnessEngine`、`JsonlTreeEventLog`、FNV-1a `hash_static_prefix`、4 级 `Durability` 分层。已验证无任何 `genai`/`agent-client-protocol`/`rmcp` 泄漏。 | ✅ 已完成并冻结契约 |
| **`crates/llm` (`qioqio-llm`)** | `src/{lib,error,genai_adapter,failover,reasoning,prefix_guard,mock}.rs`、`tests/llm_offline_tests.rs` | `GenaiLlmProvider`（OpenAI / Anthropic / Gemini / DeepSeek 统一适配）、`FailoverProviderPool`（Transient/Permanent 错误分类与退避冷却）、`Reasoning` effort/budget 映射、`PrefixStabilityGuard`（KV-Cache 静态前缀防抖）、离线 `MockLlmProvider`。 | ✅ 已完成 |
| **`crates/sandbox` (`qioqio-sandbox`)** | `src/{lib,error,local,worktree,docker,snapshot}.rs`、`tests/sandbox_offline_tests.rs` | 3 层隔离后端：`LocalProcessProvider`（`env_clear()` 白名单、符号链接防逃逸）、`GitWorktreeProvider`（每 Agent 独立分支 + Rebase 串行合并队列 + 冲突检测）、`DockerProvider`（容器/网络/CPU/内存/只读根文件系统隔离）、状态快照。 | ✅ 已完成 |
| **`crates/tools` (`qioqio-tools`)** | `src/{lib,error,fs_tools,bash_pty,search,deferred,codemode,scheduler}.rs` | 5 个核心文件/终端工具（`read`/`write`/`hashline_edit`/`apply_patch`/`bash_pty`）、`AuditedRgTool` & `AstGrepWrapperTool`、`ToolSearchTool` & `DeferredToolMask`、`CodeModeTool` 批量执行与并发只读/写屏障调度器 `ToolScheduler`。 | ✅ 已完成 |
| **`crates/adapters` (`qioqio-adapters`)** | `src/{lib,error,native,acp,generic_cli,blackboard_mcp,mcp_client}.rs`、`tests/adapters_tests.rs` | `NativeExecutor`（包装 `HarnessEngine`）、`AcpAgentAdapter`（ACP v1（`agent-client-protocol 5.6.1`）`stdio` 子进程 JSON-RPC、权限策略、自动注入 `bb-mcp` 与 `QIOQIO_*` 环境变量）、`GenericCliAdapter`（通用 CLI 降级执行器）、`BlackboardMcpServer`（`rmcp` MCP `stdio` 服务）。 | ✅ 已完成 |
| **`crates/plugins` (`qioqio-plugins`)** | `src/{lib,error,m01_exact_search..m12_temporary_scaffolds}.rs`、`tests/plugin_lifecycle_integration.rs` | 全量 12 个 Harness 插件：M01 精确搜索、M02 `AGENTS.md`/渐进技能加载、M03 延迟工具披露与 `code_mode_batch`、M04 共享黑板（JSONL-Git / SQLite WAL / 租约）、M05 上下文 L1 溢写与压缩、M06 沙盒挂载、M07 构建/测试确定性验证、M08 独立洁净评审与引用核验、M09 分阶段路由/Reasoning Sandwich、M10 Fail-Closed 安全护栏/凭证脱敏/HITL、M11 多 Agent 编排拓扑、M12 临时脚手架（`--disable-scaffolds` 可一键剥离）。 | ✅ 已完成 |
| **`crates/profiles` (`qioqio-profiles`)** | `src/{lib,error,schema,loader,recommender}.rs`、`tests/profiles_tests.rs` | 4 层合并引擎（`CoreDefaults -> ModelProfile -> ScenarioProfile -> CliOverlay`，支持 `$unset` 哨兵擦除字段）及 `TaskRecommender`（确定性与 LLM 分类两种模式）。 | ✅ 已完成 |
| **`crates/evals` (`qioqio-evals`)** | `src/{lib,error,suite,runner,report}.rs` | `MockScript` v1、`EvalSuiteManifest` v1 评估集解析；按重复次数隔离独立 `workdir`/`session-dir` 与每轮全新 `MockLlmProvider`；统计 `pass_at_1`、`pass_k` (`pass^k`)、`total_tokens`、`latency_ms`；支持 `--disable-scaffolds` / `--compare-deletion` 删除测试基线 vs 剥离对比（JSON 与 Markdown 报告）。 | ✅ 已完成 |
| **`crates/cli` (`qioqio-cli` -> `qioqio-harness`)** | `src/{lib,main,commands,mock_script,policy,wiring}.rs`、`tests/{common/mod,e2e_cli_and_profiles,e2e_core_events_and_tools,e2e_plugins_and_sandbox,e2e_closed_loops,e2e_final_regressions,e2e_tier5_hardening}.rs` | `qioqio-harness` 单二进制：实现 `run`/`recommend`/`replay`/`tree`/`agents`/`bb`/`bb-mcp`/`eval` 共 8 个子命令；`tracing_subscriber` 严格输出至 `stderr`；跨 Crate 运行时桥接（`EventEnrichingSession`、M03 `visible_tool_mask` 与策略门控、`RuntimePolicyPlugin` 子路径与Worktree沙盒防逃逸、`RubricNormalizingLlm`、`AuditedRgBridgeTool`、`.env` 密钥提取与持久化事件脱敏、`AutoCommitWorktreeQueue`、多拓扑与外部 ACP/CLI M06/M07 统一门控、`QIOQIO_OFFLINE=1` 防呆与 `StdinHitlApprover`）。 | ✅ 已完成 |
| **`profiles/`** | `models/{claude,openai-codex,deepseek-gemini}.toml`、`scenarios/{software-dev,code-audit,pentest-ctf,general-collab-proposal}.toml` | 3 个模型 Profile 与 4 个场景 Profile，预置真实模型路由、Reasoning Sandwich、沙盒策略与 ACP 模板。 | ✅ 已完成 |
| **`tests/` & `docs/`** | `tests/fixtures/{mock_acp_agent.py,test_mock_acp_agent.py}`、`docs/{ARCHITECTURE.md,AGENTS.md}`、`DELIVERY_SUMMARY.md` | 确定性 ACP 协议测试固件、完整架构文档、38 行仓库导航地图（`<= 100` 行硬约束）与本交付总结。 | ✅ 已完成 |

---

## 二、真实本地外部 Agent 配置与启动命令（ACP / CLI 接入指南）

内建模型 Profile 已在 `profiles/models/*.toml` 中预定义了 5 类主流外部 Agent 的 `[acp_templates.*]` 与默认角色模板，可直接通过 `--model-profile` + `--profile-overlay` 叠加启用；若环境缺少原生 ACP 适配器，也可切换为 `executor = "generic_cli"`。

> **自动黑板注入说明**：当角色通过 `executor = "acp"` 启动时，`qioqio-harness` 会自动把 `std::env::current_exe()`（或 `QIOQIO_HARNESS_BIN`）作为 MCP Server 命令注入 `bb-mcp --blackboard <path> --backend <jsonl|sqlite>`，并向子进程注入 `QIOQIO_BLACKBOARD_PATH`、`QIOQIO_SESSION_ID`、`QIOQIO_AGENT_ID`。

### 1. Claude Code（`@agentclientprotocol/claude-agent-acp`）

**预置位置**：`profiles/models/claude.toml`（`[acp_templates.claude_code]`，`[roles.external_claude]`）

**叠加配置示例（`claude-acp-overlay.toml`）**：
```toml
[sandbox]
kind = "local" # 或保持 software-dev 的 "git_worktree"

[roles.worker]
executor = "acp"
acp_template = "claude_code"
model = "claude-sonnet-4-5"
acp_command = "npx"
acp_args = ["-y", "@agentclientprotocol/claude-agent-acp"]

[roles.worker.env]
ANTHROPIC_API_KEY = "${ANTHROPIC_API_KEY:-}"
```

**前置环境与启动命令**：
```bash
export ANTHROPIC_API_KEY="sk-ant-..."
./target/release/qioqio-harness agents --model-profile claude --profile software-dev --profile-overlay claude-acp-overlay.toml --json
./target/release/qioqio-harness run --model-profile claude --profile software-dev --profile-overlay claude-acp-overlay.toml --prompt "修复仓库构建错误并运行测试" --workdir /path/to/repo --json
```

### 2. Pi-Agent（`pi-acp`）

**预置位置**：`profiles/models/claude.toml`（`[acp_templates.pi_agent]`，`[roles.external_pi]`）

**叠加配置示例（`pi-acp-overlay.toml`）**：
```toml
[roles.worker]
executor = "acp"
acp_template = "pi_agent"
model = "claude-sonnet-4-5"
acp_command = "pi-acp"
acp_args = []
```

**前置环境与启动命令**：
```bash
# 确保 `pi-acp` 已在 PATH 中（例如 npm i -g pi-acp）
export ANTHROPIC_API_KEY="sk-ant-..."
./target/release/qioqio-harness agents --model-profile claude --profile software-dev --profile-overlay pi-acp-overlay.toml --json
./target/release/qioqio-harness run --model-profile claude --profile software-dev --profile-overlay pi-acp-overlay.toml --prompt "对目标模块执行代码审查并在黑板记录发现" --workdir /path/to/repo
```

### 3. Codex（`@zed-industries/codex-acp`）

**预置位置**：`profiles/models/openai-codex.toml`（`[acp_templates.codex]`，`[roles.external_codex]`）

**叠加配置示例（`codex-acp-overlay.toml`）**：
```toml
[roles.worker]
executor = "acp"
acp_template = "codex"
model = "gpt-5-codex"
acp_command = "npx"
acp_args = ["-y", "@zed-industries/codex-acp"]

[roles.worker.env]
OPENAI_API_KEY = "${OPENAI_API_KEY:-}"
```

**前置环境与启动命令**：
```bash
export OPENAI_API_KEY="sk-..."
./target/release/qioqio-harness agents --model-profile openai-codex --profile software-dev --profile-overlay codex-acp-overlay.toml --json
./target/release/qioqio-harness run --model-profile openai-codex --profile software-dev --profile-overlay codex-acp-overlay.toml --prompt "实现指定功能并补充单元测试" --workdir /path/to/repo --json
```

### 4. Gemini CLI（`gemini-cli --acp`）

**预置位置**：`profiles/models/deepseek-gemini.toml`（`[acp_templates.gemini_cli]`，`[roles.external_gemini]`）

**叠加配置示例（`gemini-acp-overlay.toml`）**：
```toml
[roles.worker]
executor = "acp"
acp_template = "gemini_cli"
model = "gemini-2.5-pro"
acp_command = "gemini-cli"
acp_args = ["--acp"]

[roles.worker.env]
GEMINI_API_KEY = "${GEMINI_API_KEY:-}"
```

**前置环境与启动命令**：
```bash
export GEMINI_API_KEY="AIza..."
./target/release/qioqio-harness agents --model-profile deepseek-gemini --profile code-audit --profile-overlay gemini-acp-overlay.toml --json
./target/release/qioqio-harness run --model-profile deepseek-gemini --profile code-audit --profile-overlay gemini-acp-overlay.toml --prompt "审计鉴权与输入校验漏洞并输出行号引用" --workdir /path/to/repo --json
```

### 5. OpenCode（`opencode acp`）

**预置位置**：`profiles/models/deepseek-gemini.toml`（`[acp_templates.opencode]`，`[roles.external_opencode]`）

**叠加配置示例（`opencode-acp-overlay.toml`）**：
```toml
[roles.worker]
executor = "acp"
acp_template = "opencode"
model = "deepseek-chat"
acp_command = "opencode"
acp_args = ["acp"]
```

**前置环境与启动命令**：
```bash
export DEEPSEEK_API_KEY="sk-..."
./target/release/qioqio-harness agents --model-profile deepseek-gemini --profile software-dev --profile-overlay opencode-acp-overlay.toml --json
./target/release/qioqio-harness run --model-profile deepseek-gemini --profile software-dev --profile-overlay opencode-acp-overlay.toml --prompt "重构模块并保证编译通过" --workdir /path/to/repo
```

### 6. 混合编排与 Generic CLI 降级示例

如需用 Native `planner`/`reviewer` 配合外部 ACP `worker`：
```toml
[scenario]
topology = "orchestrator_worker"

[roles.planner]
executor = "native"
model = "claude-sonnet-4-5"

[roles.worker]
executor = "acp"
acp_template = "codex"
acp_command = "npx"
acp_args = ["-y", "@zed-industries/codex-acp"]

[roles.reviewer]
executor = "native"
model = "gemini-2.5-pro"
```

对于不支持 ACP 的通用命令行工具，可使用 `executor = "generic_cli"`（仅需配置 `cli_command` 与 `cli_args`，提示词经由标准输入或模板参数传递）：
```toml
[roles.worker]
executor = "generic_cli"
cli_command = "my-agent-cli"
cli_args = ["--non-interactive"]
```

---

## 三、已验证测试与构建检查清单

以下全部命令均在最近一次代码/文档修改完成后于 `/data/git/qioqio-harness` 实测通过（100% 离线确定性验证，无模拟假通过）：

| 验证项 | 执行命令 | 实测结果 |
|---|---|---|
| **架构导航地图行数限制** | `wc -l /data/git/qioqio-harness/docs/AGENTS.md` | **38 行**（严格 `<= 100` 行） |
| **全工作区编译检查** | `cargo check --workspace --all-targets` | **退出码 0**（无任何错误） |
| **全工作区 Clippy 静态检查** | `cargo clippy --workspace --all-targets -- -D warnings` | **退出码 0**（`No issues found`，0 warning） |
| **评估引擎单元测试** | `cargo test -p qioqio-evals` | **4 passed; 0 failed**（覆盖 `MockScript`、`EvalSuiteManifest`、重复隔离、`pass^k` 与删除测试对比） |
| **CLI 库单元测试** | `cargo test -p qioqio-cli --lib` | **8 passed; 0 failed**（覆盖子命令解析、`eval` `.md` 格式推断、MockScript、`code_mode` 策略门控、`visible_tool_mask` 一致性、`RuntimePolicyPlugin` 子路径/Worktree 防绕过、`reasoning_content` 脱敏与 `eval` Worktree 自动初始化） |
| **全量 E2E 黑盒集成测试** | `cargo test -p qioqio-cli --test '*'` | **246 passed; 0 failed**（6 个测试套：`e2e_cli_and_profiles` 30、`e2e_core_events_and_tools` 60、`e2e_plugins_and_sandbox` 110、`e2e_closed_loops` 30、`e2e_final_regressions` 6、`e2e_tier5_hardening` 10） |
| **全工作区所有 Rust 测试** | `cargo test --workspace` | **461 passed; 0 failed**（覆盖全部 30 个测试套） |
| **Python Mock ACP 固件单测** | `python3 -m unittest discover -s /data/git/qioqio-harness/tests/fixtures -p 'test_*.py' -v` | **11/11 OK**（全模式、JSON-RPC 严格帧校验、`bb-mcp` 与权限拒绝模式） |
| **`core` 零泄漏与根目录洁净度** | `grep -rnE "genai|agent-client-protocol|agent_client_protocol|rmcp" crates/core` + 根目录扫描 | **0 匹配（CLEAN）**；仓库根目录无 `wget-log*` 或 `.agents/` 残留文件 |

---

## 四、真实环境联调 TODO 清单

在进入生产/线上环境联调前，建议按以下顺序完成剩余实境接入工作：

1. **生产 LLM API 密钥与速率限制验证**：
   - 配置 `ANTHROPIC_API_KEY`、`OPENAI_API_KEY`、`DEEPSEEK_API_KEY`、`GEMINI_API_KEY`（并确保未设置 `QIOQIO_OFFLINE=1`）。
   - 对 `GenaiLlmProvider` + `FailoverProviderPool` 在各厂商真实 Endpoint 上验证 Prompt Caching (`cache_mode = "ephemeral"`) 命中率与 429/503 降级切换延迟。
2. **本地外部 ACP Agent 二进制与认证联调**：
   - 安装并验证 `npx @agentclientprotocol/claude-agent-acp`、`pi-acp`、`npx @zed-industries/codex-acp`、`gemini-cli --acp`、`opencode acp` 的本机登录态与权限弹窗策略。
   - 在非 Mock 模式下运行一条包含共享黑板写入的 `orchestrator_worker` 闭环任务，核验 `bb-mcp` `stdio` 长连接稳定性。
3. **Docker 渗透测试沙盒镜像构建**：
   - 为 `profiles/scenarios/pentest-ctf.toml` 构建并推送 `qioqio-pentest-sandbox:latest` 镜像（包含受控工具链、非 root UID、`--cap-drop ALL` 兼容性验证）。
4. **评估基准集与定期 Deletion Test（M12）流水线**：
   - 收集真实项目失败/成功轨迹构建长期 `EvalSuiteManifest` v1 基准集。
   - 在模型大版本升级时执行 `qioqio-harness eval --suite <suite.json> --compare-deletion --out eval_ablation.md`，验证是否可撤除部分 `Durability::Scaffold` 脚手架以释放原生模型能力。
5. **交互式终端 HITL / CI 非交互策略定型**：
   - 若将 `qioqio-harness` 接入无人值守 CI/CD 管道，需显式在 Overlay 中调整 `hitl_required_actions` 与 `m10_safety_guard.require_hitl_for_high_risk`（当前无交互 `stdin` EOF 会按 Fail-Closed 自动拒绝高危工具执行）。
