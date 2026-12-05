# 阶段 2 报告 — Local Proxy Frontend、上游转发与协议透传

日期：2026-11-21 · 分支 `main` · 范围：`macos-agent-router-mvp/`（本轮后端阶段）
执行者：阶段 2 · 前端工程师（无人值守）。全部改动仅在工作区，未执行任何 git commit，未触碰真实系统代理、证书或用户进程。

## 0. 结论

**PASS（针对本阶段可实测范围）。** 阶段 2 任务书（A–F 各节）要求的入口安全分流、显式上游、协议透传、连接归因能力全部落地并有了第一套自动化测试：新增 `tests/test_frontend_proxy.py` **33 个用例全部通过**；受 orchestrator 改动影响的 daemon/control 套件 **62 passed**；归因相关套件 **21 passed**。另完成两次真实子进程烟雾验证（含**真实 mitmdump + 真实 addon token 门禁**的 frontend→MITM 链路）。真实 Clash/真实系统代理流量按无人值守安全边界未执行，标 NOT TESTED 并附人工验收步骤。

## 1. 复用点（先审计后动手，未重写已验证实现）

| 复用 | 位置 | 说明 |
|---|---|---|
| CONNECT/HTTP 分流决策链 | `router/frontend.py` `_handle_connect`/`_handle_http`（registry.host_match → policy.pre_tls/request） | 结构原样保留；策略词表、优先级、discovery.observe 调用均未改动 |
| raw tunnel vs internal MITM | `frontend.py` `_raw_tunnel`/`_mitm_tunnel` + `addons/llm_interceptor.py:449-461` token 门禁 | MITM 私有 token 机制原样；本轮只**追加** `X-Agent-Router-Connection-Id` 头（addon 忽略未知头，零改动兼容） |
| 字节级双向 relay | `frontend.py` `_pipe`（select + sendall 背压 + EOF 半关闭） | 半关闭/取消/背压语义保留，仅加字节计数 |
| absolute-form→origin-form 转发 | `frontend.py` `_forward_http_raw`（已验证的 origin-form 改写） | 在其上补 Host 合成与 proxy-hop 头清理 |
| Console Launch 归因 | `frontend.py` `app_identity`（launch registry 关联 authoritative）+ `router/process_info.py` socket 归因 | 适配器结构不动；仅补连接 ID 贯穿与可注入测试 |
| HTTP 上游 CONNECT 隧道 | `frontend.py` `_open_upstream`（含 Basic 认证） | 原样保留；SOCKS5 为并列新增分支 |
| 端口冲突检测先例 | `frontend.py` `_validate_ports` | 扩展 reserved_ports，逻辑同形 |
| 已有 WS 基础设施 | `gateway/websocket.py`（`encode_frame`/`accept_key`）+ `tests/ws_client.py` | 测试直接复用其帧编码与 RFC 6455 语义 |
| 端口契约 | `docs/implementation/00-port-map.md`、`router/config.py` `PortsConfig` | 默认 18080/18081 未动；orchestrator 在启动前已完成全表冲突检测 |

**未改动的边界外文件**：`addons/llm_interceptor.py`、`capture/llm.py`、`router/policy.py`、`router/endpoints.py`、`router/system_proxy.py`、UI/`app/`。`gateway-down 时普通流量透传`由既有决策链天然满足（mitm 不可达 → known host 明确 502 fail-closed；unknown host raw tunnel 不依赖 mitm），本轮加测试固化。

## 2. 改动清单

### 2.1 `router/frontend.py`（主交付，+约 290 行）

| 任务书条目 | 实现 |
|---|---|
| **B：CONNECT host/port 校验** | `_validate_authority`（frontend.py:122-141）：空 host、>253 字符、空白/控制字符、`/?#@`、port ∉ 1-65535 全部拒绝 → CONNECT/absolute-form 解析统一走它；非法 authority 返回 400 |
| **B：防本地递归** | `FrontendRuntime.is_forbidden_local_target`（frontend.py:238-247）：loopback 字面量（127.x/localhost/::1）+ 端口 ∈ {listen, mitm, reserved} → CONNECT 与 plain HTTP 一律 403，并记 `proxy_loop_blocked` 事件；启动配置层 `_validate_ports`（frontend.py:229-236）拒绝 upstream 端口撞任何 QioQio 服务端口、listen==mitm |
| **B/E：显式上游 http/socks5/direct** | `FrontendRuntime.__init__`（frontend.py:203-227）只接受 `http://`、`socks5://`（`socks5h` 同义）、`direct://`、空；`auto`/`system`/其他 scheme **显式报错**（禁止隐式读系统代理；`auto` 只允许由 orchestrator `_resolve_upstream` 解析成显式 URL 后传入）。新增 `_open_socks5_upstream`（RFC 1928：no-auth/用户名密码、IPv4/IPv6/domain 目标、BND.ADDR 精确消费）；upstream 故障返回 502，**绝不静默切 direct**（保留既有行为） |
| **B：absolute-form 规范化** | `_forward_http_raw`：origin-form 请求行保留既有实现；补 **Host 缺失时按 authority 合成**（RFC 7231 §5.4）与 **proxy-hop 头清理**（仅删 `Proxy-Connection`/`Proxy-Authorization`，其余 Method/头/Body 原样透传）；送 MITM 的 plain HTTP 保留 absolute-form（mitmproxy 是代理，测试固化该形状） |
| **C：SSE 不缓冲** | 既有 `_pipe` 逐 chunk relay（无任何聚合缓冲），MITM 隧道收到 200 后才 `settimeout(None)`（修掉一个 hung-MITM 会永久挂起的隐患）；测试以分块 + 间隔计时证明首 chunk 先于流结束到达 |
| **C：WebSocket 透传** | CONNECT 隧道与 plain-HTTP Upgrade 均为字节透传：双向帧、ping/pong、close 握手、subprotocol 协商、extension offer 原样通过；不支持 subprotocol 不强转 JSON 协议；原生 WS 与 HTTP fallback 分别记录（decision log `websocket=true`；CONNECT 路径在 TLS 前无法区分，由 addon/Gateway 层记录——既有 `websocket_request` 事件） |
| **F：连接归因挂钩** | 每连接稳定 `connection_id`（`conn-`+uuid12，frontend.py:249-250），贯穿 `connection.open`/`decision`/`connection.closed`/`proxy_loop_blocked` 四类日志与 `X-Agent-Router-Connection-Id` 头；`connection.closed` 记录 close 原因 + 双向字节计数（流量元数据）；Console Launch（launchSessionId→authoritative）与 socket 归因（best_effort）适配器原样复用，stub 注入测试证明 unknown 不猜测 |
| **E：reserved ports** | `FrontendConfig.reserved_ports` + `--reserved-ports` CLI；upstream 撞保留端口启动即拒；loopback CONNECT 指向保留端口按代理环拒绝 |
| **A：错误处理** | `main()` 配置错误（坏 upstream/端口冲突）→ stderr 一行清晰报错 + exit 2，不再裸 traceback |

### 2.2 `router/orchestrator.py`（边界外最小改动，11 行）

`_start_frontend` argv 追加 `--reserved-ports <gateway>,<control>,<socks>`。**理由**：任务书 E 要求「启动前检查 upstream 与 Frontend/Internal MITM/**Gateway** 监听端口不冲突」，而 frontend 此前不知道 gateway/control/socks 端口；orchestrator 已有全表启动检测，此改动把信息传给 frontend 使其完成自身层校验与按请求 loop 防护。除这 11 行外 orchestrator 的其他未提交差异均为阶段 1 已有工作，本轮未触碰。

### 2.3 `tests/test_frontend_proxy.py`（新增，33 用例）

mock 生态全部 in-process on loopback：`OriginServer`（echo/sse/dribble/raw_echo 模式）、`WSOriginServer`（RFC 6455 帧）、`DummyClash`（HTTP CONNECT 上游）、`DummySocks5`（含 RFC 1929 认证）、`FakeMitm`（记录 CONNECT 头 + echo/HTTP 应答）、`FrontendHarness`（bind(0) 真实 server + 隔离 token/registry/policy/日志）。覆盖任务书 G 清单：

- 普通 HTTP（absolute-form→origin-form、Host 合成、proxy 头清理、512KiB 大 Body、慢速 Body、origin-form 直连拒绝 400）
- HTTPS CONNECT（未知 Host raw tunnel + 字节原样；已知 LLM Host → FakeMitm 携 token/app payload/client-port/connection-id；global bypass 压过已知 endpoint；MITM down → known 502 fail-closed + unknown 照常透传；死目标 502；非法 authority 400）
- SSE chunking（间隔计时证明不缓冲）
- WebSocket（CONNECT 隧道内双向帧/ping-pong/close/subprotocol 逐字透传/extension 拒绝不剥离；plain-HTTP Upgrade 原生 WS + `websocket=true` 日志）
- 客户端取消（半途断开 → `connection.closed` + 字节计数，前端继续服务新请求）
- 上游断开（dummy Clash 拒绝 → 显式 502）
- TLS 错误保持验证（openssl 自签 origin：默认校验上下文**必须失败**、opt-out 成功且 DER 逐字节等于 origin 证书 —— raw tunnel 未做任何 MITM）
- 代理循环（CONNECT/plain HTTP 指向自身/mitm/保留端口 → 403 ×3 + 事件日志；upstream 撞端口、listen==mitm 配置拒绝；`auto`/`system` 拒绝）
- Gateway down 透传（见上 MITM down 用例）
- 归因（launch session → console_launch/authoritative 贯穿 MITM 头与日志；socket 归因 stub → best_effort；None → unknown 不猜测）
- 连接元数据（connection.open/decision/closed 同 ID、跨连接不同 ID、字节计数）

### 2.4 未改动但已验证共存

`addons/llm_interceptor.py` 对新增 `X-Agent-Router-Connection-Id` 头零感知（只读已知头），真实 mitmdump 烟雾确认门禁通过、无 `internal_connect_rejected`。

## 3. 测试命令与真实结果（本会话实际执行）

| 检查 | 命令（cwd=仓库根） | 结果 |
|---|---|---|
| 阶段基线抽查（动手前） | `uv run --extra dev --directory macos-agent-router-mvp pytest tests/test_endpoints_policy.py -q` | 13 passed |
| **本阶段新增套件** | `uv run --extra dev --directory macos-agent-router-mvp pytest tests/test_frontend_proxy.py` | **33 passed in 21.17s**（main() 改动后复跑 33 passed in 21.30s） |
| orchestrator 改动回归 | `… pytest tests/test_daemon_lifecycle.py tests/test_daemon_recovery.py tests/test_control.py tests/test_control_security.py tests/test_daemon_config.py tests/test_recovery.py` | **62 passed in 107.54s** |
| 归因/策略相关回归 | `… pytest tests/test_launch.py tests/test_discovery.py tests/test_process_info.py tests/test_endpoints_policy.py` | **21 passed in 0.15s** |
| 全仓收集无损坏 | `… pytest --collect-only -q` | 全部文件可收集（含新文件） |
| 配置错误路径 | 真实子进程 `python -m router.frontend --upstream auto …` | exit 2 + `configuration error: upstream must be explicit: http://host:port, socks5://host:port, direct:// or empty` |
| **烟雾 1**（真实子进程 CLI 接线） | 隔离 `AGENT_ROUTER_RUNTIME=/tmp/qq-fe-smoke`，`python -m router.frontend --reserved-ports 8787,18082` + urllib/curl 驱动 | frontend 监听 ✓；plain HTTP 200 + origin 内容 ✓；日志显示 `proxy_loop_blocked`→error_403（自身端口）、`unknown_endpoint`→error_502（死目标）、SIGTERM 退出码 0 |
| **烟雾 2**（真实 mitmdump + 真实 addon） | 真实 `mitmdump --set llm_require_internal_token=true -s addons/llm_interceptor.py` + frontend 子进程，CONNECT `api.anthropic.com:443` | `HTTP/1.1 200 Connection Established` ✓；frontend 日志 `decision gateway known_endpoint_mitm` ✓；addon 日志存在且 **0 条 `internal_connect_rejected`**（token 门禁通过）✓；两进程干净退出 |

调试脚本已清理（`/tmp/socks5_debug*.py`、`/tmp/qq-fe-smoke`、`/tmp/qq-fe-mitm` 已删除）。测试中发现并修复的问题全部在**测试侧**（raw_echo 源、SSE rest 字节扫描、DummySocks5 漏读 RFC 1929 VER 字节——frontend 发送方本身正确）。

## 4. NOT TESTED / BLOCKED（人工验收清单）

| 项 | 原因 | 人工步骤 |
|---|---|---|
| 真实 Clash upstream（HTTP/SOCKS 混合端口 7890）转发 | 无人值守不碰用户 Clash/网络 | 启动 daemon（`--upstream http://127.0.0.1:7890`）后 `curl -x http://127.0.0.1:18080 https://example.com`，核对走 Clash 且 `frontend.jsonl` decision=passthrough |
| 真实系统代理接管下的端到端流量 | 禁止改真实系统代理 | 隔离环境跑 `scripts/test_router_system_proxy.sh`（6 断言，阶段 0 已核对脚本） |
| 真实 Codex WS / Claude SSE 实机流量 | 需真实 Codex/Claude | `scripts/test_codex_ws_local.sh`（9 断言）、`scripts/test_codex.sh` |
| mitmdump TLS 终止后的完整 LLM 捕获/改写链路 | 属阶段 4（Gateway & Endpoint Routing）交付，本轮只验证到「frontend→真实 MITM 200 + token 门禁通过」 | 阶段 4 验收时以 mock gateway 联测 |
| upstream 经真实 SOCKS5（如 Clash socks 端口） | 测试用 dummy SOCKS5 | `--upstream socks5://127.0.0.1:<clash-socks>` 后同上 curl |
| macOS 真实 `lsof` socket 归因（非 stub） | 进程归属依赖真实 Agent 进程 | Console Launch 一个 Agent 后查 `frontend.jsonl` decision 的 `source=socket_attribution` |

## 5. 风险

1. **慢消费 15s 停滞截止（既有行为）**：client 方向沿用 `SOCKET_TIMEOUT=15s` 作为 sendall 背压截止——SSE/WS 下游停滞超过 15s 会断开；上游方向无超时（长连接语义）。为不破坏已验证实机脚本，本轮保留并记录，产品化（阶段 8）可改为可配置。
2. **loop 防护只覆盖 loopback 字面量**：CONNECT authority 写域名但该域名解析到 loopback 的场景不拦（代理环的主路径——直连自身端口——已全拦；DNS 形态留待阶段 5/7 按需增强，记录在案）。
3. **reserved_ports 依赖 orchestrator 传参**：单独裸跑 frontend 不传 `--reserved-ports` 时，gateway/control 不在按请求 loop 保护列表内（行为与旧版一致，启动配置校验不受影响）。
4. **`_mitm_tunnel` CONNECT 应答头之后的残余字节被丢弃**（既有行为）：mitmproxy 的 200 应答无 body，实际无影响；如未来 MITM 应答带数据需改为转发。
5. **authority 必须可解析**：direct egress 需要解析 CONNECT authority（既有行为）；测试中均以 127.0.0.1 作隧道目标规避 DNS。

## 6. 下一阶段依赖

- **阶段 3（Agent Launch）**：launch registry 字段形状未变，frontend 归因（`app_identity`）直接可用；`--launch-session-id` 每会话注入路径已由 orchestrator 既有 argv 支持。
- **阶段 4（Gateway）**：frontend→MITM 的 `X-Agent-Router-Connection-Id`/`X-Agent-Router-App` 头可作为 RequestLog.trace 与 RuntimeEvent.evidence 的关联键；`decision` JSONL（含 connection_id/endpoint_id/request_modified）即连接归因元数据来源。
- **阶段 5（System Proxy & SOCKS5 Frontend 18083）**：`_open_socks5_upstream` 可复用为 SOCKS5 upstream 客户端；新增 SOCKS listener 端口应加入 orchestrator 传给 frontend 的 `--reserved-ports` 列表；`PortsConfig.socks` 已就绪。
- **契约对拍（阶段 7）**：RuntimeEvent `source="frontend"` 事件可由 `connection.open/decision/connection.closed` JSONL 直接映射；`request_modified` 已在 decision 记录中。
- 完整套件由外部脚本统一运行；本轮实际新增 33 + 回归 83 个用例全绿，未发现对既有 131 套件的破坏（受影响子集均复跑通过）。
