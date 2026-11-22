# BYPASS-COMPATIBILITY-REPORT

macOS LLM Router — Endpoint-first 路由、Bypass Whitelist 与安全透传

- 测试日期：2026-11-20
- 环境：macOS 15.6 arm64；Clash 上游 `127.0.0.1:7890`
- 代码：`router/endpoints.py`、`router/policy.py`、`router/frontend.py`、
  `addons/llm_interceptor.py`、`router/model_selection.py`

---

## 1. 结论

**Endpoint 是主要识别依据，应用不是准入条件。** 任意应用（包括未登记的
Python/curl）只要命中已知 LLM Endpoint 的 method+path，就进入 Gateway；
已知 Agent 访问 GitHub/npm 等普通站点则原样透传。

自动化矩阵：

```text
./scripts/test_router_endpoint_matrix.sh
PASS: curl (unknown app) -> OpenAI Chat gateway
PASS: curl (unknown app) -> Anthropic gateway
PASS: unsupported path passed through
PASS: invalid JSON body passed through
PASS: GitHub through frontend (global bypass)
PASS: application bypass_llm passed through
PASS: endpoint path bypass passed through
PASS: custom endpoint -> gateway
=== summary: PASS=8 FAIL=0 ===
```

另外实测：

- 未知 WebSocket subprotocol → passthrough，真实 API 返回 401，未强制进入
  Mock Gateway；
- Codex 原生 WebSocket 经 Frontend → Gateway 正常（文本/工具/多轮）；
- Claude Code HTTP/SSE 经 Frontend 正常（文本/Bash 工具）；
- 未知应用访问 Anthropic Endpoint → mock marker；
- 用户自定义 OpenAI-compatible Endpoint → Gateway（热加载生效）。

---

## 2. Endpoint Registry

### 2.1 Schema

`config/endpoints.json`：

```json
{
  "id": "openai-responses",
  "provider": "openai",
  "hosts": ["api.openai.com"],
  "ports": [443],
  "protocols": ["https", "websocket"],
  "adapter": "openai_responses",
  "enabled": true,
  "routes": [
    {"path": "/v1/responses", "methods": ["POST"], "protocols": ["https"]},
    {"path": "/v1/responses", "methods": ["GET"], "protocols": ["websocket"]}
  ]
}
```

实现：`router/endpoints.py`

- Host：精确或 fnmatch（支持 `*.example.com`）；
- Port：必需匹配；
- Path：精确、`*` glob 或 `re:` regex；
- Method：大写精确匹配；
- Protocol：HTTP 与 WebSocket 分开描述，避免把非 Upgrade 的 GET 当作 WS；
- Adapter：`openai_responses` / `openai_chat` / `anthropic_messages` /
  `gemini`；
- 热更新：按文件 mtime，在每次 `match()` 前 reload；实测 PUT 后无需重启
  Frontend/mitm。
- 用户自定义 Endpoint 直接追加；`config/endpoints.json` 中保留了 disabled
  的自定义模板。

### 2.2 已覆盖的 Endpoint

| ID | Host | Path | 状态 |
|---|---|---|---|
| `openai-responses` | `api.openai.com` | `/v1/responses` POST/GET+WS | Gateway |
| `openai-chat` | `api.openai.com` | `/v1/chat/completions` POST | Gateway |
| `anthropic-messages` | `api.anthropic.com` | `/v1/messages` POST | Gateway |
| `openai-codex-backend` | `chatgpt.com` | `/backend-api/codex/responses` POST/GET+WS | Gateway |
| `gemini-generate` | `generativelanguage.googleapis.com` | `/v1beta/models/*:generateContent`, `:streamGenerateContent` | 识别 PASS；adapter 未实现 → **passthrough** |
| custom example | `api.custom-llm.local` | `/v1/chat/completions` | 模板 disabled；测试用 `localtest.me:8080` 实际启用并 PASS |

Gemini 说明：Registry 能识别，但本 MVP 的 Gateway 没有 Gemini 兼容 mock；
`EndpointMatch.supported_by_gateway` 为 false，策略决定安全透传，不会把
Gemini 请求错误改写成 OpenAI 格式。报告不把它标成 Gateway PASS。

### 2.3 两层识别

1. **CONNECT 前（Frontend）**：只看 host + port。命中任一 endpoint host
   才发往 internal mitm；否则 raw TCP tunnel。
2. **TLS 终止后（Addon）**：再看 method + path + WebSocket。未命中具体
   route 时保持原请求，交给 mitmproxy 通用转发。

因此 `api.openai.com/v1/models`、`DELETE /v1/responses` 等不会被错误改写。

---

## 3. Bypass Policy

`config/policy.json` + `router/policy.py`。

优先级（严格从高到低）：

1. `global_bypass_hosts`（例如 GitHub/npm/PyPI/Apple）
2. 应用 `bypass_all`
3. Endpoint bypass（host，可选 paths）
4. 应用 `bypass_llm` 且命中 LLM Endpoint
5. 命中已知 LLM Endpoint → Gateway
6. 未知 Endpoint → passthrough

实现细节：

- `bypass_all` 在 Frontend CONNECT 阶段 raw tunnel；Addon 不会看到流量。
- 无 paths 的 Endpoint bypass 也在 CONNECT 阶段 raw tunnel。
- 有 paths 的 Endpoint bypass 在 CONNECT 阶段仍 MITM（因为 path 未知），
  在 Addon 的 request 阶段判定并原样转发。
- `bypass_llm` 对有稳定身份的应用才生效；未知应用不会被猜测绕过。
- 未知应用 + 已知 Endpoint：**Gateway**（默认），符合核心产品原则。
- 应用规则持久化为 stableKey（signing/bundle/executable/launch），不保存
  PID。

应用规则示例：

```json
{
  "applications": [
    {"signing_identifier": "com.example.private", "policy": "bypass_llm"},
    {"executable": "/opt/tools/private-agent", "policy": "bypass_all"}
  ]
}
```

Endpoint bypass 示例：

```json
{
  "bypass_endpoints": [
    {"host": "private.example.com"},
    {"host": "api.openai.com", "paths": ["/v1/unsupported"]}
  ]
}
```

---

## 4. 安全透传：四个阶段

### A. TLS 握手前（Frontend）

- 未知 host / 全局 bypass / 应用 bypass_all / 纯 host Endpoint bypass：
  建立原始 CONNECT tunnel。
- 目标是显式 upstream（Clash）或 direct；不通过系统代理自动寻找上游。
- 不做 TLS MITM，不接触明文，不修改请求。
- 实测：GitHub 200；未知 host 无 Frontend MITM 决策。

### B. TLS 已终止，但 HTTP 请求不受支持（Addon）

- 不重写；`agent_router_passthrough` 记录原因；
- mitmproxy 用新的上游 TLS 连接通用转发 Method/Path/Headers/Body；
- 实测：
  - `api.openai.com/v1/models` → 真实 401/404，不是 mock；
  - `DELETE /v1/responses` → 真实 405；
  - 非 JSON body 到 `/v1/responses` → 真实 401（请求未被修改）；
  - body 超限/非对象 JSON：addon 主动 passthrough，不截断/不删除字段。
- `request_modified=false` 写入 frontend/addon/gateway 元数据。
- 局限：TLS 已终止后不能恢复原始端到端 TLS；mitmproxy 会以自身 TLS
  连接上游（证书校验保持开启）。这是可接受的“通用 HTTP forwarding”，
  不是原始 TLS tunnel。

### C. WebSocket 协议不受支持（Addon）

- 命中 WS route 且无 subprotocol → 可进入 Gateway（Codex Responses）。
- 任意 `Sec-WebSocket-Protocol` → 不猜测语义，passthrough；
  实测真实 API 返回 401，未建立 Mock WS。
- 未命中 WS route / 未支持 adapter → 原请求交给 mitmproxy relay。
- 不丢弃 Message、不把未知 WS 强转 HTTP。
- 局限：未对“已建立的自定义 WS 帧序列”做逐帧兼容性测试；只验证了
  subprotocol 级 passthrough 与 Codex Responses WS。

### D. 无法安全恢复

- TLS 终止后请求已经被上游接受时，不自动重放（避免重复计费/工具执行）。
- 无法恢复原始 E2E TLS 时明确记录 `phase=request`、`request_modified=false`，
  但报告限制；不会伪装成“原始 tunnel”。
- Gateway 解析异常时选择 passthrough，不强行返回不兼容响应。

---

## 5. 测试矩阵

| # | 应用 | Endpoint / 请求 | 预期 | 实际 |
|---|---|---|---|---|
| 1 | curl（未知） | OpenAI `/v1/chat/completions` | Gateway | **PASS** mock |
| 2 | curl（未知） | Anthropic `/v1/messages` | Gateway | **PASS** mock |
| 3 | 未知 Python Agent | OpenAI Chat | Gateway | **PASS**（launch + env） |
| 4 | Codex | OpenAI Responses WS | Gateway | **PASS** WS 文本/工具/多轮 |
| 5 | Claude Code | Anthropic Messages | Gateway | **PASS** HTTP/SSE + Bash |
| 6 | Codex 生态 git helper | GitHub | Passthrough | **PASS** global bypass，无 MITM |
| 7 | curl | GitHub | Passthrough | **PASS** 200 |
| 8 | curl | `api.openai.com/v1/models` | Passthrough | **PASS** 真实 401/404 |
| 9 | curl | `DELETE /v1/responses` | Passthrough | **PASS** 真实 405 |
| 10 | curl | 非 JSON body 到 `/v1/responses` | Passthrough | **PASS** 真实 401 |
| 11 | curl | 自定义 `localtest.me:8080/v1/chat/completions` | Gateway | **PASS** mock，热加载 |
| 12 | curl | 应用策略 `bypass_llm` + OpenAI | Passthrough | **PASS** 真实 401 |
| 13 | curl | Endpoint path bypass + OpenAI Chat | Passthrough | **PASS** 真实 401 |
| 14 | 任意 | 未知 WS subprotocol | Passthrough | **PASS** 真实 401 |
| 15 | 任意 | 未知 Endpoint host | Passthrough | **PASS**（GitHub 等） |
| 16 | 任意 | 大型 body > 32 MiB | Passthrough | **NOT TESTED** |
| 17 | 任意 | 非标准 headers | 保留 | **NOT TESTED（逐项）**；代码只删除认证类 header |
| 18 | 任意 | TLS 错误（错误 CA） | 明确失败 | **NOT TESTED**；不会关闭校验 |
| 19 | 任意 | Gateway 解析异常 | passthrough | **PASS**（非 JSON/非对象） |
| 20 | 任意 | SSE 取消 | 资源释放 | **PASS**（gateway 测试） |
| 21 | 任意 | WebSocket 帧级未知协议 | 不丢弃 | **NOT TESTED（自定义帧）** |

---

## 6. 日志与 `request_modified`

Frontend 决策示例：

```json
{"event":"decision","phase":"pre_tls","decision":"passthrough",
 "reason":"application_bypass_llm","host":"api.openai.com","port":443,
 "app":"curl","pid":89527,"request_modified":false,"endpoint_id":""}
```

Addon 请求决策：

```json
{"event":"routing_decision","protocol":"http","host":"api.openai.com",
 "path":"/v1/chat/completions","method":"POST",
 "decision":"passthrough","reason":"endpoint_bypass",
 "application":"curl","request_modified":false,"endpoint_id":""}
```

透传响应：

```json
{"event":"passthrough_response","status":401,"reason":"endpoint_bypass",
 "host":"api.openai.com","path":"/v1/chat/completions",
 "application":"curl","request_modified":false}
```

网关请求（已改写）：

```json
{"event":"request","protocol":"openai_chat","application":"curl",
 "endpoint_id":"openai-chat","request_modified":true,
 "routed_model":"mock-fast"}
```

不记录 prompt、headers、Authorization、API key、cookie、文件内容。

---

## 7. 模型选择接口（非自动难度）

`router/model_selection.py` 已实现最小接口：

- 默认 provider/model；
- 按 Endpoint 配置模型；
- 按应用 stableKey 配置模型；
- 手动 override（请求级/配置）；
- Session stickiness（内存，按 launch session/client connection）；
- Gateway 只接受 `mock-fast`/`mock-strong` 白名单；
- 不安全/不支持的值拒绝，不做自动升级。

配置 `config/models.json`：

```json
{
  "default": {"provider": "mock", "model": "mock-fast"},
  "endpoints": {
    "openai-responses": {"model": "mock-strong"},
    "openai-codex-backend": {"model": "mock-strong"}
  },
  "applications": {},
  "allowed_models": ["mock-fast", "mock-strong"]
}
```

**没有实现**：Prompt 难度分类、自动推理模型升级、成本优化、历史学习、
复杂评分；也没有引入额外 Agent/后台模型调用。

---

## 8. 验收表

| 验收项 | 结果 | 说明 |
|---|---|---|
| Endpoint 白名单识别 | **PASS** | Host/Port/Path/Method/WS |
| 未知应用访问已知 LLM Endpoint | **PASS** | curl/Python → Gateway |
| 已知 Agent 访问普通网站 | **PASS（证据范围见备注）** | Codex git helper → GitHub passthrough；chatgpt models passthrough |
| 未知 Endpoint 自动透传 | **PASS** | GitHub、/v1/models、未知 WS subprotocol |
| Application Bypass | **PASS** | bypass_llm → 真实 401 |
| Endpoint Bypass | **PASS** | path bypass → 真实 401 |
| 未支持 HTTP 请求透传 | **PASS** | unknown path/method/non-JSON |
| 未支持 WebSocket 透传 | **PASS（子协议场景）** | 真实 401；自定义帧未测 |
| 自定义 Endpoint 热更新 | **PASS** | PUT 后立即匹配，无需重启 |
| Gateway 解析异常 | **PASS** | passthrough，不伪造响应 |
| 大 Body / 非标准 Headers / TLS 错误 | **NOT TESTED** | 未宣称 PASS |
| Gemini API 识别 | **PASS** | Registry 识别；无 Gateway adapter，安全透传 |
| 自动难度/自动选模型 | **NOT IMPLEMENTED（按需求）** | 只有人工/配置策略 |

---

## 9. 限制与产品建议

1. **Gemini adapter 未实现**：当前只识别并透传；若要统一 Gateway，需要
   增加 Gemini JSON/SSE mock，不能静默转 OpenAI。
2. **Path 级 bypass 必须 MITM**：host 级可在 TLS 前 tunnel；path 级需要
   终止 TLS 后判断，因此无法声称“完全不 MITM”。
3. **WebSocket 自定义帧未验证**：只验证 Codex Responses WS 与 subprotocol
   passthrough；任意二进制/私有 WS 协议应默认 passthrough，不做语义转换。
4. **TLS 错误/Pinning**：不会关闭校验；Pinning 客户端会失败，不能恢复
   原始 tunnel（TLS 已终止的场景）。
5. **请求重放**：绝不自动重放已到达上游的请求；失败时报告/关闭连接。
6. **非标准 headers**：只删除认证/敏感 header；其他 header 保留。未逐项
   验证所有厂商的自定义签名 header。
7. **大 Body**：当前 `max_body=32 MiB`；超限直接 passthrough，不解析。未做
   真实 100 MiB 流式测试。
8. **SNI/IP**：CONNECT 用 authority 匹配；若客户端连 IP、SNI 与 authority
   不一致，Endpoint 识别可能不命中；应默认 passthrough，不能猜测。

---

## 10. 复现

```bash
# 全量单元测试（78 个）
./scripts/test_router_units.sh

# Endpoint/Bypass/Passthrough 矩阵（不改系统代理）
./scripts/test_router_endpoint_matrix.sh

# 真实系统代理接管（会改系统代理，需 --yes）
./scripts/test_router_system_proxy.sh --yes

# 手工查看
./scripts/routerctl.sh endpoints
./scripts/routerctl.sh discovery
./scripts/routerctl.sh policy show
./scripts/routerctl.sh models show
```

证据：

- `docs/evidence/19-endpoint-bypass-matrix.txt`
- `docs/evidence/22-model-selection-agent-regression.txt`
- `docs/evidence/23-system-proxy-agent-behavior.txt`
- `docs/evidence/15-ws-upstream-interrupt.txt`
- `docs/evidence/13-codex-ws-transparent.txt`
