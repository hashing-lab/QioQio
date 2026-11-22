# RUST-ARCHITECTURE — QioQio Rust 后端架构（Stage 9 实施态）

> 本文描述**当前仓库实际落地**的 Rust 架构（2026-11-22），依据为 crate 源码与
> `cargo tree` 实测；与计划书 `stage-9-rust-migration-plan.md` 的偏差见
> `CRATE-DEPENDENCY-GRAPH.md` §3。Python 归档状态见
> `stage-9-rust-migration.md`。

## 1. 进程模型

```text
┌─ launchd (gui 域, KeepAlive={SuccessfulExit:false}) ─────────────┐
│  qioqio-daemon serve            ← services-only 启动（无 --takeover）│
│  ├─ Control API    127.0.0.1:18082   (contract envelope + token)  │
│  ├─ HTTP Frontend  127.0.0.1:18080   (系统代理入口，明文/CONNECT)   │
│  ├─ MITM           127.0.0.1:18081   (TLS 终止入口，token 门禁)     │
│  └─ 内部 gateway 面板（frontend↔mitm 组合，详见 §3）               │
└───────────────────────────────────────────────────────────────────┘
┌─ QioQio.app (Tauri 2 桌面壳) ────────────────────────────────────┐
│  只读 daemon 的 settings.json/config.json + 0600 token 文件；      │
│  壳内任何代码都不 spawn/kill/等待 daemon；停止 daemon 只能走 UI 内  │
│  显式动作 POST /api/shutdown（app/src-tauri/src/lib.rs 模块注释）。 │
└───────────────────────────────────────────────────────────────────┘
官方 Redirector.app（Network Extension 宿主）：独立外部依赖，不嵌入、
不重签；原生捕获经 qioqio-capture 适配（feature mitmproxy-native，默认关）。
```

- 端口唯一来源：`qioqio-contract::ports` 常量（18080/18081/18082），监听恒
  127.0.0.1；端口只从 `config.json` 的 `PortsConfig` 读取。
- 单实例：`<home>/runtime/router/state/daemon.lock` flock
  （crates/qioqio-daemon/src/instance.rs）。
- 数据布局：`crates/qioqio-daemon/src/paths.rs` `Paths::resolve()`——
  `QIOQIO_HOME` > `QIOQIO_APP_SUPPORT` > `~/Library/Application Support/QioQio`；
  config/settings/事件/CA/token 全部 0600/0700，原子写（同目录 tempfile→fsync→
  rename→目录 fsync，`paths.rs::write_private_atomic`）。该布局与桌面壳读取路径
  一致（有测试 `layout_matches_tauri_reader_paths` 钉住）。

## 2. crate 职责（实测模块清单）

### qioqio-contract — 公共 API 稳定点
`api.rs`（canonical DTO，全 camelCase；例外：LegacyHealth.checked_at 与
DryRunPhases.pre_tls/request 刻意保留归档键名；可选字段 JSON 缺席而非 null）、
`error.rs`（ApiError{error,detail?,contractVersion} + error::codes 机器码）、
`ports.rs`（PortsConfig/PortViolation + 三个默认端口常量）、`version.rs`
（CONTRACT_VERSION=1 / CONTRACT_HEADER="X-QioQio-Contract"）。

### qioqio-core — 共享小件
`config.rs`（AppConfig/LogLevel）。注：计划中的 migration/paths/atomic 未落在
core——migration 在 daemon（config.rs::load_migrating），原子写在 daemon
paths.rs，见 CRATE-DEPENDENCY-GRAPH §3 差异表。

### qioqio-platform — 系统集成层（journal/事务/恢复/Keychain/scproxy）
- `journal.rs`：`<runtime>/state/recovery.json` v2 schema（0600、原子写+fsync+
  目录 fsync、generation/lease/heartbeat、v1(Python) 读入自动升级不伪造指纹）。
- `transaction.rs`：SystemProxyTransaction 状态机
  open→begin→apply→activate→begin_stop→restore；flock 防并发；存在未终态
  journal 即拒绝（daemon 须先 `recover::recover_journal`——NET-3）。
- `restore.rs`：restore_payload（指纹不等→external_change 零写入；字段级 CAS；
  保留键投影回用户原状；空配置服务投影为显式全关）。
- `scproxy.rs`：SystemProxyBackend；真实后端 ScProxySystemProxyBackend 经
  `ensure_helper(resources/scproxy.swift, <runtime>/bin/scproxy)` 显式编译 swift
  helper（资源副本在 crates/qioqio-platform/resources/scproxy.swift）；
  networksetup 路径可覆盖。
- `keychain.rs`：KeychainBackend trait + SecurityCli（`security` CLI、stdin 传
  秘密）；Provider Key 服务名 `QioQio.ProviderKeys`（providers.py 语义对齐）。
- `ca.rs`：CaStorePaths（`<state>/ca/qioqio-ca.crt|.key`，绝不指向 .app bundle）。
- `process.rs` / `fake.rs` / `clock.rs` / `fingerprint.rs`：进程身份、测试注入、
  指纹。
- **注意**：计划书里的 `qioqio-recovery` crate 未独立成包，语义在本 crate
  （journal/transaction/recover/restore 四个模块）。

### qioqio-policy — 决策面
`evaluator.rs`（PolicyEvaluator::new(&BypassConfig,&OrderedRuleStore,
Option<&ProviderRegistry>)；请求开始 freeze(now)->FrozenPolicy；dry_run）、
`rules.rs`/`endpoints.rs`/`bypass.rs`/`providers.rs`/`identity.rs`/
`model_selection.rs`（manual>session>application>endpoint>default + 会话亲和）、
`glob.rs`、`defaults.rs`（include_str! 绑定 tests/fixtures/*.json——golden 唯一
副本，不可移动）。决策词表与 Python 字节级一致；trace 文本是契约对齐点。

### qioqio-gateway — 数据面（frontend + MITM + LLM gateway）
- `frontend.rs`：明文 HTTP/CONNECT 入口（loopback-only、absolute-form、归因头、
  防环、可选 session secret 407）。
- `mitm.rs`：TLS 终止入口。CONNECT 后校验 `X-Agent-Router-Token`（常量时间）
  + `X-Agent-Router-App`（b64url JSON）+ Client-Port/Connection-Id；TLS 终止后
  逐请求：有界 body（413）→ adapter/original_model → PolicyPlane 决策 → LLM
  route（提交前解析 provider key；未存密钥=无凭据提交）→ forward → tap。
- `forward.rs`/`headers.rs`：响应头保真复制后统一清洗（唯一一份头清洗实现，
  frontend 与 MITM 共用；authorization/cookie 保留转发 origin）。
- `llm/`：三 adapter（Anthropic Messages / OpenAI Chat / OpenAI Responses；
  openai_compat 显式共用 chat codec）；不支持的 adapter 显式 501 拒绝伪装；
  usage 解析三协议 JSON+SSE；KeyResolver 经 platform KeychainBackend，密钥
  材料只进 Authorization 头。
- `sse.rs`/`tap.rs`：增量 SSE 解码（1MiB 单事件上限→只停扫描不碰正文）、
  TTFT/first_event/usage 扫描、客户端取消级联关闭上游（outcome=client_cancelled
  唯一终态）。
- `ws.rs`：自实现 RFC6455（mask/RSV/控制帧/16MiB 帧、32MiB 消息、增量 UTF-8
  校验、握手 accept key 常量时间比较）；WS relay 帧级透明转发。
- `flow.rs`：FlowRecord（仅元数据，camelCase）+ FlowSink trait；
  `events.rs`：事件词表（ready/connection.open/closed/decision/proxy_loop_blocked/
  session_auth_rejected/mitm_tls_failed/upstream_error/websocket_not_supported…）。
- `upstream.rs`：只接受显式 Direct|Http 路由（Auto 必须由 supervisor 先解析）。
- `tls.rs`/`secret.rs`/`identity.rs`/`authority.rs`/`config.rs`/`body.rs`/`relay.rs`/
  `policy.rs`：TLS 上下文、常量时间比较、归因身份、配置校验（Vec<PortViolation>
  →daemon 409）。
- **注意**：计划书的 `qioqio-proxy` crate 未独立成包，frontend+MITM 都在本 crate，
  API 按可独立 spawn 设计（daemon 如需子进程直接两个 bin 调各自 bind）。

### qioqio-capture — 进程发现 + 原生捕获适配
`discovery`（applicationId=sha1(stableKey)[:16]）、`flow.rs`、`redirector.rs`
（probe_redirector 只读三命令：/usr/bin/{plutil,codesign,systemextensionsctl}；
非 Ready 不得静默回退 System Proxy）、`native.rs`（NativeBridge：feature
`mitmproxy-native`；上游命令通道 unbounded，桥的有界性=app→proxy duplex capacity）。

### qioqio-daemon — 服务编排 + Control API
`supervisor.rs`（start_runtime 顺序：NET-3 自恢复先于 fresh snapshot/upstream
解析；load_migrating；端口绑定；services_only/active；RuntimeStatus 五维）、
`control.rs`（路由表 + PATCH config/settings + 501 not_implemented 信封）、
`health.rs`（匿名 /api/health + degraded 判定）、`config.rs`（load_readonly/
load_migrating：缺省写默认、schema 升级、损坏隔离 *.corrupt-<epoch>、0600 收紧）、
`settings.rs`/`requests.rs`/`events.rs`（SSE ring/replay、RequestStore、
RuntimeEvent 桥）、`token.rs`（0600 64-hex control-api-token）、`instance.rs`、
`ca.rs`、`logging.rs`、`paths.rs`、`sse.rs`。bin：`qioqio-daemon`
（serve/ca/--version；`--ephemeral-ports`/`--insecure-test-keychain` 是测试专用）。

### qioqio-cli — 用户 CLI（不依赖 daemon）
`main.rs`（--port/--home/--token；health/status/config/settings/requests/usage/
providers/policy/ingress/diagnostics/dry-run/events/shutdown/ca 子命令；退出码
0/1/2/3）、`client.rs`（loopback HTTP + Bearer；token 自动从 0600 文件发现）、
`ca.rs`（rcgen 本地生成——记录在案的依赖偏差）、`paths.rs`（与 daemon 镜像的
路径解析；plan §4.2 禁止 CLI 依赖 daemon）。

### app (qioqio-app) — Tauri 桌面壳
只读桥（settings/config/token/端口解析），不 spawn daemon；beforeDevCommand
恒 `pnpm dev`（只启动 Vite）。

## 3. 一次请求的路径（HTTPS 检查开启时）

```text
Agent (codex/claude)
  → 系统代理 127.0.0.1:18080 FrontendServer（明文 CONNECT / absolute-form）
  → 内部转发 127.0.0.1:18081 MITM（X-Agent-Router-* 头门禁，token 常量时间比较）
  → TLS 终止（leaf cert；CA 来自 <state>/ca）
  → PolicyPlane：pre-TLS 决策（host/port/endpoint）+ request 决策
      ├─ passthrough：清洗内部头后原样隧道
      └─ gateway：LlmGateway::plan（provider registry → base_url → model
         manual>session>application>endpoint>default → fallback 携带）
          → Host 重写 + 剥 origin Authorization + 注入 provider key
          → 提交上游（绝不重试）
  → TapBody：透传 body（逐帧交还 hyper，绝不缓冲全响应）+ TTFT/first_event/
    usage 扫描；客户端取消 → client_cancelled → 级联关闭上游
  → FlowRecord（仅元数据）→ FlowBridge（daemon stage-7 trace 落库注入点）
  → EventSink → events.jsonl / Control API SSE
```

WS：Codex 原生 wss（openai_responses endpoint）帧级 relay，绝不退化成普通
HTTP；无 WS 能力的 adapter 显式 501 + websocket_not_supported 事件。

## 4. 安全不变式（跨 crate）

1. 监听恒 127.0.0.1；端口只来自配置（`qioqio-contract::ports` 为默认值唯一来源）。
2. 日志/事件/FlowRecord 只记录元数据——绝不记录 prompt、Authorization、API Key、
   Cookie、完整 body（qioqio-gateway flow.rs 有序列化断言钉住）。
3. `unsafe` 全 workspace forbid（根 Cargo.toml workspace lint）。
4. token/session secret 恒 0600 落盘、常量时间比较、绝不进日志。
5. daemon 默认 services-only：launchd plist 恒无 `--takeover`；接管只能是 UI 内
   显式动作。
6. CA 私钥只在 `<home>/runtime/router/state/ca/`（0600），绝不进 .app bundle
   （verify-bundle.sh 红线强制）。
7. 系统代理写入只经 journal 事务（platform transaction.rs），崩溃恢复先于一切新
   写入（NET-3）；指纹不等 = external_change 零写入。

## 5. 与既有文档的关系

- 契约细节：`00-api-contract.md`（envelope/端点/501 清单以 daemon 实测为准，
  已知差距见 KNOWN-LIMITATIONS §10）
- 依赖图：`CRATE-DEPENDENCY-GRAPH.md`
- 迁移总报告：`stage-9-rust-migration.md`
- 发布流程：`RELEASE-CHECKLIST.md` + `../packaging/README.md`
