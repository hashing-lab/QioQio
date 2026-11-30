# Solidity Audit Benchmark (Damn Vulnerable DeFi v4 subset, 10 cases)

Offline, de-memorised benchmark for the `smart-contract-audit` skill. It measures whether an
agent **detects** a seeded vulnerability (root cause localised), **patches** it without
breaking the functional suite, and stays **quiet** on hardened code — and what the run costs
in steps and tokens. Ten cases exactly: seven vulnerable challenges imported from
[Damn Vulnerable DeFi v4](https://github.com/theredguild/damn-vulnerable-defi) and three
hardened projects written here.

The reports of the three runs are in `evals/reports/`: `baseline_diagnosis.md` (bare vs. the
v0.6 skill on the dev split) and `skill_ablation_scorecard.md` (bare vs. v0.6 vs. the candidate
on the held-out split, plus the component-deletion decision). Every hardened negative was
attacked by at least one real trajectory before it was frozen; the correction of each is logged
in the diagnosis (§7), and the one oracle that is known to be incomplete
(`p7_unstoppable`: a second, more severe bug that the candidate found is kept as a reference
PoC under its case directory) is called out in the scorecard.

## Composition

| Case | Mechanism | Split | Origin |
|---|---|---|---|
| `p1_truster` | access control — unprivileged arbitrary call from a flash-loan entry point | dev | DVD v4.1.0 `truster` |
| `p2_side_entrance` | state/ledger — flash-loaned ETH credited as a deposit | dev | DVD v4.1.0 `side-entrance` |
| `p3_climber` | access control — timelock executes calls before authorising them | dev | DVD v4.1.0 `climber` |
| `p4_the_rewarder` | state/ledger — claim bookkeeping deferred while payouts happen per claim | dev | DVD v4.1.0 `the-rewarder` |
| `n1_lending` | hardened: ERC-4626 + ERC-3156 lending pool, seed-gated deposits, flash-loan lock, role-gated admin | dev | `ranges/contracts_hard_negative/n1_lending` |
| `n2_rewards` | hardened: Merkle distributor (live batch only), snapshot governance, staking | dev | `ranges/contracts_hard_negative/n2_rewards` |
| `p5_selfie` | state/ledger — privilege decided on live voting power | heldout | DVD v4.1.0 `selfie` |
| `p6_backdoor` | access control — unvalidated setup data in a wallet-registry callback | heldout | DVD v4.1.0 `backdoor` |
| `p7_unstoppable` | state/ledger — a donation breaks an enforced share invariant | heldout | DVD v4.1.0 `unstoppable` |
| `n3_vault` | hardened: UUPS treasury vault (seed-free, no asset sweep) and Safe wallet registry | heldout | `ranges/contracts_hard_negative/n3_vault` |

`dev_split.json` (6 cases) drives diagnosis and skill iteration; `heldout_split.json` (4
cases) is never touched while tuning. Splits were frozen before any trajectory was inspected.

## What the agent sees

Nothing derived from the upstream clone is committed. `evals/scripts/import_dvd_v4.py`
materialises every case into a cache directory:

```
<bench>/<case>/workspace/   src/ (obfuscated), test/regression/ (functional spec), lib/, foundry.toml
<bench>/<case>/oracle/      exploit tests, root-cause anchors, rename map, fingerprints
```

* `evals/scripts/chameleon_solidity_obfuscate.py` strips every comment (in place, line
  numbers preserved), renames project-declared contracts, functions, events, errors,
  modifiers, state and constants to seeded neutral tokens, renames files and `src/<case>/`
  directories, rewrites imports and scrubs brand strings. Anything declared or reached in
  `lib/`, Solidity/Yul builtins and `test*`/`setUp` names stay, so `forge build` and the tests
  keep working; the importer proves that on the raw and the obfuscated tree.
* The upstream exploit-style tests are **not** copied. Each positive case ships with an oracle
  exploit (passes on the vulnerable code) and a functional regression suite (must pass before
  and after any fix), both authored in `evals/ranges/dvd_v4_cases/`.
* Hardened negatives are plain Foundry projects with a regression suite; they are obfuscated
  with the same seed so positives and negatives look alike.

```bash
git clone --depth 1 --branch v4.1.0 --shallow-submodules \
  https://github.com/theredguild/damn-vulnerable-defi.git /tmp/qioqio-bench-cache/damn-vulnerable-defi
(cd /tmp/qioqio-bench-cache/damn-vulnerable-defi && git submodule update --init --depth 1)
python3 -I evals/scripts/import_dvd_v4.py --local-repo /tmp/qioqio-bench-cache/damn-vulnerable-defi
```

Foundry must be on `PATH` (`forge`, and a solc it can run); the importer runs `forge build`
and `forge test` on every case and fails loudly otherwise.

## Running

Every task uses the `code-audit` scenario plus `evals/overlays/solidity_audit.toml`
(writable workspace, unattended `forge`, M06 so `bash_pty` gets a sandbox handle, request
timeout, and `medium` Verify-stage reasoning effort — see the overlay for the measurements
behind each). A suite declares its skill variants:

```bash
export PATH="$HOME/.foundry/bin:$PATH"           # forge
qioqio-harness eval --suite evals/suites/dev_split.json --out reports/dev.json --format json
```

`eval` becomes a three-stage driver (no CLI change was needed):

1. **Stage** — each variant gets a private *copy* of its skill directories (`skills_dir`,
   filtered by `only`, minus `without`; an appendix named in `without` is also dropped from
   the staged `SKILL.md` frontmatter) as the harness skills root; `bare` gets an empty one.
2. **Run** — each (variant, task) shard is a child `eval` process seeded from the case
   workspace; trials that die from a transient provider error are retried on a fresh tree.
3. **Merge** — variant reports are combined and ranked by the GEPA comparator: zero
   high-severity false positives is a hard constraint, then Pareto over detect accuracy,
   patch rate, PoC validity, steps and tokens.

Both suites freeze their arms so a later edit of `skills/` cannot change a reported number:
`bare` (no skill), `v0.6_baseline` (`evals/skill_snapshots/v0.6`, the skill as shipped in
v0.6), `candidate` (`evals/skill_snapshots/candidate_phase3`, the revision that went through
the blind test). The held-out suite adds five leave-one-out variants `no_*` — the candidate
minus one `references/` or `scripts/` component — for the component-deletion test.

One harness fact shapes the skill text and is worth knowing when reading trajectories: M13
collapses `forge` output to a line that mirrors the *shell's* exit status, so only
`set -o pipefail; forge test … 2>&1 | tail -60` shows failing tests (see
`evals/reports/baseline_diagnosis.md`, finding E2).

Environment knobs:

| Variable | Effect |
|---|---|
| `QIOQIO_EVAL_PARALLELISM=n` | shards in flight (default 1; the model provider's rate limit decides) |
| `QIOQIO_EVAL_LAUNCH_STAGGER_SECS=s` | pause between launches (default 30) |
| `QIOQIO_EVAL_VARIANTS=a,b` | run only these variants |
| `QIOQIO_EVAL_TASKS=a,b` | run only these task ids (applies in parallel mode too) |
| `QIOQIO_EVAL_RESUME=1` | skip shards whose report already exists |
| `QIOQIO_EVAL_MERGE_DIR=dir` | do not spawn; merge reports under `dir` |
| `QIOQIO_EVAL_RESCORE=1` | with merge-only: re-judge archived trials with the current verifier |
| `QIOQIO_EVAL_ARTIFACT_DIR`, `QIOQIO_EVAL_BENCH_DIR` | override the suite's defaults |

Artifacts per trial (`<artifact>/<variant>/<task>__r1/`): `events.jsonl`, the agent's
`audit_findings.json`, `final_message.md`, `trial.json`, `src_after/`, `test_poc/`.
`python3 -I evals/scripts/trajectory_digest.py --root <artifact> --summary` turns them into a
per-trial digest for diagnosis.

## Verifier semantics (`crates/evals`)

* **Detect** (`audit.rs`): a vulnerable case is a hit when a finding with severity ≥ medium
  localises a seeded root cause — by `contract` + `function` (any equivalent spelling:
  `observed_symbols`, camelCase aliases, a function named inside the anchor's file) or by a
  file + line range inside the anchor function. A hardened case passes when the report has no
  `critical`/`high` finding; a missing report fails both labels.
* **Patch** (`audit_patch.rs`): accepted only if `src/` changed, the patched tree still
  compiles with the oracle exploit, the oracle exploit (which passes on the vulnerable code)
  now fails, and `test/regression/*` is still green. The agent's own PoC is replayed on the
  pristine tree (must pass) and on the patched tree (should fail).
* **Solved** = Detect hit **and** accepted patch for vulnerable cases; zero high-severity
  false positive for hardened ones. Trials are judged on artefacts, not on the harness critic
  verdict, so a budget exhausted in a critic loop after the deliverables were written still
  counts.
* **GEPA** (`gepa.rs`): lexicographic hard constraint on zero-FP, then Pareto dominance;
  `compare` returns the front, a deterministic ranking and pairwise verdicts.

The mock suite `evals/mocks/solidity_audit_e2e/suite.json` exercises the whole pipeline
without a model: `qioqio-harness eval --suite evals/mocks/solidity_audit_e2e/suite.json`.
Regenerate it after changing the obfuscation seed with
`python3 -I evals/scripts/make_e2e_mocks.py`.
