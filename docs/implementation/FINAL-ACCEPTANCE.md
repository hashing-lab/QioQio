# FINAL-ACCEPTANCE — 最终端到端验收矩阵

- 日期：2026-11-21 · 分支 `main`（工作区未提交状态，未执行任何 git commit）
- 依据：`.qioqio-pack/QioQio_Implementation_Prompt_Pack/prompts/09_STAGE_8_PRODUCTIZATION_AND_FINAL_ACCEPTANCE.md` **E 节**分组（UI / Network / Agent / Policy / Recovery / Privacy）
- 证据来源：`docs/implementation/` 下全部 8 份阶段报告（stage-1 ~ stage-8，stage-7 含三步）与 4 份 00-* 契约/审计文档，均已在撰写本矩阵前通读；标注「本会话复验」的条目为本次验收轮实际执行的命令。
- 交付物交叉引用：`RELEASE-CHECKLIST.md`、`USER-MANUAL.md`、`KNOWN-LIMITATIONS.md`（本矩阵的 NOT TESTED 项与其 §2 逐条对应）。

## 0. 标注规则与口径

| 标记 | 含义 |
|---|---|
| **PASS** | 该检查实际执行过且通过（阶段报告中记录的命令与本会话复验命令均算）；PASS 只覆盖其证据栏注明的验证范围 |
| **FAIL** | 实际执行且失败 |
| **BLOCKED** | 受环境/契约缺口阻塞，当前无法执行 |
| **NOT TESTED** | 代码已实现，但按无人值守安全边界从未在真实环境执行 |

**以下四类一律 NOT TESTED（本次无人值守禁止实测，任务书 F 节明令不得写成 PASS）**：真实系统重启、真实 Provider（真实 Codex/Claude/上游 LLM 流量）、真实系统代理接管（takeover/restore/retake/冲突写回）、签名与公证。

### 本会话复验记录（2026-11-21，验收轮实际执行）

| 命令 | 结果 |
|---|---|
| `cd macos-agent-router-mvp && .venv/bin/python -m pytest tests/test_migration_cli.py tests/test_shim.py tests/test_policy_evaluator.py tests/test_discovery_identity.py -p no:cacheprovider` | **80 passed in 2.73s**（12 迁移 + 16 shim + 21 策略评估器 + 31 发现归因） |
| `cargo test -p qioqio-app` | **4 passed; 0 failed**（Tauri 壳 closeBehavior 单测，stage-8 §A 对应） |
| `cd app && pnpm exec tsc --noEmit` | exit 0 |
| 代码抽查：`app/src-tauri/src/lib.rs`（228 行）grep `__QIOQIO_BRIDGE__`/`with_initialization` | **0 命中**——桥注入仍未实现（与 KNOWN-LIMITATIONS §2.6 #26 一致）；含 `close_behavior`/`hide_main_window`/`quit_app` 命令 |
| 代码抽查：`router/socks5.py:17-18`、`router/policy.py:72,81`、`router/providers.py:125,151`、`addons/llm_interceptor.py:449-452` | 与各报告引用一致（UDP/BIND→0x07；bypass 能力门；KeyStore 双实现；MITM token 门禁） |

完整后端测试套件与 UI 双门禁由外部脚本统一复验，**不在此矩阵计分**（KNOWN-LIMITATIONS §2.7 #32）。

---

## 1. UI

| # | §E 条目 | 状态 | 测试命令 / 证据 |
|---|---|---|---|
| U1 | 所有页面真实数据 | **PASS**（范围：mock daemon 替身逐页烟测 + 真实 MVP daemon 契约对拍） | stage-7 第二步 §3：8 页 + Onboarding 对隔离 mock daemon（127.0.0.1:18082 测试替身）逐页烟测，断连时如实显示「后台服务未运行或不可达」，刷新失败保持空态不回填假数据（serverSync.ts:35-45）；stage-7 第三步 §3：对隔离**真实** daemon（`router.control serve --no-takeover`）contract sweep **255/255 PASS**（逐方法镜像 `app/src/lib/api/client.ts`）；生产构建 grep `seedRequests|demoRuntime|takeoverProxy|7890端口配置` → 0 命中。本会话复验：`pnpm exec tsc --noEmit` → exit 0。残留（浏览器逐页 × 真实 daemon 长跑联动）见 X1 |
| U2 | Demo 仅开发模式 | **PASS** | stage-7 第一步 §5 / 第三步 §5：无 `VITE_DEMO_MODE` 的 `vite build` 后 grep `seedRequests|makeRequest|simulator|seedAgents|seedRules|seedUnknown|demoRuntime|startDemo|takeoverProxy` → **0 命中**；阳性对照 `VITE_DEMO_MODE=1 vite build` → demo chunk 正常产出（双向门限都验证）；`DEMO_MODE = import.meta.env.VITE_DEMO_MODE === "1"`；localStorage `qioqio-ui-v2` partialize 仅 `{page,agentsTab,trafficTab,onboarded}`（useQio.ts:992-999），mock.ts/simulator.ts 仅被 demoRuntime import（全仓 grep 0 处生产引用） |
| U3 | Agent Dock/Inspector/Rule Editor 同步 | **PASS**（mock daemon 范围） | stage-7 第二步 §3：切换策略实测发出 `PATCH /api/applications/app-aaa {"strategy":{"kind":"route",...}}` → rules+discovery 重取，CommitLine「已保存 · 对新请求生效」；Dock/Inspector/右键菜单同一动作入口；首页快捷策略与 Routing 页写同一 `/api/rules` 有序规则集（stage-4 §2.6，ARCH §6） |
| U4 | 请求记录/详情/Usage | **PASS**（API 层实测） | stage-7 第三步 §1/§3：`GET /api/requests`（limit/sinceId/agentId/status/modifiedOnly/q 全部服务端执行）、`GET /api/requests/{id}`、`GET /api/usage`（后端聚合，无 price 表不输出 costEstimate）contract sweep 全过；UI 烟测：`modifiedOnly=true` 实测发出、游标「加载更多」、usage 标注「后端 /api/usage 聚合」。注：抽屉完整 trace 在 MVP 为空（gateway JSONL 不含逐条 evaluator trace，如实不伪造，KNOWN-LIMITATIONS §7 #4） |
| U5 | Provider CRUD | **PASS** | stage-4 §2.6 + stage-7 第三步 §3：`GET/POST/PATCH/DELETE /api/providers*`、`POST /api/providers/{id}/test`（metadata-only 探测）contract sweep §3.8 全过；UI 烟测：新建 Provider 不预填延迟/健康假样本（health=unknown、latency=[]）、`POST /api/providers/{id}/test` 实测「连接成功 · 480 ms」（stage-7 第二步 §3） |
| U6 | Provider Key 真实 Keychain 存取 | **NOT TESTED** | 真实 `security` 写入用户钥匙串被无人值守边界禁止。已实测面：InMemoryKeyStore + fake-runner（`tests/test_providers.py` 15 passed，key 不出现在 snapshot/配置/异常文本三重断言，stage-4 §2.3/§3）；`MacOSKeychainStore`（`router/providers.py:151`，key 经 stdin 不进 argv，本会话核实）。人工步骤：KNOWN-LIMITATIONS §2.4 #21 |
| U7 | Endpoint/Bypass | **PASS** | stage-7 第三步 §1/§3：`GET/PUT /api/bypass`（`bypass_snapshot`/`set_bypass_config`）、`GET /api/endpoints`（`version`/`custom` 补齐）contract sweep §3.5/§3.6 全过；UI adapters canonical⇄HostEntry 双向无损转换（stage-7 第一步 §4）。注：`POST/PATCH/DELETE /api/bypass/{id}` 单条 CRUD 未实现（UI 页面仅用 GET/PUT，KNOWN-LIMITATIONS §7 #3） |
| U8 | Diagnostics/restore/conflict（UI 面） | **PASS**（检查真实执行 + 端点形状） | `POST /api/diagnostics/checks` 复用 `supervisor.doctor()` 真实探测，UI 烟测实测、断连时禁用按钮（stage-7 §1/第二步 §3）；`GET /api/proxy/current`（helper 未建 → 503 `helper_not_built`）/`backup`（404/200 两路径）/`conflict/resolve`（缺 action 400、restore-backup 无 confirm 400）→ `tests/test_proxy_conflict_api.py` 12 passed（stage-5 §3）。真实系统上的 restore/retake/restore-backup → 见 R4/R7（NOT TESTED） |
| U9 | Onboarding 7 步真实状态 | **PASS**（第 1–6 步）；第 7 步真实 takeover → **NOT TESTED**（见 R 组） | stage-7 第二步 §3：`POST /api/onboarding/env-check`、`GET /api/daemon/health`、`POST /api/onboarding/backup`（200 与 503 `helper_not_built` 两路径）、`POST /api/onboarding/provider`（keyStored=true）、`POST /api/gateway/test-request`（ok=true「首 Token 512 ms」）全部实测；「快照已保存」仅 backup 200 后显示真实 snapshotPath，无 setTimeout 假进度。第 7 步 finish → `POST /api/takeover`（唯一写系统设置的路径）从未执行 |
| U10 | 窗口隐藏与退出行为 | **NOT TESTED**（运行时行为） | 壳代码+单测就绪：`cargo test -p qioqio-app` → **4 passed**（本会话复验；parse 默认 hide/非法值不升级 quit/缺失损坏回退 hide/hide-quit 两值生效，stage-8 §A）。关窗隐藏、Dock `RunEvent::Reopen` 复显、`closeBehavior=quit` 退出需 Tauri 窗口实机人工确认：`pnpm -C app tauri dev` → 关窗 → Dock 点击（stage-8 §E 人工清单） |

## 2. Network

| # | §E 条目 | 状态 | 测试命令 / 证据 |
|---|---|---|---|
| N1 | HTTP/HTTPS CONNECT | **PASS** | `.venv/bin/python -m pytest tests/test_frontend_proxy.py` → **33 passed**（stage-2 §3：CONNECT raw tunnel 字节原样、已知 LLM host→MITM 携 token/app payload/connection-id、MITM down 已知 502 fail-closed、非法 authority 400）；烟雾 2：真实 mitmdump + 真实 addon，CONNECT `api.anthropic.com:443` → `HTTP/1.1 200 Connection Established`、**0 条 `internal_connect_rejected`**；stage-4 真实链路烟雾 9/9（frontend 子进程+真实 mitmdump+addon+mock gateway） |
| N2 | SOCKS5 TCP CONNECT | **PASS** | `tests/test_socks5_frontend.py` 27 passed（stage-5 §3：no-auth 握手、CONNECT IPv4/IPv6/domain、ATYP=0x03 域名透传上游、http/socks5/direct 三种 upstream、上游拒绝映射失败码）；真实子进程烟雾：`python -m router.socks5` 真实握手 CONNECT domain → 0x00 + payload echo 回传。注：UDP ASSOCIATE/BIND 有意不支持（RFC 1928 回 0x07，`router/socks5.py:17-18` 本会话核实）——协议裁剪非缺陷，KNOWN-LIMITATIONS §3.1 |
| N3 | Clash explicit upstream | **NOT TESTED** | 真实 Clash（7890）从未触碰（无人值守边界）。替身验证：DummyClash（HTTP CONNECT 上游）+ DummySocks5（RFC 1929 认证）+ socks5 upstream ATYP=0x03 域名透传断言（stage-2 §2.3、stage-5 §2.8）；upstream 必须 explicit（`auto`/`system` 在 frontend 与 UpstreamManager 两层拒绝、实测 exit 2）。人工步骤：KNOWN-LIMITATIONS §2.2 #8/#9 |
| N4 | no proxy loop | **PASS** | stage-2 §3：loopback CONNECT/plain HTTP 指向自身/mitm/保留端口 → **403 ×3** + `proxy_loop_blocked` 事件；upstream 端口撞任何 QioQio 服务端口启动即拒；listen==mitm 配置拒绝；SOCKS 入口同规则（stage-5 §2.4）。注：CONNECT authority 写「解析到 loopback 的域名」形态不拦（stage-2 §5.2 记录在案，KNOWN-LIMITATIONS §3.3） |
| N5 | ordinary HTTPS passthrough | **PASS** | stage-2 §3：未知 host raw tunnel 字节原样；openssl 自签 origin 用例：默认校验上下文**必须失败**、opt-out 后 DER 逐字节等于 origin 证书（证明 raw tunnel 未做任何 MITM、TLS 校验未关闭）；`tests/test_tls_boundary.py` 4 passed（全仓无 `ssl_insecure`/`CERT_NONE`/`verify=False` 标记，stage-4 §2.7） |
| N6 | SSE | **PASS** | stage-2 §3：SSE 分块 + 间隔计时证明首 chunk 先于流结束到达（不缓冲）；stage-4：SSE `ttft_ms` 记录；stage-7 §4：`GET /api/events` SSE 实流 **49/49 PASS**（心跳 15s、Last-Event-ID 严格只补新事件、`?types=` 过滤零泄漏） |
| N7 | WebSocket | **PASS** | stage-2 §3：CONNECT 隧道与 plain-HTTP Upgrade 双向帧/ping-pong/close 握手/subprotocol 逐字透传、extension offer 原样通过；gateway `ws_responses` WS 回归 12 用例全绿（stage-4 §2.4）；Codex WS 协议机器历史实机 PASS（CODEX-WS-TEST-REPORT.md:16，101 转发——属 MVP 历史验证，非本轮）。真实 Codex WS 流量 → A3（NOT TESTED） |
| N8 | unsupported protocol safe passthrough | **PASS** | stage-4 §2.7：unsupported adapter / websocket subprotocol / body_too_large / non_json_body 预检 → 带 trace 的安全 passthrough（`tests/test_policy_evaluator.py` 21 用例含此，本会话复验 80 passed 内）；UDP/QUIC 不入 TCP frontend（KNOWN-LIMITATIONS §3.5，如实裁剪） |
| N9 | Endpoint allowlist unknown app → Gateway | **PASS** | `tests/test_discovery_identity.py::test_unknown_application_known_endpoint_still_enters_gateway` + 既有 `test_unknown_app_known_endpoint_enters_gateway`（stage-6 §5 映射表，本会话复验 31 passed 内）；未命中规则时默认 keep 进 gateway 不改写（stage-4 §2.1） |
| N10 | known app ordinary Host → passthrough | **PASS** | stage-4 §2.7 test_policy_evaluator（已知 Agent + 普通站 → passthrough）；frontend 决策链 `registry.host_match → policy.pre_tls`（stage-2 §1 复用表，已知普通 host 不匹配 endpoint → 非 gateway 分支） |

## 3. Agent

| # | §E 条目 | 状态 | 测试命令 / 证据 |
|---|---|---|---|
| A1 | Codex CLI Console Launch | **NOT TESTED**（真实 Codex） | 无人值守禁止真实凭据/真实 Agent。机制实测面：真实 frontend 子进程 + 真实子进程（池分配、secret 0600、env 探针、attach 退出码、孤儿回收）→ `tests/test_session_entry.py` 5 passed（stage-3 §3，51 passed 内）。人工：隔离 runtime + mock gateway 跑 `scripts/test_codex.sh`（11 断言），KNOWN-LIMITATIONS §2.3 #12 |
| A2 | Codex PATH Shim | **NOT TESTED**（真实安装） | 写真实 `~/.local/share/qioqio/bin` / PATH block 禁止。dry-run 实测：`shim install --agent codex` 解析出真实二进制 `/opt/homebrew/Caskroom/codex/0.171.0/bin/codex`（Homebrew cask realpath）、零写入（stage-3 §3 烟雾）；`tests/test_shim.py` 16 passed（本会话复验内：幂等/拒覆盖非 shim 文件/PATH block 备份与撤销/fail 策略烘焙） |
| A3 | Codex native WebSocket | **NOT TESTED**（真实 Codex WS 流量） | 协议机器 PASS：`ws_responses` keep/route 双模式 + 12 WS 回归（stage-4 §2.4）；历史实机报告 PASS（CODEX-WS-TEST-REPORT.md:16——MVP 历史验证，本轮未复跑）。人工：`scripts/test_codex_ws_local.sh`（9 断言，注意默认 keep 需先加 route 规则，stage-4 §5.1） |
| A4 | Claude Code Console Launch | **NOT TESTED**（真实 Claude） | 同 A1；人工：`tests/agents/run_claude.py`（stage-3 §4） |
| A5 | Claude PATH Shim | **NOT TESTED** | shim 机制同 A2（同代码路径）；stage-8 §C3 `install-cli-shim.sh` dry-run 实测同时解析 codex/claude 两个真实 target（Homebrew Cask 路径）。真实安装一律未执行 |
| A6 | Claude HTTP/SSE/tool calls | **NOT TESTED**（真实 Claude） | mock 协议面 PASS：anthropic 协议 keep/SSE/usage 真实 schema 解析（`tests/test_gateway_keep_usage.py` 11 passed，stage-4 §2.7）。人工：KNOWN-LIMITATIONS §2.3 #12 |
| A7 | Python/Node unknown Agent | **NOT TESTED**（全链） | 部分实测：解释器脚本身份隔离经**真实 python3.13 子进程**冒烟 SMOKE OK（两个脚本 stable key 不同，stage-6 §3/§4）；Node 未单独实测；全链脚本 `scripts/test_router_launch.sh`（3 断言，含 gateway 日志 launchSessionId）从未运行（stage-3 §4） |
| A8 | child process inheritance | **PASS** | `tests/test_session_entry.py`（真实子进程 env 探针）：代理 userinfo URL、NO_PROXY 保序保留用户项+追加 loopback、无 ALL_PROXY（默认）、session 标记、CA 变量只增不减（stage-3 §2.6/§3）；console_launch → authoritative、child 丢 env → absent → best_effort、完全脱离 → 流量不经 QioQio 无归因（不伪造，stage-6 §5 映射表） |
| A9 | desktop app route status clearly documented, not assumed identical to CLI | **PASS** | USER-MANUAL §10：明确声明 Tauri 壳仍为骨架、宿主桥未注入 token 时 UI 如实显示「后台服务未运行或不可达」，不显示假绿灯；KNOWN-LIMITATIONS §2.6 #26（BLOCKED，附装配步骤）。本会话核实 `app/src-tauri/src/lib.rs` grep `__QIOQIO_BRIDGE__` → 0 命中——文档与代码现状一致 |

## 4. Policy

| # | §E 条目 | 状态 | 测试命令 / 证据 |
|---|---|---|---|
| P1 | route/keep/passthrough/bypass/inherit | **PASS** | `tests/test_policy_evaluator.py` 21 用例（五策略语义、route 必带 model 校验、inherit=删 Agent 规则）——本会话复验 80 passed 内；默认 keep 真实链路烟雾 9/9：keep 保原模型 `request_modified=false`、route 规则改写生效（stage-4 §3） |
| P2 | rule order and trace | **PASS** | `OrderedRuleStore`：order 顺序/first-match/重复 id 拒绝/reorder 全序校验（stage-4 §2.1）；`POST /api/rules/dry-run` 与数据面同一 evaluator、两阶段输出带逐条 trace（contract sweep §3.7）；UI「模拟匹配」实测显示 decision/strategy/phase/endpointId/逐条 trace（stage-7 第二步 §3） |
| P3 | application bypass capability by ingress | **PASS** | `router/policy.py:72`（`BYPASS_UNAVAILABLE_REASON`）与 `:81`（`application_bypass_available`，本会话核实）；非 launch 入口 `PATCH /api/applications/{id} {"strategy":{"kind":"bypass"}}` → **409 `bypass_unavailable_for_ingress`** + 原因说明（stage-6 §2.4/§5 四个测试）；有序规则 bypass action 在非 launch 入口降级 passthrough + trace 说明（test_policy_evaluator 双路径断言，stage-6 §2.6） |
| P4 | endpoint host/path bypass | **PASS** | 评估顺序含 endpoint host(+path) bypass（stage-4 §2.1）；global bypass 为 pre-TLS hard gate（trace 标注 `source=pre_tls_hard_gate`）；global bypass 压过已知 endpoint 实测（stage-2 §2.3）。注：path 匹配需 TLS 终止后（ARCH §2.4）；真实系统代理入口下的实际效果随真实 takeover 人工验收 |
| P5 | request snapshot on start | **PASS** | `OrderedRuleStore.freeze()` 冻结语义测试：冻结后改规则不影响本请求、只影响新请求（stage-4 §2.7）；真实链路烟雾 #4：运行中写入 route 规则 → 仅第二个请求被改写（stage-4 §3） |
| P6 | no duplicate upstream replay | **PASS** | `providers.resolve_route()` 仅在转发前调用，结构上不可能重试已提交上游的请求（stage-4 §2.3）；fallback 四态测试（主可用/主 down 有 fallback/无 fallback→None→降级 keep/fallback down）→ `tests/test_providers.py` 15 passed（stage-4 §3）；上游故障显式 502，绝不静默重试/切 direct（stage-2 §2.1） |

## 5. Recovery

| # | §E 条目 | 状态 | 测试命令 / 证据 |
|---|---|---|---|
| R1 | Gateway crash | **PASS** | `tests/test_daemon_recovery.py`：gateway 崩溃 → 按记录 argv 重启 gateway、**绝不碰代理**（frontend 普通流量继续透传）——8 passed（stage-1 §2.6/§3）；修复原 Watchdog 恢复路径 TypeError 潜伏 bug 并以单测覆盖（stage-1 §2.3） |
| R2 | Frontend crash | **PASS** | frontend 挂 → 先重启（预算 2 次）→ 耗尽才恢复原代理；恢复失败且系统代理仍指向本机时 frontend **保持存活**防断网（`tests/test_daemon_recovery.py` + `tests/test_daemon_lifecycle.py`，stage-1 §2.6/§3） |
| R3 | Watchdog crash/restart（故障策略） | **PASS**（进程内故障策略）；Watchdog 自身被 launchd 拉起 → **NOT TESTED**（见 R9） | `_check_once` 单测 + SIGKILL 模拟 owner 死亡检测 + prepared journal 安全关闭 + external_change 让出不抢回 + 上游 3 连失败恢复原代理（非切 direct）+ 恢复三维度分离记录（`tests/test_daemon_recovery.py`，stage-1 §2.3/§3） |
| R4 | external proxy modification（真实） | **NOT TESTED** | 真实第三方（Clash/手动改系统设置）争抢从未发生——前提是真实 takeover，被边界禁止。fake adapter 全覆盖：`matches_applied` 四种外部变更、stop 外部变更 → conflict 不覆盖、resolve_conflict 四态（keep-user/retake/restore-backup 无 confirm 400/confirm）→ `tests/test_system_proxy_product.py` 27 passed（stage-5 §3）。人工演练：KNOWN-LIMITATIONS §2.1 #3 |
| R5 | partial takeover failure | **PASS**（fake adapter 事务逻辑） | 逐服务 apply（HTTPS→HTTP→可选 SOCKS）+ 部分失败回滚：第二服务注入失败 → 第一服务从 snapshot 回滚，回滚再失败合并报错（`tests/test_system_proxy_product.py`，stage-5 §2.1/§3）。真实链路的 partial failure 随真实 takeover NOT TESTED |
| R6 | stale journal | **PASS** | `recover_journal` stale 检测（`router/recovery.py:86-269` 复用保留，stage-1 §1）；`doctor` 含 journal stale 检查（stage-1 §2.2）；无 journal 时 restore 走 `no_active_journal`、**绝不触发 networksetup**（stage-8 §C2 fake HOME 三态实测：基线 dry-run rc=0） |
| R7 | restore original proxy（真实系统） | **NOT TESTED** | 真实恢复从未执行（禁止改真实网络设置）。代码路径实测面：restore 优先取 journal snapshot、`stop(restore=True)`、restore SOCKS 守卫（外部变更不覆盖）→ fake adapter/隔离实测（stage-1 §2.2、stage-5 §2.1）。人工：KNOWN-LIMITATIONS §2.1 #1 |
| R8 | real reboot test status | **NOT TESTED** | 无人值守禁止真实重启，未执行（任务书 E 节原文要求如实标注）。人工：active 状态下重启系统 → `routerctl recover --force` → 核对代理还原 + upstream/internet 探测（KNOWN-LIMITATIONS §2.1 #6） |
| R9 | launchd 安装 / Watchdog 常驻 | **NOT TESTED** | `packaging/install-daemon.sh` + `packaging/launchd/com.qioqio.daemon.plist.template` 已交付并 dry-run 实测（rc=0、launchctl/目录零写入、渲染后 `plutil -lint` OK、外部 plist CONFLICT 不覆盖，stage-8 §C1）；真实 `launchctl bootstrap` 未执行；真实 `python -m router.cli restore` 对「journal 活跃」的真机恢复亦 NOT TESTED（stage-8 §E）。**修复轮更新（NET-2）**：plist `KeepAlive` 改为 `{SuccessfulExit:false}`（优雅停止不被复活，仅异常退出重启）；**（NET-1）**：Watchdog 重启组件写回 state 文件、owner stop() 收养收尾（有针对性测试）；**（NET-3）**：启动自恢复「代理仍指向自己」的陈旧 journal（有针对性测试） |

## 6. Privacy

| # | §E 条目 | 状态 | 测试命令 / 证据 |
|---|---|---|---|
| V1 | no secrets in logs | **PASS** | 请求日志 metadata-only 白名单（`gateway/store.py` ALLOWED_KEYS，正文/凭据不可入盘，stage-4 §2.4）；`tests/test_gateway_keep_usage.py`：prompt/凭据不入日志断言（11 passed，stage-4 §2.7）；Control API 响应递归 scrub token、token 不回显（`tests/test_control_security.py` 19 passed，stage-1 §2.4/§3）；launch `redact_args` 敏感参数/敏感名路径脱敏、secret 永不入 registry/argv/日志（stage-3 §2.1）；真实链路烟雾 #3：prompt 文本不出现在任何记录（stage-4 §3）。残留：argv 位置参数形式的自由文本 Prompt 无法识别脱敏（KNOWN-LIMITATIONS §6 #11，如实记录） |
| V2 | no prompts by default | **PASS** | 同 V1 白名单机制——Prompt/响应正文默认不入任何存储；SSE 流式不缓冲正文 → usage 缺席时如实不编造（stage-4 §2.5）；stage-7 SSE 端到端 49/49 含「无 prompt 正文/凭证」断言（stage-7 §4）；UI RequestDrawer 对 passthrough/tunnel 只显示连接元数据「未解密」版块（stage-7 第二步 §1） |
| V3 | Keychain only | **PASS**（API/文件面）；真实 Keychain 读写 → **NOT TESTED**（U6） | `PUT /api/providers/{id}/key` → 仅入 KeyStore、204 无回显（contract sweep，stage-7 §3）；key 不出现在 snapshot/配置文件/异常文本三重断言（stage-4 §2.3）；providers.json 只列 provider id 不含 Key（迁移校验只列 id——`tests/test_migration_cli.py` 12 passed，本会话复验内）；`MacOSKeychainStore` key 经 stdin 不进 argv（`router/providers.py:151`，本会话核实）；Key 不入浏览器 localStorage（00-ui-migration-map §2.4，stage-7 §6 实测） |
| V4 | no fabricated app attribution | **PASS** | unknown 不猜测：stub 注入 None → `AppIdentity(source=unknown)`（stage-2 §2.3）；共享连接多 PID → confidence 降级 unknown + note（不再静默取第一个 PID，stage-6 §2.2）；network_extension 声称 authoritative 在入口**强制降为 best_effort**（NE 无 audit token，stage-6 §2.3）；不使用 User-Agent 猜测身份：`test_no_user_agent_identity_inference`（app_identity 无 header 入参，stage-6 §5）；PID reuse guard：lstart 比对不符 → `reused` 绝不当作匹配（stage-6 §2.2） |
| V5 | observed vs inferred event provenance | **PASS** | RuntimeEvent envelope 含 `observation: "observed"\|"inferred"` + `evidence[]` 证据引用不嵌正文（契约 §1.12）；SSE 实流 49/49 逐帧校验 envelope 全字段含 `observation=observed`、evidence 指向 gateway/launch 日志（stage-7 §4）；恢复结果三维度分开记录 `proxyRestored`/`upstreamReachable`/`internetReachable`（stage-1 §2.3），不把「代理已还原」与「网络可达」混为一谈 |

---

## 7. §E 之外的关键状态（打包 / 契约缺口 / 门禁）

| 项 | 状态 | 证据 |
|---|---|---|
| 签名（Developer ID + Hardened Runtime） | **NOT TESTED**（无人值守禁止实测；环境亦无证书） | `security find-identity -v -p codesigning` → 0 valid identities（RELEASE-CHECKLIST §1/§13 实测）；人工步骤 RELEASE-CHECKLIST §4 |
| 公证（notarytool + stapler） | **NOT TESTED**（同上） | `xcrun notarytool history --keychain-profile qioqio` → 无 profile（RELEASE-CHECKLIST §1/§13 实测）；人工步骤 RELEASE-CHECKLIST §5 |
| Tauri .app 产物 + 包红线校验 | **PASS** | `pnpm tauri build --target aarch64-apple-darwin` → `.app` 产出（release 51.44s）；对真实产物跑 `packaging/verify-bundle.sh` → **PASS**：无 CA 私钥材料、无 network-extension entitlement、bundleId `com.qioqio.desktop`、签名状态如实打印 `ad hoc, linker-signed` / `spctl: rejected`（= unsigned dev build 预期形态，不可分发，stage-8 §D；RELEASE-CHECKLIST §13） |
| DMG 打包 | **FAIL**（headless 环境限制） | `bundle_dmg.sh` 报 `Finder AppleEvent 超时 (-1712)`，残留 `rw.*.dmg` 已清理；`.app` 本体完好（stage-8 §D、RELEASE-CHECKLIST §2.4）。人工在桌面会话重跑 |
| 配置迁移 / 安装 / 卸载脚本 | **PASS**（dry-run/沙箱面）；真实安装/卸载 → **NOT TESTED** | `tests/test_migration_cli.py` 12 passed（本会话复验内：v0→v1 迁移、7890 丢弃不映射、未知字段保留、损坏隔离、0600）；install/uninstall-daemon.sh fake HOME 三态实测（PATH block 冲突 rc=3、force 备份），全程零真实系统接触（stage-8 §C） |
| Tauri 宿主桥注入（`window.__QIOQIO_BRIDGE__`） | **BLOCKED** | `lib.rs` grep 0 命中（本会话核实）；WebView 生产态无法认证 18082，UI 如实显示离线态（KNOWN-LIMITATIONS §2.6 #26，stage-7 §7 首项遗留） |
| `addAgent` / `removeAgent` | **BLOCKED**（契约 §3.3 无端点） | UI 如实 Toast「后端暂不支持」，不伪装成功（KNOWN-LIMITATIONS §7 #1） |
| 后端完整 pytest 套件 + UI 双门禁 | **未计入本矩阵** | 由外部脚本统一复验；各阶段报告只记录针对性子集（KNOWN-LIMITATIONS §2.7 #32） |

## 8. 汇总

| 分组 | PASS | FAIL | BLOCKED | NOT TESTED |
|---|---|---|---|---|
| UI（§1，含拆分行） | 8 | 0 | 0 | 2 |
| Network（§2） | 9 | 0 | 0 | 1 |
| Agent（§3） | 2 | 0 | 0 | 7 |
| Policy（§4） | 6 | 0 | 0 | 0 |
| Recovery（§5） | 5 | 0 | 0 | 4 |
| Privacy（§6） | 5 | 0 | 0 | 0 |
| **合计（§E 矩阵 49 行）** | **35** | 0 | 0 | **14** |
| §7 附加行 | 2 | 1 | 2 | 2 |

结论：全部 PASS 均限于「隔离/替身/dry-run/单测/契约对拍」可实测范围，每项证据注明验证范围；真实系统代理接管、真实 Provider、真实重启、签名公证、launchd/shim 真实安装等 14 项 NOT TESTED，人工验收时序按 `KNOWN-LIMITATIONS.md` §9 执行（先行：真实 takeover/restore → Clash 共存 → 真实 Codex/Claude → 环境相关归因/重启 → Tauri 装配 → 产品化收口）。
