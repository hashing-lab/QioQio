# 阶段 08 实施报告：网络兼容性、抗抖动 Watchdog、QUIC 边界与多代理共存

## 1. 目标与核心边界

阶段 08 围绕桌面/CLI AI Agent 在真实复杂网络环境中的稳定性、多代理共存安全性与协议诚实性展开升级，严格守住以下不可妥协红线：

1. **绝不覆盖用户对系统代理的手工修改**：接管期间一旦检测到外部进程或用户修改代理设置（例如切换至 `127.0.0.1:7890` Clash/Mihomo），系统代理状态机与 Watchdog 一律零写入让出（`ExternalConflictDetected` → `ExternalChange`）。
2. **绝不绕过 TLS 验证或 Certificate Pinning**：当下游应用拒绝自签根证书或触发证书固定失败时，仅归类为 `client_rejected_ca_or_pinned` 并建议/执行 `safe_passthrough_never_bypass_pinning`，绝不注入关闭校验逻辑。
3. **QUIC 指纹识别与 HTTP/3 MITM 解密严格分离**：基于 RFC 9001（QUIC v1）与 RFC 9369（QUIC v2）解耦解密 QUIC Initial 载荷并提取 JA4 `q` 指纹；明确不支持 HTTP/3 完整 MITM 解密，所有实时 UDP 流量一律原样透传（`mitmStatus = "passthrough_only"`）。
4. **上游代理切换 Connection Epoch 隔离**：动态修改上游配置递增 `upstream_epoch`（`establishedConnectionMigration = "not_supported_new_connections_only"`），已建立长连接保持原路由直至自然结束，绝不伪造“在线迁移已建立连接”。

---

## 2. 分模块落地情况

### 2.1 System Proxy 抗抖动 Watchdog（`crates/qioqio-platform/src/watchdog.rs` & `crates/qioqio-daemon/src/supervisor.rs`）

- 实现 `SystemProxyWatchdog`（`WatchdogConfig` / `WatchdogTickInput` / `WatchdogDecision`）：
  - **瞬态 RPC 错误免疫**：当 `rpc_probe_ok == false`（如瞬时 scutil/networksetup 探活超限）时返回 `IgnoreTransientRpcError` 并累计 `transientRpcErrors`，不误判外部冲突，不触发破坏性恢复。
  - **连续失败防抖 + 动作冷却窗口**：健康检查需连续失败达到 `failure_threshold`（默认 `3` 次）且距离上次恢复动作超过 `min_action_interval`（默认 `10s`）才触发 `TriggerSafeRestore`，避免单次采样毛刺引起反复恢复震荡。
  - **外部变更零覆盖让出**：接管活跃期若快照指纹与 `applied_fingerprint` 不一致且无瞬态 RPC 错误，立即返回 `ExternalConflictDetected`，由 `supervisor::evaluate_watchdog_tick` 将运行态平滑置为 `RuntimePhase::ExternalChange` 并写入恢复事件与诊断记录，保留用户当前代理设置（测试验证 `HTTPSPort == 7890` 完好保留）。

### 2.2 QUIC UDP 安全透传中继与指纹分类（`crates/qioqio-capture/src/quic_initial.rs` & `crates/qioqio-gateway/src/quic.rs`）

- **真实 UDP 透传与被动观测**：`QuicPassthroughRelay` 与 `QuicObserverRegistry` 对客户端 ↔ 上游 UDP 数据报执行逐字节透明转发，并异步将客户端侧首包投喂至 `QuicInitialAssembler` 提取 QUIC v1/v2 ClientHello（ALPN / SNI / JA3 / JA4 `q...`）。
- **精细化失败分类**：`inspect_packet_header`、`inspect_quic_datagrams` 与 `classify_feed_outcome` 明确区分：
  - `captured`（完成加密 Initial 重组并产出 ClientHello 指纹）
  - `incomplete`（等待后续 Initial 分片）
  - `insufficient_key_material`（Handshake / 0-RTT / 1-RTT Short Header 缺少会话密钥材料）
  - `unsupported_version`（非 QUIC v1/v2 长包头版本号，返回原始 `quicVersionRaw`）
  - `parse_failed`（长度截断或格式损坏）
- **历史契约与实时能力兼容**：保持 `current_runtime_quic_capability()` 对 `/api/fingerprints/profiles` 返回 `"unobservable"`（避免破坏历史强契约），同时在 `QuicCaptureCapability` 及 `GET /api/network/compatibility`、`POST /api/network/quic/inspect` 中单独暴露 `fingerprintStatus` 与 `mitmStatus: "passthrough_only"`。

### 2.3 TLS Pinning 安全策略与 Egress Profile（`crates/qioqio-gateway/src/{egress.rs,mitm.rs}` & `crates/qioqio-daemon/src/events.rs`）

- **`mitm_tls_failed` 结构化事件分类**：在 MITM 握手失败点记录 `host`、`port`、`app`、`classification`（`client_rejected_ca_or_pinned` / `unsupported_tls_version` / `handshake_timeout` / `tls_handshake_error`）和固定动作 `safe_passthrough_never_bypass_pinning`，经 `TlsCompatibilityTracker` 汇聚至 `/api/network/compatibility`。
- **`observed_ingress` 可选出站映射**：仅在用户显式将目标 `EgressTlsProfile` 配置为 `"observed_ingress"` 时，按 `IngressTlsInfo`（JA4 / TLS 版本 `"1.2"`/`"1.3"` / ALPN）映射匹配 wreq 浏览器模拟栈；未显式配置保持严格隔离，继续走标准原生 TLS 栈（`"standard"`）。

### 2.4 上游共存（HTTP / SOCKS5 / Direct）、Loop Guard 与 Epoch（`crates/qioqio-gateway/src/{config.rs,upstream.rs,frontend.rs}` & `crates/qioqio-daemon/src/control.rs`）

- **SOCKS5 客户端隧道（RFC 1928 / RFC 1929）**：新增 `UpstreamRoute::Socks5 { host, port, username, password }`，支持无认证及用户名密码协商、`UpstreamRoute::parse_probe_str`，且 `UpstreamRoute::display()` 与持久化快照永不泄露明文凭据。
- **动态 + 静态环路保护（Loop Guard）**：`control::loop_guard_ports` 聚合配置静态端口（`PortsConfig::service_ports()`）与运行期真实绑定的监听器端口（`control`、`frontend`、`mitm`），在直连与 `POST /api/network/upstream/probe` 中统一拦截回环至 QioQio 自身服务端口（IPv4/IPv6 loopback，`failureKind = "proxy_loop"`）。
- **精细化失败分类**：区分 `proxy_loop`、`dns_failed`、`connection_refused`、`timeout`、`upstream_auth_failed`（HTTP 407 / SOCKS5 鉴权失败）、`upstream_unreachable`。
- **`upstream_epoch` 标记**：在 `FlowRecord`、`RequestLog`、`FrontendServer::bind_with_upstream` 全链路贯通 `upstreamPath` 与 `upstreamEpoch`；通过 `PATCH /api/config` 更新上游时递增 `upstream_epoch` 并记录事件。

### 2.5 多维归因分级与前端监控面板（`crates/qioqio-platform/src/socket_process.rs`, `crates/qioqio-daemon/src/attribution.rs`, `app/src/`）

- 进程元数据只读补充 `ps -p <pid> -o lstart=,ppid=,args=` 采集 `ppid` 与 `signingIdentifier` 槽位。
- `ApplicationAttribution` 新增 `tier`（`verified` / `inferred` / `unknown`）与 `evidence: Vec<AttributionEvidenceItem>`。
- 前端升级 `RequestDrawer.tsx`、`cells.tsx` 与 `Diagnostics.tsx`（`NetworkCompatibilityPanel`），完整呈现 Watchdog 防抖状态、上游共存 + Epoch + 主动探测工具、QUIC 指纹/MITM 分离状态 + Hex 样本检视器、TLS Pinning 失败清单以及分平台实测覆盖表。

---

## 3. 分平台能力与实测覆盖说明（macOS vs Windows）

本仓库运行于 **macOS** 宿主环境，各平台真实能力与本轮验证边界严格如实披露如下：

| 平台 | 系统代理接管机制 | 进程归因机制 | QUIC 观测/透传 | 根证书策略 | 本轮实测状态 |
| :--- | :--- | :--- | :--- | :--- | :--- |
| **macOS** | `networksetup` / `scutil` + 事务型 Recovery Journal + CAS 零覆盖 + 抗抖动 Watchdog | Console Launch / CLI Wrapper / `lsof` / `netstat` + `ps (lstart/ppid/args)` / Network Extension audit token（若挂载） | 解耦 RFC 9001/9369 Initial 解密 + UDP Passthrough Relay（HTTP/3 MITM 一律 `passthrough_only`） | 受控显式引导安装，不静默提权写系统 Keychain | **已实测**：所有自动化单测与 daemon E2E 测试通过（使用 `FakeSystemProxyBackend` + `FakeClock` + `test_keychain` + loopback 套接字，绝未篡改宿主系统代理） |
| **Windows** | `WinINet` / 注册表 `InternetSettings` 规划契约（与 macOS 解耦声明） | `GetExtendedTcpTable` / IP Helper + `QueryFullProcessImageNameW` + AppContainer loopback 隔离说明 | 与 QUIC Initial 解析器共享（HTTP/3 MITM 同样禁止，一律透传） | Explicit User-Store / 非静默信任声明 | **`not_tested_on_macos_host`**：Windows 原生系统代理写入、Hook 注入与 WinINet/AppContainer 运行时行为未在 macOS 宿主上执行实测 |

---

## 4. 自动化验证门禁结果（全部离线执行，真实输出统计）

> 注：清理仓库内 `target/debug/incremental` 后以 `CARGO_INCREMENTAL=0 RUSTC_WRAPPER=` 完整复跑所有 Rust 门禁；前端在最终修改完成后复跑全部前端测试、类型检查与构建。

### 4.1 Rust Clippy 门禁

```text
CARGO_INCREMENTAL=0 RUSTC_WRAPPER= cargo clippy --workspace --all-targets --offline -- -D warnings
-> exit 0 (0 errors)
```

### 4.2 Rust Workspace 全量测试

```text
CARGO_INCREMENTAL=0 RUSTC_WRAPPER= cargo test --workspace --offline
-> exit 0 (合计: 702 passed; 0 failed; 1 ignored)
```

按 crate 明细：
- `qioqio-app` (`lib` + `bin`): **7 passed, 0 failed, 0 ignored**
- `qioqio-capture` (`lib`): **25 passed, 0 failed, 1 ignored**（`redirector::tests::manual_real_machine_probe` 需要本机真实安装官方 `Redirector.app`）
- `qioqio-cli` (`lib` + `bin` + `tests/cli.rs`): **16 passed, 0 failed, 0 ignored**
- `qioqio-contract` (`lib`): **35 passed, 0 failed, 0 ignored**
- `qioqio-core` (`lib`): **3 passed, 0 failed, 0 ignored**
- `qioqio-daemon` (`lib`: 101 + `cli_end_to_end`: 1 + `control_api`: 39 + `settings_timeout_wire`: 2 + `spawn_binary`: 3 + `takeover_recovery`: 11 + `upstream_scutil_wire`: 4): **161 passed, 0 failed, 0 ignored**
- `qioqio-gateway` (`lib`: 148 + `babeltele_gateway`: 12 + `gateway_proxy`: 29 + `ingress_fingerprint`: 3 + `middleware_hooks`: 1 + `network_compatibility`: 3 + `streaming_llm_ws`: 26 + `wreq_egress_adapter`: 5 + `wreq_egress_poc`: 4): **231 passed, 0 failed, 0 ignored**
- `qioqio-platform` (`lib`: 84 + `proxy_transaction`: 34): **118 passed, 0 failed, 0 ignored**
- `qioqio-policy` (`lib`: 80 + `evaluator_semantics`: 13 + `golden_fixtures`: 13): **106 passed, 0 failed, 0 ignored**
- Workspace Doc-tests: **0 passed, 0 failed, 0 ignored**

### 4.3 前端测试、类型检查与打包

```text
cd /Volumes/data/git/qioqio/app && bun test && ./node_modules/.bin/tsc --noEmit && pnpm build
-> exit 0:
   - bun test: 10 pass, 0 fail (32 expect() calls across 3 files)
   - tsc --noEmit: 0 errors
   - pnpm build (tsc && vite build): succeeded (2611 modules transformed, dist/ built in 2.92s)
```
