# Stage 9 — Python → Rust 迁移实施报告（2026-11-22）

> 口径：本文记录**实际落地**的迁移状态。实现细节以各阶段交接摘要与源码为准；
> 本文新增的验证均为 2026-11-22 打包/文档轮实际运行（命令与输出见 §9/§10）。
> 真实系统代理、Keychain、launchd、真实 Agent 流量在各阶段均为 NOT TESTED
> 人工项，与本轮一致，绝不标注 PASS。

## 1. 结论摘要

- 正式后端 = Rust workspace（`crates/qioqio-*` + `app/src-tauri`），daemon 二进制
  `qioqio-daemon`，CLI `qioqio`；Python 实现整体归档 `archive/python-legacy/`。
- **正式运行不再依赖 Python / mitmdump**：daemon 是纯 Rust（tokio + hyper + rustls，
  ring provider）；`mitmproxy`（mitmproxy_rs）仅是 `qioqio-capture` 的 opt-in git
  依赖（feature `mitmproxy-native`，默认关闭），供未来原生捕获适配，默认构建不编译。
- 打包链路（`packaging/`）已切换为 Rust 形态并全链路实测（§10）：
  build-release（daemon/app 分开构建）→ install-daemon / uninstall-daemon
  （默认 dry-run、`--apply` 显式、卸载先恢复系统代理、只删自己的文件）。
- 已知限制集中在：system proxy 事务尚未在 daemon 接线（`--takeover` 如实记
  services_only）、501 端点清单、CLI shim 缺口、settings 运行参数无运行时消费者
  等——详见 `KNOWN-LIMITATIONS.md` §10/§11/§12。

## 2. 归档确认

- `git status`（2026-11-22 快照）：`macos-agent-router-mvp/*` 全部 `R` →
  `archive/python-legacy/*`（含 router/ gateway/ addons/ capture/ scripts/ tests/
  docs/evidence 与全部报告、LICENSE、THIRD_PARTY_NOTICES），另有新增
  `archive/python-legacy/README.md` 与 `README.python-legacy.md`。
- 仓库根残留的 `macos-agent-router-mvp/` 目录仅剩未跟踪工作产物（`__pycache__`、
  `.runtime*`、`.pytest_cache`、`uv.lock` 等，约 188 个未跟踪文件）；但**并非已完全
  解耦**——仍有非归档跟踪文件引用该路径（最终复核确认，修正本报告早前的绝对化
  表述）：
  - `app/src-tauri/src/lib.rs:115-123`：桌面壳 token 查找的第 4 个（开发态兜底）
    候选目录仍指向 `<仓>/macos-agent-router-mvp/.runtime/router/state`（该目录
    实测仅存 agent-metadata.json、无 control-api-token，当前无害，属死路径+整洁
    性隐患）；
  - `README.md:4`：仍链接 `./macos-agent-router-mvp`（新 clone 中该路径无 tracked
    文件，链接失效；README 在 docs/ 之外，本轮未改，如实记录）；
  - `docs/implementation/` 下 00-api-contract、00-repository-audit、stage-1..8
    报告、USER-MANUAL、FINAL-ACCEPTANCE、FINAL-REVIEW 等历史文档亦引用该路径
    （历史记录性质，保留不改）。
  - 打包脚本已全部去除对 `macos-agent-router-mvp/router/*.py` 的 import
    （`install-cli-shim.sh` / `migrate-config.sh` 已改写为 RETIRED stub，见 §8）。
- 归档代码只作行为对照与历史报告考古；stage-9 迁移红线「打包脚本不 import 归档
  Python」已落实。

## 3. Python → Rust 模块映射（落地态）

计划书 `stage-9-rust-migration-plan.md` §3.1 为映射总表；落地差异（如实）：

| 计划目标 crate | 落地位置 | 差异说明 |
|---|---|---|
| `qioqio-proxy`（frontend/socks5） | **未独立成包** → `qioqio-gateway`（frontend.rs / mitm.rs / relay.rs / ws.rs） | API 按可独立 spawn 设计；daemon 如需独立子进程直接两个 bin 调各自 bind |
| `qioqio-net`（health/upstream/probe） | `qioqio-gateway::upstream` + `qioqio-daemon::health` | 未独立成包 |
| `qioqio-recovery` | `qioqio-platform`（journal.rs / transaction.rs / recover.rs / restore.rs / fingerprint.rs） | 未独立成包；daemon/CLI 共用同一 journal/CAS 语义（经由 platform） |
| `qioqio-launch` | 未落地（stage-3 语义在 daemon 后续阶段接线） | `GET/POST /api/launch` 501（KNOWN-LIMITATIONS §10） |
| `router/contract.py` + 契约文档 | `qioqio-contract`（api/error/ports/version） | CONTRACT_VERSION=1；canonical DTO 全 camelCase；LegacyHealth.checked_at 与 DryRunPhases.pre_tls/request 两处刻意保留归档键名；可选字段 JSON 缺席而非 null |
| `router/config.py`（migration/atomic/paths） | `qioqio-daemon::config`（load_readonly/load_migrating）+ `qioqio-daemon::paths`（write_private_atomic） | **未落 qioqio-core**（core 仅 LogLevel/AppConfig）——计划边 platform→core 亦未建 |
| `router/orchestrator.py` | `qioqio-daemon::supervisor` | NET-3 自恢复先于 fresh snapshot/upstream 解析；services_only 默认 |
| `router/policy.py` / endpoints / model_selection / providers | `qioqio-policy`（evaluator/rules/endpoints/bypass/providers/identity/model_selection/glob/defaults） | 决策词表与 trace 文本字节级对齐；`tests/fixtures/*.json` 被 `defaults.rs` include_str!（golden 唯一副本，不可移动） |
| `router/shim.py` | **未迁移**（Rust CLI 无 shim 子命令） | `packaging/install-cli-shim.sh` RETIRED stub 如实报缺 |
| `router/cli.py` | `qioqio-cli`（health/status/config/settings/requests/usage/providers/policy/ingress/diagnostics/dry-run/events/shutdown/ca） | 不依赖 daemon crate；本地 attach-stdio/snapshot/restore/recover 尚未迁移（对应 501） |
| `router/stage7.py` | `qioqio-daemon::{events,requests,settings}` + control.rs | SSE ring/replay、RequestStore、501 信封 |
| `gateway/*`（mock） | `qioqio-gateway`（llm/ 协议三 adapter、sse.rs、ws.rs、tap.rs、flow.rs） | mock gateway 为测试装置（tests/support），不在产品路径 |
| `capture/llm.py` + `addons/llm_interceptor.py` | `qioqio-capture`（flow/redirector/native）+ `qioqio-gateway::mitm`（Rust 原生 MITM） | feature 名是 `mitmproxy-native`（非计划书 §6 的 `redirector` 命名） |
| `tools/scproxy.swift` + `router/system_proxy.py` | `qioqio-platform`（resources/scproxy.swift 副本 + scproxy.rs/backend.rs） | helper 由 `ensure_helper` 显式编译到 `<runtime>/bin/scproxy` |

## 4. Daemon / Watchdog 模型（落地态）

- **启动**：`qioqio-daemon serve`（生产，services_only，绝不自动接管）；
  测试/隔离：`--ephemeral-ports` + `--insecure-test-keychain` + 隔离 `QIOQIO_HOME`。
  端口只来自 config.json 的 PortsConfig（默认 18080/18081/18082 =
  `qioqio-contract::ports` 常量，唯一来源），绑定恒 127.0.0.1。
- **单实例**：`<home>/runtime/router/state/daemon.lock` flock。
- **配置装载**：`load_migrating`（缺省写默认 / schema 升级 / 损坏隔离
  `*.json.corrupt-<epoch>` / 0600 收紧），token `control-api-token` 0600 64-hex
  安装级持久。
- **health**：匿名 `GET /api/health`（ok|degraded + summary 五维 + phase）；
  `/api/status` 为 canonical RuntimeStatus（frontend/mitm/gateway=ok 表示真实
  bind 成功；socks/systemProxy/watchdog/internet 如实 disabled）。
- **Watchdog / 监督重启**：生产模式探测 5s 一次（2^n 退避封顶 30s，60s 窗口
  预算 5 次，耗尽标 down + 诊断事件）；ephemeral 模式禁用。journal 侧 lease：
  `WATCHDOG_LEASE_TTL_SECS=8`、`HEARTBEAT_FRESH_SECS=10`，owner 心跳每 2s
  `journal.heartbeat(generation, now)`（由 supervisor 驱动）。
  **launchd 形态下的 watchdog 真机链路 NOT TESTED。**

## 5. 代理事务安全（落地态；daemon 接线待 stage-5 余项）

- journal `<runtime>/state/recovery.json` v2：0600、原子写+fsync+目录 fsync；
  generation 每次 begin +1（更新带 expectedGeneration）；phase 词表
  prepared|applied|active|stopping|restored|external_change|failed；owner/watchdog
  均以 (pid, startTime) 标识；children 清理由 recover_journal 收尾。
- 事务顺序（硬性）：`open()` 获取 `<journal>.lock` flock；存在未终态 journal 即
  拒绝 → 必须先 `recover::recover_journal`（NET-3：先于 fresh snapshot/upstream
  解析）；随后 begin→apply→activate→begin_stop→restore。
- restore 语义：指纹不等 → phase=external_change **零写入**；字段级 CAS 与
  「apply 时写入值」比对；保留键投影回用户原状；用户改过的键剔除并写 notes；
  空配置服务投影为显式全关。
- v1（Python 归档）journal 读入自动升级：不伪造指纹（保守分支 + is_ours/
  external_change 判定），记 legacy_upgraded_at。
- 真实后端接入点：`ScProxySystemProxyBackend::new(helper_path)` +
  `ensure_helper(resources/scproxy.swift, <runtime>/bin/scproxy)`；
  TakeoverSpec/VerifyExpectation 由 daemon 从 PortsConfig 派生。
  **真实 takeover/restore 未接线**：daemon `--takeover` 记诊断后 services_only
  继续；`POST /api/takeover|proxy/restore` 501（KNOWN-LIMITATIONS §10）。

## 6. TLS / HTTP / SSE / WS 支持范围（落地态）

- **TLS**：rustls（ring provider，避免 aws-lc-rs 构建链）+ rustls-native-certs
  系统根；上游 `UpstreamTls::new(&[])` 用系统根、绝不加网关 CA；leaf cert 由
  `LeafCertAuthority::from_platform_store(<state>/ca)`（`qioqio-daemon ca init`
  本地生成，key 0600，绝不进 .app bundle）。SecTrust 接线的信任判定当前如实
  Unknown（CaTrustProbe 待 daemon 阶段接线）。
- **HTTP**：HTTP/1.1 明文 + CONNECT 隧道（frontend 18080）；MITM 18081 TLS 终止
  （token 门禁 + X-Agent-Router-* 归因头）；头清洗单一实现（headers.rs），
  frontend 与 MITM 共用；authorization/cookie 保留转发 origin。
  HTTP/2 支持是**单侧的**（最终复核修正：本报告早前「未实现 HTTP/2」表述过宽）：
  - MITM **客户端侧（本地 Agent-facing）已实现**：服务端 ALPN 同时通告
    `h2`+`http/1.1`（ready 事件广播 `alpn: ["h2","http/1.1"]`，
    crates/qioqio-gateway/src/mitm.rs:120；alpn 协商为 h2 时由
    `hyper::server::conn::http2::Builder::serve_connection` 承载，
    mitm.rs:409-415）；
  - **上游侧只有 http/1.1**：`UpstreamTls` 的 ALPN 只声明 http/1.1
    （crates/qioqio-gateway/src/tls.rs:227-228，注释自述「HTTP/2 上游为独立
    后续任务」）；客户端 h2 → 上游 h1 为协议翻译；
  - WS over HTTP/2（RFC 8441 extended CONNECT）不支持：h2 会话无 upgrade
    通道，会以 upgrade_failed 终止；Codex 原生 wss 走 http/1.1 ALPN 不受影响。
  连接池未实现：每请求一条全新上游连接（含 TLS 握手）。
- **SSE**：增量解码器（多行 data、CRLF/LF/CR、任意 chunk 分片、单事件 1MiB 上限
  → Overflow 只停扫描不碰正文）；TapBody 透传 body 绝不缓冲完整响应；TTFT
  （上游首字节）与 first_event（SSE 首个完整事件）；usage 扫描（SSE 逐事件 /
  JSON 16MiB 上限）；客户端取消 → client_cancelled（唯一终态）→ 级联关闭上游。
- **WebSocket**：自实现 RFC6455（client→mask 必须 / server→禁止，违规 1002；
  RSV 非零 1002；控制帧 FIN 且 ≤125；帧 16MiB → 1009；消息重组 32MiB → 1009；
  跨分片增量 UTF-8 校验 → 1007）。Codex 原生 wss（openai_responses）帧级 relay
  绝不退化成 HTTP；无 WS 能力 adapter 显式 501 + websocket_not_supported。
- **超时/限额**：head 15s / upstream_connect 10s / mitm_handshake 15s（对齐归档
  SOCKET_TIMEOUT=15s）；隧道建立后无空闲超时（SSE/长连接语义）；
  max_request_body_bytes 默认 64MiB，超限 413。注意（最终复核确认）：这组超时
  目前是 supervisor.rs:658 硬编码的 `Timeouts::default()`——`PATCH /api/settings`
  的 `timeout` 等运行参数尚无运行时消费者（详见 KNOWN-LIMITATIONS §12-1）。

## 7. mitmproxy_rs 实际复用范围

- 依赖形态：workspace git dep `mitmproxy`@07dae2c9（crates.io 上 0.0.1 是占位）；
  `[patch.crates-io] boringtun`@2f3c85f + Cargo.lock 固定 `internet-packet 0.2.3`
  （复现上游 v0.12.10 的 patch，rustc 1.93.1 编译需要）。
- **默认构建不编译**：feature `mitmproxy-native` 关闭时 `qioqio-capture` 仅依赖
  contract/serde/tokio。启用后复用的是 mitmproxy_rs 的**网络栈**（PacketSource /
  NativeBridge 的 flow 字节流适配），即「Redirector.app 系统扩展 → 用户态 flow」
  的传输层；HTTP 语义、策略、LLM 协议、MITM 全部是本仓 Rust 实现（不使用
  mitmproxy 的 addon/HTTP 层）。
- daemon 启用顺序（约束，接线下个阶段）：先 `probe_redirector()`（同步
  std::process，三只读命令 /usr/bin/{plutil,codesign,systemextensionsctl}，放
  spawn_blocking）+ `classify()`，非 Ready 给诊断且**不得静默回退 System Proxy**
  （回退只能用户显式选择）。
- **实机范围：未验证**（probe/classify/bridge 全部 fake transport 测试）。

## 8. 构建与打包链路（Rust 形态）

- `cargo build -p qioqio-daemon` / `cargo build --release -p qioqio-daemon`；
  CLI：`cargo build -p qioqio-cli`（bin `qioqio`）；app：`packaging/build-app.sh`
  （tauri，`--bundles app` 默认——DMG 的 Finder AppleScript 在 headless 下曾
  实测超时，stage-8 §D）。
- **release 不含**：Python runtime/venv/mitmdump、CA 私钥材料（build-release.sh
  step6 红线扫描 + verify-bundle.sh bundle 扫描双重强制）。
- 官方 Redirector.app：独立外部依赖，不嵌入、不重签（verify-bundle.sh 检出嵌入
  即 FAIL）。
- daemon 稳定安装位置（全仓唯一约定）：`~/.local/share/qioqio/bin/qioqio-daemon`；
  LaunchAgent `com.qioqio.daemon` services-only（模板恒无 `--takeover`），
  KeepAlive={SuccessfulExit:false}（优雅 shutdown exit 0 后不拉起）。
- 打包脚本红线：默认 dry-run；真实操作显式 `--apply`；卸载先恢复系统代理
  （恢复不了 rc=3 零删除）；只删归属标记/命名空间/内容级 marker 匹配的文件。

## 9. crate graph 与 cargo tree 实测

权威版本：`docs/implementation/CRATE-DEPENDENCY-GRAPH.md`（含与计划 §4.2 的
全部偏差：platform→core 未建、capture/gateway 无 core 边、gateway→platform 为
任务书要求的 0600 CA 路径语义、qioqio-proxy/net/recovery/launch 未独立成包）。

本轮实测命令与关键输出：

```console
$ cargo tree -p qioqio-app -e normal          # exit 0
qioqio-app v0.1.0 (/Volumes/data/git/qioqio/app/src-tauri)
├── log v0.4.35
├── qioqio-contract v0.1.0 (…/crates/qioqio-contract)
├── qioqio-core v0.1.0 (…/crates/qioqio-core)
…
（完整 561 行；含 "qioqio" 的行恰 3 = 自身 + 两条内部边）

$ cargo tree -p qioqio-daemon -e normal --depth 1   # 内部边全量
qioqio-daemon → contract / core / gateway / platform / policy
（外部：tokio hyper hyper-util http http-body[-util] bytes fs2 rcgen serde serde_json thiserror uuid）
```

## 10. 构建命令与真实测试结果（2026-11-22，打包/文档轮实跑）

> 证据分层说明：下表 1、7 行与最终门禁小节为**本轮/最终复核轮实跑**；
> 2–6 行是**打包/文档轮（stage-9.4）的隔离演练自述**——最终独立复核轮明确未重跑
> 这六条（会写 target/ 与产物目录，超出其只读授权），维持「报告自述、未经独立
> 复核背书」状态，引用时请注意。

| 命令 | 结果 |
|---|---|
| `cargo build -p qioqio-daemon` | exit 0（`Finished dev profile in 6.12s`，增量；最终门禁轮复测：daemon 可独立构建，通过） |
| `./packaging/build-release.sh` | **rc=0**（stage-9.4 自述）：step1 快速门 `cargo test -p qioqio-contract -q`（23+3 passed）、`cargo test -p qioqio-core -q`（3 passed）；step2 daemon/cli release 构建成功；step3 vite 2608 modules + `tauri build --bundles app` → `qioqio.app` 7.08 MiB；step5 verify-bundle ×2 PASS（bundleId=com.qioqio.desktop v0.1.0；签名 adhoc/linker-signed、spctl 拒绝=unsigned dev build 如实报告）；step6 RELEASE-MANIFEST.txt（daemon sha256=2a355b25…、cli sha256=c1aed6a8…、app.zip sha256=71b10f24…）+ SHA256SUMS + 红线扫描干净 |
| `bash -n packaging/*.sh`（8 个） | 全部 OK（stage-9.4 自述） |
| 渲染 plist + `plutil -lint` | OK；`plutil -p` 复核 ProgramArguments=`…/qioqio-daemon serve --log-level info`（无 --takeover）、KeepAlive.SuccessfulExit=0、RunAtLoad=1（stage-9.4 自述；复核轮实测确认 sed 渲染会命中模板注释块产生乱文——功能字段正确、plutil -lint 通过，纯注释可读性问题） |
| install-daemon 隔离演练 | dry-run 零写入 rc=0；`--apply --no-start` 产物（binary 0755/0700 目录/plist lint+标记）正确；幂等 unchanged；漂移 rc=1；`--upgrade` 备份后 rc=0；外部 plist rc=1（stage-9.4 自述） |
| uninstall-daemon 隔离演练 | journal phase=active → rc=3 **零删除**；phase=restored → rc=0 清干净；`--remove-shims` 只删 marker 首行匹配文件（外来文件保留）；PATH block 删除留备份且 rc 其余内容保留；CA 按 SHA-1 比对；provider keys 按 providers.json 列表；`--purge-user-config` EOF 安全跳过（stage-9.4 自述；复核轮补充：恢复门 host 匹配只认 `127.0.0.1:*`，见 KNOWN-LIMITATIONS §12-6） |
| verify-bundle 独立用例 | 阴性假 bundle PASS；阳性 4 用例（私钥/python3/嵌入 Redirector/错 bundleId）各自 rc=1（stage-9.4 自述；复核轮复测：对正常形态 bundle 的 NE-entitlement 检测正确——带 network-extension entitlement FAIL、仅良性 entitlement PASS；缺 CFBundleExecutable 畸形 fixture 下 codesign 无 entitlements 输出时打印「entitlements present」措辞与事实不符，见 KNOWN-LIMITATIONS §12-8） |
| dev-stack | 无 daemon → status 如实 rc=1；start → 隔离 dev daemon healthy（`phase=services_only, systemProxy=disabled`）；**再次 start → health 门拦截不 build/run**；stop → 优雅退出端口释放（stage-9.4 自述） |
| `cargo tree -p qioqio-app -e normal` | exit 0（输出见 §9；最终门禁轮复测：禁用依赖命中=无，通过） |

### 10.1 最终门禁（2026-11-22 独立复核轮实跑，全部通过）

| 门禁 | 结果 | 明细 |
|---|---|---|
| `cargo fmt --check` | 通过 | 无格式差异 |
| `cargo test --workspace` | 通过 | 全部测试通过 |
| `cargo clippy -D warnings` | 通过 | 无警告 |
| `cargo tree -p qioqio-app` | 通过 | 禁用依赖命中：无 |
| `cargo build -p qioqio-daemon` | 通过 | daemon 可独立构建 |
| `cargo build -p qioqio-app` | 通过 | Tauri 壳可独立构建 |
| `pnpm -C app build` | 通过 | 前端构建通过 |

### 10.2 历史轮数字勘误

`cargo test -p qioqio-daemon -p qioqio-cli` 的总数此前被记为「46 通过」——**数字
错误**：46 只是 daemon 部分（27 单测 + 15 control_api + 3 spawn_binary +
1 cli_end_to_end），漏加 CLI 的 13（5 单测 + 8 fake-control 对拍）。本轮实跑复核：
8 个 test binary 全 ok，合计 **59 passed, 0 failed**（逐套件：5/0/8/27/0/1/15/3）。
分项数字无误，总数以 59 为准；KNOWN-LIMITATIONS §10 已同步更正。

## 11. NOT TESTED（人工步骤，汇总）

1. 真实 launchd bootstrap / reboot 后 KeepAlive 与心跳链路；
2. 真实系统代理 takeover / restore / retake / conflict 全事务（scproxy helper
   真路径、networksetup 写入、SecTrust 判定）；
3. 真实 Keychain 读写与 CA 信任安装/撤销（`ca trust` 未实现；`--remove-ca`/
   `--remove-provider-keys` 只实测了「目标不存在」分支与 SHA-1 比对逻辑）；
4. 真实 Codex / Claude 流量（session secret 出示率、真实 usage、WebSocket 真链路）；
5. Redirector.app 系统扩展审批与原生捕获真机链路（probe/classify/NativeBridge
   全部 fake transport 测试）；
6. Developer ID 签名 + 公证 + Gatekeeper 验收（环境 0 证书，BLOCKED）；
7. 真实升级（旧版→新版）全流程与真实 uninstall 恢复门触发；
8. legacy pytest 全量运行（归档轮只做了 `pytest --collect-only`：421 tests
   collected；系统 Python 3.15 无 pytest，实机路径如
   `tests/test_system_proxy_real.py` 与 `scripts/test_router_system_proxy.sh`
   会触碰真实 SystemConfiguration，自动化环境不运行）。

## 12. 最终独立复核修正记录（2026-11-22）

最终门禁与独立复核轮对本报告此前内容的勘误（均已回改正文）：

1. **§2「不再被任何跟踪文件引用」为假** → 已改为如实清单（lib.rs:115-123 兜底
   死路径、README.md:4 失效链接、历史文档引用）。
2. **§6「未实现 HTTP/2」表述过宽** → 已改为单侧描述（MITM 客户侧 h2 已实现
   `mitm.rs:120,409-415`；上游仅 http/1.1 `tls.rs:227-228`）。
3. **§10 历史轮「46 passed」数字错** → 更正为 59（本轮实跑确认），见 §10.2。
4. **§10 打包/演练类 PASS 的证据等级** → 标注为 stage-9.4 轮自述、最终复核轮
   未重跑，见 §10 表头说明。
5. 复核新增的**未实现/限制项**（settings 无消费者、无 Host 头放行、journal 前向
   兼容、原子写 tmp 命名、p12 内容扫描缺口、uninstall 恢复门 host 匹配、
   uninstall 脚本 python3 依赖等）全部收录进
   `KNOWN-LIMITATIONS.md` §12，本报告不重复展开。
6. 复核中 1 条发现未获确认：build-app.sh 顶部 for 循环「死代码」判定——复核者
   自证 `--universal`/`--debug` 正是该循环解析的（`--out` 分支才是占位），不成立，
   脚本未改。

## 13. 相关文档

- 架构：`RUST-ARCHITECTURE.md`；依赖图：`CRATE-DEPENDENCY-GRAPH.md`
- 打包：`../packaging/README.md`；发布：`RELEASE-CHECKLIST.md`（§14 本轮记录）
- 限制：`KNOWN-LIMITATIONS.md` §10（daemon 端点）/ §11（打包链路）/
  §12（最终复核新增限制）
- 计划书：`stage-9-rust-migration-plan.md`（§3 映射总表 / §4.2 计划依赖图 /
  §5 运行时设计 / §6 mitmproxy spike）
