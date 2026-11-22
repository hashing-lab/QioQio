# Python 遗留实现归档（冻结的行为参考，不是正式 runtime）

> 状态：已冻结。本目录只用于对照行为、回溯历史实现与查证既有测试证据，不再演进。
> 迁移后不再参与构建、打包、CI 或发布。

## 这是什么

- 本目录是 QioQio 迁移前 `macos-agent-router-mvp/` 的 Python 实现。2026-11-21 用
  `git mv` 从仓库根原样迁入，140 个已跟踪文件全部保持 100% rename，未修改任何
  `.py` / `.json` / 配置文件内容。
- **它不是正式 runtime**。QioQio 的正式后端由仓库根部的 Rust workspace 承担
  （见 `/Volumes/data/git/qioqio/Cargo.toml` 与 `crates/`）。本目录的代码不会被 Rust
  端、打包脚本或桌面端引用。
- 它的价值是行为参考：端点匹配与绕过优先级、macOS 系统代理接管/恢复、进程归属、
  Console Launch 会话、Codex Responses WebSocket、Anthropic/OpenAI 协议兼容的 mock
  响应等。Rust 实现与本文档不一致时，应以本目录代码和既有测试为对照材料，明确记录
  差异，而不是直接照搬。
- 归档时保留 `pyproject.toml` / `uv.lock` 仅作历史记录；依赖不保证可安装、可复现。
- 原始 Python 项目说明已完整保留在 `README.python-legacy.md`，本文件只是归档说明。

## 各目录用途

| 路径 | 用途 |
|---|---|
| `router/` | 控制面与系统代理路由。`endpoints.py` 端点注册与热加载；`policy.py` 绕过优先级与应用身份；`system_proxy.py` SCDynamicStore/SCPreferences 快照与 `networksetup`；`frontend.py` 本地 CONNECT/HTTP 前端；`process_info.py` lsof/libproc 进程归属；`discovery.py`；`launch.py` AgentLaunchManager；`recovery.py` 日志/看门狗/恢复；`control.py` 回环 Control API；`orchestrator.py` 接管/恢复/健康检查；`model_selection.py` 最小模型选择；`cli.py` `routerctl` CLI。 |
| `gateway/` | 本地 mock LLM 网关。`mock_gateway.py` 入口；`protocols.py` Anthropic Messages / OpenAI Chat / OpenAI Responses 的 JSON+SSE 兼容响应；`routing.py` 确定性 mock 路由；`websocket.py` 纯标准库 RFC 6455 服务端；`ws_responses.py` Codex Responses WebSocket；`store.py` 仅元数据日志与计数；`upstream.py` / `probe.py` 出口探测。 |
| `addons/` | mitmproxy addon `llm_interceptor.py`：进程范围复核、LLM 端点识别、剥离凭据、重写到本地网关、SSE 流式、仅元数据日志。 |
| `capture/` | 不依赖 mitmproxy 的端点识别与请求元数据提取（`llm.py`），被 addon 与 gateway 复用；prompt 仅在内存中用于启发式判断，不落日志。 |
| `tests/` | pytest 单元/集成测试，覆盖 router、gateway、capture、system proxy、WebSocket 等。`tests/fixtures/` 提供假 agent 启动器（`unknown_agent.py`、`scope_target.py`）；`tests/agents/` 提供 Claude/Codex 真实 agent 驱动脚本（非自动化测试）。 |
| `tools/` | `scproxy.swift`：只读 SystemConfiguration 快照辅助（需 `swiftc` 构建）。 |
| 其他 | `scripts/` 启停与实机测试脚本；`config/` 的 `endpoints.json`、`policy.json`、`models.json`；`docs/evidence/` 实机证据；根目录的历史可行性/验证报告。 |

## 可选运行遗留 pytest

前提：Python >= 3.10，并已安装 `pytest >= 8`。`pyproject.toml` 中 dev 依赖只有
pytest；`mitmproxy` 不是单元测试的硬依赖（addon 只在源码级边界测试中被读取）。

```bash
cd /Volumes/data/git/qioqio/archive/python-legacy
python3 -m pytest tests -x -q
```

- 若当前 `python3` 没有 pytest，**不要为此强行 `pip install`、改 `pyproject.toml` 或
  升级依赖**；把结果记录为 NOT TESTED 即可。
- 迁移时遗留的旧虚拟环境仍在 `/Volumes/data/git/qioqio/macos-agent-router-mvp/.venv`
  （Python 3.13.18 + pytest 9.2.0，未跟踪、未迁移、不保证长期可用），可临时作为
  解释器来源；它没有安装 mitmproxy。
- 归档时用该 venv 只做了收集验证（未执行测试）：`421 tests collected`。
- 测试使用 fake backend 与临时目录；`tests/conftest.py` 会把 `QIOQIO_KEYSTORE`
  固定为 `memory`，避免触碰真实 Keychain。但 `tests/test_system_proxy_real.py`
  会只读访问真实 SystemConfiguration（macOS 上不跳过），`scripts/` 下的
  `test_router_system_proxy.sh` 等实机脚本会修改系统代理——自动化环境中不要运行
  后者。
- 测试产物 `__pycache__/`、`.pytest_cache/` 已被本目录 `.gitignore` 忽略。

## 迁移说明

- 迁移范围：迁移前 `git ls-files macos-agent-router-mvp` 共 140 个已跟踪文件，
  全部移动到本目录对应位置，`git diff --cached` 显示 0 行内容改动。
- 原 `README.md` 已重命名为 `README.python-legacy.md`，避免内容被归档说明覆盖。
- 旧目录 `macos-agent-router-mvp/` 仅剩未跟踪的运行产物（`.venv/`、
  `.runtime*/`、`__pycache__/`、`.pytest_cache/`、`uv.lock` 等），未删除、未移动。
- 本阶段未执行 `git commit`，也未改写 git 历史。
