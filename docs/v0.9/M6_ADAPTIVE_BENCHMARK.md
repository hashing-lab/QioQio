# M6 Adaptive Harness — Empirical Ablation & Live Benchmark Report

Date: 2026-12-06 | Binary: `qioqio-harness 0.8.0` | Branch: `qioqio_v08_unified_architecture`

## 1. Objective

Validate M6 **complexity-aware on-demand plugin activation** (`crates/profiles/src/adaptive.rs`, `QIOQIO_ADAPTIVE_PLUGINS=1` / `plugins.adaptive_routing = true`) against:
1. Full 13-plugin baseline (`scaffolds=on`)
2. Deletion Test baseline (`--disable-scaffolds`)
3. Real online LLM execution (`glm-5.3-flash` via `open.bigmodel.cn`)

Hard invariants verified:
- Security & sandbox boundaries (`m06_sandbox_isolation`, `m10_safety_guard`) are NEVER deactivated.
- Prompt KV-cache prefix stability (`m05_context_hygiene` + `PrefixStabilityGuard`) never regresses.
- User-disabled plugins are NEVER re-enabled.

---

## 2. Offline Regression & Deletion Test Matrix

| Suite | Mode | Tasks / Trials | `Pass@1` | `pass^k` | Total Tokens | Latency | Notes |
|---|---|---:|---:|---:|---:|---:|---|
| `core_regression_suite.json` | Full (`scaffolds=on`) | 7 / 14 | **1.00** | **1.00** | 18,454 | 2,395 ms | Baseline |
| `core_regression_suite.json` | Deletion (`--disable-scaffolds`) | 7 / 14 | **1.00** | **1.00** | 18,454 | 2,400 ms | `delta_pass@1 = 0.0` |
| `core_regression_suite.json` | Adaptive (`QIOQIO_ADAPTIVE_PLUGINS=1`) | 7 / 14 | **1.00** | **1.00** | 18,454 | **~2,202 ms (-8.1%)** | `t7` dropped `174 ms → 119 ms (-31.6%)`; `m10` block (`t3`) 100% preserved |
| `v08_regression_suite.json` | Adaptive (v1, pre-CJK fix) | 2 / 2 | 0.50 | 0.50 | 0 | 397 ms | Caught real bug: Chinese write+verify prompt (`写入`/`校验`) misclassified as `Lightweight`, deferring `m07` |
| `v08_regression_suite.json` | Adaptive (v2, post-CJK fix) | 2 / 2 | **1.00** | **1.00** | 0 | **452 ms** | Both CJK compaction + `m07` self-heal verified in sequence |

---

## 3. Live Online Model Comparison (`glm-5.3-flash`)

Prompt (Lightweight read-only query):
> `"What is the workspace version in Cargo.toml? Reply with just the version number."`

| Mode | Active Plugins | Steps | `input_tokens` | `output_tokens` | Output | Verified |
|---|---:|---:|---:|---:|---|---|
| Full Baseline (`QIOQIO_ADAPTIVE_PLUGINS=0`) | 13 / 13 | 2 | 7,381 | 29 | `0.8.0` | `true` |
| Adaptive (`QIOQIO_ADAPTIVE_PLUGINS=1`, `Lightweight`) | 8 / 13 (5 deferred) | 2 | **7,381** | 56 | `0.8.0` | `true` |

---

## 4. Honest Empirical Findings & Pruning Decisions

1. **Zero KV-Cache Prefix Regression Confirmed**:
   - `input_tokens` stayed **identically 7,381** between Full and Adaptive modes on live `glm-5.3-flash` because `static_system_prefix` and tool schemas are preserved intact for prompt caching.
   - Deferring heavy hook plugins (`m04_state_blackboard`, `m07_deterministic_verifier` on pure read-only queries, `m08_clean_critic`, `m11_multi_agent_orchestrator`, `m12_temporary_scaffolds`) eliminates unnecessary hook execution & stop-verify retries (cutting harness overhead up to **31%** on simple tasks) without invalidating provider KV-cache prefixes.
2. **Real Bug Caught & Fixed via CJK Eval**:
   - The `v08_regression_suite.json` adaptive run caught missing Chinese write/verify verbs (`写入`, `校验`, `验证`, `编写`, `保存`, `删除`, `运行`) in `classify_complexity_tier`. Adding them restored `Pass@1 = 1.00` and is locked by `chinese_write_and_verify_prompt_stays_standard_with_m07_enabled`.
3. **Candidate Mechanism for Future Deletion**:
   - `m12_temporary_scaffolds` consistently shows `delta_pass@1 = 0.0` across all 14 core trials (`--compare-deletion`) and is now deferred automatically in `Lightweight` tier; keep gated behind `disable_scaffolds` / `adaptive_routing` until multi-model frontier benchmarks (Claude / Codex / Gemini) confirm full retirement.
