# 阶段 6 报告 — Process Discovery、Application Identity 与应用策略

日期：2026-11-21 · 分支 `main` · 范围：`macos-agent-router-mvp/`（边界内 `router/discovery.py`、`router/process_info.py`；边界外 3 个文件做了最小增量，理由见 §7）
执行者：阶段 6 · 发现工程师（无人值守）。全部改动仅在工作区，未执行任何 git commit，未触碰真实系统代理、证书、用户 shell 配置或用户进程。

## 0. 结论

**PASS（针对本阶段可离线实测范围）。** 任务书 §A–§E 的后端语义全部落地：四类身份来源（含 network_extension 元数据上限）、stableKey 优先级与解释器脚本隔离、PID reuse / 共享连接 / 短连接竞态的 confidence 诚实化、Discovery Registry（canonical Agent 形状 + Unknown 保留 + 运行态验证 + UI 元数据）、应用策略按接入能力（System-Proxy-only 应用禁用应用级 bypass 并说明原因）、Endpoint-first 回归保证。新增 **31 个**针对性测试（`tests/test_discovery_identity.py`）全部通过；受影响面回归 **255 个**用例三批全绿（合计 **286 passed**，本会话实际执行）；另做一次真实解释器子进程冒烟（SMOKE OK）。UI 四标签的数据形状已按阶段 7 交付的 `agentFromCanonical`/`unknownFromCanonical` 依赖补齐；UI 对拍真实 daemon 属阶段 7 验收，本轮未做（见 §6）。

## 1. 复用点（未重写已验证实现）

| 复用 | 位置 | 说明 |
|---|---|---|
| Launch Session 权威归因 | `router/launch.py`（registry、rootPid+processStartTime、session secret 防冒用） | 本轮零改动；`console_launch`/`cli_wrapper` → `authoritative`、absent → `best_effort` 语义沿用阶段 3 实测结果 |
| stableKey 优先级骨架 | `router/policy.py` `AppIdentity.stable_key` | 保留 launch > signing > bundle > exec > pid(诊断) 顺序，仅增量扩展（§2.1） |
| socket 反查链路 | `router/process_info.py`（lsof 四元组 → proc_pidpath → lstart → bundle/codesign） | 全部保留，仅加脚本身份、reuse 守卫与降级逻辑 |
| canonical PolicyEvaluator | `router/policy.py`（阶段 4） | 复用其 evaluate/trace/legacy_view 结构，应用策略降级在其内部实现——仍然是唯一决策器（ARCH §6） |
| Control API 安全门/契约包装 | `router/control.py`（token 门、`contractVersion` 注入、ValueError→400/ApiError→409 分发） | 新端点直接复用；`unknown_processes()` 数组响应沿用 `_json` 对非 dict 不加 contractVersion 的既有行为（UI client 兼容） |
| 原子写盘 | `router/config.py` `atomic_write_json`/`read_json`/`state_path` | UI 元数据 sidecar 直接复用，未新增配置函数 |
| 阶段 2/3 测试生态 | `tests/test_frontend_proxy.py` `make_config`、`tests/test_rules_api.py` fixture 模式 | 新测试直接复用（与 `test_session_entry.py` 同一 import 约定） |
| UI canonical 形状 | `app/src/lib/api/{schema,adapters}.ts`（阶段 7 交付，只读对齐） | `agentFromCanonical` 依赖的字段（ingressSources/attribution/pinned/…）成为 `GET /api/discovery` 记录的必填增量；本轮在 discovery 聚合中补齐 |

## 2. 改动清单

### 2.1 `router/policy.py`（边界外最小增量，理由见 §7）

| 任务书条目 | 实现 |
|---|---|
| **A/B：身份来源词表** | 模块级 `KNOWN_SOURCES` 语义落到 `AppIdentity.source` 注释：`console_launch / cli_wrapper / network_extension / socket_attribution / manual / unknown`（contract §1.3 词表中 `network_extension_audit_token` 按任务书 A 改为诚实的 `network_extension`，偏差记录见 §3） |
| **B：Launch stable key 扩展** | `stable_key` launch 分支条件从 `source=="console_launch"` 扩为 `source in LAUNCH_SOURCES`（`console_launch`+`cli_wrapper`，contract §1.4 LaunchSession.source 两值）；launch > signing > bundle > exec 优先级不变，`pid:<pid>:<start>` 仍仅诊断 fallback |
| **B：解释器脚本隔离** | `AppIdentity.script_path` 新字段；`stable_key` 在 launch 分支后、signing 之前命中 `exec:<script_path>`——解释器的 signing/bundle 身份属于解释器本身，不得把 `python3 a.py`/`python3 b.py` 合并成同一 Agent；`to_dict` 追加 `scriptPath` |
| **D：应用级 bypass 接入能力** | `LAUNCH_SOURCES`、`application_bypass_available(app)`（launch session 来源才可真实离场）、`BYPASS_UNAVAILABLE_REASON/_NOTE`（说明：system proxy / network extension 无法按进程豁免，应改用 passthrough 或 Endpoint/Host bypass） |
| **D：evaluator 降级（唯一决策器内）** | ① bypass_all 硬门：能力可用 → 原 bypass 决策（reason `application_bypass_all`）；不可用 → `decision=passthrough, strategy=bypass, reason=application_bypass_unavailable_on_ingress`，trace 记录不可实现原因。② bypass_llm（已知 Endpoint）同规则，reason `application_bypass_llm_unavailable_on_ingress`。③ 有序规则中 `match.app` 指向应用的 bypass action 在非 launch 入口同样降级为 passthrough（detail 说明）。**线上行为不变**：legacy view 中 bypass/passthrough 都是 raw tunnel，只有 canonical 决策/原因/trace 的诚实性变化（阶段 4 之前的接线零改动） |
| **B/D：诊断键不得成为规则主键** | `_validate_rule_primary_key`：`set_application_policy`/`set_application_strategy` 拒绝 `pid:`/空/`unknown` 键（ValueError→API 400）。未知来源必须先经 convert（contract §3.3） |

### 2.2 `router/process_info.py`（边界内，主交付）

| 任务书条目 | 实现 |
|---|---|
| **B：解释器脚本身份** | `script_from_command(command)`：解释器 basename 判定（python*/node/deno/bun/ruby/perl/php/常见 shell 等）+ 保守脚本 token 识别（已知扩展名且为绝对路径或真实存在的相对文件）；`-c`/`-m`/非解释器命令返回空。`describe_pid` 填充 `ProcessInfo.script_path` |
| **A：来源规范化** | `KNOWN_SOURCES` 以外来源归一为 `unknown`；`describe_pid` 恒 `best_effort`（socket/metadata 路径无 authoritative） |
| **B/F：PID reuse 守卫** | `pid_alive(pid)`（`os.kill(pid,0)`，PermissionError 视为存在）+ `verify_process(pid, expected_start_time) -> match\|exited\|reused\|unverified`（lstart 比对，tolerance 2s；读不到启动时间一律 `unverified`，绝不当作匹配） |
| **F：共享连接降级** | `ProcessAttributor.by_local_port`：lsof 命中多 PID → `confidence="unknown"` + `note="shared_connection:N processes hold local port …"`（此前静默取第一个 PID 标 best_effort）；单 PID 维持 best_effort |
| **F：短连接竞态** | 缓存命中时校验进程仍存活，死亡即丢弃并重新反查（连接关闭后端口被复用不会继承死 PID）；lsof 反查为空 → None → 上层 `AppIdentity(source=unknown, confidence=unknown)` |
| **不使用 User-Agent** | 身份只来自 socket 元数据/proc_pidpath/ps/Info.plist/codesign；`app_identity` 不接受任何 header 输入（有测试固定该行为） |

### 2.3 `router/discovery.py`（边界内，主交付；§C Registry）

- `observe()`：record 追加 `scriptPath`、`descendants`（可选参数，默认空，既有调用点兼容）；`source` 规范化；**network_extension 声称 authoritative 时在入口强制降为 best_effort**（metadata-only 路径不得伪造权威，ARCH §4）。
- `list()` 聚合升级（legacy 字段全部保留，canonical 字段为加法，契约 §0「仅加字段」）：
  - canonical `Agent`（contract §1.3）：`id`（=applicationId）、`stableKey`、`kind`（metadata.kind > 诊断键→unknown > bundle→app > 其余 cli）、`path`、`running`、`pids`（最近 8 个去重）、`ingressSources`（事件来源→IngressMode 去重：console_launch/cli_wrapper/socket_attribution→system_proxy/network_extension）、`attribution{source,confidence}`、`pinned/hiddenFromDock`、`lastSeenAt/lastUsedAt`、`strategyOverride`（`policy.application_strategy`，inherit 时 `inherit`）、`endpoint`（最近 Endpoint）；
  - 运行态（§C「不因安装推断运行」）：`verify_process` 得 `runtimeState`（match/exited/reused/unverified）+ `running`（仅 match 为 True）；reused 附加 `runtimeNote="pid_reused:…"`；
  - 流量计数：`requestCount`、`lastRequestAt`、`endpoints`（既有）；
  - UI 能力提示：`bypassAvailable`/`bypassUnavailableReason`（UI 据此禁用应用级 bypass 按钮）；
  - UI 元数据 sidecar `state/agent-metadata.json`（0600 原子写）：`pinned/hiddenFromDock/ignored/name/kind`，`set_metadata/ignore`。
- **Unknown 保留（§C）**：无稳定身份的观察按 `AppIdentity` 既有诊断键（`pid:<pid>:<start>`，无 PID 才并入 `unknown` 桶）分记录，kind=unknown，绝不并入具名 Agent，也绝不因 Endpoint 请求反推身份；
- `unknown_processes()`（contract §3.3 `UnknownProcess[]`：id/process/pid/path/requests/hosts/lastSeenAt/ignored）；
- `convert(app_id, name, kind)`：把 Unknown 转正为具名 Agent（元数据层命名，归因证据不改写——诚实），kind 校验 `app|cli|custom`；`ignore()` 只置 ignored 标志，不删除记录。

### 2.4 `router/control.py`（边界外最小增量，理由见 §7；contract §3.3 收口）

1. `GET /api/agents/unknown` → `unknown_processes()`（裸数组，与阶段 7 `client.unknownAgents` 对齐）。
2. `POST /api/agents/unknown/{id}/ignore` → `{ok:true}`；`POST /api/agents/unknown/{id}/convert` → `{application}`（阶段 7 client 形状；契约原文为裸 Agent，偏差见 §3）；目标不存在或非诊断键记录 → 404（具名 Agent 不是 Unknown，不可转换）。
3. `PATCH /api/applications/{id}` 增量：
   - `{pinned|hiddenFromDock|name|kind}` → registry 元数据（阶段 7 标注的「契约外扩展字段」本轮后端确认落地）；
   - `{strategy:{kind:"bypass"}}` 能力门：`application_bypass_available(_record_identity(record))` 为假 → **409 `bypass_unavailable_for_ingress` + BYPASS_UNAVAILABLE_NOTE**（UI 可据此禁用并解释）；
   - legacy `{policy: bypass_llm|bypass_all}` **保持可写**（契约 §1.5「迁移期保留读取」；决策时由 evaluator 诚实降级）；`pid:` 键写入被 policy 层拒绝 → 400；
   - 新增模块级 `_record_identity(record)`：从 registry 记录重建 `AppIdentity`，保证 API 门与数据面用的是同一份身份证据。

### 2.5 `router/frontend.py`（边界外 1 处，理由见 §7）

`app_identity` socket 分支改为如实透传 `ProcessInfo` 的 `source/confidence/script_path`（此前硬编码 socket_attribution/best_effort）。正常路径输出逐字节不变（describe_pid 恒 best_effort、source=socket_attribution）；共享连接降级（unknown）与脚本身份得以进入发现与决策链。launch 分支零改动。

### 2.6 测试

- 新增 `tests/test_discovery_identity.py`（31 用例，任务书 §F 映射见 §5）；
- 更新 `tests/test_policy_evaluator.py::test_legacy_overrides_map_to_canonical`：bypass_llm 双路径断言（launch 来源 → bypass 保持；socket 来源 → 降级 passthrough + trace 说明）——语义变化所要求的更新，不是删除断言。

## 3. 契约对齐与有意偏差（供契约测试/阶段 7 对拍）

| 项 | 处理 |
|---|---|
| `attribution.source` 词表 | 用 `network_extension`，不用 contract §1.3 字面的 `network_extension_audit_token`——依据任务书 A 与 ARCH §4（NETransparentProxyProvider 无 audit token，宣称即造假；PROCESS-DISCOVERY-REPORT §3 结论 BLOCKED）。UI `ATTRIBUTION_SOURCE_LABEL` 无该键时原样透出，不崩溃 |
| `POST …/convert` 响应 | `{application: Agent}`（阶段 7 client `convertUnknown` 已按此消费）；契约 §3.3 表格写的是裸 Agent。以已交付的 UI client 为准 |
| `GET /api/agents/unknown` | 裸数组（client `UnknownProcess[]`），无 contractVersion 包装（`_json` 仅对 dict 注入，client 允许） |
| PATCH bypass 409 | contract §0 的错误封装 + §3.3 未定义该 409；作为「策略 vs 入口能力」的状态冲突返回 409 `bypass_unavailable_for_ingress`，detail 即禁用原因 |
| `GET /api/discovery` | legacy 形状逐键保留（test_discovery_endpoint_payload_is_canonical_superset 固定），canonical 字段全部为加法（契约 §0「仅加字段」） |

## 4. 测试命令与真实结果（本会话实际执行，cwd=`macos-agent-router-mvp/`，解释器为既有 `.venv`）

| 批次 | 命令（`.venv/bin/python -m pytest …`） | 结果 |
|---|---|---|
| 阶段 6 新增套件 | `tests/test_discovery_identity.py` | **31 passed in 2.65s** |
| 阶段 6 核心（新增 + discovery + process_info + policy_evaluator + endpoints_policy + rules_api + control） | 同上 + `tests/test_discovery.py tests/test_process_info.py tests/test_policy_evaluator.py tests/test_endpoints_policy.py tests/test_rules_api.py tests/test_control.py` | **84 passed in 9.47s** |
| 边界外回归（control_security + launch×4 + frontend_proxy + session_entry） | `tests/test_control_security.py tests/test_launch.py tests/test_launch_api.py tests/test_shim.py tests/test_cli_launch.py tests/test_frontend_proxy.py tests/test_session_entry.py` | **103 passed in 38.89s** |
| 数据面/守护回归（socks5 + routing + model_selection + daemon×3 + recovery×2 + providers + adapter_capabilities） | `tests/test_socks5_frontend.py tests/test_routing.py tests/test_model_selection.py tests/test_daemon_config.py tests/test_daemon_lifecycle.py tests/test_daemon_recovery.py tests/test_recovery.py tests/test_providers.py tests/test_adapter_capabilities.py` | **99 passed in 110.21s** |
| 全仓收集 | `pytest --collect-only -q` | 全部文件可收集，无导入损坏 |
| **真实解释器冒烟**（真实 `python3.13` 子进程跑真实脚本 + `-c` 对照） | `describe_pid(pid)` 断言 | script_path=`/tmp/qioqio-stage6/smoke_agent.py`、name=`smoke_agent.py`、两脚本 stable key 不同 → **SMOKE OK**（临时目录已清理） |
| 真实 lsof socket 反查 | `tests/test_process_info.py::test_socket_peer_port_attribution`（macOS-only，含在批次 1） | passed（本机实测 lsof 反查到真实子进程 PID） |

## 5. 任务书 §F 十项 → 测试映射（全部本会话执行）

| 任务书项 | 测试 | 结果 |
|---|---|---|
| lsof socket attribution race | `test_socket_race_close_before_lookup_is_unknown`（连接先关→unknown）+ `test_socket_peer_port_attribution`（真实反查，既有） | passed |
| PID reuse guard | `test_verify_process_pid_reuse_guard` + `test_registry_running_requires_live_pid_and_flags_pid_reuse`（reused → running=False + runtimeNote） | passed |
| shared connection confidence downgrade | `test_shared_connection_downgrades_confidence`（confidence=unknown + note）+ 透传断言在 `test_no_user_agent_identity_inference` 路径 | passed |
| Python/Node multi-script separation | `test_interpreter_scripts_do_not_merge_by_interpreter_path` + `test_launch_sessions_distinguish_interpreter_agents` + 真实子进程冒烟 | passed |
| child env inheritance | 既有 `tests/test_session_entry.py`（verified→authoritative；本轮回归通过）+ `test_console_launch_source_is_authoritative` | passed |
| child drops env → unknown/best_effort | 既有 session secret `absent`→best_effort 用例（回归通过）；完全脱离代理环境则流量不经 QioQio，天然无归因（不伪造）；经主入口则走 socket 归因 best_effort/unknown（`test_socket_race_…`） | passed |
| unknown application → known endpoint Gateway | `test_unknown_application_known_endpoint_still_enters_gateway` + 既有 `test_unknown_app_known_endpoint_enters_gateway` | passed |
| system-proxy app bypass disabled | `test_app_bypass_all_disabled_on_system_proxy` + `test_app_bypass_llm_degrades_on_system_proxy` + `test_application_patch_bypass_gate_follows_ingress`（409）+ `test_bypass_capability_follows_launch_provenance` | passed |
| console-launched app bypass effective | `test_app_bypass_all_effective_for_console_launch` + API 200 分支 | passed |
| no User-Agent identity inference | `test_no_user_agent_identity_inference`（UA 头不影响身份与鉴权状态；`app_identity` 无 header 入参） | passed |

## 6. NOT TESTED / BLOCKED（人工验收清单）

| 项 | 原因 | 人工步骤 |
|---|---|---|
| 真实 Codex/Claude 经 Console Launch 的端到端归因（含 session secret 凭据出示率） | 无人值守禁止真实凭据/真实 Agent | 隔离 runtime 启动 daemon → `qioqio launch` → 核对 `frontend.jsonl` decision 记录 source/confidence 与 discovery 记录 |
| Network Extension / Local Capture 路径的真实 PID 元数据接入 | 本轮只在 ingestion 层实现 `network_extension` 语义与上限（无真实扩展可连）；未改 addon（其现有 best_effort 标注已诚实） | 真实扩展环境运行后核对 discovery 记录 source=network_extension、confidence=best_effort |
| 其他用户进程 / 权限不足、QUIC/HTTP3 流量的真实归因表现 | 无 root、无 QUIC 环境；代码路径（lsof 空 → unknown；QUIC 不入 TCP frontend）由单测间接覆盖 | 以非 root 用户进程 + `curl --http3` 实测 discovery 中表现为 unknown |
| UI「Agent 与接入」四标签对拍真实 daemon | 阶段 7 UI 已接线但本轮无产品 daemon listener（其烟测用 mock daemon）；数据形状已按 `agentFromCanonical`/`unknownFromCanonical` 补齐 | 真实 daemon 就绪后按 stage-7 报告 §1 表复验 Agents 页 |
| `agent-metadata.json` 的多进程并发写竞争 | 单进程单锁 + flock 日志已有；元数据文件用线程锁 + 原子写，未做跨进程 flock | 并发 `routerctl` PATCH 压测后核对文件完整性 |

## 7. 边界外文件改动理由（任务书要求记录）

| 文件 | 改动量 | 理由 |
|---|---|---|
| `router/policy.py` | 约 +110 行 | stableKey 的解释器脚本隔离与 launch 优先级只能定义在 `AppIdentity.stable_key`（策略与 registry 共用同一主键，否则 override 错位）；应用级 bypass 的接入能力降级必须发生在唯一 PolicyEvaluator 内部（ARCH §6 禁止第二决策器） |
| `router/control.py` | 约 +90 行 | contract §3.3 的 unknown/ignore/convert 端点与 PATCH 元数据扩展是本阶段「Discovery Registry」的 API 收口，且阶段 7 UI 已按这些形状接线（其报告标注「待后端确认」）；复用既有 `_gate`/`_json`/409 分发，未新增认证或路径语义 |
| `router/frontend.py` | 1 处（约 10 行） | `ProcessInfo` 新增的 script_path/confidence 诚实化只有经 `app_identity` 才能进入发现与决策链；正常路径输出与改前逐字节一致（103 个 frontend/session 回归全绿） |
| `tests/test_policy_evaluator.py` | 1 个用例更新 | 应用级 bypass 的降级语义（任务书 D）直接改变该用例覆盖的 canonical 输出；更新为双路径断言而非删断言 |

## 8. 风险

1. **stableKey 演进会分裂历史 override 键**：`cli_wrapper` 会话从 `exec:` 键改为 `launch:` 键、解释器脚本从解释器路径改为脚本路径——旧的 `policy-overrides.json`/`policy.json` 条目若按旧键写入将不再命中（读侧无迁移）。缓解：启动时间近、量小、UI 尚未投产；阶段 8 产品化时可做一次性键迁移。
2. **`running`/`verify_process` 每次聚合对存活 PID 各发一次 `ps`**：Agent 数量大时 `GET /api/discovery` 变慢（当前每 app 一次，~10ms）。缓解：死 PID 走廉价 `os.kill` 快路径；必要时阶段 8 加短 TTL 缓存。
3. **共享连接降级会让浏览器类流量普遍显示 confidence=unknown**：这是把「静默取第一个 PID」改为诚实标注；请求路由不受影响（Endpoint-first），仅 UI 归因展示变化。
4. **bypass 降级只改 canonical 决策账面**：线上行为（raw tunnel）不变，但依赖 `reason==application_bypass_all` 做断言的下游（若有）需改看新 reason；本轮 grep 全仓无该消费方。
5. **convert 是元数据命名而非身份改写**：诊断键记录转正后 stableKey 仍为 `pid:`，同名应用下次以稳定身份（exec:/signing:）出现时是新记录——诚实但不连续；UI「创建 Agent」对未知来源的连续追踪需阶段 8 的 manual Agent 存储（契约缺口 `addAgent` 本就未定义）。
6. **`GET /api/agents/unknown` 为裸数组**：无 contractVersion 包装；契约对拍（阶段 7 验收）需按此形状对 client 校验逻辑做例外。

## 9. 下一阶段依赖

- **阶段 7（事件流/契约对拍）**：discovery 记录已含 canonical Agent 全字段 + `runtimeState/runtimeNote/requestCount/bypassAvailable`；`agent.seen` SSE 事件可在 `DiscoveryStore.observe` 调用点（frontend/socks5）直接挂 LaunchEventLog 同款 ring；unknown 端点形状已定（裸数组）。
- **阶段 8（产品化）**：`agent-metadata.json` 并发 flock、stableKey 迁移、manual Agent 存储、`ps` 缓存、按 config 暴露 `launchAllowlist`/能力开关。
- **契约测试**：§3 的四处偏差（network_extension 词表、convert 响应包装、unknown 裸数组、bypass 409）需纳入 TS↔Rust 对拍与 schema 更新。
