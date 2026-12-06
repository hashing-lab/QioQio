# QioQio (`qioqio-harness` · `qioqio-desktop` · `qioqiod`)

> **纯 Rust 统一架构 AI 工程工作台 & Agent Harness**（Rust Edition 2024 · `rustc 1.100.0` · 20-Crate 统一工作区 · 零 Tauri / 零 WebView / 零 Node / 零 RAG 向量库）

QioQio 将三大能力收口为一套原生 Rust 二进制家族：
1. **原生 GPUI 桌面工作台（`qioqio-desktop` / `QioQio.app`）**：基于 GPUI + `gpui-kit` + Alacritty VT100 终端 + Tree-sitter Diff 高亮；内置四模式左侧导轨（`Workspace` / `Resources` / `Integrations` / `Settings`）、Cream/Midnight 主题与实时字号缩放、真实 Git Worktree 隔离、非破坏性 Git Checkpoint 快照/恢复、多 Agent `/compare` 双 Worktree 并行对比、`$skill` 联想与 `/distill` 沉淀、右侧 Dock **Event Tree (`HEAD` + Rewind) & Blackboard** 面板，以及 Remote Daemon WebSocket/SSH 配对。
2. **统一后台守护进程（`qioqiod`）**：单进程承载 Gateway Control API（OS Keychain 凭据托管、合规 Provider 路由与 Usage 遥测）与 Harness 多会话托管（`qioqiod serve --mode unified|harness|gateway`），关闭桌面窗口不终止后台任务。
3. **原生自主内核 & 多 Agent 编排引擎（`qioqio-harness`）**：通过标准 **ACP v1** 与 **MCP stdio** 混合编排本地授权 Coding Agents（已实测通过 5/5：`claude-agent-acp`、`pi-acp`、`zcode-acp-server`、`agy acp`、`codex-acp`），支持流式输出（`stream-json`）、M6 复杂度自适应插件路由（`QIOQIO_ADAPTIVE_PLUGINS=1`）、树状事件日志与共享黑板。

### 合规与反滥用红线（Hard Policy）
- **严禁反代 Antigravity 及任何厂商明确禁止的个人订阅/客户端 OAuth 通道**；仅支持官方合规 API Key、公开合规 OAuth/Device Auth 及官方本地协议适配器（如 `agy acp`）。
- 桌面端受限反代入口永久保持 `disabled` 状态，悬停提示 `QioQio 不支持滥用`。

---

## 核心架构特性

- **无重型 RAG / 无向量库**：不使用 Qdrant、pgvector、Neo4j 或常驻 Embedding 索引；坚持 `ripgrep` / `ast-grep` 实时精确检索、`SKILL.md` 三阶段渐进披露、共享黑板（`JSONL+Git` / `SQLite WAL`）与文件状态。
- **无 `cdylib` 热插拔 + M6 自适应路由**：内置 `M01`–`M13` 插件全部为静态编译的异步 `HarnessPlugin` Trait 对象，支持 **5 层声明式 TOML 装配** 与复杂度感知按需激活（`QIOQIO_ADAPTIVE_PLUGINS=1` / 桌面设置开关），安全围栏 `M06`/`M10` 永不关闭，KV-Cache 系统前缀零回退（详见 [docs/v0.9/M6_ADAPTIVE_BENCHMARK.md](docs/v0.9/M6_ADAPTIVE_BENCHMARK.md)）。
- **持久终端三后端自适应（`mux_session`）**：宿主机优先路由——Unix `tmux`（私有 `-S` socket）-> 宿主 `rmux`（`rmux-sdk` 原生异步客户端，Windows 下 ConPTY + Named Pipe 优先）-> 内置 `rightkit-pty` + `vt100` 屏幕仿真兜底；支持 `<= 512B` 分块防截断、`> 3KiB` 临时缓冲区无损传输与 `wait_for`。
- **后台守护进程与随处接管（`qioqiod` / `daemon` / `attach`）**：支持本地 IPC、SSH `stdio`、鉴权 WebSocket 与断线增量 `--from-seq` 追平及 `/detach`。
- **树状事件溯源**：全量事件以不可变 `EventEnvelope` 写入 `events.jsonl`（配合 `<log>.head` 原子 sidecar），支持 CLI `replay` / `tree --rollback` 与桌面端逐节点 `Rewind`。
- **KV-Cache 优先纪律 & Bitter Lesson 耐久分级**：`static_system_prefix` 严格静态，工具 Schema 按 `BTreeMap` 递归规范化排序；支持 `--disable-scaffolds` 与 `--compare-deletion` 一键执行 Deletion Test。

---

## 环境要求、编译与 macOS 打包

### 必选工具链
- **Rust Toolchain**：根目录 [rust-toolchain.toml](rust-toolchain.toml) 固定为 `1.100.0`（Rust **Edition 2024**，`rustup` 自动安装）。
- **macOS**：Xcode Command Line Tools（`xcode-select --install`）。
- **Linux 桌面依赖**：`libxcb1-dev libxkbcommon-dev libxkbcommon-x11-dev libwayland-dev libasound2-dev libfontconfig1-dev libssl-dev pkg-config`。
- **Python 3**（可选，仅运行 `tests/fixtures/test_mock_acp_agent.py` 离线固件单测时需要）。

### 快速编译与 macOS 自包含 `QioQio.app` 打包
```bash
# 1) 编译统一三大二进制（qioqio-desktop + qioqiod + qioqio-harness）
cargo build --release -p qioqio-desktop -p qioqiod -p qioqio-cli

# 2) macOS 一键打包自包含 QioQio.app（内含 qioqiod 与 qioqio-harness，通过 bundle 红线校验）
./gateway/packaging/build-release.sh
open "$(find target/pack -maxdepth 3 -name 'QioQio.app' | sort | tail -1)"

# 3) 快速源码启动桌面端（开发调试）
cargo run -p qioqio-desktop
```
> 提示：打 `v*` Git Tag 或在 GitHub Actions 手动触发 [release.yml](.github/workflows/release.yml) 即可自动产出 macOS Apple Silicon `.dmg` / `.app.zip` 与 Linux x86_64 压缩包。

### 可选外部运行时依赖
| 工具 | 用途 | 缺失时行为 |
|---|---|---|
| `git` | `sandbox.kind = "git_worktree"` 分支隔离与串行 Rebase 合并 | `git_worktree` 初始化失败（可切换为 `local`） |
| `rg` (`ripgrep`) | `M01` (`audited_rg`) 精确搜索 | 对应搜索工具调用报错提示未安装 |
| `sg` (`ast-grep`) | `M01` (`ast_grep_wrapper`) 语法结构搜索 | 设置 `enable_ast_grep = false` 或跳过调用 |
| `docker` | `sandbox.kind = "docker"`（`pentest-ctf` 默认） | 执行 Docker 沙箱时报错（可改用 `local`） |
| `npx` / 各 ACP 二进制 | 外接 `claude-agent-acp`、`codex-acp`、`pi-acp`、`gemini-cli`、`opencode` | 仅使用 `native` 执行器时无需安装 |
| `tmux` | `mux_session` 持久交互终端宿主后端（Unix `Auto` 路由首选，私有 `-S` socket 隔离） | 自动降级到 `rmux` 或内置 `vt100` 兜底引擎，非阻塞 |
| `rmux` / `rmux-daemon` | `mux_session` 次选宿主后端（`rmux-sdk` 原生异步客户端 + 沙箱隔离 socket；Windows `Auto` 首选 ConPTY + Named Pipe） | 自动降级到 `tmux`（Unix）或内置 `vt100` 兜底引擎，非阻塞 |
| `heimdall`（`heimdall-rs`）/ `forge` / `slither` / `aderyn` | 智能合约反编译、Foundry 测试与静态安全审计（`code-audit` / `smart-contract-audit` 技能） | 非阻塞；`/doctor` 自动探测版本并在缺失时跳过 |

### 编译命令
```bash
# Debug 编译（测试与日常开发）
cargo build --bin qioqio-harness

# Release 编译（生产/本地长期使用）
cargo build --release --bin qioqio-harness
```
编译产物分别位于 `./target/debug/qioqio-harness` 与 `./target/release/qioqio-harness`。

---

## 5 分钟快速上手

### 1. 零 API Key 离线试跑（`--mock-script` + `QIOQIO_OFFLINE=1`）

以下命令使用临时工作目录 `/tmp/qioqio-quickstart`（不依赖 Git、不消耗真实 API 额度）完整体验 `recommend`、`run`、`bb`、`replay`、`tree` 与 `eval`：

```bash
# 0) 编译调试二进制
cargo build --bin qioqio-harness
BIN=./target/debug/qioqio-harness

# 1) 任务场景四维推荐（纯确定性规则，零网络）
$BIN recommend --task "修复认证模块的单元测试并运行 cargo test" --mode deterministic --json

# 2) 准备临时目录、本地 Overlay 与 Mock 脚本
mkdir -p /tmp/qioqio-quickstart
cat > /tmp/qioqio-quickstart/overlay.toml <<'EOF'
[sandbox]
kind = "local"

[plugins.config.m07_deterministic_verifier]
stop_verify_commands = []
EOF

cat > /tmp/qioqio-quickstart/mock.json <<'EOF'
{
  "schema_version": 1,
  "turns": [
    {
      "role": "worker",
      "action": "response",
      "response": {
        "content": "写入演示输出文件。",
        "finish_reason": "tool_calls",
        "tool_calls": [
          {
            "call_id": "tc_1",
            "name": "write",
            "arguments": { "path": "hello.txt", "content": "hello qioqio\n" }
          }
        ]
      }
    },
    {
      "role": "worker",
      "action": "response",
      "response": { "content": "已完成 hello.txt 写入。", "finish_reason": "stop" }
    }
  ]
}
EOF

# 3) 离线执行一次原生任务
QIOQIO_OFFLINE=1 $BIN run \
  --profile software-dev \
  --profile-overlay /tmp/qioqio-quickstart/overlay.toml \
  --workdir /tmp/qioqio-quickstart \
  --session-dir /tmp/qioqio-quickstart/session \
  --mock-script /tmp/qioqio-quickstart/mock.json \
  --prompt "创建 hello.txt" \
  --json

# 4) 回放事件流与查看树状 head
$BIN replay --log /tmp/qioqio-quickstart/session/events.jsonl --json
$BIN tree --log /tmp/qioqio-quickstart/session/events.jsonl --json

# 5) 读写共享黑板与认领/释放原子意图锁
BB=/tmp/qioqio-quickstart/bb.jsonl
$BIN bb write --store "$BB" --backend jsonl --key "plan/step1" --layer working --kind fact --value '{"status":"ok"}' --author planner
$BIN bb read  --store "$BB" --backend jsonl --key "plan/step1"
$BIN bb claim --store "$BB" --backend jsonl --key "file:hello.txt" --owner worker-1 --lease-secs 120
$BIN bb list  --store "$BB" --backend jsonl
$BIN bb release --store "$BB" --backend jsonl --key "file:hello.txt" --owner worker-1

# 6) 离线评测与 Deletion Test 对比
cat > /tmp/qioqio-quickstart/suite.json <<'EOF'
{
  "schema_version": 1,
  "suite_name": "quickstart_eval",
  "tasks": [
    {
      "id": "write_hello",
      "profile": "software-dev",
      "profile_overlay": "overlay.toml",
      "prompt": "创建 hello.txt",
      "mock_script": "mock.json",
      "repeats": 1,
      "expected": { "must_pass_verification": true, "required_files": ["hello.txt"] }
    }
  ]
}
EOF
QIOQIO_OFFLINE=1 $BIN eval --suite /tmp/qioqio-quickstart/suite.json --compare-deletion --json
```

### 2. 多轮交互式对话（`qioqio-harness chat`）

`qioqio-harness chat` 提供常驻多轮交互式会话，共用同一沙箱句柄、黑板存储、`JsonlTreeEventLog` 与不变的 `static_system_prefix`（KV-Cache 友好），支持 `--ui auto`（`stdin` 与 `stdout` 同为 TTY 时启动零全屏劫持的 `iocraft` 内联流式前端，否则自动回退 `rustyline` Plain REPL）、`--ui plain`（纯管道/极简文本交互）与 `--resume <session_dir_or_log>` 断点续聊：

```bash
# 交互式启动（TTY 下自动进入 iocraft 内联流式界面，零 AlternateScreen / 零 MouseCapture；管道下自动回退 plain REPL）
QIOQIO_OFFLINE=1 $BIN chat \
  --profile software-dev \
  --profile-overlay /tmp/qioqio-quickstart/overlay.toml \
  --workdir /tmp/qioqio-quickstart \
  --mock-script /tmp/qioqio-quickstart/mock.json \
  --ui auto

# 轻量 plain REPL，从已有会话目录或 events.jsonl 沿 .head 恢复并先执行首轮提示词
QIOQIO_OFFLINE=1 $BIN chat \
  --profile software-dev \
  --profile-overlay /tmp/qioqio-quickstart/overlay.toml \
  --workdir /tmp/qioqio-quickstart \
  --mock-script /tmp/qioqio-quickstart/mock.json \
  --ui plain \
  --resume /tmp/qioqio-quickstart/session \
  --prompt "总结当前目录状态"
```

- **常用 Slash 命令与模式交互**（共 42 条规范命令，TUI 与 Plain REPL 共享，全部 `/` 字面量保持英文，说明支持 `zh-CN` / `en-US` 双语；空参 `/` 指令弹出 `↑`/`↓` 键盘实时过滤选择器）：
  - **引导、语言与凭据诊断**：`/setup`（5 步向导与跨 Agent 凭据扫描）、`/lang [zh|en]`、`/login` / `/logout`、`/provider`、`/status`、`/doctor`；
  - **动态设置与模型热切换**：`/settings`（`/config`，支持自然语言 Diff 确认与 `Session`/`User`/`Project` 三档 Scope，含 `M13` 脱水/Worker 精简/`Slot-Clock` 开关）、`/plugins`（`M01`–`M13` 热插拔）、`/model [name]`（扫描外部 Agent 与 `/models` 端点并支持一键导入）、`/effort <low|medium|high|max>`；
  - **时间机器、自进化、多 Agent 与黑板**：`/rewind`（仅记忆 vs 记忆+工作区快照双模式回退）、`/distill [skill-name]`（从验证通过的故障自愈谱系预览并写入 4 段式 `SKILL.md`，自动 `M02::refresh_index`）、`/team <dev-squad|audit-wolfpack|ctf-strike>`（联动 M11 编队与 CTF 短路）、`/graph`（导出 `.qioqio/dag-graph.html`）、`/retest [id]`、`@<agent_id> <msg>`、`/focus <agent_id|main>`、`/kill <agent_id>`、`/seed <har_path | raw_curl>`、`/plan [on|off|status]`、`/approve`、`/mode [normal|plan|<scenario>|next]`（及 `Shift+Tab` 模式胶囊切换）、`/undo`、`/history [query]`（FTS5 跨会话检索）、`/detach`、`/new`、`/resume`、`/copy`（OSC 52 复制）、`/hud`、`/stats`、`/tree` / `/tree rollback <event_id>`、`/bb` / `/bb read <key>` / `/bb write <key> <value>`；
  - **项目记忆与视图控制**：`# <项目记忆>`（向 `.qioqio/MEMORY.md` 追加项目级常驻记忆，不可信仓库模式下禁用）、`/compact`、`/clear`、`/mouse`、`/help`（`/?`）、`/exit` / `/quit`。
  - **不可信仓库与守护进程**：`run --untrusted-repo` / `chat --untrusted-repo` / `daemon --untrusted-repo`（及 `QIOQIO_UNTRUSTED_REPO=1`）屏蔽恶意仓库指令与 `.aiignore` 路径；`qioqio-harness daemon` + `qioqio-harness attach <target>` 支持后台运行、断线 `--from-seq` 追平与 `/detach`。
- **内联流式界面（`iocraft` Inline Streaming UI，默认 `--ui auto` / `--ui tui`）快捷键与交互**：
  - **原生滚动与纯净复制**：**严禁进入 `AlternateScreen`、严禁开启 `MouseCapture`**；已完成语义块（用户消息、思考摘要、工具卡片、红绿代码 Diff、带 `syntect` 语法高亮的 Markdown 代码块）实时固化推入终端原生 Scrollback，支持鼠标自由划词复制纯净源码（代码块行首无边框污染）、触控板惯性回滚与退出后完整保留历史；
  - **多行输入、粘贴胶囊与悬浮补全**：`Enter` 提交；`Shift+Enter` / `Alt+Enter` / `Ctrl+J`（及行尾 `\` 回车兜底）换行；`↑`/`↓` 在首/尾行翻阅输入历史；开启 Bracketed Paste Mode，多行/超长粘贴自动折叠为 `[Pasted text #1 · N lines]` 胶囊；输入 `/` 或 `@` 在输入框正上方展开紧凑悬浮补全菜单（`Tab`/`Enter` 选中，`Esc` 收起）；
  - **工具折叠与底栏极简 HUD**：工具调用自动折叠为单行 `● Tool(target)` + 最多 6 行 `▎` 预览与 `… +N lines` 提示，按 `Ctrl+O` 切换展开最近工具详情；底栏单行自适应显示 `model_id · effort:<level> · ctx <N>% · 🛡 <sandbox_badge> · [?/help]`；
  - **内联分级 HITL 审批**：普通越界（🟡 `Standard`）默认焦点停在 `[Allow once]`（单次 `Enter` 放行，`←`/`→` 或 `1`/`2`/`3` 切换）；高危敏感操作（🔴 `HighRisk`）一阶段默认焦点强制停在 `[Deny]`（盲按 `Enter`/`Esc` 立即拒绝），选择放行时原地切换至二阶段二次确认态（默认 `[Cancel]`，显式切至 `[Confirm]` 才最终放行）；
  - **中断与退出**：运行中按 `Ctrl+C` 或 `Esc` 优雅取消当前轮次；空闲时按 `Ctrl+C`（或 `Ctrl+U`）清空当前输入，空输入时按 `Ctrl+C` / `Ctrl+D` 或输入 `/quit` 安全退出。

### 3. 首次引导向导（`qioqio-harness setup`）与零参数直连真实 LLM

1. 确保**未设置** `QIOQIO_OFFLINE=1`（或执行 `unset QIOQIO_OFFLINE`）。
2. **推荐：运行 `qioqio-harness setup`（或在首次交互式 TTY 启动时由自动引导触发）**，完成语言选择（`zh-CN`/`en-US`）、本机已有 Agent 凭据扫描（支持 `import` 或 `external_ref` 原位引用，以 `0600` 权限写入 `$QIOQIO_HOME/credentials.toml`）、默认模型与环境快检；也可随时在对话中运行 `/login`、`/model` 或 `/lang`。
3. 如需通过环境变量或手工配置直连，设置对应变量（或写入 `$QIOQIO_HOME/config.toml` / `<workdir>/.qioqio/profile.toml`），之后**直接运行二进制即可进入交互式对话**：

```bash
# 方式 A：官方或第三方 Anthropic 协议网关（例如中转站 / 智谱 / MiniMax / Kimi）
export ANTHROPIC_BASE_URL="https://your-anthropic-gateway.example.com"
export ANTHROPIC_API_KEY="sk-ant-..."          # 也支持 ANTHROPIC_AUTH_TOKEN
export ANTHROPIC_MODEL="your-model-name"       # 可选；设置后自动覆盖默认模型并清空 fallback_models
./target/debug/qioqio-harness

# 方式 B：OpenAI / 兼容网关 / DeepSeek / Gemini / OpenRouter（会自动识别可用的 API Key）
export OPENAI_API_KEY="sk-..."
export OPENAI_BASE_URL="https://your-openai-gateway.example.com/v1" # 可选
export OPENAI_MODEL="gpt-5-codex"                                   # 可选
./target/debug/qioqio-harness

# 方式 C：一次性写入 ~/.qioqio/config.toml（或项目级 .qioqio/config.toml）后零参数直接启动
mkdir -p ~/.qioqio
cat > ~/.qioqio/config.toml <<'EOF'
[model]
provider = "anthropic"
default_model = "your-model-name"
fallback_models = []

[roles.worker]
model = "your-model-name"
EOF
export ANTHROPIC_BASE_URL="https://your-anthropic-gateway.example.com"
export ANTHROPIC_API_KEY="sk-..."
./target/debug/qioqio-harness
```

> 说明：
> - 直接运行 `./target/debug/qioqio-harness`（无子命令）等价于 `qioqio-harness chat`；在非 Git 目录自动退化为 `local` 沙箱，在非 Rust 目录（无 `Cargo.toml`）自动跳过默认 `cargo` Stop 校验，在 Rust 仓库中默认仅当实际发生写文件后才在回合结束执行校验。
> - 也仍可通过 `run` / `chat` 显式传入 `--model-profile`、`--profile`、`--profile-overlay`、`--model`、`--provider`、`--sandbox` 或通过 `QIOQIO_CONFIG` / `QIOQIO_NO_CONFIG=1` 控制配置文件加载。

---

## 文档导航索引

| 文档 | 内容说明 |
|---|---|
| [docs/v0.8/STATUS.md](docs/v0.8/STATUS.md) | 统一架构里程碑总账（M0–M7 验收状态、5/5 ACP 实测记录与回滚锚点） |
| [docs/v0.8/RELEASE_CHECKLIST.md](docs/v0.8/RELEASE_CHECKLIST.md) | 发布、凭据迁移、回滚与跨平台验证清单 |
| [docs/v0.9/M6_ADAPTIVE_BENCHMARK.md](docs/v0.9/M6_ADAPTIVE_BENCHMARK.md) | M6 自适应插件路由离线消融 + 线上 `glm-5.3-flash` 实测报告 |
| [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) | 系统总览、零泄漏 DAG、双循环引擎与 6 阶段洋葱钩子 |
| [docs/AGENTS.md](docs/AGENTS.md) | `<= 100` 行的仓库导航地图（根目录 [AGENTS.md](AGENTS.md) 软链接至该文件） |
| [docs/CONFIG_AND_PROFILES.md](docs/CONFIG_AND_PROFILES.md) | 5 层 TOML 合并引擎（含 `$QIOQIO_HOME` / `UserAuxConfig`）、`$unset`/`$append` 语法、完整 Schema 与 `QIOQIO_*` 环境变量手册 |
| [docs/EVALS_AND_DELETION_TEST.md](docs/EVALS_AND_DELETION_TEST.md) | `EvalSuiteManifest` / `MockScript` Schema、消融指标、回归用例提炼与 M12 删除测试 SOP |
| [docs/EXTENDING.md](docs/EXTENDING.md) | `SKILL.md` 三阶段技能包、`/distill`（`ACE-Lite`）自进化与内置 `HarnessPlugin` 开发/注册规范 |
| [docs/SECURITY_AND_SANDBOX.md](docs/SECURITY_AND_SANDBOX.md) | M10 Fail-Closed 安全围栏、3 层沙箱、`ScopedNetProxy` 拦截横幅、宿主机凭据隔离与渗透沙箱清单 |
| [docs/EXTERNAL_AGENTS.md](docs/EXTERNAL_AGENTS.md) | Claude Code / Pi-Agent / Codex / Gemini CLI / OpenCode ACP 接入与排障手册 |
| [docs/PROTOCOLS_AND_SCHEMAS.md](docs/PROTOCOLS_AND_SCHEMAS.md) | CLI 13 子命令（含 `setup`、`daemon`、`attach`、`curate` 与交互 Slash 命令）、`bb-mcp` 工具 Schema 与树状事件日志规范 |
| [docs/REDTEAM_AUDIT_REPORT.md](docs/REDTEAM_AUDIT_REPORT.md) | 红队审计总报告：23 个已确认漏洞的根因分析、修复补丁与 131 条无条件常驻回归门禁索引 |
| [DELIVERY_SUMMARY.md](DELIVERY_SUMMARY.md) | 首版交付里程碑归档记录（含各 Crate 文件清单与原始验收报告） |
