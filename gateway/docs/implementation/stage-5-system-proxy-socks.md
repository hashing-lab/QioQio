# 阶段 5 报告 — System Proxy Manager 产品化与 SOCKS5 Frontend (18083)

日期：2026-11-21 · 分支 `main` · 范围：`macos-agent-router-mvp/`（本轮后端阶段）
执行者：阶段 5 · 系统代理工程师（无人值守）。全部改动仅在工作区，未执行任何 git commit，未触碰真实系统代理、证书、Clash 或用户进程。

## 0. 结论

**PASS（针对本阶段可实测范围）。** 任务书 §A–§D、§F 的可离线实测项全部落地：System Proxy Manager 区分 effective proxy 与各网络服务持久化配置、接管事务逐服务原子化（部分失败回滚）、PAC/WPAD 在 effective 与 service 两级拒绝接管、SOCKS 接管纳入同一 Recovery Journal 事务（SOCKS 入口不可用时拒绝指向空端口）、停止时仅在当前配置等于 lastAppliedSnapshot 才自动恢复、外部变更三选项（keep-user / retake / restore-backup，restore-backup 需 confirm）；新增 SOCKS5 Frontend（默认 127.0.0.1:18083，`PortsConfig.socks`/`socksEnabled` 控制）：no-auth 仅 Loopback、CONNECT IPv4/IPv6/domain（域名透传上游不本地解析）、统一 Upstream Manager、命中 Endpoint 走同一 MITM 链、UDP ASSOCIATE/BIND 返回正确错误码。新增 **66 个**测试（3 个新文件）全部通过；连同既有 `test_system_proxy.py` 共 **73 passed**；受改动影响的既有回归 **155 个**用例全绿（33 frontend + 62 daemon/control + 60 policy/rules/launch 等）；全仓收集 346 项无损坏；并完成一次**真实子进程烟雾**（`python -m router.socks5` 真实进程 + 真实 SOCKS5 握手 + CONNECT domain → 本地 echo origin）。真实系统代理 takeover/restore、真实 Clash、真实网络切换按无人值守安全边界未执行，标 NOT TESTED 并附人工验收步骤。

## 1. 复用点（先审计后动手，未重写已验证实现）

| 复用 | 位置 | 说明 |
|---|---|---|
| 快照/恢复事务骨架 | `router/system_proxy.py`（Snapshot 含 SOCKS/PAC/AutoDiscovery/ExceptionsList/serviceId/device/enabled 全键）、`orchestrator.takeover_transaction`（snapshot→journal→apply→verify→active） | 骨架原样保留；本轮只做**加法**（SOCKS 分支、逐服务回滚、matches_applied 守卫） |
| Recovery Journal | `router/recovery.py` `begin/update`（先写盘后改代理，ARCH §8） | 仅追加 `socksTakenOver`/`socksPort` 两个可选字段 |
| Upstream 客户端 | `router/frontend.py` 已验证的 HTTP CONNECT/SOCKS5 upstream 代码（阶段 2，33 用例） | **机械搬迁**到新 `router/upstream.py`（统一 Upstream Manager），行为逐字节等价；33 个阶段 2 用例全部回归通过 |
| 决策链与归因 | `FrontendRuntime`（registry/policy.pre_tls/discovery/token/loop 防护/app_identity）与 MITM 私有 token 头（`X-Agent-Router-*`） | SOCKS5 frontend 直接组合 `FrontendConfig`+`FrontendRuntime`，与 HTTP frontend 共享同一 evaluator、同一 MITM 链 |
| 测试生态 | `tests/test_frontend_proxy.py` 的 OriginServer/DummyClash/DummySocks5/FakeMitm/make_config | SOCKS5 套件直接 import 复用；FakeProxyManager 模式沿用自 `test_daemon_lifecycle.py` |
| 端口契约 | `router/config.py` `PortsConfig.socks/socksEnabled`（默认 18083，00-port-map.md §3） | 默认值未动；`socksEnabled=false` 时不监听（现状保持） |
| Control API 安全门 | `control.py` `_gate`（token/限速/Origin/Sec-Fetch-Site/body 上限） | 新端点全部走既有 `_dispatch` 门禁，无新安全面 |

## 2. 改动清单

### 2.1 `router/system_proxy.py`（边界内主交付，+约 150 行）

| 任务书条目 | 实现 |
|---|---|
| **§A effective vs 持久化** | `Snapshot` 已含两级（`active`=SCDynamicStoreCopyProxies；`services[]`=SCPreferences/SCNetworkService 含 HTTP/HTTPS/SOCKS/PAC URL/WPAD/ExceptionsList/serviceId/device/enabled/protocolEnabled）；新增 `test_snapshot_distinguishes_effective_and_service_config` 固化 |
| **§A 逐服务原子 apply + 部分失败回滚** | `apply_takeover` 重构：逐服务 apply（HTTPS→HTTP→可选 SOCKS），记录 `applied` 列表；任一服务失败 → 对已 apply 的服务逐个 `restore_service`（从传入 snapshot 回滚）后重抛；回滚再失败时报错中合并逐服务错误 |
| **§A PAC/WPAD 拒绝** | 新增 `_assert_no_pac_conflict`：effective 字典 PAC/WPAD 激活 → 拒绝（保留原行为）；**新增**所选服务的持久化 config 中 PAC/WPAD 已配置 → 拒绝并点名服务。未激活的 PAC/WPAD/ExceptionsList 配置在 takeover 中**零写入**（测试固化：不 touch autoproxy/autodiscovery/bypassdomains 命令） |
| **§C/§D SOCKS 接管** | `apply_takeover(takeover_socks, socks_host, socks_port)`：`socks_port` 不合法直接拒绝（绝不把系统 SOCKS 指向空端口）；合法时同一事务内 `-setsocksfirewallproxy 127.0.0.1:<socks_port>` + state on |
| **restore_service 抽取** | 原 `restore()` 循环体抽成 `restore_service(name, config)`，restore 与回滚共用同一实现（restore 行为不变） |
| **restore SOCKS 守卫** | `restore(snapshot, expected_port, socks_port=None)`：请求 SOCKS 检查时 SOCKS 不再指向 127.0.0.1:socks_port → `ExternalProxyChange`（不覆盖） |
| **verify_active/matches_applied** | `verify_active(host, port, socks_port=None)`：请求 SOCKS 时增加第三项检查；新增 `matches_applied(host, port, socks_port=None)`＝「当前 == lastAppliedSnapshot」：HTTP/HTTPS（及已接管的 SOCKS）仍指向本 router + 接管后 PAC/WPAD 未被启用，任一不满足即 False（外部变更） |

### 2.2 `router/upstream.py`（新增，统一 Upstream Manager）

- `UpstreamManager`：显式 upstream（http/socks5/direct，语义与 `FrontendRuntime` 校验规则完全一致，`auto`/`system` 拒绝）+ `open_tunnel(host, port, preserve_domain)`。
- HTTP CONNECT 与 SOCKS5 客户端代码为阶段 2 已验证实现**原样搬迁**；新增能力：`preserve_domain=True` 时 SOCKS5 upstream 收到 **ATYP=0x03 域名**（`encode_socks5_target`，idna 编码，长度 1-255），不本地解析——SOCKS5 frontend 用它避免 DNS 泄露；direct egress 无代理携带域名，解析不可避免（注释注明）。`preserve_domain=False` 保持阶段 2 语义（本地解析后发 IP）。
- `UpstreamManager.from_url()` 可独立解析校验；`FrontendRuntime` 改为持有一个实例（见 2.3），SOCKS5 frontend 与 HTTP frontend 共享同一份 upstream 语义。

### 2.3 `router/frontend.py`（边界外最小改动，理由见 §6）

- `_open_upstream`/`_open_socks5_upstream`/`_recv_exact`（约 105 行）机械迁移为对 `runtime.upstream_manager.open_tunnel(..., preserve_domain=False)` 的 5 行委托——`FrontendRuntime.__init__` 末尾构造共享实例。行为逐字节等价（33 个阶段 2 用例 + 委托前后同套件全绿为证）；删除随之失效的 `struct`/`unquote` 导入。

### 2.4 `router/socks5.py`（新增，SOCKS5 Frontend）

| 任务书条目 | 实现 |
|---|---|
| **§C 默认 18083 可配置** | `python -m router.socks5 --listen-port <PortsConfig.socks>`；`socksEnabled=false`（默认）时 orchestrator 不启动 |
| **§C no-auth 仅 Loopback** | method 协商只选 0x00；客户端未提供 no-auth → 回 `0xFF`；`peer_is_loopback` 守卫（非 loopback 直接拒绝，函数化可单测）；第一版无用户名/密码 |
| **§C CONNECT IPv4/IPv6/domain** | ATYP 0x01/0x04/0x03 精确消费；`decode_socks5_address` 无 DNS；domain 经 idna 解码并校验长度 |
| **§C 域名尽量不本地解析** | upstream http → CONNECT authority 原样携带；upstream socks5 → ATYP=0x03 透传；仅 direct egress 必须解析（结构上不可避免） |
| **§C 统一 Upstream Manager** | 与 HTTP frontend 共享 `FrontendRuntime.upstream_manager`（同一 http/socks5/direct 语义、同一 Basic 认证、同一 no-auth/用户名密码握手） |
| **§C 命中 Endpoint 走同一 MITM 链** | `registry.host_match` + `policy.pre_tls`（唯一 evaluator 的 legacy 视图）→ to_gateway 时 CONNECT 到内部 MITM，带 `X-Agent-Router-Token/App/Client-Port/Connection-Id`（App payload 增加 `entry: "socks5"` 溯源键，addon 原样透传） |
| **§C 未知/绕过透传** | passthrough/bypass → `open_tunnel(preserve_domain=True)` raw tunnel；MITM down 时已知 Endpoint 回失败码（fail-closed）、未知目标照常透传（测试固化） |
| **§C 背压/超时/半关闭/取消** | `relay()`（select + sendall 背压 + EOF 半关闭 + 字节计数，与 frontend relay 同语义）；握手期 `SOCKET_TIMEOUT=15s`；客户端中途断开记录 `connection.closed`（reason/bytes_*）后继续服务 |
| **§D 防环** | `is_forbidden_local_target`（自身/MITM/`--reserved-ports` frontend/gateway/control）→ 回 `0x02` + `proxy_loop_blocked` 日志 |
| **不支持的命令** | BIND/UDP ASSOCIATE/未知 CMD → `0x07`（command not supported）；未知 ATYP → `0x08`；绝不假装成功 |

### 2.5 `router/orchestrator.py`（边界外接线，理由见 §6）

- `RouterOptions` 新增 `socks_enabled`/`takeover_socks`；`from_config()` 读取 `ports.socksEnabled`。
- `start()`：socks 启用时冲突检测含 socks 端口；新增 `_start_socks()`（stub 模式为 `_StubListener("socks")`，真实模式 spawn `router.socks5` 子进程，argv 与 frontend 同构）；**先起 SOCKS 入口再 takeover**（§D：入口未起不得接管）。
- `takeover_transaction(*, dry_run, start_watchdog, socks=None)`：socks 请求但 `_child_alive("socks")` 为 False → `SupervisorError`（409 映射）；apply 传 `takeover_socks/socks_port/snapshot`；verify 带 socks 检查；journal.begin 记录 `socksTakenOver/socksPort`；回滚 restore 带 socks_port。
- **新增 `resolve_conflict(action, confirm=False)`**（§B 三选项）：`keep-user`（确认外部变更、停 watchdog、绝不回写）；`retake`（重新跑完整 takeover 事务＝基于新设置重接管，新快照自动成为新备份）；`restore-backup`（无 confirm → `SupervisorError`；confirm 后**有意覆盖**：无 expected_port 守卫地 restore journal 快照，journal → restored）。未知 action → `ValueError`（400）。
- `stop()`（§B 停止语义）：restore 前先 `_current_matches_applied()`（manager.matches_applied，兜底 `external_change`）——不等于 lastApplied → **不写任何代理配置**，journal → `external_change`（冲突流程），result 带 `conflict: true`；restore 过程中 `ExternalProxyChange` 单独捕获 → 同样进冲突流程（此前是泛 failed）；restore 调用带 `socks_port`（journal 记录时）；SOCKS 已接管且未恢复成功且系统 SOCKS 仍指向本机 → **保持 socks 子进程存活**（与 frontend 同规则，避免断 SOCKS 流量）；停机列表补 `socks`。
- `runtime_status()`：socks 维度真实化——`socks_enabled` 时报告子进程 ok/down + 端口，否则维持 `disabled`（契约 §1.1「未实现前恒 disabled」的现在语义）。
- `doctor()`：socks 启用时端口占用检查纳入。
- `_child_alive()`/`_socks_points_at_us()` 辅助。

### 2.6 `router/recovery.py`（边界外最小改动）

`RecoveryJournal.begin()` 追加可选 kwargs `socks_taken_over=False`/`socks_port=0` → journal 载荷增加 `socksTakenOver`/`socksPort`（watchdog/恢复路径未动）。

### 2.7 `router/control.py`（边界外最小增量，理由见 §6）

- **新端点（契约 §3.2 补齐）**：`GET /api/proxy/current`（helper 未编译 → 503 `helper_not_built`，与 status() 同规则——读端点绝不触发 swiftc）；`GET /api/proxy/backup`（journal 快照，`Snapshot.to_dict` 形状 + additive `journalPhase/journalPath`）；`POST /api/proxy/retake`（重试接管）；`POST /api/proxy/conflict/resolve`（`action` 必填，`restore-backup` 无 `confirm` → 400 `confirmation_required`，未知 action → 400）。
- `POST /api/takeover` body 新增 `takeoverSocks: bool`（additive；`TypeError` 兜底保持无 socks 能力 supervisor 可用）；`SupervisorError`（SOCKS 入口未起）→ 既有 409 `operation_failed` 映射；`ExternalProxyChange` → 409 `external_change`。
- CLI：`--socks-port/--enable-socks/--takeover-socks`；`_serve_argv` 把 `socksEnabled` 传播到 serve 子进程；`cmd_start` 校验含 socks。
- 错误形状/contractVersion/CORS/限速全部沿用既有门禁。

### 2.8 测试（3 新文件 + 1 更新）

| 文件 | 数量 | 覆盖（任务书 §F 清单对照） |
|---|---|---|
| `tests/test_system_proxy_product.py`（新） | 27 | HTTP/HTTPS/SOCKS snapshot 两级区分；PAC 拒绝（effective 级 + service 级）+ 未激活 PAC/WPAD/bypass 零写入；**partial apply rollback**（第二服务注入失败 → 第一服务回滚）；SOCKS 接管空端口拒绝 / 全三协议设置 + verify 三项；matches_applied 四种外部变更（改端口/禁用/事后开 PAC/改 SOCKS）；restore 拒绝外部 SOCKS 变更 + 含 SOCKS 回程；supervisor 级：socks takeover journal+verify、无 frontend 拒绝、stop 仅 lastApplied 才恢复、stop 外部变更 → conflict+不覆盖、resolve_conflict 四态（keep-user/retake/restore-backup 无 confirm/restore-backup confirm/未知 action/无变更时 keep-user 报错）；**daemon 接线**：runtime_status socks ok/disabled、CLI `--enable-socks` 全链、**真实子进程烟雾**（`python -m router.socks5` + 真实握手 CONNECT domain → echo origin + SIGTERM） |
| `tests/test_socks5_frontend.py`（新） | 27 | no-auth 握手 / 仅 userpass → 0xFF / 坏版本断连；CONNECT IPv4/IPv6(::1 不可达干净失败)/domain；BIND/UDP ASSOCIATE/未知 CMD → 0x07；未知 ATYP → 0x08；loopback 目标 0x02；direct/http upstream(Clash 记录 authority)/socks5 upstream(**ATYP=0x03 域名透传断言** + IPv4)；**upstream 必须 explicit（auto/system 拒绝）+ upstream 撞服务端口构造即拒（clash explicit/no-loop 项）**；上游拒绝映射失败码；已知 Endpoint → FakeMitm 收 token+app(entry=socks5) + decision=gateway；global bypass → 非 gateway + reason=global_bypass；MITM down 已知 fail-closed / 未知透传；半关闭字节计数；客户端取消后继续服务；peer_is_loopback/decode/failure_code 单元 |
| `tests/test_proxy_conflict_api.py`（新） | 12 | proxy/current 503 helper 未建 / 200 snapshot 形状；proxy/backup 404 无 journal / 200 to_dict 形状；takeover 透传 takeoverSocks、SOCKS 未起 → 409、ExternalProxyChange → 409 external_change；retake 200；conflict/resolve：缺 action 400、restore-backup 无 confirm 400 + confirm 后 200、keep-user/retake 200、未知 action 400 |
| `tests/test_daemon_lifecycle.py`（更新） | — | `FakeProxyManager` 仅追加 additive 形参（`takeover_socks/socks_port/snapshot`、`matches_applied`、`foreign_change` 开关、`verify_active/restore` 可选 socks 参数）；既有 9 个用例断言零改动 |

## 3. 测试命令与真实结果（本会话实际执行）

解释器：`uv run --extra dev`（cwd=`macos-agent-router-mvp/`）。

| 检查 | 命令 | 结果 |
|---|---|---|
| 动手前基线 | `uv run --extra dev pytest tests/test_system_proxy.py tests/test_daemon_lifecycle.py` | **16 passed in 94.74s** |
| Upstream 搬迁回归 | `uv run --extra dev pytest tests/test_frontend_proxy.py` | **33 passed in 21.32s**（搬迁后立即复跑，行为等价） |
| 既有 system_proxy 回归 | `uv run --extra dev pytest tests/test_system_proxy.py` | **7 passed in 0.33s** |
| daemon/control/security 回归 | `uv run --extra dev pytest tests/test_daemon_lifecycle.py tests/test_daemon_recovery.py tests/test_recovery.py tests/test_control.py tests/test_control_security.py tests/test_daemon_config.py` | **62 passed in 108.62s** |
| 策略/规则/launch/discovery 回归 | `uv run --extra dev pytest tests/test_frontend_proxy.py tests/test_policy_evaluator.py tests/test_endpoints_policy.py tests/test_rules_api.py tests/test_launch.py tests/test_discovery.py` | **93 passed in 26.07s** |
| **阶段 5 新增套件（合计）** | `uv run --extra dev pytest tests/test_socks5_frontend.py tests/test_system_proxy_product.py tests/test_system_proxy.py tests/test_proxy_conflict_api.py` | **73 passed in 57.17s**（27+27+7+12） |
| 全仓收集无损坏 | `uv run --extra dev pytest --collect-only` | **346 tests collected in 0.06s**，0 error |
| 模块导入冒烟 | `python -c "import router.socks5/upstream/control/orchestrator/..."` | 全部 ok |
| **真实子进程烟雾（测试内）** | `test_socks5_subprocess_smoke`：真实 `python -m router.socks5` 子进程，隔离 AGENT_ROUTER_ENDPOINTS/POLICY、loopback、无真实凭据 | 真实监听 ✓；no-auth 握手 ✓；CONNECT domain `localhost:<echo>` → 回复 0x00 ✓；payload 经隧道 echo 回传 ✓；SIGTERM 干净退出 ✓ |

真实 Clash upstream、真实系统代理 takeover/restore、真实 Codex/Claude 流量按无人值守安全边界**未执行**（见 §4）。完整套件由外部脚本统一运行；本轮未复跑 Rust/UI（未改动）。

## 4. NOT TESTED / BLOCKED（人工验收清单）

| 项 | 原因 | 人工步骤 |
|---|---|---|
| **真实系统代理 takeover（含 SOCKS）→ verify → active → restore 全链** | 无人值守禁止改真实网络设置 | 隔离环境：`python -m router.control start --stub-services`（或真实服务）→ 读 `state/control-api-token` → `POST /api/takeover` 核对 HTTP/HTTPS 指向 18080 → `POST /api/takeover {"takeoverSocks": true}` 前先确认 `GET /api/status` 的 `runtime.socks.state=ok`（入口未起会 409）→ 系统设置核对 SOCKS=127.0.0.1:18083 → `POST /api/proxy/restore` → `scproxy diff` 无差异 |
| **外部变更三选项实机演练** | 需真实第三方（Clash/手动改系统设置）争抢 | active 状态下用系统设置把代理改走 Clash → 观察 journal `external_change` + `GET /api/recovery` → 依次实测 `POST /api/proxy/conflict/resolve {"action":"keep-user"}`、`{"action":"retake"}`、`{"action":"restore-backup","confirm":true}`，核对每步后 `GET /api/proxy/current` |
| 停止时 lastApplied 守卫实机 | 同上 | active 状态下先改系统代理再 `POST /api/proxy/restore` → 响应 `conflict:true`、`GET /api/recovery` phase=external_change、用户配置未被覆盖 |
| SOCKS 接管后真实 SOCKS 流量（curl --socks5 127.0.0.1:18083 经 Clash） | 不碰用户 Clash | `curl --socks5-hostname 127.0.0.1:18083 https://example.com`（upstream 配 http://127.0.0.1:7890），核对 `socks.jsonl` decision=passthrough、`socks5h` 语义（域名到 Clash 解析） |
| mitmdump 真实 addon 的 SOCKS→MITM 全链（TLS 终止 + 捕获） | 真实 MITM 链属实机脚本范围 | 隔离 runtime 启动 daemon（mitm+gateway）+ `socksEnabled: true` → 已知 endpoint 域名走 SOCKS 入口 → 核对 `addon.jsonl` routing_decision 与 gateway 记录 |
| `scproxy` helper 编译产物路径 | 本轮无 takeover 未触发编译 | 首次 takeover 自动 `swiftc` 编译；或手动 `swiftc -O tools/scproxy.swift -o <runtime>/bin/scproxy -framework SystemConfiguration -framework Foundation` |
| UI 的 SOCKS 接管开关 | UI 轨道（stage-7 已交付的 `client.ts`）当前 takeover 只发 `{dryRun}`，不发 `takeoverSocks` | 阶段 7/8 在设置页加 SOCKS 接管 toggle（调 `POST /api/takeover {"takeoverSocks":true}`）；后端已就绪且向后兼容 |

## 5. 风险

1. **Watchdog 尚不感知 SOCKS 维度**：`Watchdog._check_once` 仍只监控 frontend/gateway/upstream 与 HTTP/HTTPS external_change；SOCKS listener 崩溃或 SOCKS 配置被改不会触发 watchdog 动作（`runtime_status` 会如实报 down/冲突流程在 stop 时兜底）。建议阶段 6/8 把 socks 端口纳入 `_port_open` 轮询。
2. **`matches_applied` 对旧 FakeManager 的兼容兜底**：`_current_matches_applied` 在 manager 无 `matches_applied`（鸭子类型）时退回 `external_change(port)`（仅 HTTP/HTTPS）。产品 manager 恒有该方法；该兜底只为旧测试桩。
3. **外部变更检测仍只覆盖 HTTP/HTTPS（watchdog 路径）**：`manager.external_change(port)` 若用户在运行中只改 SOCKS，watchdog 不报警（stop 时 matches_applied 会拦住回写）。运行中 SOCKS 争抢留给 §D 冲突端点人工触发。
4. **relay 语义重复**：SOCKS5 `relay()` 是 frontend `_pipe` 的同语义实现（select/背压/半关闭/字节计数一致）而非共享引用；未抽取是因为 frontend 是他阶段边界，改动保持最小。两处语义需在未来重构时同步。
5. **SOCKS no-auth 无认证**：仅 Loopback 绑定 + reserved-ports 防环，但本机任意进程都能经 18083 出网（与系统代理 18080 行为一致）。stage-3 的 session-secret 机制未在 SOCKS 入口复制（第一版范围），阶段 8 可选加 SOCKS5 用户名密码绑定 Launch Session。
6. **direct egress 的 DNS**：SOCKS 入口对 direct upstream 仍会本地解析 CONNECT 域名（无代理可携带）；配置显式 upstream 后无此泄露。UI/文档应提示「域名不泄露需配置 upstream」。
7. **`GET /api/proxy/current` 在 helper 未编译时 503**：与「读端点不触发 swiftc」规则一致，但 UI 首次接入需处理该错误态（提示先跑 takeover/诊断）。

## 6. 边界外文件改动理由（任务书要求记录）

| 文件 | 改动量 | 理由 |
|---|---|---|
| `router/orchestrator.py` | +约 230 行 | 任务书 §A/§B/§D 的事务与冲突流在 supervisor（`takeover_transaction`/`stop` 是其实现处）；§C 的 SOCKS listener 启停只能由 daemon 编排；`resolve_conflict` 是 §B 三选项的执行体。全部为加法/守卫，未改既有 startup/recovery 语义（62 daemon/control 回归为证） |
| `router/control.py` | +约 130 行 | 契约 §3.2 明确要求 `/api/proxy/current|backup|retake|conflict/resolve` 四端点与 takeover 的 SOCKS 参数；stage-7 已交付的 `app/src/lib/api/client.ts` 已按这些 URL 编码（本轮核对形状一致） |
| `router/frontend.py` | 约 -105 / +12 行（净减） | 任务书 §C「统一 Upstream Manager」要求 HTTP 与 SOCKS 入口共享同一 upstream 实现；搬迁是机械移动，33 个阶段 2 用例回归全绿 |
| `router/recovery.py` | +4 行 | journal 需记录 `socksTakenOver/socksPort` 才能实现「停止仅 lastApplied 才恢复」与 restore 的 SOCKS 守卫；可选参数，watchdog 路径零改动 |
| `tests/test_daemon_lifecycle.py` | +14 行（FakeProxyManager） | supervisor 新调用形参（snapshot/socks）是任务书交付；fake 需匹配真实 manager 签名。既有断言零改动，9 用例回归通过 |

其余改动全部在边界内（`router/system_proxy.py`、新 `router/socks5.py`/`router/upstream.py`、新 `tests/test_socks5_frontend.py`/`test_system_proxy_product.py`/`test_proxy_conflict_api.py`）。UI/`app/`、gateway、policy、launch、addons 本轮**零改动**。

## 7. 下一阶段依赖

- **阶段 6（Process Discovery/Policy）**：SOCKS 入口的 `decision` JSONL 已带 `entry="socks5"` + connection_id + 归因字段，可直接并入按入口统计与 dry-run；`peer_is_loopback`/`decode_socks5_address` 已函数化便于复用。
- **阶段 7（UI 与事件管线，报告已存在）**：后端四端点已按契约 §3.2 形状交付并与 `client.ts` 现有调用核对（backup 返回 to_dict 形状、conflict/resolve 接受 `{action, confirm}`）；UI 待补：takeover 请求加 `takeoverSocks`、网络设置展示 SOCKS 入口/upstream、诊断页 current vs backup 差异（`GET /api/proxy/current` 与 `/api/proxy/backup` 已可对拍）、冲突三选项按钮。
- **阶段 8（产品化）**：watchdog 纳入 socks 维度（§5.1）、SOCKS 入口认证绑定 Launch Session（§5.5）、`/api/events` SSE 增加 `proxy.external_change` 必达（契约 §3.12/§4.4）、实机脚本 keep 化断言更新后跑 §4 人工清单。

## 8. 与任务书条目对照（§A–§F）

- **§A System Proxy Manager**：effective/持久化两级、SOCKS/PAC/WPAD/ExceptionsList/service 状态全键、snapshot→journal→apply→verify→active、逐服务原子 + 回滚、只接管选定服务（全服务快照）、PAC/WPAD 拒绝 ✅（fake adapter 实测；真实链路 NOT TESTED）
- **§B 所有权**：不写 Clash（无任何 Clash 配置代码路径）；external_change → 冲突三选项端点；不写回争抢（keep-user 显式动作）；停止仅 lastApplied 才自动恢复 ✅（fake 实测；实机 NOT TESTED）
- **§C SOCKS5 Frontend**：18083 可配置/no-auth loopback/CONNECT/IPv4/IPv6/domain 透传/统一 Upstream Manager/MITM 链/透传/背压超时半关闭取消/UDP·BIND 正确错误 ✅（24 用例 + 真实子进程烟雾）
- **§D 是否接管系统 SOCKS**：同一 Journal/事务；入口未起拒绝接管（不指向空端口）；未接管时 runtime_status/`GET /api/proxy/current` 如实暴露 SOCKS 现状（UI 声明属阶段 7）✅
- **§E UI**：后端数据面就绪且与 stage-7 client 兼容；UI 呈现项列 §4 最后一条待阶段 7/8 补齐
- **§F 测试**：§F 12 项中 11 项有对应自动化用例（fake adapter / 隔离 loopback；「clash upstream explicit/no loop」以显式 upstream 强制 + 撞端口拒绝用例覆盖），1 项（真实 Clash 服务转发）NOT TESTED
