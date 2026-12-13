# 离线评测、回归集与删除测试 SOP（EVALS_AND_DELETION_TEST）

本文档严格对应 `crates/evals/src/{suite,runner,report}.rs`、`crates/cli/src/mock_script.rs` 与 `crates/cli/src/wiring.rs`（`exec_eval` / `CliTrialExecutor`）。

---

## 一、`EvalSuiteManifest` v1 与 `MockScript` v1 Schema

### 1.1 `EvalSuiteManifest` v1（`crates/evals/src/suite.rs`）

| 字段路径 | 类型 | 默认值 / 约束 | 说明 |
|---|---|---|---|
| `schema_version` | `u32` | 默认 `1`，必须 `>= 1` | 清单版本 |
| `suite_name` | `String` | 必填，非空 | 评估集名称 |
| `tasks` | `Vec<EvalTaskManifest>` | 必填，至少 1 项 | 任务列表 |
| `tasks[].id` | `String` | 必填，非空 | 任务唯一标识 |
| `tasks[].profile` | `String` | 必填 | 场景 Profile 名或 TOML 路径（如 `"software-dev"`） |
| `tasks[].model_profile` | `Option<String>` | `None` | 模型 Profile 名或 TOML 路径 |
| `tasks[].profile_overlay` | `Option<PathBuf>` | `None` | 叠加 TOML 路径（**相对路径按清单所在目录解析**） |
| `tasks[].prompt` | `String` | 必填，非空 | 任务提示词 |
| `tasks[].mock_script` | `Option<PathBuf>` | `None` | Mock 脚本路径（**相对路径按清单所在目录解析**） |
| `tasks[].repeats` | `usize` | 默认 `1`，必须 `>= 1` | 独立重复试验次数 $k$ |
| `tasks[].expected.must_pass_verification` | `bool` | 默认 `true` | 是否要求 `outcome.verified == true` |
| `tasks[].expected.required_files` | `Vec<String>` | 默认 `[]` | 结束后必须在试炼工作目录存在的相对文件路径 |

### 1.2 `MockScript` v1（`crates/evals/src/suite.rs` & `crates/cli/src/mock_script.rs`）

| 字段路径 | 类型 | 默认值 / 枚举 | 说明 |
|---|---|---|---|
| `schema_version` | `u32` | 默认 `1`，必须 `>= 1` | 脚本版本 |
| `turns` | `Vec<MockTurn>` | 默认 `[]` | 预设模型轮次队列 |
| `turns[].role` | `String` | 默认 `"worker"` | 匹配角色（不区分大小写；未命中指定角色时按队列顺序兜底出队） |
| `turns[].action` | `Enum` | `"response"` \| `"error"` | 轮次动作类型 |
| `turns[].response.model` | `String` | 默认 `"mock-model"` | 空串时回填请求 `request.model` |
| `turns[].response.content` | `String` | 默认 `""` | 模型文本输出 |
| `turns[].response.reasoning_content` | `Option<String>` | `None` | 可选推理过程内容（同样受 M10 脱敏检查） |
| `turns[].response.tool_calls` | `Vec<MockToolCallSpec>` | `[]` | 每项含 `call_id`、`name`、`arguments`（JSON）、可选 `opaque_state` |
| `turns[].response.usage` | `TokenUsage` | 全 `0` | `input_tokens`、`output_tokens`、`cached_tokens`、`cache_creation_tokens`、`reasoning_tokens` |
| `turns[].response.finish_reason` | `String` | 默认 `"stop"` | `"stop"` \| `"tool_calls"` \| `"length"` \| `"content_filter"` \| `""`（空串按是否含 `tool_calls` 自动推断） |
| `turns[].error.kind` | `Enum` | `"transient_rate_limit"` \| `"transient_unavailable"` \| `"permanent"` | 错误类型；`permanent` 会锁定后续同实例所有请求直接失败 |
| `turns[].error.code` | `Option<u16>` | `429` / `503` | HTTP 状态码前缀（生成 `[transient:<code>]` 错误信息供容灾池识别） |
| `turns[].error.message` | `String` | 必填 | 错误描述 |

### 1.3 最小可运行示例

`mock_write_out.json`：
```json
{
  "schema_version": 1,
  "turns": [
    {
      "role": "worker",
      "action": "response",
      "response": {
        "content": "写入交付文件。",
        "finish_reason": "tool_calls",
        "tool_calls": [
          {
            "call_id": "c1",
            "name": "write",
            "arguments": { "path": "out.txt", "content": "EVAL_OK\n" }
          }
        ],
        "usage": { "input_tokens": 120, "output_tokens": 30 }
      }
    },
    {
      "role": "worker",
      "action": "response",
      "response": {
        "content": "完成。",
        "finish_reason": "stop",
        "usage": { "input_tokens": 150, "output_tokens": 10 }
      }
    }
  ]
}
```

`suite.json`（与 `mock_write_out.json` 同目录）：
```json
{
  "schema_version": 1,
  "suite_name": "offline_smoke_suite",
  "tasks": [
    {
      "id": "t_write_out",
      "profile": "software-dev",
      "prompt": "创建 out.txt",
      "mock_script": "mock_write_out.json",
      "repeats": 2,
      "expected": {
        "must_pass_verification": true,
        "required_files": ["out.txt"]
      }
    }
  ]
}
```
> **提示**：当 `profile = "software-dev"` 且不带自定义 overlay 时，`software-dev.toml` 默认配置了 `stop_verify_commands = ["cargo check --workspace", "cargo test --workspace"]`（`pentest-ctf.toml` 默认配置了 `poc_replay_command`）。离线空目录测试时，可通过 `profile_overlay` 临时清空 `stop_verify_commands = []`（以及 `poc_replay_command = "$unset"`），或改为实际存在的可执行校验命令。

---

## 二、试炼隔离机制与指标定义

### 2.1 单次试验隔离（`EvalRunner` & `CliTrialExecutor`）

1. **目录完全隔离**：每次 repeat 创建独立临时根目录 `std::env::temp_dir()/qioqio_eval_<task>_<base|noscaf>_<repeat>_<pid>_<seq>/`，内部分设 `work/` 与 `session/`，试验结束（`Drop`）后自动清理。
2. **Git Worktree 自动初始化**：若解析后的 `ProfileConfig.sandbox.kind == GitWorktree`，`CliTrialExecutor::ensure_eval_git_repo` 会在 `work/` 中自动执行 `git init -b main`、忽略 `.qioqio/` 并提交初始空 commit，避免隔离目录因缺少 `.git` 而无法创建 worktree。
3. **Provider 状态隔离**：每次 repeat 重新加载 `MockScript` 并构造全新的 `ScriptedMockLlm` 与 `SessionState`，杜绝跨轮次状态污染。

### 2.2 指标与消融对比定义（`crates/evals/src/report.rs`）

对于包含 $n = \text{repeats}$ 次独立试验、其中通过 $c = \text{passed\_repeats}$ 次的任务：
- **单次通过判定 `passed`**：`error.is_none() && (!must_pass_verification || outcome.verified) && missing_files.is_empty()`。
- **`pass_at_1`**（`Pass@1`）：经验单次通过率 $c / n$。
- **`pass_k`**（`pass^k`）：连续 $k = n$ 次全部通过的概率 $(c / n)^n$（用于衡量模型与 Harness 的稳定性）。
- **Suite 汇总**：`EvalSuiteReport.pass_at_1` 与 `pass_k` 为全部任务的算术平均；`total_tokens` 与 `latency_ms` 为各任务之和。
- **Deletion Test 对比字段 `AblationComparison`**：
  - `delta_pass_at_1 = without_scaffolds.pass_at_1 - baseline.pass_at_1`
  - `delta_pass_k = without_scaffolds.pass_k - baseline.pass_k`
  - `delta_tokens = without_scaffolds.total_tokens - baseline.total_tokens`（正值表示去掉脚手架后多耗费 Token，负值表示更省 Token）
  - `delta_latency_ms = without_scaffolds.latency_ms - baseline.latency_ms`

### 2.3 强思考治理阶段闸门与过程质量护栏指标（G0–G5）

针对强思考模型推理链治理的配对消融评估（配套离线脚本 `scripts/trace_think_share.py` 与 `scripts/trace_replay_effort.py`），除底线指标 **Pass@1 / 解题数**（按题配对允许波动 `±1` 内判为持平）外，同时监控速度指标与三项**过程质量护栏指标**（防智力断崖）：

| 指标类别 | 指标名 | 定义 / 来源 | 闸门要求 |
|---|---|---|---|
| 思考占比与吞吐 | `think_share` | 纯思考耗时占 LLM 总耗时比例（按题配对中位数） | P0 上线（G2）较 G0 基线下降 `>= 20pp`；目标 `<= 40%` |
| 冷启动思考量 | `cold_rc_p50` | `msgs == 1` 首轮纯思考字符数中位数 | 倒金字塔切片（G3）下降 `>= 50%` |
| 缓存与稳定性 | `cache_read_pct` / `429_rate` | 缓存命中占比与网关限流率 | 保持高缓存命中；`429_rate <= 2%`（超限时优先降 `frontier_pump_concurrency` 至 `2`） |
| 护栏 1 | `ledger_delta_rate` | 产生 M14 账本正向增量的工具调用占比 | 恶化不得超过 `15%` |
| 护栏 2 | `steps_to_first_delta` | 冷 Worker 产出首个账本增量所需的步数 | 恶化（上升）不得超过 `15%` |
| 护栏 3 | `loop_stall_rate` | 触发 `loop_stall` 或重复 `scope` 的比例 | 恶化（上升）不得超过 `15%` |
| 空转精度 | `spin_precision` | Shadow 标注集（约 60 段）上 S1/S2/S4 空转判定的精确率 | 仅当 `precision >= 0.9`（G4）才允许由 `shadow` 切换至 `enforce`（G5） |

若速度指标改善但任一过程质量护栏恶化超过 `15%`，判定为伤及有效推理，按配置回退对应开关（无需回滚代码）。

---

## 2.5 靶场资产（v0.7.0 `wt-bench-driven-skills` 合龙）

- `evals/` 下除 `core_regression_suite.json` 外还携带 DVD-v4 10 题靶场清单与 GEPA 引擎离线配置（`crates/evals` 的 `forge`/`gepa`/`audit` 模块），全部可离线运行，不访问外部服务。
- `skills/smart-contract-audit/` 已升级为靶场驱动版本（`references/` 附录按需披露）；运行评测前可用 `qioqio-harness eval --suite <manifest>` 自检清单完整性。
- 外部临时缓存（`/tmp/qioqio-bench-cache`、`~/.cache/qioqio-redteam`）不参与评测，可安全清理。

## 三、标准操作流程（SOP）

> **仓库内基线套件**：版本化的 7 任务离线回归与 Deletion Test 套件位于 `evals/core_regression_suite.json`（配套 `evals/overlays/` 与 `evals/mocks/`），基线运行报告见 `docs/EVAL_BASELINE_REPORT.md`：
> ```bash
> QIOQIO_OFFLINE=1 ./target/release/qioqio-harness eval \
>   --suite evals/core_regression_suite.json \
>   --compare-deletion \
>   --out docs/EVAL_BASELINE_REPORT.md
> ```

### 3.1 SOP A：将真实运行失败的 `events.jsonl` 提炼为离线回归用例

1. **导出并定位问题轨迹**：
   ```bash
   ./target/release/qioqio-harness replay --log /path/to/session/events.jsonl --json > /tmp/trace.json
   ```
2. **提取关键事件序列**：
   - 检查第一个 `user_input`（原始任务上下文）和引发故障或验证重试的 `model_response` / `tool_call` / `tool_result` / `verification_result`。
   - 特别关注 `hook_decision`（例如 `m07_deterministic_verifier` 阻断结束或 `m10_safety_guard` 拒绝越界请求）。
3. **编写最小复现 `MockScript`**：
   - 将触发缺陷的那几轮 `model_response` 及其 `tool_calls` 写入 `mock.json`，并在最后一轮补上期望自愈成功的 `finish_reason = "stop"` 响应。
4. **纳入 `EvalSuiteManifest` 并验证**：
   - 在 `suite.json` 中设置 `"repeats": 3`（验证 `pass^k` 稳定性）及 `expected.required_files` / `must_pass_verification: true`。
   - 使用 `QIOQIO_OFFLINE=1` 运行验证：
   ```bash
   QIOQIO_OFFLINE=1 ./target/release/qioqio-harness eval \
     --suite tests/evals/regression_suite.json \
     --json
   ```

### 3.2 SOP B：新模型发布时执行 Deletion Test 评估是否退役 `M12`

`M12`（`m12_temporary_scaffolds`）当前声明为 `Durability::Scaffold`（`introduced_at = "2026-11-26"`，`expires_at = "2027-02-24"`）。每当新模型上线或脚手架临近 90 天过期（启动日志出现 `90-day temporary scaffold has passed its expiration date; run Deletion Test` 警告）时，执行以下流程：

1. **区分单轮禁用评测与双轮 Deletion Test**：
   - `eval --suite path/to/suite.json`：仅跑 **Baseline**（含 `M12`）单轮，`scaffolds_disabled = false`，不输出 `comparison`。
   - `eval --suite path/to/suite.json --disable-scaffolds`：仅跑**禁用脚手架（不含 `M12`）单轮**，`scaffolds_disabled = true`，JSON/Markdown 均**不输出** `comparison`（用于快速单轮回归无脚手架表现）。
   - `eval --suite path/to/suite.json --compare-deletion`：自动连续跑通 **Baseline (含 `M12`)** 与 **Without-scaffolds (禁用 `M12`)** **两轮**，设置 `scaffolds_disabled = true` 并输出完整 `comparison`（JSON）及 `## Deletion Test Comparison (Baseline vs No-Scaffolds)` 对比表（Markdown）：
   ```bash
   ./target/release/qioqio-harness eval \
     --suite path/to/suite.json \
     --compare-deletion \
     --out eval_ablation.md
   ```
   （当 `--out` 以 `.md` 或 `.markdown` 结尾时自动输出 Markdown 报告；若需 JSON 文件可传 `--format json --out eval_ablation.json`。）
2. **对比决策标准（Bitter Lesson 原则）**：
   - 查看输出表 `## Deletion Test Comparison (Baseline vs No-Scaffolds)`：
   - **可退役 `M12`（或局部子开关）**：若 `delta_pass_at_1 >= 0`、`delta_pass_k >= 0`（无实质稳定性退化），且 `delta_tokens <= 0` 或可接受，说明新模型自身已具备反死循环与自检能力，可在目标模型 Profile 中移除 `m12_temporary_scaffolds`：
     ```toml
     [plugins.enabled]
     "$unset" = ["m12_temporary_scaffolds"]
     ```
   - **暂保留并缩减**：若禁用后 `pass^k` 明显下降，通过 `replay` 定位是哪项子脚手架起作用（`loop_detection_enabled` / `reflector_enabled` / `pre_completion_checklist_enabled`），仅保留必要项并重新记录 `introduced_at` / `expires_at` / `rationale`。
