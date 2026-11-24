# Stage 11 — 生产网络接入、macOS 实测验证、归因性能优化与工程加固验收报告

> **完成日期**：2026-11-24  
> **实施模式**：在现有 Rust（`qioqio-contract` / `qioqio-platform` / `qioqio-capture` / `qioqio-gateway` / `qioqio-daemon` / `qioqio-cli`）+ Tauri 2 + React 19 架构上增量交付；Magpie（`/Volumes/data/git/magpie`）仅作只读架构对照参考，零运行时依赖、零 Go 运行时引入、零子进程调用。  
> **Git 提交策略**：依本阶段要求保留本地修改未执行 `git commit` / `git push`。

---

## 1. 真实 macOS System Proxy 生产接线

### 1.1 生产链路实现
- **内嵌 helper 增量编译与校验**：[scproxy.rs](file:///Volumes/data/git/qioqio/crates/qioqio-platform/src/scproxy.rs) 内嵌 [scproxy.swift](file:///Volumes/data/git/qioqio/crates/qioqio-platform/resources/scproxy.swift)（`SCPROXY_SWIFT_SOURCE`），通过 `embedded_source_sha256`、`resolve_for_production` 与 `ensure_embedded_helper` 将源代码 SHA-256 与二进制同步到 `<runtime>/bin/scproxy`（详见 [paths.rs](file:///Volumes/data/git/qioqio/crates/qioqio-daemon/src/paths.rs) 的 `scproxy_helper_file`）；自定义 runner 未构建 helper 时明确返回 `helper_not_built`（Control API 映射 HTTP 409）。
- **唯一事务入口**：[supervisor.rs](file:///Volumes/data/git/qioqio/crates/qioqio-daemon/src/supervisor.rs) 抽出共享 `execute_takeover_apply`，统一服务于启动参数 `--takeover` 与 [control.rs](file:///Volumes/data/git/qioqio/crates/qioqio-daemon/src/control.rs) 的接管端点，走完整的 `SystemProxyTransaction` + `recovery.json` CAS journal + Watchdog 路径。
- **测试隔离边界**：在 `ServeOptions` 中引入 `disable_system_proxy_backend`（默认 `false`），macOS 生产启动自动解析 `ScProxySystemProxyBackend::resolve_for_production`，而既有的 Control API `501` 契约测试通过显式关闭开关保留隔离性，绝不触碰宿主机真实系统代理。
- **Settings/Diagnostics 语义修正**：[settings.rs](file:///Volumes/data/git/qioqio/crates/qioqio-daemon/src/settings.rs) 清除过时的 `SystemProxy` `"not implemented"` 说明，与真实生产能力对齐。

### 1.2 验证结果
- [system_proxy_production.rs](file:///Volumes/data/git/qioqio/crates/qioqio-daemon/tests/system_proxy_production.rs)：`7 passed`（含 `scenario_01`–`scenario_10` 接管/恢复/外部变更不覆写/崩溃回滚，以及 `scenario_11_macos_production_wires_scproxy_and_compiles_embedded_helper_readonly` 使用本机真实 `swiftc` 编译内嵌 helper 并只读执行 `scproxy` `snapshot` 与 `active`）。
- 既有恢复/控制面回归：[takeover_recovery.rs](file:///Volumes/data/git/qioqio/crates/qioqio-daemon/tests/takeover_recovery.rs) `11 passed`、[control_api.rs](file:///Volumes/data/git/qioqio/crates/qioqio-daemon/tests/control_api.rs) `40 passed`。

---

## 2. QUIC 安全透传中继生产接线（零 HTTP/3 MITM 伪造）

### 2.1 生产链路实现
- **可优雅停机与可观测的中继核心**：[quic.rs](file:///Volumes/data/git/qioqio/crates/qioqio-gateway/src/quic.rs) 为 `QuicPassthroughRelay` 增加 `watch` 停机通知、`stop_and_wait()` 回收等待以及 `non_quic_packets`、`upstream_send_errors` 原子计数，并同步更新 [api.rs](file:///Volumes/data/git/qioqio/crates/qioqio-contract/src/api.rs) 的 `QuicRuntimeSnapshot`。
- **Daemon 托管与 Control API**：[main.rs](file:///Volumes/data/git/qioqio/crates/qioqio-daemon/src/main.rs) 与 [supervisor.rs](file:///Volumes/data/git/qioqio/crates/qioqio-daemon/src/supervisor.rs) 接入 `ServeOptions::{quic_relay_listen, quic_relay_upstream}` 及环境变量 `QIOQIO_QUIC_RELAY_LISTEN` / `QIOQIO_QUIC_RELAY_UPSTREAM`；`ListenerSet` 在关闭时通过 `stop_listeners()` 停止 QUIC 中继，并将实际绑定端口写入 `runtime-ports.json`。
- **控制面读写端点**：[control.rs](file:///Volumes/data/git/qioqio/crates/qioqio-daemon/src/control.rs) 新增并完善 `GET /api/network/quic`（`get_network_quic`）与 `POST /api/network/quic/relay`（`control_network_quic_relay`），强制 `127.0.0.1` loopback 监听与透传约束；明确保持 `http3_mitm_supported = false`，不做 HTTP/3 MITM 解密或伪造。

### 2.2 验证结果
- [quic_relay.rs](file:///Volumes/data/git/qioqio/crates/qioqio-gateway/tests/quic_relay.rs)：`6 passed`（覆盖 QUIC v1/v2 Initial 解析与 JA4 `q` 采集、分片 CRYPTO 重组、非 QUIC UDP 透传计数、并发客户端隔离、上游不可达安全降级与停机清理）。
- [quic_runtime.rs](file:///Volumes/data/git/qioqio/crates/qioqio-daemon/tests/quic_runtime.rs)：`2 passed`（覆盖 daemon 启动选项生命周期管理与 Control API 启停及非 loopback 拒绝）。

---

## 3. 进程归因性能优化与实测对比

### 3.1 瓶颈定位与优化设计
- **Stage 10 瓶颈原因**：旧 `MacosSocketProcessResolver` 对**每一次**请求都会同步调用 `PsProcessInfo.matches_start_time`（fork+exec `/bin/ps`），且未对同一 TCP 连接及并发短连接做跨请求或批量快照收敛，导致 Debug 下延迟 `P50 = 62.05 ms`、并发吞吐 `61.5 req/s`。
- **Stage 11.4 三层优化**：
  1. **Gateway 按连接缓存身份**：[frontend.rs](file:///Volumes/data/git/qioqio/crates/qioqio-gateway/src/frontend.rs) 中 `FrontendService` 增加 `cached_identity: Arc<OnceLock<AppIdentity>>` 与 `resolve_identity()`，同一 TCP Keep-Alive 连接只执行 1 次端口归因，后续请求零归因开销；[gateway_proxy.rs](file:///Volumes/data/git/qioqio/crates/qioqio-gateway/tests/gateway_proxy.rs) 新增 `keep_alive_connection_reuses_attribution_identity` 验证单连接 3 次请求仅调用 1 次 `identify()`、第 2 条连接独立调用第 2 次。
  2. **合并 socket 快照**：[socket_process.rs](file:///Volumes/data/git/qioqio/crates/qioqio-platform/src/socket_process.rs) 引入 50ms TTL 互斥合并快照（优先 `/usr/sbin/netstat -anv -p tcp`，解析 `epid`/`pid` 与 `ESTABLISHED` 优先态并过滤 `LISTEN`/`TIME_WAIT`/`self_pid`；未命中或失败时回退按监听端口收敛的 `lsof -nP -F pcn`）。
  3. **消除热路径 `/bin/ps` 与两级防 PID 复用缓存**：在工作区既有 `Cargo.lock` 中复用 `sysinfo = "0.36.1"`（零额外网络拉取），直接通过 `System::refresh_processes_specifics` 从内核读取 `start_time` / `parent` / `exe` / `cmd`（`ps_calls = 0`），并建立 Tier-1 `(listener_port, client_port)`（5s TTL / 512 容量）与 Tier-2 `(pid, start_time)`（30s TTL / 512 容量）两级防 PID 复用缓存及 `SocketResolverMetricsSnapshot` 指标。

### 3.2 真实 `qioqio-daemon` 子进程与真机归因基准实测
测试文件：[stage11_attribution_bench.rs](file:///Volumes/data/git/qioqio/crates/qioqio-daemon/tests/stage11_attribution_bench.rs)

1. **`MacosSocketProcessResolver` 真回环指标（`macos_socket_resolver_coalesced_and_cached_metrics`）**：
   - Part A（单条回环 socket 连续查询 100 次）：`lookups=100, port_cache_hits=99, pid_cache_hits=0, snapshot_refreshes=1, netstat_calls=1, lsof_calls=0, ps_calls=0, sysinfo_calls=101`。
   - Part B（预热 1 条后 16 条并发连接同步解析）：`lookups=17, port_cache_hits=0, pid_cache_hits=16, snapshot_refreshes=1, netstat_calls=1, lsof_calls=0, ps_calls=0, sysinfo_calls=18`。
2. **真实 `qioqio-daemon` 子进程代理性能（独立进程 PID，触发真实生产归因链路，最终代码后实测）**：

| 指标 | Stage 10 Debug 基线 | Stage 11 Debug 实测 | Stage 11 Release 实测（最终代码后） |
|---|---:|---:|---:|
| Keep-Alive 吞吐（4 连接 x 50 请求 = 200） | N/A | **2636.0 req/s** | **8619.7 req/s** |
| Keep-Alive P50 / P95 / P99 | 62.05 ms (P50) | **1.07 ms / 1.79 ms / 18.45 ms** | **0.34 ms / 0.51 ms / 5.39 ms** |
| 并发短连接吞吐（8 并发 x 20 新连接 = 160） | 61.5 req/s | **234.2 req/s** | **1181.9 req/s** |
| 并发短连接 P50 / P95 / P99 | — | **28.22 ms / 42.69 ms / 57.36 ms** | **6.24 ms / 11.27 ms / 12.29 ms** |

---

## 4. macOS 真实环境隔离验证与重大 Bug 修复

1. **Keychain `/usr/bin/security` 无 TTY 阻塞 Bug 发现与修复**：
   - **实测发现**：在 `manual_isolated_keychain_crud_probe` 首次实测时发现，macOS 上旧 [keychain.rs](file:///Volumes/data/git/qioqio/crates/qioqio-platform/src/keychain.rs) 执行 `/usr/bin/security add-generic-password -U -s <svc> -a <acct> -w`（不带 `-w` 参数值）会输出 `password data for new item:` 并直接从 `/dev/tty` 读密码，而非读取管道 `stdin`，导致无交互终端的 daemon 写入 Keychain 必然卡死直到 10 秒超时。
   - **生产修复**：改为 `/usr/bin/security -i` 交互脚本模式通过 `stdin` 发送 `add-generic-password -U -s "<quoted>" -a "<quoted>" -X <hex>`（先拒绝 `\n`/`\r`/`\0` 等控制字符注入，密钥绝不进入 `argv`、且可无损承载任意 JSON / 引号 / 特殊字符）。
   - **隔离真机复测**：`cargo test -p qioqio-platform --offline -- --ignored --nocapture` 在临时 service `QioQio.Stage11Probe.<pid>` 下完成明文密钥（`s11-probe-secret`）与 JSON token（`{"access_token":"tok_123","refresh_token":"ref_456"}`）完整 `save -> exists -> load -> delete -> !exists` 闭环，输出 `STAGE11_KEYCHAIN_PROBE status=ok`（退出自动清理）。
2. **隔离 CA 初始化与信任探针**：
   - 使用独立临时目录 `QIOQIO_HOME=/tmp/qioqio-s11-ca-...` 运行 `./target/release/qioqio-daemon ca init` 与 `ca info`：私钥 `qioqio-ca.key` 权限 `600`，`openssl x509` 校验 `subject=CN=QioQio Local CA`、`issuer=CN=QioQio Local CA` 10 年期自签证书合法；`manual_isolated_ca_probe` 输出 `fresh_present=false`、`fresh_trust=Unknown(...)`；非信任 CA Pinning 拒收与 passthrough 降级由 [network_compatibility.rs](file:///Volumes/data/git/qioqio/crates/qioqio-gateway/tests/network_compatibility.rs) `stage08_tls_wire_impersonation_observed_ingress_and_pinning_passthrough` 验证通过。
3. **只读 Redirector 原生能力探针**：
   - 运行 `cargo test -p qioqio-capture --features mitmproxy-native --offline -- --ignored --nocapture`，`manual_real_machine_probe` 通过，采集到真实状态：`bundle_exists=true, bundle_version=Some("2.0"), signature_valid=Some(true), team_identifier=Some("S8XHQB96PW"), extension_state=activated enabled` → `status = Ready { version: "2.0" }`。
4. **打包安装与卸载演练**：
   - [uninstall-drill.sh](file:///Volumes/data/git/qioqio/packaging/tests/uninstall-drill.sh)：**PASS=59 FAIL=0**。
   - 隔离 `HOME=/tmp/...` 与 `QIOQIO_DAEMON_DIR_OVERRIDE` 下执行 [install-daemon.sh](file:///Volumes/data/git/qioqio/packaging/install-daemon.sh) `--apply --no-start` 与 `--apply --upgrade --no-start`，LaunchAgents plist 通过 `plutil -lint` 校验、`--upgrade` 保留 `runtime/` 与 Keychain 凭据并备份旧二进制，退出码均为 `0`。

---

## 5. 工程加固清单

1. **CI 工作流**：新增 [.github/workflows/ci.yml](file:///Volumes/data/git/qioqio/.github/workflows/ci.yml)，覆盖 `cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace`、`cargo test -p qioqio-capture --features mitmproxy-native`、`uninstall-drill.sh` 以及前端 `bun test` + `npm --prefix app run build`。
2. **清理 3 个未使用依赖告警**：移除 [qioqio-contract/Cargo.toml](file:///Volumes/data/git/qioqio/crates/qioqio-contract/Cargo.toml) 的 `thiserror`、[qioqio-policy/Cargo.toml](file:///Volumes/data/git/qioqio/crates/qioqio-policy/Cargo.toml) 的 `qioqio-core` 与 [app/src-tauri/Cargo.toml](file:///Volumes/data/git/qioqio/app/src-tauri/Cargo.toml) 的 `qioqio-contract`，工作区 Clippy 达成零 manifest 与零代码告警。
3. **桌面壳 CSP 与运行时路径加固**：
   - [tauri.conf.json](file:///Volumes/data/git/qioqio/app/src-tauri/tauri.conf.json) 将 `"csp": null` 收紧为仅允许 `'self'` 与 loopback HTTP/WS（`http://127.0.0.1:*`、`http://localhost:*`、`ws://127.0.0.1:*`、`ws://localhost:*`）。
   - [app/src-tauri/src/lib.rs](file:///Volumes/data/git/qioqio/app/src-tauri/src/lib.rs) 中 `runtime_state_dirs()` 优先读取 `QIOQIO_HOME/runtime/router/state`，移除遗留 `../../../macos-agent-router-mvp/.runtime/router/state` 兜底路径并补充单测 `runtime_state_dirs_prioritizes_qioqio_home_without_legacy_fallback`。
4. **`settings.retries` 与 `settings.concurrency` 真实接线**：
   - [config.rs](file:///Volumes/data/git/qioqio/crates/qioqio-gateway/src/config.rs) `Limits` 增加 `max_concurrent_requests` 与 `upstream_connect_retries`；
   - [upstream.rs](file:///Volumes/data/git/qioqio/crates/qioqio-gateway/src/upstream.rs) `UpstreamConnector::with_connect_retries` 在 `connect_tcp_classified` **仅针对预发送阶段瞬时 `Unreachable`/`Timeout`** 做带退避重试（绝不重试 DNS 失败、环路、认证、HTTP 403/407 拒绝或已发送请求体的响应错误），并附单测验证；
   - [frontend.rs](file:///Volumes/data/git/qioqio/crates/qioqio-gateway/src/frontend.rs) 通过 `Semaphore` 限制在途 `handle_http` / `handle_connect` 并发上限，并由 [gateway_proxy.rs](file:///Volumes/data/git/qioqio/crates/qioqio-gateway/tests/gateway_proxy.rs) 的 `max_concurrent_requests_caps_simultaneous_inflight_requests` 验证同时在途并发水位 `<= 2`；
   - [supervisor.rs](file:///Volumes/data/git/qioqio/crates/qioqio-daemon/src/supervisor.rs) 提供 `derive_limits(retries, concurrency)`（分别钳位 `0..=5` 与 `1..=512`）写入网关与 `UpstreamConnector`；[Settings.tsx](file:///Volumes/data/git/qioqio/app/src/pages/Settings.tsx) 替换原只读占位为真实可编辑选择器，并明确说明 `telemetry` 仅本地持久化、daemon 无任何外发遥测。

---

## 6. 终期验证门禁总表（全部在最终代码改动后重新执行）

| 验证项 | 执行命令 | 实测结果 |
|---|---|---|
| Rust 格式 | `cargo fmt --all -- --check` | **通过（exit 0，零差异）** |
| Rust Clippy | `CARGO_INCREMENTAL=0 RUSTC_WRAPPER= cargo clippy --workspace --all-targets --offline -- -D warnings` | **通过（exit 0，零告警、零 unused_dependencies）** |
| 全工作区 Rust 测试 | `CARGO_INCREMENTAL=0 RUSTC_WRAPPER= cargo test --workspace --offline` | **742 passed; 0 failed; 3 ignored**（`app`: 8, `capture`: 25+1ign, `cli`: 16, `contract`: 36, `core`: 3, `daemon`: 184, `gateway`: 241, `platform`: 123+2ign, `policy`: 106） |
| 原生 Redirector Feature 测试 | `CARGO_INCREMENTAL=0 RUSTC_WRAPPER= cargo test -p qioqio-capture --features mitmproxy-native --offline` | **35 passed; 0 failed; 1 ignored** |
| macOS 隔离真机探针 | `cargo test -p qioqio-platform --offline -- --ignored --nocapture` & `cargo test -p qioqio-capture --features mitmproxy-native --offline -- --ignored --nocapture` | **3 passed（CA 只读探针 + Keychain 隔离 CRUD + Redirector 只读探测）** |
| Release 性能基准 | `CARGO_INCREMENTAL=0 RUSTC_WRAPPER= cargo test --release -p qioqio-daemon --offline --test stage11_attribution_bench -- --nocapture` | **2 passed; 0 failed**：Keep-Alive `8619.7 req/s` (`P50=0.34ms`, `P95=0.51ms`, `P99=5.39ms`)；短连接 `1181.9 req/s` (`P50=6.24ms`, `P95=11.27ms`, `P99=12.29ms`) |
| 前端单测与打包 | `cd app && bun test && npm run build` | **19 pass; 0 fail**（63 expect）；`tsc && vite build` 零错误 |
| 打包卸载演练 | `bash packaging/tests/uninstall-drill.sh` | **PASS=59 FAIL=0** |

---

## 7. 诚实边界与明确延期项（NOT IMPLEMENTED / NOT TESTED）

以下能力按阶段范围明确不实现或受真实环境安全约束未自动化修改宿主机：
- **明确延期（非本阶段目标）**：Gateway 内置 Tool Calling Runtime、QioQio Tool Execution Runtime、自建 MCP Hub、Prompt 模拟 Tool Calling、完整 HTTP/3 MITM 解密、Windows 原生接管实现。
- **未触碰真实宿主机状态**：未执行修改真实宿主机 `scutil`/系统代理的写入命令，未向真实用户系统信任库安装根证书，未对 `/Volumes/data/git/magpie` 做任何修改。
- **外部付费订阅真号**：第一批适配器认证与额度逻辑全部经本地 Mock HTTP Server、RFC/JWT 夹具与协议单测严格验证，未在无测试账号条件下对第三方线上账号发起真实登录测试。
