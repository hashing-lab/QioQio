# 阶段 3 报告 — Console Launch 产品化、AgentLaunchManager 与 CLI PATH Shim

日期：2026-11-21 · 分支 `main` · 范围：`macos-agent-router-mvp/`
执行者：阶段 3 · 接入工程师（无人值守）。全部改动仅在工作区，未执行任何 git commit，未触碰真实系统代理、证书、用户 shell 配置或用户进程。

## 0. 结论

**PASS（针对本阶段可实测范围）。** 阶段任务书 A–F 的可离线实测项全部落地并新增 **51 个**针对性测试（5 个新测试文件/文件重写）全部通过；受改动影响的既有套件回归 **118 个**用例全绿（frontend 33 + control/security 22 + daemon/recovery/discovery/policy 63）。真实 Codex/Claude 实机链路、真实 TTY/Ctrl-C、真实 `~/.local/share` shim 安装按无人值守安全边界未执行，标 NOT TESTED 并附人工验收步骤。

## 1. 复用点（先审计后动手，未重写已验证实现）

| 复用 | 位置 | 说明 |
|---|---|---|
| Launch Session 权威归因模型 | `router/launch.py`（registry、每会话专属 frontend 子进程、rootPid+processStartTime、descendants 监控） | 全部保留，仅增量扩展字段与安全机制 |
| 参数脱敏 | `launch.py` `redact_args`/`SENSITIVE_ARG_NAMES` | 原逻辑保留，追加敏感名路径脱敏 |
| 进程身份辅助 | `router/process_info.py`（proc_pidpath/lsof/codesign/descendants） | 未改动 |
| 专属入口 CONNECT/MITM 分流与字节透传 | `router/frontend.py`（`_handle_connect`/`_mitm_tunnel`/`_pipe`） | 未改结构，只加 session secret 验证 |
| MITM 私有 token 门禁 | `frontend.py` token 读取 + `addons/llm_interceptor.py:449-461` | 未改动 |
| 原子写盘/0600 秘密文件 | `router/config.py` `atomic_write_json`/`write_text_private`/`PortsConfig`/`load_qioqio_config` | 未改动；launch pool/保留端口直接读取 |
| Control API 安全门与 launch 白名单 | `router/control.py`（阶段 1 `_gate`/`_check_launch_allowed`） | 未改动，只做 3 处最小增量（见 §2.4） |
| 阶段 2 测试生态 | `tests/test_frontend_proxy.py` 的 `FakeMitm`/`raw_echo_origin`/`make_config`/server helper | 新测试直接 import 复用，不重复造 mock |
| CA 注入变量集 | 原 `_frontend_env` 的 SSL_CERT_FILE/NODE_EXTRA_CA_CERTS 等集合 | 保留（迁移进 `build_child_env`），仅改为存在才注入 |

## 2. 改动清单

### 2.1 `router/launch.py`（边界内，主交付）

| 任务书条目 | 实现 |
|---|---|
| **A：discover executable** | `AgentLaunchManager.discover(name)`（launch.py:474）委托 `router.shim.resolve_real_command`：排除 shim 自身、解析 Homebrew/npm symlink realpath、找不到返回空（调用方显式失败） |
| **A：LaunchSession 完整字段** | 会话记录追加 canonical 别名 `id`/`executable`（contract §1.4，legacy 键 `launchSessionId`/`executablePath` 原样保留）、`portSource`（pool/ephemeral）、`ingressSource`、`frontendStartTime`、`secretFile`、`attachStdio`；`source` 支持 `console_launch`/`cli_wrapper`（`LAUNCH_SOURCES` 校验，非法值回退，launch.py:74/524）；exit/stop 同时写 `stoppedAt`+`exitedAt` |
| **A：脱敏** | `redact_args` 追加「路径型参数且文件名含 KEY/TOKEN/SECRET/PASSWORD/CREDENTIAL/AUTH」→ `dir/***`（launch.py:251-289）；env 只注入名称+非敏感值，secret 永不入 registry/argv/日志 |
| **B：受控动态端口池** | `allocate_launch_port`（launch.py:133-157）：从 `PortsConfig.launch_pool`（默认 [18100,18199]，00-port-map §5）顺序分配 + bind 冲突跳过；池满回退临时端口并在会话标 `portSource="ephemeral"` + 发 `port.ephemeral_fallback` 事件；`allow_ephemeral_fallback=False` 时抛 `LaunchPoolExhausted`（launch.py:101，control 映射 409）。池来源 `load_qioqio_config()`，测试可用 `QIOQIO_APP_SUPPORT` 隔离或构造参数注入 |
| **B：session secret 防冒用** | 每会话 `uuid4`×2 生成 secret，写 `launch/<sid>/session-secret`（0600，`write_text_private`）；frontend 经 `--session-secret-file` 读入（argv 不含 secret）；注入 env 的代理 URL 携带 `http://qioqio-session:<secret>@127.0.0.1:<port>` userinfo（`proxy_url`，launch.py:183-189），支持 Proxy-Authorization 的客户端自动出示凭据；另注入显式 `QIOQIO_SESSION_SECRET`/`QIOQIO_SESSION_ID` |
| **B：端口/会话映射持久化与清理** | registry 落盘 `state/launch-sessions.json`（0600，既有）；会话退出 monitor 终止专属 frontend（既有）+ 新增 `reap_orphans()`（launch.py:781-834）：daemon 重启后对「root 已死但 frontend 泄漏」的会话，先 `ps args` 验证 argv 含 session id 且含 `router.frontend` 再 SIGTERM（防 PID 复用误杀），标 `reaped=True`；「root 活着但 frontend 死了」标 `frontendAlive=False` + `session.degraded` 事件；manager 构造时自动执行一次 |
| **B：连接/请求关联** | 专属 frontend 按会话注入 `--launch-session-id`（既有 authoritative 关联）；新增 `session_for_port(port)`（launch.py:865）供请求侧按端口反查会话；关联随 MITM payload/decision 日志携带（frontend 既有字段） |
| **A：stream session events** | `LaunchEventLog`（launch.py:311-363）：RuntimeEvent 形状环形缓冲（deque 500）+ Condition + `subscribe()` 回调；事件：`session.launched`/`session.exited`/`session.stopped`/`session.reaped`/`session.degraded`/`port.ephemeral_fallback`；HTTP 侧 `GET /api/launch/{id}/events`（control.py:388）；SSE 聚合留阶段 7 |
| **C：环境变量注入** | `build_child_env`（launch.py:196-249）+ `merge_no_proxy`（launch.py:160-181）：HTTP(S)_PROXY/小写四变量必注入（专用入口 URL）；**`ALL_PROXY` 默认不再注入**（任务书 C：仅在客户端兼容确有需要时，改为 `LaunchRequest.all_proxy` 显式 opt-in）；**`NO_PROXY` 保留用户原值**（大小写两份原值合并、保序、大小写不敏感去重）并追加 `localhost,127.0.0.1,::1`（QioQio 全部端点为 loopback，递归防护由 frontend 保留端口列表兜底，见下）；**绝不静默删除用户排除规则**；TLS 信任仅通过既有 CA 变量集「追加」，无任何关闭校验的变量 |
| **D：attach-stdio（CLI wrapper 语义）** | `LaunchRequest.attach_stdio`：stdin/stdout/stderr 继承、不 start_new_session（子进程留在前台进程组，Ctrl-C 直达子进程）、stdout 不落文件、`attachStdio=True` 记录；CLI 侧忽略自身 SIGINT、转发 SIGTERM/SIGHUP、以子进程退出码退出（cli.py `_wait_attached`）。detached 路径行为与旧版逐字节一致 |
| **D：Router 不可用失败策略** | `LaunchError`（原 RuntimeError 子类化）；CLI `_launch_unavailable_policy`：默认 `fail` → stderr 结构化错误 + exit 2，**绝不静默 direct**；`--on-unavailable direct`（用户显式选择）→ 警告行 + `os.execv` 真实二进制 |

另外：专属 frontend argv 追加 `--reserved-ports gateway,control,socks`（`_reserved_service_ports()` 读 PortsConfig），子进程经代理 CONNECT 到 QioQio 自身端口按代理环拒绝（防递归纵深）。

### 2.2 `router/frontend.py`（边界外最小增量，理由见 §8）

- `FrontendConfig.session_secret_file` + `--session-secret-file`（frontend.py:181, 1029）。
- `FrontendRuntime.session_auth_status(headers)`（frontend.py:286-315）：读 `Proxy-Authorization`（Basic 解码取 password 段 / Bearer 原值），与 secret `hmac.compare_digest`；状态 `unconfigured`（未配 secret=legacy 行为）/`verified`/`absent`/`invalid`。
- CONNECT 与 plain-HTTP 两入口（frontend.py:444-462, 716-741）：`invalid` → 407 + `session_auth_rejected` 日志（过期/伪造凭据的冒用显式拒绝）；`absent` → 连接照常但 `app_identity(..., session_auth)` 把归因降级 `best_effort`（另一本地进程借用端口不能白拿 authoritative）；`verified` → `authoritative`；decision 日志新增 `session_auth` 字段。
- `app_identity` 读取 registry 记录的 `source`（无则 console_launch），使 `cli_wrapper` 会话在 discovery 中如实标注。

### 2.3 `router/shim.py`（边界内，新增文件）

- `resolve_real_command(name)`：PATH 顺序扫描、跳过 shim 目录、symlink realpath、缺失返回 `""`（永不 shim 自环）。
- `shim_script(name, target)`：`#!/bin/sh` + 标记头 + `exec env PYTHONPATH=<repo> <python> -m router.cli launch --agent <name> --attach-stdio --from-shim --on-unavailable fail -- "$@"`——argv 数组（无 shell 拼接）、信号/退出码由 exec 保留、fail 策略烘焙进 shim。
- `install_shim`/`uninstall_shim`（默认 **dry-run**）：幂等、`shims.json` 元数据、拒写/拒删非 QioQio 标记文件（真实二进制永不被覆盖）、`--force` 仅限覆盖自家旧 shim。
- `shim_status()`：installed/target 存活/`shadowing`（`shutil.which` 是否解析到 shim）——UI 展示真实状态用。
- PATH block 库函数：`render_path_block`/`apply_path_block`/`revert_path_block`（marker `# >>> qioqio cli-integration >>>`，幂等更新、首写备份 `<rc>.qioqio-backup-<ts>`、可完整撤销）。**本轮 CLI 不把它们接到任何真实 shell 文件**——仅接受显式路径参数（测试用 tmp 目录），安装命令只输出 block 供用户手工粘贴。

### 2.4 `router/control.py`（边界外最小增量，共 3 处，理由见 §8）

1. `POST /api/launch` 捕获 `LaunchPoolExhausted` → **409 `launch_pool_exhausted`**（00-port-map §5 明确要求）。
2. `GET /api/launch/{id}/events`（会话事件 JSON；SSE 聚合属契约 §3.12/阶段 7）。
3. `POST /api/launch` 请求体可选 `source` 透传（CLI `--agent` 启动标 `cli_wrapper`；默认 `console_launch` 不变）。

### 2.5 `router/cli.py`（边界内）

- `launch`：`--agent NAME`（互斥于位置参数 executable；解析真实二进制、失败 exit 2 `agent_not_found`；标 `cli_wrapper`）、`--attach-stdio`、`--from-shim`、`--on-unavailable fail|direct`（默认 fail）；attach 模式本地启动（daemon 启动会脱离 TTY）+ 信号转发 + 子进程退出码透传；detached 模式保留「control API → 本地 manager」回退顺序，本地 `LaunchError` 走失败策略。位置参数式 launch（`routerctl launch … -- cmd`）行为与 `scripts/test_router_launch.sh` 断言完全兼容（仍 `console_launch`）。
- `shim install|uninstall|status`：默认 dry-run（`--yes` 才写文件，且仅写 `QIOQIO_SHIM_DIR`/`--target-dir` 隔离目录）；输出含 PATH block 与「本命令绝不改 shell 配置文件」说明。
- `session <id>`、`session-events <id>`：会话详情/事件（HTTP 优先、本地回退）。

### 2.6 测试（1 个重写 + 4 个新增）

| 文件 | 覆盖 |
|---|---|
| `tests/test_launch.py`（重写，13 用例） | 原有 redact/registry 用例保留；池分配（顺序/冲突跳过/ephemeral 标记/禁回退抛错/读产品配置）、NO_PROXY 合并（保序保用户项+追加 loopback+去重）、env 注入（大小写、无 ALL_PROXY 默认、opt-in、session 标记、CA 只增不禁）、proxy_url userinfo、事件 ring（record/filter/notify/退订） |
| `tests/test_session_entry.py`（新，5 用例） | **真实 frontend 子进程 + 真实子进程**：池冲突跳过+会话字段+secret 0600+子进程 env 探针（userinfo URL/NO_PROXY/无 ALL_PROXY/session id）、attach-stdio 退出码 7 且无 stdout 重定向、无 router 显式 `LaunchError`、孤儿 frontend 终止（argv 验证）+退化标注、**session secret 三态**（verified→authoritative、absent→best_effort、wrong→407+拒绝日志）+legacy 无 secret 行为不变 |
| `tests/test_shim.py`（新，16 用例） | resolve（排除 shim 目录/symlink realpath/缺失空/仅 shim 时为空）、install/uninstall dry-run 不落盘、幂等重装、拒覆盖非 shim 文件、缺真实二进制响亮失败、status（shadowing/缺失）、PATH block（marker/幂等/备份/撤销/不伤用户行）、脚本 argv 数组与 fail 策略、`QIOQIO_SHIM_DIR`/HOME 隔离 |
| `tests/test_cli_launch.py`（新，10 用例） | `--agent` 解析失败 exit 2、无 router 默认 fail（attach/detached 均 stderr `router_unavailable`）、shim CLI dry-run 默认不写文件/`--yes` 写入隔离目录/status/uninstall 缺失如实报告、sessions 本地回退、**子进程实测**：`--on-unavailable direct` execv 真实脚本（stderr 警告+stdout DIRECT-OK+rc 0）与默认 fail 拒绝直连（rc 2、脚本未执行） |
| `tests/test_launch_api.py`（新，7 用例） | 409 `launch_pool_exhausted` 映射、`/api/launch/{id}/events`（含未知 404）、canonical 字段（id/executable/portSource/source）+contractVersion、POST payload 透传（默认 console_launch、可选 source=cli_wrapper）、stop、404 |

## 3. 测试命令与真实结果（本会话实际执行）

cwd=仓库根 `macos-agent-router-mvp/`，解释器为既有 `.venv`（uv venv，与阶段 1/2 相同用法；`uv run --extra dev --directory … pytest` 等价）。

| 检查 | 命令 | 结果 |
|---|---|---|
| **阶段 3 新增/更新套件** | `.venv/bin/python -m pytest tests/test_launch.py tests/test_session_entry.py tests/test_shim.py tests/test_cli_launch.py tests/test_launch_api.py` | **51 passed in 7.53s** |
| 阶段 2 frontend 回归（frontend.py 改动） | `.venv/bin/python -m pytest tests/test_frontend_proxy.py` | **33 passed in 20.56s** |
| Control/安全回归（control.py 改动） | `.venv/bin/python -m pytest tests/test_control.py tests/test_control_security.py` | **22 passed in 12.27s** |
| Daemon/恢复/发现/策略回归 | `.venv/bin/python -m pytest tests/test_daemon_config.py tests/test_daemon_lifecycle.py tests/test_daemon_recovery.py tests/test_recovery.py tests/test_discovery.py tests/test_process_info.py tests/test_endpoints_policy.py tests/test_model_selection.py` | **63 passed in 95.49s** |
| 全仓收集无损坏 | `.venv/bin/python -m pytest --collect-only -q` | 全部文件可收集 |
| **真实 dry-run 冒烟**（shim CLI，隔离目录） | `QIOQIO_SHIM_DIR=/tmp/qq-stage3-shim-dry PATH="/tmp/qq-stage3-shim-dry:$PATH" .venv/bin/python -m router.cli shim install --agent codex` | 输出 dryRun=true 计划：**真实解析出本机 codex** `/opt/homebrew/Caskroom/codex/0.171.0/bin/codex`（Homebrew cask realpath）、完整 shim 脚本（argv 数组+fail 策略）与 PATH block；`ls /tmp/qq-stage3-shim-dry` → 目录不存在（**零写入**）✓ |
| 真实子进程链路 | `tests/test_session_entry.py`（真实 `router.frontend` 子进程 + 真实 python 子进程 + fake MITM） | 池分配、env 注入、secret 三态、attach 退出码、孤儿回收全部实测 ✓ |

说明：完整套件（含 gateway/websocket/system_proxy/llm 等）由外部脚本统一运行；本报告只列针对性命令。本轮未改 `orchestrator.py`/`recovery.py`/`config.py`/`policy.py`/`addons/`/`gateway/`/UI。

## 4. NOT TESTED / BLOCKED（人工验收清单）

| 项 | 原因 | 人工步骤 |
|---|---|---|
| Codex HTTP / Codex 原生 WS Responses / 工具调用多轮 | 真实 Codex + 禁止真实凭据/真实模型请求 | 隔离 runtime 启动 daemon（services_only+mock gateway）→ `qioqio launch --agent codex --exec …`（无凭据 smoke 参数）→ 核对 `scripts/test_codex.sh`、`test_codex_ws_local.sh` 断言 |
| Claude Code HTTP/SSE、工具调用 | 同上 | `tests/agents/run_claude.py`（run_claude 已带隔离 env） |
| **session secret 与真实客户端 TLS/代理凭据兼容性**（reqwest/undici 是否从 userinfo 出示 Proxy-Authorization） | 需真实 Codex/Claude | 启动会话后抓 `frontend.jsonl` 的 `session_auth` 字段：verified=凭据已出示；absent=客户端不支持（归因自动降级 best_effort，功能不受损） |
| 真实 TTY/Ctrl-C/SIGTERM 交互 | pytest 无真实终端 | 人工：`qioqio shim install --yes && <PATH block>` 后运行 `codex`，Ctrl-C 中断核对子进程即时退出、退出码一致 |
| shim 实际安装（`--yes` 写真实 `~/.local/share/qioqio/bin`）+ 用户手工加 PATH block 后真实命令接管 | 无人值守禁止安装 PATH Shim/改 PATH | 人工执行上一步；卸载：`qioqio shim uninstall --yes` + 删除 PATH block（或 `revert` 库函数） |
| Python/Node 未知 Agent 全链 + Launch Session↔RequestLog 关联（`scripts/test_router_launch.sh`） | 需完整 daemon + 真实 mitmdump + mock gateway（外部完整套件范围） | 隔离 `AGENT_ROUTER_RUNTIME` 运行该脚本（3 断言，含 gateway 日志 launchSessionId） |
| 用户真实 shell 已有 NO_PROXY 的继承 | 单测已覆盖合并语义；真实 shell 继承未测 | 人工：export 自定义 NO_PROXY 后 launch，核对子进程 env 与会话记录 |
| Router 不可用时真实 Codex 的 fail/direct 选择 | 策略已用替身脚本实测 | 人工：停 daemon 后 `codex --version`（fail 应报错不执行；显式 direct 才直连） |
| launchPool 耗尽真实 409（无回退） | 单测覆盖 StubLauncher 路径；真实进程池打满未测 | 人工：占满 [18100,18199] 后 POST /api/launch |

## 5. 风险

1. **session secret 依赖客户端出示凭据**：不支持 userinfo 凭据的客户端会大量出现 `absent`（归因 best_effort）。这是诚实的降级而非功能损坏，但「authoritative」覆盖率可能低于历史报告口径；需真实 Codex/Claude 各验证一次（见 §4）。
2. **`CODEX_CA_CERTIFICATE` 变量名未经验证**：沿自 MVP 原实现；Codex Rust TLS 的真实信任路径任务书明确「以真实测试为准」。该变量多余时无害，缺失时需补系统 Keychain 方案（属阶段 4/8）。
3. **`redact_args` 无法识别自由文本 Prompt**：位置参数形式的 prompt 无法与普通参数区分（误报率高），本轮只脱敏 flag 型秘密与敏感名路径；缓解：默认 metadata-only、registry 0600。
4. **池耗尽默认回退临时端口**：`allow_ephemeral_fallback` 默认开（00-port-map §5 允许），409 仅在关闭回退时出现；daemon 侧暂未暴露该开关，产品化（阶段 8）可入 config。
5. **shim 脚本烘焙安装时的 repo 根与 venv python**：打包产品（阶段 8）需改写为捆绑 runtime；卸载/重装会刷新。
6. **`--on-unavailable direct` 是真正的直连出口**：仅用户显式传参才生效（默认 fail 已实测拒绝直连）；UI 若提供该开关必须显式确认，不得默认勾选。
7. **`/api/launch` 新增可选 `source` 字段**：加法性扩展（契约 §3.4 形状保留），契约对拍（阶段 7）需纳入。

## 6. 边界外文件改动理由（任务书要求记录）

| 文件 | 改动量 | 理由 |
|---|---|---|
| `router/frontend.py` | +约 100 行（全加法） | 任务书 B「专属入口…session secret/防冒用机制」只能在入口进程执行：每请求 `Proxy-Authorization` 校验、wrong→407、absent→归因降级；无 secret 配置时行为与阶段 2 逐字节一致（33 用例回归证明） |
| `router/control.py` | 3 处（约 30 行） | 00-port-map §5 明确「池耗尽返回 409」需 control 映射；任务书 A「stream session events」的最小 HTTP 形态；CLI `--agent` 的 `cli_wrapper` 标注需 API 透传 `source` |

## 7. 下一阶段依赖

- **阶段 4（Gateway/Endpoint Routing）**：专属 frontend 的 decision JSONL 与 MITM `X-Agent-Router-App`（含 launchSessionId/confidence/session_auth）即 RequestLog.launchSessionId/trace 的关联来源；`request_modified=false` 已在 decision 记录。
- **阶段 5（SOCKS5）**：会话 frontend 的保留端口已含 `PortsConfig.socks`（18083），SOCKS listener 落地后自动纳入递归防护。
- **阶段 7（事件流/契约对拍）**：`AgentLaunchManager.subscribe_events()/recent_events()` 为 SSE `launch.updated`/`session.*` 事件源；`/api/launch` 会话形状已含 canonical `id/executable/portSource`，契约对拍直接可用；UI「Shim 状态」卡片可消费 `shim_status()`（需阶段 7 暴露端点，本轮仅 CLI）。
- **阶段 8（产品化）**：shim 脚本 runtime 改写、launchd 安装器、`allow_ephemeral_fallback`/`launchAllowlist`（建议默认填 codex/claude 路径，阶段 1 报告已建议）入 config UI。

## 8. 与阶段任务书条目对照（A–F）

- **A AgentLaunchManager**：discover/launch/list/stop/detail/events/关联全部就绪（§2.1/§2.4）✅ 实测
- **B 专属代理入口**：端口池+secret 防冒用+持久化+清理+关联+继承归因+回退语义 ✅ 实测（真实客户端凭据行为待 §4）
- **C 环境变量注入**：大小写、NO_PROXY 保留、ALL_PROXY opt-in、TLS 只增不减 ✅ 实测（真实 TLS 库差异待 §4）
- **D PATH Shim**：argv 数组、排除 shim 自身、symlink、幂等/标记/备份/可撤销、dry-run、fail/direct 策略、`launch --agent` ✅ 实测（真实安装/TTY 待 §4）
- **E UI 接入**：后端形状已满足 UI 已有调用（POST /api/launch、GET /api/launch、stop——阶段 7 第二步已实测过这三个端点的调用线）；shim 状态端点未暴露（阶段 7）
- **F 必须实测/回归**：本报告 §3/§4；真实 Agent 相关全部 NOT TESTED（安全边界）
