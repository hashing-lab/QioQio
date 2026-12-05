# 入站 TLS 指纹采集、本机进程归因融合与 QUIC Initial 架构说明

本文档说明 QioQio 入站客户端 TLS 指纹（JA3 / JA4）采集、macOS 本机 Socket-to-PID 归因融合存储、解耦 QUIC Initial 解析以及政策安全隔离设计。

---

## 1. 被动入站 ClientHello 采集与解析

### 1.1 抓包点与零副作用边界
- **Frontend CONNECT + MITM（`frontend_connect_mitm`）** 与 **Frontend CONNECT 透传（`frontend_connect_passthrough`）**（`crates/qioqio-gateway/src/frontend.rs`、`crates/qioqio-gateway/src/fingerprint.rs`）：
  - 在 `200 Connection Established` 交付客户端之后，由 `ClientHelloTapStream` 以只读旁路形式复制首条 TLS ClientHello 字节至状态机，原始网络字节**原封不动**送入内部 MITM TLS 握手或 Raw Tunnel 转发器，绝不改写或阻断握手。
- **Frontend 明文 HTTP（`frontend_http_plain`）**：
  - 如实写入 `captureStatus = "not_tls"`，`ja3` / `ja4` 保持缺席（不编造伪指纹）。
- **零原始握手落盘**：
  - 仅持久化元数据 `IngressTlsInfo`（`ja4`、`ja3`、`ja3Raw`、`tlsVersion`、`alpn`、`sniPresent`、`captureStatus`、`capturePoint`、`transport`、`observedAt`、`parserVersion`），绝不写入原始 ClientHello 字节流或私钥材料。

### 1.2 分片重组、GREASE 处理与标准算法
- 模块：`crates/qioqio-capture/src/tls_fingerprint.rs`
- **`ClientHelloAssembler`**：
  - 支持跨多个 TCP chunk 及多个 TLS Handshake Record 的 ClientHello 重组；
  - 有界上限 `16 KiB` + 首字节快速判定（`0x16` + TLS major version）与显式超时/未收齐状态降级：`captured` / `not_tls` / `incomplete` / `malformed` / `unsupported` / `timeout` / `not_observed`。
- **JA3（pure-Rust RFC 1321 MD5）**：
  - 按 `TLSVersion,Ciphers,Extensions,EllipticCurves,EllipticCurvePointFormats` 拼装 `ja3Raw` 并过滤标准 GREASE 值，计算标准 32 位小写 hex MD5；支持无 SNI / 无 ALPN / TLS 1.2 / TLS 1.3。
- **JA4（FoxIO `ja4 = "=0.3.0"`，pure-Rust + `ring` SHA-256）**：
  - 复用 FoxIO `ja4::Ja4` 官方实现，生成标准 `10_12_12` 格式（TCP 前缀 `t`，QUIC 前缀 `q`），包含协议版本、SNI 标志（`d` / `i`）、剔除 GREASE 后的 cipher/extension 计数、ALPN 双字符以及排序后列表的截断 12 位 SHA-256。

### 1.3 HTTP/2 多路复用与有界连接存储
- **`ConnectionFingerprintStore`**（`crates/qioqio-gateway/src/fingerprint.rs`）：
  - 以有界容量 `4096`（超时与 FIFO/LRU 清理）按 `connection_id` 索引单条客户端连接的 `IngressTlsInfo`；
  - 同一条客户端 HTTP/2 连接上的多条并发/串行请求共享一致的 `ingress_tls`，不同连接（如 `h2` vs `http/1.1`）严格隔离互不串扰。

---

## 2. 本机 Socket -> PID 解析与融合归因

### 2.1 只读进程解析器（`crates/qioqio-platform/src/socket_process.rs`）
- `SocketProcessResolver` 提供两类实现：
  - `MacosSocketProcessResolver`：通过只读 `/usr/sbin/lsof -nP -F pcn -iTCP:<client_port> -sTCP:ESTABLISHED`（精确匹配 `local_port == client_port` 且排除 daemon 自身 `self_pid`）与 `/bin/ps -p <pid> -o lstart=,args=` 获取对端 PID、UTC `start_time` 与入口脚本；
  - `FakeSocketProcessResolver` / `NoopSocketProcessResolver`：供测试确定性注入与隔离场景使用。
- **隐私与准确性设计**：
  - 支持对解释器（`node`、`bun`、`deno`、`python*`、`env`）抽取 `script_path` 并将 `@earendil-works/pi-coding-agent` 规范化为 `pi`，从通用 `node` 进程中区分 Agent；
  - 绝不把命令行提示词参数（如 `-p ...`）或密钥参数序列化进契约字段；
  - 内置 `256` 项 / `2s` TTL 有界缓存并在命中时校验 `PsProcessInfo::matches_start_time`，防止 PID 复用误归因。
- 通过 `SocketIdentityResolver` 注入 `FrontendDeps.resolver`（替换历史 `UnknownIdentityResolver`），并在 `FlowRecord` 上携带 `identity_source`、`identity_confidence`、`identity_key`、`client_pid`。

### 2.2 融合优先级、碰撞检测与冲突保留（`crates/qioqio-daemon/src/attribution.rs`）
- 持久化文件：`<home>/config/fingerprint-profiles.json`（`0600` 原子写入）。
- 严格融合顺位（`observe_and_fuse`）：
  1. **`authoritative`**：当存在非 `Unknown` 的强本地归因（Socket->PID / ConsoleLaunch / CliWrapper / NetworkExtension）时始终采用。同时把 `(ja4, strong_app)` 记入 `profiles`；若当前配置有指向其他应用的 `manual_binding`，保留强归因并设置 `conflict = true`。
  2. **`manual_binding`**：无强本地归因时，若用户对该 JA4 存在显式手工绑定，采用该绑定（标注弱辅助、非权威）。
  3. **`unique_fingerprint`**：当某 JA4 仅在唯一非 `unknown` 应用上被强归因观测到过且未发生碰撞时，给出弱特征推断（`appId = None`，仅展示标注）。
  4. **`shared_fingerprint`**：同一 JA4 曾被 >=2 个不同应用/运行时共享观察（例如本机实测 `node v26.13.1` 与 `pi 1.6.0`），画像标记 `ambiguous = true`；缺失 PID 时拒绝伪造唯一归因，输出 `appName = "unknown"` 并列出 `candidateApps`。
  5. **`unknown`**：未获得强 PID、手工绑定与历史画像。
- **规则与权限隔离硬边界**：
  - `AppIdentity::stable_key()` 与 `PolicyEvaluator::evaluate()` **绝不**消费 JA3/JA4、`unique_fingerprint` 或 `manual_binding`，弱指纹无法触发策略路由、改写或免检放行。

---

## 3. Control API、旧记录兼容与桌面 UI

- **Control API（`crates/qioqio-daemon/src/control.rs`）**：
  - `GET /api/fingerprints/profiles`：返回观测画像 `profiles`、手工绑定 `manualBindings` 与运行时 QUIC 能力声明 `quicCapability`；
  - `PUT /api/fingerprints/bindings`：校验规范 `10_12_12` 小写 JA4（`t`/`q`/`d` 前缀）与 `appName` 后 upsert 并 `0600` 原子落盘；
  - `DELETE /api/fingerprints/bindings/{ja4}`：撤销指定绑定（不存在返回 `404`）。
- **向后兼容**：
  - `RequestLog` 新增可选字段 `ingressTls`、`egressTlsProfile`、`applicationAttribution`，全部带 `#[serde(default)]`；历史磁盘 JSON 缺省即可读取，**绝不**做历史回填或伪造。
- **前端展示（`app/src/...`）**：
  - `Traffic.tsx` 与 `cells.tsx` 在「应用」列展示融合归因与来源角标（`PID` / `手工` / `弱指纹` / `共享碰撞` / `冲突`），支持按融合应用名过滤；
  - `RequestDrawer.tsx` 展示完整入站 JA3/JA4、采集点/状态、ALPN、融合说明、出站 Egress Profile 与行内绑定/撤销入口；
  - `Settings.tsx` 展示 QUIC `unobservable` 状态、JA4 画像列表、手工绑定管理以及按目标配置的 Egress TLS Profile。

---

## 4. 解耦版 QUIC Initial 解析（RFC 9001 v1 / RFC 9369 v2）

- 模块：`crates/qioqio-capture/src/quic_initial.rs`（`#![forbid(unsafe_code)]`，复用 `ring 0.17.14`）
- 能力范围：
  - 支持 QUIC v1（`0x00000001`，salt `38762cf7f55934b34d179ae6a4c80cadccbb7f0a`）与 QUIC v2（`0x6b3343cf`，salt `0dede3def700a6db819381be6e269dcbf9bd2ed9`）Client Initial 密钥派生；
  - 实现 Long Header Header Protection 掩码剥离、AES-128-GCM 载荷解密、QUIC varint 与帧解析（`PADDING`/`PING`/`ACK`/`CRYPTO`/`CONNECTION_CLOSE`）、有界 16 KiB 多包乱序 `CRYPTO` 流重组（`QuicInitialAssembler`）及官方 JA4 `q` 前缀计算。
- 运行时诚实披露：
  - QioQio 当前运行期（Frontend / MITM）仅监听 TCP 代理端口，尚未接入实时 UDP/QUIC 重定向或分片抓包；`mitmproxy-native` 下虽已预留 `observe_quic_initial_datagram` 等纯解析钩子，但运行时 `quicCapability.status` 始终如实上报 **`unobservable`**（`parserReady = true`, `liveCaptureActive = false`），绝不将单元测试通过冒充为已上线 QUIC 生产捕获。
