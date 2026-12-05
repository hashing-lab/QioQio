# 00 — 仓库审计（Stage 0）

日期：2026-11-21 · 分支 `main` · HEAD `f542373`（初始提交：Rust workspace + Tauri 桌面端骨架）
方法：本文档由契约整合员直接审计工作区得出（后端审计层由本文档补齐），UI 层引用已完成的「UI 审计」，报告层引用已完成的「报告核对」审计；所有标注「本轮实测」的检查均在本会话实际执行。

## 0. git 状态（A.1）

- `git status --short`：仅 `?? .qioqio-pack/`（未跟踪的提示词包目录）。无其他未提交修改，不需要保留合并。
- `git ls-files` 分布：`app/` 78 个、`macos-agent-router-mvp/` 111 个、`crates/` 10 个、根 5 个（.gitignore、Cargo.lock、Cargo.toml、README.md、app/pnpm-lock.yaml 计入 app）。
- 被 ignore 的运行时产物：`macos-agent-router-mvp/.runtime*/`、`.venv/`、`.pytest_cache/`（见 `macos-agent-router-mvp/.gitignore`）；`target/`、`node_modules/`、`app/dist/`、`app/src-tauri/gen/schemas/`（见根 `.gitignore`）。另有未跟踪的 `归档.zip`、`归档 2.zip` 位于 `macos-agent-router-mvp/`（历史打包，不参与构建）。

## 1. 真实目录图（A.2）

```
/Volumes/data/git/qioqio/
├── Cargo.toml / Cargo.lock        # Rust workspace 根（crates + app/src-tauri）
├── README.md                      # workspace 说明（Rust 为主、MVP 为验证参考）
├── crates/                        # Rust 骨架，合计 291 行，无任何 listener
│   ├── qioqio-core/               #   AppConfig{log_level,capture_loopback}、Error、常量（src/config.rs:33-37）
│   ├── qioqio-gateway/            #   RouteTable{agent→upstream} 内存模型（src/lib.rs）
│   ├── qioqio-capture/            #   CaptureEvent 接口形状（src/lib.rs）
│   └── qioqio-cli/                #   CLI 入口骨架（--print-config）
├── app/                           # React 19 + Vite + TS 原型 UI + Tauri 演示壳
│   ├── src/
│   │   ├── data/types.ts          #   原型数据模型（190 行，含五策略 Strategy :1-8）
│   │   ├── data/mock.ts           #   种子假数据（596 行，DEFAULT_SETTINGS.port=7890）
│   │   ├── store/useQio.ts        #   Zustand mock store（1072 行；persist key=qioqio-prototype-v1 :1027-1066）
│   │   ├── lib/simulator.ts       #   定时器假流量模拟（186 行）
│   │   ├── lib/routing.ts         #   前端第二套规则引擎 resolveRoute（:47-70）
│   │   ├── pages/                 #   Home/Traffic/Routing/Providers/Agents/Diagnostics/Settings/DesignNotes
│   │   ├── components/{agents,requests,shell,ui}/
│   │   └── onboarding/Onboarding.tsx  # 7 步引导（setTimeout 假检查；:259-261 假备份声明）
│   └── src-tauri/                 # 演示壳：1 个命令 app_info（src/lib.rs:16-24）；csp:null（tauri.conf.json:24-26）
│                                  #   capabilities 仅 core:default；依赖无 http/uds/keychain
├── macos-agent-router-mvp/        # Python 验证 MVP（router ~4.9k 行 + gateway ~2.6k 行）
│   ├── router/                    #   control.py(309) orchestrator.py(576) frontend.py(676) policy.py(393)
│   │                              #   system_proxy.py(492) recovery.py(396) launch.py(420) discovery.py(157)
│   │                              #   endpoints.py(391) model_selection.py(189) process_info.py(305)
│   │                              #   health.py(104) config.py(104) cli.py(451)
│   ├── gateway/                   #   mock_gateway.py(412) protocols.py(697) ws_responses.py(691)
│   │                              #   websocket.py(308) upstream.py(115) routing.py(102) store.py(133) probe.py(31)
│   ├── addons/llm_interceptor.py  #   mitmproxy addon（1240 行；internal token 门禁 :449-461；WS 转发）
│   ├── capture/llm.py             #   LLM 捕获结构化（326 行）
│   ├── config/                    #   endpoints.json(version 1) models.json(version 1) policy.json
│   ├── scripts/                   #   start/stop/status/routerctl/gen-ca/trust-ca + 9 个 test_*.sh
│   ├── tests/                     #   16 个 test_*.py + fixtures + agents(run_claude/run_codex)
│   ├── docs/evidence/             #   01-24 实测证据存档（本轮逐一确认存在）
│   ├── tools/scproxy.swift        #   系统代理读写辅助
│   └── 报告：README.md、FEASIBILITY-REPORT.md（新版·WS PASS）、CODEX-WS-TEST-REPORT.md、
│            SYSTEM-PROXY-VALIDATION-REPORT.md、BYPASS-COMPATIBILITY-REPORT.md、PROCESS-DISCOVERY-REPORT.md
└── .qioqio-pack/QioQio_Implementation_Prompt_Pack/   # 未跟踪
    ├── ARCHITECTURE_DECISIONS.md  #   决策基线（本审计的对照基准）
    ├── prompts/00-10              #   各阶段提示词
    ├── reference/ui/              #   原始原型 zip + DESIGN.md 等
    └── reference/validation/      #   8 份历史报告（其中 FEASIBILITY-REPORT.md / -LATEST-UPLOAD.md 为过时版本，见 §5）
```

各组件真实路径对照（A.2 要求）：

| 组件 | 真实路径 |
|---|---|
| Router（策略/决策） | `macos-agent-router-mvp/router/policy.py`（BypassPolicy）、`endpoints.py`（EndpointRegistry）、`model_selection.py` |
| Gateway | `macos-agent-router-mvp/gateway/mock_gateway.py` + `protocols.py`/`ws_responses.py`/`websocket.py`/`upstream.py`（Rust 侧仅 `crates/qioqio-gateway` 骨架） |
| mitmproxy Addon | `macos-agent-router-mvp/addons/llm_interceptor.py` |
| System Proxy Manager | `macos-agent-router-mvp/router/system_proxy.py`（快照/接管/恢复）+ `tools/scproxy.swift` |
| Recovery/Watchdog | `macos-agent-router-mvp/router/recovery.py`（Journal + watchdog 入口） |
| Frontend（HTTP 代理入口） | `macos-agent-router-mvp/router/frontend.py` |
| Endpoint Registry | `macos-agent-router-mvp/router/endpoints.py` + `config/endpoints.json` |
| Bypass Policy | `router/policy.py` + `config/policy.json` + 运行时 `state/policy-overrides.json` |
| Process Discovery | `router/discovery.py` + `router/process_info.py` |
| Launch Manager | `router/launch.py`（每会话独立 loopback 端口） |
| CLI | `router/cli.py` + `scripts/routerctl.sh`（Rust 侧 `crates/qioqio-cli` 为骨架） |
| Control API | `router/control.py`（127.0.0.1:18082） |
| 测试 | `macos-agent-router-mvp/tests/`（pytest）+ `scripts/test_*.sh`（实机）+ `crates`（cargo） |
| UI | `app/src`（原型，mock 驱动）+ `app/src-tauri`（Tauri 演示壳） |

## 2. 四类清单（A.5）

### 2.1 verified_existing（已验证存在；本轮有实测或两轮审计一致确认）

| 能力 | 证据 |
|---|---|
| Python MVP 测试套件 | 「报告核对」审计实测 `macos-agent-router-mvp/.venv/bin/python -m pytest` → **78 passed**；本轮抽查 `tests/test_endpoints_policy.py -q` → 13 passed |
| Control API 全部端点 | 本轮通读 `router/control.py:86-223`：GET health/status/discovery/endpoints/models/launch(/id)、PATCH applications/{id}、PUT endpoints/models、POST launch(/stop)、POST shutdown |
| 端口默认与冲突检测 | 本轮读 `control.py:233-236`（18082/18080/18081/8787）、`orchestrator.py:52-55`、`frontend.py:119-121` 与 `_validate_ports`（frontend.py:157-164，拒绝 listen==mitm、upstream 端口撞 listen/mitm）、`orchestrator.py:270-275`（启动前 `_port_free` 检测）、`control.py:267-269`（拒绝非 loopback 绑定） |
| 策略决策与优先级 | 本轮通读 `router/policy.py`：POLICIES=("inherit","bypass_llm","bypass_all") :28；stableKey 优先级 :43-59；pre_tls :289-316 / request :318-367（global bypass → bypass_all → endpoint bypass → bypass_llm → known→gateway → unknown→passthrough） |
| 五策略前端类型 | `app/src/data/types.ts:1-8`（inherit/route/keep/passthrough/bypass）+ `lib/routing.ts` STRATEGY_META（UI 审计引用 :119-139） |
| Recovery Journal 完整字段 | 本轮读 `router/recovery.py:111-126`：version/phase/createdAt/updatedAt/ownerPid/ownerStartedAt/expectedPort/listenHost/mitmPort/gatewayPort/controlPort/upstream/selectedServices/snapshot |
| 原子写盘 | 本轮读 `router/config.py:75-90`：atomic_write_json 临时文件 + fsync + chmod 0600 |
| 系统代理快照/恢复（SOCKS 只快照不接管） | 「报告核对」确认 + 本轮读 `system_proxy.py:32-46` PROXY_KEYS（含 SOCKS 三键/PAC/ExceptionsList）、:287-291 `_set_socks`、:321-325 `takeover_socks` 直接抛错、:391-394 restore 按 snapshot 恢复 SOCKS |
| Codex WebSocket 透明捕获 | 本轮 grep：工作区 `FEASIBILITY-REPORT.md:672`「不再返回 426」、`CODEX-WS-TEST-REPORT.md:16-34` 结论 **PASS**（101 转发、12 个 WS pytest、text/tool 双段）；addon `llm_interceptor.py` 含 `llm_websocket_enabled`/`websocket_upgrade` 处理 |
| addon internal token 门禁 | 本轮读 `addons/llm_interceptor.py:449-461`：require_internal_token 且 token 不符 → 拒绝（reason=invalid_internal_token） |
| 外部变更保护 / PAC 拒绝接管 | `orchestrator.py:507-514`（external_change 时不回写）、`orchestrator.py:224-229`（PAC/auto-discovery 拒绝）；「报告核对」另证 `recovery.py:331-338`、`system_proxy.py:336-342` |
| Launch 会话权威归因 | 本轮读 `launch.py:310-328`：launchSessionId/rootPid/processStartTime/proxyPort/status/source=console_launch/confidence=authoritative；:52-56 `_free_port()` 动态端口 |
| Discovery 追加日志 | 本轮读 `discovery.py:39-79`：JSONL 追加 + flock；applicationId = `app-`+sha1(stableKey)[:16] |
| 实机测试脚本存在 | 本轮列出 `scripts/`：test_router_system_proxy.sh、test_router_endpoint_matrix.sh、test_router_launch.sh、test_codex.sh(11 断言)、test_codex_ws_local.sh(9 断言)、test_curl_local.sh 等（「报告核对」核对过断言计数） |
| 证据存档 01-24 | 本轮 `find docs/evidence` 逐一确认 24 个文件 + README |
| Rust workspace 编译与测试 | 本轮实测 `cargo test --workspace` → **5 passed 0 failed**（core 3 + capture 1 + gateway 1） |
| UI 类型完好 | 本轮实测 `cd app && npx tsc --noEmit` → **exit 0**；UI 构建退出码 0（任务给定的基线） |
| UI 与参考原型等同 | 「UI 审计」：ZIP 解包 `diff -rq` 逐文件比对，数据/交互语义 byte-identical，差异仅 Tauri 化外壳与窗口化改动 |

### 2.2 implemented_unverified（已实现但本轮未实测；PASS 数字是报告声明，不是本轮复跑）

| 能力 | 现状 | 补验方式 |
|---|---|---|
| 系统代理实机接管/恢复 6/6 | `scripts/test_router_system_proxy.sh`（6 个 ok 断言，本轮 grep -c 确认）；会改真实系统代理，本轮禁跑 | 人工在隔离环境 `--yes` 运行 |
| Codex 真实实机 11/11、9/9 | `scripts/test_codex.sh`、`test_codex_ws_local.sh` 断言数与报告一致；需真实 Codex，本轮禁跑 | 人工带真实 Codex 运行 |
| curl 本地 19/19、endpoint matrix 8/8、launch 3/3、clash matrix | 脚本在；curl 19 断言经 helper 间接调用无法静态确认（「报告核对」） | 人工运行对应脚本 |
| Gateway SSE/流式、protocols/ws_responses 全语义 | pytest 覆盖（78 passed 含 test_websocket.py 12 个函数），本轮未逐一复跑 | 阶段移植时以测试平移验证 |
| Tauri 窗口可开 | `pnpm tauri dev` 未在本轮运行（只验证了 tsc/cargo） | 人工运行 |
| scproxy.swift 编译产物 | `.runtime/bin/scproxy` 存在但为旧产物 | 阶段重编译验证 |

### 2.3 missing（报告或决策要求、但代码不存在）

| 缺口 | 证据（本轮实测） |
|---|---|
| SOCKS5 Frontend 127.0.0.1:18083（ARCH §9「新增」） | `grep -rn '18083' macos-agent-router-mvp crates app/src`（py/rs/ts/tsx）→ 0 命中；MVP 明确拒绝 SOCKS 接管（system_proxy.py:324-325） |
| `respect_system_proxy` 实现/测试/配置 | `grep -rn respect_system_proxy` 全仓 → 唯一命中 prompt 文件 `01_STAGE_0_AUDIT_AND_CONTRACT.md:12` |
| 五策略（keep/route）后端语义、canonical PolicyEvaluator | `policy.py:28` 词表仍是 inherit/bypass_llm/bypass_all；crates 仅 AppConfig+RouteTable（本轮通读） |
| Provider CRUD/Keychain/连通性测试端点 | control.py 无 /api/providers*；crates 无 keychain 依赖 |
| 有序规则 CRUD + dry-run、requests/usage、diagnostics、settings、SSE 事件端点 | control.py 端点清单（:3-13 docstring + :86-223 实现）中均不存在 |
| IngressMode 多入口并存状态 | UI `types.ts:170` accessMode 单选、types.ts:25 Agent.access 二值；后端无 ingress 概念 |
| Rust 侧 daemon/gateway/HTTP listener | `crates/` 291 行骨架，无 listen/bind/serve（UI 审计 grep；本轮通读全部 crate 源码确认） |
| Tauri 安全桥接（token 注入/UDS/事件/CSP） | src-tauri 仅 app_info 命令；csp:null（tauri.conf.json:24-26）；capabilities 仅 core:default |

### 2.4 unsafe（存在且有风险，接入正式产品前必须处理）

| 风险 | 证据 | 处置 |
|---|---|---|
| Control API 无任何认证 | `control.py:15`「No authentication is used」；任何本机进程可 PATCH 策略/启动进程/关机 | 阶段 1 必须加本地认证/token 桥接后才接 UI |
| UI localStorage 充当权威配置 | `useQio.ts:1027-1066` 持久化 rules/settings/models/endpoints/bypass 等 | 迁移为 Daemon 事实源 + UI 暂态 |
| Onboarding 虚假安全声明 | `Onboarding.tsx:259-261` 声称已写 `~/Library/.../proxy-backup.json` 但无写盘动作 | 接真实 POST /proxy/backup 前必须删除假声明 |
| 演示横幅 + simulator 进生产 bundle | `App.tsx:172`（横幅已有）；`simulator.ts` 仍被打包 | 生产构建不启动模拟器（显式 Demo 模式） |
| Tauri CSP null | `tauri.conf.json:24-26` | 阶段 1 设白名单 CSP |
| mock 种子瑕疵 | `mock.ts:33-38` claude-sonnet-4.5 重复条目（UI 审计） | 接真实数据自然消失，无需单独修 |
| gen-ca/trust-ca 脚本 | `scripts/gen-ca.sh`、`trust-ca.sh` 存在；本阶段禁止执行 | 仅可在隔离测试中 dry-run |

## 3. 与历史报告的差异表（A.5/A.6）

| # | 历史报告声明 | 工作区实际 | 判定 |
|---|---|---|---|
| 1 | FEASIBILITY-REPORT（pack 副本 :459-460,:522）Codex WS「426/BLOCKED」 | 工作区 `macos-agent-router-mvp/FEASIBILITY-REPORT.md:672` 已是 WS 转发实现（101，不再返回 426）；CODEX-WS-TEST-REPORT.md:16 结论 PASS | **pack 副本过时**。diff 实测：pack 内 FEASIBILITY-REPORT.md 与 -LATEST-UPLOAD.md 逐字节相同，二者均为旧版；-ARCHIVE.md 反而含最新 PASS 内容（:529-534）。后续阶段以工作区 MVP 版 + ARCHIVE + CODEX-WS-TEST-REPORT 为准 |
| 2 | pytest 全绿（README.md:357 声明 78 passed） | 「报告核对」实测 78 passed；本轮抽查 1 文件 13 passed | 一致 |
| 3 | 系统代理实机 6/6、endpoint matrix 8/8、launch 3/3、curl 19/19 | 脚本与断言计数在（本轮 grep -c 核对 system_proxy=6、endpoint_matrix=8、launch=3）；本轮未运行（会改真实系统代理/需真实 Codex） | implemented_unverified |
| 4 | `respect_system_proxy` 相关测试（prompt 提及） | 全仓唯一命中是 prompt 文件本身；无实现/测试/配置 | missing；不得视为已验证 |
| 5 | ARCH §9 SOCKS5 Frontend 18083 | 代码 0 命中；MVP 拒绝 SOCKS 接管 | missing（阶段 5 项） |
| 6 | ARCH §5 五策略、唯一 PolicyEvaluator、首次默认 keep | 后端词表 inherit/bypass_llm/bypass_all；无 PolicyEvaluator 实体；无 keep 默认 | missing（本契约定义，见 00-api-contract.md） |
| 7 | ARCH §10 Provider Key 存 Keychain | 后端/前端均无（UI 只存 keyStored 布尔，mock.ts:229 等） | missing |
| 8 | ARCH §11 UI 原型问题（7890 端口/accessMode 单选/mock 驱动/localStorage） | 原样存在（UI 审计逐条定位到行） | 待迁移（本契约 00-ui-migration-map.md 必改项） |
| 9 | UI = reference/ui 相同 | 「UI 审计」diff -rq：数据与交互 byte-identical；差异仅外壳/窗口化（去 MacMenuBar/TrafficLights、加演示横幅）+ 缺 5 个原型辅助文件；工作区版本为准 | 一致 |
| 10 | MVP Control API 可复用 | 存在且测试覆盖，但 control.py:15 无认证，08_STAGE_7 A 禁止直接裸复用 | 可作为契约形状基线，安全层必须重建 |
| 11 | Rust workspace = 产品后端 | 仅 291 行骨架 + 5 个单元测试（本轮 cargo test） | Rust 各域 API 需从零建；MVP 逻辑是参考实现而非可复用二进制 |

## 4. 基线结果（E）

| 检查 | 命令 | 结果 | 执行者 |
|---|---|---|---|
| 后端完整套件 | `macos-agent-router-mvp/.venv/bin/python -m pytest` | exit 0（「报告核对」实测 78 passed in 11.70s） | 任务给定基线 + 报告核对审计 |
| 后端抽查 | 同 venv `pytest tests/test_endpoints_policy.py -q` | 13 passed | 本轮实测 |
| Rust workspace | `cargo test --workspace` | 5 passed, 0 failed | 本轮实测 |
| UI 类型检查 | `cd app && npx tsc --noEmit` | exit 0 | 本轮实测 |
| UI 构建 | pnpm build（vite） | exit 0 | 任务给定基线（本轮未复跑） |
| 实机系统代理/真实 Codex 脚本 | — | **未运行**（安全边界禁止改真实网络设置/证书） | 人工验收项 |

## 5. 风险与下一阶段依赖（E.6）

1. **安全桥接是第一依赖**：Control API 无认证 + CSP null + capabilities 最小，阶段 1（daemon 与恢复）必须先落 daemon 托管 + 本地 token/UDS 桥，UI 才允许从 mock 切到真实 API。
2. **文档版本陷阱**：任何实施者不得按 pack `reference/validation/FEASIBILITY-REPORT.md`（426/BLOCKED）设计 WS 行为；以工作区 MVP 报告与 CODEX-WS-TEST-REPORT.md 为准。建议后续阶段把 pack 副本修正或重命名（本阶段只记录，不改他人文件）。
3. **Rust 从零**：产品后端选型在 Rust workspace；MVP 是行为规格 + 测试参考（78 个 pytest 可平移），不是可复用服务。工作量重心在 daemon/gateway/frontend/policy 的 Rust 实现与契约测试。
4. **缺口清单即路线图**：§2.3 的 8 项 missing 对应阶段 1-7 的交付物；18083 SOCKS5 与 respect_system_proxy 是纯新增，无历史实现可复用。
5. **UI 迁移**：按 00-ui-migration-map.md 执行，保留视觉与页面结构；localStorage 只保留 UI 暂态。
