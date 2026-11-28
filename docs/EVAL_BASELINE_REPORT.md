# Eval Report: qioqio-core-regression

- Scaffolds disabled: `true`
- Pass@1: `1.0000`
- pass^k: `1.0000`
- Total tokens: `18454`
- Latency (ms): `853`

| Task | Profile | Repeats | Passed | Pass@1 | pass^k | Tokens | Latency (ms) |
|---|---|---:|---:|---:|---:|---:|---:|
| t1_dev_m07_self_heal | software-dev | 2 | 2 | 1.0000 | 1.0000 | 3552 | 281 |
| t2_audit_m08_citation_retry | code-audit | 2 | 2 | 1.0000 | 1.0000 | 2512 | 26 |
| t3_codemode_m10_sensitive_block | software-dev | 2 | 2 | 1.0000 | 1.0000 | 1874 | 25 |
| t4_m04_blackboard_collab | software-dev | 2 | 2 | 1.0000 | 1.0000 | 3764 | 31 |
| t5_m12_scaffold_loop_ablation | software-dev | 2 | 2 | 1.0000 | 1.0000 | 3524 | 30 |
| t6_worktree_auto_merge | software-dev | 2 | 2 | 1.0000 | 1.0000 | 1392 | 347 |
| t7_codemode_script_interpolation | software-dev | 2 | 2 | 1.0000 | 1.0000 | 1836 | 113 |

## Deletion Test Comparison (Baseline vs No-Scaffolds)

| Variant | Pass@1 | pass^k | Total Tokens | Latency (ms) |
|---|---:|---:|---:|---:|
| Baseline (with scaffolds) | 1.0000 | 1.0000 | 18454 | 821 |
| Without scaffolds | 1.0000 | 1.0000 | 18454 | 853 |
| Delta (no-scaffolds - baseline) | +0.0000 | +0.0000 | +0 | +32 |
