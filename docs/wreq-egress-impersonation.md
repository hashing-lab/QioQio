# Egress TLS / HTTP2 Profile 适配器 (`wreq 0.16.4`) 设计与隔离边界

本文档说明 QioQio 面向特定下游目标（`provider:` / `endpoint:` / `host:`）的出站 BoringSSL / `wreq` TLS & HTTP2 伪装适配器设计、默认不回退原生 `rustls` 的隔离原则及安全边界。

---

## 1. 工具链升级与 Apple Silicon 静态链接

- **Rust 工具链**：`rust-toolchain.toml` 从 `1.93.1` 升级锁定至 **`1.100.0`**（满足 `wreq = "=0.16.4"` 与 `wreq-util = "=0.2.1"` 的 `MSRV >= 1.98`）。
- **ARM64 静态链接修复**：
  - `Cargo.toml` 为非 Linux 平台绕开 `btls-sys` 的 `prefix-symbols`（保留 Linux 符号隔离同时避免 macOS Apple Silicon 上 BoringSSL/symbol-prefix 编译冲突）。
  - 实测 `otool -L target/debug/qioqio-daemon target/debug/qioqio-cli` 仅依赖系统库（`Security.framework`、`CoreFoundation.framework`、`libc++.1.dylib`、`libiconv.2.dylib`、`libSystem.B.dylib`），零 Homebrew 或第三方动态 SSL 依赖。

---

## 2. 显式 Opt-in 作用域与预设/自定义 Profile

- 核心实现：`crates/qioqio-gateway/src/egress.rs`
- **默认完全不变（`standard` 原生栈）**：
  - 只有当请求的 `provider:`、`endpoint:` 或 `host:` 在 `settings.egressTlsProfiles` 中命中已启用绑定时，才路由到 `wreq` Egress 传输器；其余所有请求 100% 继续走既有 `hyper` + `tokio-rustls` 链路，`egressTlsProfile` 保持缺席。
- **内置预设与自定义 Profile**：
  - 内置预设（`AVAILABLE_EGRESS_PRESETS`）：`chrome_131`、`firefox_133`、`safari_18`、`okhttp_4`；
  - 通过剥离伪装包自带浏览器默认头（`wreq-util::Emulation` 仅保留 TLS / HTTP2 指纹配置，不向 LLM API 注入 Chrome/Firefox 的 `User-Agent`、`Accept-*` 或 `Sec-CH-UA`），确保上游鉴权与 Provider 请求头不被污染；
  - 支持自定义 TLS/HTTP2 `CustomProfile`（自定义 `tls_versions`、`cipher_list`、`curves`、`sigalgs`、`alpn_protos`、`alps`、HTTP/2 `initial_stream_window_size`、`max_concurrent_streams` 等）；
  - 通过 `CertStore::from_der_certs` 统一加载系统根证书与测试 CA 根证书（构造 `EgressTransportManager` 时一次性构建并缓存）。

---

## 3. 路由、代理与安全不变式

- **显式上游支持**：
  - 同时支持直连 Upstream 与显式 `HTTP CONNECT` 上游隧道代理；禁用自动重定向（`redirect::Policy::none()`）与 Cookie 存储（`cookie_store(false)`），保证透明代理与单次计费语义一致。
- **严格隔离策略与兼容性回退（`strict` vs `compatibility`）**：
  - **`strict`**：发生证书校验、连接或 TLS 握手失败时直接显式返回错误并将 `egressTlsProfile.status` 标为 `"failed"`，绝不静默切换回标准栈；
  - **`compatibility`**：**仅在连接/握手失败且尚未向下游发送任何 HTTP 请求字节前**允许单次安全回退到原生标准栈（记录 `fallbackUsed = true`、`status = "fallback_standard"`）；**一旦请求字节已发往上游（例如已发出的 POST 模型调用），严禁任何自动重发或切换 Profile**，杜绝双重计费风险。
- **流式响应、大上传与 WebSocket**：
  - SSE / 分片响应与大请求体均通过 `Stream` / `Body::wrap_stream` 直接透传，支持客户端提前取消及时终止上游连接，不做全流缓冲；
  - WebSocket Upgrade 请求不走 `wreq`，直接维持原原生 WS 通道，并记录 `egressTlsProfile.status = "skipped_websocket"`。

---

## 4. Control API 与配置落盘

- `GET /api/fingerprints/egress`：返回当前所有按目标生效的绑定与 `availablePresets`；
- `PATCH /api/fingerprints/egress`：支持单目标 upsert、移除（`removeTarget`）或整表替换，校验 Profile 合法性（非法返回 `400`），并 `0600` 原子写回 `<home>/settings.json` 与热更新内存 `EgressTransportManager`（仅作用于新请求）。
- `PATCH /api/settings` 同步支持 `egressTlsProfiles` 字段，与前端「设置 › TLS 指纹、归因与 Egress Profile」面板双向同步。
