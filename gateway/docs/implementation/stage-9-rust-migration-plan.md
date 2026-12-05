# 阶段 9 — Python → Rust 迁移实施计划

- 日期：2026-11-21 · 分支 `main` · 状态：实施计划（本文件不是验收报告）
- 范围：把 `archive/python-legacy/`（原 `macos-agent-router-mvp/`，已归档，**不是正式 runtime**）中已验证的行为迁移为 Rust 产品后端；同时修复迁移前审计发现的缺陷，不做逐行直译。
- 读者：Stage 9.0–9.7 的实施者与验收者。每个阶段都给出可执行命令、退出标准与“不得自动化执行”的边界。
- 证据口径：本文件所有 `path:line` 引用均在本次会话实读核对；所有命令均实际执行并记录退出码。未执行的项明确写 NOT RUN / NOT TESTED。

---

## 0. 结论摘要

1. **当前仓库没有可运行的产品后端。** workspace 只有 `qioqio-core`（62 行 config）、`qioqio-gateway`（62 行内存路由表）、`qioqio-capture`（47 行占位）、`qioqio-cli`（31 行）四个骨架 crate；`qioqio-daemon` / `qioqio-contract` 不存在。`crates/qioqio-capture/src/lib.rs:31-35` 的 `start()` 是 TODO 却恒返回 `started=true`，属于“假绿灯”，迁移时必须删除该语义。
2. **Python 归档实现存在 P0/P1 级缺陷，不能原样平移。** 本次抽查确认：`serve` 默认 `takeover=True`（`control.py:2085`）与 `start()` 在 `_started=True` 之前调用接管事务（`orchestrator.py:568-570`、`599-600`）冲突，导致默认入口必然 `start_failed`；`_start_watchdog` 有定义无调用点（`orchestrator.py:959-978`，全文件 grep 无 `self._start_watchdog()`）；系统代理恢复跳过空配置服务（`system_proxy.py:484-491`）、单服务内失败不回滚（`system_proxy.py:361-367`）、SOCKS/ExceptionsList 不参与 CAS（`system_proxy.py:565-573`、`575-603`；`recovery.py:244`）。
3. **mitmproxy_rs 的结论是“可选捕获适配器”，不是 TLS MITM 核心。** 上游 main HEAD（`2a69ee2…`）声明 `rust-version = "1.95"`，本机 `rustc 1.93.1` 直接失败；最近可用 tag `v0.12.10`（`07dae2c…`，MSRV 1.88）在复现上游 lockfile 的 `internet-packet 0.2.3` 与 `boringtun` git patch 后 `cargo check` 退出 0。但该 crate 只提供 packet source（含 macOS Redirector.app 拉起）、WireGuard、DNS、证书存取等能力，**不含 TLS 代理/hyper/HTTP2**；因此 Stage 9 核心不引入它，只保留 feature-gated 的 Redirector/WireGuard 适配层。
4. **迁移策略：契约先行、纯逻辑先行、系统写路径最后。** Stage 9.0–9.1 先落 `qioqio-contract` 与 `qioqio-policy`（无监听、无系统写）；9.2–9.4 落代理/Gateway/MITM/Launch；9.5–9.6 才落 daemon、watchdog、系统代理事务与 Control API；9.7 重写打包并做端到端验收。真实系统代理、Keychain、证书信任、launchd、真实 Agent 流量仍为人工验收项。

---

## 1. 当前事实基线（本次实测）

### 1.1 仓库与工具链

```text
$ rustc --version && cargo --version
rustc 1.93.1 (01f6ddf75 2026-02-11)
cargo 1.93.1 (083ac5135 2025-12-15)

$ cargo check --workspace --all-targets
Finished `dev` profile [unoptimized + debuginfo] target(s) in 0.79s   # rc=0

$ cargo test --workspace
7 passed + 1 passed + 3 passed + 1 passed = 12 passed, 0 failed      # rc=0

$ cargo clippy --workspace --all-targets -- -D warnings
error: could not compile `qioqio-app` (lib) due to 3 previous errors  # rc=101
# 3 处 collapsible_if（app/src-tauri/src/lib.rs 窗口显示分支等）

$ cargo fmt --all -- --check
Diff in app/src-tauri/build.rs:1 ...                                  # rc=1
```

结论：编译与单测基线健康，但 **clippy/fmt 门禁当前是失败的**；Stage 9.0 必须先修骨架并建立门禁。

### 1.2 目标 crate 缺失与骨架事实

| 事实 | 证据 |
|---|---|
| workspace members = `crates/*` + `app/src-tauri` | `Cargo.toml:3-7` |
| 只有 core/capture/gateway/cli 四个 crate | `ls crates/` |
| `qioqio-core` 只有 `AppConfig{log_level,capture_loopback}` | `crates/qioqio-core/src/config.rs:31-46` |
| `qioqio-gateway` 只有 `RouteTable`，无 serde、无 listener | `crates/qioqio-gateway/src/lib.rs:1-62` |
| `qioqio-capture::start()` 恒报 running | `crates/qioqio-capture/src/lib.rs:31-35` |
| `qioqio-cli` 只有 `--version` / `--print-config` | `crates/qioqio-cli/src/main.rs:7-31` |
| Tauri 壳只依赖 `qioqio-core`（+tauri/serde/log），符合“app 只依赖 core/contract”边界 | `app/src-tauri/Cargo.toml:15-27` |
| Tauri 壳注入 token 只在窗口创建时一次 | `app/src-tauri/src/lib.rs:142-155`；主窗口创建/注入见同文件窗口构建处 |
| Tauri 开发兜底仍指向已归档目录 | `app/src-tauri/src/lib.rs:115-123`（`../../.. /macos-agent-router-mvp/.runtime`） |
| 根目录 `macos-agent-router-mvp/` 仍有陈旧运行时 | `git ls-files macos-agent-router-mvp` = 0，但 `git status --untracked-files=all` 计 188 个未跟踪项；含 `.venv`、`.runtime/`、`.runtime-agent-*`、`.runtime/bin/scproxy` 等。`router/` 下只剩 `__pycache__`。这些不是产品代码，但可能被 Tauri dev 兜底或旧验证脚本误用 |
| CSP 仍为 `null` | `app/src-tauri/tauri.conf.json:15` |

### 1.3 本次抽查确认的 Python 缺陷（迁移必须修，不得平移）

| # | 缺陷 | 证据（实读） | 迁移处置 |
|---|---|---|---|
| 1 | **P0：默认 serve 接管必然失败** | `control.py:2085` 默认 `takeover=True`；`orchestrator.py:568-570` 在 `self._started=True` 之前调用 `takeover_transaction`；后者 `orchestrator.py:599-600` 在 `not self._started` 时抛错 | Rust `serve` 默认 services-only；接管只能由显式 `POST /api/takeover` 或 `start --takeover`，且必须在服务就绪后执行 |
| 2 | **P0：watchdog 从未启动** | `orchestrator.py:959-978` 定义 `_start_watchdog`；全文件 grep 只有定义与参数，无调用（`start_watchdog=True` 传入 `takeover_transaction` 但函数体不使用该参数，`orchestrator.py:580-585`） | watchdog 作为独立进程由 supervisor 在 takeover 成功后拉起；有 spawn/lease/心跳/退出测试 |
| 3 | **P0：restore 跳过空配置服务** | `system_proxy.py:484-491` `if not config: continue`；本机真实快照存在 config 为空的网络服务（审计记录） | 只对 journal 记录的 `appliedServices` 恢复；空配置服务明确关闭三协议/PAC/WPAD/bypass，绝不跳过 |
| 4 | **P0：单服务内写失败不回滚当前服务** | `system_proxy.py:361-367`：三次写完成后才 `applied.append(service)`；`_set_https` 成功、`_set_http` 失败时该服务不在 `applied` | 写前记录 `applyingService`；任一写失败先恢复当前服务，再恢复已应用服务 |
| 5 | **P1：SOCKS/Exceptions 不参与 CAS** | `system_proxy.py:565-573` `external_change` 只看 HTTP/HTTPS；`system_proxy.py:575-603` `matches_snapshot` 只看 effective 字典，不含 ExceptionsList；`recovery.py:244` 恢复不传 `socks_port` | CAS 指纹包含 HTTP/HTTPS/SOCKS、PAC/WPAD、每个被接管服务的 ExceptionsList；恢复传 SOCKS 端口 |
| 6 | **P1：`/api/health` 昂贵且匿名泄露** | `control.py:564-575` 调用 `supervisor.status()`；`orchestrator.py:1438-1453`：2 次 tcp_check + gateway_health + `check_network(timeout=3.0)`，并返回 children/log、activeProxy、journal；审计实测 `/api/health` 6.95s | `/api/health` 只返回控制进程 liveness + 缓存的组件摘要；网络探测移到后台快照；不返回 argv/journal/探测明细 |
| 7 | **P1：GET /api/config 会写盘** | `control.py:871-890` 调用 `load_qioqio_config`；`config.py:317-340` 对损坏 JSON 做隔离并写回默认 | 读端点用只读加载；损坏配置返回 503/diagnostic，绝不修改磁盘 |
| 8 | **P1：launchAllowlist 按 basename 放行** | `control.py:1509-1515`：候选同时收录 basename，检查也接受 `Path(resolved).name` | 保留 fail-closed 语义（`config.py:29-31` 缺省 `codex/claude`；`:269-279` 显式 `[]` = deny-all），但只按解析后的 realpath 精确比较；名字条目先经 PATH 解析再比较，禁止 basename 放行 |
| 9 | **P1：PUT /api/models 先落盘后校验失败** | `control.py:1195-1199` 先 `models.write(body)`；`model_selection.py:74-77` 对 `sessions` 调 `.items()`；`167-189` 不校验 sessions | 完整校验（含 sessions 必须是 map[str,str]）通过后才原子写；写失败不产生文件 |
| 10 | **P1：onboarding backup 无 phase 守卫** | `control.py:1550-1588`（审计引用）在 active 时用本机代理覆盖 journal 并置 restored | 仅 `services_only`/无 journal 时允许；active 返回 409 `backup_requires_services_only` |
| 11 | **P1：RequestStore 无界** | `stage7.py:182-183` `deque(maxlen)` + `_by_id` 从不删除；`189-220` 只增不淘汰 | `_by_id` 与 `_order` 同步淘汰；上限可配置并有内存测试 |
| 12 | **P1：SSE 缺 CORS/Last-Event-ID** | `control.py:813-818` 无 `Access-Control-Allow-Origin`；`control.py:542` OPTIONS 只允许 `Authorization, Content-Type`；SSE 无契约头 | SSE 精确回显 Origin、允许 `Last-Event-ID`、带 `X-QioQio-Contract: 1`；WebView 可重连 |
| 13 | **P1：明文 HTTP 可绕过内部 token 并泄漏头** | addon token 门禁只在 `http_connect`（`addons/llm_interceptor.py:497`）；`request()`（`:944`）无 token 检查；`SENSITIVE_HEADERS`（`:63-78`）不含 `x-agent-router-*`/client-port/connection-id；前端在 `frontend.py:727-732` 注入 token/app 头；passthrough 时原样转发 | MITM 入口对 CONNECT 与明文请求都校验 token；任何 passthrough/转发前统一剥离所有 `x-agent-router-*`、`Proxy-Authorization`、客户端身份头 |
| 14 | **P1：HTTP/1.1 chunked 被当成空 body** | `mock_gateway.py:212-220` 只读 `Content-Length`，缺失即 0，返回 200 空 mock | 由 hyper 处理 Content-Length/Transfer-Encoding；不支持的 framing 返回 400/411，绝不返回假 200 |
| 15 | **P1：未 mask 的控制帧被接受** | `websocket.py:174-179` 只对 DATA_OPCODES 强制 mask | 所有客户端帧必须 mask；控制帧同样校验；违规 1002 |
| 16 | **P1：WS 客户端断开/上游失败被记成 completed** | `websocket.py:145-147` EOF 不写 close_code；`ws_responses.py:422-427` close/error 被当作普通停止；`ws_responses.py:673-692` 上游失败仍记 completed/200 | 终态唯一：completed / incomplete / failed；客户端断开=incomplete/failed；上游失败=failed；日志与统计一致 |
| 17 | **P1：launch 子进程 spawn 失败泄漏专属 frontend** | `launch.py:646/658` Popen 早于 `registry.add`（`:702`）；失败路径只在前端端口未就绪时 terminate | 用 guard/RAII：spawn 失败必须 terminate frontend、删除会话目录/secret、释放端口 |
| 18 | **P1：`ps lstart` 依赖英文 locale** | `process_info.py:128-146` 用固定 `%a %b %d %H:%M:%S %Y` 解析；`recovery.py` 复制同一逻辑 | 用 `sysctl KERN_PROC_PID` 的 `p_starttime`（或 `libproc`）；读不到一律 `unverified`，不匹配 |
| 19 | **P1：Tauri 超时不生效** | `client.ts:124-135`：`timeout.abort()` 作用于未传给 fetch 的 controller；fetch 用 `composite.signal` | timer 应 `composite.abort()`；并有“fetch 永不 resolve 时 timeoutMs 后 reject”的单测 |
| 20 | **P1：build-app.sh 找不到产物** | `packaging/build-app.sh:75-78` 查 `app/src-tauri/target/...`；实际产物在仓库根 `target/...`（`app/src-tauri/target` 不存在）；`${DEBUG:+debug/}` 在 `DEBUG=0` 时仍展开为 `debug/` | 用 `cargo metadata` 的 `target_directory`；显式分支 debug/release；identity 用 Tauri 识别的 `APPLE_SIGNING_IDENTITY` |
| 21 | **P1：packaging 全部指向旧目录** | `install-daemon.sh:21,42`、`install-cli-shim.sh:22,44`、`migrate-config.sh:12` 均指向 `macos-agent-router-mvp`；该路径 `git ls-files`=0，`router/` 只剩 `__pycache__`，但 `.venv`/`.runtime*`/`scproxy` 等 188 个未跟踪文件仍在 | Stage 9.7 全部重写为 Rust 二进制/捆绑 runtime；不再 import 归档 Python；Stage 9.0 移除 Tauri dev 兜底，Stage 9.7 加 stale-runtime 检测（不自动删除用户目录） |
| 22 | **P1：证据失效** | `FINAL-ACCEPTANCE.md:23` 的复验命令 `cd macos-agent-router-mvp && .venv/bin/python -m pytest ...`；本次实跑 `rc=4`：`ERROR: file or directory not found: tests/test_migration_cli.py` | 旧 PASS 仅作历史参考；Stage 9 所有门禁必须在当前工作树重跑并记录原始输出 |

### 1.4 目标契约与 UI 现状

- 契约要求每个 JSON 响应顶层 `contractVersion=1` + `X-QioQio-Contract: 1`，错误 `{error, detail?, contractVersion}`（`00-api-contract.md:7-11`）。
- 契约声称 daemon 侧已有 `crates/qioqio-core/src/api.rs`（`00-api-contract.md:10`），实际不存在；Stage 9.0 创建 `qioqio-contract` 承担该角色。
- 端口唯一来源仍是 `00-port-map.md:5-16,39-56`：18080/18081/8787/18082/18083、launchPool `[18100,18199]`、`127.0.0.1`。
- UI 已按以下形状编码，迁移时以“已交付 UI + 契约文本”中更新的一方为准：
  - `GET /api/ingress` → `{ingress: IngressState[]}`（`client.ts:222-223`）
  - `PATCH /api/ingress/{mode}` → 裸 `IngressState[]`（`client.ts:225-226`）
  - `GET /api/status` 顶层 canonical 字段 + legacy `upstreamUrl`（`control.py:587-600`；`schema.ts:34-45` 的 `upstream` 是对象）
  - `PUT /api/models` 仍是 legacy model_selection snapshot（`00-api-contract.md:352-353`）
  - `LegacyHealth.summary: unknown` 必填（`schema.ts:482-489`）

---

## 2. 迁移原则

1. **行为等价是默认，但不是唯一目标。** Python 测试是“语义 oracle”，不是“实现模板”。第 1.3 节列出的缺陷必须在新实现中修复，并新增回归测试；不得以“与 Python 一致”为由保留。
2. **唯一决策器。** 所有 pre-TLS/request/dry-run 决策来自 `qioqio-policy::evaluator`；frontend、MITM、Control API、CLI 不得各自实现第二套规则（沿用 ARCH §6）。
3. **所有系统写路径可回滚。** 任何 `networksetup`/Keychain/证书/launchd 写入前必须先持久化 journal 或明确的 dry-run；失败必须能回到“用户原状态”或停留在可诊断的显式终态。
4. **元数据边界不放松。** 日志/事件只记录元数据；prompt、body、Authorization、Cookie、Provider Key、session secret、内部 token 永不落盘、永不进日志/SSE/错误 detail。
5. **自动化测试不碰真实系统。** 系统代理、Keychain、证书信任、launchd、Network Extension 全部通过 trait/fake 注入；真实写操作只在人工验收清单中执行。
6. **不修改别人的 crate 来让本 crate 编译。** Stage 9.0–9.7 每个 crate 的公共类型先在 `qioqio-contract` 定稿；跨 crate 变更走契约变更，不在消费方塞 `#[path]`/重复类型。
7. **unsafe 禁令不破。** 系统 API 通过安全封装 crate（`system-configuration`、`security-framework`、`objc2` 等）或子进程（`networksetup`/`security`）使用；workspace `unsafe_code = "forbid"` 继续生效（`Cargo.toml:13-15`）。

---

## 3. Python → Rust 模块映射表

### 3.1 总表

| Python 文件（archive/python-legacy） | 目标 crate::module | 迁移方式 | 必须保留的行为 | 必须修复/不得平移 |
|---|---|---|---|---|
| `router/contract.py`（无；类型散落） + `docs/implementation/00-api-contract.md` | `qioqio-contract::{api,ports,error,version}` | 新写 | contractVersion/头/错误 envelope；RuntimeStatus/Ingress/Agent/Rule/Endpoint/Provider/RequestLog/RuntimeEvent 等 canonical 类型；PortsConfig 默认值与校验 | 字段漂移按 §5.9 裁决；TS↔Rust 逐字段对拍 |
| `router/config.py` | `qioqio-core::{config,paths,atomic,migration}` + `qioqio-contract::ports` | 重写为主 | App Support 路径、`QIOQIO_APP_SUPPORT`/`AGENT_ROUTER_*` 隔离、schemaVersion v0→v1、7890/7891/8899 丢弃不映射、未知顶层字段保留、损坏隔离、0600 原子写；`upstream=auto` 的形状保留（解析由 supervisor 负责） | 嵌套未知字段保留；`schemaVersion` 非整数/端口 null 不崩溃；读端点不写盘；fsync 父目录；launchPool 长度错误显式报错 |
| `router/orchestrator.py` | `qioqio-daemon::supervisor` | 重写事务 | start 顺序、端口冲突检测、单实例 flock、services_only/active、RuntimeStatus 五维、doctor；`service_mode=active|all`、`tool_mode`（test-only）、`delay`（test-only）、`startup_probe`、`upstream=auto` 解析 | takeover 在 `_started=True` 之后；watchdog 必须真正启动；启动前先做 NET-3 自恢复；启动失败路径只回滚“确实接管过”的快照；restore 失败如实报告 systemProxy=failed |
| `router/recovery.py` | `qioqio-recovery`（新，journal/lease/CAS/recover）+ `qioqio-daemon::recovery`（watchdog supervisor 接线） | 重写状态机 | journal phase 词表、begin 先于写代理、stale 判定、外部变更不覆盖、owner 死亡恢复、frontend/gateway/mitm/socks 重启预算；v1→v2 迁移 | journal generation/lease + CAS；owner 用 (pid,startTime)；phase=failed 可重试；SOCKS/Exceptions 纳入；子进程清理有 PID 复用保护；watchdog 可被 daemon/CLI 共用 |
| `router/system_proxy.py` + `tools/scproxy.swift` | `qioqio-platform::system_proxy` | 重写 + 安全封装 | Snapshot 两级（effective + services）、PAC/WPAD 拒绝、逐服务 apply、restore、verify_active、matches_applied、diff | 空配置服务恢复；单服务内回滚；SOCKS/Exceptions CAS；跨服务恢复继续并汇总错误；全部关闭视为外部变更 |
| `router/health.py` | `qioqio-net::health` | 重写 | tcp_check/http_probe 的三类网络状态分离；2–5s 超时 | 请求路径不做外网探测；后台缓存 + `stale`；区分 upstream/internet；4xx 不当作健康证据 |
| `router/frontend.py` | `qioqio-proxy::frontend` | 重写 | loopback-only、CONNECT/absolute-form 分流、raw tunnel、MITM fail-closed 502、字节背压/半关闭、连接 ID、归因头、防环 | DNS 形态代理环、`0.0.0.0`/`::`/IPv4-mapped loopback、连接数上限、慢连接总时长、日志脱敏 |
| `router/upstream.py` | `qioqio-net::upstream` | 重写 | http CONNECT（Basic）/socks5/socks5h/direct；显式 upstream；15s 超时；域名透传 | socks5h 语义真正落到调用方；CONNECT 200 后的残余字节不丢；状态码解析而非字符串包含；凭据不进日志 |
| `router/socks5.py` | `qioqio-proxy::socks5` | 重写 | no-auth loopback、CONNECT IPv4/IPv6/domain、BIND/UDP→0x07、未知 ATYP→0x08、MITM 链、域名透传、防环 | 方法拒绝只发 2 字节；连接/空闲上限；IPv6 authority 方括号；socks.jsonl 进入事件管线 |
| `router/policy.py` | `qioqio-policy::{identity,evaluator,rules,bypass}` | 重写 + 测试平移 | 五策略、评估顺序、trace、请求开始 freeze、default keep、app bypass 能力门、legacy 映射 | 完整冻结输入（rules+bypass+endpoints+providers+model selection）或明确文档缩水；reorder 重复 id 拒绝；保留 id `default` 拒绝；endpoint 规则 pre-TLS 作用域修正 |
| `router/endpoints.py` | `qioqio-policy::endpoints` | 重写 | mtime 热重载、host/port pre-TLS、method/path/WS request、adapter 能力表、Gemini passthrough | 结构错误保留 last-good + load_error；route disabled 的 pre-TLS 语义明确；内置数据与 config 文件单一事实来源 |
| `router/model_selection.py` | `qioqio-policy::model_selection` | 重写 | manual>session>application>endpoint>default；allowed_models；tmp+replace | sessions 强类型校验；provider 亲和性；session 持久化或明确内存态；模型目录与真实 provider 对齐 |
| `router/providers.py` | `qioqio-policy::providers` + `qioqio-platform::keychain` | 重写 | Provider CRUD、keyStored 只读、macOS Keychain `security` stdin、fallback 四态、resolve_route 只在转发前 | adapter 协议兼容校验；`enabled=false` 但 health=ok 的 reason；真实 Keychain 时间戳诚实 None；写盘 fsync |
| `router/discovery.py` | `qioqio-capture::discovery`（或 `qioqio-platform::discovery`） | 重写 | applicationId=sha1(stableKey)[:16]、Unknown 保留、metadata sidecar、running 只由 (pid,startTime) 证明 | 每 app 一次 `ps` 改为批量/缓存；多实例 running；JSONL 0600/轮转；sidecar 跨进程锁 |
| `router/process_info.py` | `qioqio-platform::process` | 重写 | proc_pidpath、lsof 归因、codesign/bundle 元数据、descendants、shared connection→unknown | 用 sysctl p_starttime；lsof 失败可诊断；缓存上限；不把 unverified 当 match |
| `router/launch.py` | `qioqio-launch`（新，会话/端口池/secret/env/前台 spawn）+ `qioqio-daemon::launch_api` | 重写 | 端口池、session secret 0600、env 注入、NO_PROXY 保留、attach-stdio、孤儿回收、registry 0600 | spawn 失败清理 frontend/secret/目录；停止只杀自己的进程组；跨进程 registry 锁；attach 与 detached 的进程组语义分离；CLI attach 必须本地 spawn |
| `router/shim.py` | `qioqio-cli::shim` | 重写 | PATH 解析、排除 shim、dry-run、拒绝覆盖非 QioQio 文件、marker PATH block；烘焙 `--attach-stdio --from-shim --on-unavailable fail`（`shim.py:139-146`） | agent name 校验（禁止 `../`/注入）；--force 不得覆盖任意用户文件；生产 shim 指向捆绑 runtime，不再用 `PYTHONPATH` |
| `router/migration.py` | `qioqio-core::migration` + `qioqio-cli::migration` | 重写 | 默认 dry-run、0600 检查/修复、Keychain 只读探测、退出码 | `apply` 前先说明将修改什么；硬错误不半执行；退出码与文档一致；owner/ACL 检查 |
| `router/stage7.py` | `qioqio-daemon::{events,requests,settings,views}` | 重写 | event envelope、SSE ring/replay、RequestStore 查询/usage、DiagnosticStore、SettingsStore、ingress 视图、catalog、gateway probe | `_by_id` 与 ring 同步淘汰；tunnel 行不得含 None 键；watcher 末行半写；首轮网络探测；无 costEstimate 的诚实性 |
| `router/cli.py` | `qioqio-cli::commands` | 重写 | 17+ 子命令、Bearer token、JSON 输出、退出码、launch fail-closed、shim dry-run；本地路径：attach-stdio、snapshot、restore、recover、doctor、ca init/trust（daemon 停止时可用） | 去掉 child_args 中所有 `--` 的 bug；控制面不可达时不得用已死 mitmPort 启动；避免 401/本地写状态分叉；本地写操作必须走同一 journal/CAS |
| `gateway/mock_gateway.py` | `qioqio-gateway::server`（+ 测试 binary） | 重写 | 三协议路径、keep/route、SSE/WS、/health /stats、SIGTERM | chunked、`X-Mock-Protocol` 校验、IPv6 bind、日志目录、错误统计 |
| `gateway/protocols.py` | `qioqio-gateway::protocols` | 重写 | Anthropic/OpenAI Chat/Responses JSON/SSE schema、usage 解析、tool call、SSE 序列 | TTFT 定义（首帧 vs 首 token）；stream tokens 估算标记；cached 读写区分；未知 protocol 显式错误 |
| `gateway/websocket.py` | `qioqio-gateway::ws` | 重写（用 tokio-tungstenite 或严格自实现） | RFC6455、ping/pong/close、subprotocol、无 deflate、1009/1002 | 所有客户端帧 mask；EOF close_code=1006；发送失败可观测；空闲超时 |
| `gateway/ws_responses.py` | `qioqio-gateway::ws::responses` | 重写 | Responses WS 状态机、interrupt、warmup、upstream SSE→WS | 终态唯一；上游失败=failed；pending 上限；路由头转发；队列背压 |
| `gateway/routing.py` | `qioqio-gateway::routing` | 迁移为 test-only | 确定性分数/原因 | 绝不默认接线 |
| `gateway/store.py` | `qioqio-gateway::store` | 重写 | ALLOWED_KEYS 白名单、/stats | 日志轮转/上限；错误计数；App Support 路径 |
| `gateway/upstream.py` / `probe.py` | `qioqio-net::probe` / `qioqio-cli::probe` | 重写 | TLS 校验、代理 auto/none/http | proxy userinfo 脱敏；scheme 校验；NO_PROXY/ALL_PROXY 语义 |
| `capture/llm.py` | `qioqio-capture::llm` | 重写 | 三协议识别、metadata 提取、tool_names 截断、to_log_dict 不含 text | 不 derive Debug 暴露 prompt；Chat system_chars；WS 识别不用它 |
| `addons/llm_interceptor.py` | 拆到 `qioqio-proxy::mitm` + `qioqio-policy::evaluator` + `qioqio-daemon::events` | 重写（Rust 原生 MITM） | CONNECT token 门禁、两阶段决策、敏感头剥离、gateway 改写、SSE/WS 透传、metadata 日志 | 明文 HTTP 也校验 token；passthrough 剥离所有内部头；policy 加载失败 fail-closed（不得降级 legacy 路由）；WS 选项真实生效 |
| `scripts/*.sh` | `qioqio-cli` + `packaging/` | 重写/替换 | dry-run 默认、只删自己的文件、先恢复代理再卸载 | 不 import 归档 Python；不指向已卸载目录；根目录保护；PID start-time 校验 |
| `config/endpoints.json` / `policy.json` / `models.json` | `qioqio-core::defaults`（`include_str!`）+ `qioqio-policy` 存储 | 复制为默认 fixture | 6 个内置 endpoint fixture（5 enabled + 1 disabled `custom-openai-compatible-example`）、默认 bypass、默认模型 | 与 DEFAULT_DATA 去重；id 唯一；custom 示例保留；模型目录替换 mock；文件缺失不静默 fail-open |

### 3.2 职责边界注记

- **`qioqio-capture` 不再承担“假装 running”的接口。** 它只做 metadata 提取、discovery registry 与可选的 Redirector 适配；真实捕获状态由 platform/proxy 提供。
- **`qioqio-gateway` 不依赖 `qioqio-proxy`。** 它只处理已到达 8787 的请求与上游转发；TLS/入口归因在 proxy/daemon。
- **`qioqio-cli` 不依赖 `qioqio-daemon`，但必须能离线工作。** CLI 通过 loopback HTTP + token 访问 daemon；控制面不可达时，`attach-stdio`、`snapshot`、`restore`、`recover`、`doctor`、`ca init/trust` 必须直接使用 `qioqio-platform`/`qioqio-recovery`/`qioqio-launch` 完成（对应 Python `cli.py:401-425,161-183,215-220,562-588` 的本地路径）。因此 CLI 允许依赖 contract/core/platform/recovery/launch/net，但**不链接 daemon 的 HTTP server**。
- **`qioqio-recovery` 与 `qioqio-launch` 是共享 crate。** 二者不依赖 daemon；daemon、CLI、uninstall 脚本共用同一 journal/CAS 与 launch 语义，避免“daemon 停止时 restore 不可用”。
- **`qioqio-app` 只依赖 `qioqio-core` + `qioqio-contract`。** token/端口解析函数放在 core（`resolve_runtime_state_dirs`/`read_control_token`/`resolve_control_port`），app 与 daemon 共用同一实现，不再各自解析路径。

---

## 4. 目标 crate 依赖图

### 4.1 crate 职责

| crate | 职责 | 不含 |
|---|---|---|
| `qioqio-contract`（新） | canonical serde 类型、PortsConfig、错误 envelope、CONTRACT_VERSION、路径/端口校验的纯函数 | I/O、进程、网络 |
| `qioqio-core` | 路径解析、config.json 读写/迁移、atomic 0600 写、日志/脱敏、默认资源、共享错误 | 监听、系统代理写 |
| `qioqio-platform`（新） | macOS SystemConfiguration 快照/写（networksetup 子进程）、Keychain、process identity（sysctl/libproc）、launchd/CA 辅助 | 策略决策、HTTP 协议、launch 会话编排 |
| `qioqio-policy`（新） | AppIdentity/stableKey、EndpointRegistry、OrderedRuleStore、Bypass、ProviderRegistry、ModelSelection、唯一 PolicyEvaluator/dry-run | 套接字、TLS |
| `qioqio-net`（新） | UpstreamManager（http CONNECT/socks5/direct）、健康探测/后台快照、DNS 策略 | 代理入口、gateway 协议 |
| `qioqio-recovery`（新） | Recovery Journal v1/v2、generation/lease、CAS、recover_journal、watchdog 决策核心；被 daemon 与 CLI 共用 | Control API、UI |
| `qioqio-launch`（新） | Launch 会话、端口池、session secret、env 注入、attach/detached spawn、孤儿回收；被 daemon 与 CLI 共用 | Control API、策略决策 |
| `qioqio-proxy`（新） | HTTP frontend、SOCKS5 frontend、MITM TLS（rustls）、内部 token 门禁、头清洗、relay | 策略存储、Control API、gateway 服务 |
| `qioqio-gateway`（既有，扩展） | HTTP/1.1 + SSE + WS 服务、三协议 codec、usage、metadata store、上游转发、test-only heuristic | 系统代理、进程发现、TLS 入口 |
| `qioqio-capture`（既有，重写） | LLM metadata、Discovery/Unknown、可选 Redirector/WireGuard 适配（feature-gated） | TLS MITM、Gateway 服务 |
| `qioqio-daemon`（新） | Supervisor、Recovery/Watchdog 接线、Control API、SSE/事件、Requests/Usage、Settings、Ingress、Onboarding、Launch API；组合 recovery/launch | UI、打包脚本 |
| `qioqio-cli`（既有，扩展） | `qioqio` 子命令、控制面 client、shim、migration、doctor；daemon 停止时本地执行 attach/restore/recover/snapshot/ca | daemon HTTP server 库 |
| `qioqio-app`（既有，保持） | Tauri 壳、窗口/关闭行为、token 注入/刷新、CSP | daemon/gateway/capture 依赖 |

### 4.2 依赖图（无环）

```text
qioqio-contract
   ▲
qioqio-core
   ▲          ▲
   │          │
qioqio-platform   qioqio-policy
   ▲          ▲        ▲
   │          │        │
qioqio-capture     qioqio-net
   ▲               ▲
   └──────┬────────┘
          │
   qioqio-recovery   qioqio-launch
          ▲               ▲
          └──────┬────────┘
                 │
        qioqio-proxy     qioqio-gateway
                 ▲        ▲
                 └───┬────┘
                     │
               qioqio-daemon
                     ▲ (HTTP only)
               qioqio-cli

qioqio-app ──► qioqio-core, qioqio-contract   （只此两条）
```

具体边（箭头 = depends on）：

```text
qioqio-contract  -> serde, serde_json, thiserror
qioqio-core      -> qioqio-contract, serde, serde_json, thiserror, tracing
qioqio-platform  -> qioqio-core, qioqio-contract, system-configuration,
                    security-framework?, rustix/fs2, libc-free wrappers
qioqio-policy    -> qioqio-core, qioqio-contract
qioqio-net       -> qioqio-core, qioqio-contract, tokio, reqwest/rustls
qioqio-recovery  -> qioqio-contract, qioqio-core, qioqio-platform
qioqio-launch    -> qioqio-contract, qioqio-core, qioqio-platform
qioqio-proxy     -> qioqio-contract, qioqio-core, qioqio-policy, qioqio-net,
                    tokio, rustls, tokio-rustls, rcgen
qioqio-gateway   -> qioqio-contract, qioqio-core, qioqio-policy,
                    tokio, hyper/axum, tokio-tungstenite, reqwest
qioqio-capture   -> qioqio-contract, qioqio-core, qioqio-platform
qioqio-daemon    -> qioqio-{contract,core,platform,policy,net,proxy,gateway,
                            capture,recovery,launch}
qioqio-cli       -> qioqio-{contract,core,platform,recovery,launch,net},
                    reqwest/ureq
qioqio-app       -> qioqio-core, qioqio-contract, tauri, serde, serde_json
```

规则：

1. `qioqio-contract` **零内部依赖**；任何其他 crate 都可以依赖它，它不依赖任何人。
2. `qioqio-app` **不得**依赖 platform/policy/proxy/gateway/capture/daemon；Tauri 只做壳与 token 注入。
3. `qioqio-cli` **不得**依赖 daemon 的 HTTP server 库；但允许依赖 platform/recovery/launch/net，以便 daemon 停止时执行 attach-stdio、snapshot、restore、recover、doctor、ca。
4. `qioqio-gateway`/`qioqio-proxy` 不得互相依赖；daemon 负责组合。
5. `qioqio-recovery`/`qioqio-launch` 不得依赖 daemon；daemon、CLI、uninstall 脚本共用它们，保证 journal/CAS 与 launch 语义只有一份。
6. 任何新增边必须更新本节与 `.github`/CI 的 `cargo tree` 断言（Stage 9.0 建）。

### 4.3 工具链与 MSRV

- workspace 当前 `edition = "2024"`、无 `rust-version`（`Cargo.toml:9-10`）。Stage 9.0 添加 `rust-version = "1.93"`（与实测工具链一致），并加 CI `cargo +1.93 check`（或 `rust-toolchain.toml` 锁定）。
- **不升级全局工具链**是 Stage 9 的边界。若未来要用 mitmproxy_rs main（MSRV 1.95），单独决策并记录。
- `unsafe_code = "forbid"` 保持不变；平台层只调用安全封装 crate 或子进程。

---

## 5. 运行时与协议设计

### 5.1 端口与配置

- 唯一默认值来自 `00-port-map.md:5-16`，在 `qioqio-contract::ports::PortsConfig` 中只写一份；`qioqio-app`/UI 不复制默认值（UI 的 `DEFAULT_PORTS` 仅展示兜底，契约测试对拍）。
- 校验规则（`PortsConfig::validate`）：
  - 五服务端口 1024–65535、互不相等、不落 launchPool；
  - upstream ∈ {`auto`,`none`,`http://host:port`} 且端口不等于 frontend/mitm/socks/gateway/control；
  - socks disabled 时允许端口字段存在但不监听；
  - launchPool `[low,high]` 且 low<=high，长度固定 2；
  - 绑定 host 恒 `127.0.0.1`，不提供配置项。
- 其余运行时选项（不放进 PortsConfig）：
  - `systemProxy.serviceMode: "active" | "all"`（默认 `active`；对应 Python `--service-mode`，`orchestrator.py:154-156/619`）。快照始终取全部服务，接管范围由该值决定；`all` 包含非 active 服务，必须逐服务记录 applied。
  - `toolMode`/`delay` 仅用于 mock gateway/测试二进制，产品路径默认 `toolMode=off`、`delay=0`；不得从产品 config.json 暴露为可写项。
  - `startupProbe: bool`（默认 true）与 `--no-startup-probe`；见 §5.3.2。
- upstream 解析（只在 supervisor 发生，`qioqio-net` 永远只接收显式值）：
  - `none` → 直连（空字符串）；
  - 显式 `http://host:port` → 原样（去尾斜杠）；
  - `auto` → 读取系统代理 effective：HTTP 启用且 host/port 有效 → `http://host:port`；若 host 是 loopback 且 port ∈ {frontend,mitm,socks,gateway,control} → 拒绝 `proxy_loop`；PAC/WPAD 活跃 → 拒绝并要求显式 upstream；无代理 → 直连；
  - `auto`/`system` 不得传进 `qioqio-net::upstream`；frontend/socks 启动参数必须是解析后的显式值或空。
- 配置读取分两种：
  - `load_config_readonly()`：GET/诊断使用；损坏时返回 `Err(ConfigInvalid)`，不隔离、不写回；
  - `load_config_migrating()`：只在 daemon 启动/显式 `qioqio migrate --apply` 使用；损坏隔离为 `config.json.corrupt-<epoch>`，原字节保留。
- 原子写：同目录 tempfile → `OpenOptionsExt::mode(0o600)` 创建 → write → `fsync` → `rename` → `fsync(dir)`。settings/journal/rules/providers/sessions 全部走同一 helper。

### 5.2 Daemon 生命周期

```text
qioqio-daemon serve [--takeover] [--service-mode active|all] [--no-startup-probe]
qioqio-daemon start|stop|restart|status|doctor
```

`serve` 默认 services-only，绝不自动 takeover；`--takeover` 是显式请求，且服务就绪后才执行事务。

启动顺序（必须在 `_started=true` 之后才允许 takeover）：

1. 解析 config（只读校验）→ 端口冲突检测（含 launchPool 区间）；读取 `serviceMode`；
2. 获取 InstanceLock（flock；PID/start_time 仅审计）；
3. 生成/复用 control token（0600；见 §5.9）；
4. **NET-3 自恢复（先于 fresh snapshot/upstream 解析）**：若 journal 处于 applied/active/prepared-with-writes 且 owner 已死，按 §5.3 的 CAS 恢复上一次接管；成功则继续；检测到外部变更/恢复失败 → 进入 **control-only 降级模式**（只开 Control API，不开 gateway/mitm/frontend/socks，phase=`failed`/`external_change`，暴露诊断；进程保持存活以避免 launchd KeepAlive 重启循环）；
5. fresh snapshot → 解析 upstream（§5.1 的 auto 规则；proxy loop/PAC/WPAD 拒绝）；
6. 确保 CA 存在（缺失则本地生成，0600，不自动信任；见 §5.6）与内部 token；
7. 启动 gateway → mitm → frontend → socks（各自独立子进程，argv/startTime 写入 state；wait_port + 健康检查）；
8. 若 `--takeover`：执行 §5.3 事务（含 startup probe）；否则 phase=`services_only`；
9. 启动 watchdog（§5.4），写 state 文件；watchdog spawn 失败：
   - 若本次要 takeover → 事务回滚并失败；
   - 若 services_only → `watchdog=down` + 诊断，服务可继续（不得接管）；
10. 进入 Control API 服务。

停止顺序：

1. 标记 `stopping`（journal，若存在）、通知 watchdog 退出并等待（不得并发 restore）、停止接受新连接；
2. 若 journal 处于 applied/active：CAS 通过才 restore；外部变更 → `external_change`，不写代理；
3. 恢复后停止 frontend/mitm/socks/gateway（先恢复网络再停服务）；
4. restore 失败且系统代理仍指向本机：保留 frontend（及 SOCKS，若已接管）并如实报告 `systemProxy=failed/down`；
5. 释放锁/端口，写 state；进程以 0 退出（launchd `SuccessfulExit:false` 语义，见 §8.2 Stage 9.7）。

### 5.3 System Proxy 事务（journal / generation / lease / CAS）

#### 5.3.1 Journal v2

文件：`<runtime>/state/recovery.json`，0600，原子写 + fsync + 目录 fsync。

```jsonc
{
  "version": 2,
  "generation": 7,                       // 每次 takeover +1；所有更新带 expectedGeneration
  "phase": "prepared",                   // prepared|applied|active|stopping|restored|external_change|failed
  "createdAt": 0, "updatedAt": 0, "heartbeatAt": 0,
  "owner": { "pid": 1234, "startTime": 1710000000 },
  "watchdog": { "pid": 1235, "startTime": 1710000001, "generation": 7, "renewedAt": 0 },
  "expected": { "host": "127.0.0.1", "httpPort": 18080, "socksPort": 18083 },
  "selectedServices": ["Wi-Fi"],
  "stateFile": "<runtime>/state/daemon-state.json",
  "children": {                            // 与 state 文件同源；watchdog 重启/收养用
    "gateway": { "pid": 2001, "startTime": 1710000002, "argv": ["qioqio-gateway", "serve", "127.0.0.1:8787"], "owned": true },
    "mitm":    { "pid": 2002, "startTime": 1710000003, "argv": ["qioqio-proxy", "mitm", "127.0.0.1:18081"], "owned": true },
    "frontend":{ "pid": 2003, "startTime": 1710000004, "argv": ["qioqio-proxy", "frontend", "127.0.0.1:18080"], "owned": true },
    "socks":   { "pid": 2004, "startTime": 1710000005, "argv": ["qioqio-proxy", "socks5", "127.0.0.1:18083"], "owned": true }
  },
  "applyingService": null,               // 崩溃恢复关键：正在写的服务
  "appliedServices": ["Wi-Fi"],          // 已完整写完的服务
  "snapshot": { "capturedAt": 0, "active": {}, "services": [] },
  "appliedFingerprint": {                // apply 成功后立即写
    "effective": { "HTTPEnable": 1, "...": "..." },
    "services": { "Wi-Fi": { "HTTPEnable": 1, "ExceptionsList": ["..."] } }
  },
  "rollback": null,
  "upstream": "http://127.0.0.1:7890",
  "socksTakenOver": false,
  "socksPort": 0
}
```

#### 5.3.2 事务顺序（硬性）

```text
snapshot(fresh) 
  → validate PAC/WPAD/upstream/ports
  → journal.begin(generation + 1, phase=prepared)  [fsync file+dir]
  → for service in selected:
        journal.update(applyingService=service)     [fsync]
        networksetup HTTPS → HTTP → (SOCKS)
        journal.update(appliedServices += service, applyingService=null)
  → read current effective + per-service config
  → journal.update(phase=applied, appliedFingerprint=current)
  → verify_active()
  → if startup_probe: probe_end_to_end()   // 普通 HTTP 经 frontend；LLM 经 frontend→MITM→gateway，CA 校验 + mock marker
  → journal.update(phase=active, verifiedAt)
```

`probe_end_to_end` 对应 Python `orchestrator.py:667-669,980-1020`：普通请求走 frontend raw tunnel；LLM 请求带本地 CA 与测试 marker 走完整链。`--no-startup-probe` 只允许在受控测试/诊断场景使用；默认 true。探测失败视同 verify 失败：回滚并 `phase=failed`。

失败处理：

- 任一服务任一步失败：
  1. 立刻用 snapshot 恢复 `applyingService`（不管它是否已加入 `appliedServices`）；
  2. 逆序恢复 `appliedServices`；
  3. `phase=failed`，记录 `rollback.errors[]`；
  4. 若回滚也失败，保持 `phase=failed`+`applyingService`，不得宣称已恢复。
- 跨服务恢复：继续尝试所有服务，收集每个服务的错误；最后 `phase=failed` 并在 detail 列出失败服务；**不能遇到第一个错误就中止**。
- 空配置服务（snapshot service.config == {}）：
  - 只有在该服务出现在 `appliedServices`/`applyingService` 时才处理；
  - 恢复动作 = `-setwebproxystate off`、`-setsecurewebproxystate off`、`-setsocksfirewallproxystate off`、`-setautoproxystate off`、`-setproxyautodiscovery off`、`-setproxybypassdomains <svc> Empty`；
  - 绝不因为“config 为空”跳过。

#### 5.3.3 CAS 指纹

`AppStateFingerprint` 至少包含：

- effective：HTTPEnable/Proxy/Port、HTTPSEnable/Proxy/Port、SOCKSEnable/Proxy/Port、ProxyAutoConfigEnable/URLString、ProxyAutoDiscoveryEnable；
- 每个 `selectedServices` 的持久化 config：同样的 HTTP/HTTPS/SOCKS 键、PAC/WPAD 键、`ExceptionsList`（逐项、保序；顺序变化也视为外部变更，宁可让出所有权）；
- 规范化：`None`/`""`/`0` 在 enable=0 时等价，但 enable=1 时 host/port 必须精确。

`can_restore(journal, current, force) -> CasResult`：

```rust
enum CasResult {
    Terminal,                 // restored/external_change
    OwnerAlive,               // owner pid+startTime 存活且心跳新鲜
    NothingToRestore,         // prepared/stopping 且 !is_ours(expected) 且无 applyingService
    ExternalChange,           // 指纹不等，或用户把代理全部关闭
    Restore,                  // 指纹相等（或 prepared 且 applyingService/appliedServices 非空）
}
```

特殊规则：

- `phase=prepared` 且 `applyingService`/`appliedServices` 非空：说明已经写过部分服务，必须按 snapshot 恢复这些服务（不能像 Python 那样只看 `is_ours`）。
- `phase=prepared` 且没有任何服务写过且 `!is_ours`：`nothing_to_restore`。
- 用户把 HTTP/HTTPS/SOCKS 全部关闭：`ExternalChange`（Python 的 `external_change` 会返回 false，必须修）。
- `force` 只跳过“owner 存活”判断，不跳过指纹 CAS；`restore-backup` 的显式 confirm 才允许跳过 expected 守卫（并记录审计字段）。

#### 5.3.4 generation / lease

- 每次 takeover `generation += 1`；journal 更新 API 要求 `expected_generation`，文件锁（flock）+ 读改写，避免 owner/watchdog/CLI 并发丢更新。
- Watchdog 通过 CAS 获取 `watchdog` 租约：仅当无 watchdog、租约过期或同一 generation 的旧 watchdog 已死；每 2s 续约，TTL 8s。
- Watchdog 执行任何动作前重新读取 journal 并校验：
  - `generation` 未变；
  - `phase` 仍是需要动作的状态；
  - 自己仍持有租约。
- Owner stop 写 `phase=stopping` 并保留 generation；watchdog 看到 stopping 后等待 owner 完成（最多 10s），不得并发 restore。owner 在 stopping 期间死亡时，watchdog 等租约/心跳过期后接管。
- Owner 心跳由 supervisor 的维护任务每 2s 更新 `heartbeatAt`；`owner_alive = pid_alive && start_time_match && heartbeat < 10s`。

#### 5.3.5 系统代理后端

- **读**：优先安全封装的 SystemConfiguration crate（Stage 9.5 先做 compile/read spike）；若 per-service 读取不可用，保留 `scproxy` Swift helper 作为 fallback，但必须：
  - 编译产物放 `<runtime>/bin/scproxy`，0600/0700 目录；
  - 调用前校验文件存在、可执行、SHA-256 与构建记录一致；
  - 读端点绝不触发编译。
- **写**：`networksetup` 子进程，20s 超时，`LC_ALL=C`，参数数组（无 shell），记录 argv 时脱敏。
- **测试**：`SystemProxyBackend` trait + FakeBackend；故障注入覆盖：第 N 个服务失败、单服务第 2 步失败、空 config、SOCKS 外部修改、ExceptionsList 修改、全部关闭、restore 中途失败、并发 update。

#### 5.3.6 Journal v1 → v2 迁移

Python 归档写 `version: 1`（`recovery.py:116-132`；字段 `ownerPid/ownerStartTime/expectedPort/listenHost/mitmPort/gatewayPort/controlPort/socksTakenOver/socksPort/upstream/selectedServices/snapshot`）。Rust 必须能读旧 journal，不能假定用户升级时没有 active 接管：

- 读入 `version: 1` 时映射为 v2：
  - `owner = {pid: ownerPid, startTime: ownerStartedAt ?? 0}`；`generation = 0`；
  - `expected = {host: listenHost ?? "127.0.0.1", httpPort: expectedPort, socksPort: socksTakenOver ? socksPort : null}`；
  - `snapshot`/`selectedServices`/`upstream`/`socksTakenOver` 原样保留；
  - `appliedServices`：phase ∈ {applied, active} → `selectedServices`；phase=prepared 且 `is_ours(expectedPort)` → `selectedServices`（无法知道写到哪一步，按全部可能已写处理）；否则 `[]`；
  - `appliedFingerprint` 缺失：**不允许**走普通 CAS；按 `phase + is_ours` 的保守分支恢复（见下），并在恢复后写 `legacyUpgradedAt`、`generation=1`。
- 保守恢复规则：
  - applied/active 且 current 是我们 → 用 snapshot 恢复 `selectedServices`（含 SOCKS，若 `socksTakenOver`）；
  - applied/active 且检测到外部变更 → `external_change`，不写；
  - prepared 且 `is_ours` → 恢复 `selectedServices`（可能只写了一部分，恢复全部是幂等回滚）；
  - prepared 且 `!is_ours` → `nothing_to_restore`。
- `qioqio migrate --apply` 与 `qioqio doctor` 必须报告“发现 v1 journal”，并在 `recover` 前先升级；uninstall 的 Rust CLI 路径同样走该迁移。
- 测试：v1 fixture（prepared/applied/external 三种）→ 升级 → recover 结果正确；v1 文件升级后仍是 0600。

### 5.4 Watchdog

- 形态：独立子进程 `qioqio-daemon watchdog --owner-pid --owner-start-time --journal <path> --state-file <path> --frontend-port --mitm-port --gateway-port --socks-port --upstream`；由 supervisor 在服务启动后 spawn：**takeover 场景必须成功启动**（否则回滚），services_only 场景允许 `watchdog=down` 但必须显示诊断。这是 Python 缺失的关键接线。
- 组件模型：gateway/mitm/frontend/socks 都是**独立 OS 子进程**（与 Python 一致），argv/startTime 记录在 state 文件与 journal.children（§5.3.1）；watchdog 从 `--state-file` 读取 argv，才能重启/收养。若改为同进程 tokio task，watchdog 无法单独重启，本设计不允许。
- 周期 2s，动作顺序：
  1. journal 不存在/终态 → 退出；
  2. 租约 CAS 失败 → 退出（另一个 watchdog 在管）；
  3. `phase=stopping` → 等待 owner 完成；超时且 owner 死亡 → 进入恢复；
  4. owner 死亡（pid+startTime+心跳）→ 恢复 + 清理 recorded children（每个子进程校验 pid+startTime/argv）；
  5. 外部变更 → `external_change` + 退出，绝不写代理；
  6. frontend 不健康 → 按记录 argv 重启，预算 2 次；耗尽 → 恢复；
  7. gateway 不健康 → 重启 gateway，不碰代理；
  8. **mitm 不健康 → 重启 mitm，不碰代理**；预算 2 次，耗尽 → `runtime_status.mitm=down` + 诊断（LLM 502，但普通流量继续）；
  9. socks 不健康（若接管）→ 按同一预算重启；耗尽 → 恢复；
  10. upstream 连续 3 次失败 → 恢复用户原代理（不切 direct）。
- 所有重启/清理写回 state 文件；owner stop 要能收养并终止 watchdog 重启出来的新 pid。
- watchdog 自身的生命周期：
  - supervisor 维护 watchdog 心跳/pid；watchdog 非预期退出时按预算（如 3 次/10 分钟）重新 spawn，并写 `watchdog_respawned` 诊断；
  - takeover 时 watchdog spawn 失败 → 事务回滚并失败（不允许“已接管但无 watchdog”）；
  - services_only 时 spawn 失败 → 服务继续但 `watchdog=down`，UI 如实显示。
- 测试：注入时钟、fake backend、真实子进程 SIGKILL；断言 journal phase、restore 次数、mitm 重启、子进程归属、watchdog respawn。不得依赖固定 sleep（参考 Python stage7 watcher 的计时不稳定教训）。

### 5.5 Health / RuntimeStatus

- `/api/health`（匿名）：`{status:"ok"|"degraded", service:"qioqio-daemon", pid, checked_at, contractVersion, summary}`；`summary` 只含缓存的分项状态（gateway/frontend/socks/mitm/systemProxy/upstream/internet/watchdog/phase），**不含** argv、journal、文件路径、网络探测明细；响应时间目标 <50ms。
- 后台 `HealthMonitor`：每 10–15s 执行 direct/upstream/internet 探测（timeout 2–5s），写入 `HealthSnapshot{checkedAt, components, stale}`；API 只读缓存。
- `/api/status`：canonical 字段 + legacy `state/children/health/network/journal`（sanitized）+ `upstreamUrl`；`systemProxy` 必须如实反映 failed/down（Python 在 restore 失败时显示 disabled 的缺陷要修）。
- `/api/daemon/health`：RuntimeStatus + 实时端口冲突 + 配置状态；可触发一次探测但需 token + 限流。
- 三类网络状态分离：direct_reachable / upstream_reachable / internet_reachable；4xx/407 不当作健康证据；上游半坏（TCP 通但 HTTP 失败）必须 degraded。

### 5.6 TLS / 证书 / HTTP2 / MITM

- **TLS 终止**：`qioqio-proxy::mitm` 使用 `rustls` + `tokio-rustls`。
  - CA 生命周期：daemon 启动时调用 `ensure_ca()`（缺失则本地生成，私钥 0600，目录 0700；对应 Python `orchestrator.py:384-400,539-540` 的首次 `_ensure_ca()`）；另提供显式 `qioqio ca init`。**生成不等于信任**：只有 `qioqio ca trust` 且用户确认后才进 Keychain/系统信任。
  - 叶证书：按 SNI 动态签发/缓存（LRU 上限），SAN 精确匹配；CA 缺失且生成失败时 MITM 启动失败而非静默降级。
  - 上游：`reqwest`/`hyper` + `rustls`，**永不关闭证书校验**（禁止 `danger_accept_invalid_certs`）；代理测试必须有自签上游必须失败的 tripwire。
- **ALPN/HTTP2**：
  - Stage 9.4 只实现 `http/1.1`。MITM 前必须先读取 ClientHello 的 SNI/ALPN（`tokio-rustls` 的 `Acceptor`/ClientHello）：
    - ALPN 含 `http/1.1` 或客户端未声明 ALPN → 进入 MITM（服务端只选 `http/1.1`）；
    - ALPN 只含 `h2`/其它且不含 `http/1.1` → **在 CONNECT 层直接 raw tunnel passthrough**（记录 `http2_not_supported`），不得进入 MITM；
  - 因为 rustls 的 ALPN 无交集会在握手阶段以 `no_application_protocol` 终止，**握手后无法再返回 HTTP 502**；所以“passthrough 或 502”必须在 ClientHello 预判阶段决定。MITM 已选定但后续 TLS/HTTP 失败才返回 502。
  - HTTP/2 支持推迟到 Stage 9.6+ 的独立任务：服务端 h2（h2 crate）+ 上游 h2；需要协议测试与 SSE over h2 验证。
  - 所有“未支持”路径必须显式：`http2_not_supported` 诊断/事件，绝不返回空 200。
- **MITM 入口安全**：
  - CONNECT 与明文 absolute-form **都**校验 `X-Agent-Router-Token`（常量时间）；
  - 明文入口也要解析 `X-Agent-Router-App`（或统一身份头），不能只依赖 CONNECT 缓存；
  - 任何转发（gateway 或 passthrough）前统一去掉 `x-agent-router-*`、`X-Mock-*`（客户端伪造）、`Proxy-Authorization`、客户端身份头；再按需要注入内部头；
  - 头清洗函数只有一份，proxy 与 gateway 共用测试 fixture。
- **TLS 证书 UI/CLI**：`qioqio ca init|status|trust|untrust`；`init` 只生成，`trust`/`untrust` 必须交互确认（`--yes` 也只作用于显式路径）；Keychain 操作失败返回 `authorization_required`。

### 5.7 SSE / WebSocket

- **SSE**（`GET /api/events`）：
  - 响应头：`Content-Type: text/event-stream`、`Cache-Control: no-store`、`X-QioQio-Contract: 1`、精确 `Access-Control-Allow-Origin`（loopback/tauri origin，不用 `*`）、`Vary: Origin`；
  - 帧：`event: runtime`、`id: evt-<n>`、`data: <JSON>`、15s `: ping`；
  - `?types=` 过滤；`Last-Event-ID` 回放；OPTIONS 允许 `Authorization, Content-Type, Last-Event-ID`；
  - 事件 ring 有界；daemon 重启后 id 从 1 开始，客户端不能依赖跨重启连续；
  - 帧 data 也过 secret scrubber。
- **WebSocket**：
  - 用 `tokio-tungstenite`（首选）或严格自实现；所有客户端帧必须 mask；控制帧 FIN 且 ≤125；文本 UTF-8；无 permessage-deflate；超限 1009、违规 1002；
  - 终态唯一：completed / incomplete / failed；客户端断开=incomplete（记录 1006），上游错误=failed；日志/统计与终态一致；
  - 队列/消息大小/空闲超时上限；
  - 每个 response 的 `response.create` 串行/pending 有界；interrupt 只对匹配 response_id 生效。

### 5.8 Launch / Discovery / Process identity

- **进程身份**：`(pid, p_starttime)`；通过 `sysctl(KERN_PROC_PID)`/libproc 获取；读不到 = `unverified`，绝不 match。禁止解析 `ps lstart`。
- **Launch**：
  - 池分配：顺序 bind 探测 + 全局锁（跨进程 flock）避免 TOCTOU；池满回退 ephemeral 必须 `portSource=ephemeral` + 事件；禁用回退时 409；
  - session secret：随机 32B，0600，目录 0700；secret 不进 registry/argv/日志；
  - env：HTTP(S)_PROXY 大小写、NO_PROXY 保留用户项并追加 loopback、ALL_PROXY 默认不注入、CA 变量只增不减；
  - **attach-stdio 必须由 CLI 进程本地执行**（`cli.py:401-425` 注释：daemon-side launch 会脱离 TTY）。`qioqio-launch` 提供两种入口：daemon 的 `POST /api/launch` 只做 detached；CLI `qioqio launch --attach-stdio` 直接用 `qioqio-launch` spawn 并 `exec`-wait，信号/退出码透传；
  - detached：`start_new_session`，停止只杀自己进程组；attach：继承 stdio、留在前台进程组；
  - spawn 失败 guard：terminate frontend、删除 session 目录/secret、释放端口、写 `session.failed`。
- **Discovery**：
  - applicationId = `app-` + sha1(stableKey)[:16]；
  - stableKey 优先级：`launch:`（launch session）> `exec:<script_path>`（解释器脚本，必须在 signing/bundle 之前，`policy.py:132-151`）> `signing:` > `bundle:` > `exec:` > `pid:`（仅诊断）；
  - Unknown 保留；`network_extension` 最多 best_effort；
  - running 只由 `(pid,startTime)` 证明；多实例用 pids 列表；
  - JSONL 0600、轮转/上限；sidecar 跨进程 flock；
  - `GET /api/discovery` 不在请求路径对每个 app 发 `ps`；用批处理/短 TTL 缓存。

### 5.9 Control API 与契约裁决

以下为**最终裁决**；Stage 9.6 同步更新 `00-api-contract.md`/`00-port-map.md` 与 UI 类型：

| 争议点 | 裁决 | 理由 |
|---|---|---|
| `/api/health` 的 summary | 保留 `summary` 字段，但为缓存的分项摘要，不含 argv/journal/探测明细 | UI `LegacyHealth.summary` 必填（`schema.ts:482-489`）；修复匿名泄露与 6.95s 延迟 |
| `/api/status` 的 `upstream` | canonical 对象用 `upstream`，legacy 字符串用 `upstreamUrl` | 与已交付 UI 一致（`schema.ts:34-45`）；文档记为显式破坏性变更 |
| `GET /api/ingress` / `PATCH` | GET `{ingress:[...]}`；PATCH 裸 `IngressState[]` | 与已交付 UI 一致（`client.ts:222-226`）；文档同步 |
| `PATCH /api/ingress/system_proxy` | 不能只存 intent：enabled=true 且服务未启动 → 409 `services_not_running`；已启动则执行 takeover 事务；enabled=false 且 phase=applied/active → **就地 restore（不停止 daemon 服务）**，phase→services_only | UI 开关实调该端点（`useQio.ts:778,791`；`control.py:1066-1080`）；Python 的 restore_proxy 会停服务，Rust 改为就地恢复 |
| `POST /api/shutdown` | 202 后异步执行 graceful stop（先 restore 再停子进程），进程最终 exit 0 | `control.py:1485-1489,2154-2158`；launchd `SuccessfulExit:false` 依赖 0 退出 |
| `GET /api/proxy/current` / `backup` | current 只读；helper 未建 → 503 `helper_not_built`（读端点不触发编译）；backup 无 journal → 404，否则返回快照 + phase/path | `control.py:700-706,1737-1766`；UI 已调用（`client.ts:237-241`） |
| `POST /api/providers/{id}/test` | metadata-only：只探测 baseUrl，不读取/发送 Provider Key；返回 `{ok, checkedAt, latencyMs?, error?}` | `control.py:1408-1432`；UI 已调用（`client.ts:367`） |
| `GET /api/recovery` / `GET /api/policy` | 保留：recovery 返回 journal+events；policy 返回 evaluator 输入快照 | UI/CLI 诊断依赖；不得 404 |
| 本地 CLI 路径 | `snapshot`/`restore`/`recover`/`doctor`/`ca init|trust`/`launch --attach-stdio` 在 daemon 停止时可用 | Python `cli.py:161-183,215-220,401-425,562-588`；uninstall 依赖该路径（§8.2 Stage 9.7） |
| `GET /api/agents/unknown` / `GET /api/diagnostics/events` | 裸数组 + `X-QioQio-Contract: 1` 头 | UI 已按数组消费；在 contract 中登记为明确例外（不是遗漏） |
| 非法 PATCH /api/config | 400 `invalid_config`；端口冲突/需重启 409 | 与实现一致；更新 `00-port-map.md:51` 的 409 表述 |
| `POST /api/endpoints` / `POST /api/bypass` | Stage 9.6 实现（不再 404） | 契约与 UI client 都已声明 |
| `PATCH/DELETE /api/bypass/{id}` | 实现；bypass 使用持久化稳定 id（uuid/内容哈希+存储 id），不再 409 not_implemented | 契约 §3.6；UI 未来单条编辑 |
| `POST /api/proxy/retake` | 仅在 phase=external_change 且服务存活时允许；否则 409 `services_not_running` | Python `restore_proxy()` 会停掉服务，之后的 retake 必失败（`orchestrator.py:776-778`） |
| `POST /api/onboarding/backup` | 仅 services_only/无 journal；active → 409 `backup_requires_services_only` | 防止覆盖用户原代理备份 |
| `POST /api/launch` allowlist | fail-closed：缺省 `security.launchAllowlist` = `["codex","claude"]`；显式 `[]` = deny-all；显式列表按 realpath 精确匹配；名字条目先经 PATH 解析，禁止 basename 放行；不命中 403 `launch_not_allowed` | 修复 `control.py:1509-1515`，保留 `config.py:29-31,269-279` 与 KNOWN-LIMITATIONS §4 的 fail-closed |
| `PUT /api/models` | 全量校验（含 sessions map）后原子写；失败不落盘 | 修复 `control.py:1195-1199` |
| `GET /api/config` | 只读；损坏返回 503 `config_invalid` + detail | 修复 `config.py:317-340` 的读副作用 |
| 控制 token | 安装级持久 token，0600；daemon 重启复用；显式 rotate 才更换 | 修复 WebView 在 daemon 重启后 401；`app/src-tauri/src/lib.rs:142-155` 只注入一次 |
| CORS | 只精确回显 loopback/tauri Origin；OPTIONS 允许 `Authorization, Content-Type, Last-Event-ID`；SSE 也带 ACAO | 修复 `control.py:542,813-818` |
| 限流 | 匿名 health 独立桶（如 120/min）；认证请求 240/min；两者不共享 | 修复本地进程刷 health 让 UI 429 |
| Body | mutation ≤1 MiB；Control API 要求 `application/json`；chunked 拒绝（400/411） | 避免无长度/超大 body |
| Host/Origin/CSRF | 保持现状：loopback Host+端口匹配、精确 Origin、跨站无 token 拒绝 | 已验证的安全门不得放宽 |
| 单条 Agent 增删 | 仍无契约端点；UI 如实提示后端不支持 | 不在 Stage 9 发明新 API |

---

## 6. mitmproxy_rs 复用判断与编译 spike

### 6.1 Spike 环境与命令（全部实际执行）

- 工作目录：`/tmp/qioqio-mitmproxy-spike/spike`（仓库外，新建空目录；不修改仓库 `Cargo.toml`）。
- 工具链：`rustc 1.93.1` / `cargo 1.93.1`。
- 网络：本机系统代理 `127.0.0.1:7890` 可用；GitHub 直连不稳定，spike 通过 `https_proxy=http://127.0.0.1:7890` 访问（仅构建环境，不是产品依赖）。
- 最小 crate：

```toml
[package]
name = "spike"
version = "0.1.0"
edition = "2024"

[dependencies]
mitmproxy = { git = "https://github.com/mitmproxy/mitmproxy_rs", rev = "2a69ee21ff760e5c551ef5bd6ec42d78c57ccb77" }
```

### 6.2 候选 1：上游 main HEAD（2a69ee2…）

```text
$ cargo check
error: rustc 1.93.1 is not supported by the following packages:
  mitmproxy@0.13.0-dev requires rustc 1.95
  sysinfo@0.39.6 requires rustc 1.95
Either upgrade rustc or select compatible dependency versions with
`cargo update <name>@<current-ver> --precise <compatible-ver>`
...
exit=101
```

上游 `Cargo.toml`（raw at 2a69ee2）确认：

```text
edition = "2024"
rust-version = "1.95"  # MSRV
```

结论：**main HEAD 与本机 1.93.1 不兼容**；不升级/不切换全局工具链。

### 6.3 候选 2：最近 MSRV ≤1.93 的 tag（v0.12.10）

`git ls-remote --tags` 结果中逐个读取根 `Cargo.toml`：

| tag | rev | rust-version |
|---|---|---|
| v0.12.16 | 029c0b3… | 1.95 |
| v0.12.15 | a1ce1d9… | 1.95 |
| v0.12.14 | d0f8ec6… | 1.95 |
| v0.12.13 | 26555df… | 1.95 |
| v0.12.12 | 2842a74… | 1.95 |
| v0.12.11 | 40f1dfb… | 1.95 |
| **v0.12.10** | **07dae2c9e6609eb9840b2355450139bdeef0360a** | **1.88** |
| v0.12.0 | 2351318… | 1.85 |
| v0.11.5 | 875c617… | 1.80 |

选择 **v0.12.10**（最近的 MSRV 兼容版本）继续：

```text
$ # Cargo.toml: rev = "07dae2c9e6609eb9840b2355450139bdeef0360a"
$ cargo check
...
error[E0277]/[E0308] ... 6 errors
error: could not compile `mitmproxy` (lib) due to 6 previous errors
exit=101
```

原因不是 MSRV，而是 cargo 解析出的 `internet-packet 0.2.4` 与 `smoltcp 0.12` API 不匹配；上游自己的 `Cargo.lock`（v0.12.10）锁定的是：

```text
internet-packet 0.2.3
smoltcp 0.12.0
hickory-resolver 0.25.2
sysinfo 0.36.1
boringtun 0.6.0 (git rev 2f3c85f5c4a601018c10b464b1ca890d9504bf6e)
```

复现上游 lock：

```text
$ cargo update -p internet-packet --precise 0.2.3
Downgrading internet-packet v0.2.4 -> v0.2.3
Removing smoltcp v0.13.1
exit=0

$ cargo check
error[E0308]: mismatched types
  --> .../packet_sources/wireguard.rs:77:17
   | tunnel,  expected `Tunn`, found `Result<Tunn, &str>`
error: could not compile `mitmproxy` (lib) due to 1 previous error
exit=101
```

上游 `Cargo.toml` 的 `[patch.crates-io]` 明确把 boringtun 指到 git rev（v0.12.10 第 77 行）：

```toml
[patch.crates-io]
boringtun = { git = 'https://github.com/cloudflare/boringtun', rev = '2f3c85f5c4a601018c10b464b1ca890d9504bf6e' }
```

在 spike 中复现同一 patch（这是复现上游 lockfile，不是伪造/降低 rust-version）：

```text
$ cargo update -p boringtun
exit=0

$ cargo check
    Checking boringtun v0.6.0 (https://github.com/cloudflare/boringtun?rev=2f3c85f5...#2f3c85f5)
    Checking mitmproxy v0.12.10 (https://github.com/mitmproxy/mitmproxy_rs?rev=07dae2c9...#07dae2c9)
    Checking spike v0.1.0
    Finished `dev` profile [unoptimized + debuginfo] target(s) in 4.96s
exit=0
```

依赖体积与能力（同一 spike）：

```text
$ cargo tree -p mitmproxy --prefix none | sort -u | wc -l
233
$ grep -iE "rustls|native-tls|openssl|hyper|h2|tungstenite" Cargo.lock
（无匹配）
```

源码检查（cargo git checkout）：

```text
src/lib.rs 导出：certificates, dns, intercept_conf, ipc, messages,
                  network, packet_sources, processes, shutdown
src/packet_sources/macos.rs:
  Command::new("/Applications/Mitmproxy Redirector.app/Contents/MacOS/Mitmproxy Redirector")
  .arg(listener_addr) ...
```

`mitmproxy-rs/Cargo.toml` 是独立的 pyo3 扩展（`pyo3 = { version = "0.25", features = ["abi3", "abi3-py312"] }`），不是纯 Rust 服务库。

### 6.4 复用判断

**mitmproxy_rs 不是 TLS MITM 引擎。** 它提供的是：

- macOS Redirector.app 的拉起与 packet source IPC；
- WireGuard packet source、smoltcp 网络栈、DNS、进程列表；
- macOS 证书 `add_cert`/`remove_cert` 辅助；
- UDP/TUN 等数据源。

它**没有** HTTP/1.1 代理、TLS 证书签发/终止、SSE/WS 协议栈。把 QioQio 的 TLS MITM 建立在它之上会误判工作量。

因此最终决定：

1. **Stage 9 核心（daemon/proxy/gateway/control）不引入 mitmproxy_rs。** 默认依赖图保持轻量；TLS MITM 用 rustls/tokio-rustls 自建。
2. **Redirector/WireGuard 作为可选捕获适配器**：`qioqio-capture` 增加非默认 feature `redirector`，依赖固定 **git rev** `07dae2c9e6609eb9840b2355450139bdeef0360a`（**不能写 `mitmproxy = "0.12.10"`**：crates.io 上该名字只有 `0.0.1` 占位，`cargo search mitmproxy` 实测输出 `mitmproxy = "0.0.1"  # This crate is reserved for the mitmproxy project.`），并复现上游 `[patch.crates-io] boringtun` rev `2f3c85f5c4a601018c10b464b1ca890d9504bf6e` 与 `internet-packet 0.2.3` 锁定。只有显式启用该 feature 才编译；CI 的默认门禁不启用。
3. 适配器必须做 **版本/签名/授权检查**：
   - `/Applications/Mitmproxy Redirector.app` 存在；
   - bundle id / codesign TeamIdentifier `S8XHQB96PW`（不重签、不复制、不冒领）；
   - system extension 已授权；未授权 → `authorization_required`；
   - 未安装/版本不符 → `redirector_unavailable`。
4. 任何失败都**不得**静默切回“系统代理接管”或直连；返回明确诊断，UI 如实显示。
5. `toolchainCompatible` 的事实口径：**main HEAD = false；所选 v0.12.10（含上游 lock pins）= true**。Stage 9 的选择是“不使用默认运行时依赖”，所以 main 的 MSRV 不阻塞迁移。

---

## 7. 风险清单

按危险程度排序；每条给出触发条件、影响与缓解/验收。

### R1（严重）恢复与系统代理事务：错误的实现会导致用户断网或代理永久指向已死端口

- 触发：直接平移 Python 的 `restore()`/`apply_takeover()`，或 watchdog 仍未接线。
- 影响：空配置服务残留本机代理（`system_proxy.py:484-491`）；单服务半写（`system_proxy.py:361-367`）；SOCKS 外部修改被覆盖（`system_proxy.py:565-573`）；ExceptionsList 未恢复却报成功（`system_proxy.py:575-603`）；takeover 启动顺序导致默认入口不可用（`orchestrator.py:568-570/599-600`）。
- 缓解：§5.3 的 journal v2 + generation/lease + 全量指纹 CAS + 逐服务回滚 + 空配置显式关闭；watchdog 独立进程（§5.4）；故障注入矩阵必须先于任何真实接管。
- 验收：FakeBackend 覆盖 8 类失败；真实 takeover 仍为人工 NOT TESTED。

### R2（严重）TLS/证书：自签 CA、客户端信任与上游校验

- 触发：用 rustls 自建 MITM 时错误地关闭上游校验、CA 私钥 0644、证书缓存无上限、CA 自动信任。
- 影响：中间人风险、客户端证书错误、用户不信任、私钥泄露。
- 缓解：CA 私钥 0600、证书目录 0700；上游 `rustls` 默认校验，tripwire 测试；`ensure_ca()` 首次生成但**不自动信任**，信任只经显式 `qioqio ca trust`（人工确认）；不打包 CA 私钥（verify-bundle 红线）；叶证书按 SNI 缓存 LRU；证书生成失败时 MITM 拒绝启动（fail-closed）。

### R3（高）HTTP/2 与 ALPN：真实 Agent 可能协商 h2

- 触发：Codex/Claude 的 reqwest/undici 默认 offer `h2`；TLS MITM 只声明 `http/1.1` 时可能被客户端拒绝或行为未知。
- 影响：LLM 路径失败、被误判为 MITM 故障、流量 passthrough。
- 缓解：Stage 9.4 明确只支持 HTTP/1.1；MITM 前读取 ClientHello：ALPN 不含 `http/1.1`（尤其只含 h2）→ CONNECT 层 raw tunnel + `http2_not_supported` 诊断，不进入 MITM；含 `http/1.1` 或无 ALPN → MITM 只选 h1。Stage 9.6 单独实现 h2（服务端+上游）并补协议测试；在真实 Codex/Claude 验收前不得宣称 h2 可用。
- 验收：本地 TLS 客户端分别以 h1/h2 offer 测试；真实 Agent 为人工 NOT TESTED。

### R4（高）SSE/WS 语义与隐私：WebView 不可用、头泄漏、终态错误

- 触发：SSE 缺 ACAO/Last-Event-ID（`control.py:813-818/542`）；明文 HTTP passthrough 转发 `x-agent-router-token`/session secret（`frontend.py:727-732` + `addons/llm_interceptor.py:63-78/944`）；WS 断开/上游失败记 completed（`websocket.py:145-147`；`ws_responses.py:422-427/673-692`）。
- 影响：Tauri 内 SSE 被 CORS 拒绝；内部 token 泄漏给上游；请求记录与统计失真。
- 缓解：SSE 头/OPTIONS/契约头一次性补齐；统一头清洗函数在 proxy/gateway 两处共用；WS 终态机 + 断连/错误测试；`RequestStore` 有界；tunnel 行不得含 None 键。
- 验收：raw SSE 客户端 + WebView（人工）；WS 客户端断连/上游失败/未 mask 控制帧测试。

### R5（高）Control API 安全与契约漂移

- 触发：token 每次 serve 重生成（`control.py:1811-1818/2100`）而 Tauri 只注入一次（`app/src-tauri/src/lib.rs:142-155`）；GET /api/config 写盘；health 匿名泄露 summary；allowlist basename 放行；`/api/models` 先写后炸。
- 影响：UI 401/不可用；本地任意进程读取 journal/argv；任意目录同名可执行文件被 launch；配置损坏。
- 缓解：持久 token + Tauri 定时刷新/命令；读端点只读；health 轻量；allowlist 保留 fail-closed 默认并精确 realpath；models 先校验后写；契约测试覆盖形状/状态码。
- 验收：`tests/test_control_security.py` 语义平移 + 新 token 刷新测试 + `tsc` 契约对拍。

### R6（中高）工具链与依赖体积：mitmproxy_rs MSRV 与 233 包依赖

- 触发：直接 `mitmproxy = { git = main }`；或把 feature-gated 适配器设成默认 feature。
- 影响：`cargo check` 直接 MSRV 失败（exit 101）；构建时间/产物显著增大；引入 WireGuard/BPF/objc 依赖与审计面。
- 缓解：核心不引入；v0.12.10 + 上游 lock pins 仅用于 optional feature；workspace 声明 `rust-version = "1.93"`；CI 禁止 `--all-features` 作为发布门禁（或单独 job 记录）；升级工具链需单独决策。
- 验收：默认 `cargo tree` 不含 mitmproxy；optional job 能通过或明确记录 `redirector_unavailable`。

### R7（中）打包/证据：旧脚本与旧 PASS 不能复用

- 触发：继续使用 `packaging/*` 指向 `macos-agent-router-mvp`（`install-daemon.sh:21` 等）；引用 `FINAL-ACCEPTANCE.md:23` 的旧命令（实测 rc=4）；`build-app.sh:75-78` 找不到产物。
- 影响：安装出不可启动的 launchd、错误签名标签、验收假 PASS。
- 缓解：Stage 9.7 全部重写；所有门禁在当前工作树重跑；旧报告只作行为参考；`verify-bundle.sh` 增加“无 Python/无 CA 私钥/签名 identity 与 BUILD-INFO 一致”检查。

### R8（中）并发与身份：PID 复用、journal 丢更新、launch registry

- 触发：`ps lstart` 解析失败/本地化；journal update 无锁；launch registry 跨进程；stop 用裸 pid。
- 影响：watchdog 永不恢复、误杀无关进程、会话丢失。
- 缓解：`(pid,start_time)` 身份；flock + generation CAS；launch registry 跨进程锁；所有 kill 前验证 argv/startTime。

---

## 8. Stage 9.0–9.7 实施计划与验收映射

### 8.1 总表

| 阶段 | 目标 | 新/改 crate | 关键交付 | 验收门（命令） |
|---|---|---|---|---|
| 9.0 | 契约/配置/门禁底座 | `qioqio-contract`（新）、`qioqio-core` | api.rs/ports.rs/error/version；只读/迁移两种配置加载；atomic 0600；路径解析共享；TS↔Rust fixtures；修 clippy/fmt | `cargo fmt --check`、`cargo clippy -D warnings`、`cargo test --workspace`、fixture 对拍 |
| 9.1 | 策略纯逻辑 | `qioqio-policy`（新） | evaluator/rules/bypass/endpoints/providers/model selection；完整冻结；last-good；稳定 id；dry-run | `cargo test -p qioqio-policy`；Python 语义用例平移对照 |
| 9.2 | 入口与上游 | `qioqio-net`、`qioqio-proxy` | HTTP frontend、SOCKS5、upstream manager、防环/超时/连接上限、fail-closed | `cargo test -p qioqio-net -p qioqio-proxy`；fake origin 集成测试 |
| 9.3 | Gateway 协议 | `qioqio-gateway` | HTTP/1.1+SSE+WS 服务、三协议 codec、usage、真实上游转发、store、错误语义 | `cargo test -p qioqio-gateway`；golden SSE/WS；chunked/终态测试 |
| 9.4 | MITM/Launch/Capture | `qioqio-proxy::mitm`、`qioqio-platform::process`、`qioqio-launch`、`qioqio-capture` | rustls MITM、CA `ensure_ca/init`、ClientHello ALPN 预判、token 门禁双路径、头清洗、launch secret/env/孤儿、discovery | `cargo test -p qioqio-proxy -p qioqio-platform -p qioqio-launch -p qioqio-capture`；TLS/ALPN/头清洗/spawn 失败测试 |
| 9.5 | Daemon/Recovery/System Proxy | `qioqio-recovery`、`qioqio-daemon::supervisor`、`qioqio-platform::system_proxy` | journal v2 + v1 迁移、generation/lease、CAS、watchdog（含 mitm/respawn）、NET-3 自恢复、takeover/restore/conflict、startup probe、RuntimeStatus | `cargo test -p qioqio-recovery -p qioqio-daemon -p qioqio-platform`；FakeBackend 故障矩阵；无真实写 |
| 9.6 | Control API/事件/UI | `qioqio-daemon::{control,events,requests,settings,views}`、`qioqio-cli`、`qioqio-app` | 契约全端点（含 shutdown/proxy current/backup/provider test/recovery/policy）、PATCH ingress 真实生效、SSE、token 刷新、CLI 本地路径、CSP、超时修复 | contract sweep、SSE e2e、`tsc --noEmit`、`vite build`、bridge refresh 测试 |
| 9.7 | 产品化 | `packaging/`、`qioqio-cli`、`qioqio-app` | build/install/uninstall/migrate/shim/launchd 重写；KeepAlive/exit 0；shim fail-closed；stale runtime 检测；verify；完整门禁；人工验收清单 | `build-app.sh`、`verify-bundle.sh`、`plutil`、`bash -n`、全量 `cargo test/clippy/fmt` |

### 8.2 各阶段详细交付与退出标准

#### Stage 9.0 — 契约、配置与工程门禁

交付：

- `crates/qioqio-contract/src/{lib.rs,api.rs,ports.rs,error.rs,version.rs}`：
  - `CONTRACT_VERSION=1`、`CONTRACT_HEADER="X-QioQio-Contract"`；
  - `RuntimeStatus`、`IngressState/Mode`、`Agent`、`Rule/RuleMatch/RuleAction`、`Endpoint`、`BypassRule`、`Provider`、`Model`、`RequestLog`、`DiagnosticEvent`、`RecoveryEvent`、`RuntimeEvent`、`PolicyDecision/TraceStep`、`LaunchSession`、`PortsConfig`；
  - `ErrorBody{error, detail?, contractVersion}`；
  - serde 命名与 UI `schema.ts` 完全一致（camelCase，枚举 kebab/underscore 按现有 TS）。
- `qioqio-core`：
  - `paths`：App Support/runtime/config 路径；唯一 `runtime_state_dirs()`；删除 `macos-agent-router-mvp` 兜底；
  - `config`：`load_config_readonly` / `load_config_migrating`；
  - `atomic`：`write_private_json`/`read_json`（0600、fsync file+dir）；
  - `migration`：v0→v1、未知顶层字段保留、损坏隔离。
- 默认资源：endpoints/policy/models 用 `include_str!`，避免运行时依赖仓库 `config/`。
- 清理陈旧运行时引用：删除 `app/src-tauri/src/lib.rs:115-123` 的 `macos-agent-router-mvp/.runtime` 开发兜底，改为只认 App Support/`AGENT_ROUTER_RUNTIME`；`qioqio doctor` 对检测到的旧 `.runtime*` 只报告、不自动删除（用户数据需显式 `--purge-runtime`）。
- 门禁：修 3 处 clippy collapsible_if + `cargo fmt`；CI/脚本加 `cargo fmt --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace`。
- 契约 fixture：`crates/qioqio-contract/tests/fixtures/*.json` + `app/src/lib/api/contract-fixtures.test.ts`（或脚本）双向断言。

退出标准：

```text
cargo fmt --all -- --check                          # rc=0
cargo clippy --workspace --all-targets -- -D warnings  # rc=0
cargo test --workspace                              # all green
```

#### Stage 9.1 — Policy / Endpoints / Rules / Providers / Model

交付：

- `qioqio-policy::identity`：stableKey 优先级（launch > exec:<script_path> > signing > bundle > exec > pid）、脚本隔离、`(pid,startTime)` 校验入口、`applicationId`。
- `qioqio-policy::endpoints`：last-good 快照 + `load_error`；显式 `endpoints:[]` 禁用；pre-TLS/request 两阶段语义；route disabled 的裁决；内置数据与 config 单一来源。
- `qioqio-policy::rules`：有序规则、default 最后、重复/保留 id 拒绝、reorder 全序、原子持久化、`hits24h` 诚实 0。
- `qioqio-policy::bypass`：global/endpoint/app；稳定 id；app bypass 能力门；非 launch 入口降级 passthrough + trace。
- `qioqio-policy::providers`：CRUD、keyStored only、协议兼容校验、fallback 四态、reason 正确。
- `qioqio-policy::model_selection`：选择优先级、allowed_models、sessions 强类型、provider 亲和；与 canonical route 的关系明确（规则优先；无模型时才用）。
- `qioqio-policy::evaluator`：唯一决策器；输入快照包含 rules+bypass+endpoints+providers+model selection（或文档明确缩水并给 trace 标记）；`dry_run` 两阶段；trace。
- 迁移 Python 语义测试：`test_policy_evaluator.py`、`test_endpoints_policy.py`、`test_providers.py`、`test_model_selection.py`、`test_adapter_capabilities.py`、`test_rules_api.py` 的断言逐条平移。

退出标准：

```text
cargo test -p qioqio-policy
# 同一输入下 pre_tls/request/dry-run 三方一致；重复 reorder/保留 id 返回错误而非污染文件
```

#### Stage 9.2 — Net + HTTP/SOCKS frontends

交付：

- `qioqio-net::upstream`：http CONNECT（Basic）、socks5/socks5h、direct；只接受已解析的显式值/空（`auto/system` 由 supervisor 解析，net 层拒绝）；15s；域名 preserve_domain；CONNECT 残余字节处理；错误映射。
- `qioqio-net::health`：tcp/http 探针；三类状态；缓存与 stale；不阻塞 API。
- `qioqio-proxy::frontend`：loopback-only；CONNECT authority 校验；reserved ports；raw tunnel；gateway 决策→MITM；502 fail-closed；连接 ID；头注入；慢连接/连接数上限。
- `qioqio-proxy::socks5`：RFC1928；no-auth loopback；CONNECT IPv4/IPv6/domain；BIND/UDP 0x07；未知 ATYP 0x08；2 字节方法响应；MITM 链；域名透传；防环。
- 测试：复用 Python `test_frontend_proxy.py` / `test_socks5_frontend.py` 的 fake origin/dummy clash/dummy socks5 语义（Rust 重写为进程内 fake）。

退出标准：

```text
cargo test -p qioqio-net -p qioqio-proxy
# 所有入口只 bind 127.0.0.1；死上游 502；未知目标透传；loop 目标拒绝
```

#### Stage 9.3 — Gateway 协议与真实转发

交付：

- `qioqio-gateway::server`：hyper/axum 127.0.0.1:8787；`/health`、`/stats`；三协议路径；keep/route；body 上限；chunked/CL；未知路径 404。
- `qioqio-gateway::protocols`：Anthropic Messages、OpenAI Chat、OpenAI Responses 的 JSON/SSE schema；usage 解析；tool call；`X-Mock-*` 仅测试/显式 header；响应头 ASCII 截断。
- `qioqio-gateway::ws`：RFC6455；Responses 状态机；interrupt；warmup；上游 SSE→WS；终态唯一。
- `qioqio-gateway::store`：ALLOWED_KEYS；轮转；错误统计。
- `qioqio-gateway::routing`：test-only heuristic；默认关闭；`toolMode`/`delay` 只存在于测试 binary，产品 config 不暴露。
- 真实上游转发：`reqwest` + rustls；keep 不改写；route 改写；fallback 只在转发前；不重放已提交请求。

退出标准：

```text
cargo test -p qioqio-gateway
# 三协议 golden；SSE 序列；WS 握手/断开/失败；chunked；stats 错误计数
```

#### Stage 9.4 — MITM / Launch / Capture

交付：

- `qioqio-proxy::mitm`：rustls 服务端；`ensure_ca`/`qioqio ca init`；叶证书；ClientHello ALPN 预判（只含 h2 → CONNECT 层 passthrough）；SNI 路由；token 门禁（CONNECT+明文）；身份头解析；统一头清洗；SSE/WS 透传；fail-closed。
- `qioqio-platform::process`：sysctl start time、proc_pidpath、lsof、codesign/bundle、descendants、verify_process 四态。
- `qioqio-launch`：端口池/锁、secret、env、attach/detached、停止、孤儿回收、spawn 失败 guard；CLI attach 与 daemon detached 共用同一实现。
- `qioqio-capture::llm`：metadata 提取（不含 text Debug）；`discovery`：JSONL/sidecar、Unknown、running、并发锁。
- 可选 `redirector` feature：mitmproxy **git rev `07dae2c…`**（非 crates.io）+ 上游 pins；版本/签名/授权检查；诊断。

退出标准：

```text
cargo test -p qioqio-proxy -p qioqio-platform -p qioqio-launch -p qioqio-capture
# TLS 上游自签必须失败；只 offer h2 的客户端走 raw tunnel；passthrough 无内部头；spawn 失败无泄漏；PID reuse 不误杀
```

#### Stage 9.5 — Daemon / Recovery / System Proxy

交付：

- `qioqio-daemon::supervisor`：启动/停止顺序（含 NET-3 restore-before-snapshot、upstream auto 解析、CA ensure、watchdog spawn 失败处理）、端口检测、InstanceLock、`serviceMode`、RuntimeStatus、doctor。
- `qioqio-recovery`：Journal v2 + v1→v2 迁移、generation/lease、CAS、recover_journal；`qioqio-daemon::recovery` 负责 watchdog 进程与 supervisor 接线（含 mitm 健康/重启、watchdog respawn）。
- `qioqio-platform::system_proxy`：Snapshot 两级、apply/restore/verify/matches/diff、空配置恢复、逐服务回滚、SOCKS/Exceptions 指纹。
- Control API 的 takeover/restore/conflict 先以内部函数交付（HTTP 在 9.6）。
- 事务后 `startup_probe`（默认 true，`--no-startup-probe` 可关）与回滚；takeover 失败恢复原代理。
- 测试：FakeBackend 故障注入矩阵（见 §5.3.5）；v1 journal fixture；watchdog 真实 SIGKILL；无任何真实 networksetup 调用。

退出标准：

```text
cargo test -p qioqio-recovery -p qioqio-daemon -p qioqio-platform
# takeover 必须在服务启动后；NET-3 自恢复先于 auto 解析；watchdog 进程存在且可重启 mitm；
# restore 覆盖空配置；SOCKS/Exceptions 外部修改拒绝写回；v1 journal 可恢复
```

#### Stage 9.6 — Control API / Events / CLI / UI

交付：

- `qioqio-daemon::control`：§5.9 全部端点（含 POST /api/shutdown 先 restore、GET /api/proxy/current|backup、POST /api/providers/{id}/test、GET /api/recovery|policy）；token/Host/Origin/CSRF/rate/body；CORS；SSE；contractVersion/头；错误形状；legacy 键。
- `PATCH /api/ingress/system_proxy` 真实执行 takeover/就地 restore（不只是 intent）；`network_extension` 409。
- `qioqio-daemon::{events,requests,settings,views}`：ring/replay、有界 store、usage、diagnostics、settings、ingress、catalog、onboarding、gateway probe。
- `qioqio-cli`：17+ 子命令、token、JSON、退出码；daemon 启动参数 `--service-mode active|all`、`--no-startup-probe`，测试专用 `--tool-mode`/`--delay`；控制面不可达时的本地路径：attach-stdio、snapshot、restore、recover、doctor、ca init/trust（共用 recovery/platform/launch，不得用死端口启动）。
- UI：`client.ts` 超时修复；`bridge.ts` token 刷新（Tauri Rust 线程定时 eval 或 command）；CSP 收紧；契约形状更新；`schema.ts` 与 `api.rs` 对拍。
- 契约测试：TS↔Rust fixture、contract sweep、SSE raw client、WebView 人工。

退出标准：

```text
cargo test -p qioqio-daemon -p qioqio-cli
cd app && pnpm exec tsc --noEmit && pnpm build
# contract sweep 全过；SSE Last-Event-ID/CORS；token 刷新；PATCH ingress 真实生效；UI 无假数据
```

#### Stage 9.7 — 产品化与最终验收

交付：

- `packaging/*` 重写：
  - `build-app.sh` 用 `cargo metadata` 的 target dir；debug/release 显式；`APPLE_SIGNING_IDENTITY`；entitlements 接入 tauri.conf/build；
  - `install-daemon.sh`/plist 指向 Rust 二进制（`qioqio-daemon serve --no-takeover`），Rust runtime 路径；配置迁移；plist 保留 `KeepAlive={SuccessfulExit:false}` + `RunAtLoad`，daemon 优雅 SIGTERM 以 0 退出（UI/qioqio stop 后不被 launchd 复活）；
  - `uninstall-daemon.sh` 用 Rust CLI/journal 恢复代理（daemon 停止时也走 `qioqio restore/recover` 本地路径）；
  - `install-cli-shim.sh`/shim 指向捆绑 runtime；agent name 校验；shim 烘焙 `--attach-stdio --from-shim --on-unavailable fail`（`shim.py:139-146`），`--on-unavailable direct` 仅显式传参；
  - `migrate-config.sh` 调 Rust migration；v1 journal 报告/升级；
  - `verify-bundle.sh` 增加签名一致性/无 Python/无秘密检查；
  - stale-runtime 检测：脚本只报告 `macos-agent-router-mvp/.runtime*`，不自动删除（用户 CA/日志可能在里面）。
- 完整门禁：`cargo fmt`、`clippy -D warnings`、`cargo test --workspace`、UI `tsc`/build、脚本 `bash -n`/`plutil -lint`/dry-run。
- 人工验收清单（不得自动执行）：真实 takeover/restore/SOCKS、外部变更三选项、真实 reboot、真实 Keychain、证书信任/撤销、launchd 安装、真实 Codex/Claude、签名/公证。
- 文档：`KNOWN-LIMITATIONS` 更新 Rust 状态；`FINAL-ACCEPTANCE` 重写为 Rust 命令；`RELEASE-CHECKLIST` 更新。

退出标准：

```text
cargo fmt --all -- --check && cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cd app && pnpm exec tsc --noEmit && pnpm build
bash -n packaging/*.sh
plutil -lint packaging/entitlements/*.plist packaging/launchd/*.template
packaging/build-app.sh --debug   # 在人工确认后
```

### 8.3 验收映射（Rust gate ↔ Python oracle ↔ 阶段报告）

| Stage | Rust 验收 | Python 语义 oracle（archive） | 对应历史阶段 | 仍为人工/NOT TESTED |
|---|---|---|---|---|
| 9.0 | contract/core tests；fixture 对拍；fmt/clippy | `tests/test_daemon_config.py`（config/ports/0600/迁移） | stage-1 §2.1 | 真实 App Support 写入 |
| 9.1 | policy tests；dry-run 三方一致 | `test_policy_evaluator.py`、`test_endpoints_policy.py`、`test_providers.py`、`test_model_selection.py`、`test_adapter_capabilities.py`、`test_rules_api.py` | stage-4、stage-6 | 真实 Provider/Keychain |
| 9.2 | net/proxy tests；fake origin | `test_frontend_proxy.py`、`test_socks5_frontend.py`、`test_session_entry.py`（入口部分） | stage-2、stage-5 | 真实 Clash、真实 SOCKS 流量 |
| 9.3 | gateway tests；golden SSE/WS | `test_gateway.py`、`test_websocket.py`、`test_protocols.py`、`test_gateway_keep_usage.py`、`test_routing.py`、`test_llm.py` | stage-4 | 真实 Codex WS/Claude SSE、真实上游 usage |
| 9.4 | mitm/platform/launch/capture tests | `test_session_entry.py`、`test_launch.py`、`test_launch_api.py`、`test_discovery.py`、`test_discovery_identity.py`、`test_process_info.py`、`test_tls_boundary.py` | stage-2/3/6 | 真实 Agent、真实 TTY、真实 CA 信任 |
| 9.5 | recovery/daemon/system proxy tests | `test_daemon_lifecycle.py`、`test_daemon_recovery.py`、`test_recovery.py`、`test_system_proxy.py`、`test_system_proxy_product.py`、`test_proxy_conflict_api.py` | stage-1、stage-5、stage-8 | 真实 takeover/restore/reboot |
| 9.6 | control/events/CLI/UI tests | `test_control.py`、`test_control_security.py`、`test_stage7_events.py`、`test_launch_api.py`、`test_migration_cli.py`、`test_shim.py` | stage-1/3/7 | WebView 实机、真实 daemon 长跑 |
| 9.7 | packaging dry-run + full gates | `docs/evidence/` 仅历史对照（17/18/21 与 HEAD 冲突） | stage-8 | 签名/公证/真实安装/真实 reboot |

**重要**：Python 测试是行为参考，不是必须逐字节复刻。凡本文件 §1.3 列出的缺陷，Rust 测试必须断言“修复后的行为”，并在差异表中记录。

---

## 9. 不得在 Stage 9 自动执行的事项（NOT TESTED / BLOCKED）

以下操作即使实现完成，也只允许人工在受控机器执行；自动化测试只使用 fake/隔离目录：

1. 真实系统代理 takeover → verify → active → restore（含 SOCKS、外部变更三选项、restore-backup）。
2. 真实网络服务删除/重命名后的恢复。
3. 真实 macOS Keychain 写入/读取/删除（`security` CLI 对用户钥匙串）。
4. CA 生成后的系统信任/撤销（`qioqio ca trust/untrust`）。
5. launchd 安装、SIGKILL 后拉起、`KeepAlive={SuccessfulExit:false}` 下优雅停止不被复活、真实 reboot 恢复。
6. 真实 Codex/Claude 的 HTTP/SSE/WS、真实 Provider Key、真实上游 usage。
7. Tauri WebView 内对真实 daemon 的连通/SSE/CSP 行为。
8. Developer ID 签名、Hardened Runtime、公证、DMG（当前环境无证书，BLOCKED）。
9. Mitmproxy Redirector.app 的安装/系统扩展审批（第三方签名，不重签）。
10. Network Extension / Local Capture 的真实扩展接入（当前无扩展）。

这些项的验收步骤沿用 `KNOWN-LIMITATIONS.md` §2/§9 与 `USER-MANUAL.md`，但命令需替换为 Rust CLI/daemon 的等价物；旧 Python 命令在归档目录下才可能执行，且不得作为当前产品 PASS。

---

## 10. 实施顺序与协作边界

1. **先 9.0，禁止并行改公共类型。** 所有 crate 的 API 先用 `qioqio-contract` 定稿；否则 frontend/gateway/control 会各自长出重复类型。
2. **9.1/9.2/9.3 可并行**，前提是 9.0 的 contract/core 已合入；9.2 依赖 9.1 的 policy 接口（可先用 trait/fake）。
3. **9.4 必须等 9.1–9.3 的接口稳定**；MITM 只在 protocol/gateway 已可测试后接入。
4. **9.5 必须等 9.4 的 launch/process 与 9.2 的入口可启动**；系统代理事务是最高风险，最后写。
5. **9.6 只做薄适配**；所有业务逻辑已在 9.1–9.5，Control API 不得新增第二决策器。
6. **9.7 只改打包/文档/门禁**；不在产品化阶段改协议语义。

每个阶段的提交信息必须包含：阶段号、crate、验收命令、退出码、NOT TESTED 清单。没有真实命令输出的 PASS 一律视为未验收。

---

## 附录 A — 本次会话实际执行的验证命令

| 命令 | 结果 |
|---|---|
| `rustc --version && cargo --version` | 1.93.1 / 1.93.1 |
| `cargo check --workspace --all-targets` | rc=0 |
| `cargo test --workspace`（复核轮复跑） | rc=0；10 个 test binary 均为 `test result: ok`（合计 12 passed） |
| `cargo clippy --workspace --all-targets -- -D warnings`（复核轮复跑） | rc=101（3 处 collapsible_if） |
| `cargo fmt --all -- --check`（复核轮复跑） | rc=1 |
| `cargo search mitmproxy --limit 5` | `mitmproxy = "0.0.1"  # This crate is reserved for the mitmproxy project.` |
| `/tmp/qioqio-mitmproxy-spike/spike`：main rev `cargo check` | exit=101（MSRV 1.95） |
| 同上：v0.12.10 初始 `cargo check` | exit=101（6 个 E0277/E0308） |
| 同上：`cargo update -p internet-packet --precise 0.2.3` | exit=0 |
| 同上：再次 `cargo check` | exit=101（1 个 E0308 boringtun） |
| 同上：加 `[patch.crates-io] boringtun` + `cargo update -p boringtun` | exit=0 |
| 同上：最终 `cargo check` | **exit=0, Finished dev profile** |
| 同上：`cargo tree -p mitmproxy \| sort -u \| wc -l` | 233 |
| `cd macos-agent-router-mvp && .venv/bin/python -m pytest tests/test_migration_cli.py ...` | rc=4（路径失效） |
| 静态核对：orchestrator/control/system_proxy/recovery/stage7/frontend/addon/launch/process_info/client.ts/build-app.sh | 与 §1.3 引用一致 |

## 附录 B — 迁移完成定义（Definition of Done）

- [ ] 默认 `cargo tree` 不含 mitmproxy；所有 crate 在 1.93.1 下可编译。
- [ ] `cargo fmt --check`、`cargo clippy -D warnings`、`cargo test --workspace` 全绿。
- [ ] TS↔Rust canonical 类型逐字段对拍通过；契约漂移全部裁决并更新文档。
- [ ] 五个入口（frontend/mitm/gateway/control/socks）只 bind 127.0.0.1；端口来自 config。
- [ ] 系统代理事务的故障注入矩阵全绿；watchdog 真实存在且可恢复；空配置/SOCKS/Exceptions 有回归测试。
- [ ] 所有日志/事件通过元数据白名单；无 prompt/Authorization/Key/Cookie/secret。
- [ ] Control API 安全门与 token 刷新测试通过；SSE 在 raw client 与 WebView（人工）可用。
- [ ] 打包脚本 dry-run 全绿；真实签名/公证/安装/Keychain/系统代理仍为人工验收项。
- [ ] 旧归档 PASS 不再作为当前 PASS；`FINAL-ACCEPTANCE`/`KNOWN-LIMITATIONS`/`RELEASE-CHECKLIST` 已按 Rust 现状重写。
