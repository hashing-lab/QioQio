# 阶段 04 实施总结：Routing Groups、路由策略、Intent Routing 与可解释引擎

## 1. 完成的核心能力

### 1.1 契约与纯策略引擎（`qioqio-contract` / `qioqio-policy`）
- [crates/qioqio-contract/src/api.rs](file:///Volumes/data/git/qioqio/crates/qioqio-contract/src/api.rs):
  - 新增 `RoutingStrategy`（12 种可解释策略）、`RoutingCandidate`、`RoutingGroup`、`IntentMatchConditions`、`IntentCategory`、`IntentRouterConfig`、`ExcludedCandidate`、`RankedCandidate`、`IntentDecisionTrace` 与 `RoutingExplanation`。
  - 为 `PolicyDecision` 增加可选 `routingExplanation`，为 `Rule::match_` 统一 `#[serde(rename = "match")]` 以与 `RoutingRule` 及前端契约完全对齐。
- [crates/qioqio-policy/src/routing_engine.rs](file:///Volumes/data/git/qioqio/crates/qioqio-policy/src/routing_engine.rs):
  - 实现 7 步零 I/O 可解释路由流水线（请求分类 → 候选发现与深度 <= 2 防环展开 → 绝不可绕过的资格过滤 → 12 策略排序 → 严格按 `session_id` 隔离的 Session Affinity → Fallback Group / 确定性回退 → 完整 `RoutingExplanation` 轨迹）。
  - 所有 12 种策略显式处理缺失指标（缺失价格绝不视为 $0/免费，缺失延迟绝不视为 0ms，缺失额度按 `InOrder` 回退，并列按 `priority` 与候选顺序确定性裁决）。
- [crates/qioqio-policy/src/evaluator.rs](file:///Volumes/data/git/qioqio/crates/qioqio-policy/src/evaluator.rs): 使 `PolicyEvaluator::resolve_route` 透传 `group:<id>` 路由组目标，由 `RoutingStore` 进行成员资格检查与组内调度。

### 1.2 Daemon 存储、Rules CRUD 与 Control API（`qioqio-daemon`）
- [crates/qioqio-daemon/src/routing.rs](file:///Volumes/data/git/qioqio/crates/qioqio-daemon/src/routing.rs):
  - `RoutingStore` 原子 0600 持久化 `routing-groups.json` 与 `intent-routing.json`，每次变更递增单调 `config_version`，并通过 `freeze_snapshot()` 在请求入口冻结配置，保证并发编辑不撕裂在途请求。
  - 实现完整有序规则 CRUD 与重排（`list_canonical_rules` / `create_rule` / `patch_rule` / `delete_rule` / `reorder_rules`，同步落盘 `rules.json` 与热更新 `PolicyPlane`）。
  - 实现可选解耦 Intent Classifier：支持规则匹配与轻量分类模型调用（严守输入最小化原则，不默认上传完整会话、不开启跨轮静默继承，超时 / HTTP 错误 / 无效 JSON / 未知分类均确定性回退 `defaultGroupId`）。
- [crates/qioqio-daemon/src/control.rs](file:///Volumes/data/git/qioqio/crates/qioqio-daemon/src/control.rs) 与 [crates/qioqio-daemon/src/supervisor.rs](file:///Volumes/data/git/qioqio/crates/qioqio-daemon/src/supervisor.rs): 全量开放 `GET/POST/PATCH/DELETE /api/rules`、`/api/rules/reorder`、`GET/POST/PATCH/DELETE /api/routing/groups`（含 `409 group_in_use` 与 `?force=true` 级联清理）、`GET/PUT /api/routing/intent` 与 `POST /api/routing/explain`，并在 `POST /api/rules/dry-run` 命中 `group:` 时附带 `routingExplanation`。

### 1.3 前端 Routing 页接入（`app/`）
- [app/src/lib/api/schema.ts](file:///Volumes/data/git/qioqio/app/src/lib/api/schema.ts)、[app/src/data/types.ts](file:///Volumes/data/git/qioqio/app/src/data/types.ts)、[app/src/lib/api/client.ts](file:///Volumes/data/git/qioqio/app/src/lib/api/client.ts)、[app/src/store/serverSync.ts](file:///Volumes/data/git/qioqio/app/src/store/serverSync.ts)、[app/src/store/useQio.ts](file:///Volumes/data/git/qioqio/app/src/store/useQio.ts)、[app/src/pages/Routing.tsx](file:///Volumes/data/git/qioqio/app/src/pages/Routing.tsx):
  - 移除 `/api/rules` 501 占位横幅，在规则编辑器支持直接绑定 `group:<id>` 并展示 `routingExplanation`；
  - 新增「路由组」「意图路由」「决策解释器」三大功能页签，可完整管理候选池、12 种策略语义、解耦 Intent 配置与实时决策轨迹排查。

## 2. 验证结果
- Rust Lint：`RUSTC_WRAPPER= cargo clippy --workspace --all-targets --offline -- -D warnings` —— 通过（0 错误，无新 clippy 警告）。
- Rust 测试：`RUSTC_WRAPPER= cargo test --workspace --offline` —— **667 passed; 0 failed; 1 ignored**（`manual_real_machine_probe`，需人工在本机验证 Redirector app）；涵盖空候选、离线/不兼容过滤、缺失指标不伪造、12 策略排序、防环、跨 Session 隔离、冻结快照隔离、Rules CRUD/重排与 Intent 超时/畸形 JSON 确定性回退。
- 前端校验（`app/`）：
  - `bun test` —— **10 pass; 0 fail**（32 expects）
  - `./node_modules/.bin/tsc --noEmit` —— **0 错误**
  - `pnpm build` —— **构建成功**（Vite 产物正常生成）
