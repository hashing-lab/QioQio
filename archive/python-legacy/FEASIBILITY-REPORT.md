# macOS AI Agent 透明网络接管 MVP — 可行性报告

> 结论先行：**macOS 上可以实现“不改 Agent Endpoint、按进程透明捕获、交给本地 Gateway 做模型路由”，但它必须依赖 macOS Network System Extension。**  
> 官方 mitmproxy Redirector 可以做到“无额外 GUI / 无 Dock 图标”，但**不能**做到“不出现额外 `/Applications` 应用”或“完全不需要 System Extension”。  
> Clash/Mihomo **TUN 模式下的 Agent 直连**可以透明捕获；Agent 走 Clash **系统 HTTP/SOCKS 代理（127.0.0.1）**时，NetworkExtension 不下发 loopback 流，透明捕获不可用，需要显式代理链回退。  
> Codex 0.171.0 的原生 Responses WebSocket 已实现并实测**透明接管**：不设置
> `HTTPS_PROXY`、不修改 Endpoint、不发生 HTTP SSE fallback，完成 warmup、
> 文本流、真实 `exec_command` 工具调用和多轮关联。WebSocket → HTTP SSE
> 上游转换也已验证。详见 [CODEX-WS-TEST-REPORT.md](CODEX-WS-TEST-REPORT.md)。

- 测试日期：2026-11-20
- 测试机器：macOS 15.6 (24G84), Apple Silicon arm64
- 源码快照：
  - mitmproxy `c491986978a6280c29977482cb18698d6523a662` (2026-11-19)
  - mitmproxy_rs `2a69ee21ff760e5c551ef5bd6ec42d78c57ccb77` (2026-11-14)
  - Codex `0e8c7683c4a85f00667bd762265358a407124f2e` (2026-11-20)
- 实测组件：mitmproxy 12.3.1 binary（Homebrew Cask），Claude Code 2.1.311，Codex CLI 0.171.0，FlClash 系统代理 + TUN。

---

## 0. 执行摘要

| 问题 | 结论 |
|---|---|
| 能否不改 Endpoint 捕获目标进程 HTTPS？ | **能。** `mitmdump --mode local:<pid>` 实测捕获 curl/Claude Code 的新建 HTTPS 连接，解密后请求进入 addon；客户端收到本地 mock 响应。 |
| 能否按进程隔离，不影响浏览器/其他应用？ | **能。** PID 级捕获 + `allow_hosts` 仅对三家 LLM host 做 TLS 拦截；非目标进程、非 LLM host、DNS 均正常。 |
| 能否替换模型并返回协议兼容响应？ | **能。** Anthropic Messages、OpenAI Responses（HTTP SSE 与原生 WebSocket）、OpenAI Chat Completions 均实测；Claude Code 和 Codex 均接受 mock 响应。 |
| 能否做 SSE / WebSocket 流式？ | **能。** Anthropic/OpenAI 的 SSE 事件序列和 Codex 的原生 Responses WebSocket 事件序列均通过真实客户端验证；两种传输的取消路径均实测。 |
| 能否与 Clash/Mihomo 共存？ | **有条件能。** TUN 模式下 Agent 直连可捕获；Agent 走系统代理的 loopback 连接不可捕获。显式代理链回退可经 Clash 出网。 |
| 是否必须 System Extension？ | **是（对本机制的进程级 Local Capture）。** 链接 mitmproxy_rs 不能绕过；官方实现硬编码 `/Applications/Mitmproxy Redirector.app` 并依赖 `NETransparentProxyProvider`。 |
| 是否能只显示自有 App？ | **只有自研并签名/公证自有 App + 内嵌 System Extension（路线 C）才能做到；** 官方 Redirector 会作为第二个 App 出现在 `/Applications`，并在系统设置中显示。 |
| Apple 成本 | 需要 Apple Developer Program（公开价 99 美元/年，可能调整）、Developer ID、Provisioning Profile、Network Extension entitlement、notarization。SIP 不需要关闭。 |
| 正式产品工作量 | 复用官方/开源实现的路线 C：原型约 1–2 周，生产化约 3–6 周；另需持续适配 macOS 版本、签名、notarization、更新与用户授权引导。 |

**最重要的诚实结论：** 不能把“加载 dylib/复刻二进制/复用官方签名”当成绕过 Network Extension 授权和签名的方法。macOS 的 System Extension 安装、签名校验、用户批准都是系统边界；本 MVP 没有绕过，也不应绕过。

---

## 1. 测试环境与组件来源

### 1.1 机器与权限

```text
macOS 15.6 (24G84), arm64
SIP: enabled
Xcode 26.3 (Build 17C529), SDK 26.2
security find-identity -v -p codesigning: 0 valid identities
sudo -n: password required (未使用 sudo)
Developer mode: disabled
```

没有开发者签名身份，也没有关闭 SIP；所有测试均用用户级权限完成。

### 1.2 mitmproxy 组件

```text
mitmdump: /opt/homebrew/bin/mitmdump
  -> /opt/homebrew/Caskroom/mitmproxy/12.3.1/mitmproxy.app/Contents/MacOS/mitmdump
Mitmproxy: 12.3.1 binary
Python:    3.15.1
OpenSSL:   OpenSSL 4.0.3 29 Sep 2026
Platform:  macOS-15.6-arm64-arm-64bit-Mach-O
```

Homebrew Cask 的 app bundle 内含：

```text
Contents/Resources/mitmproxy_macos/Mitmproxy Redirector.app.tar
```

这正是 `mitmproxy_rs` 在 macOS 上复制到 `/Applications` 的官方组件。

### 1.3 官方 Redirector 的签名/公证事实

```text
Identifier=org.mitmproxy.macos-redirector
Authority=Developer ID Application: Maximilian Hils (S8XHQB96PW)
Authority=Developer ID Certification Authority
Authority=Apple Root CA
Notarization Ticket=stapled
TeamIdentifier=S8XHQB96PW
Runtime Version=26.5.0
spctl: accepted, source=Notarized Developer ID
stapler validate: worked
```

`Info.plist`：

```text
CFBundleIdentifier = org.mitmproxy.macos-redirector
CFBundleShortVersionString = 2.0
LSMinimumSystemVersion = 12.0
LSUIElement = 1
```

System Extension：

```text
org.mitmproxy.macos-redirector.network-extension (2.0/1)
Team ID S8XHQB96PW
[activated enabled]   # 用户批准后
```

主机 app entitlements：

```text
com.apple.developer.networking.networkextension = [app-proxy-provider-systemextension]
com.apple.developer.system-extension.install = true
com.apple.application-identifier = S8XHQB96PW.org.mitmproxy.macos-redirector
com.apple.developer.team-identifier = S8XHQB96PW
```

扩展 entitlements：

```text
com.apple.developer.networking.networkextension = [app-proxy-provider-systemextension]
com.apple.application-identifier = S8XHQB96PW.org.mitmproxy.macos-redirector.network-extension
com.apple.developer.team-identifier = S8XHQB96PW
```

### 1.4 Agent 与网络环境

```text
Claude Code 2.1.311 (native arm64 binary)
Codex CLI 0.171.0
FlClash: system HTTP/HTTPS/SOCKS proxy 127.0.0.1:7890 + TUN utun5
Tailscale Network Extension: activated enabled
```

用户 `~/.claude/settings.json` 原本把 `ANTHROPIC_BASE_URL` 指向本机 CC Switch
路由（`127.0.0.1:15721`）。为避免读取/使用真实凭据，所有最终 Agent 测试都使用
隔离的 `HOME`、`CLAUDE_CONFIG_DIR`/`CODEX_HOME` 和 dummy key；没有任何真实
OAuth token 被本项目的 addon/gateway 记录、转发或写入日志。一次早期未隔离的
探索运行被丢弃，不计入下面任何结果；该次运行没有经过本项目的 addon/gateway，
本项目没有读取、复制或保存其中的凭据。

### 1.5 用户授权过程

第一次启动 local capture 时，系统状态为：

```text
org.mitmproxy.macos-redirector.network-extension ... [activated waiting for user]
```

在 **System Settings → General → Login Items & Extensions → Network
Extensions** 中启用 `Mitmproxy Redirector` 后变为：

```text
[activated enabled]
```

这个过程无法用代码静默完成；`start.sh` 会检测并给出明确指引，而不会绕过。

---

## 2. mitmproxy macOS Local Capture 的真实实现

### 2.1 完整调用链（源码证据）

1. 用户运行：

   ```bash
   mitmdump --mode local:<pid-or-name>
   ```

2. Python 端 `LocalRedirectorInstance._start()`：
   - `mitmproxy/proxy/mode_servers.py:420-467`
   - 自动追加 `,!<mitmproxy-pid>`，防止代理捕获自己：
     ```python
     if self.mode.data:
         spec = f"{self.mode.data},!{os.getpid()}"
     else:
         spec = f"!{os.getpid()}"
     ```
   - 调用 `mitmproxy_rs.local.start_local_redirector(...)`。

3. Rust/macOS 分支：
   - `mitmproxy_rs/mitmproxy-rs/src/server/local_redirector.rs:138-157`
   - 通过 `mitmproxy_macos` 包定位 `Mitmproxy Redirector.app.tar`，然后调用
     `copy_redirector_app`。
   - `local_redirector.rs:171-213` 把 app 解包到：
     ```text
     /Applications/Mitmproxy Redirector.app/
     ```
     源码注释明确写着：
     > "Ensure 'Mitmproxy Redirector.app' is installed into /Applications and up-to-date."

4. 启动 Redirector helper：
   - `mitmproxy_rs/src/packet_sources/macos.rs:37-69`
   - 硬编码执行：
     ```text
     /Applications/Mitmproxy Redirector.app/Contents/MacOS/Mitmproxy Redirector <unix-socket>
     ```
   - Unix socket 路径为 `/tmp/mitmproxy-<mitmdump-pid>`（`macos.rs:85`）。

5. Redirector helper：
   - `mitmproxy-macos/redirector/macos-redirector/app.swift:28-29,41-89`
   - 调用 `OSSystemExtensionRequest.activationRequest(forExtensionWithIdentifier:)`
     激活扩展。
   - `app.swift:91-123` 创建 `NETransparentProxyManager`，把
     `providerBundleIdentifier = org.mitmproxy.macos-redirector.network-extension`
     和 `serverAddress = <unix-socket>` 写入配置，然后 `startVPNTunnel()`。
   - helper 完成设置后退出；它没有常驻 GUI。

6. System Extension：
   - `mitmproxy-macos/redirector/network-extension/TransparentProxyProvider.swift:18-74`
   - 通过 `NWConnection(to: .unix(path: unixSocket), using: .tcp)` 连接 control
     channel，接收 `InterceptConf`。
   - 设置 `NETransparentProxyNetworkSettings` 的 included network rules，
     outbound、all protocols。
   - `TransparentProxyProvider.swift:82-145` 对每个新 flow：
     - 从 `flow.metaData.sourceAppAuditToken` 取 audit token；
     - `ProcessInfoCache.swift:14-47` 用 `audit_token_to_pid` + `proc_pidpath`
       得到 PID 和完整可执行文件路径；
     - `InterceptConf.shouldIntercept(processInfo)` 决定是否拦截；
     - 不匹配则 `return false`，系统按原路径直接处理；
     - 匹配则打开 flow，新建一条到 mitmproxy Unix socket 的连接，发送
       protobuf `NewFlow` handshake（remote address + PID + process path），
       然后双向拷贝字节。
   - `intercept_conf.rs:29-40,110-141`：进程匹配是 **PID 精确匹配**或
     **完整路径 `contains(substring)`**；不是精确路径匹配。生产使用必须注意
     同名/子串误匹配。
   - `src/ipc/mitmproxy_ipc.proto`：`InterceptConf`、`NewFlow`、`TcpFlow`、
     `UdpFlow`、`TunnelInfo` 的定义。

7. Rust 接收流：
   - `src/packet_sources/macos.rs:122-164` 接受 control channel 和每个 flow
     的 Unix socket；`handle_tcp`/`handle_udp` 把字节转成
     `TransportEvent::ConnectionEstablished`，带
     `TunnelInfo::LocalRedirector { pid, process_name, remote_endpoint }`。
   - Python proxy core 把它当作普通 TCP/UDP 流，进入 TLS/HTTP 层。
   - `mitmproxy_rs/mitmproxy-rs/src/stream.rs:148-190` 暴露
     `Stream.get_extra_info("pid"/"process_name"/"remote_endpoint")`。

### 2.2 对用户 10 个问题的回答

#### 1. `Mitmproxy Redirector.app` 的真实职责是什么？

它是 **System Extension 的安装/激活 helper 和网络配置器**，不是代理本体：

- 解包/更新自身到 `/Applications`；
- 请求激活 `org.mitmproxy.macos-redirector.network-extension`；
- 创建 `NETransparentProxyManager` 配置，把 Unix socket 地址写入
  `providerProtocol.serverAddress`；
- 启动 tunnel 后退出；
- 真正的流量拦截、进程识别、TCP/UDP 转发在 System Extension
  `TransparentProxyProvider` 中完成。

证据：`app.swift:28-123`、`TransparentProxyProvider.swift:18-185`、
`redirector/README.md` 的 High-Level Overview。

#### 2. 它是否必须位于 `/Applications`？

**对官方实现：是。** 证据有三层：

- `local_redirector.rs:187-213` 硬编码目标路径
  `/Applications/Mitmproxy Redirector.app/`；
- `redirector/README.md` 明确说复制到 `/Applications` 是安装 System
  Extension 的前置条件（prerequisite）；
- Apple SDK `SystemExtensions.h` 定义了错误码
  `OSSystemExtensionErrorUnsupportedParentBundleLocation = 3`，说明父 app
  的位置会被校验；
- 实测 `/Applications` 下的官方 app 被系统接受，扩展状态为
  `activated enabled`。

不要把“可以把 app 放到别的目录”当作可行优化；官方代码路径和平台校验都不支持。

#### 3. 它内部包含哪些可执行文件和 System Extension？

官方 tar 展开后：

```text
Mitmproxy Redirector.app/
├── Contents/MacOS/Mitmproxy Redirector
├── Contents/Library/SystemExtensions/
│   └── org.mitmproxy.macos-redirector.network-extension.systemextension/
│       └── Contents/MacOS/org.mitmproxy.macos-redirector.network-extension
├── Contents/Info.plist
├── Contents/embedded.provisionprofile
└── Contents/_CodeSignature/...
```

`mitmproxy_macos` 包还包含另一个独立的
`macos-certificate-truster.app`（用于把 mitmproxy CA 标记为受信任）；它不是
Redirector 的一部分，本 MVP 没有使用它，也没有静默安装根证书。

#### 4. `mitmproxy_rs` 如何与 Redirector 通信？

- mitmproxy 进程先创建 Unix domain socket：`/tmp/mitmproxy-<pid>`。
- Redirector helper 把该路径写入 `NETransparentProxyManager` 的
  `providerProtocol.serverAddress`。
- System Extension 启动后主动连接该 Unix socket，作为 **control channel**，
  接收 length-delimited protobuf `InterceptConf`。
- 每个被拦截的 TCP/UDP flow 新建一条独立 Unix socket，发送 `NewFlow`
  protobuf handshake（remote address、PID、process path），随后原始字节流
  双向传输。
- Rust `packet_sources/macos.rs` 解码 handshake，构造
  `TunnelInfo::LocalRedirector`，交给 mitmproxy Python proxy core。

证据：`TransparentProxyProvider.swift:18-185`、`macos.rs:217-396`、
`ipc/mitmproxy_ipc.proto`、`stream.rs:148-190`。

#### 5. 能否直接复用 Rust 库，而无需独立的 Redirector.app？

**不能（对 macOS Local Capture 而言）。**

- `local_redirector.rs:138-157` 的 macOS 分支必须 import
  `mitmproxy_macos`，查找 `Mitmproxy Redirector.app.tar`，复制到
  `/Applications`，然后由 `packet_sources/macos.rs:37-69` 启动 helper。
- 即使你只链接 `mitmproxy_rs` crate，`start_local_redirector` 仍然走这条路径；
  Rust 库没有内置 System Extension，也没有替代 `NETransparentProxyProvider`
  的用户态实现。
- mitmproxy 的其他模式（WireGuard/TUN/transparent）可以不经这个 Redirector，
  但它们不是“按 PID 的进程级 Local Capture”：
  - WireGuard 需要客户端配置/路由；
  - TUN 需要创建 utun 接口，通常涉及权限/路由配置；
  - `transparent` 模式需要自己配置 pf/路由，且不是进程级过滤；
  - 这些模式都不能替代 macOS Network Extension 的进程级透明代理能力。

因此：**缺 System Extension 就不能实现本报告定义的进程级透明接管。** 不要采用
未支持的绕过方式。

#### 6. 能否以后台组件方式运行，使用户不看到额外窗口或 Dock 图标？

**可以做到“无额外 GUI / 无 Dock 图标”，但不能做到“没有额外 App / 没有
System Extension”。**

- `Info.plist` 的 `LSUIElement = 1`；项目源码 `project.pbxproj:434` 明确设置。
- helper 由 `mitmproxy_rs` 以普通子进程启动（不是 LaunchServices 应用启动），
  成功路径没有 `NSApplication` 窗口；实测没有 Dock 图标、没有菜单栏图标、
  没有常驻窗口。
- helper 完成激活/配置后退出；System Extension 在后台由系统托管。
- 但：
  - `/Applications/Mitmproxy Redirector.app` 仍然存在（Finder/Spotlight 可见）；
  - System Settings → General → Login Items & Extensions → Network
    Extensions 中仍然有 `network-extension` 条目；
  - 首次安装需要用户批准；
  - 官方 app 带有 mitmproxy 自己的签名/Team ID，不是你的产品。

这三个概念必须分开：

| 诉求 | 官方 Redirector |
|---|---|
| 不显示额外 GUI/Dock | 可以 |
| 不出现额外 `/Applications` 应用 | **不可以** |
| 完全不需要 System Extension | **不可以** |

#### 7. 能否由我们的主 App 静默启动已有的 Redirector？

**在已安装且已批准的前提下：可以。** 启动 helper（或调用
`mitmproxy_rs.local.start_local_redirector`）不会弹 GUI，也不需要再次批准；
helper 会快速完成配置并退出。`MITMPROXY_KEEP_REDIRECTOR=1` 可避免覆盖已有
app（源码 `local_redirector.rs:175-178`）。

**首次安装/首次激活：不可以静默完成。** 用户必须在 System Settings 中批准
Network Extension。若主 App 是 App Sandbox / Mac App Store 沙盒，写
`/Applications`、启动外部 helper、安装 System Extension 还会受到额外限制；
本 MVP 使用非沙盒的普通用户进程。

#### 8. 哪些环节必须得到 macOS 用户授权？

1. **System Extension 激活**：首次必须由用户在 System Settings 的 Network
   Extensions 中允许；这是本报告实测到的唯一一次交互式授权。
2. **TLS 信任**：mitmproxy 的 CA 必须被目标 Agent 信任。可以是：
   - 每个进程显式 `--cacert` / `NODE_EXTRA_CA_CERTS` / `SSL_CERT_FILE`；
   - 或用户明确把项目 CA 加入 login keychain（本 MVP 的
     `trust-ca.sh --yes`，用户级，可撤销）。
   这一步与 System Extension 授权是两件不同的事，不能混为一谈。
3. **Gatekeeper/notarization**：分发未公证的 app 会触发用户确认；正式产品应
   Developer ID 签名 + notarize。
4. **VPN 配置**：`NETransparentProxyManager` 会创建本地透明代理配置；在部分
   macOS 版本/策略下可能出现额外 VPN/网络扩展提示。本次实测只观察到
   Network Extension 批准。
5. 不需要：关闭 SIP、root、私有 API、注入第三方进程、修改 Clash 配置。

#### 9. 哪些环节需要 Apple Developer 签名、Entitlement 和公证？

对**自研**的 Route C：

- 付费 Apple Developer Program（公开价 99 美元/年，Apple 可能调整）；
- Developer ID Application 证书 + 对应 Team ID；
- Host App 和 System Extension 各自的 App ID / Provisioning Profile；
- Host App entitlements：
  - `com.apple.developer.networking.networkextension`
    = `app-proxy-provider-systemextension`
  - `com.apple.developer.system-extension.install` = true
- Extension entitlements：
  - `com.apple.developer.networking.networkextension`
    = `app-proxy-provider-systemextension`
- Extension Info.plist：
  - `NSSystemExtensionUsageDescription`
  - `NetworkExtension` → `NEProviderClasses` →
    `com.apple.networkextension.app-proxy`
- Host app 必须位于 `/Applications`（System Extension 的父 bundle 位置校验）；
- Hardened Runtime、Developer ID 签名、Apple notarization（每个发布版本）；
- 首次安装仍需用户批准；扩展更新可能触发替换/重启流程。

官方 Redirector 已经由 mitmproxy 团队（Team ID `S8XHQB96PW`）完成上述签名和
公证；**你不能把他们的签名当作自己的签名**，也不能给自己的 app 嵌入一个由
别的 Team 签名的 system extension 并期望系统把它当作你的扩展。

证据：官方 entitlements（见 §1.3）、`project.pbxproj:421-542`、
`SystemExtensions.h:48-62` 的错误码、`NEAppProxyProvider.h` 和
`NETransparentProxyProvider.h` 的 API 注释。

#### 10. 能否合法复用官方预编译组件及其签名？分发和许可证限制？

- **许可证**：mitmproxy 和 mitmproxy_rs 都是 **MIT License**（见
  `LICENSE`/`Cargo.toml:license = "MIT"`）。MIT 允许使用、复制、修改、合并、
  发布、再许可和销售，但必须保留版权与许可声明。
- **签名**：官方 app/extension 由 Maximilian Hils（S8XHQB96PW）签名并
  notarize。MIT 不会把你的 Team ID 变成他们的 Team ID；你也无法在没有他们
  私钥的情况下重新签名。分发未修改的官方二进制是可能的（MIT + Apple
  notarization），但它仍然是 mitmproxy 的软件，系统设置中仍然显示他们的
  Team/扩展，且不能被你静默替换/隐藏。
- **不能做的事**：
  - 不能用官方签名绕过你自己的 Network Extension entitlement/审批；
  - 不能把官方 system extension 塞进你的 app 并当作你的扩展；
  - 不能修改官方签名 app 后再期望通过 notarization/签名校验；
  - 不能把官方 app 隐藏到非 `/Applications` 路径并期望稳定工作；
  - 不能暗示 mitmproxy 官方对你的产品背书。
- **推荐**：
  - MVP/内部验证：按 MIT 保留声明，使用官方未修改组件，明确告诉用户这是
    mitmproxy 的 Redirector；
  - 正式产品：走 Route C，使用 MIT 源码构建自己的 host app + extension，
    用你的 Team ID 签名/公证，保留所有许可证声明。

---

## 3. MVP 实现说明

### 3.1 抓取与 addon

`addons/llm_interceptor.py`：

- 在 addon `load()` 时 monkeypatch `LocalRedirectorInstance.handle_stream`，
  从 `mitmproxy_rs.Stream.get_extra_info("pid"/"process_name")` 读取进程信息，
  存入 `contextvars.ContextVar`，供 `request` hook 使用。mitmproxy 12.3.1 的
  Python `HTTPFlow` 本身不暴露 tunnel info，这是必要的、局部的适配。
- 识别：
  - `POST https://api.anthropic.com/v1/messages`
  - `POST https://api.openai.com/v1/responses`
  - `POST https://api.openai.com/v1/chat/completions`
  - `POST https://chatgpt.com/backend-api/codex/responses`
- 进程 scope：
  - `--pid`：精确 PID；
  - `--name`：扩展层 substring，addon 再做 exact/fnmatch 路径校验；
  - local 模式没有 scope 时默认拒绝处理（需显式 `--allow-unscoped`）。
- 隐私：
  - 删除 `authorization`、`x-api-key`、`cookie`、`proxy-authorization`、
    OpenAI/Anthropic 账户相关 header 后才转发到本地 gateway；
  - 只记录 protocol、model、stream、消息/工具计数、字符数、PID/进程名、
    路由、状态、耗时；不记录 prompt、headers、body、token。
- 重写：
  - `flow.request` 改为 `http://127.0.0.1:<gateway>`；
  - `flow.server_conn.via = None`，保证 upstream 模式下也直连本地 gateway；
  - 增加 `X-Mock-*` metadata header，不携带凭据。
- SSE：
  - `responseheaders` 看到 `text/event-stream` 时设置 `flow.response.stream = True`；
  - mitmproxy 把 gateway 的 chunked/close-delimited SSE 原样流给客户端。
- Codex：
  - 原生 `GET .../v1/responses` + `Upgrade: websocket` 不再被拒绝；
    addon 保留 `Upgrade`、`Connection`、`Sec-WebSocket-Key`、
    `Sec-WebSocket-Version`、`Sec-WebSocket-Protocol/Extensions`，只删除凭据，
    然后转发到本地 gateway 的 WebSocket server；
  - gateway 完成 101 握手、RFC 6455 帧解析、permessage-deflate 拒绝、
    ping/pong、分片重组、`response.create`、`response.interrupt` 和
    多轮 `previous_response_id` 关联；
  - `--no-websocket` 保留为对照路径，用于验证 HTTP SSE fallback 未被破坏。
- 工具调用防循环：
  - 若请求已经包含 tool result（Anthropic `tool_result`、OpenAI
    `function_call_output`/`tool` role），gateway 不再返回新的 tool call。

### 3.2 Mock Gateway

`gateway/mock_gateway.py` + `gateway/protocols.py` + `gateway/routing.py`：

- 纯标准库 `ThreadingHTTPServer`，只绑定 loopback。
- 协议兼容：
  - Anthropic Messages JSON + SSE（`message_start`、`content_block_start`、
    `content_block_delta`、`content_block_stop`、`message_delta`、
    `message_stop`）；
  - OpenAI Chat JSON + SSE（`chat.completion.chunk`，最终 `[DONE]`）；
  - OpenAI Responses JSON + SSE（`response.created`、`output_item.added`、
    `output_text.delta`、`output_item.done`、`response.completed`）；
  - OpenAI Responses WebSocket（同一事件 JSON 作为 text frame；
    含 `response.create` warmup、`response.interrupt`、
    `response.interrupt.accepted` + `response.incomplete`）；
  - 可选 `--ws-upstream-url`：把客户端 WebSocket 请求转换成上游 HTTP SSE
    POST，再把 SSE `data:` JSON 转回 WebSocket text frame。
- 工具调用：
  - Anthropic `tool_use` block；
  - Chat `tool_calls`；
  - Responses `function_call` item。
- 路由规则固定、可测试：
  - 短文本/简单请求 → `mock-fast`；
  - 长文本/复杂关键词/多工具/强模型提示 → `mock-strong`。
- 取消：
  - SSE 每个事件 flush；`BrokenPipeError`/`ConnectionResetError` 时记录
    `client_disconnected: true` 并停止。
- 元数据日志：`gateway/store.py` 白名单字段，默认不写 prompt/header/body。

### 3.3 启停与恢复

- `scripts/start.sh`：
  - 幂等：已有运行实例时转 `status.sh`，不产生第二个捕获实例；
  - 启动 gateway + mitmdump；
  - local 模式等待 control channel 真正建立（检查 mitmdump 的 Unix socket
    有 accepted peer），而不是只看进程存在；
  - 检测 System Extension `waiting for user` 并给出系统设置指引；
  - 失败时清理自己启动的进程和 state，不删除用户资源。
- `scripts/stop.sh`：
  - 先停 mitmdump（关闭 control channel，让扩展停止拦截），再停 gateway；
  - 清理该 mitmdump PID 对应的 Redirector helper；
  - 不修改系统代理、Clash、VPN、证书。
- `scripts/status.sh`：进程/health/stats/extension/CA/log 摘要。
- 若 mitmdump 异常退出：control channel 关闭；`macos.rs:126-133` 的
  `control_channel.next()` 会 bail，扩展进入停止/取消路径；新建连接不再被
  拦截。已有连接可能被重置；本 MVP 不承诺迁移已建立的长连接。

---

## 4. 实测结果

### 4.1 验收表

| 验证项 | 预期 | 实际结果 | 证据 |
|---|---|---|---|
| 不改 Endpoint 捕获 curl HTTPS | PASS | **PASS** | `test_curl_local.sh` 1/2；PID 级 local capture；curl 未设置 `-x`/Endpoint 覆盖 |
| 正确读取 LLM model 字段 | PASS | **PASS** | `claude-3-5-sonnet-20241022`、`claude-sonnet-5-5`、`gpt-5` 均记录 |
| 本地 Gateway 接收请求 | PASS | **PASS** | gateway JSONL 记录 `original_model`/`routed_model` |
| Mock 模型返回有效响应 | PASS | **PASS** | curl/Claude Code 收到 `AGENT_ROUTER_MOCK_OK`；Codex 原生 WS 收到 `AGENT_ROUTER_WS_MOCK_OK` |
| SSE 流式响应 | PASS | **PASS** | Anthropic/OpenAI SSE；真实 Claude/Codex 接受流 |
| Claude Code 透明接管 | 尽力实测 | **PASS** | 无 proxy env、Endpoint 官方；text + Bash 工具 + 第二轮 |
| Codex 透明接管（原生 WebSocket） | 尽力实测 | **PASS** | 无 proxy env、Endpoint 官方；warmup + 文本 + `exec_command` + 多轮，无 HTTP fallback；见 `CODEX-WS-TEST-REPORT.md` |
| Clash 系统代理共存 | 尽力实测 | **BLOCKED（透明）** | loopback 不进入 NETransparentProxyProvider；显式代理链 PASS |
| Clash TUN 共存 | 尽力实测 | **PASS** | TUN 激活时直连目标被捕获；DNS/非 LLM 正常 |
| 停止接管恢复原始连接 | PASS | **PASS** | stop 后真实 API 401；无 mock |
| 官方 Redirector 不显示 GUI | 实测结论 | **PASS（无 GUI/Dock）** | LSUIElement=1；helper 退出；无窗口 |
| 无独立 Redirector.app 方案 | 源码及平台限制结论 | **BLOCKED（官方路线）；Route C 可行** | 见 §6 |

补充行（避免混淆三个概念）：

| 验证项 | 结果 |
|---|---|
| 不出现额外 `/Applications` 应用（官方 Redirector） | **FAIL**：`/Applications/Mitmproxy Redirector.app` 存在 |
| 完全不需要 System Extension（本 Local Capture 机制） | **FAIL**：`NETransparentProxyProvider` 是必须的 |
| Claude Code 工具调用 | **PASS**（Bash tool_use + tool_result） |
| Claude Code 多轮对话 | **PASS**（第二轮 message_count=4） |
| Codex 显式代理（原生 WebSocket，含工具/多轮） | **PASS** |
| Codex 透明原生 WebSocket（无 HTTPS_PROXY，无 HTTP fallback） | **PASS** |
| WebSocket → HTTP SSE 上游转换 | **PASS**（本地 WS client；真实 Codex 仍走 WS mock） |
| WebSocket 取消/断开/gateway SIGTERM/上游中断 | **PASS**（WS 单元与集成测试） |
| Gateway 上游经 Clash 出网 | **PASS**（404/421 可达） |
| OAuth / 订阅认证 | **NOT TESTED**（隔离环境使用 dummy API key） |
| Reasoning / thinking 字段 | **NOT TESTED**（未启用 reasoning） |
| 无 Clash 场景 | **NOT TESTED**：不能擅自停止用户 FlClash；步骤见 §5.6 |
| HTTP/3/QUIC、证书 Pinning、IPv6-only | **NOT TESTED** |

### 4.2 curl 透明捕获（19/19 PASS）

`scripts/test_curl_local.sh` 输出摘要：

```text
1. curl HTTPS transparent capture, non-streaming
   PASS x-mock-route: mock-fast
   PASS AGENT_ROUTER_MOCK_OK
   PASS original model preserved
2. SSE streaming
   PASS content-type: text/event-stream
   PASS x-mock-route: mock-strong
   PASS message_start / content_block_delta / message_stop
   PASS marker fragments
3. non-target process
   PASS real API 401
   PASS not mocked
4. repeated start
   PASS already running
5. stop restores
   PASS real API 401
   PASS no mock
6. DNS + non-LLM + LLM
   PASS EXAMPLE_STATUS 200
   PASS ANTHROPIC_STATUS 200
   PASS AGENT_ROUTER_MOCK_OK
   PASS DNS
```

关键点：

- 目标 curl 是由 `bash -c 'sleep 6; exec curl ...'` 启动的**已运行进程**；PID
  在 `exec` 后保持不变，证明“已运行进程的新建连接”可被捕获。
- curl 没有 `-x`，没有 `HTTPS_PROXY`；Endpoint 仍是
  `https://api.anthropic.com/v1/messages`。
- 非目标 curl 在同一台机器上得到真实 API 的 `401 invalid x-api-key`，没有被
  mock。
- 停止 capture 后，同一真实 API 请求恢复为 401，证明没有残留拦截。
- 目标进程访问 `https://example.com` 得到 200，DNS 正常；说明 `allow_hosts`
  和 raw TCP passthrough 生效。

### 4.3 Claude Code 透明接管（PASS）

测试条件（隔离配置，避免用户 CC Switch/真实 OAuth）：

```text
HOME/CLAUDE_CONFIG_DIR = fresh temp dir
ANTHROPIC_BASE_URL = https://api.anthropic.com
ANTHROPIC_API_KEY = sk-ant-api03-agent-router-dummy  # test-only
NODE_EXTRA_CA_CERTS / SSL_CERT_FILE = project CA
no HTTP(S)_PROXY
claude --bare --no-session-persistence -p --output-format text
```

实测：

- 捕获 `POST /v1/messages`，`model=claude-sonnet-5-5`，`stream=true`，
  2 messages，3 tools（Bash/Edit/Read）。
- gateway 返回 mock-fast SSE；Claude Code 输出：

  ```text
  [mock-fast] AGENT_ROUTER_MOCK_OK: this response was produced by the local
  agent-router mock gateway, not by the upstream provider. ...
  ```

- 工具调用测试：
  - gateway 第一轮返回 Anthropic `tool_use`（Bash，`echo
    AGENT_ROUTER_TOOL_OK`）；
  - 第二轮请求 `message_count=4`，包含 Claude Code 返回的 tool_result；
  - gateway 检测到 tool result 后返回文本，Claude Code 输出最终 mock 文本。
- 证据：`docs/evidence/03-claude-code-agent.txt`，本地 gateway/addon JSONL
  两次 request。

### 4.4 Codex 0.171.0（原生 WebSocket PASS；透明捕获 PASS）

#### 源码确认的协议

以 `openai/codex` commit `0e8c7683c4a85f00667bd762265358a407124f2e`
为准，而不是按通用 OpenAI 文档猜测：

- `codex-rs/codex-client/src/provider.rs:91-105`：`websocket_url_for_path`
  把 `https` 改为 `wss`，URL 为 `base_url + /responses`；
  默认 OpenAI base 为 `https://api.openai.com/v1`，即
  `wss://api.openai.com/v1/responses`。
- `codex-rs/codex-api/src/endpoint/responses_websocket.rs:639-721`：
  使用 tokio-tungstenite 发起标准 HTTP/1.1 Upgrade；启用
  `permessage-deflate` 扩展；没有子协议；连接后可选读取
  `x-codex-turn-state`、`x-reasoning-included`、`openai-model`。
- `codex-rs/codex-api/src/common.rs:527-533`：客户端消息枚举只有
  `response.create`。
- `responses_websocket.rs:300-460, 859-1095`：一个连接可复用多个
  `response.create`；首个请求可以是 `generate:false` 的 warmup；每个
  response 有独立 id，下一轮通过 `previous_response_id` 关联；取消发送
  `response.interrupt`，服务端回 `response.interrupt.accepted`。
- `codex-rs/codex-api/src/sse/responses.rs:400-588`：WebSocket text frame
  与 SSE `data:` 都解析为同一个 `ResponsesStreamEvent`；`response.created`、
  `response.output_item.*`、`response.output_text.delta`、
  `response.completed` 等事件结构一致。
- 工具结果在下一轮 `response.create.input` 中作为
  `function_call_output`（`call_id` + `output`）回传；`exec_command` 的
  参数是 `{"cmd": "..."}`。

#### 显式代理（PASS）

```text
isolated CODEX_HOME + auth.json test-only dummy key
OPENAI_BASE_URL=https://api.openai.com/v1
HTTPS_PROXY=http://127.0.0.1:18081  # our mitmproxy
mitmproxy --mode upstream:http://127.0.0.1:7890  # chain through Clash
```

- Codex 发起 `GET /v1/responses` + `Upgrade: websocket`；
- addon 返回 101 并把 Upgrade 转发到本地 gateway，不再返回 426；
- gateway 收到真实 `response.create`（含 warmup `generate:false`），
  返回 WS 事件；Codex 输出 `AGENT_ROUTER_WS_MOCK_OK`；
- 工具测试：gateway 返回 `function_call` `exec_command`
  （`{"cmd":"echo AGENT_ROUTER_WS_TOOL_OK"}`）；Codex 真实执行
  `/bin/zsh -lc 'echo AGENT_ROUTER_WS_TOOL_OK'`，输出
  `AGENT_ROUTER_WS_TOOL_OK`；第二轮 `response.create` 携带
  `function_call_output`，gateway 返回最终文本；
- Codex stderr 无 `falling back to HTTP`，gateway 无 HTTP POST 记录；
- 显式代理测试合计 **11/11 PASS**。

#### 透明 Local Capture（PASS）

条件：

```text
macOS Network Extension local mode, --name codex
OPENAI_BASE_URL=https://api.openai.com/v1
HTTPS_PROXY / HTTP_PROXY unset
CODEX_HOME isolated, test-only dummy key
CODEX_CA_CERTIFICATE = project-local mitmproxy CA
```

实测：

- extension 识别 Codex PID/进程路径（例如 `pid=83405 process=codex`）；
- addon 记录 `websocket_upgrade` + `websocket_handshake status=101`；
- gateway 记录 `interception=transparent`，收到真实 WS 消息；
- warmup `generate:false` → 文本轮 → `exec_command` 工具轮 → 最终文本轮，
  `previous_response_id` 与上一轮 `response.created.id` 逐轮对应；
- Codex 输出 `AGENT_ROUTER_WS_MOCK_OK`，真实执行
  `echo AGENT_ROUTER_WS_TOOL_OK`；
- 无 `falling back to HTTP`，gateway 无 POST；
- 透明测试合计 **9/9 PASS**。

证据：`CODEX-WS-TEST-REPORT.md`、`docs/evidence/12-*`、`13-*`。

#### 历史 BLOCKED 及其解决

修复前 addon 主动对 upgrade 返回 426，Codex 回退到 HTTP POST；该 POST 未成为
新的 extension flow（`docs/evidence/08-codex-local-capture-blocked.txt`）。
本次改为正确转发 WebSocket Upgrade 后，Codex 不再需要 HTTP POST，原阻塞点
不再是必经路径。08 文件保留为历史证据，不代表当前结果。

### 4.4a OAuth/订阅、reasoning 等专项（部分 NOT TESTED）

- **OAuth / 订阅认证：NOT TESTED。** 为避免使用真实凭据，Claude Code 使用
  `--bare` + dummy API key；Codex 使用隔离 `CODEX_HOME/auth.json` + dummy key。
  addon 会在请求进入本地 gateway 前剥离 `authorization`/`x-api-key`/cookie，
  但“真实 OAuth 登录、token 刷新、订阅权限检查”未实测。产品必须在隔离环境
  单独验证；不要复制真实 token。
- **Reasoning/thinking 字段：NOT TESTED。** mock 只返回 text/tool_use；未覆盖
  Anthropic thinking block、OpenAI reasoning item、加密 reasoning 等字段。
  本次 Claude Code/Codex 均在未启用 reasoning 的测试配置下工作。
- **模型名/上下文假设：** 观察到 Claude Code 发送 `claude-sonnet-5-5`，Codex
  发送 `gpt-5`；mock 不依赖真实上下文窗口，客户端接受了替换响应。不同 Agent
  版本对模型名/上下文能力的前置校验未做矩阵测试。

### 4.5 SSE 取消/断开（PASS）

目标 Python 客户端读取 300 字节 SSE 后主动关闭 socket：

```text
STATUS 200
CONTENT_TYPE text/event-stream
READ_BYTES 300
CLOSED
```

gateway 记录：

```json
{"protocol":"anthropic_messages","stream":true,
 "client_disconnected":true,"bytes_sent":558,...}
```

addon 记录：

```json
{"event":"error","error":"Client disconnected.",...}
```

`/stats`：

```text
requests=1 streams=1 client_disconnects=1
```

证据：`docs/evidence/07-cancellation.txt`。

### 4.6 Clash/Mihomo 矩阵

`scripts/clash_matrix.sh` 实测（FlClash 系统代理 7890 + TUN utun5）：

| 场景 | 结果 | 说明 |
|---|---|---|
| A. 未启动 Clash | **NOT TESTED** | 未擅自停止用户 FlClash；脚本给出退出 Clash 后的复现步骤 |
| B. Clash 系统 HTTP/SOCKS 代理 | **BLOCKED（透明捕获）** | 目标连 127.0.0.1:7890 是 loopback；NetworkExtension 不下发此流；目标得到真实 401，gateway 无记录 |
| C. Clash/Mihomo TUN，Agent 直连 | **PASS** | 目标直连被捕获；DNS/非 LLM 正常 |
| D. 显式代理 -> 本地 mitmproxy -> Clash upstream | **PASS** | LLM mock 200；`example.com` 200，经 Clash 出网 |
| E. Gateway 进程经 Clash 出网 | **PASS** | `api.anthropic.com/` 404、`api.openai.com/` 421，均可达 |
| 代理循环 | **未观察到** | mitmproxy 自己 PID 被 `!_pid` 排除；Clash 不是目标进程；显式链的 example.com 200 |

B 的关键证据：

- 目标 `curl -x http://127.0.0.1:7890` 得到真实 OpenAI/Anthropic 401；
- addon/gateway 无记录；
- 另外做了一次本地 HTTP server（127.0.0.1:18080）测试：目标 curl 直达本地
  server 成功，mitmproxy 日志没有该 flow，证明 loopback 流根本没有进入
  NETransparentProxyProvider（证据 `docs/evidence/09-loopback-not-delivered.txt`）。

C 的关键证据：

- `netstat -rn` 显示 `utun5` split routes；
- 目标直连 `api.anthropic.com` 被捕获并 mock；
- 目标 `example.com` 200、DNS 正常。

D 的关键证据：

- `start.sh --mode proxy --upstream-proxy auto` 选择
  `--mode upstream:http://127.0.0.1:7890`；
- LLM 请求被 rewrite 到 gateway，`flow.server_conn.via=None`；
- 非 LLM 请求走 upstream Clash，200；
- 无循环。

证据：`docs/evidence/05-clash-matrix.txt`。

### 4.7 启停、幂等、恢复

- 重复 `start.sh`：输出 `agent-router is already running`，不产生第二个
  mitmdump/gateway。
- `stop.sh`：停止 mitmdump、gateway、对应 Redirector helper；state 清除。
- 停止后真实 API 401；非目标进程始终 401；无 mock 残留。
- System Extension 仍为 `[activated enabled]`（已安装、未运行），这是正常状态；
  它不是“仍在拦截”。需要彻底移除时用 `uninstall.sh --remove-redirector`。
- 异常终止：对 mitmdump 执行 SIGKILL 后，同一目标 PID 的新连接得到真实 API 401，
  gateway 无请求；扩展状态仍为 activated enabled。说明 control channel 关闭后
  新连接不再被拦截。已有 TLS 长连接未测，可能被重置。
  证据：`docs/evidence/10-abnormal-exit.txt`。

---

## 5. Clash / Mihomo 共存分析

### 5.1 为什么系统代理模式会 BLOCKED

macOS `NETransparentProxyProvider` 只收到“新 flow”通知；本机 loopback
（127.0.0.1）连接没有被投递给 provider（实测本地 HTTP server 无 flow）。
因此：

```text
Agent -> 127.0.0.1:7890 (Clash system proxy) -> Internet
          ^
          └── 这段是 loopback；extension 看不到
```

即使 Clash 同时开着 TUN，Agent 只要主动使用系统代理，连接仍然先到
127.0.0.1:7890，透明捕获看不到。这不是 mitmproxy 的 bug，而是 Network
Extension 的 flow 范围边界。

### 5.2 为什么 TUN 直连可以

```text
Agent -> real destination IP -> (NetworkExtension sees new flow) -> mitmproxy
       -> gateway (mocked) 或 real upstream -> TUN -> Clash -> Internet
```

TUN 路由发生在 flow 之后；只要 Agent 不用 loopback 代理，扩展先看到新 flow，
捕获成立。

### 5.3 显式代理链如何共存

```text
Agent (HTTPS_PROXY=127.0.0.1:8080)
  -> local mitmproxy (regular/upstream)
       -> LLM: rewrite to 127.0.0.1:8787 gateway (direct, via=None)
       -> other: upstream http://127.0.0.1:7890 -> Clash -> Internet
```

- 这是进程级 env 覆盖，不是持久化 Endpoint 修改；
- 不需要改 Clash 配置；
- 不会产生 mitmproxy <-> Clash 循环（mitmproxy 自己的连接不在 local
  redirector scope；Clash 不是目标进程）；
- 实测 LLM mock 200、example.com 200。

### 5.4 代理循环检查

- `LocalRedirectorInstance._start()` 自动把 `!<mitmproxy-pid>` 加入 spec；
- 本地扩展只对目标 PID/路径的**新 flow**生效；mitmproxy 的 upstream 连接不是
  目标进程；
- Clash 的连接也不是目标进程；
- 显式链的 example.com 200，说明没有回环到自己的监听端口；
- 未观察到 CPU/连接数异常。

### 5.5 普通网络是否受影响

- 非 LLM host 由 `allow_hosts` 排除，走 raw TCP passthrough；
- 非目标进程完全不在 spec；
- DNS 走 UDP raw forwarding；
- 实测 example.com 200、DNS 解析正常、非目标 401 真实响应。

### 5.6 未启动 Clash（A）复现步骤

由于不能擅自停止用户的 FlClash，本项标记 **NOT TESTED**。复现：

1. 退出 FlClash/Clash Verge（菜单栏 Quit）。
2. 确认：
   ```bash
   scutil --proxy          # 不应有 HTTPEnable/HTTPSEnable/SOCKSEnable=1
   netstat -rn -f inet     # 不应有 utun 默认/分流路由
   pgrep -fl 'FlClash|mihomo|clash'   # 应为空
   ```
3. 运行：
   ```bash
   ./scripts/test_curl_local.sh
   ./scripts/clash_matrix.sh
   ```
4. 预期：direct local capture PASS；gateway probe `--proxy none` 可达（若物理
   网络允许直连）。
5. 完成后重新启动 Clash，恢复用户原网络。

---

## 6. 能否隐藏 Redirector.app？三条路线

### 6.1 先把三个概念分开

| 目标 | 官方 Redirector | 自有 App + 自有 Extension |
|---|---|---|
| 无额外 GUI / Dock | 可以（LSUIElement，helper 退出） | 可以（menu bar/LSUIElement） |
| 无额外 `/Applications` app | **不可以** | 可以（只有你的 App） |
| 无 System Extension | **不可以** | **不可以**（本机制必须） |
| 无用户批准 | **不可以** | **不可以**（首次安装） |
| 系统设置中无 Network Extension 条目 | **不可以** | **不可以**（系统会显示） |

### 6.2 路线 A：官方 Redirector

**能力：**

- 官方 `mitmproxy_rs` 可以自动安装/启动它；
- `LSUIElement=1`，无 Dock/窗口；
- 已批准后可由主程序静默启动，无额外 GUI；
- 可通过主程序控制 start/stop（启动/关闭 mitmdump/control channel）。

**限制：**

- 必须复制到 `/Applications`（源码硬编码；README 明确 prerequisite）；
- 首次必须用户批准 System Extension；
- 系统设置中显示 `network-extension`；
- 它是 mitmproxy 团队签名的第二个 App，不是你的产品；
- 不能改成你自己的 Bundle ID/签名后继续使用官方扩展；
- 不能可靠地“隐藏”到非标准路径。

**结论：** 适合 MVP/内部工具，不适合“用户只看到一个自有 App”的正式产品目标。

### 6.3 路线 B：直接复用 mitmproxy_rs Rust 库

**结论：不可行（对 Local Capture）。**

源码事实：

- macOS `start_local_redirector` 依赖 `mitmproxy_macos` 包和
  `Mitmproxy Redirector.app.tar`；
- 把 app 复制到 `/Applications`，启动 helper；
- helper 激活的 System Extension 才是实际抓流组件；
- Rust 侧只是 Unix socket 的接收端/协议编解码/流封装。

因此：

- 链接 `mitmproxy_rs` 不能消除 Redirector.app；
- 不能消除 System Extension；
- 不能消除用户批准；
- 不能把 `NETransparentProxyProvider` 替换成纯用户态库（至少在本机制范围内）。

其他 mitmproxy 模式（WireGuard/TUN/transparent）不是进程级 Local Capture；
它们可以作为备选架构，但不满足本报告的核心目标。

### 6.4 路线 C：自有 App 内嵌自有 System Extension

目标结构：

```text
OurRouter.app
└── Contents/
    ├── MacOS/OurRouter
    ├── Library/SystemExtensions/
    │   └── com.example.ourrouter.extension.systemextension/
    └── Info.plist
```

**需要：**

- 付费 Apple Developer Program；
- Developer ID Application 证书；Team ID；
- Host App ID + Provisioning Profile；
- Extension App ID + Provisioning Profile；
- Host entitlements：
  - `com.apple.developer.networking.networkextension`
    (`app-proxy-provider-systemextension`)
  - `com.apple.developer.system-extension.install`
- Extension entitlements：同上 Network Extension；
- Extension Info.plist：`NSSystemExtensionUsageDescription` +
  `NEProviderClasses` (`com.apple.networkextension.app-proxy`)；
- Host app 位于 `/Applications`；
- Hardened Runtime + notarization；
- 首次安装用户批准；后续启动无重复批准；
- 更新机制/版本管理（扩展替换可能触发重启）。

**复用开源实现：**

- Swift 端：`mitmproxy-macos/redirector` 约 1.4k 行（含 733 行生成的 protobuf
  Swift 代码；手写约 700 行）；
- Rust 端：`packet_sources/macos.rs` 约 594 行 + IPC/InterceptConf 约 260 行；
- 可以按 MIT 复用/修改，但需要改 Bundle ID、Team ID、签名、路径、协议版本；
- 不能复用官方签名/Provisioning Profile；
- 仍需自己实现 host app 的安装、控制、更新、崩溃恢复、权限引导。

**工作量估算：**

| 阶段 | 估计 |
|---|---|
| Xcode 工程 + 签名/entitlement + 最小 host/extension/IPC | 3–5 天 |
| 进程匹配、控制通道、流接入、基本 UI/菜单栏 | 3–5 天 |
| notarization、安装/更新、卸载、崩溃恢复 | 3–7 天 |
| 兼容性/回归（macOS 13/14/15/26，Clash/TUN，多 Agent） | 1–2 周 |
| **原型总计** | **约 1–2 周** |
| **生产化总计** | **约 3–6 周** |

**用户可见性：**

- 只有你的 App（如果做菜单栏 app，可无 Dock）；
- System Settings → Network Extensions 仍会出现你的扩展（系统行为）；
- 首次安装仍需要用户批准；
- 可能创建 VPN/透明代理配置条目；
- 不能做到“完全无 System Extension”。

### 6.5 签名与授权成本

- Apple Developer Program：公开价 99 美元/年（以 Apple 当前价格为准）；
- Developer ID Application 证书：包含在 Program 中；
- Notarization：Apple 不额外收费，但需要 CI/上传/等待；
- Provisioning Profile：需要正确 App ID/entitlement；
- 每个发布版本都要 notarize/staple；
- 需要测试 macOS 版本升级对 System Extension API/行为的影响；
- 需要用户支持：Network Extension 批准引导、TLS CA 信任引导、故障恢复；
- 不建议 Mac App Store 沙盒路线（写 `/Applications`、启动 helper、Network
  Extension 组合限制更多）；Developer ID 直接分发更合适。

### 6.6 许可证/分发限制

- mitmproxy/mitmproxy_rs：MIT；保留版权/许可声明；
- 官方二进制：签名/公证属于 mitmproxy 团队；MIT 允许再分发未修改二进制，
  但不能重新签名、不能改变 Team ID、不能把其扩展当作你的扩展；
- 不能绕过 Apple 的签名/entitlement/用户批准；
- 不要使用 mitmproxy 商标暗示官方背书；
- 正式产品应使用自己的 Team ID 构建/签名/公证，并包含第三方许可证清单。

---

## 7. 兼容性问题与边界

1. **Loopback 不进入 NETransparentProxyProvider**：Clash 系统代理、CC
   Switch、其他本地 router 都会走 loopback；透明捕获看不到。需要显式代理链
   或与 Clash 集成。
2. **Codex WebSocket**：0.171.0 默认使用原生 Responses WebSocket；本 MVP 已实现
   WS server、warmup、`response.interrupt`、工具结果和多轮关联，透明路径实测
   PASS。尚未覆盖所有服务端事件（reasoning、rate limit、metadata、reconnect
   策略）和 WebSocket 上游（当前上游转换是 WS → HTTP SSE）。
3. **Claude Code 用户设置**：用户可能把 `ANTHROPIC_BASE_URL` 指向 CC Switch
   等本地 router；这会绕过透明捕获。产品必须检测/提示，不能静默假定官方
   Endpoint。测试必须隔离 HOME/配置。
4. **证书 Pinning**：不绕过；如果 Agent 固定证书，透明 MITM 失败。产品应
   检测 TLS 失败并提示，而不是关闭校验。
5. **HTTP/3/QUIC**：未测；mitmproxy 支持有限；Agent 若用 HTTP/3，可能需要
   阻断/回退或额外处理。
6. **IPv6-only / 双栈**：未系统测试；`allow_hosts` 对 host:port 匹配，需确认
   IPv6 地址/SNI 行为。
7. **进程名 substring 匹配**：官方 InterceptConf 用 `contains`，同名/相似路径
   可能误捕获；本 MVP 用 PID 优先，并在 addon 做 exact/fnmatch 二次校验。
8. **已建立长连接**：不迁移；这是需求允许的边界。Codex 的结果与此一致。
9. **System Extension 首次授权/更新**：用户必须批准；更新可能触发替换/重启；
   产品需要引导和版本管理。
10. **多 Network Extension 共存**：本机 Tailscale 扩展同时启用，未观察到冲突；
    但不同 VPN/透明代理组合仍需矩阵测试。
11. **官方 Redirector 仍是第二个 App**：无法隐藏；正式产品需 Route C。
12. **CA 信任**：per-process env 对 curl/Claude/Codex 有效；GUI/固定信任库
    Agent 可能需要 login keychain 信任；不能静默全局安装。
13. **Homebrew Cask 路径/版本**：`mitmdump` 来自 Cask app bundle；不同安装方式
    （pipx、upstream binary）路径可能不同；脚本用 `command -v mitmdump`，
    但 Redirector tar 由 mitmproxy_rs 自带。
14. **启动检测**：mitmproxy 默认日志级别不输出 “Local redirector started”；
    本 MVP 改用 Unix socket accepted peer 检测，避免误判。
15. **停止/异常**：mitmdump 退出会关闭 control channel；扩展停止；已有连接
    可能重置；新建连接直连。用户需要明确恢复方法。

---

## 8. 商业产品化建议

### 8.1 路线选择

- **最快验证/内部工具**：Route A（官方 Redirector）+ 显式代理回退。接受第二个
  App 和 System Settings 条目；README/onboarding 明确说明。
- **正式消费产品**：Route C（自有 App + 自有 System Extension）。这是唯一能
  做到“用户只安装/看到一个自有 App”的路线；但仍无法消除 System Extension
  和首次批准。
- 不要承诺“完全无 Network Extension”“完全无用户批准”“复用官方签名绕过
  Apple 校验”。

### 8.2 产品架构建议

- Host app：菜单栏 `LSUIElement`，避免 Dock；清晰的开关、状态、错误引导；
- Extension：复用 mitmproxy 的 Swift/Rust 设计，改 Bundle ID/Team/协议版本；
- Gateway：本地 loopback、无遥测、元数据日志可选、默认最小化；
- 进程选择：优先 PID/精确路径；UI 里让用户选择已运行 Agent；避免 substring
  误捕获；
- TLS：per-process CA env 优先；GUI Agent 提供显式 login keychain 信任；
  提供一键撤销；不做静默全局根证书；
- Clash：检测系统代理/TUN；系统代理场景自动建议显式代理链，或与 Clash 做
  受支持的集成；不修改用户 Clash 配置；
- Codex：实现 WebSocket Responses mock（或稳定强制 HTTP SSE 回退）；优先
  显式代理兼容；测试多个版本；
- 隐私：本地 gateway 只绑定 127.0.0.1；剥离 Authorization/API key/cookie；
  默认不记录 prompt/body；提供“仅元数据/调试”开关；
- 更新：System Extension 版本管理、notarization、回滚、卸载；
- 故障恢复：capture 崩溃后扩展停止；提供“恢复网络”按钮/文档；不要留下系统
  代理/证书残留。

### 8.3 商业/合规注意

- Apple Developer Program + Developer ID + notarization 是硬成本；
- Network Extension entitlement 需要正确申请/配置；
- 第三方 MIT 许可证声明；
- 不要使用官方 mitmproxy 签名/Team ID 作为你的分发身份；
- 不要绕过证书 Pinning、TCC、SIP、Network Extension 审批；
- 企业分发/内部工具可使用 Developer ID；Mac App Store 沙盒与 Network
  Extension/写 `/Applications` 组合通常不合适；
- 用户隐私政策：明确本地处理、是否记录元数据、如何撤销 CA 信任。

---

## 9. 后续最小工作量

### 9.1 Route C 原型（1–2 周）

1. 建 Xcode workspace：host app + system extension target；
2. 配置 App ID/Team/Provisioning/entitlements；
3. 复用/裁剪 `TransparentProxyProvider.swift` + IPC protobuf；
4. 复用 mitmproxy_rs 的 Unix socket/stream 接入（或先做最小 Swift/Rust IPC）；
5. Host app 安装/激活/启动/停止/状态；
6. 用 curl + Claude Code 验证；
7. notarize + 在干净 Mac 上做首次安装测试。

### 9.2 产品化（3–6 周）

- 进程选择 UI、Agent 识别、错误恢复；
- WebSocket 事件补齐（reasoning、rate limit、metadata、重连/连接限额）；
- Clash 系统代理检测 + 显式代理链/集成；
- 自动更新、扩展版本迁移、卸载；
- 多 macOS 版本/多 Agent 回归；
- 隐私/安全审计、许可证清单、崩溃上报（可选且最小化）。

### 9.3 不建议投入的方向

- 试图用 dylib/注入/私有 API 绕过 Network Extension；
- 试图复用官方签名/Team ID；
- 试图把官方 Redirector 隐藏到非 `/Applications` 路径；
- 试图在不修改 Clash/不改变代理路径的情况下透明捕获 loopback 系统代理流量；
- 为了 MVP 自研内核驱动/完整网络栈。

---

## 10. 证据索引

### 10.1 源码/文档

| 主题 | 路径/URL |
|---|---|
| mitmproxy Local Capture 文档 | https://docs.mitmproxy.org/stable/concepts/modes/#local-capture |
| mitmproxy macOS local redirector | `mitmproxy_rs/mitmproxy-rs/src/server/local_redirector.rs:138-213` |
| 复制/启动 Redirector | `mitmproxy_rs/src/packet_sources/macos.rs:37-96` |
| Redirector helper | `mitmproxy_rs/mitmproxy-macos/redirector/macos-redirector/app.swift:28-123` |
| System Extension | `mitmproxy_rs/mitmproxy-macos/redirector/network-extension/TransparentProxyProvider.swift:18-185` |
| 进程 audit token → PID/path | `.../network-extension/ProcessInfoCache.swift:14-47` |
| 进程匹配规则 | `mitmproxy_rs/src/intercept_conf.rs:29-141` |
| IPC protobuf | `mitmproxy_rs/src/ipc/mitmproxy_ipc.proto` |
| Python LocalRedirectorInstance | `mitmproxy/proxy/mode_servers.py:420-467` |
| LocalMode | `mitmproxy/proxy/mode_specs.py:297-306` |
| 自己 PID 排除 | `mitmproxy/proxy/mode_servers.py:445-452` |
| `allow_hosts` 过滤 | `mitmproxy/addons/next_layer.py:126-132,198-263` |
| Upstream via | `mitmproxy/connection.py:293`; `mitmproxy/proxy/layers/http/__init__.py:757-771,964-967` |
| stream extra info | `mitmproxy_rs/mitmproxy-rs/src/stream.rs:148-190` |
| 官方 app 签名/entitlements | `docs/evidence/01-environment-and-extension.txt` |
| Apple SDK SystemExtensions | `.../MacOSX.sdk/System/Library/Frameworks/SystemExtensions.framework/Versions/A/Headers/SystemExtensions.h:48-62` |
| Apple `NETransparentProxyProvider` | `.../NetworkExtension.framework/Headers/NETransparentProxyProvider.h` |
| Apple `NEAppProxyProvider` | `.../NetworkExtension.framework/Headers/NEAppProxyProvider.h` |
| Apple 文档（参考） | https://developer.apple.com/documentation/systemextensions ; https://developer.apple.com/documentation/networkextension ; https://developer.apple.com/documentation/security/notarizing-macos-software-before-distribution |
| mitmproxy LICENSE | `mitmproxy/LICENSE`（MIT） |
| mitmproxy_rs LICENSE | `mitmproxy_rs/LICENSE`（MIT） |
| Redirector README | `mitmproxy_rs/mitmproxy-macos/redirector/README.md` |
| Codex SSE parser/fixtures | `codex-rs/codex-api/src/sse/responses.rs:400-588`; `codex-rs/core/tests/common/responses.rs` |
| Codex WebSocket | `codex-rs/codex-api/src/endpoint/responses_websocket.rs`; `codex-rs/codex-client/src/provider.rs:91-105`; `codex-rs/codex-api/src/common.rs:527-533` |
| Codex auth.json | `codex-rs/login/src/auth/storage.rs:51-77` |

源码快照 commit：

```text
mitmproxy    c491986978a6280c29977482cb18698d6523a662
mitmproxy_rs 2a69ee21ff760e5c551ef5bd6ec42d78c57ccb77
codex        0e8c7683c4a85f00667bd762265358a407124f2e
```

### 10.2 实测证据

| 文件 | 内容 |
|---|---|
| `docs/evidence/01-environment-and-extension.txt` | OS、版本、签名、notarization、entitlements、System Extension 状态、Clash/TUN |
| `docs/evidence/02-curl-local-acceptance.txt` | 19/19 curl 验收 |
| `docs/evidence/03-claude-code-agent.txt` | Claude Code 透明捕获 + 工具/多轮 |
| `docs/evidence/04-codex-agent.txt` | 历史：Codex 显式代理 HTTP SSE + 工具/多轮（当前 WS 结果见 12/13） |
| `docs/evidence/05-clash-matrix.txt` | Clash 矩阵 |
| `docs/evidence/06-pytest.txt` | 历史：23 个单元/网关测试（当前 35 个见 14） |
| `docs/evidence/07-cancellation.txt` | SSE 取消/断开 |
| `docs/evidence/08-codex-local-capture-blocked.txt` | 历史：修复前 426→HTTP POST 未捕获；不代表当前结果 |
| `docs/evidence/09-loopback-not-delivered.txt` | loopback 不进入 NETransparentProxyProvider 的直接证据 |
| `docs/evidence/10-abnormal-exit.txt` | mitmdump SIGKILL 后新连接恢复直连 |
| `docs/evidence/11-codex-ws-protocol.txt` | Codex 0.171.0 WS 源码协议、握手、消息与事件 |
| `docs/evidence/12-codex-ws-explicit-proxy.txt` | Codex 显式代理原生 WS 11/11 PASS |
| `docs/evidence/13-codex-ws-transparent.txt` | Codex 透明原生 WS 9/9 PASS |
| `docs/evidence/14-ws-pytest.txt` | 35 pytest passed（含 12 个 WS 测试） |
| `docs/evidence/15-ws-upstream-interrupt.txt` | WS→HTTP SSE 与 interrupt/incomplete/复用 |
| `docs/evidence/16-regression-claude-curl.txt` | WS 改造后 curl 19/19、Claude 3/3 回归 |
| `docs/evidence/17-system-proxy-snapshot.txt` | SystemConfiguration active + per-service 完整快照 |
| `docs/evidence/18-system-proxy-takeover-restore.txt` | 真实 System Proxy 接管/恢复 6/6 PASS |
| `docs/evidence/19-endpoint-bypass-matrix.txt` | Endpoint/Bypass/Passthrough 矩阵 8/8 PASS |
| `docs/evidence/20-process-discovery-launch.txt` | Socket 反查 + Console Launch Session |
| `docs/evidence/21-watchdog-recovery.txt` | Watchdog、stale journal、外部修改、上游故障恢复 |
| `docs/evidence/22-model-selection-agent-regression.txt` | 模型选择接口 + Codex/Claude 回归 |
| `docs/evidence/23-system-proxy-agent-behavior.txt` | System Proxy 对 Codex/Claude 的实际行为 |
| `docs/evidence/24-launch-child-tree.txt` | Console Launch root/child 进程树关联 |
| `docs/evidence/README.md` | 证据说明与隐私边界 |

### 10.3 复现命令

```bash
# 单元/网关
uv run --with 'pytest>=8' pytest -q

# 透明 curl
./scripts/test_curl_local.sh

# Claude Code
./scripts/test_claude.sh

# Codex（显式代理；原生 WS + HTTP fallback 对照）
./scripts/test_codex.sh

# Codex（透明原生 WS，不设置 HTTPS_PROXY）
./scripts/test_codex_ws_local.sh

# Clash 矩阵
./scripts/clash_matrix.sh

# 查看状态
./scripts/status.sh
```

---

## 11. 非声明 / 诚实边界

以下内容**没有**被证明，不应在对外材料中写成 PASS：

- Codex 0.171.0 的**全部** WebSocket 服务端事件（本次只覆盖文本、工具、
  取消、完成；reasoning/rate-limit/metadata/reconnect 未覆盖）；
- Codex 原生 WebSocket 在**真实 OAuth/订阅**下的行为（测试用隔离 dummy key）；
- Agent 走 Clash 系统代理时的透明 loopback 捕获（BLOCKED；显式代理链 PASS）；
- 未启动 Clash 场景（NOT TESTED，需要用户自行退出 Clash 后复现）；
- HTTP/3/QUIC、IPv6-only、证书 Pinning、所有 macOS 版本/所有 Clash 版本；
- OAuth/订阅认证、reasoning/thinking 字段（测试用 dummy API key、无 reasoning）；
- “无额外 `/Applications` 应用”或“完全无 System Extension”（官方路线做不到；
  Route C 可去掉第二个 App，但仍需 System Extension 和首次用户批准）；
- 复用官方签名/Team ID 绕过 Apple 校验（不可行且不合规）；
- 不修改用户 Clash/系统代理/证书的情况下捕获系统代理 loopback 流量（本机制
  做不到）。

本 MVP 使用 test-only dummy 凭据和隔离 Agent 配置；没有把真实 OAuth
token/API key 写入日志或转发到 gateway。测试结束后的清理状态：已删除
`/Applications/Mitmproxy Redirector.app`，并在 System Settings 中将
mitmproxy Network Extension 置为 `activated disabled`；重新运行 `local` 模式
会重新安装 Redirector 并需要用户再次批准。

---

## 12. System Proxy 路线追加结果（2026-11-20）

详细报告：

- `SYSTEM-PROXY-VALIDATION-REPORT.md`
- `PROCESS-DISCOVERY-REPORT.md`
- `BYPASS-COMPATIBILITY-REPORT.md`

验收摘要：

| 项目 | 结果 |
|---|---|
| 接管 macOS System Proxy（HTTP/HTTPS → 18080） | **PASS**，自动化 6/6；原始快照验证恢复 |
| Clash 显式上游 / 系统代理开/关 / direct | **PASS** |
| 防代理循环 | **PASS**（显式 upstream + 端口预检） |
| Endpoint Registry（Host/Port/Path/Method/WS） | **PASS** |
| 未知应用 → 已知 OpenAI/Anthropic Endpoint | **PASS** |
| 已知 Agent → GitHub/npm 普通站点 | **PASS**（global bypass；Codex git helper 实测） |
| 未知 Endpoint/Path/Method/非 JSON | **PASS**（原始透传，request_modified=false） |
| Application Bypass / Endpoint Path Bypass | **PASS** |
| 自定义 OpenAI-compatible Endpoint + 热更新 | **PASS** |
| 未知 WebSocket subprotocol | **PASS**（透传，真实 401） |
| 普通本地 Proxy PID 反查 | **PASS, best_effort**（lsof+libproc；PID 复用保护） |
| Network Extension Audit Token | **BLOCKED/PARTIAL**：当前为 NETransparentProxyProvider，无 NEFilterFlow audit token；仅 PID/path |
| Console Launch Session | **PASS, authoritative** |
| 子进程继承 env 的来源关联 | **PASS**（root 94302，child 94306） |
| Discovery / Policy API | **PASS** |
| Gateway 崩溃普通网络透传 | **PASS** |
| Clash/上游崩溃检测与回滚 | **PASS（dummy upstream）**；真实 FlClash 崩溃 NOT TESTED |
| Watchdog / stale journal / 外部修改保护 | **PASS** |
| 真实系统重启 / 真实 no-Clash / TUN-specific | **NOT TESTED** |
| Codex WS / Claude 回归（Frontend + env） | **PASS** |
| Codex WS / Claude 仅 System Proxy | **BLOCKED**（客户端不读取系统代理） |
| 自动难度分类 / 自动选模型 | **NOT IMPLEMENTED（按需求）** |

结论：System Proxy 路线可作为“浏览器/CFNetwork/Python/未知系统客户端”的
Endpoint 级 LLM Router；对 Codex/Claude 等 CLI，Console Launch 注入 env 是
可靠的进程级入口，Network Extension 仍是无需 env 的透明方案。
