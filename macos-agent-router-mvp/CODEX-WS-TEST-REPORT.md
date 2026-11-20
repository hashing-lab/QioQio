# Codex 0.171.0 原生 WebSocket 透明接管测试报告

测试日期：2026-11-20（Asia/Shanghai）  
测试机器：macOS 15.6 (24G84), Apple Silicon arm64  
项目：`macos-agent-router-mvp`  
范围：Codex CLI 原生 Responses WebSocket → macOS Network Extension →
mitmproxy Local Capture → 本地 LLM Gateway → Mock Responses

> 追加（同一日期）：System Proxy 路线也已实现；Codex 原生 WS 在只设置
> macOS System Proxy、不设置 `HTTPS_PROXY` 时不会被其 WS connector 使用，
> 会超时后 fallback HTTP。经 Frontend + `HTTPS_PROXY` 的 WS 回归仍 PASS。
> 见 `SYSTEM-PROXY-VALIDATION-REPORT.md` 与 `BYPASS-COMPATIBILITY-REPORT.md`。

---

## 0. 结论

**PASS。** 在**不修改 Codex 持久化配置、不设置 `HTTPS_PROXY`、不修改
Endpoint、不关闭 TLS 校验、不使用真实凭据**的条件下，Codex CLI 0.171.0
通过 macOS Network System Extension 的 Local Capture 建立了原生 WebSocket，
Gateway 收到真实 `response.create`，返回 Mock Responses 事件，Codex 输出
`AGENT_ROUTER_WS_MOCK_OK`，并真实执行了
`echo AGENT_ROUTER_WS_TOOL_OK`，随后通过同一个 WebSocket 发送
`function_call_output` 完成第二轮。

全程未出现 HTTP SSE fallback：Codex stderr 无 `falling back to HTTP`，
Gateway 没有收到同一轮次的 HTTP `POST /v1/responses`。

| 验收项 | 结果 | 说明 |
|---|---|---|
| 本地 WebSocket Client → Gateway | **PASS** | 12 个 WebSocket pytest；标准 101/Accept、masked frames、fragmentation |
| WebSocket Upgrade 透明捕获 | **PASS** | extension 识别 Codex PID；addon 记录 `websocket_upgrade` |
| Addon 不返回 426 | **PASS** | 101 转发；`websocket_handshake status=101` |
| Codex 原生 WebSocket 文本响应 | **PASS** | `AGENT_ROUTER_WS_MOCK_OK` |
| Codex WebSocket 工具调用 | **PASS** | 真实执行 `echo AGENT_ROUTER_WS_TOOL_OK` |
| Codex 多轮 WebSocket 对话 | **PASS** | warmup → tool turn → final turn，`previous_response_id` 逐轮关联 |
| Codex WebSocket 流式响应 | **PASS** | `response.output_text.delta` 增量事件，客户端逐事件接收 |
| WebSocket → HTTP SSE 上游转换 | **PASS** | 客户端保持 WS；上游 mock HTTP SSE；事件逐条转回 text frame |
| Codex 无 `HTTPS_PROXY` 透明接管 | **PASS** | 9/9 透明测试；无 proxy env |
| 不发生 HTTP fallback | **PASS** | 无 `falling back to HTTP`；无 HTTP POST 记录 |
| Clash TUN 共存 | **PASS（既有矩阵）** | 本次 WS 测试在 Clash 配置存在时完成；TUN 直连矩阵此前 PASS |
| Clash 系统代理共存 | **BLOCKED（透明）/ PASS（显式代理）** | loopback 不进入 NetworkExtension；显式代理链 PASS |
| 连接取消和异常恢复 | **PASS** | interrupt、client close、gateway SIGTERM、upstream 中断、oversized frame |
| OAuth / 订阅认证 | **NOT TESTED** | 隔离 dummy API key，未使用真实凭据 |
| Reasoning / thinking 事件 | **NOT TESTED** | mock 未生成 reasoning 事件 |
| WebSocket 上游（WS → WS） | **NOT TESTED** | 仅实现 WS → HTTP SSE |
| 60 分钟连接限额 / 自动重连策略 | **NOT TESTED** | 未模拟服务端连接限额 |

---

## 1. 环境与源码基线

| 组件 | 版本/来源 |
|---|---|
| Codex CLI | `codex-cli 0.171.0`（Homebrew cask） |
| Codex 源码 | `openai/codex` commit `0e8c7683c4a85f00667bd762265358a407124f2e` |
| mitmproxy | 12.3.1 binary（Homebrew Cask） |
| Python | 3.15.1（mitmproxy bundle）；测试 venv 3.13.18 |
| macOS | 15.6，arm64，SIP 开启 |
| System Extension | `org.mitmproxy.macos-redirector.network-extension`，Team ID `S8XHQB96PW`，用户批准后 `activated enabled` |
| 网络 | 用户 Clash/FlClash 系统代理 `127.0.0.1:7890`；WS 测试不使用 proxy env |

源码快照的 Rust workspace 根目录是仓库下的 `codex-rs/`（不是
`codex/codex-rs/`）。关于 Codex 实际协议的逐条证据见
[`docs/evidence/11-codex-ws-protocol.txt`](docs/evidence/11-codex-ws-protocol.txt)。

---

## 2. Codex 0.171.0 实际 WebSocket 协议

### 2.1 URL 与握手

`codex-rs/codex-client/src/provider.rs:91-105` 把 `https` 改成 `wss`，
路径由 `RESPONSES_PATH = "/responses"` 拼接。默认 OpenAI provider
base 为 `https://api.openai.com/v1`，所以 URL 是：

```text
wss://api.openai.com/v1/responses
```

`codex-rs/codex-api/src/endpoint/responses_websocket.rs:639-721`：

- 使用 tokio-tungstenite 发起标准 HTTP/1.1 Upgrade；
- 客户端提供 `Sec-WebSocket-Key`、`Sec-WebSocket-Version: 13`、
  `Upgrade: websocket`、`Connection: Upgrade`；
- 启用 `permessage-deflate`（`DeflateConfig::default()`）；
- 没有 `Sec-WebSocket-Protocol` 子协议；
- 服务端可选返回 `x-codex-turn-state`、`x-reasoning-included`、
  `openai-model`、`x-codex-websocket-max-message-bytes`。

实测 addon 记录到 `GET /v1/responses` + `Upgrade: websocket`，来源 host
`api.openai.com`，transport `wss`。

本次 Gateway **拒绝 permessage-deflate**（响应中不包含
`Sec-WebSocket-Extensions`），Codex 接受。Gateway 不要求子协议；若客户端
提供，Gateway 回显第一个子协议。

### 2.2 客户端消息

`codex-rs/codex-api/src/common.rs:527-533` 的枚举只有：

```json
{"type": "response.create", "...": "..."}
```

实际观察到的三类 `response.create`：

1. **Warmup**（新连接上的第一个请求）：
   ```json
   {
     "type": "response.create",
     "model": "gpt-5",
     "stream": true,
     "generate": false,
     "input": [ ... 完整上下文 ... ],
     "tools": [ ... 9 个工具 ... ]
   }
   ```
   `prompt_chars=16979`、`message_count=1`。它不生成用户可见文本，只用于预热。
2. **工具轮**：
   ```json
   {
     "type": "response.create",
     "previous_response_id": "resp_ws_warm_...",
     "input": [ ... 3 项 ... ],
     "tools": [ ... ],
     "tool_choice": "auto",
     "parallel_tool_calls": true
   }
   ```
3. **工具结果轮**：
   ```json
   {
     "type": "response.create",
     "previous_response_id": "resp_mock_...",
     "input": [
       {
         "type": "function_call_output",
         "call_id": "call_mock_...",
         "output": "AGENT_ROUTER_WS_TOOL_OK"
       }
     ]
   }
   ```

取消：

```json
{"type": "response.interrupt", "response_id": "resp_...",
 "mode": "discard_partial_items"}
```

### 2.3 服务端事件

`codex-rs/codex-api/src/sse/responses.rs:400-588` 用同一个
`ResponsesStreamEvent` 解析 SSE `data:` 和 WebSocket text frame。Codex 消费：

- `response.created` → 记录 response id；
- `response.output_item.added` / `.done`；
- `response.output_text.delta` → 增量文本；
- `response.completed` → 完成（id + usage）；
- `response.incomplete`（`reason=interrupted`）→ 取消完成；
- `response.failed` / `error` → 错误；
- `response.interrupt.accepted` / `.failed` → 取消确认。

本次 Gateway 对文本轮发送 17–18 个事件：

```text
response.created
response.in_progress
response.output_item.added
response.content_part.added
response.output_text.delta (多个)
response.output_text.done
response.content_part.done
response.output_item.done
response.completed
```

工具轮发送 9 个事件：

```text
response.created
response.in_progress
response.output_item.added
response.function_call_arguments.delta (多个)
response.function_call_arguments.done
response.output_item.done   (item.type=function_call)
response.completed
```

Warmup 只发送 `response.created` + `response.completed` 两个事件。

### 2.4 工具调用与结果关联

`codex-rs/core/src/tools/handlers/shell_spec.rs:8-85` 定义
`exec_command` 为 Responses API function tool，必填参数 `cmd`。

Gateway 生成：

```json
{
  "type": "function_call",
  "id": "fc_mock_...",
  "call_id": "call_mock_...",
  "name": "exec_command",
  "arguments": "{\"cmd\":\"echo AGENT_ROUTER_WS_TOOL_OK\"}"
}
```

Codex 真实执行（终端记录）：

```text
/bin/zsh -lc 'echo AGENT_ROUTER_WS_TOOL_OK'
AGENT_ROUTER_WS_TOOL_OK
```

下一轮 `response.create.input` 包含同一 `call_id` 的
`function_call_output`。Gateway 检测到 tool result 后不再生成第二个工具调用，
返回最终文本。

---

## 3. 实现

### 3.1 Addon（`addons/llm_interceptor.py`）

- 删除原来的 426 分支；新增 `llm_websocket_enabled`（默认 `true`）。
- 对 `GET /v1/responses` + `Upgrade: websocket`：
  - 做与普通请求相同的 PID/path scope 校验；
  - 只删除 `authorization`、`x-api-key`、cookie 等凭据 header；
  - **保留** `Upgrade`、`Connection`、`Sec-WebSocket-Key`、
    `Sec-WebSocket-Version`、`Sec-WebSocket-Protocol`、
    `Sec-WebSocket-Extensions`；
  - 改写到 `http://127.0.0.1:<gateway>`，`flow.server_conn.via = None`；
  - 记录 `websocket_upgrade`、`websocket_handshake`、`websocket_request`、
    `websocket_response`、`websocket_end`，只写元数据。
- mitmproxy 的 WebSocket layer 负责 101 之后的双向 frame relay；
  addon 不从 `websocket_message` 注入或伪造消息。

### 3.2 Gateway WebSocket server

`gateway/websocket.py`（纯标准库 RFC 6455）：

- 101 握手 + `Sec-WebSocket-Accept`；
- 客户端 frame 必须 mask；
- 正确处理 7/16/64-bit length、continuation、fragmentation；
- control frame 限制（FIN、≤125 bytes）；
- ping → pong、close 回显；
- 文本 UTF-8 校验；
- 最大消息限制（默认 32 MiB，超限 close 1009）；
- 读线程 + 有界队列（32）实现背压，写线程同步发送；
- 不协商 permessage-deflate。

`gateway/ws_responses.py`：

- 解析 `response.create` / `response.interrupt`；
- warmup `generate:false` 只回 created + completed；
- 每个 response 生成唯一 id；下一轮 `previous_response_id` 关联；
- 流式发送事件；每个事件之间检查中断队列；
- 中断：回 `response.interrupt.accepted`，停止后续事件，发送
  `response.incomplete`（`reason=interrupted`），socket 可继续复用；
- 客户端 close / 发送失败 / gateway 退出时释放 reader、队列、socket；
- 上游模式：`--ws-upstream-url` 把 WS 请求转为 HTTP POST，解析上游 SSE，
  把每个 `data:` JSON 作为 WS text frame 转发；中断时关闭上游连接。

### 3.3 事件构建复用

`gateway/protocols.py` 新增 `build_responses_event_objects()`，HTTP SSE 与
WebSocket 共用同一组事件对象：

- SSE：每条事件包成 `event: <type>\ndata: <json>\n\n`；
- WebSocket：直接把同一 JSON 作为 text frame；
- 因此两种传输的字段、事件顺序、`sequence_number` 完全一致。

HTTP SSE 路径没有删除：`--no-websocket` 对照测试仍能强制 Codex 走 HTTP
fallback 并收到 `AGENT_ROUTER_MOCK_OK`。

---

## 4. 测试结果

### 4.1 本地 WebSocket Client → Gateway（PASS）

`uv run --with 'pytest>=8' pytest -q`：**35 passed**，其中
`tests/test_websocket.py` 12 个：

1. 握手 + 文本流（101、正确 Accept、无扩展协商、delta 含 marker）；
2. 工具调用 + 多轮 `function_call_output`；
3. warmup `generate:false` 只回 created/completed；
4. ping/pong + close handshake；
5. `response.interrupt` → accepted + incomplete + socket 复用；
6. WebSocket → HTTP SSE；
7. 未 mask 的客户端 frame → close 1002；
8. RFC 6455 Accept/frame helper；
9. 客户端中途断开 + 重连；
10. 上游 provider 中断 → `response.failed`，socket 仍可继续报错；
11. 连续 8 轮无状态泄漏；
12. gateway SIGTERM 中途退出；超大 frame → close 1009。

### 4.2 Codex 显式代理（PASS，11/11）

`./scripts/test_codex.sh`

- 条件：隔离 `CODEX_HOME` + 测试专用 dummy key；
  `HTTPS_PROXY=http://127.0.0.1:18081`；mitmproxy upstream 链到用户 Clash。
- 文本：`AGENT_ROUTER_WS_MOCK_OK`；无 `falling back to HTTP`。
- 工具：Codex 真实执行 `echo AGENT_ROUTER_WS_TOOL_OK`，随后最终文本。
- 日志：addon `websocket_upgrade`、`websocket_handshake status=101`；
  gateway `websocket_request`（warmup `generate=false`、tool_name
  `exec_command`、final tool_name 空）；无 HTTP POST。
- HTTP 对照：`--no-websocket` 时仍能 fallback 到 HTTP SSE 并收到
  `AGENT_ROUTER_MOCK_OK`。

证据：[`docs/evidence/12-codex-ws-explicit-proxy.txt`](docs/evidence/12-codex-ws-explicit-proxy.txt)

### 4.3 Codex 透明 Local Capture（PASS，9/9）

`./scripts/test_codex_ws_local.sh`

- 条件：**不设置** `HTTPS_PROXY` / `HTTP_PROXY`；隔离 `CODEX_HOME`；
  `OPENAI_BASE_URL=https://api.openai.com/v1`；dummy key；
  `CODEX_CA_CERTIFICATE` 指向项目 CA；`mitmdump --mode local:codex`。
- 文本：extension 捕获 Codex PID（如 83405/83506），addon
  `websocket_handshake status=101`，gateway `interception=transparent`；
  Codex 输出 `AGENT_ROUTER_WS_MOCK_OK`；
- 工具：Codex 真实执行 `echo AGENT_ROUTER_WS_TOOL_OK`；第二轮
  `function_call_output`；最终文本；
- response id 链：
  - `requests[1].previous_response_id == responses[0].response_id`（warmup）
  - `requests[2].previous_response_id == responses[1].response_id`（tool）
- 无 `falling back to HTTP`；gateway 无 POST。

证据：[`docs/evidence/13-codex-ws-transparent.txt`](docs/evidence/13-codex-ws-transparent.txt)

### 4.4 WebSocket → HTTP SSE（PASS）

`docs/evidence/15-ws-upstream-interrupt.txt`：

- 客户端只使用 WebSocket；
- Gateway 把 `response.create` 转成上游 HTTP POST；
- 上游 mock 返回 SSE；
- Gateway 把 SSE `data:` JSON 逐条转成 WS text frame；
- 工具轮 + 最终文本轮均完成；最终文本含上游
  `AGENT_ROUTER_MOCK_OK`；
- `previous_response_id` 关联保持。

### 4.5 流式（PASS）

- Gateway 每发送一个事件立即 `flush`；客户端逐事件收到
  `response.output_text.delta`。
- Codex 真实客户端在 `response.completed` 前已收到多个 delta；
  `events_sent` 记录 17–18（文本）或 9（工具）。
- 未等整个响应生成完毕才发送。

### 4.6 取消与异常（PASS）

- 客户端 `response.interrupt`：Gateway 回
  `response.interrupt.accepted`，停止后续事件，发
  `response.incomplete`，socket 可继续下一个 `response.create`；
- 客户端 close：Gateway 记录 `websocket_disconnected`，回收 reader/队列；
- Gateway SIGTERM：进程在 5 秒内退出，不悬挂；
- 上游 provider 中断：返回 `response.failed`，WebSocket 仍可继续；
- 超大消息：close 1009；
- 未 mask 客户端 frame：close 1002；
- 背压：同步写 + 有界队列；未做无限缓存。

### 4.7 隐私

- Addon/Gateway 只记录 protocol、model、事件类型、计数、PID/进程、
  路由、耗时、状态；
- 不记录 prompt 文本、Authorization、API key、OAuth token、cookie；
- 测试使用隔离 `CODEX_HOME` + dummy key，不读取用户真实凭据；
- Codex stderr 中的 dummy key 由 Codex 自行掩码；本项目未复制或外传。

---

## 5. 未支持 / 未验证

明确不作为 PASS：

1. **Reasoning 事件**：未生成/验证 `response.reasoning_*`、
   `reasoning` output item、加密 reasoning。
2. **Rate limit / metadata 事件**：未生成 `codex.rate_limits`、
   `codex.response.metadata`、`response.metadata`、`x-codex-turn-state`。
3. **`response.done`**：Codex 自己的 mock 脚本使用它；本 Gateway 使用
   `response.completed`，Codex 接受。未验证所有版本对 `response.done` 的依赖。
4. **WebSocket 上游**：只实现 WS → HTTP SSE，没有 WS → WS。
5. **permessage-deflate**：Gateway 拒绝压缩；未验证压缩帧路径。
6. **连接限额/重连**：未模拟 60 分钟 `websocket_connection_limit_reached`、
   自动重连、断网恢复。
7. **并发 response**：同一连接串行处理；未验证服务端并行 response。
8. **二进制 frame**：直接 close 1003；Codex 不使用。
9. **真实 OAuth/订阅**：使用 dummy API key；未验证真实 ChatGPT 订阅、
   token 刷新、权限/模型目录。
10. **Clash 系统代理透明**：Agent 若把流量交给 `127.0.0.1:7890`，
    NetworkExtension 不下发 loopback；透明不可用。显式代理链 PASS。
11. **HTTP/3/QUIC、IPv6-only、证书 Pinning**：未测试。
12. **所有 macOS/Codex/mitmproxy 版本**：只在本文环境验证。

---

## 6. 与现有 HTTP SSE 实现的关系

- 两者共用 `capture/llm.py` 的协议识别/元数据提取，以及
  `gateway/protocols.py` 的 Responses 事件对象；
- HTTP SSE 仍是 Claude Code、`curl`、Codex fallback 的路径；
- WebSocket 只是新增传输层，没有替换 HTTP；
- `--no-websocket` 对照证明 HTTP fallback 没有被破坏；
- Addon 对普通 HTTP 请求的凭据剥离、PID scope、SSE streaming 逻辑未变。

---

## 7. 复现步骤

```bash
cd macos-agent-router-mvp

# 1. 依赖/环境检查
./scripts/install.sh

# 2. 首次 local capture 需要在系统设置批准 mitmproxy Network Extension
#    通用 -> 登录项与扩展 -> 网络扩展 -> Mitmproxy Redirector

# 3. 单元/集成测试
uv run --with 'pytest>=8' pytest -q

# 4. Codex 显式代理（原生 WS + HTTP fallback 对照）
./scripts/test_codex.sh

# 5. Codex 透明原生 WS（不设置 HTTPS_PROXY）
./scripts/test_codex_ws_local.sh

# 6. 清理本项目的进程；不修改系统代理/Clash/证书
./scripts/stop.sh
```

单次手工运行：

```bash
./scripts/start.sh --mode local --name codex --tool-mode force
python3 tests/agents/run_codex.py \
  --root "$PWD" --ca "$PWD/.runtime/mitmproxy/mitmproxy-ca-cert.pem" \
  --mode local --prompt tool
./scripts/stop.sh
```

---

## 8. 证据索引

| 文件 | 内容 |
|---|---|
| `docs/evidence/11-codex-ws-protocol.txt` | 源码级 URL/握手/消息/事件/工具协议；观察到的 warmup/turn 形状 |
| `docs/evidence/12-codex-ws-explicit-proxy.txt` | 显式代理 11/11 PASS + addon/gateway 元数据日志 |
| `docs/evidence/13-codex-ws-transparent.txt` | 透明 Local Capture 9/9 PASS + PID/response id 链 |
| `docs/evidence/14-ws-pytest.txt` | 35 pytest passed（含 12 个 WS 测试） |
| `docs/evidence/15-ws-upstream-interrupt.txt` | WS→SSE 事件轨迹、interrupt→incomplete→复用 |
| `docs/evidence/08-codex-local-capture-blocked.txt` | **历史**：修复前 426→HTTP POST 未捕获；不代表当前结果 |

---

## 9. 诚实边界

- 本次 PASS 的是 **Codex 0.171.0 的文本、工具、多轮、流式、取消和
  WS→HTTP SSE**；不是“所有 Responses WebSocket 事件”。
- “无 HTTP fallback” 的证据是：Codex stderr 无 `falling back to HTTP`，
  gateway 无 HTTP POST，且所有轮次都有 `websocket_request` /
  `websocket_response` 记录；不是仅凭客户端输出推断。
- Gateway 收到的是 mitmproxy relay 的真实客户端 frame；addon 不注入
  `response.create`，也不伪造工具结果。
- 真实工具执行由 Codex 完成；Gateway 只返回 function_call，未执行命令。
- 未验证真实 OAuth/订阅；不得把 dummy key 结果外推为订阅兼容性。
- 未修改用户 Codex 配置、Clash 配置、系统代理或证书；测试使用隔离
  `CODEX_HOME` 和项目本地 CA。
