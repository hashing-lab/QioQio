# SYSTEM-PROXY-VALIDATION-REPORT

macOS LLM Router — System Proxy 接管、Clash 共存与故障恢复验证

- 测试日期：2026-11-20
- 机器：macOS 15.6 (24G84), Apple Silicon arm64, SIP enabled
- 代码：`router/` + 现有 `addons/llm_interceptor.py` + `gateway/`
- 外部环境：FlClash 运行中；系统 HTTP/HTTPS/SOCKS 原为
  `127.0.0.1:7890`；默认 IPv4 服务为 Wi-Fi / en0
- 所有测试使用隔离配置与 dummy key；未读取或复制真实 OAuth/API Key

---

## 1. 结论

**PASS。** 本 MVP 可以在 macOS 上接管 System Proxy：把 HTTP/HTTPS 指向本地
Frontend（默认 `127.0.0.1:18080`），Frontend 以显式 Clash
`127.0.0.1:7890` 为上游；已知 LLM Endpoint 进入 Gateway，未知 Endpoint
在 TLS 前直接原始隧道；Clash 配置未被修改。

实际执行的自动化验收：

```text
./scripts/test_router_system_proxy.sh --yes
PASS: takeover started
PASS: System Proxy points at the frontend (18080)
PASS: LLM through macOS system proxy was mocked
PASS: ordinary HTTPS through system proxy works
PASS: restore completed
PASS: original proxy snapshot verified
=== summary: PASS=6 FAIL=0 ===
```

同时验证了：

- Watchdog 在控制进程 SIGKILL 后约 3 秒恢复原始代理，并清理子进程；
- 控制进程 + Watchdog 同时被杀后，`router recover --force` 可从 journal
  恢复代理并重新检查网络；
- 用户/其他程序主动修改系统代理时，Router 标记 `external_change`，
  **不覆盖**用户的新配置；
- Gateway 崩溃时，普通 GitHub/npm HTTPS 仍可透传；
- 上游代理故障时，Watchdog 检测并回滚原始代理。

**但 System Proxy 不是对全部 Agent 都生效。** 实测 Python/urllib、
curl（显式指向 Frontend）和 CFNetwork 风格客户端会使用系统代理；Codex
原生 WebSocket connector 和 Claude Code（Node）在没有 `HTTPS_PROXY` 时
不经过系统代理。产品必须用 Console Launch 注入进程级代理环境，或继续
保留 Network Extension 路线。

---

## 2. macOS System Configuration 研究

### 2.1 使用的官方接口

实现位于：

- `tools/scproxy.swift`：只读快照 helper
- `router/system_proxy.py`：SystemProxyManager
- `router/recovery.py`：Recovery Journal / Watchdog

读取：

| API | 用途 |
|---|---|
| `SCDynamicStoreCreate` + `SCDynamicStoreCopyProxies` | 当前**生效**的代理字典；包含 `HTTP/HTTPS/SOCKS`、PAC、Auto Discovery、ExceptionsList、`__SCOPED__` per-interface 覆盖 |
| `SCPreferencesCreate` | 持久化网络配置 |
| `SCNetworkServiceCopyAll` | 所有网络服务 |
| `SCNetworkServiceGetName / GetServiceID / GetEnabled` | 服务身份/状态 |
| `SCNetworkServiceCopyProtocol(kSCNetworkProtocolTypeProxies)` | 每个服务的持久化代理协议 |
| `SCNetworkProtocolGetConfiguration` | 该服务的完整代理 dictionary（含 PAC URL、bypass list） |
| `SCNetworkServiceGetInterface` + `SCNetworkInterfaceGetBSDName` | 服务到 `en0/en5/...` 的映射 |

写入：

- 使用 Apple 的 `networksetup`（SystemConfiguration-backed 官方 CLI）
  修改指定服务的 HTTP/HTTPS/SOCKS/PAC/auto-discovery/bypass。
- 没有使用私有 API，没有 SIP 关闭，没有直接编辑
  `/Library/Preferences/SystemConfiguration/preferences.plist`。
- 当前用户无需 sudo 即可写入这些代理设置；已在非活动 Tailscale 服务上
  做过 set/restore 验证，再在 Wi-Fi 上完成真实 takeover。

### 2.2 三类配置的区分

1. **当前生效配置**：`SCDynamicStoreCopyProxies` / `scutil --proxy`。
   这是应用实际看到的 effective proxy；可能有 `__SCOPED__` 覆盖。
2. **各服务持久化配置**：`SCPreferences` + `SCNetworkService`，
   `networksetup -getwebproxy/-getsecurewebproxy/...` 可读。
3. **PAC / Auto Proxy Discovery**：`ProxyAutoConfigEnable`、
   `ProxyAutoConfigURLString`、`ProxyAutoDiscoveryEnable`；与 HTTP/HTTPS
   手动代理是不同字段。
4. **用户手动设置**：没有 API 标记“谁写的”；只能通过快照对比、代理值、
   写入时间和外部变更检测判断。
5. **其他代理软件（Clash）管理**：Clash 会批量写所有服务的
   HTTP/HTTPS/SOCKS/PAC；本 MVP 不修改 Clash 配置，只对当前活动服务
   做 takeover，并在检测到外部覆盖时让出所有权。

### 2.3 快照内容

`Snapshot` 包含：

```text
capturedAt
active:    SCDynamicStoreCopyProxies 的 effective dictionary
services[]:
  name, serviceId, device, enabled, protocolEnabled
  config: HTTPEnable/HTTPProxy/HTTPPort
          HTTPSEnable/HTTPSProxy/HTTPSPort
          SOCKSEnable/SOCKSProxy/SOCKSPort
          ProxyAutoConfigEnable/ProxyAutoConfigURLString
          ProxyAutoDiscoveryEnable
          ExceptionsList
```

证据：`docs/evidence/17-system-proxy-snapshot.txt`（完整 `scutil`、
`networksetup` 所有服务、Swift helper 汇总）。

---

## 3. 接管流程

实现：`router/orchestrator.py` + `router/system_proxy.py` +
`router/recovery.py`。

```text
1. 读取完整 Snapshot（active + 所有 per-service）
2. 计算显式 upstream = 当前 active HTTP proxy（默认 127.0.0.1:7890）
   - 若为 PAC/auto discovery 且未显式给 upstream：拒绝启动
   - 若 upstream 端口 == frontend/mitm 端口：拒绝（防循环）
3. 写 Recovery Journal（phase=prepared，fsync，0600）
4. 启动 Gateway（127.0.0.1:8787）
5. 启动 internal mitmproxy（127.0.0.1:18081，upstream 显式 Clash）
6. 启动 Frontend（127.0.0.1:18080）
7. 启动 Watchdog（owner = control PID）
8. 对当前活动网络服务写 HTTP/HTTPS = 127.0.0.1:18080
9. 校验 SCDynamicStore active HTTP/HTTPS == 18080
10. 启动探针：
    - 非 LLM HTTPS 经 Frontend → Clash
    - LLM /v1/chat/completions 经 Frontend → mitm → Gateway → mock marker
11. Journal phase=active，写 state/router.json
```

恢复：

```text
1. Journal phase=stopping
2. 停止 Watchdog（避免竞争）
3. 若 active proxy 仍是我们的 18080：按 Snapshot 恢复所有服务
   若已被外部修改：抛 ExternalProxyChange，不覆盖
4. 恢复后比较 effective snapshot
5. 检查 upstream reachable / internet reachable（不能只看“配置已恢复”）
6. 停止 frontend/mitm/gateway
7. Journal phase=restored
```

恢复失败时：如果系统代理仍指向 Frontend，**不杀掉 Frontend**，避免把用户
网络直接切断；保留现场供重试/诊断。

---

## 4. Local Proxy Frontend 设计

```text
App
 |
 | HTTP/HTTPS system proxy
 v
Frontend 127.0.0.1:18080
 |  CONNECT stage: app identity + global/app/endpoint-host bypass
 |  unknown endpoint or bypass -> raw CONNECT tunnel -> Clash/direct
 |  known LLM endpoint        -> CONNECT to internal mitm (private token)
 v
mitmproxy 127.0.0.1:18081
 |  TLS termination only for known endpoint hosts
 |  addon checks concrete path/method/WS + app policy
 |  supported -> local Gateway
 |  unsupported -> original HTTP/WS forwarding to Clash
 v
Gateway 127.0.0.1:8787
```

关键点：

- `allow_hosts` 在 internal mitm 上设为 `.*`，但 internal 端口只接受带
  `X-Agent-Router-Token` 的 Frontend CONNECT；随机本地进程直接连接会被
  403（`addons/llm_interceptor.py:http_connect`）。
- Frontend 只发送已知 Endpoint 到 internal mitm；未知 Endpoint 在 TLS
  前 raw tunnel，**不做全局 MITM**。
- 明文 HTTP 的 absolute-form URI 会归一化为 origin-form 后再匹配/转发。
- 系统代理只改当前活动服务（默认 Wi-Fi/en0）；其他服务保留原配置；
  restore 时按快照恢复所有服务。
- SOCKS 未接管：Snapshot 保留 SOCKS，但 Frontend 不提供 SOCKS 入口。
  使用 SOCKS 的应用会绕过本 Router；见限制。
- `Clash` 是显式 upstream，Frontend 不会通过系统代理自动寻找上游，
  因此不会产生代理循环。

---

## 5. Clash 共存矩阵

| 场景 | 结果 | 证据/说明 |
|---|---|---|
| A. 没有 Clash | **NOT TESTED（真实停止 Clash）** | 不能擅自退出用户的 FlClash；`--upstream none` 直连模式已单独测试（见下） |
| A'. `--upstream none` 直连 | **PASS** | 系统代理 18080；GitHub 200；LLM mock；恢复 7890 |
| B. Clash 运行、System Proxy 关闭 | **PASS** | 关闭 Wi-Fi HTTP/HTTPS/SOCKS 状态后 takeover，显式 upstream 7890；LLM mock；最终恢复原快照 7890 |
| C. Clash System Proxy 开启 | **PASS** | 自动化 6/6；upstream 7890；LLM mock；普通 HTTPS 200 |
| D. Clash TUN | **NOT TESTED（本路线）** | 机器存在 utun0–utun4，但 IPv4 默认路由仍是 en0；没有做受控 TUN 开关测试。此前 Network Extension 路线的 TUN 矩阵 PASS，不适用于本 System Proxy 路线 |
| Clash 覆盖系统代理 | **PASS（检测，不争夺）** | 模拟用户/Clash 改回 7890；Watchdog 写 `external_change` 并退出，系统代理保持 7890；Router 不覆盖 |
| Clash 退出/上游不可达 | **PASS（模拟上游）** | 受控 dummy upstream 进程被 kill；约 5 秒后 Watchdog 回滚原始代理；网络恢复 |
| 真实 FlClash 退出/重启 | **NOT TESTED** | 需要停止用户 Clash，未执行；提供了 `--upstream` 与 Watchdog 机制 |
| 代理循环 | **PASS（未观察到）** | frontend/mitm/upstream 端口冲突预检；显式 upstream；无系统代理自动发现 |

补充：B 测试后已恢复 Wi-Fi HTTP/HTTPS/SOCKS 为 7890，`scutil --proxy`
确认；最终网络 GitHub 200。

---

## 6. 健康检测与恢复

### 6.1 三种状态分开报告

`router/health.py:check_network` 返回：

- `direct_reachable`：不带代理的真实 HTTPS 请求；
- `upstream_reachable`：显式 Clash TCP/HTTP 探针；
- `internet_reachable`：direct 或 upstream 至少一个成功。

`proxy configuration restored` 与 `network reachable` 不混为一谈；
`recover_journal` 恢复后会重新 probe 并写入结果。

### 6.2 实测

| 测试 | 结果 | 证据 |
|---|---|---|
| 修改前完整快照 | **PASS** | `17-system-proxy-snapshot.txt` |
| Journal 在写代理前持久化 | **PASS** | `RecoveryJournal.begin` 先于 `apply_takeover`；`18-*` |
| Frontend 独立于 Gateway | **PASS** | Gateway SIGKILL 后 GitHub/npm 200；`21-*` |
| Gateway 崩溃普通流量透传 | **PASS** | 同上 |
| Watchdog 独立于控制进程 | **PASS** | control SIGKILL 后约 3s 恢复 7890，子进程清理 |
| 系统重启后检查未完成事务 | **PASS（模拟）** | control+watchdog SIGKILL，`recover --force` 恢复并 probe；真实重启未执行 |
| 用户手动修改代理不覆盖 | **PASS** | `external_change`，系统代理保持用户值 |
| 上游故障回滚 | **PASS（dummy upstream）** | `upstream_unreachable` → restored |
| 回滚后网络可用性 | **PASS** | recover JSON `upstreamReachable=true, internetReachable=true` |
| 自动修复失败时恢复原始设置 | **PASS（代码路径）** | restore 失败保留 frontend，不切断网络；未做真实磁盘/权限故障注入 |
| 系统重启真实场景 | **NOT TESTED** | 未重启机器；提供 `router recover`，可配 LaunchAgent |

### 6.3 外部修改保护

Watchdog 每 2 秒检查 effective HTTPS/HTTP 是否仍为
`127.0.0.1:18080`。若变成其他值：

```json
{"event":"external_change"}
journal: {"phase":"external_change",
          "reason":"system_proxy_changed_by_other_program"}
```

之后 Watchdog 退出，不写回；控制进程 stop 时也跳过 restore。用户的新配置
保留。

---

## 7. Agent 在纯 System Proxy 下的行为（重要）

| 客户端 | 是否使用 macOS System Proxy | 结果 |
|---|---|---|
| Python `urllib` / CFNetwork 风格 | **是** | `urllib.request.getproxies()` 返回 18080；LLM mock PASS |
| curl（`-x` 指向 Frontend） | 显式代理 | LLM mock / GitHub passthrough PASS |
| 未知 Python Agent（Console Launch 注入 env） | 是（进程 env） | Gateway + Launch Session PASS |
| Codex 0.171.0 原生 WebSocket | **否**（无 env 时） | WS 连接超时，5 次重试后 fallback HTTP；HTTP POST 经 System Proxy 被 mock |
| Claude Code 2.1.311（Node） | **否**（无 env 时） | 直连 Anthropic 返回 403；Frontend 无记录 |
| Codex + `HTTPS_PROXY=Frontend` | 显式 | 原生 WS 文本/工具/多轮 PASS |
| Claude + `HTTPS_PROXY=Frontend` | 显式 | HTTP/SSE + Bash 工具 PASS |

结论：

- **System Proxy 不是 CLI Agent 的通用入口。** Codex/Claude 这类 Rust/Node
  客户端默认不读取 macOS 系统代理。
- 产品若要求“不改 Agent 配置”，必须：
  1. Console Launch 注入 `HTTP(S)_PROXY`/CA 环境（本 MVP 已实现），或
  2. 保留 Network Extension Local Capture（已验证），或
  3. 对 Agent 做显式代理配置（非透明）。
- System Proxy 路线适合浏览器、CFNetwork、Python、系统组件和愿意读取系统
  代理的未知应用；Endpoint 识别仍然有效。

证据：`docs/evidence/23-system-proxy-agent-behavior.txt`。

---

## 8. 验收矩阵

| 验收项 | 预期 | 实际 |
|---|---|---|
| 接管 macOS System Proxy | PASS | **PASS**（自动化 6/6） |
| Clash 作为上游正常工作 | PASS | **PASS**（C；B；direct none） |
| 防止代理循环 | PASS | **PASS**（显式 upstream、端口冲突预检；未观察到循环） |
| Endpoint 白名单识别 | PASS | **PASS**（OpenAI/Anthropic/自定义） |
| 未知应用访问已知 LLM Endpoint | PASS | **PASS**（curl/Python） |
| 已知 Agent 访问普通网站 | PASS | **PASS（部分）**：Codex git helper → GitHub global bypass；Codex chatgpt models 未知 path passthrough；未观察 Codex 自身直接 GitHub 请求 |
| 未知 Endpoint 自动透传 | PASS | **PASS**（GitHub、/v1/models、未知 WS subprotocol） |
| Application Bypass | PASS | **PASS**（curl bypass_llm → 真实 401） |
| Endpoint Bypass | PASS | **PASS**（path bypass → 真实 401） |
| 未支持 HTTP 请求透传 | 尽力 PASS | **PASS**（未知 path/method、非 JSON body） |
| 未支持 WebSocket 透传 | 尽力 PASS | **PASS（子协议场景）**；任意未知二进制 WS 帧未单独测 |
| 普通 Proxy PID 反查 | 实测结论 | **PASS, best_effort**（lsof + libproc；PID 复用保护；短连接竞态存在） |
| Network Extension Audit Token | 实测结论 | **BLOCKED/PARTIAL**：现有路径是 NETransparentProxyProvider，不是 NEFilterDataProvider；只能拿到 PID/path，拿不到 `sourceAppAuditToken`/`sourceAppIdentifier` |
| Console Launch Session 关联 | PASS | **PASS**（独立端口 + Launch ID） |
| 子进程来源关联 | 实测结论 | **PASS（继承 env）**：parent root 94302，child 94306；专用端口使流量仍关联 Launch Session。若子进程丢弃 env/独立服务则边界失效 |
| 应用发现数据接口 | PASS | **PASS**（`GET /api/discovery`） |
| 控制台策略修改接口 | PASS | **PASS**（`PATCH /api/applications/<id>`） |
| Gateway 崩溃后普通网络透传 | PASS | **PASS** |
| Clash 崩溃检测 | PASS | **PASS（dummy upstream）**；真实 FlClash 未杀 |
| Watchdog 故障恢复 | PASS | **PASS** |
| 系统重启后恢复 | PASS | **PASS（模拟 stale journal）**；真实重启 NOT TESTED |
| 用户主动修改代理不被覆盖 | PASS | **PASS** |
| Codex WebSocket 回归 | PASS | **PASS（经 Frontend + env）**；纯 System Proxy WS **BLOCKED** |
| Claude Code 回归 | PASS | **PASS（经 Frontend + env）**；纯 System Proxy **BLOCKED** |

---

## 9. 限制与产品建议

1. **SOCKS 未接管**：Frontend 只有 HTTP/HTTPS 入口。系统代理的 SOCKS
   仍指向 Clash；偏好 SOCKS 的应用会绕过 Router。产品若要完整接管，需要
   实现 SOCKS5 frontend，但 SOCKS 在 CONNECT 阶段只能看到目标 host/port，
   Path 级 Endpoint 识别仍需 TLS MITM。
2. **PAC/auto discovery**：当前若 effective PAC/auto discovery 开启，
   takeover 直接拒绝（因为 effective route 不受 HTTP proxy 控制）。
   产品应提供解析 PAC 或要求用户关闭 PAC 的明确引导。
3. **系统代理非通用**：Codex/Claude 需要 env 或 Network Extension；不能
   宣称 System Proxy 能接管所有 Agent。
4. **外部程序争抢**：Clash 或其他工具写回代理时，本软件选择让出所有权，
   不反复争夺；代价是 Router 可能被绕过，需要控制台提示。
5. **配置写入使用 networksetup**：这是官方 CLI，但不是
   `SCPreferencesCommitChanges` 的直接进程内调用；快照读取仍是
   SCDynamicStore/SCPreferences。若产品要原子事务，可后续改为 Swift helper
   直接 `SCPreferencesLock/Commit/Apply`（需要评估权限）。
6. **单活动服务**：默认只改 active service；切换网络到未接管服务时，系统
   代理会回到该服务原配置，Router 不再生效。产品应监听网络服务变化并
   提示/重新接管（当前用 2s 轮询，不是 SCDynamicStore notification）。
7. **真实重启/真实 Clash 崩溃未测**：仅模拟。生产需要 LaunchAgent/特权
   助手和更严格的 boot-time journal 处理。
8. **TUN 路线未单独验证**：本报告只对 System Proxy 路线负责；Network
   Extension TUN 矩阵见 `FEASIBILITY-REPORT.md`。

---

## 10. 复现

```bash
cd macos-agent-router-mvp

# 只读快照
./scripts/routerctl.sh snapshot

# 真实接管（会修改系统代理；--yes 必需）
./scripts/test_router_system_proxy.sh --yes

# 状态 / 恢复
./scripts/routerctl.sh status
./scripts/routerctl.sh restore

# 没有控制进程时，从 journal 恢复
./scripts/routerctl.sh recover --force
```

底层命令：

```bash
python3 -m router.cli takeover --upstream auto --service-mode active
python3 -m router.cli restore
python3 -m router.cli doctor
```

关键源码：

- `tools/scproxy.swift`
- `router/system_proxy.py`
- `router/recovery.py`
- `router/orchestrator.py`
- `router/frontend.py`
- `addons/llm_interceptor.py`

证据：`docs/evidence/17-*` 到 `24-*`，尤其是
`18-system-proxy-takeover-restore.txt` 与 `21-watchdog-recovery.txt`。
