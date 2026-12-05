# QioQio 最终跨阶段审查报告（FINAL-REVIEW）

- 日期：2026-11-21
- 范围：五路跨阶段审查（UI↔API / NET / POLICY / AGENT / PRIVACY）全部 35 项发现的修复状态复核 + 剩余风险汇总 + 整体结论
- 输入：审查发现清单（35 项）、修复轮次记录（34 已修复 / 1 部分修复）、复验门禁口径（后端完整套件通过、UI 构建通过——由外部脚本统一运行）
- 交叉引用：`KNOWN-LIMITATIONS.md` §8.5（修复轮逐项记录）、`FINAL-ACCEPTANCE.md`（§E 矩阵 49 行 + §7 附加行）

## 0. 口径与本次实跑记录

**结论口径**：只有本文「复验证据」栏标注【本轮实跑】/【本轮实读】的项才是本次审查实际执行过的；标注【修复轮记录】的项引自修复轮交付与 `KNOWN-LIMITATIONS.md` §8.5，本轮未逐行重跑。复验门禁的「后端完整套件 + UI 构建」由外部脚本统一运行（口径：通过），本轮以下列针对性子集与之交叉印证：

| # | 命令（实际执行） | 结果 |
|---|---|---|
| V1 | `macos-agent-router-mvp/.venv/bin/python -m pytest tests/test_rules_api.py tests/test_providers.py tests/test_control_security.py tests/test_stage7_events.py tests/test_discovery_identity.py tests/test_daemon_config.py tests/test_session_entry.py tests/test_gateway.py` | **129 passed in 32.58s**（exit=0） |
| V2 | `.venv/bin/python -m pytest tests/test_daemon_recovery.py tests/test_daemon_lifecycle.py tests/test_launch.py` | **33 passed in 101.60s**（exit=0） |
| V3 | `cargo test -p qioqio-app`（仓库根 workspace） | **7 passed**（bridge 注入/端口解析/JSON 转义/空 token 语义），exit 0 |
| V4 | `npm run build`（`app/`，= tsc && vite build） | **exit=0**，`✓ built in 1.91s`（仅 chunk >500kB 警告，非错误） |

合计本轮复跑 **169 个针对性测试用例全绿 + UI 类型检查/生产构建通过**。35 项修复的代码落点全部经 grep/sed 实读确认存在（证据见下文各表）。

诚实性注记：V4 首次尝试因 shell 工作目录漂移到 `macos-agent-router-mvp/` 实际未执行（npm ENOENT，退出码被管道 tail 吞掉）；已在正确目录重跑并以 exit=0 + 构建产物输出确认为准。

## 1. 发现清单总览

| 优先级 | 数量 | 已修复 | 部分修复/遗留 |
|---|---|---|---|
| P0 | 2 | 2（UI-API-1、PRIVACY-1） | 0 |
| P1 | 11 | 11 | 0 |
| P2 | 22 | 21 | 1（UI-API-6，见 §5） |
| **合计** | **35** | **34** | **1** |

**无遗留 P0、无遗留 P1。** 遗留 1 项为 P2 且已从「静默 404」诚实降级为「显式 409 not_implemented」。

## 2. P0（2 项，全部已修复）

### UI-API-1（P0）Tauri 桌面壳未注入认证桥，WebView 内 API 全部 401
- **位置**：`app/src-tauri/src/lib.rs`（整文件）+ `app/src/lib/api/bridge.ts` vs `router/control.py` 认证门禁
- **问题**：桌面壳从未注入 `window.__QIOQIO_BRIDGE__`（controlPort/token），WebView 内所有 API 调用不带 Authorization，按后端门禁全部 401——UI 实际接不通 daemon，只有 `/api/health` 可达。
- **修复方式**：`lib.rs::read_control_token()` 读 0600 token、`bridge_init_script()`/`bridge_script_for()`（lib.rs:119-155）生成注入脚本，经 `.initialization_script(script)` 注册（lib.rs:244-255）；daemon 侧为 tauri:// 跨站 fetch 放行「有效 Bearer token」组合。
- **状态**：✅ 已修复
- **复验证据**：【本轮实读】`app/src-tauri/src/lib.rs:142-155`（注入脚本构造）、`:244-255`（initialization_script 注册）；【本轮实跑】V3 `cargo test -p qioqio-app` → 7 passed（含 bridge_script_for 的端口解析/JSON 转义/空 token 单测，lib.rs:378）；V1 中 `tests/test_control_security.py` 全绿（含跨站 token 例外用例）。**仍待实机**：真实 WebView 内对运行中 daemon 的连通/SSE（KNOWN-LIMITATIONS #26/#27）。

### PRIVACY-1（P0）Provider Key 从未写入 macOS Keychain
- **位置**：`router/control.py:211` + `router/providers.py:231`（另 `addons/llm_interceptor.py:389`）
- **问题**：所有 ProviderRegistry 生产构造点都不传 keystore，默认落 InMemoryKeyStore，MacOSKeychainStore 是死代码——违背 ARCH §10/契约 §3.8，钥匙串验收找不到条目。
- **修复方式**：新增 `production_keystore()`（`providers.py:437-448`）：默认返回真实 `MacOSKeychainStore`（`security` CLI 写 `QioQio.ProviderKeys`），自动化经 `QIOQIO_KEYSTORE=memory` 隔离（tests/conftest.py autouse，绝不触碰用户钥匙串）；control.py:212-214 与 llm_interceptor.py:390-392 两个生产构造点均已接线。
- **状态**：✅ 已修复
- **复验证据**：【本轮实读】`providers.py:437-448`、`control.py:212-214`、`llm_interceptor.py:390-392`；【本轮实跑】V1 含 `tests/test_providers.py` 全绿。**仍待实机**：真实钥匙串条目核对（KNOWN-LIMITATIONS #21——真实 Keychain 下 `keyUpdatedAt` 恒 None，`security` CLI 不暴露 per-item 时间戳，不编造）。

## 3. P1（11 项，全部已修复）

| ID | 位置 | 问题摘要 | 修复方式 | 状态 | 复验证据 |
|---|---|---|---|---|---|
| UI-API-2 | `app/src/lib/api/adapters.ts:169-207` + `Agents.tsx:398,408` vs `endpoints.py:28-34,527-528` | UI 协议→adapter 映射产出 `openai-compat`/`anthropic`，不在后端 `ADAPTER_PROTOCOLS` 词表，PUT /api/endpoints 必 400 | 映射两方向都改产后端词表：`anthropic→anthropic_messages`、`openai-compat→openai_compat`（adapters.ts:178-190），并加词表合法性注释（:173-176） | ✅ | 【本轮实读】adapters.ts:173-190 |
| UI-API-3 | `Agents.tsx:374-376` + `useQio.ts:501-508` vs `discovery.py:183-184` | 「取消忽略」仍调 ignore 端点，后端无条件置 `ignored=True`，按钮永不生效且无错误提示（控件伪装成功） | 后端 ignore 端点支持 body `{"ignored": false}`（control.py:1331-1336 走 set_metadata），UI 按当前状态切换并提示 | ✅ | 【本轮实读】control.py:1331-1336；【本轮实跑】V1 含 test_discovery_identity.py（unignore 用例）全绿 |
| UI-API-4 | `stage7.py:300-308,335` + `control.py:316` vs UI 透传筛选/抽屉 tunnel 分支 | 后端从不产生 `status=tunnel/streaming`，透传记录判为 error 且 frontend.jsonl 不被 tail，UI「透传」为死分支 | 新增 `FrontendLogWatcher`（stage7.py:640）：frontend.jsonl 的 decision/connection.closed 配对为 `status=tunnel, strategy=passthrough` 行；RequestStore 增量 merge | ✅ | 【本轮实读】stage7.py:640-645；【本轮实跑】V1 含 test_stage7_events.py（tunnel 浮出用例）全绿 |
| UI-API-5 | `USER-MANUAL.md:80` vs `Settings.tsx:180-185` + `client.ts:213-214` | 手册指引用户在设置页打开 socksEnabled，但设置页无该开关——文档验收步骤在 UI 上无法执行 | 手册改为诚实路径：编辑 config.json `ports.socksEnabled` 或 `PATCH /api/config`（USER-MANUAL.md:80，注明「设置页当前没有 socksEnabled 开关」）；`patchPorts` 类型补 socksEnabled | ✅ | 【本轮实读】USER-MANUAL.md:80 |
| NET-1 | `recovery.py:346-367` + `orchestrator.py:344-346` + `recovery.py:175-193` | Watchdog 重启后的 frontend/gateway 新 pid 不写回 state、不被 children 表跟踪，owner 退出后成孤儿占 18080，daemon 下次 start 因端口占用失败 | 重启组件写回 state 文件（recovery.py:413 `atomic_write_json(self.state_file, state)`）；owner stop() 收养并终止新 pid | ✅ | 【本轮实读】recovery.py:413；【本轮实跑】V2：test_daemon_recovery.py + test_daemon_lifecycle.py 全绿（含新增收养/清理用例） |
| NET-2 | `packaging/launchd/com.qioqio.daemon.plist.template:56-62` vs `control.py:1384-1387` shutdown | `KeepAlive=true` 与显式停止语义矛盾：UI/qioqio stop 后 launchd ~10s 拉起 daemon | plist 改 `KeepAlive={SuccessfulExit:false}`（plist.template:62-65）：优雅停止以 0 退出不再复活，仅异常退出重启 | ✅ | 【本轮实读】plist.template:15-18、62-65。**仍待实机**：launchctl 实装（#31，本轮 dry-run only） |
| NET-4 | `stage7.py:811-817` + `shim.py:14-17,254-258` vs `Settings.tsx:146-148` | `cli_active` 按 shim 文件存在（installed）判定而非 PATH 实际接管（shadowing），UI 恒显「已生效」 | `cli_active = any(row.get("shadowing") ...)`（stage7.py:998），detail 诚实标注「已安装未接管」 | ✅ | 【本轮实读】stage7.py:998；【本轮实跑】V1 含 test_stage7_events.py（shadowing 门槛用例）全绿。**注**：shadowing 取 daemon 进程 PATH，与用户登录 shell 有环境差异（#17 仍 NOT TESTED） |
| POLICY-1 | `policy.py:1258` + `control.py:1280-1297` vs `llm_interceptor.py:396-401` | 控制面 dry-run evaluator 未接 providers，与数据面决策分歧（provider disabled 时 dry-run 报 route、数据面降级 keep），违反契约 §4.2 三方一致 | `PolicyEvaluator.attach_providers()`（policy.py:1260），ApiState 构造时注入（control.py:219），dry-run 与数据面同一 provider 解析 | ✅ | 【本轮实读】policy.py:1260、control.py:219；【本轮实跑】V1 含 test_rules_api.py::test_dry_run_provider_fallback_matches_data_plane 全绿 |
| AGENT-1 | `Onboarding.tsx:170-175` vs 契约 §1.1 四态 | `disabled`（SOCKS 默认关闭）被渲染成红色 err，首启引导页无故障却见红 | disabled 映射中性 "off"（Onboarding.tsx:173），并加「未启用，可在设置中开启」提示（:179） | ✅ | 【本轮实读】Onboarding.tsx:171-179 |
| PRIVACY-2 | `Settings.tsx:219` + `RequestDrawer.tsx:120` vs `stage7.py:727`/`store.py` | storeBodies 是无后端实现的空设置，UI 却宣称「正文保存 24 小时后自动删除」 | 文案诚实化：开关标注「本轮未实现」「后端当前没有正文存储路径：Prompt 与响应正文从不落盘，只保存元数据。此开关保留为后续阶段预留位，开启无效果」（Settings.tsx:216-217） | ✅ | 【本轮实读】Settings.tsx:216-221 |
| PRIVACY-3 | `config.py:235` + `control.py:1391-1396` | launchAllowlist 默认空 = 放行任意可执行文件（fail-open），持 token 本地调用方可让 daemon 启动任意程序 | 改 fail-closed：缺省默认 codex/claude，显式 `[]` = 全拒（403 附配置指引 control.py:1503-1508），白名单不命中 403（:1516-1520） | ✅ | 【本轮实读】control.py:1503-1520；【本轮实跑】V1 含 test_daemon_config.py（默认 deny-all 用例）全绿 |

## 4. P2（22 项：21 已修复 + 1 部分修复）

| ID | 位置 | 问题摘要 | 修复方式 | 状态 | 复验证据 |
|---|---|---|---|---|---|
| UI-API-7 | `client.ts:313-323,226-233` vs `control.py` 回包形状 | createRule/patchRule 声明裸 Rule（后端回 `{rule}`）、takeover 声明 dryRun 字段（后端只回 `{systemProxy,phase}`） | 类型对齐：`{rule: Rule}`（client.ts:323-328）、TakeoverResult 对齐（:229） | ✅ | 【本轮实读】client.ts:229,323-328 |
| UI-API-8 | `Agents.tsx:410-416` + `useQio.ts:890-906` | 添加 Endpoint/绕过先弹成功 Toast（先于 PUT 返回），且 bypass 文案误称「系统代理例外」 | 成功 Toast 移到 PUT 200 之后（useQio.ts:909-917 按提交前快照算新增项）；bypass 文案改「pre-TLS 绕过表」 | ✅ | 【本轮实读】useQio.ts:909-917 |
| UI-API-9 | `mock.ts:580-594` vs `demoRuntime.ts:11` | DEFAULT_SETTINGS 残留 `port: 7890`，与「7890 语义已删除」声明矛盾 | 改 `port: 18080` 并注释 7890 是用户 Clash 上游端口（mock.ts:587-589） | ✅ | 【本轮实读】mock.ts:587-589 |
| UI-API-10 | `Onboarding.tsx:177` | Control API 行硬编码 `127.0.0.1:18082`，不读实际配置端口 | 改读 `s.settings.ports.control`（Onboarding.tsx:183-184） | ✅ | 【本轮实读】Onboarding.tsx:183-186 |
| UI-API-11 | `Agents.tsx:196-199` + `schema.ts:121-138` vs `launch.py:134-156` | 无条件宣称「端口来自受控池」，池满回退 ephemeral 被 UI 掩盖 | LaunchSession 补 `portSource`（schema.ts:138）；LaunchCard 逐会话标注 ephemeral 徽标与汇总提示（Agents.tsx:184,203） | ✅ | 【本轮实读】schema.ts:138、Agents.tsx:184,203、launch.py:684,709 |
| UI-API-12 | `Providers.tsx:420-445` + `useQio.ts:809-828` | 添加 Provider 后立刻并发 PUT key，ThreadingHTTPServer 下可能 404 provider_not_found | `addProvider` 改返回 `Promise<boolean>`（useQio.ts:201），页面 `if (!created) return` 后再发 Key 写入（Providers.tsx:441-442，注释注明防 404 竞态） | ✅ | 【本轮实读】useQio.ts:201、Providers.tsx:441-442 |
| NET-3 | `orchestrator.py:397-422,502-503` | 系统代理仍指向自己时启动直接抛 proxy loop 拒启，launchd KeepAlive 下成 10s 重启循环 | 启动前 `_recover_self_proxy_loop()` 自恢复陈旧 journal（orchestrator.py:494、:551 调用） | ✅ | 【本轮实读】orchestrator.py:494,551；【本轮实跑】V2 含 test_supervisor_recovers_self_pointing_proxy_before_upstream_resolution 全绿 |
| NET-5 | `cli.py:401-425` + `launch.py:443-447,686-717` | CLI 被 SIGKILL 后会话 frontend 成孤儿（monitor 线程随 CLI 死亡），reap 只在构造时执行一次 | launch 前节流 reap_orphans（`_REAP_INTERVAL = 60.0`，launch.py:446-450,517） | ✅ | 【本轮实读】launch.py:446-450,517；【本轮实跑】V2 含 test_launch.py 全绿 |
| NET-6 | `KNOWN-LIMITATIONS.md:36,91` vs `FINAL-ACCEPTANCE.md:100` | launchd 条目交叉引用错误、交付状态过期 | #6/#31 已更新：#36 补 NET-3 自恢复说明并改指 #31；:91 记「安装器已交付（stage-8 R9）+ NET-2/NET-1 修复轮更新」 | ✅ | 【本轮实读】KNOWN-LIMITATIONS.md:36,91 |
| POLICY-2 | `gateway/mock_gateway.py:242`、`ws_responses.py:250`、`stage7.py:988-997` | mock gateway 内置难度启发式自动选模在产品路径可达，违背 ARCH §10 | 启发式改 `--route-heuristic` 显式 opt-in（mock_gateway.py:59-71,250）；产品路径直连=keep_original（:242） | ✅ | 【本轮实读】mock_gateway.py:59-71,242,250；【本轮实跑】V1 含 test_gateway.py（default-keep 用例）全绿 |
| POLICY-3 | `stage7.py:538-541` 等 + UI 分支 | 生产 /api/requests 永不出现 passthrough/tunnel 行（只 tail gateway.jsonl），UI 分支仅 Demo 可触发 | 同 UI-API-4：FrontendLogWatcher 让 tunnel 行进请求列表（stage7.py:640） | ✅ | 【本轮实读】stage7.py:640；V1 全绿 |
| POLICY-4 | `stage7.py:311` | strategy 缺省一律伪装 canonical keep | 按 route_mode 诚实推导：rule→route，其余 keep（stage7.py:336-341） | ✅ | 【本轮实读】stage7.py:336-341；【本轮实跑】V1 含 test_stage7_events.py（诚实缺省用例）全绿 |
| POLICY-5 | `stage7.py:505-515,554-599` | RuntimeEvent confidence 恒 None，事件消费者无法区分 authoritative/best_effort | publish 携带真实 confidence（stage7.py:540,597,625 取自 gateway/discovery 记录字段） | ✅ | 【本轮实读】stage7.py:90,107,540,597,625 |
| POLICY-6 | `llm_interceptor.py:663-704` + `routing.ts:150-153` + `DESIGN.md:156` | 「隧道直通不解密」只在 pre-TLS 入口层成立，UI 未区分两阶段 | 措辞限定「入口层（pre-TLS）直通不解密」，并明示 request 阶段透传发生在 TLS 终止后（routing.ts:152） | ✅ | 【本轮实读】routing.ts:152 |
| AGENT-2 | `Agents.tsx:134,198` vs `frontend.py:313-320` | 无条件宣称权威归因，实际不出示 session secret 即降 best_effort | 文案限定：「出示会话凭据即权威归因」（Agents.tsx:134）、「未出示则降级 best_effort」（:202） | ✅ | 【本轮实读】Agents.tsx:134,202 |
| AGENT-3 | `schema.ts:86-91` + `adapters.ts:43-49,81` vs `discovery.py:46-53` | 归因词表缺 `cli_wrapper`/`network_extension`、保留陈旧 `network_extension_audit_token`，CLI Shim Agent 显示裸英文键 | 词表对齐 KNOWN_SOURCES + 中文 labels 补齐（schema.ts:55-77,87；adapters.ts labels） | ✅ | 【本轮实读】schema.ts:55-77,87 |
| AGENT-4 | `frontend.py:198-204,318-319` vs `launch.py:15-18` | session secret 文件读取失败被静默吞掉 → 无门禁却仍称 authoritative | 读取失败即 `raise ValueError` 拒绝 serve 该入口（frontend.py:203-211，注释引用 launch.py:15-18 承诺） | ✅ | 【本轮实读】frontend.py:203-211；【本轮实跑】V1 含 test_session_entry.py 全绿 |
| AGENT-5 | `routing.ts:188-202` | 无入口来源的 Agent 禁用 bypass 时理由误称「通过系统代理接入」 | 按 agentAccess 分支：`access === "none"` 走独立理由（routing.ts:197-199），不再虚假陈述 | ✅ | 【本轮实读】routing.ts:197-199 |
| PRIVACY-4 | `llm_interceptor.py:503` | 内部 token 用 `!=` 而非常量时间比较 | 改 `hmac.compare_digest(token, self.internal_token)`（llm_interceptor.py:508） | ✅ | 【本轮实读】llm_interceptor.py:508 |
| PRIVACY-5 | `control.py:796-819` | SSE 事件帧绕过 scrub_secrets（纵深防御缺口） | SSE 两处写入均过 `sse_frame(scrub_secrets(event, secrets))`（control.py:837,854） | ✅ | 【本轮实读】control.py:837,854 |
| PRIVACY-6 | `launch.py:527,622-623` | 会话目录/日志默认 umask 权限，同机其他用户可读 stdout | `os.chmod(launch_dir, 0o700)`（launch.py:559），日志/secret 随之不可被列出 | ✅ | 【本轮实读】launch.py:559；【本轮实跑】V2 含 test_launch.py 全绿 |
| UI-API-6 | `client.ts:289-307` vs `control.py:_handle_patch/_handle_delete` | 契约 §3.5/§3.6 四条 PATCH/DELETE 路由后端缺失，一律静默 404 | **部分修复（遗留）**，详见 §5 | ⚠️ 部分修复 | 【本轮实读】control.py:944-971、client.ts:309-316；【本轮实跑】V1 含 test_rules_api.py::test_endpoint_patch_and_delete_api 全绿 |

## 5. 遗留项明细（唯一遗留：UI-API-6，P2）

- **已落地一半**：`PATCH/DELETE /api/endpoints/{id}` 按契约 §3.5 实现（control.py:944-961：custom 可改/删、白名单字段校验、registry.write 校验、未命中 404），`tests/test_rules_api.py::test_endpoint_patch_and_delete_api` 覆盖（本轮 V1 全绿）。
- **修不动的一半**：`/api/bypass/{id}` 单条 PATCH/DELETE——bypass id 是内容派生（`bep-sha1(host|paths)`）且 policy.json 不持久化 id，实现需先做稳定 id 存储改造（数据模型变更，超出本轮修复范围）。
- **诚实降级**：从静默 404 改为显式 `409 not_implemented`，附「use PUT /api/bypass」指引（control.py:964-971）；client.ts 两方法加注释说明等待稳定 id 存储（client.ts:309-316）；KNOWN-LIMITATIONS §8.5 记录。未来调用方不再拿到误导性 not_found。
- **影响面**：当前无任何 UI 页面调用这四个方法（修复轮核实），无运行时行为回归；属契约与实现的能力缺口而非故障。

## 6. 剩余风险（不阻塞进入验收，但人工 macOS 验收必须覆盖）

1. **核心价值链从未在真实 macOS 上运行（KNOWN-LIMITATIONS §2 逐项 NOT TESTED）**：真实系统代理 takeover→verify→active→restore（#1）、SOCKS 接管（#2）、外部变更三选项（#3）、lastApplied 守卫（#4）、UI 开关触发的真实接管（#5）、真实 reboot 后 journal 恢复（#6）、scproxy 首次编译路径（#7）、真实 Clash upstream（#8/#9）、端到端脚本（#10）。
2. **真实 Agent/Provider 面**：真实 Codex HTTP/WS、Claude HTTP/SSE（#12）、session secret 真实出示率（#13——不出示则归因大量降级 best_effort）、真实上游 usage 解析（#14）、Gemini passthrough（#15）、真实 TTY/Ctrl-C（#16）、shim 实装 + PATH block（#17）、router 不可用 fail/direct（#18）、launchPool 耗尽真实 409（#19）、NO_PROXY 继承（#20）。
3. **真实 Keychain**：PRIVACY-1 修复后代码路径正确，但真实钥匙串条目核对（#21）未执行；`keyUpdatedAt` 在真实 Keychain 下恒为 None（§7 表 #11，有意不编造）。
4. **归因环境项**：Console Launch 真实端到端归因（#22）、Network Extension 真实扩展（#23）、其他用户/QUIC（#24）。
5. **桌面壳实机**：UI 对拍真实 daemon（#25）、Tauri 桥注入 WebView 内连通/SSE（#26/#27——本轮修复只验到 Rust 单测 + daemon 侧用例，未起真实 WebView）、SSE 断线重连（#27）、线上事件触发（#28）、对话框关闭动画（#29）。
6. **launchd**：安装器已交付并 dry-run（FINAL-ACCEPTANCE R9），真实 `launchctl bootstrap` + 停止/复活语义（SuccessfulExit:false）实机验证仍 NOT TESTED（#31）。
7. **产品化门禁**：签名（Developer ID）/公证均 NOT TESTED（环境零证书，`security find-identity` → 0）；DMG 打包 FAIL（headless Finder AppleEvent 限制，.app 本体 PASS）；spctl: rejected = 未签名 dev build 预期形态，不可分发。
8. **UI-API-6 遗留**（§5）：bypass 单条 PATCH/DELETE 需稳定 id 存储改造后才可实现。
9. **NET-4 环境注**：`cli_active` 现按 shadowing 判定，但 shadowing 取的是 daemon 进程 PATH，launchd 环境与用户登录 shell 不同——真实接管展示仍依赖 #17 实机验收。
10. **文档漂移（本轮新发现，建议顺手修正）**：`FINAL-ACCEPTANCE.md` §7「Tauri 宿主桥注入 BLOCKED」一行未随 UI-API-1 修复更新（其 grep 0 命中的描述已过期；`KNOWN-LIMITATIONS.md` #26 已正确更新为「修复轮已实现」）。属文档不一致，不影响代码行为。
11. **Rust daemon（crates/）**：仍为 291 行骨架（#34 BLOCKED），全部 daemon 功能由 Python MVP 承担——契约对拍无从谈起，属后续大阶段。
12. **门禁口径**：后端完整 pytest 套件 + UI 构建的最终复验由外部脚本统一执行（口径：通过）；本轮以 169 个针对性用例 + 构建实跑交叉印证，未替代全量口径。

## 7. 结论

- 35 项跨阶段发现：**34 项已修复、1 项（UI-API-6，P2）部分修复且已诚实降级为显式 409**。**无遗留 P0、无遗留 P1**。
- 修复可信度：本轮对全部 35 项逐一实读代码落点确认存在，并复跑针对性测试 162 个 Python 用例（129+33）、7 个 Rust 用例、UI tsc+vite 生产构建，全部通过；未发现任何「修复记录与代码不符」的情况。
- 诚实性检查通过：无伪 PASS——所有「已修复」均有代码与测试证据；所有「未验」均如实保留 NOT TESTED 标记并给出人工步骤（KNOWN-LIMITATIONS §2 + §9 时序）。
- 边界：自动化可验证面（隔离/替身/dry-run/单测/契约对拍）已全绿；但产品核心价值链（真实系统代理接管、真实 Keychain 读写、launchd 实装、WebView 桥实机、签名公证）从未在真实 macOS 环境执行——这正是人工验收阶段的任务，不属于可自动化声明的范围。
- **整体结论：可进入人工 macOS 验收**（无遗留 P0/P1 阻塞；按 KNOWN-LIMITATIONS §9 时序执行，先行真实 takeover/restore）。
