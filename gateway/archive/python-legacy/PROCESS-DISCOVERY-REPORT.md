# PROCESS-DISCOVERY-REPORT

macOS LLM Router — 进程发现、Socket 反查与 Console Launch Session

- 测试日期：2026-11-20
- 环境：macOS 15.6 arm64；Clash 系统代理 + TUN 接口存在；系统代理测试见
  `SYSTEM-PROXY-VALIDATION-REPORT.md`
- 代码：`router/process_info.py`、`router/frontend.py`、
  `router/discovery.py`、`router/launch.py`、`router/control.py`

---

## 1. 结论

进程发现不是 Endpoint 路由的前提；本实现遵循：

> Endpoint 是主要路由依据，应用身份只用于策略、发现和控制台。

三条身份来源的实测结论：

| 来源 | 结论 |
|---|---|
| Network Extension Audit Token | **BLOCKED / PARTIAL**：当前路径是 `NETransparentProxyProvider`，不是 `NEFilterDataProvider`；没有 `NEFilterFlow.sourceAppAuditToken`/`sourceAppIdentifier`。Local Capture 仍能从 extension 的 Stream metadata 获得 **PID + executable path**（此前实测）。 |
| System Proxy Socket Attribution | **PASS, best_effort**：`lsof` 四元组反查 + `proc_pidpath` + 进程启动时间 + bundle/signing；实测 curl/Python/Codex。短连接竞态、共享连接、解释器多应用是边界。 |
| Console Launch Registry | **PASS, authoritative**：专用 loopback 端口 + Launch Session ID；root PID、启动时间、可执行文件、bundle/signing、子进程列表、状态；子进程继承 env 时流量仍可关联。 |

发现数据与策略修改 API 已实际运行：

```text
GET  /api/discovery
PATCH /api/applications/<applicationId>  {"policy":"inherit|bypass_llm|bypass_all"}
GET  /api/launch
POST /api/launch
POST /api/launch/<sessionId>/stop
```

---

## 2. 数据模型

`router/discovery.py` 的发现记录：

```json
{
  "applicationId": "app-f2ac6ba8f7ab5850",
  "name": "unknown-agent",
  "executablePath": "/opt/.../python3.15",
  "bundleId": null,
  "signingIdentifier": "python3-...",
  "pid": 93461,
  "processStartTime": 1795175958.0,
  "launchSessionId": "launch-20261120-195918-a8bc15",
  "source": "console_launch",
  "confidence": "authoritative",
  "endpoints": ["api.openai.com"],
  "policy": "inherit",
  "firstSeenAt": 1795175958.55,
  "lastSeenAt": 1795175958.55,
  "stableKey": "launch:/opt/.../python3.15:unknown-agent"
}
```

- `source`：`console_launch` / `network_extension_audit_token` /
  `socket_attribution` / `unknown`
- `confidence`：`authoritative` / `best_effort` / `unknown`
- `stableKey` 优先级：
  1. Console Launch：`launch:<executable>:<launch name>`（避免通用
     python/node 解释器把所有 Agent 合并）
  2. `signing:<codesign Identifier>`
  3. `bundle:<CFBundleIdentifier>`
  4. `exec:<executable path>`
  5. `pid:<pid>:<start time>`（仅最后兜底）
- PID 只用于运行时诊断；规则保存 stableKey，不保存 PID。
- 发现日志只包含上述元数据与 endpoint host，不包含 URL query、prompt、
  header、cookie、token。

---

## 3. 方式 A：Network Extension Audit Token

### 3.1 研究

Apple 的 `NEFilterFlow` 在 **NEFilterDataProvider / NEFilterControlProvider**
路径提供：

- `sourceAppAuditToken`
- `sourceProcessAuditToken`
- `sourceAppIdentifier`
- `sourceAppUniqueIdentifier`
- `sourceAppVersion`
- `sourceProcessAuditToken`（视 SDK/版本）

这些属性属于 Filter Provider 的 flow 元数据；不是
`NETransparentProxyProvider` 的通用 API。

本项目的 macOS 路径使用 mitmproxy 官方 Redirector 的
`NETransparentProxyProvider`（见 `FEASIBILITY-REPORT.md` 与
`docs/evidence/01-environment-and-extension.txt`），不是
`NEFilterDataProvider`。因此：

- 不能直接调用 `NEFilterFlow.sourceAppAuditToken`；
- 不能从 `NETransparentProxyProvider` 的 flow 上读取
  `sourceAppIdentifier`；
- 没有为了拿 audit token 而重建一个 Filter Extension（超出增量范围，
  且需要新的 entitlement/授权）。

### 3.2 现有 Local Capture 实际能拿到什么

`addons/llm_interceptor.py` 的进程上下文补丁读取
`mitmproxy_rs.Stream.get_extra_info("pid"/"process_name")`，这是
LocalRedirector/System Extension 在建立 Unix socket 流时提供的进程元数据。

本地测试日志（历史与新回归）显示：

```text
pid=83405 process=codex
pid=83506 process=codex
pid=88619 process=codex
```

因此：

- **PASS**：Local Capture 能获得 PID + executable path；
- **BLOCKED**：没有 `sourceAppAuditToken` / `sourceAppIdentifier` /
  `sourceAppUniqueIdentifier` / `sourceAppVersion`；
- 该 PID/path 来源的 `confidence` 在 addon 中标记为 `best_effort`，而不是
  `authoritative`。

结论：不要在产品中宣称“Network Extension Audit Token 已用于普通 System
Proxy 监听器”。这是两条不同的系统扩展路径。

---

## 4. 方式 B：System Proxy Socket Attribution

### 4.1 实现

`router/process_info.py`：

1. Frontend accept 后拿到 `peer = (127.0.0.1, <client ephemeral port>)`。
2. 运行：

   ```text
   lsof -nP -iTCP:<port> -sTCP:ESTABLISHED -F pcn
   ```

3. 解析 `p<pid>` / `n<local>-><remote>`，只接受 **local port == peer port**
   的记录；避免把 server 端或同端口另一端误认。
4. `proc_pidpath(pid)`（`/usr/lib/libproc.dylib`，public libproc）读取
   executable path；失败时 fallback `ps -p pid -o comm=`。
5. `ps -p pid -o lstart=` 读取进程启动时间；与 PID 一起用于 PID 复用保护。
6. 从 `.app/Contents/Info.plist` 读取 `CFBundleIdentifier`（plistlib）。
7. `codesign -d --verbose=4 <executable>` 读取 `Identifier=`（缓存 5 分钟/
   文件 mtime）。
8. 解释器脚本：从 `ps args` 提取 `.py/.js/.ts/.sh` 路径作为显示名；stableKey
   在无 console launch 时仍可能落在解释器路径上（见边界）。
9. 结果缓存 2 秒；短连接竞争窗口尽量小。

不使用 User-Agent 作为身份依据。

### 4.2 实测

- `tests/test_process_info.py`：
  - 真实本地 socket 连接，`lsof` 反查到 client PID；
  - `proc_pidpath` 读取当前 Python；
  - 未知端口返回 None。
- 实际 System Proxy 流量：
  - curl：`/usr/bin/curl`, signing `com.apple.curl`, PID 正确；
  - Python/urllib：Python.framework 路径、PID 正确；
  - Codex：`process=codex`、PID 正确（best_effort）；
  - Chrome helper / WeatherWidget 等系统代理流量也出现在 discovery，
    但 helper 共享连接使精确归属只能是 best_effort。
- `discovery.jsonl` 记录：
  ```json
  {"name":"curl","stableKey":"signing:com.apple.curl",
   "pid":88549,"source":"socket_attribution","confidence":"best_effort"}
  ```
- 证据：`docs/evidence/20-process-discovery-launch.txt`。

### 4.3 边界

1. **短连接竞态**：连接在 `lsof` 执行前关闭时无法反查；mark `unknown`。
2. **PID 复用**：用 `processStartTime` 校验；若读取不到启动时间，仍有小
   概率误配。
3. **共享连接**：浏览器 helper、系统 daemon、代理链可能代表多个应用；
   不能可靠归因到唯一 App，置信度降为 best_effort。
4. **解释器**：`python3 agent1.py` 与 `python3 agent2.py` 的 executable
   相同；普通 system-proxy 反查只能得到解释器。Console Launch 通过
   launch session 解决。
5. **权限**：lsof 对同用户进程可靠；其他用户/系统进程在无 root 时可能
   不可见。未请求 root 权限。
6. **非 TCP / QUIC**：当前只对 HTTP proxy TCP 连接归因；QUIC/HTTP3 未覆盖。

---

## 5. 方式 C：Console Launch Registry

### 5.1 设计

`router/launch.py`：

```text
LaunchRequest
  executable, args, cwd?, environment?, name?

LaunchRecord
  launchSessionId
  rootPid
  processStartTime
  executablePath
  bundleId / signingIdentifier
  args (sensitive values redacted)
  cwd
  proxyPort            # dedicated loopback frontend
  frontendPid
  startedAt / exitedAt / exitCode
  status: running|exited|stopped
  descendants[]
  source=console_launch
  confidence=authoritative
```

启动流程：

1. 生成 `launch-YYYYmmdd-HHMMSS-xxxxxx`。
2. 分配空闲 loopback 端口。
3. 启动该 session 专属 `router.frontend --launch-session-id ...`。
4. 等待端口可用。
5. 构造子进程环境：
   - `HTTP_PROXY/HTTPS_PROXY/ALL_PROXY=http://127.0.0.1:<port>`
   - `NO_PROXY=localhost,127.0.0.1,::1`
   - `SSL_CERT_FILE`, `SSL_CERT_DIR`, `REQUESTS_CA_BUNDLE`,
     `CURL_CA_BUNDLE`, `NODE_EXTRA_CA_CERTS`, `CODEX_CA_CERTIFICATE`
     指向项目 CA
   - `AGENT_ROUTER_LAUNCH_SESSION_ID`
6. `Popen(..., start_new_session=True)` 启动 Agent。
7. 记录 root PID、启动时间、可执行文件、签名、bundle、redacted args、
   cwd、proxy port、frontend pid。
8. 监控线程每 0.25 秒扫描一次 `ps` PPID 图，记录 descendants；退出时
   更新 status/exitCode，停止专属 frontend。
9. 专属 frontend 读取 launch registry，把来源标为
   `console_launch` / `authoritative`，并携带 rootPid、launchSessionId。
10. 控制进程退出时 `shutdown_all()` 清理所有专属 frontend。

参数脱敏：`--api-key`、`--token`、`--password`、`--secret`、
`--authorization`、`--header` 等值替换为 `***`；环境变量值不写入记录。

### 5.2 实测

自动化：

```text
./scripts/test_router_launch.sh
launchSessionId=launch-...
PASS: unknown agent reached the gateway through its launch proxy
PASS: launch session associated with discovered application
PASS: gateway log carries launchSessionId
=== summary: PASS=3 FAIL=0 ===
```

发现记录：

```json
{
  "name": "unknown-agent",
  "pid": 93461,
  "launchSessionId": "launch-20261120-195918-a8bc15",
  "source": "console_launch",
  "confidence": "authoritative",
  "stableKey": "launch:/opt/.../python3.15:unknown-agent"
}
```

Gateway 记录：

```json
{"event":"request","application":"unknown-agent",
 "application_source":"console_launch",
 "application_confidence":"authoritative",
 "launch_session_id":"launch-20261120-195918-a8bc15",
 "endpoint_id":"openai-chat","request_modified":true}
```

### 5.3 子进程关联

测试：父 Python 进程 `rootPid=94302` 启动子 Python `94306`，两者继承
`HTTPS_PROXY` 指向专属端口；父进程保持运行。

```json
{
  "name": "tree-agent",
  "rootPid": 94302,
  "processStartTime": 1795176254.0,
  "proxyPort": 64630,
  "status": "exited",
  "exitCode": 2,
  "descendants": [94306],
  "source": "console_launch",
  "confidence": "authoritative"
}
```

子进程的流量仍然到达专属 frontend，因此关联到同一 Launch Session，而不是
依赖 PID 反查。证据：`docs/evidence/24-launch-child-tree.txt`。

边界：

- 子进程继承 env → **关联成功**；
- 子进程主动清除 `HTTP(S)_PROXY` → 不走专属端口，只能靠网络层归因或
  Unknown；
- Agent 启动独立后台服务/daemon，环境被丢弃 → Launch Session 关联失效；
- Agent 使用硬编码 Endpoint/自带代理 → 不经 Frontend；必须报告，不可伪造；
- 子进程树是 best-effort 快照；极短命进程可能来不及进入 descendants。

---

## 6. 控制台/API 数据接口

`GET /api/discovery`：

```json
{
  "applications": [
    {
      "applicationId": "app-...",
      "name": "unknown-agent",
      "executablePath": "...",
      "bundleId": null,
      "signingIdentifier": "...",
      "pid": 93461,
      "launchSessionId": "launch-...",
      "source": "console_launch",
      "confidence": "authoritative",
      "endpoints": ["api.openai.com"],
      "policy": "inherit",
      "firstSeenAt": 1795175958.55,
      "lastSeenAt": 1795175958.55,
      "stableKey": "launch:..."
    }
  ]
}
```

`PATCH /api/applications/<applicationId>`：

```json
{"policy": "bypass_llm"}
```

接口会按 stableKey 写 `policy-overrides.json`，frontend/addon 热加载；
PID 不参与策略持久化。

`GET /api/launch` / `POST /api/launch` / `POST /api/launch/<id>/stop`：

```json
{
  "executable": "python3",
  "args": ["agent.py"],
  "cwd": "/opt/agent",
  "name": "my-agent",
  "environment": {"OPENAI_API_KEY": "test-only-dummy"}
}
```

环境值不会写入 launch record；args 会脱敏。

---

## 7. 验收矩阵

| 验收项 | 结果 | 说明 |
|---|---|---|
| 普通 Proxy PID 反查 | **PASS, best_effort** | lsof 本地端口 → PID；libproc path；启动时间 |
| Network Extension Audit Token | **BLOCKED / PARTIAL** | 当前 NETransparentProxyProvider 无 NEFilterFlow audit token；只有 PID/path |
| Console Launch Session 关联 | **PASS** | 专用端口 + Launch ID，authoritative |
| 子进程来源关联 | **PASS（继承 env）** | parent 94302 → child 94306，流量仍属 launch session |
| 应用发现数据接口 | **PASS** | `GET /api/discovery` |
| 控制台策略修改接口 | **PASS** | `PATCH /api/applications/<id>` |
| PID 复用处理 | **PASS（代码/测试）** | processStartTime 校验；未做真实 PID wrap 注入 |
| Short-lived 连接 | **PARTIAL** | 2s 缓存 + lsof 即时反查；极短连接可能 Unknown |
| 共享连接 | **PARTIAL** | 标 best_effort，不猜测唯一 App |
| Agent 丢弃 env/独立 daemon | **NOT TESTED / 边界** | 专用端口不再被使用，关联失效，应显示 Unknown |

---

## 8. 隐私

- 不记录 prompt、headers、cookies、Authorization、API key、OAuth token；
- 只记录可执行文件路径、bundle/signing、PID/启动时间、launch id、
  endpoint host、策略与时间；
- launch args 中的敏感值脱敏；环境变量值不落盘；
- 测试使用隔离 `CODEX_HOME`/`CLAUDE_CONFIG_DIR` 和 dummy key。

---

## 9. 复现

```bash
# 单元测试（真实 socket 反查需要 macOS）
uv run --with 'pytest>=8' pytest -q tests/test_process_info.py

# 控制进程 + 未知 Agent Launch Session
./scripts/test_router_launch.sh

# 手工查看发现
./scripts/routerctl.sh discovery

# 手工启动
./scripts/routerctl.sh launch --name my-agent --cwd "$PWD" -- python3 agent.py
./scripts/routerctl.sh sessions
./scripts/routerctl.sh stop-session <launchSessionId>
```

证据索引见 `docs/evidence/README.md`，重点：

- `20-process-discovery-launch.txt`
- `24-launch-child-tree.txt`
- `01-environment-and-extension.txt`（System Extension 路径/权限）
- `13-codex-ws-transparent.txt`（Local Capture PID/process）
