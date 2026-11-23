# QioQio 已知限制与人工验收清单（KNOWN-LIMITATIONS）

- 日期：2026-11-21 · 分支 `main`（工作区未提交状态，无 commit）
- 来源：通读 `docs/implementation/` 全部阶段报告（stage-1 ~ stage-7 共 7 份，含 stage-7 三步）与 4 份 00-* 契约/审计文档汇总而成；关键限制条目已在本文撰写时回查代码确认（引用处标注 `path:line`）。
- 口径：所有阶段报告均为「PASS（针对本阶段可实测范围）」——凡涉及真实系统代理、真实 Keychain、真实 Clash/Codex/Claude 流量、真实重启、PATH shim 安装、证书操作的项目，按无人值守安全边界一律未执行，标 **NOT TESTED**，本文逐项给出影响面与人工验证步骤。
- 状态词约定：**NOT TESTED**＝代码已实现但未在真实环境执行过；**BLOCKED**＝受外部依赖/契约缺口阻塞，当前无法实现或验收；**PARTIAL**＝已实现但覆盖面/保真度有限（如 mock 替身、诚实降级路径）。

---

## 1. 总览

| 域 | 状态 | 主要缺口 |
|---|---|---|
| Daemon / Control API / Recovery | PARTIAL | 真实 takeover 全链、launchd 安装器、真实 reboot 恢复未执行（stage-1 §4） |
| HTTP 代理前端 / 上游转发 | PARTIAL | 真实 Clash upstream、真实系统代理端到端流量未执行（stage-2 §4）；慢消费 15s 截止、DNS 形态代理环不拦（stage-2 §5） |
| Agent Launch / PATH Shim | PARTIAL | 真实 Codex/Claude、真实 TTY/Ctrl-C、shim 实装未执行（stage-3 §4）；session secret 凭据出示率未知 |
| Gateway / 策略 / Provider | PARTIAL | 真实 Keychain、真实上游 usage、Gemini 真实 passthrough 未执行（stage-4 §4）；存量 rules 迁移器未建 |
| 系统代理 / SOCKS5 | PARTIAL | 真实 takeover（含 SOCKS）、外部变更三选项实机演练未执行（stage-5 §4）；SOCKS 无 UDP/BIND（协议裁剪，`router/socks5.py:17-18`） |
| 进程发现 / 归因 | PARTIAL | 真实 Agent 归因、Network Extension 接入、QUIC/其他用户进程未执行（stage-6 §6）；System-Proxy-only 应用不能按进程 bypass（`router/policy.py:72-81`） |
| UI / 事件管线 | PARTIAL | 未对拍真实 Rust daemon；Tauri 桥未注入；SSE WebView 行为未验（stage-7 §7/第一步 §7/第二步 §4） |
| Rust daemon | BLOCKED | `crates/` 仅 291 行骨架，无 listen/bind/serve（00-repository-audit.md §5/§7） |

---

## 2. NOT TESTED 清单（按域分组，均附影响面与人工验证步骤）

### 2.1 系统代理接管 / 恢复（最高优先级人工验收项）

| # | 项目 | 状态 | 来源 | 影响面 | 人工验证建议 |
|---|---|---|---|---|---|
| 1 | 真实系统代理 takeover→verify→active→restore 全链（`POST /api/takeover` 非 dryRun） | NOT TESTED | stage-1 §4、stage-5 §4、stage-7 §7 | 核心价值链从未在真实 macOS 网络设置上运行过；`scproxy` helper 编译产物路径也未触发过（首次 takeover 自动 swiftc 编译） | 受控机器：启动 daemon（services_only）→ 读 `state/control-api-token`（0600）→ `curl -X POST -H "Authorization: Bearer <token>" http://127.0.0.1:18082/api/takeover -d '{}'` → 确认系统设置 HTTP/HTTPS 指向 127.0.0.1:18080、journal phase=active → `POST /api/proxy/restore` → `scproxy diff` 核对零差异 |
| 2 | SOCKS 接管（`takeoverSocks:true`）同一事务 | NOT TESTED | stage-5 §4 | 系统级 SOCKS 指向 18083 的写入/恢复/守卫未实测；入口未起时会按设计 409，该负路径也需实机确认 | 先 `GET /api/status` 确认 `runtime.socks.state=ok` → `POST /api/takeover {"takeoverSocks":true}` → 系统设置核对 SOCKS=127.0.0.1:18083 → restore 后核对 SOCKS 还原 |
| 3 | 外部变更三选项实机演练（keep-user / retake / restore-backup） | NOT TESTED | stage-5 §4 | 用户在运行中改系统代理（如切回 Clash）后的冲突流程从未真机演练；restore-backup 会**有意覆盖**用户配置（需 confirm） | active 状态下用系统设置把代理改走 Clash → 观察 journal `external_change` + `GET /api/recovery` → 依次实测 `POST /api/proxy/conflict/resolve` 的 `keep-user`、`retake`、`restore-backup`（先不带 confirm 应 400）→ 每步后 `GET /api/proxy/current` 核对 |
| 4 | 停止时 lastApplied 守卫实机 | NOT TESTED | stage-5 §4 | stop 时不覆盖用户配置的守卫只在 fake adapter 上验证过 | active 状态下先改系统代理再 `POST /api/proxy/restore` → 响应应 `conflict:true`、journal phase=external_change、用户配置未被覆盖 |
| 5 | `PATCH /api/ingress/system_proxy {enabled:true/false}`（UI 设置页开关触发的真实 takeover/restore） | NOT TESTED | stage-7 §7 | UI 主开关背后的正式事务从未执行（本轮只实测过 dryRun 形状；dryRun 的 `conflicts/preview` 字段也需 scproxy helper 才能完整验证） | 受控机器点设置页「系统代理」开关，验证网络可正常切换与恢复；或复跑 stage-5 冲突用例 |
| 6 | 真实 reboot 后 journal 恢复 | NOT TESTED | stage-1 §4 | 开机自启、锁文件失效、journal 恢复在真实重启下从未验证（flock 的 OS 释放行为有单测，但整链无真机证据）。**修复轮补充（NET-3）**：daemon 启动现在会自动恢复「上次接管的系统代理仍指向自己」的陈旧 journal（orchestrator `_recover_self_proxy_loop`，有针对性测试），不再出现需人工 `recover --force` 的启动拒绝/launchd 重启循环 | active 状态下重启系统 → launchd 应自动拉起（见 2.7 #31 的安装器）→ 核对代理还原 + upstream/internet 探测结果；若无 launchd 再手动 `routerctl recover --force` |
| 7 | `scproxy` helper 编译产物路径 | NOT TESTED | stage-5 §4 | helper 未编译时 `GET /api/proxy/current` 会 503 `helper_not_built`（设计行为，未实测） | 手动 `swiftc -O tools/scproxy.swift -o <runtime>/bin/scproxy -framework SystemConfiguration -framework Foundation`，或让首次 takeover 触发自动编译；随后核对 proxy/current 200 |

### 2.2 与 Clash / 真实上游的共存（详见 §5 共存注意事项）

| # | 项目 | 状态 | 来源 | 影响面 | 人工验证建议 |
|---|---|---|---|---|---|
| 8 | 真实 Clash upstream（HTTP/SOCKS 混合端口 7890）转发 | NOT TESTED | stage-2 §4 | `--upstream http://127.0.0.1:7890` 与 `socks5://` 两种 upstream 只对 dummy 替身验证过 | 启动 daemon（`--upstream http://127.0.0.1:7890`）→ `curl -x http://127.0.0.1:18080 https://example.com` → 核对流量走 Clash 且 `frontend.jsonl` decision=passthrough；SOCKS upstream 再跑一遍 |
| 9 | SOCKS5 入口（18083）经 Clash 的真实流量 | NOT TESTED | stage-5 §4 | `socks5h` 语义（域名交 Clash 解析、ATYP=0x03 透传）只对 dummy SOCKS5 验证过 | `curl --socks5-hostname 127.0.0.1:18083 https://example.com`（upstream 配 http://127.0.0.1:7890）→ 核对 `socks.jsonl` decision=passthrough、域名在 Clash 侧解析 |
| 10 | 真实系统代理接管下的端到端流量脚本（`scripts/test_router_system_proxy.sh`，6 断言） | NOT TESTED | stage-1 §4、stage-2 §4 | 会改真实系统代理，故从未运行 | 隔离/受控环境运行该脚本，逐断言核对 |
| 11 | mitmdump 真实 addon 的完整链路：系统代理/SOCKS 入口 → TLS 终止 → 捕获/改写 | PARTIAL | stage-2 §4、stage-5 §4 | 已验证「frontend→真实 mitmdump 200 + token 门禁通过」；但真实 mitmdump + SOCKS 入口 + mock gateway 的全捕获链未跑 | 隔离 runtime 启动 daemon（mitm+gateway，`socksEnabled:true`）→ 已知 endpoint 域名分别走 HTTP 与 SOCKS 入口 → 核对 `addon.jsonl` routing_decision 与 gateway 记录 |

### 2.3 真实 Agent（Codex / Claude）

| # | 项目 | 状态 | 来源 | 影响面 | 人工验证建议 |
|---|---|---|---|---|---|
| 12 | 真实 Codex HTTP / 原生 WS Responses / 工具调用多轮；Claude Code HTTP/SSE | NOT TESTED | stage-3 §4、stage-4 §4 | 所有协议适配（含 keep 默认不改写）只在 mock gateway 上验证；真实客户端对新链路（keep 默认、session secret、归因）的行为未知。**注意**：默认 keep 与旧实机脚本的 mock-* 断言不兼容（stage-4 §5.1），旧脚本需先加 route 规则或显式 header | 隔离 `AGENT_ROUTER_RUNTIME` + mock gateway 跑 `scripts/test_codex.sh`、`scripts/test_codex_ws_local.sh`（9 断言）、`tests/agents/run_claude.py`；**零真实凭据/真实模型请求**，用测试凭据打真实 endpoint 时核对 `passthrough_response` 的 `usage_quality=upstream`（见 #14） |
| 13 | session secret 与真实客户端的兼容性（reqwest/undici 是否从 userinfo 出示 Proxy-Authorization） | NOT TESTED | stage-3 §4 | 若真实客户端不出示凭据，会话归因大量降级 `best_effort`（功能不坏，但 authoritative 覆盖率可能显著低于预期） | 启动真实 Codex/Claude 各一个会话 → 抓 `frontend.jsonl` decision 的 `session_auth` 字段：`verified`=凭据已出示；`absent`=客户端不支持（归因自动降级，如实记录结论） |
| 14 | addon 对真实上游 passthrough 应答的 usage 解析（quality=upstream） | NOT TESTED | stage-4 §4 | 「上游真实 usage 解析」从未见过真实应答样本 | 隔离 runtime + 显式 bypass 或 keep 规则 → 测试凭据打一次真实 endpoint → 核对 `addon.jsonl` `passthrough_response` 的 `usage_quality=upstream` |
| 15 | Gemini 真实流量 passthrough（识别 + 不改写） | NOT TESTED | stage-4 §4 | Gemini 声明 `gateway_support=False`（只识别不伪装支持），真实流量行为未验 | 真实 Gemini 凭据打 `generativelanguage.googleapis.com` → 核对 `routing_decision` reason=`unsupported_adapter`、正文原样返回 |
| 16 | 真实 TTY / Ctrl-C / SIGTERM 交互（attach-stdio） | NOT TESTED | stage-3 §4 | pytest 无真实终端；Ctrl-C 直达子进程、退出码透传在真实终端从未验证 | `qioqio shim install --yes` + PATH block 后运行 `codex` → Ctrl-C 中断，核对子进程即时退出、退出码一致 |
| 17 | shim 实际安装（写真实 `~/.local/share/qioqio/bin`）+ 手工 PATH block 后真实命令接管 | NOT TESTED | stage-3 §4 | PATH Shim 全链（含 `shadowing` 状态展示）只有 dry-run 与隔离目录实测 | 人工执行上一步；卸载：`qioqio shim uninstall --yes` + 删除 PATH block（或 revert 库函数） |
| 18 | Router 不可用时真实 Codex 的 fail/direct 选择 | NOT TESTED | stage-3 §4 | 策略已用替身脚本实测（fail 拒绝直连 rc=2、显式 direct 才直连），真实二进制未验 | 停 daemon 后运行 `codex --version`：fail 应报错不执行；显式 `--on-unavailable direct` 才直连 |
| 19 | launchPool 耗尽真实 409（无回退） | NOT TESTED | stage-3 §4 | 池打满的真实场景未测（单测覆盖 StubLauncher 路径） | 占满 [18100,18199] 端口后 `POST /api/launch`（需先关闭 ephemeral 回退；默认回退开启时只会标 `portSource=ephemeral`） |
| 20 | 用户真实 shell 已有 NO_PROXY 的继承 | NOT TESTED | stage-3 §4 | 合并语义有单测；真实 shell 环境继承未测 | `export NO_PROXY=…` 自定义值后 launch → 核对子进程 env 与会话记录（用户项保序保留 + 追加 loopback） |

### 2.4 Keychain / Provider

| # | 项目 | 状态 | 来源 | 影响面 | 人工验证建议 |
|---|---|---|---|---|---|
| 21 | 真实 macOS Keychain 存取（`MacOSKeychainStore` 真实 `security` 调用） | NOT TESTED（**修复轮已接线**） | stage-4 §4 | **修复轮（PRIVACY-1）**：生产构造点已从 InMemoryKeyStore 换为 `production_keystore()`（control.py ApiState 与 llm_interceptor addon），Provider Key 现在会真实写入 Keychain `QioQio.ProviderKeys`；自动化测试经 `QIOQIO_KEYSTORE=memory`（tests/conftest.py autouse）隔离，绝不触碰用户钥匙串。仍未验证的是**真实钥匙串的人工验收**：`keyUpdatedAt` 在真实 Keychain 下恒为 None（`security` CLI 不暴露 per-item 时间戳，不编造） | 隔离环境启动 daemon → `PUT /api/providers/{id}/key`（测试凭据）→ 钥匙串访问 App 确认 `QioQio.ProviderKeys` 条目 → 重启 daemon 后 `GET /api/providers` 的 `keyStored` 仍为 true → `DELETE key` 后确认条目消失 |

### 2.5 进程发现 / 归因

| # | 项目 | 状态 | 来源 | 影响面 | 人工验证建议 |
|---|---|---|---|---|---|
| 22 | 真实 Codex/Claude 经 Console Launch 的端到端归因（含 #13 的凭据出示率） | NOT TESTED | stage-6 §6 | launch→frontend→discovery 全链归因只对替身进程实测过 | 隔离 runtime 启动 daemon → `qioqio launch` 真实 Agent → 核对 `frontend.jsonl` decision 的 source/confidence 与 discovery 记录一致 |
| 23 | Network Extension / Local Capture 路径的真实 PID 元数据接入 | NOT TESTED（ingestion 层语义已实现） | stage-6 §6 | `network_extension` 来源在入口强制降级 best_effort（NETransparentProxyProvider 无 audit token，宣称 authoritative 即造假——ARCH §4）；当前无真实扩展可连 | 有真实扩展环境后，核对 discovery 记录 source=network_extension、confidence=best_effort |
| 24 | 其他用户进程 / 权限不足、QUIC/HTTP3 流量的真实归因 | NOT TESTED | stage-6 §6 | 无 root、无 QUIC 环境；lsof 空 → unknown、QUIC 不入 TCP frontend 的路径由单测间接覆盖 | 以非 root 用户进程 + `curl --http3` 实测 discovery 中表现为 unknown |

### 2.6 UI / Tauri / 事件管线

| # | 项目 | 状态 | 来源 | 影响面 | 人工验证建议 |
|---|---|---|---|---|---|
| 25 | UI 对拍真实 daemon（八页 + Onboarding） | NOT TESTED | stage-7 第二步 §4、stage-6 §6 | 全部运行时验证基于隔离 mock daemon 测试替身（契约形状按 00-api-contract §3 造）；usage 聚合形状、requests 游标、SSE payload 的真实形状未对拍 | 真实 daemon 就绪后按 stage-7 第二步 §1 表逐页复验，重点：`GET /api/usage` 聚合、requests 游标分页、SSE 事件 payload（`request.completed` 兑现「已保存→已验证」闭环依赖 payload 字段 requestId/ruleId/ruleName/agentId） |
| 26 | Tauri 宿主桥注入（`window.__QIOQIO_BRIDGE__`） | **修复轮已实现**，WebView 内实机复验仍 NOT TESTED | stage-7 §7 | **修复轮（UI-API-1）**：`lib.rs::bridge_init_script()` 读 0600 token + config.json control 端口，经 `initialization_script` 注入 `{controlPort, token}`；daemon 侧为 tauri:// 页面的跨站 fetch 放行「有效 Bearer token」组合（无 token 的跨站请求仍 403）。单测 7 passed（端口解析/JSON 转义/空 token 语义）。未做的是：真实 WebView 里对运行中 daemon 的连通性/SSE 复验 | 装好壳后启动 daemon → 打开 UI，确认 Agent/规则页有真实数据（不再全离线）；按 stage-7 第三步 §3 的对拍脚本复验 |
| 27 | SSE 在 Tauri WebView 内的行为 | NOT TESTED | stage-7 §7 | `sse.ts` 用 fetch 流（EventSource 无法带鉴权头），wire 协议已逐帧对拍（49/49 PASS），但 WebView 内的运行行为未知 | Tauri 桥注入后复验 SSE 建连、心跳（15s ping / 45s 看门狗）、断线重连 |
| 28 | `health.changed` / `proxy.external_change` 的**线上**触发 | NOT TESTED | stage-7 §7 | 进程内 harness 已验（16/16 PASS），线上触发需真实网络迁移或真实外部修改 | 拔网线 / 手动改系统代理 → 观察诊断页事件与 IncidentBanner 横幅 |
| 29 | 对话框关闭动画不卸载 DOM（Base UI v1.9） | NOT TESTED（判定为原型既有/环境相关，非回归） | stage-7 第二步 §4 | 关闭后元素保留 data-closed 且可见；未改动的 Routing 抽屉同样复现，Onboarding Dialog 装配与 git HEAD 一致 | 在 Tauri WebView 中人工确认视觉卸载是否同样存在（若存在需升级/规避组件库行为） |
| 30 | SSE `Last-Event-ID` 续传（UI 侧） | PARTIAL | stage-7 第一步 §7 / 第三步 §4 | wire 协议层已实测（严格只补新事件）；UI `serverSync` 的续传恢复路径未在真实 daemon 上跑过 | 真实 daemon 就绪后：杀 SSE 连接 → 观察重连只补新事件、无重复刷新 |

### 2.7 Daemon / 产品化

| # | 项目 | 状态 | 来源 | 影响面 | 人工验证建议 |
|---|---|---|---|---|---|
| 31 | launchd 监督 Watchdog 安装器 | 安装器已交付（stage-8，见 R9）；真实安装 NOT TESTED（任务书 §D 明确本轮不装） | stage-1 §4、stage-8 §C | daemon 不会在开发机上开机自启/崩溃自拉起（真实 launchd 安装未执行）；Watchdog 本体已有单测与真实服务烟雾。**修复轮更新（NET-2）**：plist `KeepAlive` 改为 `{SuccessfulExit:false}`——显式停止以 0 退出后不再被复活，崩溃/非 0 退出才重启；**修复轮补充（NET-1）**：Watchdog 重启后的组件会写回 state 文件、owner stop() 会收养并终止它（有针对性测试），不再残留占端口孤儿 | `packaging/install-daemon.sh` 渲染 → `launchctl bootstrap gui/$(id -u)` 实机安装 → kill -9 daemon 确认 launchd 拉起 → `POST /api/shutdown` 确认**不再**被拉起（SuccessfulExit:false 语义） |
| 32 | 完整后端套件 + UI 双门禁 | 由外部脚本统一复验 | stage-7 §7 | 各阶段报告只跑针对性子集；全量套件结果以外部脚本为准 | 等待外部统一复验结果，不以任何阶段报告的子集数字替代 |
| 33 | rules.json → policy.json / models.json 存量迁移 adapter | NOT IMPLEMENTED | stage-4 §4 | 有存量规则数据的用户升级后会丢失旧改写配置（canonical 规则库为空 → 全部 keep） | 阶段 7/8 接 UI 规则页时提供一次性导入；当前无存量数据源，暂无验证对象 |
| 34 | Rust daemon（`crates/`） | BLOCKED | 00-repository-audit.md §5/§7 | 仅 291 行骨架（AppConfig+RouteTable），无 listen/bind/serve；「TS schema ↔ Rust api.rs 契约对拍」因此无从执行 | 属后续大阶段；在此之前全部 daemon 功能由 Python MVP 承担 |

---

## 3. 已知协议限制（代码有意裁剪，非缺陷）

### 3.1 SOCKS5：无 UDP ASSOCIATE / 无 BIND
- 位置：`macos-agent-router-mvp/router/socks5.py:17-18`（文件头注释「Not implemented on purpose (first version)」）、`:65-70`（REP 码定义）。
- 行为：UDP ASSOCIATE / BIND / 未知 CMD → RFC 1928 回复 **0x07**（command not supported）；未知 ATYP → **0x08**；绝不假装成功（stage-5 §2.4，27 用例覆盖）。
- **影响面**：依赖 UDP 的应用（QUIC/HTTP3、语音视频、部分游戏/PT 客户端）经 18083 入口会失败；系统代理接管 SOCKS 后，这类应用的 UDP 流量不会被 QioQio 接管（要么直连失败，要么绕过捕获）。HTTP/HTTPS（CONNECT）与域名透传不受影响。
- **人工验证建议**：用支持 `--socks5-udp` 的客户端（如 curl 不支持，可用 `danted` 客户端或自写探测脚本）连 18083 发 UDP ASSOCIATE，确认回 0x07 且连接不断；在诊断页确认 QUIC 应用表现为「未入 TCP frontend」（配合 §2.5 #24）。
- 后续方向（阶段 8 可选）：如需 UDP 捕获需扩展协议实现或明确文档声明不支持。

### 3.2 System-Proxy-only 应用：不能按进程 bypass（诚实降级）
- 位置：`router/policy.py:72-73`（`BYPASS_UNAVAILABLE_REASON`）、`:81`（`application_bypass_available`：仅 launch 来源可真实离场）、`:927-946`（bypass_all 降级）、`:1002-1133`（bypass_llm 降级与有序规则 bypass 降级）；`router/control.py:938-946`（API 门：非 launch 入口 PATCH bypass → **409 `bypass_unavailable_for_ingress`**）。
- 行为：经系统代理/SOCKS 入口（非 Console Launch）接入的应用，应用级 bypass 请求会被降级为 passthrough（canonical 决策 + trace 说明 `application_bypass_unavailable_on_ingress`）；线上行为（raw tunnel）不变，但**语义上不再是 bypass**（stage-6 §2.1/§8.4）。真正不注入代理的离场只在 launch 时可行（阶段 3 的 fail/direct）。
- **影响面**：用户对「系统代理接入的应用」设置 bypass 后，流量仍会进入 QioQio 连接层（被计数、被观察、命中 Endpoint 时仍走 MITM 链——bypass_llm 场景除外，见下）；UI 按钮据 `bypassAvailable` 禁用并解释原因，但 API 直连者可能误解。
  - 补充：bypass_llm 的降级实现在已知 Endpoint 判定**之前**即 `unsupported adapter/预检不兼容→passthrough` 之后的有序规则层，具体效果以 dry-run 为准。
- **人工验证建议**：① 对系统代理接入的应用 `PATCH /api/applications/{id} {"strategy":{"kind":"bypass"}}`，确认 409 + note；② 对 launch 会话应用同样操作，确认 200 且生效；③ `POST /api/rules/dry-run` 两阶段对比，确认 trace 中写明降级原因。

### 3.3 代理环防护只覆盖 loopback 字面量
- 来源：stage-2 §5.2。
- CONNECT authority 写**域名但解析到 loopback** 的场景不拦（直连自身端口的主路径已全拦：`frontend.py` `is_forbidden_local_target` + reserved ports + SOCKS 侧同规则）。
- **影响面**：极特殊构造（域名指向 127.0.0.1 且端口撞 QioQio 服务）可能形成代理环；常规客户端不受影响。
- **人工验证建议**：在 /etc/hosts 加一条域名 → 127.0.0.1 后 CONNECT 该域名的 QioQio 端口，观察是否被拦；若形成环需在阶段 5/7 增强 DNS 形态防护（stage-2 已记录留待按需增强）。

### 3.4 direct egress 的 DNS 泄露
- 来源：stage-5 §5.6。
- SOCKS 入口 + `direct` upstream 时 CONNECT 域名必须本地解析（无代理可携带域名）；HTTP upstream 原样携带、SOCKS5 upstream 走 ATYP=0x03 透传（不泄露）。
- **影响面**：配置 direct 时目标域名会出现在本地 DNS 查询中；配置了显式 upstream（如 Clash）则无此泄露。
- **人工验证建议**：抓本地 DNS（`tcpdump port 53` 或 dnsalc）分别在 direct 与 upstream 两种配置下走 18083，确认后者零本地解析。UI/文档应提示「域名不泄露需配置 upstream」。

### 3.5 QUIC / HTTP3 不经 QioQio
- 来源：stage-6 §6。
- 前端与 SOCKS 入口均为 TCP 代理；QUIC/UDP 流量不会进入捕获链（配合 §3.1 UDP 不支持）。
- **影响面**：强制 HTTP3 的客户端（如部分 Chrome 配置）可能绕过捕获与改写；系统代理接管对 UDP 本就无效。
- **人工验证建议**：`curl --http3` 打已知 LLM endpoint，确认 `addon.jsonl` 无记录（流量绕过）；必要时文档建议用户禁用 QUIC 或依赖浏览器回落 TCP。

### 3.6 慢消费 15s 停滞截止（既有行为，保留）
- 来源：stage-2 §5.1。
- client 方向 `SOCKET_TIMEOUT=15s` 作为 sendall 背压截止：SSE/WS 下游停滞超过 15s 会断开；上游方向无超时（长连接语义）。为不破坏已验证实机脚本而保留，产品化（阶段 8）可改可配置。
- **影响面**：下游长时间不读的客户端（极慢消费者、暂停的标签页恢复）会话被断；正常 SSE/WS 不受影响。
- **人工验证建议**：SSE 客户端暂停读取 >15s 后恢复，确认连接已断、客户端能自动重连且无数据损坏。

### 3.7 网络扩展来源诚实性（无 audit token）
- 来源：stage-6 §3（契约偏差表）、ARCH §4。
- contract §1.3 字面的 `network_extension_audit_token` 改为 `network_extension`：NETransparentProxyProvider 无 audit token，宣称 authoritative 即造假。
- **影响面**：契约对拍时 UI/TS 类型需按新词表更新（`ATTRIBUTION_SOURCE_LABEL` 无该键时原样透出不崩溃）。
- **人工验证建议**：纳入 TS↔Rust/契约对拍清单（stage-6 §3 四处偏差一并处理）。

---

## 4. 接入方式限制（Ingress）

| 接入方式 | 限制 | 来源 | 影响面与验证建议 |
|---|---|---|---|
| system_proxy | 全部流量按系统代理进入，无进程级豁免（→ §3.2）；接管有 PAC/WPAD 冲突拒绝（effective 级 + service 级，未激活的 PAC/WPAD/ExceptionsList 零写入） | stage-5 §2.1 | 验证：对配置了 PAC/WPAD 的网络服务尝试 takeover，确认拒绝并点名服务 |
| console_launch | 每会话专属 frontend + session secret；secret 依赖客户端出示 Proxy-Authorization（userinfo），不出示则归因降级 best_effort（#13）；`ALL_PROXY` 默认不注入（需 `LaunchRequest.all_proxy` 显式 opt-in） | stage-3 §2.1/§5.1 | 验证：见 #13；另测不支持 userinfo 凭据的客户端，确认 `session_auth=absent` 且功能不受损 |
| cli_wrapper（PATH Shim） | shim 脚本烘焙安装时的 repo 根与 venv python 路径——打包产品需改写为捆绑 runtime（阶段 8）；`--on-unavailable direct` 是真正的直连出口，仅显式传参生效 | stage-3 §5.5/§5.6 | 验证：移动/重命名仓库目录后运行 shim，确认 fail 报错而非静默异常；UI 如提供 direct 开关必须显式确认 |
| network_extension | 恒只读（`PATCH /api/ingress/network_extension` → 409 not_available）；无真实扩展，仅有 ingestion 语义 | stage-7 §1、stage-6 §6 | 验证：PATCH 确认 409；UI 开关应显示只读态 |
| 通用 | **修复轮（PRIVACY-3）**：`launchAllowlist` 已 fail-closed——config.json 缺省时默认 `codex`/`claude`；显式 `[]` = 全部拒绝（403 并提示配置方法）；白名单外可执行文件一律 403 `launch_not_allowed` | stage-1 §5.4 | 验证：默认配置 launch 白名单外可执行文件，确认 403；`launch codex` 不受影响；显式 `[]` 后 launch 任意路径均 403 |

---

## 5. 与 Clash 共存注意事项（汇总自 00-port-map.md、stage-2/4/5）

1. **7890 是 Clash 的，不是 QioQio 的**：`127.0.0.1:7890`（Clash/Mihomo 混合端口）仅作显式 upstream 或探测目标；**绝不**出现在任何 QioQio 监听配置（00-port-map.md §1；UI 原型把 7890 当 Gateway 端口属已迁移的历史错误，stage-7 第一步 §4 已全仓删除该默认值）。
2. **QioQio 绝不写 Clash 配置**：无任何 Clash 配置代码路径；所有权语义靠 Recovery Journal + external_change 检测（stage-5 §8）。
3. **Clash 与 QioQio 抢系统代理 = 外部变更流程**：用户运行中把系统代理改回 Clash → watchdog（HTTP/HTTPS 维度）报 external_change → 冲突三选项（keep-user 让权不抢回 / retake 重接管 / restore-backup 有意覆盖需 confirm）。**watchdog 只盯 HTTP/HTTPS**：运行中只改 SOCKS 不会触发报警（stop 时 matches_applied 兜底拦截回写）（stage-5 §5.3）。
4. **链式拓扑是预期用法**：系统代理 → QioQio frontend(18080) → upstream Clash(7890) → 外网。upstream 必须**显式**（`auto`/`system` 在 frontend 与 UpstreamManager 两层都拒绝，禁止隐式读系统代理形成自环）（stage-2 §2.1、stage-5 §2.2）。上游故障返回 502，**绝不静默切 direct**（stage-2 §2.1）。
5. **`/api/providers/{id}/test` 探测直连**，不走用户 upstream proxy：真实远程 Provider 若必须经 Clash 才可达，探测会误报失败；需后续把 upstream 显式传入（stage-4 §5.6）。
6. **默认 keep 与 Clash 矩阵脚本断言不兼容**：旧实机脚本（如 `scripts/test_router_endpoint_matrix.sh`）若断言 `X-Mock-Route` 含 mock-*，在 keep 默认下会失败——需先加 route 规则或显式 header（stage-4 §5.1）。
7. **Clash 服务真实转发 NOT TESTED**：任务书 §F 12 项中唯一未覆盖项（stage-5 §8），见 §2.2 #8/#9。
8. **端口冲突防护**：orchestrator 启动前全表冲突检测 + frontend/socks 的 reserved-ports 按请求防环；upstream 撞任何 QioQio 服务端口启动即拒（stage-2 §2.1、stage-5 §2.4）。

---

## 6. 守护与产品化限制

| # | 限制 | 来源 | 影响面 | 后续方向 |
|---|---|---|---|---|
| 1 | **Watchdog 不感知 SOCKS 维度**：`_check_once` 只监控 frontend/gateway/upstream 与 HTTP/HTTPS external_change；SOCKS listener 崩溃或 SOCKS 配置被改不触发 watchdog 动作（runtime_status 如实报 down；stop 时 matches_applied 兜底） | stage-5 §5.1 | SOCKS 接管期间入口崩溃需用户手动发现 | 阶段 6/8 把 socks 端口纳入 `_port_open` 轮询 |
| 2 | **MVP 可写配置默认落仓库 `config/` 目录**（`config_dir()` 无 env 覆盖时） | stage-7 §6 事故记录 | 直跑 daemon（不设 `AGENT_ROUTER_CONFIG_DIR`）会把 providers.json 等写进仓库；stage-7 联调曾误写并已完全复原 | Rust daemon / config.json 收敛（阶段 8）；现阶段务必带 env 隔离运行 |
| 3 | **限速 240/min 默认值**：UI 高频轮询可能触顶 429（`security.rateLimitPerMinute` 可调） | stage-1 §5.3 | 轮询式页面会间歇 429；UI 已用 SSE，风险主要在自写脚本 | 保持 SSE 优先；必要时调参 |
| 4 | **`serve` 默认 takeover=True 与 `start` 默认 services_only 语义并存**（有意保留：cli.py/scripts 兼容 vs 产品事务流） | stage-1 §5.2 | 直接 `python -m router.control serve` 会尝试接管系统代理——与无人值守边界相反 | 阶段 7 UI 一律走 `start`+`POST /api/takeover` 后统一；人工运行时注意入口选择 |
| 5 | **`stub_services` 测试开关在产品代码中**（`ROUTER_STUB_SERVICES`） | stage-1 §5.1 | 误用只会启动无捕获能力的本地 listener（不碰系统代理），危害有限 | 阶段 8 移到测试专用入口 |
| 6 | **稳定键演进会分裂历史 override 键**：`cli_wrapper` 从 `exec:` 改 `launch:` 键、解释器脚本从解释器路径改为脚本路径；旧 policy-overrides/policy.json 条目按旧键写入将不再命中（读侧无迁移） | stage-6 §8.1 | 升级后旧的应用级策略失效（当前量小、UI 未投产） | 阶段 8 做一次性键迁移 |
| 7 | **共享连接归因降级 unknown**：lsof 命中多 PID → confidence=unknown（不再静默取第一个）；浏览器类流量会普遍显示 unknown | stage-6 §2.2/§8.3 | UI 归因展示变化；路由不受影响（Endpoint-first） | 如实展示；用户教育 |
| 8 | **verify_process 每次聚合对存活 PID 各发一次 `ps`**（~10ms/app） | stage-6 §8.2 | Agent 数量大时 `GET /api/discovery` 变慢 | 阶段 8 加短 TTL 缓存 |
| 9 | **`agent-metadata.json` 无跨进程 flock**（线程锁 + 原子写） | stage-6 §6 | 多进程并发写可能竞争 | 并发 `routerctl` PATCH 压测验证；阶段 8 补 flock |
| 10 | **trace 无上限截断**：规则多时 routing_decision 记录线性增长（metadata-only 前提下可接受） | stage-4 §5.7 | 日志体积增长 | 阶段 8 加上限 |
| 11 | **`redact_args` 无法识别自由文本 Prompt**（位置参数无法与普通参数区分） | stage-3 §5.3 | argv 中的 prompt 不脱敏；缓解：默认 metadata-only、registry 0600 | 保持 metadata-only 边界 |
| 12 | **`CODEX_CA_CERTIFICATE` 变量名未经验证**（沿自 MVP 原实现） | stage-3 §5.2 | Codex Rust TLS 真实信任路径待真实测试；多余时无害，缺失需补系统 Keychain 方案 | 真实 Codex 验证（结合 #12/§2.3） |
| 13 | **`_mitm_tunnel` 应答头后残余字节被丢弃**（既有行为，mitmproxy 200 无 body，实际无影响） | stage-2 §5.4 | 未来 MITM 应答带数据需改为转发 | 监控上游行为变化 |
| 14 | **`GET /api/proxy/current` 在 helper 未编译时 503**（读端点绝不触发 swiftc） | stage-5 §5.7 | UI 首次接入需处理该错误态（提示先跑 takeover/诊断） | UI 错误态引导 |
| 15 | **两处 relay 语义重复**（SOCKS5 `relay()` 与 frontend `_pipe` 同语义非共享引用） | stage-5 §5.4 | 未来重构需两处同步 | 阶段 8 抽取共享实现 |

---

## 7. 契约缺口与有意偏差（TS↔后端对拍必读）

| # | 项 | 状态 | 来源 | 说明与验证建议 |
|---|---|---|---|---|
| 1 | `addAgent` / `removeAgent` | **BLOCKED**（契约 §3.3 无端点） | stage-7 第一步 §3、§7 | UI 如实 Toast「后端暂不支持」，不伪装成功；契约确认后补端点 |
| 2 | `PATCH /api/applications/{id}` 的 `pinned/hiddenFromDock/name` | 契约外扩展字段（后端已落地，待契约确认） | stage-7 第一步 §3、stage-6 §2.4 | 契约对拍时纳入 schema 更新 |
| 3 | `POST/PATCH/DELETE /api/bypass/{id}` 单条 CRUD | **NOT IMPLEMENTED**（UI 页面仅用 GET/PUT 全量） | stage-7 §7 | UI 需要单条编辑时补齐 |
| 4 | Request Drawer 完整 `trace` | 已接线（t-trace-wire）：gateway `FlowRecord` 携带 PolicyEvaluator 的 `trace`/`selected_rule_id`/`rule_name`，daemon 原样映射进 `RequestLog`，`/api/requests/{id}.trace` 随行返回（note 只含 host/rule/app/model 元数据） | stage-7 §7 | 真机复核抽屉 trace 区渲染（UI 已具备 `r.trace` 渲染） |
| 5 | `GET /api/agents/unknown` 为裸数组（无 contractVersion 包装） | 有意偏差 | stage-6 §3/§8.6 | 对拍时 client 校验逻辑按此例外处理 |
| 6 | `POST …/convert` 响应为 `{application: Agent}`（契约原文裸 Agent） | 有意偏差（以已交付 UI client 为准） | stage-6 §3 | 契约测试按 `{application}` 断言 |
| 7 | bypass 409 `bypass_unavailable_for_ingress`（契约 §3.3 未定义该 409） | 有意偏差 | stage-6 §3 | 作为「策略 vs 入口能力」状态冲突处理 |
| 8 | `attribution.source` 词表用 `network_extension`（非 `network_extension_audit_token`） | 有意偏差（诚实性，见 §3.7） | stage-6 §3 | schema 同步 |
| 9 | `/api/usage` 无 price 表 → 不输出 costEstimate（不编造成本） | 有意裁剪 | stage-7 §1 | UI 成本展示需 price 表先行 |
| 10 | usage SSE 缺席：SSE 流式不缓冲正文 → usage 不记录（不编造） | 有意裁剪 | stage-4 §2.5 | 流式请求 usage 仅 estimated（mock）或缺失（真实上游） |
| 11 | `keyUpdatedAt` 真实 Keychain 下恒 None | 有意（不编造） | stage-4 §5.5 | UI 时间戳显示需容忍空值 |

---

## 8. UI 侧遗留（stage-7 逐步累积）

| # | 项 | 状态 | 来源 | 影响面 / 建议 |
|---|---|---|---|---|
| 1 | TanStack Table 按 ID 增量更新未做（请求记录页为游标整页刷新 + 行级 key） | 性能项 | stage-7 第二步 §4 | 大流量下全表重渲染变慢；优化属性能项 |
| 2 | models.json→rules.json 迁移器、`POST /api/rules` 批量导入 | 未建 | stage-4 §7 | 接 UI 规则页时一次性导入 |
| 3 | UI 的 SOCKS 接管开关未做（client takeover 只发 `{dryRun}`，不发 `takeoverSocks`；后端已就绪且向后兼容） | 待 UI | stage-5 §4 | 设置页加 SOCKS 接管 toggle 后按 §2.1 #2 验收 |
| 4 | DesignNotes/Sidebar 演示入口生产隐藏已做，但演示调试菜单动作为生产 no-op Toast（组件文件行为） | 如实降级 | stage-7 第一步 §5 | 生产用户不可见，无需动作 |

---

## 8.5 修复轮记录（2026-11-21 五路审查修复，未实机复验的项如实标注）

本轮修复的对应发现编号来自审查 JSON。除下表「实机待验」列外，其余均有针对性自动化测试。

| 发现 | 修复内容 | 测试证据 | 实机待验 |
|---|---|---|---|
| UI-API-1 (P0) | Tauri 壳注入 `__QIOQIO_BRIDGE__`（token+controlPort，initialization_script）；daemon 放行「跨站 Sec-Fetch-Site + 有效 token」 | `cargo test -p qioqio-app` 7 passed；tests/test_control_security.py 新增 token-exception 用例 | WebView 内连通/SSE（#26/#27） |
| PRIVACY-1 (P0) | 生产 ProviderRegistry 接 `MacOSKeychainStore`（`production_keystore()`；`QIOQIO_KEYSTORE=memory` 供测试隔离，conftest autouse） | tests/test_providers.py 全绿（fake runner 路径） | 真实钥匙串条目核对（#21） |
| NET-1 (P1) | Watchdog 重启组件写回 state 文件；owner stop() 收养并终止新 pid；cleanup 路径可见 | tests/test_daemon_recovery.py + test_daemon_lifecycle.py 新增 2 用例 | launchd 形态下的重启-停止链（#31） |
| NET-2 (P1) | plist `KeepAlive={SuccessfulExit:false}`：优雅停止以 0 退出不再被 launchd 复活 | plist 模板 + `_serve` 既有 0 退出码；真实安装仍 #31 | launchctl 实装（#31） |
| NET-4 (P1) | `cli_wrapper.active` 改用 shadowing（PATH 真解析到 shim），detail 诚实标注「已安装未接管」 | tests/test_stage7_events.py::test_ingress_states_cli_wrapper_active_requires_shadowing | daemon 进程 PATH 与用户 shell 差异下的实际表现 |
| POLICY-1 (P1) | 控制面 evaluator `attach_providers(providers)`——dry-run 与数据面同一 provider 解析 | tests/test_rules_api.py::test_dry_run_provider_fallback_matches_data_plane | — |
| AGENT-1 (P1) | Onboarding `disabled` 映射为中性 "off"（MinusCircle），不再红色报错 | （UI 视觉项，tsc 通过；人工首启确认） | 首次运行引导页 |
| UI-API-2 (P1) | UI 协议→adapter 映射产出后端词表（anthropic_messages/openai_chat/openai_responses/openai_compat/gemini） | tsc + 既有 endpoints 测试 | UI 添加 Endpoint 全流程（#25） |
| UI-API-3 (P1) | `POST /api/agents/unknown/{id}/ignore` 支持 `{"ignored": false}`；UI 按当前状态切换并提示 | tests/test_discovery_identity.py::test_unknown_ignore_endpoint_can_unignore | UI 按钮实操（#25） |
| UI-API-4 (P1) | 新增 `FrontendLogWatcher`：frontend.jsonl 的 decision/connection.closed 配对为 `status=tunnel, strategy=passthrough` 行；`RequestStore.merge` 增量化 | tests/test_stage7_events.py::test_frontend_log_watcher_surfaces_tunnels | UI 透传筛选/抽屉（#25） |
| UI-API-5 (P1) | USER-MANUAL 改为 config.json/`PATCH /api/config` 路径；`patchPorts` 类型补 `socksEnabled`（UI 无开关入口，如实标注） | 文档；tsc | — |
| PRIVACY-2 (P1) | ~~storeBodies 开关与抽屉文案诚实化~~ **已按用户决策（2026-11-23）反转并扩展**：正文默认保留（`storeBodies` 默认 `true`，64KiB/侧截断）；**开发模式 `devMode`**（同日用户决策「保留所有字段」）下正文不截断（64MiB/侧内存护栏），记录附 `dev`（query / 请求头 / 实际发往上游的请求头 / 响应头 / 实际上游 URL + 默认映射省略的元数据），501/502 失败行同样带完整请求。头部/query 里的凭据值按 `redact`（默认 `true`）指纹化，`redact=false` 时原样保留——**「凭据恒不落盘」不再是硬边界**，改为用户开关。记录只在 daemon 内存 ring（2048 条，重启清空），不写盘。UI：请求详情抽屉新增「Exchange」页签（正文 + 头部，JSON 美化、超 20 万字符只渲染前缀、复制得全文）；列表 `GET /api/requests` 只给元数据，重载荷走 `GET /api/requests/{id}` | gateway 集成测试 dev_mode_keeps_full_bodies_* / dev_mode_with_redact_off_* / dev_mode_route_records_* / upstream_failure_row_carries_full_request / dev_mode_ws_relay_row_*；gateway 单元 redact::tests::*；daemon control_api dev_mode_detail_carries_full_request_response_and_list_stays_light；2026-11-23 真机 claude 请求 req-12 验证（6.5 万字符请求 + 1.1 万字符 SSE 响应无截断、`authorization`/`set-cookie` 掩码、无明文密钥） | 开发模式下正文不截断，长会话（大上下文 × 2048 条 ring）的内存占用未设总量上限；正文不做凭据扫描（对话内容原样） |
| PRIVACY-3 (P1) | launchAllowlist fail-closed：缺省默认 codex/claude；显式 `[]`=全拒；空表 403 附配置指引 | tests/test_daemon_config.py::test_launch_allowlist_defaults_fail_closed + 既有 403 用例 | — |
| POLICY-2 (P2) | mock gateway 启发式 decide() 改为 `--route-heuristic` 显式 opt-in；产品路径直连=keep_original；route_mode 记录改 "keep"/"rule" | tests/test_gateway.py 新增 default-keep 用例；fixture 显式 opt-in 保持原断言 | — |
| POLICY-4 (P2) | strategy 缺省按 route_mode 诚实推导（rule→route，其余 keep），不再一律伪装 canonical keep | tests/test_stage7_events.py::test_request_log_strategy_defaults_honest | — |
| POLICY-5 (P2) | RuntimeEvent 携带真实 confidence/evidence（request.completed/route.selected/agent.seen） | tests/test_stage7_events.py（既有事件用例覆盖 envelope） | — |
| UI-API-6 (P2, 部分) | `PATCH/DELETE /api/endpoints/{id}` 已实现（custom 可删、builtin 409）；`/api/bypass/{id}` 需稳定 id 持久化，改为显式 409 not_implemented（client.ts 注明） | tests/test_rules_api.py::test_endpoint_patch_and_delete_api | — |
| UI-API-7 (P2) | client.ts createRule/patchRule→`{rule}`；TakeoverResult 对齐 `{systemProxy, phase}`；LaunchSession 补 `portSource` | tsc | — |
| UI-API-8 (P2) | 添加 Endpoint/绕过的成功 Toast 移到 PUT 200 之后；bypass 文案改为「pre-TLS 绕过表」 | （UI 行为项） | #25 |
| UI-API-9 (P2) | mock.ts DEFAULT_SETTINGS.port 7890→18080（附注释） | tsc | — |
| UI-API-10 (P2) | Onboarding Control API 行读 `settings.ports.control`，不再硬编码 18082 | tsc | — |
| UI-API-11/AGENT-2 (P2) | LaunchCard 池端口文案读真实 launchPool、池满回退逐会话标注；权威归因文案限定「出示凭据时」 | tsc | #25 |
| UI-API-12 (P2) | AddProvider 先 await POST /api/providers 成功再 PUT key（失败不再发 Key 请求） | （UI 行为项；后端形状未变） | #25 |
| AGENT-3 (P2) | schema.ts 归因词表对齐 KNOWN_SOURCES（+cli_wrapper/network_extension，去陈旧 audit_token 键）；labels 补齐 | tsc | — |
| AGENT-4 (P2) | session-secret 文件读取失败→frontend 拒绝启动（ValueError），不再静默「无门禁却权威」 | （负路径语义；test_session_entry.py 全绿） | — |
| AGENT-5 (P2) | bypass 禁用理由按 agentAccess 分支：无入口时不再宣称「通过系统代理接入」 | tsc | — |
| NET-3 (P2) | daemon 启动前自动恢复「系统代理仍指向自己」的陈旧 journal（`_recover_self_proxy_loop`） | tests/test_daemon_recovery.py::test_supervisor_recovers_self_pointing_proxy_before_upstream_resolution | 真实 reboot（#6） |
| NET-5 (P2) | launch 前节流 reap_orphans（60s 一次）：SIGKILLed CLI 的孤儿 frontend 在下次 launch 时被回收 | （复用既有 reap 语义） | — |
| NET-6 (P2) | KNOWN-LIMITATIONS #6/#31 交叉引用与交付状态修正 | 文档 | — |
| POLICY-6 (P2) | 透传文案限定为「入口层（pre-TLS）不解密」；request 阶段透传语义另述 | （文案项；routing.ts） | — |
| PRIVACY-4 (P2) | addon 内部 token 改 hmac.compare_digest | （对照 control.py 同语义；无行为变化） | — |
| PRIVACY-5 (P2) | SSE 帧过 scrub_secrets（纵深防御） | 既有 SSE 用例全绿 | — |
| PRIVACY-6 (P2) | launch 会话目录 chmod 0700（stdout.log/frontend.jsonl/secret 随之不可被其他用户列出） | tests/test_launch.py 全绿 | — |

---

## 9. 验收优先级建议（人工时序）

1. **先行**：§2.1 #1/#2/#5（真实 takeover/restore/SOCKS 接管/UI 开关）——核心价值链，也是 §3.2 能力门与 §5 冲突流程的前提。
2. **随后**：§2.2 #8/#9/#11（Clash upstream + SOCKS 真实流量 + 完整 MITM 链）与 §5 各共存项。
3. **并行**：§2.3 #12/#13/#14（真实 Codex/Claude + session secret 出示率 + 真实 usage），注意先按 #6 条目更新旧脚本断言（keep 默认）。
4. **环境相关**：§2.5 #22-24（归因）、§2.1 #6（真实 reboot，需 launchd 就绪后更有意义）、§3.1/3.5（UDP/QUIC 行为）。
5. **随 Tauri 装配**：§2.6 #25-27/#29（真实 daemon 对拍、桥注入、WebView SSE、对话框动画）。
6. **阶段 8 产品化收口**：§6 全部 + §7 契约缺口 + §2.7 #31/#33。

---

## 10. Stage 9.3 Rust daemon（qioqio-daemon / qioqio-cli）端点实现状态

- 日期：2026-11-22 · 范围：`crates/qioqio-daemon`（bin `qioqio-daemon`）与 `crates/qioqio-cli`。
- 口径：daemon 是唯一 composition root（PolicyPlane + Frontend/MITM + 事件/请求记录 + 监督重启）；
  全部自动化测试只用临时 `QIOQIO_HOME` + `--ephemeral-ports`（0 端口临时监听）+
  `--insecure-test-keychain`（内存 fake），**绝不触碰真实系统代理/Keychain/launchd**。
- 已实现端点（真实返回，全部带 `X-QioQio-Contract: 1` 头与顶层 `contractVersion`）：
  `GET /api/health`（匿名 + 120/min 独立限流桶）、`GET /api/status`、`GET|PATCH /api/config`、
  `GET|PATCH /api/settings`、`POST /api/shutdown`（202 → 优雅退出 exit 0）、
  `GET /api/events`（SSE，15s 心跳，`Last-Event-ID` ring 回放，`?types=` 过滤）、
  `POST|GET /api/diagnostics/checks`（ports/config_file/ca/upstream 真实执行）、
  `GET /api/requests`、`GET /api/requests/{id}`、`GET /api/usage`、`GET /api/policy`、
  `POST /api/rules/dry-run`（唯一 PolicyEvaluator 两阶段）、`GET /api/providers`（仅 keyStored 布尔）、
  `GET /api/ingress`、`GET /api/diagnostics/events`、`GET /api/daemon/health`（status 别名）。
- **未实现端点（一律 501 `not_implemented` JSON 信封，不伪装成功）**：
  `PATCH /api/ingress/{mode}`、`POST /api/proxy/restore|retake`、
  `POST /api/proxy/conflict/resolve`、`GET /api/discovery`、
  `GET|PATCH /api/applications/{id}`、`GET /api/agents/unknown`、`POST /api/agents/unknown/{id}/(ignore|convert)`、
  `GET|POST /api/launch`、`GET /api/launch/{id}`、`POST /api/launch/{id}/stop`、
  `GET|PUT|POST /api/endpoints`、`PATCH|DELETE /api/endpoints/{id}`、
  `GET|PUT|POST /api/bypass`、`PATCH|DELETE /api/bypass/{id}`、
  `GET|POST /api/rules`、`PATCH|DELETE /api/rules/{id}`、`POST /api/rules/reorder`、
  `GET|PUT /api/models`、`GET|PATCH /api/models/catalog`、
  `POST /api/providers`、`PATCH|DELETE /api/providers/{id}`、`PUT|DELETE /api/providers/{id}/key`、
  `POST /api/providers/{id}/test`、
  `POST /api/onboarding/(env-check|backup|provider)`、`POST /api/gateway/test-request`。
  未知路径一律 404 `not_found` 信封。这些端点依赖 stage-3/5/6/7 的 launch、
  discovery 与 registry CRUD 接线。
- **system proxy 端点分级（t-takeover-apply 起）**：
  - `POST /api/takeover`：`{"dryRun":true}` 只读预检预览（零副作用）已实现；
    正式链（dryRun 缺席/false）open→begin→apply→activate 已接线，但**仅在
    backend 可用时生效**——自动化测试用显式注入/内存 Fake，生产 daemon 的
    真实 `ScProxySystemProxyBackend` 仍不接线（`test_keychain=false` 且未
    注入 → 501 `not_implemented`，绝不触碰真实系统代理）。成功回
    `Applied`（`systemProxy.state="ok"` + `phase="active"`），frontend 未
    绑定 / 请求接管 SOCKS → 409 `services_not_running`；PAC/WPAD → 409
    `pac_conflict`；journal 锁冲突/未终态事务 → 409 `transaction_conflict`；
    写失败回滚 → 5xx 信封 + journal `failed`。运行期重复请求幂等。
  - `GET /api/proxy/current|backup`：已实现（只读视图；backend 未接线时
    `current` → 501，`backup` 只读 journal 恒可用）。
  - `POST /api/proxy/restore|retake`、`POST /api/proxy/conflict/resolve`、
    `GET /api/recovery`、启动期 journal 恢复（supervisor `startup_recover`，
    `force=false`：活 owner 绝不抢）→ 已接线（t-takeover-restore ④）。
    restore/retake/resolve 仅在 backend 可用时生效（生产本阶段仍 501）；
    `GET /api/recovery` 只读 journal 恒可用（损坏 → 500 `internal`）。
    restore 的 external_change → 409 `external_change` 信封 + 被改服务归因、
    零写入（journal `external_change` 终态）；resolve 前提 `phase=external_change`
    （否则 409 `transaction_conflict`），`restore_backup` 无 `confirm` → 400
    `confirmation_required`，confirm 后**有意覆盖**（无 expected_port 守卫、
    绕过 CAS，journal 快照逐服务写回 → `restored`）。
  - `--takeover` 启动期自动接管、心跳/watchdog → 仍未接线（后续阶段）；
    运行期外部变更检测（watchdog 维度）不在 ④ 范围：active 接管中系统被
    外部改写不会主动报警，经用户 `POST /api/proxy/restore`（CAS 检出 →
    409）或下次启动的启动期恢复兜底。
- daemon 行为限制（如实记录）：
  - `upstream=auto` 本阶段解析为 **direct**（scproxy helper 未编译，无法读系统代理）；
    解析发生时记 `upstream_auto_resolved_direct` 警告日志 + 诊断事件。显式
    `http://host:port` 与 `none` 原样生效；用户依赖系统代理上网时请显式配置 upstream。
    **→ 第 8 轮 t-upstream-scutil 消解（2026-11-23，原始记录保留）**：supervisor
    启动时现在经只读 `scutil --proxy` 解析 `auto`：`HTTPSEnable=1` 且
    `HTTPSProxy`（裸 IP/hostname）+ `HTTPSPort`（1..=65535）合法 → 解析为显式
    upstream（gateway 仍只见显式值，数据面绝不隐式读系统代理；另有防环守卫：
    解析出的端口撞任何 QioQio 服务端口 → 回退 direct，覆盖「接管/恢复窗口内
    系统代理指着自己 frontend」场景）；PAC 启用 / HTTPS 未启用 / 输出形状非法 /
    scutil 执行失败 → 保持失败安全回退 direct，`upstream_auto_resolved_direct`
    警告语义保留（具体原因进 metadata-only detail，无 scutil 原文）。scutil
    执行点可注入（`ServeOptions.scutil_proxy`；ephemeral 测试路径缺省短路为
    NoScutilReader），测试全部走注入桩、零真实 scutil 子进程。
    **真机只读验证 NOT TESTED（所有者执行）**：系统代理指向 127.0.0.1:7890
    时启动 daemon → 核对 `upstream_auto_resolved` 日志与流量走 7890。
  - `--takeover`（启动期自动接管）已接受但**不执行任何系统代理写入**：记诊断事件后以
    services_only 继续（绝不假装接管）；运行期接管/恢复走
    `POST /api/takeover|proxy/retake|proxy/restore`。
  - system_proxy 组件在 `GET /api/status` 默认 `disabled`；`POST /api/takeover` 成功后
    读健康快照报 `ok` + 已接管服务列表（快照驱动，不锁事务互斥量）。watchdog/internet
    组件恒 `disabled`（未探测不假报）；upstream 仅显式配置时做 2s TCP 探测（30s 缓存）。
  - `RuntimeStatus.gateway` 报告 LLM Gateway 已接线（经内部 MITM 承载）；
    **gateway 没有独立 8787 监听**（`qioqio-gateway` crate 中 LLM 路由内嵌 MITM），
    `gateway.port` 字段显示契约配置端口 8787，详见下方依赖边偏差条目。
  - `RequestLog.trace` 已随 FlowRecord→RequestLog 接线（gateway 的
    `FlowRecord` 携带 PolicyEvaluator 的 trace/规则身份，daemon 原样映射；
    未命中规则的行 ruleId/ruleName 为 null、trace 仍如实透传）；
    `agent_id` 如实缺席（无 discovery）。
  - SOCKS（18083）未实现，恒不监听；`RuntimeStatus.socks=disabled`。
  - 策略存储文件（`<home>/config/{rules,endpoints,policy,providers,models}.json`）缺失时用
    内置默认；损坏时记诊断事件后同样回退内置默认（不引入第二套决策器，但**不会**热重载）。
  - `POST /api/shutdown` 与 SIGTERM/SIGINT 走同一优雅路径；槽内有接管事务时先
    `begin_stop → restore`（CAS 恢复系统代理，restore 结果只记 metadata 日志）再停
    Frontend/MITM；restore 失败不阻塞退出（journal 留非终态给启动期恢复，④）。
    无在途事务时行为不变（直接停监听）。
  - ephemeral（`--ephemeral-ports`）模式下监督重启任务禁用（重启会换临时端口，探测语义
    不成立）；生产模式探测 5s 一次，冷却 1s（2^n 退避，封顶 30s），60s 窗口预算 5 次，
    耗尽后组件标 down + 诊断事件，停止自动重启。
  - `GET|PATCH /api/settings` 运行参数接线状态（t-settings-wire，2026-11-23 更新，
    替换本条早前「全部无消费者」描述）：
    - `timeout` **已接线**：supervisor `derive_timeouts`（supervisor.rs）从
      settings.timeout 派生 gateway `Timeouts.upstream_connect`（消费点
      frontend.rs `UpstreamConnector::new`）。映射语义 `clamp(1..=10)`：
      **只允许收紧** gateway 历史默认 10s、不放宽（放宽涉及整体超时预算拆分，
      保留给 t-settings-limits），下限 1s 防呆；默认 settings（timeout=30）→
      clamp(30)=10s，与既有 `Timeouts::default()` 完全一致（默认行为零回归）。
      `head`/`mitm_handshake` 保持 15s 历史默认（不在「上游超时」语义内）。
    - **gateway config 是启动快照：PATCH timeout 后下次 daemon 启动才生效
      （无热重载）**；`settings_patched` 日志的 `gatewayAppliesOnNextStart`
      字段如实标记（metadata-only）。用户改 timeout=45（放宽方向）会看到
      200 成功但 upstream_connect 仍 10s——这是注释/文档明示的 clamp 语义，
      非静默失效。
    - `retries`/`concurrency`/`logRetention`/`telemetry`/`httpsInspection`
      仍为**保留字段**（接受、持久化、GET 回显，运行时无消费者；方向全部
      fail-safe：无遥测出口）。`storeBodies`/`devMode`/`redact` 自 2026-11-23
      起有真实消费者（正文捕获 / 开发模式全字段 / 头部与 query 凭据掩码），
      同为启动快照（PATCH 后下次 daemon 启动生效）。
      retries/concurrency 的真实落点拆分至 t-settings-limits。
    - **UI 状态胶囊形状错配已修复（2026-11-23）**：`GET /api/proxy/backup`
      恒回信封 `{"backup": …, "journalPhase": …}`（无记录时 `{backup:null}`
      也是真值对象），UI client 原按快照本体解析 → `proxyRows` 在
      `.services` 上抛 TypeError → `refreshStatus` 整个失败，`runtime` 写不
      进 store，胶囊恒「Gateway 已停止」（Tauri app 同样中招）。修复在 UI
      client 层：解包信封、无值归一 `null`（client.ts proxyCurrent/
      proxyBackup）+ `proxyRows` 对缺 `services` 的形状防御。
    - telemetry 注释矛盾已消解：原 settings.rs:40 注释「恒 false」与
      apply_patch 接受 true 矛盾；现注释+文档统一为「**接受任意布尔并持久化/
      回显（UI 冻结面有真实开关），daemon 无任何遥测出口，值不影响任何行为**」，
      不做 400 拒绝（详见 §12-1 尾注）。
    - ingress 仍恒写死 SystemProxy（ingress 意图的接管链归 takeover 系列任务）。
- CLI（qioqio-cli）限制：
  - 依赖面遵守 plan §4.2：**不依赖 daemon crate**（自建阻塞式 loopback HTTP 客户端）；
    布局解析与 daemon `paths.rs` 为镜像实现（同 QIOQIO_HOME/QIOQIO_APP_SUPPORT 语义），
    两份实现的一致性由双方单测对拍，未提取到 qioqio-core（core 归属其他 crate，未越界修改）。
  - `ca init` 本地路径已实现（rcgen 生成 + platform `install_ca_material` 落盘 0600；
    与 daemon `ca.rs` 为同语义副本）；`ca trust`（Keychain 写入）未实现。
  - 依赖偏差（plan §4.2 矩阵未列）：CLI 为 `ca init` 直接依赖 rcgen（本属 gateway 的
    内部实现细节），未经由共享 crate；stage-9 后续如建共享 CA crate 应收敛此边。
  - `events` 子命令为原始 SSE 帧转发（Ctrl-C 结束）；未做 `--last-id` 之外的续传状态持久化。
- 测试证据（本阶段实际运行）：
  - `cargo test -p qioqio-daemon -p qioqio-cli`：**59 通过**（daemon 27 单测 + 15
    control_api + 3 spawn_binary + 1 cli_end_to_end；CLI 5 单测 + 8 fake-control
    端点对拍；8 个 test binary 全 ok——勘误：早前记录「46 通过」只计了 daemon
    部分、漏加 CLI 的 13，分项数字无误，总数以 59 为准；2026-11-22 复核轮实跑
    逐套件 5/0/8/27/0/1/15/3 确认），
    0 失败；`cargo fmt --all -- --check` 干净；`cargo clippy -p qioqio-daemon -p qioqio-cli
    --all-targets -- -D warnings` 干净；`cargo build -p qioqio-daemon` 成功。
  - 覆盖项：health 形状与匿名限流入口、token 强制（401 信封）、Host/Origin/chunked/
    content-type/body-limit 拒绝路径、config 原子 0600 写 + 损坏隔离 + restart_required 409、
    settings PATCH 往返、SSE 心跳（注入 300ms 窗口）与 Last-Event-ID 回放、501 信封全表、
    dry-run 两阶段、requests/usage/providers/policy 视图、诊断 checks、单实例锁（同 home
    第二实例拒绝）、SIGTERM/`POST /api/shutdown` 优雅退出（exit 0）、CLI 退出码 0/1/2/3、
    CLI `ca init` 0600 复用。
  - **NOT TESTED（人工项，与本阶段自动化隔离原则一致）**：真实系统代理接管全链（#1）、
    真实 Keychain Provider Key（#21）、真实 macOS 重启恢复（#6）、真实 Clash upstream（#8）、
    `security` CLI 真实 Keychain 后端（daemon 生产 Keychain 路径已接线但测试注入 fake）。

---

## 11. Stage 9.4 打包 / 安装链路状态（2026-11-22，如实清单）

范围：`packaging/`（Rust 迁移版）与相关文档；全部验证为**隔离目录演练**，
真实安装/卸载/签名/公证未执行（无人值守边界）。证据等级：下列「已落地」各项为
stage-9.4 轮的隔离演练实测；最终独立复核轮（2026-11-22）未重跑这些写盘/演练类
命令（超出其只读授权），并对其中的措辞/覆盖缺口给出了修正——见 §12-5~§12-8。

- **已落地（stage-9.4 轮隔离演练实测；最终复核未重跑）**：
  - `packaging/build-release.sh` 全管线 rc=0：daemon（cargo release）与 Tauri app
    **分开构建**；RELEASE-MANIFEST.txt（version/target/sha256）+ SHA256SUMS.txt；
    release 目录红线扫描（无 Python runtime/venv/mitmdump、无 CA 私钥材料）。
  - `packaging/verify-bundle.sh` 红线：无 CA 私钥材料、无 Network Extension
    entitlement、**无 Python runtime**、**不嵌入 Redirector.app**（保持独立外部
    依赖，不重签）、bundleId=com.qioqio.desktop、签名状态如实报告。阴性 PASS +
    阳性 4 用例（私钥/python3/嵌入 Redirector/错 bundleId）各自 FAIL 实测。
  - `packaging/install-daemon.sh`（默认 dry-run，`--apply` 显式）：Rust daemon
    binary 安装至稳定路径 `~/.local/share/qioqio/bin/qioqio-daemon`（0700 目录/
    0755 binary，原子替换+滚动备份）；plist 渲染 + `plutil -lint`；**绝不改写**
    用户数据；外部 plist CONFLICT 拒绝；漂移需显式 `--upgrade`（先备份）。
  - `packaging/uninstall-daemon.sh` 固定顺序：**先系统代理恢复门**（scutil 只读
    探测 QioQio 端口；指向本应用→优雅 shutdown 后复查；仍指向或 journal 非终态
    → rc=3 **零删除**），再只删归属标记匹配的 plist、安装器命名空间的 binary、
    内容级 marker 归属的 shim/PATH block/CA/Provider Key（全部可选 flag+确认）。
    运行时依赖披露（最终复核补充）：本脚本有 **5 处 `/usr/bin/python3 -I` 调用**
    （`uninstall-daemon.sh:100` recovery.json phase 解析、`:119` config.json 端口
    解析、`:127` Control API shutdown POST、`:250` `--remove-shims` 改写 rc PATH
    block、`:291` providers.json 列举）——这是 macOS 系统自带解释器（本机实测
    /usr/bin/python3 为 Python 3.9.6），非归档 Python 代码 import，但与「正式运行
    不依赖 Python」叙事的偏差此前未披露，现如实记录；降级方向保守（phase 解析失败
    →视为 journal open→删除前 rc=3 零删除；shutdown 失败 `|| true` 继续；`:250`
    的 PATH block 改写无兜底，无 python3 环境会在已备份后中止脚本）。详见 §12-2
    （**第 9 轮 t-uninstall-python 已兜底改造**：无 python3 全程可完成，详见该条尾注
    与 packaging/README.md「运行时依赖披露」）。
  - `packaging/dev-stack.sh`：**先探测 daemon health，已运行就绝不 build/run**；
    隔离 `.runtime-dev` + 内存 Keychain + services-only。
  - `launchd/com.qioqio.daemon.plist.template`：Rust binary（`serve`，恒不含
    `--takeover`＝services-only），KeepAlive={SuccessfulExit:false} 保留；
    渲染后 `plutil -lint` OK。
- **RETIRED（如实报缺，不伪装）**：
  - `packaging/install-cli-shim.sh`：Python shim 实现已归档，Rust CLI 尚无
    `shim` 子命令 → 脚本如实退出 rc=1 并给出替代指引。**CLI PATH shim 是当前
    功能缺口**（影响：`qioqio` 需手动加 PATH）。
  - `packaging/migrate-config.sh`：迁移已内置于 daemon 启动路径
    （`config.rs::load_migrating`：schema 升级 / 损坏隔离 `*.corrupt-<epoch>` /
    0600 收紧；`supervisor.rs` 接线）→ 脚本退出 0 并说明，零写入。
- **NOT TESTED（人工步骤）**：
  1. 真实 `launchctl bootstrap` + reboot 后 KeepAlive 行为（plist 已 lint，未加载）；
  2. 真实系统代理指向 QioQio 时的 uninstall 恢复门（只做了 scutil 解析器 fixture
     测试与干净路径实测）；
  3. 真实 Keychain 的 CA / Provider Key 删除（`--remove-ca`/`--remove-provider-keys`
     逻辑实测用的是"目标不存在"分支 + 真实自签证书 SHA-1 比对路径）；
  4. Developer ID 签名与公证（环境无证书，BLOCKED 与 stage-8 一致）；
  5. 真实升级（旧版本→新版本）全流程。
- 依赖边与布局偏差（对拍 CI 用）：`CRATE-DEPENDENCY-GRAPH.md` §3（platform→core
  未建、capture/gateway 无 core 边、gateway→platform 为任务书要求、recovery/
  launch/proxy 未独立成包）；tauri bundle 落 workspace 根 `target/`（build-app.sh
  已兼容两布局）。

---

## 12. 最终独立复核新增限制（2026-11-22，逐条经代码事实核对）

最终门禁全部通过（`cargo fmt --check` / `cargo test --workspace` / `cargo clippy
-D warnings` / `cargo tree -p qioqio-app`（禁用依赖命中=无）/ `cargo build -p
qioqio-daemon` / `cargo build -p qioqio-app` / `pnpm -C app build`），不改变以下
**如实存在的限制**。每条均由复核轮独立确认 + 本文档维护者对源码逐条复核（命令
与行号见各条）。

| # | 严重度 | 限制 | 位置与事实 |
|---|---|---|---|
| 1 | **medium** | **settings 运行参数无运行时消费者**：`PATCH /api/settings` 接受并持久化 timeout/retries/concurrency/logRetention/redact/telemetry/httpsInspection 并回 200，`GET` 原样回显为"已生效"，但 gateway 侧超时恒为硬编码 `Timeouts::default()`（head 15s/upstream 10s/mitm 15s）、ingress 恒写死 `IngressMode::SystemProxy`。用户改 timeout=45 会看到 200 成功而实际仍 15s。方向全部 fail-safe（logging.rs scrub 无条件脱敏不受 redact 控制、store_bodies 零消费、telemetry 无出口），不伤数据安全。另 settings.rs:40 注释称 telemetry「恒 false」与 apply_patch :164 `set!(telemetry)` 接受并存储矛盾 | `crates/qioqio-daemon/src/settings.rs:143-174,40`、`crates/qioqio-daemon/src/control.rs:848-856`、`crates/qioqio-daemon/src/supervisor.rs:652-659`；复核 grep：`crates/qioqio-gateway/src/` 中 SettingsDocument/SettingsPatch/settings 引用为 0，`rt.settings` 仅 control.rs:547/702/715/814 读写回显。**→ 第 7 轮 t-settings-wire 部分消解（2026-11-23，原始记录保留）**：① timeout 已接线——supervisor `derive_timeouts` 从 settings.timeout 派生 `Timeouts.upstream_connect`（clamp 1..=10，仅收紧方向；默认 30 → 历史默认 10s 零回归），gateway config 为启动快照，PATCH 后下次启动生效（`settings_patched.gatewayAppliesOnNextStart` 披露）；② telemetry 注释矛盾已消解——采用「接受任意布尔并持久化/回显（UI 冻结面有真实开关，Settings.tsx:281），daemon 无任何遥测出口」，不 400 拒绝；③ retries/concurrency 等仍为保留字段（无消费者），真实落点拆分至新任务 t-settings-limits；④ ingress 恒写死 SystemProxy 不变。现行状态详见 §10 对应条目 |
| 2 | **medium** | **uninstall-daemon.sh 存在 5 处 `/usr/bin/python3 -I` 真实运行时调用**（recovery.json phase 解析 / config.json 端口解析 / Control API shutdown POST / `--remove-shims` rc PATH block 改写 / providers.json 列举），文档此前未披露。系统自带解释器（本机 /usr/bin/python3 = 3.9.6）可用，无 CLT 的 macOS 上卸载会受影响；`:250` 的 PATH block 改写无兜底，缺 python3 会在已备份后中止脚本 | `packaging/uninstall-daemon.sh:100,119,127,250,291`（grep 实测 5 处）；降级见 §11 对应条目。**→ 第 9 轮 t-uninstall-python 兜底改造（2026-11-23，原始记录保留）**：`:127` shutdown POST 改 `/usr/bin/curl`、`:250` 改 sed marker 定界删块（「已备份后中止」不再存在）；`:100`/`:119`/`:291` 保留 python3 主路径（零行为变化）+ sed/grep 兜底 + `QIOQIO_PYTHON3` 演练钩子——**无 python3 全程可完成**（journal 门经 sed 兜底正确判读 phase；非终态/损坏/缺字段仍保守中止零删除）；演练 `packaging/tests/uninstall-drill.sh` 10 场景 59 断言全绿。顺带修复 `:291` 形状 bug：两代真实写入方（archive providers.py / Rust ProviderRegistry::to_document）的 `providers` 均为数组，原 `.keys()` 对数组恒抛异常 → id 恒空列 → keychain 清理静默无效（修复后有 python3 时也正确列举）。剩余 python3 触点 3 处且均非硬依赖，实际严重度降为 low；披露见 packaging/README.md「运行时依赖披露」 |
| 3 | low | **Control API host_check 对缺失 Host 头放行**：`host.and_then(...)?` 在 Host 头完全缺失（或非 UTF-8、或无端口）时返回 None=不拒绝，DNS-rebinding 防护存在该缺口。危害受限：除 `/api/health`（匿名+独立限流、仅元数据）外全部端点仍需 Bearer token（常量时间比较） | `crates/qioqio-daemon/src/control.rs:301`（`let host = host.and_then(\|value\| value.to_str().ok())?;`）。**→ 第 10 轮 t-host-header 已修（2026-11-23，原始记录保留）**：判定改为无早退纯函数 `host_header_matches`（None / 非 UTF-8 / 无端口 / 端口不符 / 非 `127.0.0.1`\|`localhost` 一律 false），调用点 `if !host_check(...) { return 403 }`（`control.rs:131`）。测试：`host_header_tests` 6 单测（control.rs）+ `host_header_gate_is_fail_closed` 集成（tests/control_api.rs：无 Host/无端口/错主机 → 403，`localhost:{port}`/`127.0.0.1:{port}` → 200）；临时 daemon（ephemeral 端口 + 内存 fake keychain）实测无 Host（HTTP/1.1 与 HTTP/1.0）与无端口 Host 由 200 变 403，带 token 的无 Host `/api/status` 由 401 变 403（Host 门先于鉴权），`127.0.0.1:{port}`/`localhost:{port}` 仍 200 |
| 4 | low | **journal 前向兼容隐患**：`from_value` 把 `version >= 2` 一律按 v2 读入并强制改写 `payload.version = 2`；JournalPayload 无 `deny_unknown_fields`，未来 v3 的新增字段会被静默丢弃，且下一次 CAS 写（update/heartbeat/begin）会把 v3 journal 整体覆写降级为 v2 文档而非显式报错。当前无 v3 存在，无现行危害 | `crates/qioqio-platform/src/journal.rs:233-237`、`JOURNAL_VERSION=2`（journal.rs:35）。**→ 第 11 轮 t-journal-fwd 已修（2026-11-23，原始记录保留）**：JournalPayload 增加 `#[serde(flatten)] extra: BTreeMap<String, serde_json::Value>` 兜底（未知字段读入原样收表、CAS 回写原样落盘，保形不降级）；`from_value` 对 `version > 2` 不再把版本号强制改写为 2（内存保留磁盘版本号），仅当 phase 不在 `PHASES` 词表（语义真正未知）时显式 `InvalidPayload`——不采「一律报错拒绝」方案，因 startup_recover 把任何 load Err 当 unreadable 直接 return、`SystemProxyTransaction::open` 遇 Err 连终态 journal 也拒绝新 takeover，硬拒绝会孤儿化用户接管现场；`== 2` 与 v1 升级路径行为不变；`begin()` 仍写全新 v2 payload 整表替换（旧未知字段不带入，显式语义）。测试：`future_version_journal_roundtrips_with_unknown_fields` / `future_version_with_unknown_phase_is_rejected` / `begin_over_terminal_future_journal_writes_fresh_v2`（journal.rs tests） |
| 5 | low | **daemon 版 `write_private_atomic` 临时文件名只含 pid**（`.{name}.tmp-{pid}`，create(true)+truncate(true)），无计数器/随机后缀（platform 版 journal.rs:355-363 有 COUNTER 且 create_new）。同进程两任务并发写同一文件会撞同一 tmp 路径产生交错写入。当前所有调用点已串行化（PATCH config/settings 均先取 `rt.config` 写锁；state 写在生命周期顺序内），属潜在隐患非现行 bug | `crates/qioqio-daemon/src/paths.rs:171`；调用点 grep 全量核实 |
| 6 | low | **uninstall 恢复门 host 匹配只认 `127.0.0.1:*`**：`[[ "$hp" == 127.0.0.1:* ]]`，代理指向 `localhost:1808x`/`::1` 时门失效继续删除。本应用自身写代理恒用 127.0.0.1（`qioqio-contract/src/ports.rs:31 BIND_HOST`），仅影响用户手工配置等价 loopback 别名的场景；实测本机 scutil --proxy 指向 127.0.0.1:7890（Clash，不在 18080-18082），门正常通过 | `packaging/uninstall-daemon.sh:86` |
| 7 | low | **build-release.sh stage 目录私钥扫描是纯内容匹配**：`grep 'BEGIN .*PRIVATE KEY'` 检不出 DER 编码的 .p12（复核实测：内含私钥的 DER p12 静默通过扫描）。缓解：.app 内文件由 verify-bundle.sh 按 `*.p12` 文件名扫描拦截（实测放进 bundle→FAIL rc=1），缺口仅覆盖 stage 目录里 .app 之外的杂散文件，属纵深防御缺口非主红线绕过 | `packaging/build-release.sh:136-141`；verify-bundle.sh:26-27 |
| 8 | low | **verify-bundle.sh entitlements 措辞**：codesign 成功但未输出 entitlements（stdout 为空）时仍打印「entitlements present; no network-extension keys」，与事实不符。检测能力本身正确（复核对照实验：network-extension entitlement→FAIL rc=1、仅良性 entitlement→PASS）；Tauri 真实产物恒含 CFBundleExecutable 且 unsigned dev 构建走「no code signature」分支，实际构建影响属措辞精度 | `packaging/verify-bundle.sh:46-52` |
| 9 | low | **桌面壳 token 兜底死路径 + README 失效链接**：`runtime_state_dirs()` 第 4 候选恒指向已归档的 `<仓>/macos-agent-router-mvp/.runtime/router/state`（实测该目录仅 agent-metadata.json、无 control-api-token，当前无害；token 查找该目录排最后，取到过期 token 只会 401）；根 `README.md:4` 仍链接 `./macos-agent-router-mvp`（tracked 文件数=0，新 clone 链接失效）。README 不在 docs/ 范围、lib.rs 属代码，本轮均未改，如实记录 | `app/src-tauri/src/lib.rs:115-123`、`README.md:4`；`git ls-files macos-agent-router-mvp \| wc -l` = 0 |
| 10 | low | **仓库根游离 `.plist` 残留**：未跟踪且未被 .gitignore 忽略（`?? .plist`，3728 字节，2026-11-22 05:24 生成），内容为 plist 模板的渲染产物（占位符已替换为本机绝对路径），疑似打包演练残留，易被误提交。文件删除不在本轮「只改 docs/ markdown」授权内，待人工清理 | `git status --short` → `?? .plist`；`git check-ignore -v .plist` exit=1 |
| 11 | low | **stage-9 报告勘误（已回改）**：①「macos-agent-router-mvp 不再被任何跟踪文件引用」为假（见 §12-9 与历史文档引用清单）；②「未实现 HTTP/2」表述过宽（MITM 客户侧 h2 已实现：ready 事件广播 `alpn:["h2","http/1.1"]`、hyper http2 Builder 承载——`crates/qioqio-gateway/src/mitm.rs:120,409-415`；上游仅 http/1.1 `tls.rs:227-228`）；③ 历史轮「46 通过」总数错（实为 59，见 §10 勘误）。三处均已在 `stage-9-rust-migration.md` 正文修正 | `stage-9-rust-migration.md` §2/§6/§10.2 |
| 12 | — | **复核未确认项（1 条）**：build-app.sh 顶部 for 循环「死代码」判定不成立——复核者自证 `--universal`/`--debug` 正是该循环解析的唯一入口（`--out` 分支才是占位空操作），误删会破坏构建模式；脚本保持原样 | `packaging/build-app.sh:24-31` |
| 13 | low | **明文 WS 的 501 早退不落 FlowRecord（只记录，未改）**：第 12 轮 t-ws-rows 只给 MITM TLS 终止路径 `handle_websocket` 的 8 处握手/上游失败早退补了 Flow 落行；frontend 明文入口的 WS 501（adapter 无 WS 能力/未知 endpoint）与 mitm 明文入口（handle_plain）的 WS 501 仍只 emit `websocket_not_supported` 事件、不落 FlowRecord——/api/requests 看不到这两类 501 行（`websocket_upgrade_to_known_endpoint_is_501_with_event` 用例未注入 recorder，行为不变）。两处明文入口的决策事件（listener=frontend/mitm、phase=request）仍可见，缺口仅 Flow 行；修复时注意字段集差异：frontend 侧身份来自其进程内 resolver（无 CONNECT 行 payload 可抄），与 mitm TLS 路径的早退 helper（`record_ws_handshake_failure`，第 12 轮已接）不同形 | `crates/qioqio-gateway/src/frontend.rs:645-674`（501 分支无 flow.record）、`crates/qioqio-gateway/src/mitm.rs:482-498`（handle_plain WS 501 同）；用例 `crates/qioqio-gateway/tests/gateway_proxy.rs:1007` |
