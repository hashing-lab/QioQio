# 阶段 1 报告 — Daemon、安全 Control API 与 Network Reliability

日期：2026-11-21 · 分支 `main` · 范围：`macos-agent-router-mvp/`（本轮后端阶段）
执行者：阶段 1 · 守护工程师（无人值守）。全部改动仅在工作区，未执行任何 git commit。

## 0. 结论

**PASS（针对本阶段可实测范围）。** 完整后端套件 `131 passed`（基线 78 + 本轮新增 53），并用**真实服务**（真 gateway/mitmdump/frontend，`--no-takeover`，零系统代理写入）完成了一次 daemon start→status→stop 烟雾验证。真实 takeover、launchd 安装、真实 reboot 按无人值守安全边界未执行，标 NOT TESTED 并附人工验收步骤。

## 1. 复用点（先审计后动手，未重写已验证实现）

| 复用 | 位置 | 说明 |
|---|---|---|
| Recovery Journal 状态机 | `router/recovery.py` `RecoveryJournal`/`recover_journal`（:86-269） | phase 迁移、stale 检测、外部变更保护全部保留，只在 Watchdog 外壳扩展 |
| 原子写盘 | `router/config.py` `atomic_write_json`（tmp+fsync+chmod 0600+replace） | config.json、journal、token 全部走它 |
| 系统代理快照/接管/恢复 | `router/system_proxy.py`（完整快照含 SOCKS/PAC/AutoDiscovery/ExceptionsList/serviceId/device/enabled；`external_change`/`is_ours`/`verify_active`） | 未改动；事务流程直接调用 |
| 健康探针 | `router/health.py`（tcp_check/http_probe/check_network：direct/upstream/internet 三分离） | 未改动；RuntimeStatus 直接消费 |
| Supervisor 子进程管理 | `router/orchestrator.py` `RouterSupervisor`（_spawn/_stop_child/_wait_port/端口冲突检测/防代理环） | 增量扩展，不重写 |
| Control API legacy 端点形状 | `router/control.py` 旧 do_GET/PATCH/PUT/POST 分发 | 全部保留形状，仅加 `contractVersion` 与安全门 |
| fake SystemConfiguration adapter 测试 | `tests/test_system_proxy.py`（FakeBackend via snapshot_loader） | 保留并随套件通过 |

## 2. 改动清单（全部在文件边界内；cli.py 为边界外最小改动，理由见 §8）

### 2.1 `router/config.py` — 唯一配置落点（00-port-map.md §3）

- `app_support_dir()`（`QIOQIO_APP_SUPPORT` 隔离测试）/`qioqio_config_file()` → `~/Library/Application Support/QioQio/config.json`（0600 原子写）。
- `PortsConfig`：frontend 18080 / mitm 18081 / gateway 8787 / control 18082 / socks 18083(`socksEnabled=false` 不监听) / launchPool [18100,18199] / upstream "auto"；`validate()` 逐条实现 00-port-map §3 校验（互不相等、不落池内、1024-65535、upstream≠frontend/mitm/socks、upstream URL 形状）。
- `QioqioConfig` + `load_qioqio_config()/save_qioqio_config()`：`schemaVersion` 迁移 v0→v1（legacy `ports.port` 为 7890/7891/8899 时**丢弃并记录**，绝不映射成 QioQio 端口——ARCH §11）；**未知字段原样保留**（`QioqioConfig.unknown`）；损坏 JSON 隔离为 `config.json.corrupt-<epoch>` 并写回默认（原字节不覆盖）。
- `control_token_file()`（`state/control-api-token`）、`daemon_lock_file()`。

### 2.2 `router/orchestrator.py` — Daemon 生命周期 + RuntimeStatus + doctor

- `InstanceLock`：flock(LOCK_EX|LOCK_NB) 单实例锁，PID/启动时间只作审计元数据；**SIGKILL 后 OS 自动释放**，死实例不阻塞下次启动。
- `RouterOptions`：新增 `socks_port`、`stub_services`（`ROUTER_STUB_SERVICES` 测试开关，仅替代子进程为本进程 TCP listener，不触碰 scproxy/CA）；`from_config()`。
- `Child` 新增 `argv`/`exit_code`；`_state()` 记录 argv/exitCode（PID 不再是唯一身份证据）。
- `start()` 重构：新增 `_check_dependencies()`（缺 mitmdump 快速失败）、`_check_configuration()`（config schema 校验）；端口冲突检测保留。
- `takeover_transaction()`：从 start() 拆出的**显式用户动作**事务：新快照→可解析校验→journal 持久化（fsync/0600，先于任何写）→apply→verify→active；apply 后任何失败**回滚已应用部分**并 `journal.update("failed", rollbackError=…)`；`ExternalProxyChange` → `external_change`。`dry_run=True` 无副作用。
- `restore_proxy()`：恢复入口（复用 `stop(restore=True)`）。
- `stop()` 修复两处：①`options.takeover=False` 但 journal 已 applied/active 时**不再跳过恢复**；②恢复快照优先取 **journal snapshot**（`snapshot_from_dict`），不再只看内存快照。
- `status()` 修复：仅当 scproxy helper 已编译才读系统代理（健康检查绝不再触发 swiftc 编译）；children 附 exitCode/startTime/log；追加 canonical `runtime` 键。
- `runtime_status()`：RuntimeStatus（契约 §1.1）五维独立健康 gateway/frontend/socks(disabled)/mitm/systemProxy/upstream/internet/watchdog + phase；Provider 429/请求级 5xx 不影响（只看进程/端口/配置/网络）。
- `doctor()`：config schema、依赖、端口占用（区分自己人）、runtime 可写、CA（warn）、单实例、journal stale、系统代理可读（helper 未编译则跳过）、upstream/internet 探测；error 级决定 ok。

### 2.3 `router/recovery.py` — Watchdog 故障策略（任务书 §D）

- `Watchdog` 新参数：`manager`（可注入 fake）、`gateway_port`、`state_file`、`max_frontend_restarts=2`、`restart_cooldown`、`restart_wait`。
- `run()` 拆出 `_check_once()`（可单测）。故障策略：
  - **external_change → 让出所有权**（journal `external_change`，退出，不抢回）；
  - **owner 退出 →** 恢复快照 + 清理 recorded children（PID+startTime 双重防误杀）；
  - **frontend 挂 → 先重启**（按 state 里记录的 argv，无 shell、数组传参），重启预算耗尽才恢复原代理；
  - **gateway 挂 → 重启 gateway，绝不碰代理**（frontend 普通流量继续透传）；
  - **上游连续 3 次不可达 → 恢复用户原代理配置**（不是切 direct；`restore_on_upstream_failure` 可关；无任何隐式 direct fallback）。
- `_log_recovery()`：`proxyRestored`/`upstreamReachable`/`internetReachable` **分开记录**（任务书要求的三分离）。
- **修复原实现潜伏 bug**：旧 `Watchdog.run` 恢复路径 `self._write(journal_log, "recovered", result)` 传参错误（result 被当位置参数），一旦真正触发恢复即 TypeError 崩溃——旧测试从未覆盖该路径，本轮单测首次执行即暴露并修复。
- CLI 新增 `--gateway-port/--state-file/--max-frontend-restarts/--restart-cooldown/--restart-wait`；`orchestrator._start_watchdog` 传入 gateway-port。

### 2.4 `router/control.py` — Control API 安全层（任务书 §B）+ daemon 命令

- **安全门 `_gate()`**（每个动词入口）：
  - 客户端必须 loopback；每客户端滑动窗口限速（默认 240/min，`security.rateLimitPerMinute` 可调）→ 429；
  - `Host` 必须 `127.0.0.1|localhost|[::1]`（+端口匹配）→ 防 DNS rebinding，403 `invalid_host`；
  - `Origin` 白名单（精确 loopback 同端口、`tauri://localhost`、`http(s)://tauri.localhost`）→ 403 `forbidden_origin`；
  - `Sec-Fetch-Site ∈ {same-origin, none}` → 403 `cross_site_request`（CSRF）；
  - **capability token**：`secrets.token_urlsafe(32)` 每次 serve 启动写入 `state/control-api-token`（0600）；`Authorization: Bearer` + `hmac.compare_digest`；**仅 `GET /api/health` 免 token**（00-port-map §4）；401 统一 `unauthorized`；
  - mutation 必须带 body 时 `Content-Type: application/json`（415）+ **1 MiB body 上限在门内强校验**（含 shutdown 等不读 body 的端点）。
- **CORS**：绝不返回 `*`，只精确回显白名单 Origin；`OPTIONS` 预视 204 + 精确 ACAO/ACAM/ACAH。
- **响应净化**：所有 JSON 递归 scrub token（任何响应不回显秘密）；统一 `X-QioQio-Contract: 1` 头 + 顶层 `contractVersion: 1` 字段；错误统一 `{error, detail?, contractVersion}`。
- **launch 收紧**：无 shell 字符串（launch.py 本就 argv 数组）；新增 `security.launchAllowlist`（非空时白名单外可执行文件 → 403 `launch_not_allowed`）。
- **新端点**：`GET/PATCH /api/config`（校验→实时端口冲突 409 `port_conflict`→运行中改端口 409 `restart_required`→原子写盘）、`POST /api/takeover {dryRun?}`（显式动作，冲突 409）、`POST /api/proxy/restore`、`GET /api/recovery`（journal+stale）、`GET /api/status` 追加 canonical `runtime`。
- **daemon 生命周期**：`python -m router.control serve|start|stop|restart|status|doctor`。`start` 默认 **services_only**（takeover 必须显式 `--takeover` 或走 POST /api/takeover，任务书 §C 第 5 步）；前台 `serve` 保留旧行为（默认 takeover，cli.py/scripts 兼容）；stop 对锁内 PID SIGTERM→宽限→SIGKILL；status 走 health；doctor 输出结构化检查。UI 关窗不停 daemon 属 UI 侧（阶段 7）行为，daemon 侧已保证客户端断连不影响服务。

### 2.5 `router/cli.py`（边界外最小改动，14 行）

`_http_json()` 读取 `control-api-token`（0600）并附 `Authorization` 头，异常静默降级。**理由**：control.py 安全化后 `routerctl.sh status/policy set/endpoints` 等已验证脚本会全部 401 退化到本地 fallback 路径；不改 cli.py 会使实机脚本失效。改动仅此一处，不新增命令、不改输出形状，token 不打印不落盘。

### 2.6 新增/更新测试（4 新文件 + 1 更新）

| 文件 | 覆盖 |
|---|---|
| `tests/test_daemon_config.py`（新，17 用例） | 端口契约默认值/六类校验拒绝、roundtrip、未知字段保留、v0 迁移（含 7890 丢弃）、损坏隔离、0600 权限、InstanceLock 排他 + SIGKILL 后 flock 释放 |
| `tests/test_daemon_lifecycle.py`（新，9 用例） | CLI start/duplicate-start/status/stop/restart（真实子进程 + stub services）、doctor、`takeover_transaction` 成功/apply 失败/verify 失败回滚、restore 失败且代理仍指向本机时 **frontend 保持存活**、HTTP 级 takeover dryRun/真实/restore（journal 作回滚源）、RuntimeStatus 九键五维 |
| `tests/test_daemon_recovery.py`（新，8 用例） | gateway 崩溃重启且不碰代理、frontend 崩溃先重启→预算耗尽才恢复、无 argv 立即恢复、external_change 让出、owner 退出恢复、上游 3 连失败恢复、**SIGKILL 模拟**（owner 死亡检测 + prepared journal 安全关闭）、恢复结果三维度分离 |
| `tests/test_control_security.py`（新，19 用例） | health 匿名、其余全部 401、错 token 401、Host rebinding/端口不匹配 403、跨 Origin 403、loopback/tauri Origin 精确回显、无 `*` CORS、预视 OPTIONS、Sec-Fetch-Site 403、429 限速、body 上限、非 JSON 415、token 不回显、config GET/PATCH 校验/409、launch 白名单 403、/api/recovery |
| `tests/test_control.py`（更新） | fixture 注入 token + 隔离配置（原断言不变） |

## 3. 测试命令与真实结果（本会话实际执行）

| 检查 | 命令（cwd=`macos-agent-router-mvp/`） | 结果 |
|---|---|---|
| 全后端套件 | `.venv/bin/python -m pytest` | **131 passed in 118.33s**（基线 78 → 131，零失败） |
| 本阶段新增+受影响文件 | `.venv/bin/python -m pytest tests/test_control.py tests/test_control_security.py tests/test_daemon_config.py tests/test_daemon_lifecycle.py tests/test_daemon_recovery.py tests/test_recovery.py tests/test_system_proxy.py tests/test_endpoints_policy.py tests/test_discovery.py tests/test_model_selection.py -q` | 88 passed |
| 真实服务 daemon 烟雾 | 驱动脚本执行 `python -m router.control start --proxy-port 18080 --mitm-port 18081 --gateway-port 8787 --control-port 18082 --timeout 90`（隔离 `AGENT_ROUTER_RUNTIME=/tmp/qq-real/runtime`，无 takeover） | rc=0，`/api/status`（Bearer token）返回 phase=services_only，gateway/frontend/mitm=ok，systemProxy/socks/watchdog=disabled/disabled/disabled，upstream/internet=ok；`stop` rc=0 非强制；四端口释放，无残留进程 |
| CLI token 链路 | 驱动脚本对 echo-server 调 `cli._http_json` | 收到 `Authorization: Bearer cli-token-abc` |
| 停止后状态 | 读 `/tmp/qq-real/runtime/router/state/router.json` | `phase: stopped`，children exitCode 记录在案 |

说明：本阶段不涉及 Rust/UI 改动，故未重跑 `cargo test`/`tsc`（阶段 0 基线 5 passed / exit 0 仍由外部脚本统一复验）。

## 4. NOT TESTED / BLOCKED（人工验收清单）

| 项 | 原因 | 人工步骤 |
|---|---|---|
| 真实系统代理 takeover→verify→active→restore 全链（`POST /api/takeover` 非 dryRun） | 无人值守禁止改真实网络设置 | 隔离环境：启动 daemon（services_only）→ 读 `state/control-api-token`（0600）→ `curl -X POST -H "Authorization: Bearer <token>" http://127.0.0.1:18082/api/takeover -d '{}'` → 确认 journal phase=active、系统设置 HTTP/HTTPS 指向 127.0.0.1:18080 → `curl -X POST …/api/proxy/restore` → 核对代理还原、`scproxy diff` 无差异 |
| launchd 监督 Watchdog 安装器 | 任务书 §D 明确本轮不得安装 | 已可通过 `python -m router.recovery --owner-pid … --frontend-port … --gateway-port …` 手动拉起；launchd plist 打包器归阶段 8 产品化 |
| 真实 reboot 后 journal 恢复 | 禁止真实重启 | 人工：active 状态下重启系统 → `routerctl recover --force` → 核对代理还原 + upstream/internet 探测结果 |
| Frontend/Clash 真实进程级故障注入 | 需真实 Clash 与真实流量 | 实机脚本 `scripts/test_router_system_proxy.sh`（本轮未跑，会改真实系统代理） |
| SOCKS5 18083 监听 | 阶段 5 交付项，RuntimeStatus 恒 `disabled` | — |
| UDS 桥 | 契约 §3.1 二选一，本轮落地 **token 桥**（MVP 无 Tauri UDS 通道）；UDS 留给阶段 7 桌面壳接入时实施 | — |

## 5. 风险

1. **stub_services 测试开关在产品代码中**：仅 `RouterOptions.stub_services` 一个布尔 + `_start_stub` 分支，`--stub-services` 不写进任何文档化命令；误用只会启动无捕获能力的本地 listener（不碰系统代理）。
2. **serve 默认 takeover=True（保留旧行为）vs start 默认 services_only**：两个入口语义不同是有意的（cli.py/scripts 兼容 vs 产品事务流）；阶段 7 UI 一律走 `start`+`POST /api/takeover` 后，可考虑统一并在报告中升级该差异。
3. **限速 240/min 对诊断页高频轮询**：UI 迁移时若 SSE 未先行，轮询可能触顶 429；`security.rateLimitPerMinute` 可调，建议 UI 用 SSE（阶段 7）。
4. **`POST /api/launch` 默认白名单为空=放行**（token 门内）：与 MVP 行为一致；建议阶段 3（Agent Launch）默认填入 codex/claude 路径。
5. app/src 下存在**并行阶段的未提交改动**（非本阶段产物），本报告不覆盖、未触碰。

## 6. 下一阶段依赖

- 阶段 2（代理前端）：RuntimeStatus.frontend/socks 字段、`/api/config` PortsConfig、`X-QioQio-Contract` 已就绪；SOCKS5 listener 挂到 `PortsConfig.socks`+`socksEnabled`。
- 阶段 5（系统代理/SOCKS5）：`POST /api/takeover`/`restore_proxy()`/journal 事务即接管路径；SOCKS 接管需解除 `system_proxy.py` 的 SOCKS 拒绝（该文件本轮未改动）。
- 阶段 7（UI）：token 桥已可用（读 `state/control-api-token`）；SSE `/api/events` 未实现（契约 §3.12，阶段 7 交付）；UDS 桥待桌面壳。
- 契约测试（阶段 7 对拍）：`GET /api/status` legacy 键全部保留 + `runtime` canonical 追加 + `contractVersion` 已符合 §4.3 的 legacy 兼容要求。
