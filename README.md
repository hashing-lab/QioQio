# qioqio-harness

> **“大一统、无 RAG、可热插拔、随模型自进化”的通用 Agent Harness**（Rust Edition 2024 · Tokio 异步运行时 · 9-Crate 零泄漏架构）

`qioqio-harness` 同时作为两套核心能力底座：
1. **原生自主执行内核**：不依赖外部 Agent 框架，独立完成软件开发（`software-dev`）、代码/安全审计（`code-audit`）、授权渗透/CTF（`pentest-ctf`）与多 Agent 协同出方案（`general-collab-proposal`）四类长程任务。
2. **大一统多 Agent 调度底座**：通过标准进程接缝（**ACP v1** + **MCP stdio**）接入并混合编排外部 Agent（`claude-code`、`pi-agent`、`codex`、`gemini-cli`、`opencode` 及通用 CLI 工具），共享分层黑板、原子意图锁、隔离沙箱与统一事件账本。

---

## 核心架构特性

- **无重型 RAG / 无向量库**：不使用 Qdrant、pgvector、Neo4j 或常驻 Embedding 索引；坚持 `ripgrep` / `ast-grep` 实时精确检索、`SKILL.md` 三阶段渐进披露、共享黑板（`JSONL+Git` / `SQLite WAL`）与文件状态。
- **零 `cdylib` 热插拔**：内置 `M01`–`M12` 插件全部为静态编译的异步 `HarnessPlugin` Trait 对象，支持 4 层声明式 TOML 装配与运行期可逆启停。
- **树状事件溯源**：全量事件以不可变 `EventEnvelope` 写入 `events.jsonl`（配合 `<log>.head` 原子 sidecar），支持 `replay` 与 `tree --rollback` 无损分叉回放。
- **KV-Cache 优先纪律**：`static_system_prefix` 严格静态，工具 Schema 按 `BTreeMap` 递归规范化排序，角色/延迟工具可见性通过 `visible_tool_mask` 控制。
- **Bitter Lesson 耐久分级**：插件显式声明 `Substrate` / `Capability` / `Scaffold`（含 90 天过期时间），支持 `--disable-scaffolds` 与 `--compare-deletion` 一键执行 Deletion Test。

---

## 环境要求与编译

### 必选工具链
- **Rust Toolchain**：支持 Rust **Edition 2024**（本项目在 `rustc 1.99.1` 验证通过）。
- **Python 3**（可选，仅运行 `tests/fixtures/test_mock_acp_agent.py` 离线固件单测时需要）。

### 可选外部运行时依赖
| 工具 | 用途 | 缺失时行为 |
|---|---|---|
| `git` | `sandbox.kind = "git_worktree"` 分支隔离与串行 Rebase 合并 | `git_worktree` 初始化失败（可切换为 `local`） |
| `rg` (`ripgrep`) | `M01` (`audited_rg`) 精确搜索 | 对应搜索工具调用报错提示未安装 |
| `sg` (`ast-grep`) | `M01` (`ast_grep_wrapper`) 语法结构搜索 | 设置 `enable_ast_grep = false` 或跳过调用 |
| `docker` | `sandbox.kind = "docker"`（`pentest-ctf` 默认） | 执行 Docker 沙箱时报错（可改用 `local`） |
| `npx` / 各 ACP 二进制 | 外接 `claude-agent-acp`、`codex-acp`、`pi-acp`、`gemini-cli`、`opencode` | 仅使用 `native` 执行器时无需安装 |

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

### 2. 真实 LLM API 试跑

1. 确保**未设置** `QIOQIO_OFFLINE=1`（或执行 `unset QIOQIO_OFFLINE`）。
2. 按选用的 `--model-profile`（或 `[model].provider`）设置对应环境变量：
   - `claude`（`provider = "anthropic"`）：`ANTHROPIC_API_KEY`
   - `openai-codex`（`provider = "openai"`）：`OPENAI_API_KEY`
   - `deepseek-gemini`（`provider = "deepseek"`，备选模型含 Gemini）：`DEEPSEEK_API_KEY`（使用 Gemini 时同时设置 `GEMINI_API_KEY` 或 `GOOGLE_API_KEY`）
   - 其他支持 Provider：`OPENROUTER_API_KEY`、`GROQ_API_KEY`
3. 在 Git 仓库目录执行（`software-dev` 默认使用 `git_worktree` 与 `cargo check`/`cargo test` Stop 校验）：

```bash
export ANTHROPIC_API_KEY="sk-ant-..."
unset QIOQIO_OFFLINE

./target/release/qioqio-harness run \
  --model-profile claude \
  --profile software-dev \
  --workdir /path/to/your/git-repo \
  --prompt "检查编译警告并修复问题" \
  --json
```

---

## 文档导航索引

| 文档 | 内容说明 |
|---|---|
| [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) | 系统总览、9-Crate 零泄漏 DAG、双循环引擎与 6 阶段洋葱钩子 |
| [docs/AGENTS.md](docs/AGENTS.md) | `<= 100` 行的仓库导航地图（根目录 [AGENTS.md](AGENTS.md) 软链接至该文件） |
| [docs/CONFIG_AND_PROFILES.md](docs/CONFIG_AND_PROFILES.md) | 4 层 TOML 合并引擎、`$unset`/`$append` 语法、完整 Schema 与 `QIOQIO_*` 环境变量手册 |
| [docs/EVALS_AND_DELETION_TEST.md](docs/EVALS_AND_DELETION_TEST.md) | `EvalSuiteManifest` / `MockScript` Schema、消融指标、回归用例提炼与 M12 删除测试 SOP |
| [docs/EXTENDING.md](docs/EXTENDING.md) | `SKILL.md` 三阶段技能包编写指南与内置 `HarnessPlugin` 开发/注册规范 |
| [docs/SECURITY_AND_SANDBOX.md](docs/SECURITY_AND_SANDBOX.md) | M10 Fail-Closed 安全围栏、3 层沙箱、HITL 策略及渗透沙箱容器构建清单 |
| [docs/EXTERNAL_AGENTS.md](docs/EXTERNAL_AGENTS.md) | Claude Code / Pi-Agent / Codex / Gemini CLI / OpenCode ACP 接入与排障手册 |
| [docs/PROTOCOLS_AND_SCHEMAS.md](docs/PROTOCOLS_AND_SCHEMAS.md) | CLI 8 子命令 JSON 输出契约、`bb-mcp` 工具 Schema 与树状事件日志规范 |
| [DELIVERY_SUMMARY.md](DELIVERY_SUMMARY.md) | 首版交付里程碑归档记录（含各 Crate 文件清单与原始验收报告） |
