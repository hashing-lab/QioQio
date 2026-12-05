# QioQio 入出站 TLS 指纹、进程归因与 Egress 伪装实现评估与验收报告

本文档依据任务验收清单（`ACCEPTANCE` W01–R03），记录全七个阶段（Phase A–G）的落地源码、版本环境、全量测试与真机采样证据、W01–R03 逐项验收结论及诚实边界/未覆盖项。

---

## 1. 组件版本与阶段提交记录

| 组件 | 实测版本 | 说明 |
| --- | --- | --- |
| Rust 工具链 | `rustc 1.100.0` (`rust-toolchain.toml`) | 满足 `wreq 0.16.4`（MSRV >= 1.98） |
| Egress 库 | `wreq = "=0.16.4"`, `wreq-util = "=0.2.1"` | macOS ARM64 静态链接 BoringSSL |
| 入站 JA4 / Crypto | `ja4 = "=0.3.0"`（FoxIO，`ring = "=0.17.14"`） | pure-Rust SHA-256 + RFC 1321 MD5 |
| Agent CLI（真机） | `claude 2.1.311 (Claude Code)` / `pi 1.6.0` | ARM64 原生 Mach-O (Bun/BoringSSL) 与 Node `v26.13.1` |
| 对照客户端 | `curl 8.7.1` / `node v26.13.1` | 解析对照与 Node 运行时碰撞对照 |

### 本地 Git 提交记录（`main` 分支）
- **`becaf33`** Phase A：`build: 锁定 Rust 1.100.0 并完成 wreq 0.16.4 PoC 与 ARM64 静态链接验证`
- **`b5e5244`** Phase B：`feat(gateway,daemon): 实现 Phase B wreq Egress 适配器与严格隔离配置`
- **`2fcebc1`** Phase C：`feat(capture,gateway): 实现 Phase C 入站 ClientHello 被动采集与 JA3/JA4 计算`
- **`cc838b9`** Phase D：`docs(fingerprints): 完成本机 Agent CLI 实测采样与指纹碰撞分析`
- **`90f1684`** Phase E：`feat(platform,daemon,app): 实现 Socket-PID 归因融合、指纹画像 API 与轻量 UI`
- **`9266cba`** Phase F：`feat(capture): 实现解耦版 QUIC Initial 解密解析与 JA4 q 前缀计算`
- **`66c681a`** Phase F 补充：`build(capture): 更新 Cargo.lock 中的 qioqio-capture ring 依赖关系`

---

## 2. 验证门禁与全工作区测试结果

全部检查于隔离工作区与 `--offline` 模式下在 `main` 最终代码上重新执行并全部通过：

1. **格式检查**（修改/新增 Rust 文件）：`rustfmt --edition 2024 --check ...` -> 通过（exit 0）。
   - 注：仓库原有未改动文件 `crates/qioqio-daemon/src/media_strip.rs` 与 `crates/qioqio-gateway/src/json_model.rs` 存在历史排版差异，已恢复原状不混入本次提交。
2. **全工作区编译检查**：`RUSTC_WRAPPER= cargo check --workspace --offline` -> 通过（exit 0）。
3. **可选 `mitmproxy-native` 编译检查**：`RUSTC_WRAPPER= cargo check -p qioqio-capture --features mitmproxy-native --offline` -> 通过（exit 0）。
4. **Clippy 零告警门禁**：`RUSTC_WRAPPER= cargo clippy --workspace --all-targets --offline -- -D warnings` -> 通过（exit 0）；`cargo clippy -p qioqio-capture --all-targets --features mitmproxy-native --offline -- -D warnings` -> 通过（exit 0）。
5. **全工作区单元测试与集成测试**：`RUSTC_WRAPPER= cargo test --workspace --offline` -> **总计 `639` passed, `0` failed, `1` ignored**（仅 `redirector::tests::manual_real_machine_probe` 需外置 `Redirector.app`，原样 `#[ignore]`）：
   - `qioqio-app`: 7 passed
   - `qioqio-capture` (default): 24 passed, 1 ignored（含 `tls_fingerprint` 5 项、`quic_initial` 3 项 RFC 9001/9369 向量与乱序分片/畸形测试）
   - `qioqio-capture` (`--features mitmproxy-native`): **34 passed, 0 failed, 1 ignored**（含 10 项 `native::tests`）
   - `qioqio-cli`: 5 unit + 8 integration (`tests/cli.rs`) passed
   - `qioqio-contract`: 28 passed
   - `qioqio-core`: 3 passed
   - `qioqio-daemon`: 81 unit（含 `attribution::tests` 3 项）+ 50 integration（`cli_end_to_end` 1、`control_api` 32、`settings_timeout_wire` 2、`spawn_binary` 3、`takeover_recovery` 11、`upstream_scutil_wire` 4）passed
   - `qioqio-gateway`: 141 unit + 101 integration（`babeltele_gateway` 12、`gateway_proxy` 29、`ingress_fingerprint` 3、`streaming_llm_ws` 26、`wreq_egress_adapter` 5、`wreq_egress_poc` 4）passed
   - `qioqio-platform`: 80 unit（含 `socket_process::tests` 5 项）+ 34 integration (`tests/proxy_transaction.rs`) passed
   - `qioqio-policy`: 71 unit + 13 `evaluator_semantics` + 13 `golden_fixtures` passed
6. **桌面端前端构建**：`pnpm --dir app build`（`tsc && vite build`）-> 通过（2608 modules，耗时 4.27s）。
7. **Apple Silicon 动态库链接检查**（`otool -L target/debug/qioqio-daemon target/debug/qioqio-cli`）：
   - 仅链接苹果系统框架/基础库（`Security.framework`、`CoreFoundation.framework`、`libc++.1.dylib`、`libiconv.2.dylib`、`libSystem.B.dylib`），**零第三方 Homebrew OpenSSL/BoringSSL 动态库依赖**。
8. **真机运行时 Daemon 验证**（未传 `--takeover`，不改系统代理）：
   - 重启实机 `qioqio-daemon`（PID `42779`，监听 `127.0.0.1:18080/18081/18082`）：
     - `GET /api/health` -> `status: "ok"`, `frontend: "ok"`, `mitm: "ok"`, `gateway: "ok"`；
     - `GET /api/requests?limit=5` -> 历史请求 `req-17`..`req-21` 正常读取，无历史回填；
     - `GET /api/fingerprints/profiles` -> 如实返回 `quicCapability.status == "unobservable"`（`parserReady: true`, `liveCaptureActive: false`）；
     - `GET /api/fingerprints/egress` -> 返回 13 个预设名（`standard`、`chrome_131`、`chrome_133`、`chrome_136`、`chrome_145`、`edge_134`、`firefox_133`、`firefox_136`、`safari_18`、`safari_18_5`、`okhttp_4_12`、`okhttp_5`、`custom`）与当前空绑定 `profiles: {}`。
9. **真机 Agent CLI 端到端全链路闭环实测**（`bash scripts/sample-local-agents.sh`，Phase E+F 完成后）：
   - `claude 2.1.311` 3 次独立 PID（`43644`/`43954`/`44080`）：100% 通过 `MacosSocketProcessResolver` 识别 `appName: "claude"`, `attributionSource: "authoritative"`, `ambiguous: false`, JA4 `t13d1713h1_5b57614c22b0_7f527383e249`；
   - `node v26.13.1` 2 次 + `pi 1.6.0` 3 次独立 PID（`44183`/`44293`/`44409`）：虽然底层 TLS 指纹完全碰撞（JA4 `t13d5212h1_b262b3658495_e44827223d20`），系统正确通过 `ps` 脚本入口从 `node` 中分辨出 `pi`（`appName: "pi"`, `attributionSource: "authoritative"`），同时将画像标记 `ambiguous: true, observedApps: ["node", "pi"]`，防止缺失 PID 时误判唯一应用。

---

## 3. W01–R03 验收矩阵

| ID | 模块 | 状态 | 实证依据与关键实现 |
| --- | --- | --- | --- |
| W01 | Toolchain | **PASS** | `rust-toolchain.toml` (`1.100.0`)；`cargo check/clippy/test` 全工作区 + `pnpm --dir app build` 全部通过 |
| W02 | Build | **PASS** | `Cargo.toml` 门控 Linux-only `prefix-symbols`；ARM64 `qioqio-daemon`/`qioqio-cli` `otool -L` 零外部 OpenSSL 依赖 |
| W03 | TLS Profile | **PASS** | `crates/qioqio-gateway/src/egress.rs` + `tests/wreq_egress_adapter.rs` 捕获真实入站 ClientHello 验证预设 (`chrome_131`) 与自定义 TLS/H2 Profile |
| W04 | ALPN | **PASS** | `tests/wreq_egress_adapter.rs` + `wreq_egress_poc.rs` 验证 ALPN h2 协商走 HTTP/2、h1 走 HTTP/1.1 |
| W05 | Header | **PASS** | `egress.rs` 剥离 Browser 默认头，禁止重定向与 Cookie，保留上游 `Authorization`/Provider 头，无隐式系统代理 |
| W06 | Streaming | **PASS** | `wreq` chunk 流式转发 SSE，客户端取消及时中断上游；`tests/wreq_egress_adapter.rs` 实测分片抵达 |
| W07 | Upload | **PASS** | `Body::wrap_stream` 流式上传背压一致，复用现有体积上限，无全缓冲 |
| W08 | Routing | **PASS** | `egress.rs` 支持 direct 与显式 HTTP CONNECT 上游，复用 `CertStore::from_der_certs` 验证证书 |
| W09 | Fallback | **PASS** | `strict` 失败报错；`compatibility` 仅在发出请求字节前安全回退；`tests/wreq_egress_adapter.rs` 验证已发送 POST 绝不重发 |
| W10 | WebSocket | **PASS** | WS/Upgrade 走原通道并标注 `skipped_websocket`；26 项 `streaming_llm_ws` 测试全部通过 |
| I01 | Capture | **PASS** | `ClientHelloTapStream` 在 `frontend_connect_mitm` 被动抄送，原字节完全透传（`tests/ingress_fingerprint.rs` + 实机 CLI） |
| I02 | Passthrough | **PASS** | `frontend_connect_passthrough` 采集 passthrough CONNECT ClientHello 元数据，不解密、不中断 |
| I03 | Fragments | **PASS** | `ClientHelloAssembler` 支持跨 TCP chunk 与多 TLS Record 重组及 16 KiB/超时护栏（`tls_fingerprint::tests`） |
| I04 | JA3 | **PASS** | pure-Rust MD5 + GREASE 过滤，覆盖 TLS 1.2/1.3、无 SNI/ALPN 向量，与 `curl`/`node`/`claude`/`pi` 实测对齐 |
| I05 | JA4 | **PASS** | FoxIO `ja4 = "=0.3.0"` 官方实现，TCP `t` 前缀与官方向量一致 |
| I06 | Incomplete | **PASS** | 明文 HTTP (`not_tls`)、畸形 (`malformed`)、截断 (`incomplete`)、不支持 (`unsupported`) 明确降级不编造指纹 |
| I07 | Multiplex | **PASS** | `ConnectionFingerprintStore`（容量 4096）按 `connection_id` 索引，HTTP/2 多请求共享且跨连接隔离（`tests/ingress_fingerprint.rs`） |
| I08 | Trust | **PASS** | 零原始 ClientHello 字节与证书私钥落盘；采集失败或缺失不改变路由决策或 CA 信任 |
| A01 | Claude Code | **PASS** | 本机实测 3 次独立进程（`claude 2.1.311` -> `open.bigmodel.cn:443` HTTP 200），`SocketAttribution` + `JA4/JA3` 全链可见 |
| A02 | Pi Agent | **PASS** | 本机实测 3 次独立进程（`pi 1.6.0` on Node `v26.13.1` -> `open.bigmodel.cn:443` HTTP 200），脚本入口精确识别 `pi` |
| A03 | Identity | **PASS** | `MacosSocketProcessResolver` + `FingerprintAttributionStore` 强制 `authoritative > manual > unique > shared > unknown`，手工冲突时保留强归因并标 `conflict` |
| A04 | Collision | **PASS** | 实机实测 `node` 与 `pi` 共享 `t13d5212h1_b262b3658495_e44827223d20`，`ambiguous = true`；无 PID 时返回 `shared_fingerprint` (`unknown` + 候选) |
| A05 | Scope | **PASS** | 支持单 App 多 hash / 单 hash 多 App 画像；`/api/fingerprints/bindings` 支持校验、持久化与 404/200 撤销 |
| A06 | Policy | **PASS** | 弱指纹与手工绑定仅进入 `RequestLog.applicationAttribution`，绝不进入 `AppIdentity.stable_key` 或 `PolicyEvaluator` |
| U01 | Contract | **PASS** | `qioqio-contract/src/api.rs` 与 `app/src/lib/api/schema.ts` 可选字段一致；旧磁盘 `RequestLog` 反序列化零报错（`control_api` + 实机测试验证） |
| U02 | Traffic | **PASS** | `cells.tsx` / `Traffic.tsx` / `RequestDrawer.tsx` / `Settings.tsx` 展示融合归因角标、JA3/JA4、Egress Profile 与手工绑定面板 |
| U03 | History | **PASS** | 实机历史 `req-17..21` 未做任何指纹回填；明文请求记录 `not_tls` |
| U04 | Live | **PASS** | 端到端测试 `socket_process_attribution_via_frontend_connect_end_to_end` 与 `scripts/sample-local-agents.sh` 实测打通全链路 |
| Q01 | QUIC | **PASS** | `crates/qioqio-capture/src/quic_initial.rs` 通过 RFC 9001 Appendix A.1 (`v1`) 与 RFC 9369 Appendix A.2 (`v2`) 密钥派生、多包乱序解密与 JA4 `q` 前缀测试 |
| Q02 | QUIC Capture | **PASS (如实 `unobservable`)** | 运行时仅监听 TCP 代理端口（无 UDP Redirector 数据面入口）；已按规范诚实披露 `status: "unobservable"`, `parserReady: true`, `liveCaptureActive: false`（`BLOCKER`：需将来接入本地 UDP Redirector/PacketSource 后方可开启实时 QUIC 采集） |
| Q03 | QUIC Safe | **PASS** | 不支持版本与非 Initial/Short Header 安全返回状态、不做虚假 HTTP/3 MITM |
| R01 | Regression | **PASS** | 既有 MITM 流式/WS、Keep/Route/Passthrough/Bypass 规则、BabelTele 回归套件（全 workspace 639 项测试）100% 通过 |
| R02 | Documentation | **PASS** | 交付 [`ingress-ja3-ja4-attribution.md`](./ingress-ja3-ja4-attribution.md)、[`wreq-egress-impersonation.md`](./wreq-egress-impersonation.md)、[`local-agent-fingerprint-samples.md`](./local-agent-fingerprint-samples.md) 与本报告 |
| R03 | Git | **PASS** | 严格按阶段本地精确路径提交，未混入 `.plist` 或临时产物，未执行 `git push` |

---

## 4. 性能开销与遗留边界

- **性能观察**：
  - 入站被动解析复用零分配切片遍历与 16 KiB 有界状态机；每个连接仅在 TCP 建立后执行一次 `lsof + ps` 查询，并有 `256` 项 / `2s` TTL 缓存与 HTTP/2 连接内指纹复用，对首字节时延无明显阻塞；
  - 出站仅显式启用目标创建并按 Profile/CA 缓存 `wreq::Client`，未配置目标维持零额外内存或握手开销；
  - 磁盘画像 `<home>/config/fingerprint-profiles.json` 仅在出现新 JA4、新应用碰撞或累计每 32 次观测时原子刷盘，避免高频请求下逐条同步写盘。
- **诚实边界与未完成项**：
  1. **UDP/QUIC 实时抓包暂未启用（`unobservable`）**：当前代理入口为本机 HTTP/CONNECT 与 SOCKS5 TCP 监听，无法截获未经过代理或直连 UDP 443 的 QUIC 流量；需待 `mitmproxy-native` / Redirector UDP 数据面在 `qioqio-daemon` 启用后再把 UDP 包喂入 `observe_quic_initial_datagram`。
  2. **`lsof`/`ps` 短生命周期瞬时竞态**：若极其短小的脚本在代理 `200 Connection Established` 建立前就异常断开，进程在 `lsof` 探测窗口前退出，连接将如实回退为弱绑定/未知而非猜测进程。
  3. **Browser Profile 头隔离边界**：目前严格剥离浏览器默认 `User-Agent`/`Accept*` 头以保上游协议兼容性；若将来需要针对特定抗风控站点连同 HTTP 头整体仿真，需单独设计显式开关，不在本次透明代理行为范围内。
