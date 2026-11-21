# 阶段 4 报告 — LLM Gateway、Endpoint Registry、协议 Adapter 与模型路由

日期：2026-11-21 · 分支 `main` · 范围：`macos-agent-router-mvp/`（本轮后端阶段）
执行者：阶段 4 · 网关工程师（无人值守）。全部改动仅在工作区，未执行任何 git commit，未触碰真实系统代理、真实 Keychain、证书或用户进程。

## 0. 结论

**PASS（针对本阶段可实测范围）。** 阶段任务书 A–H 的可离线实测项全部落地：唯一 canonical PolicyEvaluator（五策略 + 有序规则 + trace + 请求开始冻结）、Adapter 支持面声明（含 Gemini 只识别不伪装、openai-compat）、Provider 注册表与 Keychain 元数据（只回 keyStored）、Gateway keep/route 双模式（含原生 WS 路径）、SSE TTFT 与取消、WS 透明不降级、真实 usage 解析与估算标记、请求日志 metadata-only 强化。新增 **70 个**针对性测试全部通过；受改动影响的既有套件回归 **272 个**用例全绿；并完成一次**真实链路烟雾验证**（frontend 子进程 + 真实 mitmdump + 真实 addon + mock gateway，9/9 断言通过，含 keep 默认不改写与规则热更新只影响新请求）。真实 Provider、真实 Keychain 写入、真实 Codex/Claude 流量按无人值守安全边界未执行，标 NOT TESTED 并附人工验收步骤。

## 1. 复用点（先审计后动手，未重写已验证实现）

| 复用 | 位置 | 说明 |
|---|---|---|
| Endpoint-first 决策链与优先级 | `router/policy.py` `pre_tls/request`（阶段 0 审计确认的 6 级优先序） | 优先序**逐级保留**，canonical evaluator 只在原「gateway」分支处插入有序规则；legacy 词表/原因串兼容映射 |
| Endpoint Registry 双阶段匹配 | `router/endpoints.py`（host+port pre-TLS；host+port+method+path+WS request） | 结构不动，仅追加能力声明与 openai_compat |
| ModelSelectionStrategy | `router/model_selection.py` | 作为 route 决策的兜底输入提供者保留（规则未给模型时 manual>session>application>endpoint>default）；会话粘滞语义沿用 |
| Gateway 协议应答器 | `gateway/protocols.py`（三协议 JSON/SSE 构造）+ `ws_responses.py`（Codex 原生 WS，阶段 0 确认 PASS） | 未重写；只加 usage 解析助手与 keep 分支 |
| Mock 路由启发式 | `gateway/routing.py` `decide()` | 保留为无规则/无 header 时的 legacy 行为（route_mode=heuristic），不做自动难度分类（ARCH §10 边界不破） |
| metadata-only 日志白名单 | `gateway/store.py` `ALLOWED_KEYS`/`sanitize_record` | 白名单机制沿用，只追加策略/usage 元数据键 |
| addon internal token 门禁 | `addons/llm_interceptor.py:449-470` | 原样保留；烟雾验证 0 条 `internal_connect_rejected` |
| 前端 CONNECT/MITM 分流与字节透传 | `router/frontend.py`（阶段 2/3 交付，33 用例） | 零改动——`pre_tls` 经 legacy 视图继续供 frontend 调用，行为逐字节一致（33 用例回归证明） |
| 测试生态 | `tests/test_gateway.py`、`tests/test_websocket.py`、`tests/ws_client.py` 的子进程/WS 模式 | 新测试直接复用模式；ws_client 仅加 `extra_headers` 参数 |

## 2. 改动清单

### 2.1 `router/policy.py`（边界内，主交付，+约 700 行）

| 任务书条目 | 实现 |
|---|---|
| **C：唯一 canonical PolicyEvaluator** | `PolicyEvaluator.evaluate()`（policy.py:852 起）：输入 AppIdentity/host/port/phase/EndpointMatch/冻结快照，输出 `PolicyDecision{decision: route\|keep\|passthrough\|bypass, strategy, reason, phase, selectedRuleId, ruleName, endpointId, adapter, originalModel, actualModel, provider, fallback, requestModified, appPolicyLegacy, detail, trace[]}`；`to_dict()` 与 UI 契约 camelCase 字段一致（schema.ts PolicyDecision/TraceStep）。`dry_run()` 用**同一 evaluator**评 pre_tls 与 request 两阶段（契约 §4.2 三方一致性的基础） |
| **评估顺序** | global bypass（pre-TLS hard gate，trace 标注 `source=pre_tls_hard_gate`）→ app bypass(bypass_all 系) → endpoint host(+path) bypass → unknown endpoint→passthrough → bypass_llm（仅已知端点）→ unsupported adapter/预检不兼容→passthrough → 有序规则（custom 按 order，agent，model 匹配仅 request 相）→ default 规则 |
| **首次接入默认 keep** | 默认规则 action=keep（OrderedRuleStore 默认值），未命中任何规则时决策 keep、`request_modified=false`（ARCH §9） |
| **规则在请求开始冻结** | `OrderedRuleStore.freeze()` 返回不可变 `FrozenPolicy`（含合成 default 规则置最后）；addon 每请求开始 freeze；测试证明冻结后改规则不影响本请求、只影响新请求 |
| **五策略语义** | route（改写模型/Provider，RuleAction 校验 route 必带 model）；keep（解析记录但保原模型）；passthrough（控制链+连接元数据）；bypass（入口层 raw tunnel，trace 说明 system-proxy 入口无法完全离场——ARCH §5 诚实降级）；inherit 仅 UI 态（`set_application_strategy(kind="inherit")` 删除 agent 规则） |
| **legacy 双向兼容** | `pre_tls/request` 变为 canonical 决策的 legacy 视图（frontend.py 零改动、行为不变，`known_endpoint`/`unknown_endpoint`/`global_bypass` 等原因串逐字保留）；`bypass_llm/bypass_all` 覆盖层继续可读可写，经 `LEGACY_TO_CANONICAL` 映射为 canonical bypass |
| **有序规则存储** | `OrderedRuleStore`（`state/rules.json`，`AGENT_ROUTER_RULES` 可隔离）：add/update/delete/reorder/upsert_agent_rule/delete_agent_rule/set_default_action，原子写盘+mtime 热重载；`id` 校验 `[A-Za-z0-9._:-]{1,120}`、重复 id 拒绝、reorder 全序校验 |
| **快捷策略=规则数据** | `BypassPolicy.set_application_strategy()`：canonical kind → upsert `origin=agent` 规则（同 `/api/rules` 一份数据），inherit → 删除，同时清除 legacy override 防两层打架（ARCH §6）；`application_strategy()` 读 override（映射）→ agent 规则 → inherit |
| **dry-run 辅助** | `app_from_stable_key()`：从 stableKey 重构代表身份，UI dry-run 走与数据面**完全相同**的匹配代码 |

### 2.2 `router/endpoints.py`（边界内）

- `AdapterCapability` 声明 + `ADAPTER_CAPABILITIES`：每个 adapter 声明 methods/paths/streaming/websocket/subprotocols/request-response-usage schema/cancellation/gatewaySupport/note（任务书 B 全项）。
- `GATEWAY_ADAPTERS` 改为从能力表派生；新增 `openai_compat`（复用 openai_chat 线协议，契约 §1.9 `openai-compat`）；**gemini 声明 `gateway_support=False` +「识别但不伪装支持」note**（任务书 B.5）。
- `EndpointRule.capability`/`EndpointMatch.capability`；registry `snapshot()` 追加 `adapters` 字典与每端点 `capability`（加法性，PUT 往返不受影响）。

### 2.3 `router/providers.py`（边界内新文件，理由见 §6）

- `Provider`（id/name/baseUrl/protocol/hosts/enabled/local/health，protocol 校验为契约 §1.9 五值）+ `ProviderRegistry`（`providers.json`，`AGENT_ROUTER_PROVIDERS` 可隔离；默认含 `mock` 本地 Provider；热重载/CRUD/原子写盘）。
- **KeyStore 双实现**：`InMemoryKeyStore`（测试/离线）与 `MacOSKeychainStore`（`security add-generic-password`，key 经 stdin 不进 argv；返回码非 0 抛错且不回显 key）。**真实 Keychain 本轮零调用**（无人值守边界）。
- `snapshot()` 只输出 `keyStored: bool` + `keyUpdatedAt`（Keychain 不提供 per-item 时间戳时如实返回 None，不编造）；测试断言 key 材料**不出现在** snapshot/配置/异常文本。
- `resolve_route()`：**仅路由时**的安全 fallback——主 Provider 禁用/down 且显式 fallback 可用才切换并记录 `{from,to,reason}`；主 Provider 未知/不可用且无 fallback → 返回 None（调用方降级 keep）。因只在转发前调用，结构上不可能重试已提交上游的请求（任务书 D「不得盲目重试」）。

### 2.4 `gateway/`（边界内）

| 文件 | 实现 |
|---|---|
| `mock_gateway.py` | **keep/route 双模式**：`X-Mock-Route-Mode: keep` → 以**原模型**应答（`reason=keep_original`），记录 `request_modified=false`；route → `X-Mock-Requested-Model` 任意非空目标生效（`reason=rule_model_selection`）；无 header 保留启发式（`route_mode=heuristic`）。SSE/非流式记录 **`ttft_ms`**（首字节/首事件）、`tokens_in/out/cached` + **`usage_quality="estimated"` + `usage_method`**（本地估算绝不冒充 upstream，契约 usage.quality）；透传 `X-Mock-Strategy/X-Mock-Rule-Id/X-Mock-Provider` 进 metadata 记录 |
| `ws_responses.py` | 原生 WS 会话同样支持 keep：`route_mode=keep` 时每轮 `response.create` 保原模型；route 时 requested_model 生效；无 header 保持启发式（Codex WS 回归 12 用例全绿） |
| `protocols.py` | 新增 `parse_usage(protocol, payload)`：按 anthropic/openai-chat/openai-responses 的**真实 usage schema** 解析 `tokens_in/out/cached`（含 cache 细节字段），无 usage 如实返回 None |
| `store.py` | `ALLOWED_KEYS` 追加 strategy/selected_rule_id/provider/route_mode/ttft_ms/tokens_*/usage_quality/usage_method 等元数据键——白名单机制不变，正文/凭据仍不可入盘 |

### 2.5 `addons/llm_interceptor.py`（边界内）

- 请求相决策全部经 `_canonical_decision` → **唯一 evaluator**（policy.py 的 PolicyEvaluator；规则快照在请求开始 `freeze()`）；policy 文件缺失时保留历史最小行为（known→gateway、否则 passthrough）。
- 预检不兼容（unsupported_websocket_subprotocol/body_too_large/non_json_body/non_object_json）统一作为 evaluator 输入，产生**带 trace 的**安全 passthrough 决策（原先直接手拼 Decision）。
- `routing_decision` 记录追加 `strategy/selected_rule_id/rule_name/provider/fallback/original_model/actual_model/adapter/trace`（RequestLog.trace 的直接来源）；`_attach_app_headers` 附加 `X-Mock-Strategy/X-Mock-Rule-Id/X-Mock-Provider`。
- **keep 分支**：改写目标置空、`X-Mock-Route-Mode=keep`；route 分支：规则模型优先，规则未带模型时回落 model_selection（输入提供者语义，契约 §2）。
- **usage 双通道**：handled 非流式 → 解析 gateway 应答 usage，标 `quality="estimated"`（method=gateway_estimate，这些数字是本地生成的估算）；passthrough 非流式 JSON → 解析**真实上游 usage**，标 `quality="upstream"`；SSE 流式不缓冲正文 → usage 缺席（不编造）。`response()` 记录 gateway 返回的 `X-Mock-Request-Id` 便于与 gateway 记录关联。
- 新增选项 `llm_rules_file`/`llm_providers_file`（缺省回默认运行时路径，daemon 经 AGENT_ROUTER_RUNTIME 环境继承隔离，**orchestrator 零改动**）。

### 2.6 `router/control.py`（边界外最小增量，理由见 §6）

- `GET /api/rules`（含合成 default 置最后）、`POST /api/rules`（建规则 + `{"ids":[...]}` 即 reorder）、`PATCH /api/rules/{id}`（action=inherit 且 origin=agent → 删除并回 `{rule:null,deleted:true}`）、`DELETE /api/rules/{id}`（agent 删除=inherit 语义）、`POST /api/rules/dry-run`（同一 evaluator 两阶段输出）、`GET /api/policy`（evaluator 输入快照含 adapters 声明）——契约 §3.7。
- `PATCH /api/applications/{id}` 接受 canonical `{"strategy":{kind,...}}`（upsert/删除 agent 规则）；legacy `{"policy":...}` 行为不变——契约 §3.3。
- `GET/POST/PATCH/DELETE /api/providers*`、`PUT/DELETE /api/providers/{id}/key`（key 只入 KeyStore，204 无回显）、`POST /api/providers/{id}/test`（metadata-only 连通探测）——契约 §3.8。
- `ApiState` 挂载 `rules`（BypassPolicy.rules_store）与 `providers`（ProviderRegistry，mock keystore 缺省）。

### 2.7 测试（6 个新文件 + 1 处测试基建）

| 文件 | 数量 | 覆盖（任务书 H 清单对照） |
|---|---|---|
| `tests/test_policy_evaluator.py` | 21 | 五策略语义、规则排序/first-match、model 匹配仅 request 相、agent upsert/inherit 删除、冻结语义、legacy 映射兼容、未知应用+已知端点→gateway、已知 Agent+普通站→passthrough、unsupported adapter/subprotocol passthrough、dry-run 两阶段一致、trace 完整性 |
| `tests/test_providers.py` | 15 | 注册表 CRUD/热重载/校验、key 不泄漏（snapshot/配置/异常文本三重断言）、Keychain fake-runner（stdin 不进 argv）、fallback 四态（主可用/主 down 有 fallback/无 fallback→None→evaluator 降级 keep/fallback down）、unknown provider |
| `tests/test_adapter_capabilities.py` | 9 | 全 adapter 支持面字段完整性、GATEWAY_ADAPTERS 派生一致性、openai_responses WS/无子协议、anthropic usage schema、**gemini 识别但 not supported**、openai_compat 自建端点、未知 adapter 写入拒绝、snapshot 暴露能力 |
| `tests/test_rules_api.py` | 10 | /api/rules CRUD/reorder/inherit-删除、dry-run（与数据面一致 + 400 校验）、applications canonical strategy（upsert/inherit/legacy bypass_llm）、/api/policy 快照、providers API 元数据 only + key PUT/DELETE + PATCH/DELETE/404 |
| `tests/test_gateway_keep_usage.py` | 11 | keep 保原模型（HTTP+SSE+**原生 WS**）、route 改写+provider/规则元数据、启发式保留、SSE ttft_ms、非流式 ttft+usage 键、估算标记、prompt/凭据不入日志、parse_usage 三协议真实 schema（含 cached 细节）|
| `tests/test_tls_boundary.py` | 4 | TLS/CA 边界 tripwire：addon/gateway 探测/frontend/mitmdump argv 无任何 `ssl_insecure`/`CERT_NONE`/`verify=False` 标记（行为级证明由阶段 2 test_frontend_proxy.py 自签证书必须失败的用例承担） |
| `tests/ws_client.py`（测试基建） | — | `extra_headers` 参数（默认空，既有 12 用例不受影响） |

## 3. 测试命令与真实结果（本会话实际执行）

解释器：`macos-agent-router-mvp/.venv/bin/python`（与阶段 1-3 相同 venv）。cwd=`macos-agent-router-mvp/`。

| 检查 | 命令 | 结果 |
|---|---|---|
| **阶段 4 新增套件（终版）** | `.venv/bin/python -m pytest tests/test_policy_evaluator.py tests/test_providers.py tests/test_adapter_capabilities.py tests/test_rules_api.py tests/test_gateway_keep_usage.py tests/test_tls_boundary.py` | **70 passed in 8.25s**（21+15+9+10+11+4） |
| 受影响回归 A（策略/控制/API/gateway/协议/WS/LLM/discovery/launch/shim/system-proxy 单元） | 同目录 `pytest tests/…22 个文件`（test_policy_evaluator…test_system_proxy.py） | **172 passed in 22.38s** |
| 受影响回归 B（control/安全/daemon config/lifecycle/recovery/session entry/frontend proxy） | `pytest tests/test_control.py tests/test_control_security.py tests/test_daemon_config.py tests/test_daemon_lifecycle.py tests/test_daemon_recovery.py tests/test_recovery.py tests/test_session_entry.py tests/test_frontend_proxy.py` | **100 passed in 132.37s** |
| 全仓收集无损坏 | `.venv/bin/python -m pytest --collect-only -q` | 29 个测试文件全部可收集，无错误 |
| **真实链路烟雾（frontend + 真实 mitmdump + 真实 addon + mock gateway，隔离 `/tmp` runtime、loopback、无真实凭据）** | `.venv/bin/python -I /tmp/qq_stage4_smoke.py`（脚本用后已删除，runtime 已清理） | **9/9 PASS**：① CONNECT+TLS 经 frontend→真实 addon（token 门禁 0 拒绝）→mock gateway；② **keep 默认**：应答保原模型 `claude-3-5-sonnet-20241022`，gateway 记录 `route_mode=keep`、`request_modified=false`，addon `routing_decision` 含 `strategy=keep`/`selected_rule_id=default`/完整 trace；③ prompt 文本不出现在任何记录；④ **运行中写入 route 规则 → 仅影响新请求**：第二请求被改写为 `mock-strong`，addon 记录 `strategy=route`、`selected_rule_id=smoke-route` 且 trace 中该规则 matched |
| 调试产物清理 | `rm -rf /tmp/qq-stage4-smoke /tmp/qq_stage4_smoke.py` | 已删除 ✓ |

说明：完整套件（含全部既有测试）由外部脚本统一运行；上表为本轮针对性命令与真实输出。

## 4. NOT TESTED / BLOCKED（人工验收清单）

| 项 | 原因 | 人工步骤 |
|---|---|---|
| **真实 macOS Keychain 存取**（MacOSKeychainStore 真实 `security` 调用） | 无人值守禁止写入/读取真实 Keychain；本轮仅 fake-runner + mock keystore 实测 | 隔离环境：启动 daemon → `PUT /api/providers/{id}/key`（测试凭据）→ 钥匙串访问 App 中确认 `QioQio.ProviderKeys` 条目；`DELETE key` 后确认条目消失；再核对 `GET /api/providers` 仍只回 `keyStored` |
| addon 对**真实上游** passthrough 应答的 usage 解析（`_upstream_usage`, quality=upstream） | 需真实 Provider 流量（禁真实凭据/真实 Prompt） | 隔离 runtime + 显式 bypass 或 keep 规则下，用测试凭据打一次真实 endpoint，核对 `addon.jsonl` `passthrough_response` 的 `usage_quality=upstream` |
| **真实 Codex WS / Claude SSE** 在 keep 默认下的端到端回归 | 需真实 Agent + 隔离 daemon | 隔离 `AGENT_ROUTER_RUNTIME` 跑 `scripts/test_codex_ws_local.sh`（9 断言）、`scripts/test_codex.sh`、`tests/agents/run_claude.py`；**注意**：默认 keep 不再改写模型，断言 mock 路由名的旧脚本需按 §5 风险 2 更新 |
| Gemini 真实流量 passthrough（识别+不改写） | 同上 | 真实 Gemini 凭据打 `generativelanguage.googleapis.com`，核对 addon `routing_decision` reason=`unsupported_adapter`、正文原样返回 |
| Network Extension / 真实系统代理入口全链 | 本轮边界禁止真实接管 | 隔离环境跑 `scripts/test_router_system_proxy.sh` + endpoint matrix |
| rules.json → policy.json / models.json 的存量迁移 adapter | 契约允许 migration/adapter 映射，本轮未建（无存量规则数据源） | 阶段 7/8 接 UI 规则页时按 §7 提供一次性导入 |

## 5. 风险

1. **默认 keep 是语义变化**：旧链路上每个进入 gateway 的请求都会按 `models.json` 改写为 mock-fast/strong；现在默认 keep（保原模型、只记录）。这是契约（ARCH §9「首次接入默认 keep」）的**要求**而非回归——但 `scripts/test_router_endpoint_matrix.sh` 等实机脚本若断言 `X-Mock-Route` 含 mock-*，需加 route 规则或显式 header 后再跑（external 套件范围内处理）。
2. **model_selection 不再是默认改写来源**：`models.json` 的 default/endpoints/applications 改写配置被 canonical 规则取代（合同 §2 允许其作为独立配置存储）；规则未带模型时的兜底路径仍用它。存量 models.json → rules.json 迁移器未建（§4 最后一条）。
3. **app 级 bypass 在本入口层只能表现为 raw tunnel**：流量已抵达 QioQio frontend，「完全离场」不可实现；canonical decision=bypass + trace 注明 system-proxy 入口限制（ARCH §5 的诚实实现，非伪装）。真正不注入代理的 bypass 属 launch 时行为（阶段 3 CLI 的 fail/direct 语义），请求级不做。
4. **WS keep 经响应轮生效**：WS 会话 keep 模式按每个 `response.create` 保原模型；同一连接内规则热更新不影响已建立的 WS 会话（冻结语义的自然延伸，已在代码注释说明）。
5. **Keychain 时间戳**：`security` CLI 不暴露 per-item 创建时间，`keyUpdatedAt` 在真实 Keychain 下为 None（不编造）；mock store 提供真实时间戳供 UI 测试。
6. **`/api/providers/{id}/test` 探测直连**（不走用户 upstream proxy）：本地上游 mock 场景正确；真实远程 Provider 若必须经 Clash 探测，需后续把 upstream 显式传入（记入 §7 依赖）。
7. **trace 体积**：规则数很多时 routing_decision 记录的 trace 线性增长；无上限截断——metadata-only 前提下可接受，产品化可加上限（阶段 8）。

## 6. 边界外文件改动理由（任务书要求记录）

| 文件 | 改动量 | 理由 |
|---|---|---|
| `router/control.py` | +约 170 行（全加法） | 任务书 C 明确「首页快捷策略与 Routing 页面必须写同一有序规则集合」（ARCH §6）与契约 §2「pre_tls/request/dry-run 三方一致」——dry-run 端点是 evaluator 验收面；契约 §3.3 canonical `{strategy}` PATCH、§3.7 rules 端点、§3.8 providers/key 端点（「API 只返回 keyStored」是任务书 D 原文要求）；UI 轨道（stage-7 报告）已按这些端点编码。全部为薄委托（OrderedRuleStore/PolicyEvaluator/ProviderRegistry），无第二决策实现 |
| `tests/ws_client.py` | +`extra_headers` 参数（约 8 行） | WS keep 用例需要向 gateway 传 `X-Mock-Route-Mode`；默认行为逐字节不变（12 既有 WS 用例回归通过） |
| `router/providers.py`（**新文件**） | 约 430 行 | 任务书 D 的 Provider/Keychain 域；放入新模块使 `model_selection.py` 保持单一职责，且不触碰任何边界外既有代码 |

其余改动全部在边界内（`gateway/`、`router/{policy,endpoints}.py`、`addons/`、`tests/`）。orchestrator/frontend/launch/recovery/config/capture/UI **零改动**。

## 7. 下一阶段依赖

- **阶段 5（SOCKS5 18083）**：evaluator 与规则层与入口无关；SOCKS listener 落地后 frontend/reserved-ports 语义已就绪，`policy.pre_tls` legacy 视图可直接复用。
- **阶段 6（Process Discovery/Policy）**：`PolicyDecision.trace`/`appPolicyLegacy` 即 UI 归因展示输入；`application_strategy` 与 discovery 记录对接（现在 discovery.observe 仍收 legacy 词串，兼容不变）。
- **阶段 7（UI 与事件管线）**：
  - rules CRUD/dry-run/providers 端点已按契约 §3.7/§3.8 形状给出（camelCase 字段与 `app/src/lib/api/schema.ts` PolicyDecision/TraceStep/Rule 对齐），UI client 可直连；
  - RequestLog 组装可直接用 `addon.jsonl` 的 `routing_decision.trace/strategy/selected_rule_id/provider/fallback/original_model/actual_model` + gateway `request_id`/`ttft_ms`/`tokens_*`/`usage_quality`；
  - 待办移交：models.json→rules.json 迁移器、`POST /api/rules` 批量导入、`GET /api/requests*` 聚合端点（契约 §3.9，属请求日志服务层）、`/api/models/catalog`、Settings/SSE 端点。
- **阶段 8（产品化）**：Keychain 真实接入人工授权步骤（§4 第 1 条）、provider test 走 upstream、trace 上限、实机脚本 keep 化断言更新。

## 8. 与阶段任务书条目对照（A–H）

- **A Endpoint-first 处理链**：pre-TLS 分流（frontend 既有）+ TLS 后 method/path/upgrade 匹配（registry 既有）+ PolicyEvaluator + 未支持安全 passthrough 全部打通并实测（烟雾 9/9）✅
- **B Adapter 支持面**：5 个 adapter 声明完整能力；Gemini 只识别；openai-compat 落地 ✅（真实流量 NOT TESTED 见 §4）
- **C PolicyEvaluator**：唯一 evaluator + 双阶段 + trace + 冻结 + 默认 keep + legacy 映射 ✅ 实测
- **D Provider/模型**：注册表 + KeyStore（mock 实测 / 真实 Keychain 待人工）+ 路由时安全 fallback + 降级 keep ✅（手动静态路由沿用 model_selection 为兜底输入）
- **E TLS/CA**：上游校验不关（tripwire + 阶段 2 行为用例）；无新增证书操作 ✅
- **F Streaming/WS/Usage**：SSE ttft/取消（gateway 记录 + 既有断开检测）、WS 透明不降级（12 用例回归）、keep 不降级 WS、usage 真实解析/估算标记 ✅（真实上游 usage 待人工）
- **G 请求日志**：metadata-only 白名单扩展；prompt/凭据不入盘（测试 + 烟雾双证）✅
- **H 测试**：任务书 H 清单逐项有对应用例（见 §2.7 表）；全部 Mock Provider，零真实调用 ✅
