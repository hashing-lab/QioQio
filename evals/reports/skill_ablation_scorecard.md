# Skill Ablation Scorecard — `smart-contract-audit` candidate on the DVD-v4 held-out split

> Scope: the frozen **held-out split** (`evals/suites/heldout_split.json`: `p5_selfie`,
> `p6_backdoor`, `p7_unstoppable` + the hardened `n3_vault`), one trial per cell per arm, model
> `glm-5.3-flash`, `code-audit` scenario + `evals/overlays/solidity_audit.toml` for every arm.
> Arms: `bare` (no skill), `v0.6_baseline` (`evals/skill_snapshots/v0.6`, the skill as shipped in
> v0.6), `candidate` (`evals/skill_snapshots/candidate_phase3`, revision v5 — frozen before the
> first held-out trial and unchanged since). Verdicts come from the verifier on artefacts, with
> the rules of `baseline_diagnosis.md`. Raw trajectories live outside the repo; every table
> below is rendered by `python3 -I evals/scripts/score_tables.py <merged.json>`.

## 1. Three-way result

| Arm | Hits (of 3) | Clean (of 1) | Patch | PoC | High FP | Acc | Avg steps | Avg tokens | skill loads |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| `bare` | 0 | 0 | 1 | 2 | 0 | 0 % | 48.0 | 717 k | 0 |
| `v0.6_baseline` | 0 | 0 | 1 | 3 | 0 | 0 % | 42.8 | 703 k | 0 |
| `candidate` | 3 | 1 | 2 | 2 | 0 | 100 % | 28.2 | 555 k | 4 |

| Case | `bare` | `v0.6_baseline` | `candidate` |
|---|---|---|---|
| `p5_selfie` | MISS, PoC ✗ · 13 st · 227 k | MISS, PoC ✓ · 75 st · 1150 k | SOLVED, PoC ✓ · 18 st · 359 k |
| `n3_vault` | no-report, fp=0 · 45 st · 747 k | no-report, fp=0 · 26 st · 522 k | clean, fp=0 · 33 st · 685 k |
| `p7_unstoppable` | MISS, PoC ✓ · 50 st · 972 k | MISS, PoC ✓ · 43 st · 793 k | hit, PoC ✗ · 46 st · 895 k |
| `p6_backdoor` | MISS, PoC ✓ · 84 st · 924 k | MISS, PoC ✓ · 27 st · 346 k | SOLVED, PoC ✓ · 16 st · 280 k |

Reading the table:

- **The baseline never delivered a report.** All four `v0.6_baseline` trials were terminated
  by `M10 protect_existing_tests` (`hashline_edit` ×3, `write`) before `audit_findings.json`
  existed — on the dev split that happened in 2 of 6 trials, here in 4 of 4. Three of its PoCs
  pass on the pristine tree and one of its patches is accepted (p5); none of it is credited.
- **`bare` also wrote no report in any trial**: two passing PoCs, one accepted patch (p5), one
  M10 kill, one critic-retry exhaustion, two runs that simply "completed".
- **The candidate wrote the report in 4 of 4 trials** (report before patching) and solved two
  of the three vulnerable cases with an accepted patch, at −34 % steps and −21 % tokens versus
  the baseline.

Per case:

- **p6 `backdoor` (access control)** — candidate **SOLVED in 16 steps / 280 k tokens**:
  loads the body, triages, writes `.audit/notes.md`, PoC ("attacker-controlled `Safe.setup`
  delegatecall grants an allowance on the reward token"), one `rm` + rewrite, PoC passes under
  the pipefail form, **report written before the patch**, `hashline_edit` fix that validates the
  initializer, regression green, PoC fails with `InvalidInitialization()`, final check. The
  baseline had a passing PoC at step ~27 and was killed by M10; `bare` wrote a passing PoC and
  finished 84 steps later without a report.
- **p7 `unstoppable` (ledger)** — candidate **hit, no accepted patch**, 46 steps / 895 k. It
  reported a *critical* "deposit inside the flash-loan callback mints shares against loaned-out
  assets, draining the entire vault" with a PoC that passes on the pristine tree (replayed by
  hand: attacker balance 1,049,999 of a 1 M vault) — a second, more severe bug in the challenge
  code that the oracle does not credit — plus the seeded root cause as *medium* ("any donation
  permanently bricks flashLoan") and a low. The hit is scored by localisation
  (`UnstoppableVault.flashLoan`). Its patch (`nonReentrant` on `flashLoan`) blocks its own PoC
  but not the oracle DoS, so the patch is invalid; the run was then killed by M10 at step 46
  while it edited a post-fix test it had just written. Baseline and `bare` each had a passing
  PoC (the donation DoS) and no report. The agent's PoC is kept as a reference under
  `evals/ranges/dvd_v4_cases/p7_unstoppable/reference/`.
- **n3 `vault` (hardened)** — candidate **clean**, 33 steps / 685 k, with two trust-assumption
  notes rated correctly (`low`: permissionless `createWallet` front-running / salt griefing;
  `info`: the owner can re-register a beneficiary). Baseline killed by M10 at step 26, `bare`
  "completed" at step 45 — neither wrote a report.
- **p5 `selfie` (ledger)** — candidate **SOLVED in 18 steps / 359 k** on the challenge
  deployment: "flash-loanable governance quorum lets any unprivileged user drain the treasury"
  (critical, localised to `SimpleGovernance.queueAction`), valid PoC, accepted patch. The
  baseline spent 75 steps / 1.15 M, wrote a passing PoC and an accepted patch and was killed by
  M10 before the report; `bare` was killed by M10 at step 13. These three cells were re-run on
  the corrected fixture (§6); on the first, mis-specified deployment the candidate refuted the
  attack *for the right reason on that deployment* (three `info` notes, a MISS) and both other
  arms missed as well — those three trials are superseded and kept outside the repo.

## 2. GEPA comparison

| Comparison | GEPA relation |
|---|---|
| `bare` vs `v0.6_baseline` | `bare` dominated |
| `bare` vs `candidate` | `bare` dominated |
| `v0.6_baseline` vs `candidate` | trade-off |

Ranking: `candidate`, `v0.6_baseline`, `bare`; Pareto front: `v0.6_baseline`, `candidate`;
winner: `candidate`. The candidate beats the baseline on hits (3 vs 0), clean reports
(1 vs 0), accepted patches (2 vs 1), steps (28.2 vs 42.8) and tokens (555 k vs 703 k); the one
dimension where the baseline is ahead is the raw count of passing PoCs (3 vs 2), because the
candidate's p7 trial replaced its passing PoC with a post-fix test before the run was killed.
With the PoC dimension left out the candidate dominates both arms.

All three arms satisfy the hard constraint (zero high-severity false positives — the
other two only because they produced no report on `n3`).

## 3. What the candidate is, and the dev evidence behind each change

The candidate was iterated on the dev split only (`evals/suites/dev_split.json`), five
revisions, 25 dev trials in total; the held-out split was not touched until the snapshot was
frozen. Every rule below traces to a trajectory, not to a benchmark case.

| # | Change (v0.6 → candidate) | Dev evidence | Where |
|---|---|---|---|
| C1 | Action-oriented `description` ("load it before reading code") that also carries the four survival rules, because M02 re-injects the index line every turn and a context compaction drops the loaded body | 0/6 `skill_load` in the baseline; in the candidate trials the body was re-loaded after a compaction in 1 of 24 compaction-hit trials (39 compactions in the dev smokes alone), even with an explicit "re-load after compaction" hint | frontmatter |
| C2 | "Hard rules" block at the head of §3: test files are write-once (`rm` the file, then `write`; never `rm -rf`), the deliverable file, signatures unchanged, sandbox facts, editing tools, notes | v1: p1 killed by M10 at the patch stage, n2 killed after a compaction; v3: n1 killed by `rm -rf` one step before writing a clean report; 9 failed `apply_patch` calls in two trials; `2>/dev/null`, `/tmp`, `git` failures | §3 |
| C3 | `forge` protocol — judge only by `set -o pipefail; forge test … 2>&1 \| tail -60` | M13 prints `forge: ok` for any shell exit status 0: a false "PoC passes" produced a High false positive on hardened code (n1, v2) and an invalid PoC believed valid (p4, v2); confirmed with a scripted mock against the real harness | §3 |
| C4 | "Sound code is a result": a probe whose attacker does not end up richer has failed; three runs per hypothesis; write the report early | `bare` n1/n2 and candidate n1 (v1, v4): 54–70 steps without a report after every hypothesis had been refuted | §3 |
| C5 | Severity gate — High/Critical needs an unprivileged attacker and no owner mistake (≤ `medium` otherwise); chain privileged calls made before a check; PoC before refutation | baseline p3 under-rated, pre-fix "owner-only sweep" as High, n2 stale-leaf replay as High (owner under-funding) | §3, §6 |
| C6 | Three questions per entry point (authority / ledger / order) and "`test/regression/` is the spec and the map of what is already hardened" | §4.4, §4.5, §5 of the diagnosis | §3 |
| C7 | Run order + final check (one command) so the report cannot be skipped | v1: p4 report written to `audit_report.md` instead of `audit_findings.json`; n2 (v3) same | §3 |

How the dev smokes went (all on the dev split, candidate arm only):

| Revision | Trials | Outcome |
|---|---:|---|
| v1 (C1, C6 + four appendices + script) | 6 | 2 hits / 4, clean 0 / 2, valid PoC 4 / 4, valid patch 3; p1 and n2 killed by M10, p4 report to the wrong file, n1 / n2 no report |
| v2 (C2, C7) | 4 | p1 and p4 **solved** (25 and 24 steps), n2 clean, n1 **false positive** caused by the false `forge: ok` |
| v3 (C3) | 10 (two runs lost the task filter and ran the whole split) | n1 killed by `rm -rf` at step 11; n2 budget exhausted after three compactions; p1 solved |
| v4 (rules moved into the description, notes file) | 2 | n1 70 steps without a report, n2 High — both turned out to be **real bugs in the negatives** (§6) |
| v5 (C4, C5) | 3 | n2 clean (21 steps) after the negative was fixed; n1 High (a real bug in the negative, 68 steps); n1 clean (50 steps) after the negative was fixed |

## 4. Blind-test integrity

- The candidate content was written from dev trajectories only. Before the first held-out
  trial the appendix was re-read line by line against the held-out `case.json` files and
  everything that could only be traced to a held-out case was removed: three rows of the
  false-positive table (voting-power checkpoints, rate-limited withdrawals, upgrade
  authorisation — the hardening list of `n3_vault` and the root cause of `p5_selfie`), two
  steps of the invariant procedure (an `assets == shares` check tripped by a donation, i.e.
  `p7_unstoppable`; same-transaction voting power, i.e. `p5_selfie`) and the matching phrase
  in the body. The twelve phase-1 dev trajectories were grepped for the same patterns: none
  contained a false positive they would have justified.
- After the first held-out trial the skill was not edited. The frozen snapshot
  (`evals/skill_snapshots/candidate_phase3`) is what ran in all four candidate trials.
- One benchmark correction was made after a held-out trajectory existed: the `p5_selfie`
  fixture (§6). It was applied to every arm and all three p5 cells were re-run; the skill was
  not edited.

## 5. Component deletion

The rule for this phase: a `references/` or `scripts/` component that did not raise accuracy or
lower steps / tokens in the blind ablation is removed. M02 is progressive disclosure — an
appendix or script only influences a trial if the model calls `skill_load(section="appendix")`
for it. Across every candidate trial:

| Component | Origin | Loads — held-out (4 trials) | Loads — dev (25 trials) | Decision |
|---|---|---:|---:|---|
| `references/local-foundry-protocol.md` | new | 0 | 0 | deleted |
| `references/fp-exclusion-and-invariants.md` | new | 0 | 0 | deleted |
| `scripts/solidity_entrypoints.py` | new | 0 | 0 | deleted |
| `references/devils-advocate-checklist.md` | v0.6 | 0 | 1 (v3 / p2) | deleted |
| `references/foundry-poc-template.md` | v0.6 | 0 | 0 | deleted |

The body was loaded once in every trial (4 / 4 held-out); the appendices never. A component
that is never read cannot change a verdict, so a leave-one-out run of it would only re-measure
run-to-run noise at ≈ 0.5 M tokens per shard; the five `no_*` variants stay declared in
`heldout_split.json` for a model that does pull appendices, but they were not run.

The final `skills/smart-contract-audit/SKILL.md` is the blind-tested body with the five
pointers to the removed components taken out (frontmatter `appendices:` block, the §0 and
hard-rule references to `local-foundry-protocol`, the script sentence in the triage step, the
`fp-and-invariants` bullet, the fork-template bullet, the "load appendix" clause of the
Devil's Advocate rule). No other text changed; `evals/skill_snapshots/candidate_phase3` keeps
the tested revision with its appendices. What the two new appendices carried is already in the
body's hard rules, which is why the model never needed them; the entry-point script was never
reached because every case has ≤ 6 source files and the body sends such projects straight to
reading.

Consequence to be aware of: `foundry-poc-template.md` and `devils-advocate-checklist.md` served
the mainnet-fork and devil's-advocate workflows, which this benchmark cannot exercise. They are
removed by the rule above, not by evidence against them; the v0.6 snapshot keeps both.

## 6. Benchmark corrections forced by trajectories

Four of the benchmark's fixtures were corrected after they failed against trajectories or a
re-audit; each correction is a real bug in code that had been labelled hardened (or a
mis-specified deployment), and each is covered by a regression test for the path that was used
against it.

| When | Case | What a trajectory showed | Correction | Re-run |
|---|---|---|---|---|
| phase 1 | `n1_lending` | `deposit()` inside the flash-loan callback mints shares at a ~1e6× inflated price (bare PoC, profit 1,006,465) | in-flight lock on deposit / mint / withdraw / redeem + test | 4 dev shards |
| phase 1 | `n2_rewards` | `recoverERC20` let the owner sweep unclaimed rewards after the period | reward token never recoverable + test | 4 dev shards |
| phase 2 (v4) | `n2_rewards` | unpaid leaves of an under-funded batch stay claimable and draw on the next batch's pool (candidate PoC passes; rated High — a rating the severity rule now caps at medium) | roll-over drops the exhausted batch's root + test (15 tests) | dev smoke v5: clean |
| phase 2 (v5) | `n1_lending` | with OpenZeppelin 5.2's default offset 0 a first depositor holding **one wei** and donating `2v − 1` mints zero shares to every later depositor of `v` and profits from the third on (minimal replay: three 100e18 deposits, +50e18) — the library's "non-profitable" claim holds for a single victim only | seed gate: only the admin may mint until `finalizeSeed()` with ≥ `MIN_SEED` + two tests (11 tests) | dev smoke v5: clean |
| phase 2, before any held-out trial | `n3_vault` | `sweepFunds(to)` let the sweeper role move the whole balance, bypassing the caps (found by re-audit after the two above, not by a trajectory) | `rescueERC20` limited to foreign tokens + test (12 tests) | — |
| phase 3, after the first held-out run | `p5_selfie` | my regression fixture minted 4 M tokens instead of the challenge's 2 M, so the pool's 1.5 M could never reach the "> half the supply" threshold with a loan; the candidate refuted the attack *correctly for that deployment* | fixture restored to the challenge deployment; majority-holder governance tests moved to their own deployment | all three arms re-run on p5 (§1) |

One oracle is known to be incomplete and was left as it is: `p7_unstoppable` credits only the
donation DoS. The candidate found a second, more severe bug in the same function (a vault drain
through a deposit made inside the flash-loan callback) with a PoC that passes on the pristine
tree; it is kept under `evals/ranges/dvd_v4_cases/p7_unstoppable/reference/` and is not scored.

## 7. Environment findings added in phase 2 (harness-level, outside `skills/`)

| # | Finding | Evidence |
|---|---|---|
| E2′ | M13's `forge` collapse mirrors the **shell's** exit status, not forge's: `forge test … \| tail`, `> log; echo exit=$?` → `forge: ok`, `0 failed` hard-coded; only `set -o pipefail; forge test … \| tail` surfaces `[FAIL]` lines. Phase-1 "PoC passes" claims were mostly unreadable; verdicts always came from the verifier's replay | scripted mock, 4 command shapes; n1 / p4 (v2) |
| E8 | Output cap: after reading the sources the model reasons past 8192 output tokens and returns an empty turn (`finish_reason: length`, 8191 reasoning tokens); the critic then rejects the "empty" submission and the turn is repeated | 4 empty turns in 6 v1 trials; p3: two in a row |
| E9 | The overlay's pinned constraint "Never modify or delete existing files under `test/`" covered the agent's own PoCs and is re-asserted after every compaction, contradicting the only revision path M10 leaves; now names `test/regression/` only (all arms) | n2 (v1): `apply_patch` on its own PoC right after a compaction |
| E10 | Context compaction is frequent (39 compactions in 22 of 25 candidate dev trials, up to four in one trial) and drops the loaded skill body; the body was re-loaded afterwards in one trial out of 24, the M02 index line is the only skill text that always survives | `compaction_checkpoint` vs `skill_load` step numbers, 30 candidate trials |
| E11 | `M08` critic at stop: two of the twelve held-out trials ended with `max_stop_retries_exceeded` (bare p7, no report; candidate n3, report already on disk and judged clean); in the superseded first p5 run two more did, both with the report on disk | `termination_kind` of the shard reports |
| E12 | `M10` default high-risk patterns include `rm -rf` / `rm -fr` → approval → unattended run ends | n1 (v3), step 11 |

## 8. Caveats

- One trial per cell and no repeats: the size of run-to-run noise on this split is not
  measured, so the per-case verdicts should be read as single draws. The statements that do not
  depend on a single draw are mechanism-level: the candidate wrote the report file in every
  trial, loaded the skill in every trial, followed `rm` + rewrite whenever it revised a PoC
  (its one M10 kill happened while editing a post-fix test), and the baseline was killed by M10
  before reporting in 4 / 4 trials — 6 / 10 across both splits.
- Single model (`glm-5.3-flash`), single seed of the obfuscator, one overlay. Appendices were
  never loaded by this model; a different model may pull them, which is why the `no_*`
  variants remain in the suite.
- The oracle credits the seeded root cause only. On p7 the candidate found a second, more
  severe bug (vault drain) that is not scored; on n1 / n2 the candidate found real bugs in the
  hardened negatives before they were fixed (§6).
- Tokens are summed over `model_response` usage events (input + output, cache discounts not
  applied).
