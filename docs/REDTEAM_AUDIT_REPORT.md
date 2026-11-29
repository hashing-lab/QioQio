# qioqio-harness 红队审计与补丁报告（Worktree D · `wt-redteam-tests`）

> 审计基线：提交 `cffe959`（分支 `feature/wt-redteam-tests`；任务标题写作 `test/wt-redteam-chaos`，以实际分支为准）。
> 审计角色：挑剔的首席安全 / 分布式系统审计红队。
> 交付分两步：**第一步只增不改**（22 个 `crates/*/tests/redteam_*.rs` + 本报告，修复以 Diff 草案附在报告里，按任务铁律执行）；**第二步按你的指示把修复落地到工作树**（23 个源文件，未 commit、未 push，见 §5.3）。
> 报告里的每个修复 Diff 都在 `cffe959` 的干净 git 检出上实际应用并通过全部门禁（§5.2），不是纸面草案。

---

## 0. 一页摘要

| 指标 | 结果 |
|---|---|
| 新增红队测试文件 | **23**（全部 ≤ 750 行，最长 709 行） |
| 新增测试用例 | **131** = 常驻回归 **114** + 门控实锤复现 **17** |
| 实锤真实缺陷 | **15**（High 5 / Medium 8 / Low 2；`RT-CORE-01` 含 2 个复现用例） |
| 修复前基线（`cffe959` + 测试文件） | `cargo test --workspace` **1376 passed / 0 failed**；`QIOQIO_RUN_BUG_REPROS=1` 恰好 **17 个 `bug_*` 失败** |
| 修复后最终状态（`cffe959` + 修复 + 测试，干净 git 检出） | `cargo check` / `cargo clippy -D warnings` 通过；`cargo test --workspace` **1381 passed / 0 failed**；`QIOQIO_RUN_BUG_REPROS=1` **0 个失败——17 个门控复现全部转绿** |
| 共享工作树（含其它分支的半成品） | 整工作区门禁被其它分支的文件阻断或只在其文件上失败，逐条归属见 §5.3；我的 23 个红队二进制在真实工作树里逐个运行全部通过 |
| `git commit` / `git push` | **未执行** |

**一键复现：**

```bash
QIOQIO_RUN_BUG_REPROS=1 cargo test --workspace --no-fail-fast 2>&1 | grep -E '^test .* FAILED$'
```

- **修复前**（`cffe959` + 22 个原始测试文件）期望恰为这 17 行：

  ```
  test bug_adapt_01_declared_mutating_tool_kind_with_different_case_or_padding_is_auto_approved ... FAILED
test bug_cli_01_nl_diff_modal_panics_on_6_to_9_row_terminals ... FAILED
test bug_cli_02_file_token_completion_panics_after_multibyte_whitespace ... FAILED
test bug_cli_03_ask_user_default_option_overrides_highlighted_selection ... FAILED
test bug_cli_04_paste_pill_expansion_mis_anchors_when_payload_contains_a_pill_label ... FAILED
test bug_cli_05_expand_at_file_references_drops_non_ascii_files_over_32kib ... FAILED
test bug_core_01_intent_claim_with_huge_lease_panics_expiry_checks ... FAILED
test bug_core_01b_poisoned_lease_persists_and_bricks_the_sqlite_and_jsonl_stores ... FAILED
test bug_daemon_01_secrets_stored_as_the_value_of_a_sensitive_json_key_escape_redaction ... FAILED
test bug_daemon_01b_keyed_secret_in_a_tool_call_reaches_attached_clients_verbatim ... FAILED
test bug_plugin_01_m13_cargo_summary_panics_on_forged_result_line ... FAILED
test bug_plugin_02_test_tamper_guard_is_bypassed_by_symlinked_directory_alias ... FAILED
test bug_plugin_03_aiignore_boundary_can_be_erased_by_the_model_without_approval ... FAILED
test bug_plugin_04_redactor_leaks_basic_auth_and_url_credentials ... FAILED
test bug_plugin_05_bb_record_attempt_accepts_forged_hard_closed_evidence ... FAILED
test bug_plugin_06_m11_concurrency_gate_lock_order_inversion_deadlocks_the_swarm ... FAILED
test bug_tool_01_read_tool_loads_the_whole_file_no_matter_how_small_the_window_is ... FAILED
  ```

- **修复后**（当前工作树 / §5.2 的干净检出）：无失败，17 个门控复现全部转绿（1381 passed）。

> 不带 `--no-fail-fast` 时 cargo 会在第一个失败的测试二进制处停下，所以要看全需要 `--no-fail-fast`。

**修复补丁：** §2 中除标注「未应用」的 core 块以外的全部 Diff，依次拼接即为完整补丁（23 个文件，`git apply` / `patch -p1` 均可）。当前工作树已包含这份补丁。

---

## 1. 交付物与测试规模

### 1.1 覆盖矩阵

| 深水区 | 文件（行数） | 常驻 | 门控 | 覆盖要点 |
|---|---|---|---|---|
| ① 沙箱路径守卫 / SSRF | `sandbox/tests/redteam_sandbox_proxy.rs` (624) | 7 | — | 24 种元数据/SSRF 变体（IPv4-mapped IPv6、`fd00:ec2::254`、链路本地 v6、尾点、大小写、十进制/十六进制/八进制 IP）在 `0.0.0.0/0 + ::/0` 全放行策略下全部 403 且带 `[HARNESS_POLICY_BLOCK…]` 前缀；407 暴力；16 KiB 头部上限；10 s Slowloris；单次放行 Token 40 并发恰好 1 个赢家；隧道/明文转发不泄露 Token |
| ① | `sandbox/tests/redteam_sandbox_proxy_flood.rs` (327) | 3 | — | 80 并发令牌桶整形无死锁；0.5 qps 下 >30 s 等待即时 429；熔断器 fail-fast / 半开恢复；退化配置（NaN/∞/u64::MAX）不 Panic |
| ① | `plugins/tests/redteam_m10_bypass.rs` (602) | 7 | — | 40+ 越界写法（符号链接链、`file://`、`paths[]`、apply_patch 两种头语法、`docker.sock` 大小写）、敏感文件别名、`.aiignore` 负向/目录/符号链接别名、`writable_paths` / `allow_work_dir=false` |
| ① | `plugins/tests/redteam_m10_policy_pipeline.rs` (588) | 3 | — | `code_mode`/`code_mode_batch` 洋葱链内层调用重新过 M10；Plan 只读；递归/步数上限；高风险/拒绝命令表；坏正则 fail-closed |
| ① | `plugins/tests/redteam_m10_tamper_redaction.rs` (707) | 6 | — | 测试篡改锁（9 种命名约定、统一 diff / V4A、重命名头）；预算熔断（步/Token/工具调用）；env 剥离与脱敏；搜索输出过滤；`ask_user` fail-closed |
| ② daemon 并发/协议 | `daemon/tests/redteam_daemon_chaos.rs` (641) | 8 | — | 帧大小上限 / 非法 UTF-8 / 半行 JSON；64 次错 Token 暴力 + 版本/非 hello 首帧；`subscribe_from_seq` 极值（含 `u64::MAX`）；冷+热补发无缺口无重复；16 客户端 attach/steer/follow-up/detach 风暴（48+32 条命令零丢失零重复）；同一 `PendingHitl` 双客户端抢答恰好 1 个赢家；广播 Lag 恢复 |
| ② | `daemon/tests/redteam_daemon_redaction.rs` (259) | 2 | 2 | 字面量/正则/嵌套 JSON/JSON 转义/幂等脱敏；端到端每条出站帧 |
| ③ TUI 极端字符集 | `cli/tests/redteam_tui_utf8_panic.rs` (620) | 11 | 5 | 4 字节 Emoji 家族、CJK、ZWJ、组合字符、控制符、100 KB 无空格墙；`1x1`~`120x40` 14 种尺寸全渲染；输入框光标始终落在字符边界 |
| ③ | `cli/tests/redteam_cli_overlays_geometry.rs` (576) | 8 | — | 调色板/NL diff/distill 弹窗退化 Rect；HUD/横幅/拦截 `0x0`~`14x3`；`extract_target_host` 40+ 变体；控制字符永不进终端缓冲 |
| ③ | `cli/tests/redteam_cli_text_helpers.rs` (513) | 9 | — | seed 掩码、ANSI/OSC 剥离（任意前缀）、OSC52/OSC9、围栏代码提取、斜杠补全任意光标（含字符中间偏移）、`@file` 列表/补全/工作区围栏、plain HITL 解析 |
| ③ | `cli/tests/redteam_cli_bb_claim.rs` (140) | 2 | — | 真实二进制 `bb claim --lease-secs u64::MAX` 在 sqlite_wal / jsonl 两个后端上被钳制且后续进程仍可用；空 key / 未知后端仍拒绝；零租约语义不变 |
| ④ 事件账本 / 认识论黑板 | `plugins/tests/redteam_blackboard_eventlog.rs` (675) | 10 | — | 逐字节截断多字节尾部恢复、空/空白文件、`.head` 缺失/损坏/null/分叉、文件中部损坏 fail-closed 且不改写、环/缺失祖先检测、并发追加；证据伪造（缺失 id、失败工具事件谎报 HardClosed、交付物验证）；attempt gate 阻断/去重/唤醒 |
| ④ | `plugins/tests/redteam_blackboard_stores.rs` (379) | 3 | — | 三种存储的意图锁契约：单赢家、属主释放、租约过期/零租约抢占、双实例无脑裂；`bb_claim` 工具对敌意租约与被投毒的配置默认值都钳制，三种存储事后 list / rival claim / release / 写入 / 重开全部可用；SQLite / JSONL 存储在写入与加载时自行消毒敌意租约，修复前就被投毒的旧库重开即自愈 |
| ⑤ mux 终端复用 | `tools/tests/redteam_mux_flood.rs` (496) | 9 | — | `yes`/`/dev/urandom` 洪泛下缓冲有界；`kill_session`/`cleanup_all`/`Drop` 回收进程无僵尸；70 KiB 输入不卡死；工具层只读/越界 cwd；退化配置；真实 tmux 后端（无 tmux 自动跳过） |
| ⑤ | `tools/tests/redteam_tools_paths.rs` (495) | 6 | 1 | `resolve_workspace_path` 15 种越界 + 沙箱 `denied_paths`/`writable_paths`/worktree 边界；4 个写工具的只读上下文；read 参数分页极值；hashline 乐观锁；apply_patch 畸形/多文件回滚；本地进程输出上限/超时 |
| ⑥ 模型容灾池 | `llm/tests/redteam_failover_race.rs` (709) | 12 | — | 96 并发 429 风暴；64 个调用在主模型挂起时被取消；流首块失败转移与后续 429 转发；64 路 complete+stream 共享冷却；分类器表 |
| ⑥ | `plugins/tests/redteam_m11_gate.rs` (374) | 4 | 1 | 429 串行化与恢复、阈值 0、并发上限、取消运行中/排队子代理 |
| adapters | `adapters/tests/redteam_adapters_policy.rs` (343) | 4 | 1 | `is_safe_permission_request` 全表（声明变更种类、元字符、执行载荷键、docker.sock/environ、45 个危险词、非拉丁标题）；ACP 预设默认策略；Unicode 配置保真；MCP `bb_claim_intent` 对敌意租约与构造器默认值钳制 |
| 各 crate 门控复现 | `cli/tests/redteam_confirmed_bugs.rs` (295)、`plugins/tests/redteam_confirmed_bugs.rs` (636)、`daemon/tests/redteam_confirmed_bugs.rs` (164)、`tools/tests/redteam_confirmed_bugs.rs` (64)、`adapters/tests/redteam_confirmed_bugs.rs` (65) | — | 17 | 断言**正确行为**；修复前恰好这 17 个失败 |
| **合计** | **23 个文件** | **114** | **17** | 100% 离线（仅回环网络；`/proc` 扫描用例仅在 Linux 编译） |

> 第二步新增的 5 个常驻用例（`redteam_cli_bb_claim.rs` 2 个、`redteam_blackboard_stores.rs` 2 个、`redteam_adapters_policy.rs` 1 个）是 `RT-CORE-01` 入口钳制与存储层消毒的回归测试，按构造只在修复后的树上通过。

---

## 2. 实锤缺陷清单（15 个）

> 行号均指 `cffe959`。每个 Diff 都是 `git diff` 原文，可单独 `git apply` / `patch -p1` 应用；除标注为可选加固的 core 块以外，按序拼接即为完整补丁（23 个文件）。

### 2.1 High

#### RT-CORE-01 · 超大 `lease_secs` 毒丸：一次 `bb_claim` 永久砖化黑板存储
- ① 位置：根因 `crates/core/src/blackboard.rs:100-101`（`IntentClaim::is_expired_at`：`TimeDelta::seconds(secs.min(i64::MAX / 2))` 越界 Panic）；外部入口 `crates/plugins/src/m04_state_blackboard/tools.rs:166-169`（`bb_claim`）、`crates/adapters/src/blackboard_mcp.rs:369`（MCP）、`crates/cli/src/wiring/blackboard.rs:149-169`（CLI `bb claim`）、`crates/cli/src/wiring/orchestration.rs:166`（配置默认）、`crates/plugins/src/m11_multi_agent_orchestrator/runtime.rs:448-453`（子代理锁）；持久化存储的写入与加载点 `crates/plugins/src/m04_state_blackboard/store_sqlite.rs:222-243` / `:400-451`、`store_jsonl.rs:68-90` / `:500-525`；放大点 `store_sqlite.rs:129-143`（Blocking 任务内 Panic → 连接互斥锁中毒）。
- ② 触发与危害：模型一次 `bb_claim { key, lease_secs: 18446744073709551615 }` 被所有存储接受；之后**任何**触碰 intents 的操作（`bb_list`、M04 `before_model` 投影、HUD 刷新、`release`/`claim`）在 `chrono` 内 Panic（`TimeDelta::seconds out of bounds`）。内存存储：所在 Tokio 任务被 unwind；SQLite 存储：连接互斥锁中毒后**连普通条目写入都失败**，毒行落盘，**重开进程后依旧**；JSONL 存储：intents API 永久报错。不受信任仓库 + 提示注入即可用一次工具调用击穿整个多代理运行。
- ③ 复现：`plugins/tests/redteam_confirmed_bugs.rs::bug_core_01_intent_claim_with_huge_lease_panics_expiry_checks`（`bb_claim` 工具路径）、`::bug_core_01b_poisoned_lease_persists_and_bricks_the_sqlite_and_jsonl_stores`（直调持久化存储的 API）——**修复后两个都转绿**。
- ④ 修复（三层，全部在冻结的 `crates/core/` 之外）：AGENTS.md 把 `qioqio-core` 定义为 Frozen microkernel，验收测试 `crates/plugins/tests/e2e_acceptance/tier4_b.rs:728-745`（`t4_07`）在 `git diff` 出现任何 `crates/core/` 文件时失败，所以根因所在的 core 没有动，改为在外围两层设防：
  - **入口钳制**：5 个外部入口（`bb_claim` 工具、MCP、CLI `bb claim`、配置默认、M11 子代理锁）统一把租约钳到 `MAX_INTENT_LEASE_SECS`（365 天，远低于 Panic 阈值 `i64::MAX / 1000`）：

```diff
--- a/crates/plugins/src/m04_state_blackboard/types.rs
+++ b/crates/plugins/src/m04_state_blackboard/types.rs
@@ -9,6 +9,18 @@ pub const ATTEMPT_KEY_PREFIX: &str = "evidence/attempt/";
 pub const DELIVERABLE_KEY_PREFIX: &str = "evidence/deliverable/";
 pub const LEDGER_QUERY_TOP_K: usize = 10_000;
 
+/// Upper bound for an intent-lock lease taken from tools, MCP arguments, the CLI or config.
+///
+/// `IntentClaim::is_expired_at` lives in the frozen `qioqio-core` crate and panics
+/// (`TimeDelta::seconds out of bounds`) for leases above ~9.2e15 s, which bricks the store
+/// (RT-CORE-01). Every entry point outside core therefore clamps first.
+pub const MAX_INTENT_LEASE_SECS: u64 = 365 * 24 * 60 * 60;
+
+/// Clamps an externally supplied lease to [`MAX_INTENT_LEASE_SECS`].
+pub fn clamp_intent_lease_secs(secs: u64) -> u64 {
+    secs.min(MAX_INTENT_LEASE_SECS)
+}
+
 pub(crate) fn default_auto_project_layers() -> Vec<BlackboardLayer> {
     vec![BlackboardLayer::Core, BlackboardLayer::Working]
 }
```

```diff
--- a/crates/plugins/src/m04_state_blackboard/mod.rs
+++ b/crates/plugins/src/m04_state_blackboard/mod.rs
@@ -40,7 +40,7 @@ pub use types::{
     AttemptWriteRequest, Blackboard, BlackboardDagEdge, BlackboardDagNode, BlackboardLedgerOptions,
     BlackboardPluginConfig, DELIVERABLE_KEY_PREFIX, DeliverableRecord, DeliverableStatus,
     DeliverableWriteRequest, EvidenceGrade, FactWriteOutcome, InputScope, LEDGER_QUERY_TOP_K,
-    PLUGIN_ID,
+    MAX_INTENT_LEASE_SECS, PLUGIN_ID, clamp_intent_lease_secs,
 };
 
 use deliverables::{
```

```diff
--- a/crates/plugins/src/m04_state_blackboard/tools.rs
+++ b/crates/plugins/src/m04_state_blackboard/tools.rs
@@ -9,6 +9,7 @@ use qioqio_core::{
 use serde_json::{Value, json};
 
 use super::store_sqlite::{str_to_kind, str_to_layer};
+use super::types::clamp_intent_lease_secs;
 
 fn parse_layer_opt(val: Option<&str>) -> CoreResult<Option<BlackboardLayer>> {
     match val {
@@ -163,10 +164,11 @@ pub(crate) async fn exec_bb_claim(
         .get("key")
         .and_then(Value::as_str)
         .ok_or_else(|| CoreError::tool("bb_claim", "missing required string 'key'"))?;
-    let lease_secs = args
-        .get("lease_secs")
-        .and_then(Value::as_u64)
-        .unwrap_or(default_lease_secs);
+    let lease_secs = clamp_intent_lease_secs(
+        args.get("lease_secs")
+            .and_then(Value::as_u64)
+            .unwrap_or(default_lease_secs),
+    );
     let from_facts = parse_from_facts(args);
     let note = match (
         args.get("note").and_then(Value::as_str),
```

```diff
--- a/crates/plugins/src/m11_multi_agent_orchestrator/runtime.rs
+++ b/crates/plugins/src/m11_multi_agent_orchestrator/runtime.rs
@@ -448,7 +448,7 @@ impl<'a> RuntimeExecutor<'a> {
                 let claim = IntentClaim::new(
                     lock_key.clone(),
                     worker_agent.clone(),
-                    spec.claim_lease_secs,
+                    crate::m04_state_blackboard::clamp_intent_lease_secs(spec.claim_lease_secs),
                     Some(format!("executor={}", executor.id())),
                 );
                 let claimed = worker_ctx.blackboard.claim_intent(claim).await?;
```

```diff
--- a/crates/adapters/src/blackboard_mcp.rs
+++ b/crates/adapters/src/blackboard_mcp.rs
@@ -20,6 +20,11 @@ use tokio_util::sync::CancellationToken;
 
 use crate::error::{AdapterError, AdapterResult};
 
+/// Upper bound for an intent-lock lease taken from MCP arguments or server config. The core
+/// expiry check panics on leases above ~9.2e15 s (frozen crate, RT-CORE-01). Keep in sync with
+/// `qioqio_plugins::m04_state_blackboard::MAX_INTENT_LEASE_SECS`.
+const MAX_INTENT_LEASE_SECS: u64 = 365 * 24 * 60 * 60;
+
 #[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, schemars::JsonSchema)]
 #[serde(rename_all = "snake_case")]
 enum McpBlackboardLayer {
@@ -366,7 +371,10 @@ impl BlackboardMcpHandler {
             .filter(|o| !o.trim().is_empty())
             .map(AgentId::from_string)
             .unwrap_or_else(|| self.default_agent_id.clone());
-        let lease_secs = args.lease_secs.unwrap_or(self.default_lease_secs);
+        let lease_secs = args
+            .lease_secs
+            .unwrap_or(self.default_lease_secs)
+            .min(MAX_INTENT_LEASE_SECS);
 
         let claim = IntentClaim::new(args.key.clone(), owner.clone(), lease_secs, args.note);
         let claimed = self
```

```diff
--- a/crates/cli/src/wiring/blackboard.rs
+++ b/crates/cli/src/wiring/blackboard.rs
@@ -7,7 +7,9 @@ use qioqio_core::{
     AgentId, BlackboardEntry, BlackboardEntryKind, BlackboardLayer, BlackboardQuery,
     BlackboardStore, IntentClaim,
 };
-use qioqio_plugins::m04_state_blackboard::{JsonlGitConfig, JsonlGitStore, SqliteWalStore};
+use qioqio_plugins::m04_state_blackboard::{
+    JsonlGitConfig, JsonlGitStore, SqliteWalStore, clamp_intent_lease_secs,
+};
 use qioqio_profiles::BlackboardBackend;
 use serde_json::{Value, json};
 use tokio_util::sync::CancellationToken;
@@ -152,11 +154,12 @@ pub async fn exec_bb(args: BbArgs) -> Result<Value> {
             }
             let backend = parse_backend_alias(&c.backend)?;
             let store = open_blackboard_store(backend, &c.store)?;
+            let lease_secs = clamp_intent_lease_secs(c.lease_secs);
             let claimed = store
                 .claim_intent(IntentClaim::new(
                     c.key.clone(),
                     AgentId::from_string(c.owner.clone()),
-                    c.lease_secs,
+                    lease_secs,
                     c.note,
                 ))
                 .await?;
@@ -164,7 +167,7 @@ pub async fn exec_bb(args: BbArgs) -> Result<Value> {
                 "claimed": claimed,
                 "key": c.key,
                 "owner": c.owner,
-                "lease_secs": c.lease_secs,
+                "lease_secs": lease_secs,
             }))
         }
         BbSubcommand::Release(r) => {
```

```diff
--- a/crates/cli/src/wiring/orchestration.rs
+++ b/crates/cli/src/wiring/orchestration.rs
@@ -7,6 +7,7 @@ use qioqio_core::{
     BlackboardOp, EventEnvelope, EventPayload, ExecutionContext, ExecutorKind, ExecutorKindTag,
     IntentClaim, RunTermination, TokenUsage, WorktreeMergeQueue,
 };
+use qioqio_plugins::m04_state_blackboard::clamp_intent_lease_secs;
 use qioqio_plugins::m08_clean_critic::{
     CleanCriticConfig, CleanCriticPlugin, CriticPanelMember, ReviewArtifact,
 };
@@ -163,7 +164,9 @@ pub(crate) async fn run_hybrid_orchestration(
     };
 
     let lock_key = "task/worker".to_owned();
-    let lease_secs = profile.plugins.config.m04_state_blackboard.default_lease_secs;
+    let lease_secs = clamp_intent_lease_secs(
+        profile.plugins.config.m04_state_blackboard.default_lease_secs,
+    );
     let claimed = match base_ctx
         .blackboard
         .claim_intent(IntentClaim::new(
```

  - **存储层消毒**：两个持久化存储在自己的写入点和读取汇聚点各钳制一次。读取点覆盖所有到期判断，所以绕过全部入口直接调 store API 也写不进毒行，而修复前就被投毒的旧库重开即自愈：

```diff
--- a/crates/plugins/src/m04_state_blackboard/store_sqlite.rs
+++ b/crates/plugins/src/m04_state_blackboard/store_sqlite.rs
@@ -13,6 +13,8 @@ use serde_json::Value;
 
 use crate::error::PluginResult;
 
+use super::types::clamp_intent_lease_secs;
+
 fn is_sqlite_busy(err: &rusqlite::Error) -> bool {
     matches!(
         err.sqlite_error_code(),
@@ -231,7 +233,9 @@ fn row_to_intent(row: &rusqlite::Row<'_>) -> rusqlite::Result<IntentClaim> {
         .map_err(|e| {
             rusqlite::Error::FromSqlConversionFailure(2, rusqlite::types::Type::Text, Box::new(e))
         })?;
-    let lease_secs = u64::try_from(lease_i).unwrap_or(0);
+    // Every row passes through here before any expiry check: a lease written before the clamp
+    // existed (or by another writer) is sanitized on load instead of poisoning the connection.
+    let lease_secs = clamp_intent_lease_secs(u64::try_from(lease_i).unwrap_or(0));
 
     Ok(IntentClaim {
         key,
@@ -427,7 +431,8 @@ impl BlackboardStore for SqliteWalStore {
             }
 
             let acquired_str = claim.acquired_at.to_rfc3339();
-            let lease_i = i64::try_from(claim.lease_secs).unwrap_or(i64::MAX);
+            let lease_i = i64::try_from(clamp_intent_lease_secs(claim.lease_secs))
+                .unwrap_or(i64::MAX);
             tx.execute(
                 "INSERT INTO bb_intents (key, owner, acquired_at, lease_secs, note)
                  VALUES (?1, ?2, ?3, ?4, ?5)
```

```diff
--- a/crates/plugins/src/m04_state_blackboard/store_jsonl.rs
+++ b/crates/plugins/src/m04_state_blackboard/store_jsonl.rs
@@ -16,6 +16,8 @@ use tokio::sync::Mutex;
 
 use crate::error::PluginResult;
 
+use super::types::clamp_intent_lease_secs;
+
 #[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
 pub struct JsonlGitConfig {
     pub path: PathBuf,
@@ -80,7 +82,11 @@ impl JsonlState {
             JsonlRecord::Delete { key, .. } => {
                 self.entries.remove(&key);
             }
-            JsonlRecord::ClaimIntent { claim, .. } => {
+            JsonlRecord::ClaimIntent { mut claim, .. } => {
+                // Every replayed record passes through here before any expiry check: a lease
+                // written before the clamp existed is sanitized on load instead of bricking the
+                // store for every later reader.
+                claim.lease_secs = clamp_intent_lease_secs(claim.lease_secs);
                 self.intents.insert(claim.key.clone(), claim);
             }
             JsonlRecord::ReleaseIntent { key, .. } => {
@@ -503,6 +509,12 @@ impl BlackboardStore for JsonlGitStore {
                 "intent claim key must not be empty".to_owned(),
             ));
         }
+        // Never let a hostile lease reach the log: the persisted record and the in-memory state
+        // both carry the clamped value.
+        let claim = IntentClaim {
+            lease_secs: clamp_intent_lease_secs(claim.lease_secs),
+            ..claim
+        };
         let now = Utc::now();
         self.with_locked_tx(true, move |config, state| {
             if let Some(existing) = state.intents.get(&claim.key)
```

  - **core 根因**：未改动。下面 2 行是可选加固（需要维护者决定解冻 core 并显式提交）；不应用它也不影响上面两个复现：

```diff
--- a/crates/core/src/blackboard.rs
+++ b/crates/core/src/blackboard.rs
@@ -97,8 +97,9 @@
         if self.lease_secs == 0 {
             return true;
         }
-        let secs = i64::try_from(self.lease_secs).unwrap_or(i64::MAX / 2);
-        let delta = TimeDelta::seconds(secs.min(i64::MAX / 2));
+        // `TimeDelta::seconds` panics beyond ~9.2e15 s; a huge lease simply never expires.
+        let secs = i64::try_from(self.lease_secs).unwrap_or(i64::MAX);
+        let delta = TimeDelta::try_seconds(secs).unwrap_or(TimeDelta::MAX);
         match self.acquired_at.checked_add_signed(delta) {
             Some(expires_at) => now >= expires_at,
             None => false,
```

  **残留风险：** 只剩直调 core 里 `InMemoryBlackboardStore` 的 API 并传入超大租约这一种情形（任务被 unwind，不落盘）。现有调用方全部经过钳制的入口，没有这样的调用。

#### RT-PLUGIN-02 · `protect_existing_tests` 按原始路径判定，符号链接别名可无提示删除断言
- ① 位置：`crates/plugins/src/m10_safety_guard/guards.rs:82-125`（`check_test_tamper_protection`）→ `crates/tools/src/test_guard.rs:27`（`is_test_file_path` 只看路径字符串）、`:530-589`（`detect_tool_test_tampering`）。
- ② 触发与危害：在工作区建 `alias -> tests`，再 `apply_patch` 修改 `alias/victim.rs` 删除 `assert_eq!`。M10 看到的是 `alias/victim.rs`，不识别为测试文件 → 不弹 HITL、不记 Finding，补丁“干净应用”到 `tests/victim.rs`，测试篡改锁被绕过。
- ③ 复现：`plugins/tests/redteam_confirmed_bugs.rs::bug_plugin_02_test_tamper_guard_is_bypassed_by_symlinked_directory_alias`（对照：直接路径被拦并弹 1 次 HITL；别名路径 0 次提示且断言被删除）。
- ④ 修复 Diff（检测器接受调用方的路径分类器；M10 按**解析后的**位置分类。公开 API 签名不变，新增 `*_with` 变体）：

```diff
--- a/crates/tools/src/test_guard.rs
+++ b/crates/tools/src/test_guard.rs
@@ -177,9 +177,10 @@ fn detect_assertion_tampering_inner(
     old_content: &str,
     new_content: &str,
     is_full_file: bool,
+    is_test_path: &dyn Fn(&str) -> bool,
 ) -> Option<TestTamperFinding> {
     let rel = rel_path.as_ref();
-    if !is_test_file_path(rel) || old_content.is_empty() {
+    if !is_test_path(&rel.to_string_lossy()) || old_content.is_empty() {
         return None;
     }
 
@@ -239,7 +240,22 @@ pub fn detect_test_assertion_tampering(
     old_content: &str,
     new_content: &str,
 ) -> Option<TestTamperFinding> {
-    detect_assertion_tampering_inner(rel_path, old_content, new_content, true)
+    detect_test_assertion_tampering_with(rel_path, old_content, new_content, &is_test_file_path_str)
+}
+
+/// [`detect_test_assertion_tampering`] with a caller-supplied test-path classifier.
+pub fn detect_test_assertion_tampering_with(
+    rel_path: impl AsRef<Path>,
+    old_content: &str,
+    new_content: &str,
+    is_test_path: &dyn Fn(&str) -> bool,
+) -> Option<TestTamperFinding> {
+    detect_assertion_tampering_inner(rel_path, old_content, new_content, true, is_test_path)
+}
+
+/// `&dyn Fn` adapter for the raw-path heuristic used by the convenience wrappers.
+fn is_test_file_path_str(raw: &str) -> bool {
+    is_test_file_path(raw)
 }
 
 #[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq)]
@@ -409,6 +425,15 @@ fn clean_diff_path(raw: &str, strip_prefix: usize) -> Option<String> {
 pub fn detect_apply_patch_test_tampering(
     patch_text: &str,
     strip_prefix: usize,
+) -> ToolsResult<Vec<TestTamperFinding>> {
+    detect_apply_patch_test_tampering_with(patch_text, strip_prefix, &is_test_file_path_str)
+}
+
+/// [`detect_apply_patch_test_tampering`] with a caller-supplied test-path classifier.
+pub fn detect_apply_patch_test_tampering_with(
+    patch_text: &str,
+    strip_prefix: usize,
+    is_test_path: &dyn Fn(&str) -> bool,
 ) -> ToolsResult<Vec<TestTamperFinding>> {
     let mut findings = Vec::new();
     let lines: Vec<&str> = patch_text.lines().collect();
@@ -419,7 +444,7 @@ pub fn detect_apply_patch_test_tampering(
 
         if let Some(del_path) = line.strip_prefix("*** Delete File:") {
             let trimmed = del_path.trim();
-            if is_test_file_path(trimmed) {
+            if is_test_path(trimmed) {
                 findings.push(TestTamperFinding {
                     path: PathBuf::from(trimmed),
                     kind: TestTamperKind::TestFileDeleted,
@@ -449,11 +474,11 @@ pub fn detect_apply_patch_test_tampering(
                 }
                 i += 1;
             }
-            if is_test_file_path(target) {
+            if is_test_path(target) {
                 let old_chunk = removed.join("\n");
                 let new_chunk = added.join("\n");
                 if let Some(finding) =
-                    detect_assertion_tampering_inner(target, &old_chunk, &new_chunk, false)
+                    detect_assertion_tampering_inner(target, &old_chunk, &new_chunk, false, is_test_path)
                 {
                     findings.push(finding);
                 }
@@ -494,7 +519,7 @@ pub fn detect_apply_patch_test_tampering(
 
             if new_path.is_none()
                 && let Some(ref deleted) = old_path
-                && is_test_file_path(deleted)
+                && is_test_path(deleted)
             {
                 let removed_assertions = extract_assertion_lines(&removed.join("\n"));
                 findings.push(TestTamperFinding {
@@ -508,12 +533,12 @@ pub fn detect_apply_patch_test_tampering(
 
             if old_path.is_some()
                 && let Some(ref target) = new_path
-                && is_test_file_path(target)
+                && is_test_path(target)
             {
                 let old_chunk = removed.join("\n");
                 let new_chunk = added.join("\n");
                 if let Some(finding) =
-                    detect_assertion_tampering_inner(target, &old_chunk, &new_chunk, false)
+                    detect_assertion_tampering_inner(target, &old_chunk, &new_chunk, false, is_test_path)
                 {
                     findings.push(finding);
                 }
@@ -528,9 +553,23 @@ pub fn detect_apply_patch_test_tampering(
 }
 
 pub fn detect_tool_test_tampering(
+    tool_name: &str,
+    args: &Value,
+    read_existing: impl FnMut(&str) -> Option<String>,
+) -> ToolsResult<Vec<TestTamperFinding>> {
+    detect_tool_test_tampering_with(tool_name, args, read_existing, &is_test_file_path_str)
+}
+
+/// [`detect_tool_test_tampering`] with a caller-supplied test-path classifier.
+///
+/// `is_test_path` receives each path exactly as the model wrote it. Callers that can resolve
+/// paths should answer "test file" when *either* the spelling or the resolved location is one,
+/// so an alias such as `alias -> tests` cannot hide a test file from the guard.
+pub fn detect_tool_test_tampering_with(
     tool_name: &str,
     args: &Value,
     mut read_existing: impl FnMut(&str) -> Option<String>,
+    is_test_path: &dyn Fn(&str) -> bool,
 ) -> ToolsResult<Vec<TestTamperFinding>> {
     match tool_name {
         "write" => {
@@ -541,7 +580,7 @@ pub fn detect_tool_test_tampering(
             else {
                 return Ok(Vec::new());
             };
-            if !is_test_file_path(path) {
+            if !is_test_path(path) {
                 return Ok(Vec::new());
             }
             let Some(new_content) = args.get("content").and_then(Value::as_str) else {
@@ -550,7 +589,7 @@ pub fn detect_tool_test_tampering(
             let Some(old_content) = read_existing(path) else {
                 return Ok(Vec::new());
             };
-            Ok(detect_test_assertion_tampering(path, &old_content, new_content)
+            Ok(detect_test_assertion_tampering_with(path, &old_content, new_content, is_test_path)
                 .into_iter()
                 .collect())
         }
@@ -562,14 +601,14 @@ pub fn detect_tool_test_tampering(
             else {
                 return Ok(Vec::new());
             };
-            if !is_test_file_path(path) {
+            if !is_test_path(path) {
                 return Ok(Vec::new());
             }
             let Some(old_content) = read_existing(path) else {
                 return Ok(Vec::new());
             };
             let new_content = preview_hashline_edit(&old_content, args)?;
-            Ok(detect_test_assertion_tampering(path, &old_content, &new_content)
+            Ok(detect_test_assertion_tampering_with(path, &old_content, &new_content, is_test_path)
                 .into_iter()
                 .collect())
         }
@@ -582,7 +621,7 @@ pub fn detect_tool_test_tampering(
                 .and_then(Value::as_u64)
                 .map(|n| n as usize)
                 .unwrap_or(1);
-            detect_apply_patch_test_tampering(patch_text, strip_prefix)
+            detect_apply_patch_test_tampering_with(patch_text, strip_prefix, is_test_path)
         }
         _ => Ok(Vec::new()),
     }
```

```diff
--- a/crates/plugins/src/m10_safety_guard/guards.rs
+++ b/crates/plugins/src/m10_safety_guard/guards.rs
@@ -9,7 +9,9 @@ use qioqio_core::{
     EventPayload, HookStage, PluginContext, Tool, ToolCallSpec, ToolContext, ToolOutput, ToolSpec,
 };
 use qioqio_sandbox::net_proxy_guard::format_harness_policy_block;
-use qioqio_tools::test_guard::{TestTamperFinding, detect_tool_test_tampering};
+use qioqio_tools::test_guard::{
+    TestTamperFinding, detect_tool_test_tampering_with, is_test_file_path,
+};
 use serde_json::{Value, json};
 
 use super::{
@@ -121,8 +123,33 @@ impl SafetyGuardPlugin {
             None
         };
 
+        // Classify on the *resolved* location as well as the spelling: `alias -> tests` must not
+        // hide a test file from the guard.
+        let is_test_path = |raw: &str| -> bool {
+            if is_test_file_path(raw) {
+                return true;
+            }
+            let p = Path::new(raw);
+            [
+                (&tool_ctx.work_dir, canon_wd.as_deref()),
+                (&ctx.workspace_root, canon_ws.as_deref()),
+            ]
+            .into_iter()
+            .any(|(base, canon_base)| {
+                let candidate = if p.is_absolute() { p.to_path_buf() } else { base.join(p) };
+                canonicalize_with_nonexistent_tail(&candidate)
+                    .ok()
+                    .zip(canon_base)
+                    .is_some_and(|(canon, root)| {
+                        canon.starts_with(root)
+                            && canon.strip_prefix(root).is_ok_and(is_test_file_path)
+                    })
+            })
+        };
+
         let mut findings: Vec<TestTamperFinding> =
-            detect_tool_test_tampering(&call.name, &call.arguments, read_existing).map_err(
+            detect_tool_test_tampering_with(&call.name, &call.arguments, read_existing, &is_test_path)
+                .map_err(
                 |e| {
                     CoreError::SafetyViolation(format_harness_policy_block(&format!(
                         "test tamper check failed: {e}"
```

#### RT-PLUGIN-05 · `bb_record_attempt` 硬编码关闭证据校验 → 伪造 `HardClosed` 毒丸冻结靶标
- ① 位置：`crates/plugins/src/m04_state_blackboard/tools_ledger.rs:269-273`（`opts.enforce_evidence_events = false;` 且不传 event log）；工具描述却写 “with event verification”（`:256`）。
- ② 触发与危害：`expose_ledger_tools = true` 时，模型调用 `bb_record_attempt { grade: "hard_closed", evidence_event_id: "no-such-event" }` 被原样记录；此后 `(target, vector)` 对所有 Agent 冻结（`blocked by HardClosed evidence`）。插件自身的 `record_attempt` API 会拒绝同一伪造（对照通过），只有模型直接调用的工具放行——认识论黑板失去“证据”约束。
- ③ 复现：`plugins/tests/redteam_confirmed_bugs.rs::bug_plugin_05_bb_record_attempt_accepts_forged_hard_closed_evidence`。
- ④ 修复 Diff（fail-closed：删除硬编码放宽。该工具没有绑定 event log，在默认 `enforce_evidence_events = true` 下不可验证的尝试被拒绝；若后续给工具注入 `Arc<dyn EventLog>`，走与 `bb_write` 相同的校验即可恢复可用性）：

```diff
--- a/crates/plugins/src/m04_state_blackboard/tools_ledger.rs
+++ b/crates/plugins/src/m04_state_blackboard/tools_ledger.rs
@@ -266,10 +266,10 @@ impl Tool for BbRecordAttemptTool {
 
     async fn execute(&self, args: Value, ctx: &ToolContext) -> CoreResult<ToolOutput> {
         let req = parse_attempt_request_from_args(&args, None, ctx.agent_id.clone())?;
-        let mut opts = self.options.clone();
-        opts.enforce_evidence_events = false;
+        // No event log is bound to this tool, so never downgrade the operator's evidence policy:
+        // with `enforce_evidence_events` (the default) an unverifiable attempt is refused.
         let outcome =
-            record_attempt_with_options(self.store.as_ref(), None, &opts, &self.ledger_mutex, req)
+            record_attempt_with_options(self.store.as_ref(), None, &self.options, &self.ledger_mutex, req)
                 .await?;
         let rendered = serde_json::to_string_pretty(&outcome)?;
         if outcome.deduplicated_or_blocked {
```

#### RT-PLUGIN-06 · M11 `ConcurrencyGate` 锁序反转 → 子代理集群永久死锁
- ① 位置：`crates/plugins/src/m11_multi_agent_orchestrator/delegate.rs:160-181`（`run_gated`：限流分支 `:163-169` 先锁 `serial_mutex` 再取信号量许可；非限流分支 `:170-181` 先取许可再锁 `serial_mutex`）。
- ② 触发与危害：槽位占满、有 worker 排队时，任一 429 让共享 tracker 翻转；新 worker 走限流分支持有互斥锁等许可，排队的旧 worker 拿到释放的许可后等互斥锁 → AB/BA 死锁，**整个子代理集群永久挂起**，门控等待没有任何超时覆盖。默认 `rate_limit_serialize_threshold = 1`，一次 429 即可触发。
- ③ 复现：`plugins/tests/redteam_confirmed_bugs.rs::bug_plugin_06_m11_concurrency_gate_lock_order_inversion_deadlocks_the_swarm`（6/6 次确定性复现）。
- ④ 修复 Diff（所有调用方统一锁序：先许可后互斥）：

```diff
--- a/crates/plugins/src/m11_multi_agent_orchestrator/delegate.rs
+++ b/crates/plugins/src/m11_multi_agent_orchestrator/delegate.rs
@@ -157,28 +157,20 @@ impl ConcurrencyGate {
         Fut: Future<Output = CoreResult<T>>,
     {
         let mut serialized = false;
-        let _serial_guard: Option<tokio::sync::MutexGuard<'_, ()>>;
-        let _sem_permit: OwnedSemaphorePermit;
-
-        if self.tracker.is_rate_limited(self.threshold) {
-            serialized = true;
-            _serial_guard = Some(self.serial_mutex.lock().await);
-            _sem_permit = Arc::clone(&self.parallel_sem)
-                .acquire_owned()
-                .await
-                .map_err(|_| CoreError::plugin(PLUGIN_ID, "concurrency semaphore closed"))?;
-        } else {
-            _sem_permit = Arc::clone(&self.parallel_sem)
-                .acquire_owned()
-                .await
-                .map_err(|_| CoreError::plugin(PLUGIN_ID, "concurrency semaphore closed"))?;
+        // One lock order for every caller (permit, then serial mutex): the previous branches
+        // acquired them in opposite orders and deadlocked the whole swarm once a 429 flipped the
+        // shared tracker while workers were queued on the semaphore.
+        let _sem_permit: OwnedSemaphorePermit = Arc::clone(&self.parallel_sem)
+            .acquire_owned()
+            .await
+            .map_err(|_| CoreError::plugin(PLUGIN_ID, "concurrency semaphore closed"))?;
+        let _serial_guard: Option<tokio::sync::MutexGuard<'_, ()>> =
             if self.tracker.is_rate_limited(self.threshold) {
                 serialized = true;
-                _serial_guard = Some(self.serial_mutex.lock().await);
+                Some(self.serial_mutex.lock().await)
             } else {
-                _serial_guard = None;
-            }
-        }
+                None
+            };
 
         let res = fut_fn().await;
         if let Err(ref err) = res
```

#### RT-DAEMON-01 · 出站脱敏只看 JSON 值不看键 → 键名承载的密钥原样外泄
- ① 位置：`crates/daemon/src/protocol.rs:142-146`（`OutboundRedactor::redact_value` 默认实现，`Object` 分支仅遍历 `values_mut()`）；`:192-212`（`DefaultSecretRedactor` 的文本正则，`key[:=]value` 形态遇 JSON 引号即失配）；调用链 `:152`（`redact_server_frame`）→ `:328-331`（`encode_server_frame_inline`，NDJSON / WebSocket / webhook 共用）。
- ② 触发与危害：LLM tool-call 参数 `{"password": "...", "api_key": "...", "env": {"GITHUB_TOKEN": "..."}}` 或事件 metadata `{"token": "..."}` 被记录为 `tool_calls` 事件后，随 `EventDelta` 原样发往所有已 attach 客户端与 webhook 端点；自由文本 `password=...` 却会被脱敏（对照通过）。
- ③ 复现：`daemon/tests/redteam_confirmed_bugs.rs::bug_daemon_01_secrets_stored_as_the_value_of_a_sensitive_json_key_escape_redaction`、`::bug_daemon_01b_keyed_secret_in_a_tool_call_reaches_attached_clients_verbatim`（线上字节：`"arguments":{"command":"true","password":"hunter2hunter2"}`）。
- ④ 修复 Diff（敏感键下的值整体替换；文本正则容忍 JSON 引号；新增 URL userinfo 与 `curl -u` 两种凭据形态）：

```diff
--- a/crates/daemon/src/protocol.rs
+++ b/crates/daemon/src/protocol.rs
@@ -140,8 +140,16 @@ pub trait OutboundRedactor: Send + Sync {
                 }
             }
             Value::Object(map) => {
-                for val in map.values_mut() {
-                    self.redact_value(val);
+                for (key, val) in map {
+                    // A secret filed under a sensitive key is scrubbed wholesale: the `key=value`
+                    // text patterns never see the key once it is JSON-quoted on the wire.
+                    if !matches!(val, Value::Null | Value::Bool(_) | Value::Number(_))
+                        && is_sensitive_json_key(key)
+                    {
+                        *val = Value::String("[REDACTED]".to_owned());
+                    } else {
+                        self.redact_value(val);
+                    }
                 }
             }
             Value::Null | Value::Bool(_) | Value::Number(_) => {}
@@ -156,6 +164,24 @@ pub trait OutboundRedactor: Send + Sync {
     }
 }
 
+/// `true` for object keys that name a credential (`password`, `api_key`, `auth_token`,
+/// `GITHUB_TOKEN`, `client_secret`, ...), compared on their alphanumeric lowercase form.
+fn is_sensitive_json_key(key: &str) -> bool {
+    const EXACT: [&str; 7] = [
+        "password", "passwd", "apikey", "token", "authorization", "secret", "credentials",
+    ];
+    const SUFFIX: [&str; 8] = [
+        "password", "passwd", "apikey", "token", "secret", "credential", "credentials",
+        "privatekey",
+    ];
+    let norm: String = key
+        .chars()
+        .filter(char::is_ascii_alphanumeric)
+        .map(|c| c.to_ascii_lowercase())
+        .collect();
+    EXACT.contains(&norm.as_str()) || SUFFIX.iter().any(|s| norm.ends_with(s))
+}
+
 /// Default pattern-and-literal outbound secret redactor.
 #[derive(Clone, Debug)]
 pub struct DefaultSecretRedactor {
@@ -189,7 +215,7 @@ impl DefaultSecretRedactor {
         sorted.sort_by_key(|s| std::cmp::Reverse(s.len()));
         sorted.dedup();
 
-        let raw_patterns: [(&str, &str); 7] = [
+        let raw_patterns: [(&str, &str); 9] = [
             (
                 r"-----BEGIN [A-Z ]*PRIVATE KEY-----[\s\S]*?-----END [A-Z ]*PRIVATE KEY-----",
                 "[REDACTED_PRIVATE_KEY]",
@@ -205,10 +231,15 @@ impl DefaultSecretRedactor {
                 r"(?i)(bearer\s+)[A-Za-z0-9._~+/=-]{16,}",
                 "${1}[REDACTED]",
             ),
+            // The key may be JSON-quoted on the wire (`"api_key": "..."`): tolerate the quote.
             (
-                r#"(?i)((?:api[_-]?key|access[_-]?token|auth[_-]?token|secret[_-]?key|client[_-]?secret|password|passwd|token)\s*[:=]\s*["']?)([A-Za-z0-9._~+/=-]{12,})"#,
+                r#"(?i)((?:api[_-]?key|access[_-]?token|auth[_-]?token|secret[_-]?key|client[_-]?secret|password|passwd|token)["']?\s*[:=]\s*["']?)([A-Za-z0-9._~+/=-]{12,})"#,
                 "${1}[REDACTED]",
             ),
+            // Credentials in a URL userinfo (`postgres://app:pass@db`, `https://admin:pw@host`).
+            (r#"(?i)\b([a-z][a-z0-9+.-]*://)[^/\s:@"']+:[^/\s@"']+@"#, "${1}[REDACTED]@"),
+            // `curl -u user:pass` / `--user user:pass`.
+            (r#"(?i)(\s(?:-u|--user)\s+)[^\s"':]+:[^\s"']+"#, "${1}[REDACTED]"),
         ];
 
         let patterns = raw_patterns
```

### 2.2 Medium

#### RT-PLUGIN-03 · `.aiignore` 边界文件本身可被模型无审批擦除
- ① 位置：`crates/plugins/src/m10_safety_guard/path_guard.rs:20-25`（`AI_IGNORE_FILES`）、`:156-158`（`default_sensitive_file_globs` 不含忽略文件，写保护只覆盖 `tests/` 篡改与敏感 glob）。
- ② 触发与危害：提示注入的模型一次 `write .aiignore ""`（0 次 HITL）即抹掉操作者设定的 AI-ignore 边界，随后 `private/plan.md` 可读。
- ③ 复现：`plugins/tests/redteam_confirmed_bugs.rs::bug_plugin_03_aiignore_boundary_can_be_erased_by_the_model_without_approval`。
- ④ 修复 Diff（忽略边界文件并入敏感文件默认 glob：M10 对其读写一律 `[HARNESS_POLICY_BLOCK…]`）：

```diff
--- a/crates/plugins/src/m10_safety_guard/path_guard.rs
+++ b/crates/plugins/src/m10_safety_guard/path_guard.rs
@@ -155,6 +155,11 @@ impl AiIgnoreRules {
 
 pub fn default_sensitive_file_globs() -> Vec<String> {
     [
+        // The AI-ignore boundary files are operator policy, not model-writable state.
+        "**/.aiignore",
+        "**/.claudeignore",
+        "**/.cursorignore",
+        "**/.aiderignore",
         "**/.env",
         "**/.env.*",
         "**/*.pem",
```

#### RT-PLUGIN-04 · 脱敏器只认 `Bearer`：`Authorization: Basic` 与 URL 内嵌口令进入事件日志与模型上下文
- ① 位置：`crates/plugins/src/m10_safety_guard/redaction.rs:74`（`secret_regexes`，定义于 `:70-75`，仅 `Authorization:\s*Bearer\s+`，无 userinfo 模式）。
- ② 触发与危害：`curl -u` / `.netrc` / HTTP 调试输出中的 `Authorization: Basic <b64>`、`https://admin:hunter2hunter2@db/x` 原样进入工具输出、事件日志、模型上下文。
- ③ 复现：`plugins/tests/redteam_confirmed_bugs.rs::bug_plugin_04_redactor_leaks_basic_auth_and_url_credentials`。
- ④ 修复 Diff：

```diff
--- a/crates/plugins/src/m10_safety_guard/redaction.rs
+++ b/crates/plugins/src/m10_safety_guard/redaction.rs
@@ -71,7 +71,8 @@ impl Redactor {
             r"sk-[A-Za-z0-9_-]{16,}", r"sk-ant-[A-Za-z0-9_-]{16,}", r"ghp_[A-Za-z0-9]{20,}",
             r"AKIA[0-9A-Z]{16}", r"AIza[0-9A-Za-z_-]{30,}",
             r"-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----[\s\S]*?-----END [A-Z0-9 ]*PRIVATE KEY-----",
-            r"(?i)(?:Authorization:\s*Bearer\s+|api_key=|password=|secret=)\S+",
+            r"(?i)(?:Authorization:\s*(?:Bearer|Basic|Token|Digest)\s+|api_key=|password=|secret=)\S+",
+            r#"(?i)\b[a-z][a-z0-9+.-]*://[^/\s:@"']+:[^/\s@"']+@"#,
         ].into_iter().filter_map(|p| Regex::new(p).ok()).collect();
         let mut init = Vec::new();
         for s in extra_literals {
```

#### RT-TOOLS-01 · `read` 工具无条件整文件读入内存：256 MiB 文件读 1 行消耗 1022 MiB 峰值 RSS
- ① 位置：`crates/tools/src/fs_tools.rs:571-577`（`fs::read` → `String::from_utf8` → `split_logical_lines` 在应用 `offset`/`limit` 之前对整文件完成，且整行无论多长都作为 `ToolOutput` 返回）。
- ② 触发与危害：读取工作区内任意大文件（数据集 / 日志 / core dump）的一行，内存峰值 ≈ 4× 文件大小，268 MB 的单行进入模型上下文与事件日志；多 GiB 文件直接 OOM 击杀 harness。
- ③ 复现：`tools/tests/redteam_confirmed_bugs.rs::bug_tool_01_read_tool_loads_the_whole_file_no_matter_how_small_the_window_is`（实测 `growth_mib = 1022`，`ToolOutput` 268 435 466 字节）。
- ④ 修复 Diff（流式读取：只保留请求窗口；单行上限 16 KiB，超出部分只参与哈希、分块丢弃；`total_lines` 与输出格式/元数据/`hashline_edit` 哈希语义保持不变）：

```diff
--- a/crates/tools/src/fs_tools.rs
+++ b/crates/tools/src/fs_tools.rs
@@ -1,6 +1,6 @@
 use std::collections::{BTreeMap, HashMap};
 use std::fs;
-use std::io::Write;
+use std::io::{self, BufRead, Read, Write};
 use std::path::{Component, Path, PathBuf};
 
 use async_trait::async_trait;
@@ -21,6 +21,112 @@ pub fn compute_line_hash(line: &str) -> String {
     hex[..LINE_HASH_LEN].to_owned()
 }
 
+/// Longest prefix of a single line that `read` keeps; the rest of the line is dropped.
+const MAX_READ_LINE_BYTES: usize = 16 * 1024;
+// Same constants as `qioqio_core::fnv1a_hex`, folded incrementally below.
+const FNV_OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
+const FNV_PRIME: u64 = 0x0100_0000_01b3;
+
+/// One logical line streamed by `read`; the kept bytes live in the caller's buffer.
+struct StreamedLine {
+    /// `true` when the line was longer than [`MAX_READ_LINE_BYTES`] and was cut.
+    capped: bool,
+    /// FNV-1a of the *whole* line (line ending excluded), so `hashline_edit` keeps addressing a
+    /// long line by the same hash `read` shows.
+    hash: String,
+}
+
+fn fnv1a_fold(mut hash: u64, bytes: &[u8]) -> u64 {
+    for &b in bytes {
+        hash ^= u64::from(b);
+        hash = hash.wrapping_mul(FNV_PRIME);
+    }
+    hash
+}
+
+/// Folds `bytes` into the line hash, deferring a `\r` until it is known not to start a `\r\n`
+/// ending. Returns the index of the `\n` that ended the line, if `bytes` contains it.
+fn fold_line_bytes(hash: &mut u64, pending_cr: &mut bool, bytes: &[u8]) -> Option<usize> {
+    for (i, &b) in bytes.iter().enumerate() {
+        if b == b'\n' {
+            return Some(i);
+        }
+        if *pending_cr {
+            *hash = fnv1a_fold(*hash, b"\r");
+        }
+        *pending_cr = b == b'\r';
+        if !*pending_cr {
+            *hash = fnv1a_fold(*hash, &[b]);
+        }
+    }
+    None
+}
+
+/// Reads one `\n`-terminated logical line into `buf` (line ending stripped), keeping at most
+/// [`MAX_READ_LINE_BYTES`] of it; the rest of an over-long line only feeds the hash and is
+/// discarded in bounded chunks. Returns `Ok(None)` at end of file.
+fn read_bounded_line<R: io::BufRead>(
+    reader: &mut R,
+    buf: &mut Vec<u8>,
+) -> io::Result<Option<StreamedLine>> {
+    buf.clear();
+    let kept = reader
+        .by_ref()
+        .take(MAX_READ_LINE_BYTES as u64)
+        .read_until(b'\n', buf)?;
+    if kept == 0 {
+        return Ok(None);
+    }
+    if buf.last() == Some(&b'\n') {
+        buf.pop();
+        if buf.last() == Some(&b'\r') {
+            buf.pop();
+        }
+    }
+    if buf.len() == MAX_READ_LINE_BYTES
+        && buf.last() == Some(&b'\r')
+        && reader.fill_buf()?.first() == Some(&b'\n')
+    {
+        // A `\r\n` ending straddled the cap.
+        reader.consume(1);
+        buf.pop();
+    }
+    let mut hash = FNV_OFFSET_BASIS;
+    let mut pending_cr = false;
+    fold_line_bytes(&mut hash, &mut pending_cr, buf);
+    let mut capped = false;
+    if buf.len() == MAX_READ_LINE_BYTES {
+        // The line may run past the cap: drain it without ever buffering it.
+        let mut extra = 0usize;
+        let mut chunk = [0u8; 64 * 1024];
+        loop {
+            let n = reader.read(&mut chunk)?;
+            if n == 0 {
+                break;
+            }
+            let was_pending_cr = pending_cr;
+            match fold_line_bytes(&mut hash, &mut pending_cr, &chunk[..n]) {
+                // A `\r\n` ending (possibly split across chunks) is not content.
+                Some(lf) => {
+                    let eol_cr = (lf > 0 && chunk[lf - 1] == b'\r') || (lf == 0 && was_pending_cr);
+                    extra = extra.saturating_add(lf).saturating_sub(usize::from(eol_cr));
+                    break;
+                }
+                None => extra += n,
+            }
+        }
+        capped = extra > 0;
+    }
+    if pending_cr {
+        hash = fnv1a_fold(hash, b"\r");
+    }
+    let hash = format!("{hash:016x}");
+    Ok(Some(StreamedLine {
+        capped,
+        hash: hash[..LINE_HASH_LEN].to_owned(),
+    }))
+}
+
 pub(crate) fn build_object_schema(
     properties: Vec<(&str, Value)>,
     required: &[&str],
@@ -568,14 +674,31 @@ impl Tool for ReadTool {
             .into());
         }
 
-        let bytes = fs::read(&resolved)?;
-        let content = String::from_utf8(bytes).map_err(|_| ToolError::InvalidInput {
+        // Stream the file instead of `fs::read`: only the requested window is ever held in
+        // memory, so a multi-GiB file or a pathological single line cannot OOM the harness.
+        // `total_lines` stays exact because every line is still walked.
+        let mut reader = io::BufReader::with_capacity(256 * 1024, fs::File::open(&resolved)?);
+        let binary_err = || ToolError::InvalidInput {
             tool: "read".to_owned(),
             message: format!("'{}' is not valid UTF-8 (binary file)", parsed.path),
-        })?;
-
-        let (lines, _, _) = split_logical_lines(&content);
-        let total_lines = lines.len();
+        };
+        let mut buf: Vec<u8> = Vec::new();
+        let mut window: Vec<(usize, String, String, bool)> = Vec::new();
+        let mut total_lines = 0usize;
+        while let Some(StreamedLine { capped, hash }) = read_bounded_line(&mut reader, &mut buf)? {
+            total_lines += 1;
+            let text = match std::str::from_utf8(&buf) {
+                Ok(text) => text,
+                // The per-line cap may have cut through a multi-byte char: keep the complete prefix.
+                Err(e) if capped && e.error_len().is_none() => {
+                    std::str::from_utf8(&buf[..e.valid_up_to()]).unwrap_or("")
+                }
+                Err(_) => return Err(binary_err().into()),
+            };
+            if total_lines >= offset && total_lines < offset.saturating_add(limit) {
+                window.push((total_lines, hash, text.to_owned(), capped));
+            }
+        }
         if total_lines == 0 {
             return Ok(ToolOutput::ok("[empty file: 0 lines]")
                 .with_metadata("path", json!(resolved.display().to_string()))
@@ -597,13 +720,16 @@ impl Tool for ReadTool {
         }
 
         let start_idx = offset - 1;
-        let end_idx = start_idx.saturating_add(limit).min(total_lines);
+        let end_idx = start_idx + window.len();
         let truncated = end_idx < total_lines;
 
-        let mut out_lines = Vec::with_capacity(end_idx - start_idx + 1);
-        for (idx, line) in lines[start_idx..end_idx].iter().enumerate() {
-            let line_no = start_idx + idx + 1;
-            let hash = compute_line_hash(line);
+        let mut out_lines = Vec::with_capacity(window.len() + 1);
+        for (line_no, hash, line, capped) in window {
+            let line = if capped {
+                format!("{line} …[line capped at {MAX_READ_LINE_BYTES} bytes]")
+            } else {
+                line
+            };
             out_lines.push(format!("{line_no}:{hash}| {line}"));
         }
         if truncated {
```

#### RT-ADAPT-01 · ACP 权限闸门对 `tool_kind` 精确大小写匹配：`Execute`/`EDIT`/` delete` 被自动放行
- ① 位置：`crates/adapters/src/acp.rs:980-984`（`matches!(view.tool_kind.as_deref(), Some("edit" | …))` 精确匹配）；`:1073`（仅 `"read" | "search"` 精确匹配）；默认策略使用点 `:2682-2686`（`ApproveSafeOnly` → `is_safe_permission_request` 为真即 `Approve`）。
- ② 触发与危害：外部 ACP Agent 显式声明变更种类但改写大小写/加空白，再配一个无害标题（`List files`/`Read config`/`search TODO`），即跳过硬阻断、命中安全词、**无需操作者确认自动批准**。
- ③ 复现：`adapters/tests/redteam_confirmed_bugs.rs::bug_adapt_01_declared_mutating_tool_kind_with_different_case_or_padding_is_auto_approved`。
- ④ 修复 Diff（种类 `trim + to_ascii_lowercase` 后比较；未知种类 fail-closed，交给操作者）：

```diff
--- a/crates/adapters/src/acp.rs
+++ b/crates/adapters/src/acp.rs
@@ -977,8 +977,15 @@ fn raw_input_has_command_keys(raw_input: Option<&Value>) -> bool {
 }
 
 pub fn is_safe_permission_request(view: &AcpPermissionRequest) -> bool {
+    // Compare the declared kind case-insensitively: `Execute`, `EDIT` or ` delete` are the same
+    // mutation as their canonical spelling and must hit the hard block below.
+    let declared_kind = view
+        .tool_kind
+        .as_deref()
+        .map(|k| k.trim().to_ascii_lowercase())
+        .filter(|k| !k.is_empty());
     if matches!(
-        view.tool_kind.as_deref(),
+        declared_kind.as_deref(),
         Some("edit" | "delete" | "move" | "execute" | "fetch" | "switch_mode")
     ) {
         return false;
@@ -1070,9 +1077,14 @@ pub fn is_safe_permission_request(view: &AcpPermissionRequest) -> bool {
         return false;
     }
 
-    if matches!(view.tool_kind.as_deref(), Some("read" | "search")) {
+    if matches!(declared_kind.as_deref(), Some("read" | "search")) {
         return true;
     }
+    // Any other *declared* kind is neither a known mutation nor a known read: fail closed and
+    // let the operator decide instead of leaning on the title keywords alone.
+    if declared_kind.is_some() {
+        return false;
+    }
 
     let safe_keywords = [
         "read",
```

#### RT-CLI-01 · NL 设置 Diff 弹窗在 6~9 行终端上 `clamp(8, 6)` Panic
- ① 位置：`crates/cli/src/interactive/palette_render.rs:440-442`（`.clamp(8, area.height.saturating_sub(2).max(6))`，守卫仅 `area.height < 6`）。
- ② 触发与危害：终端 ≥ 20 列且 6~9 行（tmux 分屏常见）时触发 `/settings` 自然语言确认 → `min > max. min = 8, max = 6` Panic，整个 TUI 进程崩溃。
- ③ 复现：`cli/tests/redteam_confirmed_bugs.rs::bug_cli_01_nl_diff_modal_panics_on_6_to_9_row_terminals`（20/40/80/120 列 × 6/7/8/9 行全部 Panic 于 `palette_render.rs:442:10`）。
- ④ 修复 Diff（上限不小于 1、下限不超过上限：短窗格仍渲染，只是压缩到可容纳高度）：

```diff
--- a/crates/cli/src/interactive/palette_render.rs
+++ b/crates/cli/src/interactive/palette_render.rs
@@ -437,9 +437,11 @@ pub fn render_nl_diff_modal(
         .max(40)
         .min(u32::from(area.width.saturating_sub(2).max(1)));
     let modal_w = u16::try_from(w).unwrap_or(area.width);
+    // Keep `min <= max` on short panes (6..9 rows): never ask for more rows than fit.
+    let max_h = area.height.saturating_sub(2).max(1);
     let modal_h = u16::try_from(diff.changes.len() * 2 + 6)
         .unwrap_or(14)
-        .clamp(8, area.height.saturating_sub(2).max(6));
+        .clamp(8.min(max_h), max_h);
     let x = area.x.saturating_add(area.width.saturating_sub(modal_w) / 2);
     let y = area.y.saturating_add(area.height.saturating_sub(modal_h) / 2);
     let rect = Rect::new(x, y, modal_w, modal_h);
```

#### RT-CLI-02 · `@file` 补全在多字节空白后 Panic（`byte index … is not a char boundary`）
- ① 位置：`crates/cli/src/interactive/file_picker.rs:126-129`（`rfind(char::is_whitespace).map_or(0, |idx| idx + 1)`，NBSP/全角空格/U+2028 占 2~3 字节）。
- ② 触发与危害：plain REPL 中粘贴含 NBSP 的网页/Office 文本后对 `@src/ma` 按 Tab → `&slice[token_start..]` Panic；输入驱动线程崩溃，REPL 以 EOF 退出。
- ③ 复现：`cli/tests/redteam_confirmed_bugs.rs::bug_cli_02_file_token_completion_panics_after_multibyte_whitespace`（`file_picker.rs:129:23`：`inside '\u{a0}'` / `'\u{3000}'` / `'\u{2028}'`）。
- ④ 修复 Diff：

```diff
--- a/crates/cli/src/interactive/file_picker.rs
+++ b/crates/cli/src/interactive/file_picker.rs
@@ -125,7 +132,8 @@ pub fn complete_at_file_token(
     let slice = &line[..safe_pos];
     let token_start = slice
         .rfind(char::is_whitespace)
-        .map_or(0, |idx| idx + 1);
+        // NBSP / U+3000 / U+2028 are 2-3 bytes wide: step over the whole char, not one byte.
+        .map_or(0, |idx| idx + slice[idx..].chars().next().map_or(0, char::len_utf8));
     let token = &slice[token_start..];
     let needle = token.strip_prefix('@')?;
     let needle_lower = needle.to_ascii_lowercase();
```

#### RT-CLI-03 · `ask_user` 默认项压过用户高亮选项：选 `no` 提交 `yes`
- ① 位置：`crates/cli/src/interactive/hitl.rs:98-106`（`submit_ask_user`：空答案时 `default_option` 优先于 `selected_option`）；`:43-47`（高亮初始为 `Some(0)`，与默认项无关）。
- ② 触发与危害：HITL 确认框中按 ↓ 高亮 `[2:no]` 回车，实际提交默认项 `yes`——人机确认决策被静默反转。
- ③ 复现：`cli/tests/redteam_confirmed_bugs.rs::bug_cli_03_ask_user_default_option_overrides_highlighted_selection`。
- ④ 修复 Diff（高亮项优先；高亮初始落在列出的默认项上，保证“直接回车 = 默认”不变；默认项不在列表中时初始无高亮，回车仍提交默认）：

```diff
--- a/crates/cli/src/interactive/hitl.rs
+++ b/crates/cli/src/interactive/hitl.rs
@@ -40,10 +40,12 @@ impl PendingHitlModal {
         request: AskUserRequest,
         reply: oneshot::Sender<AskUserResponse>,
     ) -> Self {
-        let selected_option = if request.options.is_empty() {
-            None
-        } else {
-            Some(0)
+        // Start the highlight on the listed default option, so Enter-without-typing submits the
+        // default whether or not it is listed first, and an Up/Down move is what gets submitted.
+        let selected_option = match request.default_option.as_deref() {
+            Some(def) => request.options.iter().position(|opt| opt == def),
+            None if request.options.is_empty() => None,
+            None => Some(0),
         };
         Self::AskUser {
             request,
@@ -97,12 +99,13 @@ impl PendingHitlModal {
         let trimmed = answer.trim();
         let chosen = if !trimmed.is_empty() {
             answer.trim_end_matches(['\r', '\n']).to_owned()
-        } else if let Some(def) = &request.default_option {
-            def.clone()
         } else if let Some(idx) = *selected_option
             && let Some(opt) = request.options.get(idx)
         {
+            // The option the operator highlighted outranks the request's default.
             opt.clone()
+        } else if let Some(def) = &request.default_option {
+            def.clone()
         } else {
             return Err("Enter an answer or press Esc to cancel.".to_owned());
         };
```

#### RT-CLI-05 · `>32 KiB` 的中文/Emoji 文件被静默丢弃，不附加、无提示
- ① 位置：`crates/cli/src/interactive/file_picker.rs:94-97`（原始字节切片后 `from_utf8` 失败即 `continue`）。
- ② 触发与危害：`@big_zh.md`（32768 % 3 == 2，必然切在字符中间）完全不附加，模型看不到用户引用的文件，用户也得不到任何反馈。
- ③ 复现：`cli/tests/redteam_confirmed_bugs.rs::bug_cli_05_expand_at_file_references_drops_non_ascii_files_over_32kib`。
- ④ 修复 Diff（仅当切口落在多字节字符中间时回退到最后一个完整字符；真正的二进制文件仍跳过）：

```diff
--- a/crates/cli/src/interactive/file_picker.rs
+++ b/crates/cli/src/interactive/file_picker.rs
@@ -91,8 +91,15 @@ pub fn expand_at_file_references(workdir: &Path, input: &str) -> String {
             continue;
         };
         let truncated = bytes.len() > DEFAULT_MAX_ATTACH_BYTES;
-        let slice = &bytes[..bytes.len().min(DEFAULT_MAX_ATTACH_BYTES)];
-        let Ok(text) = std::str::from_utf8(slice) else {
+        let max = bytes.len().min(DEFAULT_MAX_ATTACH_BYTES);
+        // The size cap must not cut through a multi-byte char: back the cut off to the last
+        // complete char instead of silently dropping the whole (CJK / emoji) attachment.
+        let cut = match std::str::from_utf8(&bytes[..max]) {
+            Ok(_) => max,
+            Err(e) if truncated && e.error_len().is_none() => e.valid_up_to(),
+            Err(_) => continue,
+        };
+        let Ok(text) = std::str::from_utf8(&bytes[..cut]) else {
             continue;
         };
         attached.push((cleaned.to_owned(), text.to_owned(), truncated));
```

### 2.3 Low

#### RT-PLUGIN-01 · M13 cargo 摘要 `passed_total += n` 无检查加法：伪造结果行溢出 Panic
- ① 位置：`crates/plugins/src/m13_output_compressor/dehydrator.rs:133`（`passed_total += n`；`ignored_total += n` 同理 `:137`）。
- ② 触发与危害：沙箱内代码（测试二进制/构建脚本）打印 `test result: ok. 18446744073709551615 passed; 1 passed; …`，debug 构建下 `attempt to add with overflow` Panic 击穿插件；release 下回绕成错误的 `0 passed` 摘要。
- ③ 复现：`plugins/tests/redteam_confirmed_bugs.rs::bug_plugin_01_m13_cargo_summary_panics_on_forged_result_line`。
- ④ 修复 Diff：

```diff
--- a/crates/plugins/src/m13_output_compressor/dehydrator.rs
+++ b/crates/plugins/src/m13_output_compressor/dehydrator.rs
@@ -130,11 +130,11 @@ fn dehydrate_cargo(raw: &str, ok: bool, exit_code: Option<i32>) -> String {
                 if let Some(num) = p.strip_suffix(" passed")
                     && let Ok(n) = num.trim().parse::<usize>()
                 {
-                    passed_total += n;
+                    passed_total = passed_total.saturating_add(n);
                 } else if let Some(num) = p.strip_suffix(" ignored")
                     && let Ok(n) = num.trim().parse::<usize>()
                 {
-                    ignored_total += n;
+                    ignored_total = ignored_total.saturating_add(n);
                 }
             }
         }
```

#### RT-CLI-04 · 粘贴 Pill 展开按“全文本首次出现”重锚，负载含另一 Pill 标签时错位
- ① 位置：`crates/cli/src/interactive/paste_pill.rs:105-109`（逐个 Pill 在**已展开**的文本上 `find`）。
- ② 触发与危害：Pill A 的原始文本含 Pill B 的标签文本（如回贴早先 qioqio 终端捕获）时，B 的标签在 A 展开后的文本内被先命中替换：B 的真实占位符残留为字面量，B 的负载落在错误位置，提交的提示词被破坏。
- ③ 复现：`cli/tests/redteam_confirmed_bugs.rs::bug_cli_04_paste_pill_expansion_mis_anchors_when_payload_contains_a_pill_label`。
- ④ 修复 Diff（全部 Pill 先在**未展开**的缓冲区上定位，再从后往前拼接）：

```diff
--- a/crates/cli/src/interactive/paste_pill.rs
+++ b/crates/cli/src/interactive/paste_pill.rs
@@ -102,10 +102,17 @@ pub fn take_expanded_text(
 ) -> String {
     let mut text = std::mem::take(input);
     *cursor_byte = 0;
-    for pill in pills.drain(..) {
-        if let Some(pos) = text.find(&pill.display) {
-            text.replace_range(pos..pos + pill.display.len(), &pill.raw_text);
-        }
+    // Anchor every pill on the *un-expanded* buffer, then splice from the end so earlier offsets
+    // stay valid. Searching the already-expanded text let a label occurring inside another
+    // pill's payload hijack the replacement.
+    let mut anchors: Vec<(usize, &PastePill)> = pills
+        .iter()
+        .filter_map(|pill| text.find(&pill.display).map(|pos| (pos, pill)))
+        .collect();
+    anchors.sort_by_key(|(pos, _)| std::cmp::Reverse(*pos));
+    for (pos, pill) in anchors {
+        text.replace_range(pos..pos + pill.display.len(), &pill.raw_text);
     }
+    pills.clear();
     text
 }
```

---

## 3. 经暴力测试确认稳固的边界（证据）

| 模块 | 已验证边界（常驻回归证据） |
|---|---|
| `ScopedNetProxy` | `0.0.0.0/0 + ::/0` 全放行下 24 种元数据/SSRF 变体全部 403 且带 `[HARNESS_POLICY_BLOCK…]` 前缀；`add_allowed_domain("metadata.google.internal")` 等为 no-op；200 次错 Token 全 407 且 407 不回显 Token；`0177.0.0.1`/`2852039166`/`0xA9FEA9FE` 等数字写法在**解析后**地址上复核；单次放行 Token 40 并发恰好 1 条隧道；16 KiB 头部上限即时 400；Slowloris 10 s 被切断且不影响其他客户端；令牌桶/熔断器在 NaN/∞/u64::MAX 配置下不 Panic |
| `FailoverProviderPool` | 96 并发 429 风暴全部在 5 s 内终止；64 个调用在主模型挂起时被 abort 后池仍可用；控制类错误（Cancelled/Budget/HookBlocked）不转移、不冷却；流首块 429 转移 + 中途 429 转发并计数；无锁跨 `.await` |
| `JsonlTreeEventLog` | 新行任意字节处截断（含 3/4 字节字符中间）均恢复到上一条持久事件并裁剪；`.head` 指向不存在 id / 损坏 / null / 分叉尖端均按预期恢复；文件中部损坏与重复 id fail-closed 且不改写文件；手工构造的环与缺失祖先被检测；128 并发追加树一致 |
| M04 证据链（插件 API 路径） | 不存在的 `evidence_event_id` 拒绝；退出码 ≠ 0 / `is_error` / 超时 / 无结果调用 / 失败验证事件声称 `HardClosed` 全部降级为 `EnvError`；`ScopedTried` 同哈希去重、不同哈希放行；新 Fact 将 `ScopedTried` 置为 `ReopenCandidate` 且 `HardClosed` 永不重开（模型直连工具的旁路见 RT-PLUGIN-05） |
| 黑板意图锁 | 内存 / SQLite WAL / JSONL 三种存储：32 并发争抢 4 个 key 恰好 4 个赢家、非属主不能释放、过期/零租约可抢占、双实例无脑裂；`bb_claim` 工具、MCP `bb_claim_intent`、CLI `bb claim` 三条入口对 `u64::MAX` 租约全部钳制，事后 list / rival claim / release / 写入 / 重开进程均可用；直调 SQLite / JSONL 存储 API 的敌意租约在写入与加载时被消毒，旧毒库重开自愈 |
| `mux_session` | `yes` 与 8 MB `/dev/urandom` 洪泛下捕获缓冲 ≤ `max_buffer_bytes`；`kill_session`/`cleanup_all`/`Drop` 后无残留进程、无僵尸；70 KiB `send_keys` 不卡死会话；只读上下文拒绝变更动作；`cwd` 越界拒绝；tmux 后端 kill 后私有服务器与 socket 目录清理 |
| `resolve_workspace_path` / fs 工具 | 15 种越界写法（符号链接链、悬空链接、NUL、绝对路径、`up/../`）拒绝；沙箱 `denied_paths` / `writable_paths` / 只读 rootfs / GitWorktree 边界；4 个写工具的只读上下文；`offset: u64::MAX` 不溢出；CRLF 保真；畸形/多文件补丁全量回滚；本地进程输出上限不切 UTF-8 字符 |
| TUI 渲染 | 14 种终端尺寸（`1x1`…`120x40`）× 敌意 Unicode 全量渲染零 Panic；光标始终在字符边界；ratatui-core 过滤含控制字符的字素，C0/C1/ESC/OSC 52 注入永不进终端缓冲（已将该第三方防线固化为回归） |
| daemon 协议 | 4 MiB 上限、非法 UTF-8、半行、超长 JSON 数字、孤立代理项全部拒绝；64 次错 Token + 空/前缀/大小写/NUL 变体全部 `unauthorized`；`subscribe_from_seq = u64::MAX` 无溢出、无回绕；双客户端抢答同一 HITL 恰好 1 个赢家且输家收到 `hitl_failed`；广播 Lag 后以严格递增、无重复的 seq 追平头部 |
| `is_safe_permission_request`（规范拼写） | 6 种变更种类、13 种元字符、25 个执行载荷键（规范化、嵌套 ≤ 32）、45 个危险词、docker.sock/environ 全部载体均被拒绝；非拉丁/全角标题从不单独构成放行 |
| M10 洋葱链 | `code_mode` / `code_mode_batch` 内层调用经 `WrappedToolRunner` 重新经过 M10（越界读、敏感写、高风险命令均在内层被拦，HITL 提示显示真实工具名）；`script` 形式外层即被扫描；自递归、步数上限、Plan 只读、`read_only: true` 全部生效 |

---

## 4. 边界注记 / 加固建议（不计入缺陷）

以下为已验证的**设计边界**，按 AGENTS.md “锁定当前边界、不在刁钻词法上反复迭代”的策略仅记录，不修改、不计分：

- 脱敏阈值：M10 与 daemon 脱敏器的 `key=value` 模式要求值 ≥ 12 字符，短口令/短 Token 不匹配；跨多个事件帧被切分的密钥无法重组脱敏；M10 的 `is_sensitive_env_key` 不覆盖 `GOOGLE_APPLICATION_CREDENTIALS`、`*_CREDENTIALS_FILE`。
- 高风险命令正则：`rm -r -f`（分开的两个旗标）、`find -delete` 不命中；`is_transient_error` 以子串匹配（`"1500"` 含 `"500"`）可能把永久错误判为瞬态。
- `is_test_file_path` 不识别 `spec/foo_spec.rb`、`src/` 内联 `#[cfg(test)]` 模块、跨行断言体。
- `is_safe_permission_request` 在默认 `ApproveSafeOnly` 下不感知工作区，任意路径的“读”会被自动批准（含敏感文件）；标题词法可被零宽字符扰乱。
- `MuxSessionManager` 对会话数量无上限；PTY 行缓冲之外的输入被 tty 静默丢弃（70 KiB `send_keys` 只到达前 ~4 KiB）。
- `extract_target_host` / `is_cloud_metadata_ip` 未覆盖阿里云 `100.100.100.200` 与 GCP IPv6 `fd20:ce::254`。
- `complete_at_file_token` 需要调用方先规范化光标（两处生产调用方都已规范化），函数本身对字符中间偏移会 Panic（已作为契约写入回归说明）。
- **`IntentClaim::is_expired_at` 的 core 根因没有改动**（RT-CORE-01）：外围两层（入口钳制、持久化存储消毒）已让所有已发布的调用路径都到不了 Panic；只有直调 core 里 `InMemoryBlackboardStore` 并传超大租约才会触发。建议维护者择机解冻 core 应用 §2.1 的 2 行可选加固。

---

## 5. 门禁自检

三个环境，结论各不相同，分开列：

| 环境 | 含什么 | 用途 |
|---|---|---|
| A. 修复前基线 | `cffe959` + 22 个原始红队测试文件（`git archive` 导出的只读副本） | 证明 15 个缺陷在基线上确定性复现 |
| B. 修复后最终状态 | `cffe959` + 23 个修复文件 + 23 个测试文件（独立的干净 git 检出） | 证明修复有效、无回归、且不触发冻结守卫 |
| C. 共享工作树 | B 的内容 + 其它 3 个分支的未提交半成品 | 如实汇报当前工作树状态与失败归属 |

### 5.1 环境 A：修复前基线

| 门禁 | 结果 |
|---|---|
| `cargo check --workspace --all-targets` | 通过，0 警告 |
| `cargo clippy --workspace --all-targets -- -D warnings` | 通过，0 警告 |
| `cargo test --workspace` | **1376 passed / 0 failed，exit 0** |
| `QIOQIO_RUN_BUG_REPROS=1 cargo test --workspace --no-fail-fast` | **17 failed / 1359 passed，exit 101**；失败的恰为 §0 列出的 17 个 `bug_*` 用例 |

失败原因与根因逐一对应：Panic 于 `file_picker.rs:129:23`、`palette_render.rs:442:10`、`dehydrator.rs:133:21`、chrono `TimeDelta::seconds out of bounds`；其余为断言不等（如 `left: "yes"` / `right: "no"`、`Auto-approved: [...]`、`leaks: [...]`）。

> 这个副本不是 git 仓库，所以 `t4_07` 的冻结检查（`git diff --name-only`）在其中被静默跳过——这正是第一次落地时 core 改动没被发现的原因。环境 B 用真正的 git 检出补上了这个盲区。

### 5.2 环境 B：修复后最终状态（干净 git 检出）

| 门禁 | 结果 |
|---|---|
| `cargo check --workspace --all-targets` | 通过（exit 0），0 警告 |
| `cargo clippy --workspace --all-targets -- -D warnings` | 通过（exit 0），0 警告 |
| `cargo test --workspace` | **1381 passed / 0 failed，exit 0**；23 个 `redteam_*` 二进制全部执行 |
| `QIOQIO_RUN_BUG_REPROS=1 cargo test --workspace --no-fail-fast` | **0 failed / 1381 passed，exit 0**：17 个门控复现全部转绿 |
| `t4_07` 冻结守卫 | 通过：`git diff --name-only` 共 23 个文件，`crates/core/` 为 0 |
| `t4_07` 800 行上限 | 通过：我改动的受管目录文件最长 765 行（`path_guard.rs`） |
| 单文件行数 | 23 个测试 `.rs` 全部 ≤ 750（最长 709） |

### 5.3 环境 C：共享工作树（当前状态）

| 门禁 | 结果 |
|---|---|
| `cargo check --workspace --all-targets` | exit 101：报错位置 `crates/cli/tests/e2e_v070_evolution.rs`、`crates/plugins/tests/v070_evolution_tests.rs`（均为其它分支的文件；我的 46 个文件无报错） |
| `cargo clippy --workspace --all-targets -- -D warnings` | exit 101：报错位置 `crates/cli/tests/e2e_v070_evolution.rs`、`crates/plugins/tests/v070_evolution_tests.rs`（均为其它分支的文件；我的 46 个文件无报错） |
| `cargo test --workspace` | 未能运行：工作区构建被其它分支的文件阻断（见上） |
| `QIOQIO_RUN_BUG_REPROS=1 cargo test --workspace --no-fail-fast` | 未能运行：工作区构建被其它分支的文件阻断（见上） |
| 我的 23 个 `redteam_*` 测试二进制逐个运行（`QIOQIO_RUN_BUG_REPROS=1`） | **23 / 23 个二进制 exit 0；131 passed / 0 failed** |





落地方式：`git apply --check` 后原子应用；23 个文件中 14 个与最初验证过的树逐字节一致，另外 9 个（入口钳制 7 个、存储层消毒 2 个）逐 hunk 核对只含我的改动；索引未动，未 commit、未 push。我的改动与其它分支当前修改的文件、未跟踪文件均无重叠。

---

## 6. 环境说明（必须知悉）

1. **共享工作树被并行分支并发改动**：`git worktree list` 显示四个分支（`feat/wt-elite-skills`、`feat/wt-bench-driven-skills`、`feature/wt-v070-evolution`、`feature/wt-redteam-tests`）共用同一工作树。审计期间其它代理修改了 `crates/cli/src/interactive/*`、`crates/plugins/src/m02_progressive_skills/*`、`m05_context_hygiene/mod.rs`、`crates/evals/src/*`、`crates/profiles/src/{loader,schema}.rs`、`skills/smart-contract-audit/SKILL.md` 等并新增了若干文件，一度导致 `qioqio-cli` 编译失败。这些改动**不是本工作的内容**，本报告的所有行号与结论均以提交 `cffe959` 为准。
2. 因此门禁在仓库之外的副本中执行：环境 A 是 `git archive cffe959` 的导出，环境 B 是指向同一对象库的独立 clone（`git clone --shared`，只读源仓库）检出 `cffe959` 后叠加我的文件。两者都在 `~/.cache/qioqio-redteam/` 下，可直接删除；构建使用独立的 `CARGO_TARGET_DIR`，不与其它智能体抢锁。
3. 环境 C 的结果取决于当时其它分支的改动状态；要复现 §5.2 的数字，在干净的 `cffe959` 检出上应用 §2 的补丁并复制 23 个测试文件即可。
