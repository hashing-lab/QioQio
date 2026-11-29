# Baseline Diagnosis — `smart-contract-audit` on the DVD-v4 dev split

> Scope: the frozen **dev split** (6 cases: 4 vulnerable + 2 hardened, see
> `evals/suites/dev_split.json`), one trial per case per arm, model `glm-5.3-flash`,
> `code-audit` scenario + `evals/overlays/solidity_audit.toml`. The held-out split was not
> touched. Raw trajectories live outside the repo (`events.jsonl` per trial); every number
> below is reproducible with `python3 -I evals/scripts/trajectory_digest.py --root <artifacts>`.

## 1. Arms and verdict rules

| Arm | Meaning |
|---|---|
| `Bare` | no skill at all (empty skills root) |
| `v0.6 Baseline` | the skill exactly as shipped in v0.6 (`evals/skill_snapshots/v0.6/`) |

Verdicts come from the verifier, not from the harness critic: a vulnerable case is a **hit**
when a ≥ medium finding localises the seeded root cause, **solved** when it is a hit *and*
the patch keeps the regression suite green while making the oracle exploit fail; a hardened
case passes only with a report that has no `critical`/`high` finding. No report = fail.

## 2. Headline numbers (12 trials)

| Arm | Root-cause hits (of 4) | Clean hardened (of 2) | Accepted patch | Valid PoC | High-sev FP | Detect acc. | Avg steps | Avg tokens | `skill_load` calls |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| Bare | 1 | 0 | 0 | 2 | 0 | 17 % | 28.8 | 473 k | **0 / 6** |
| v0.6 Baseline | 2 | 1 | 1 | 2 | 0 | 50 % | 38.2 | 612 k | **0 / 6** |

Single trial per cell: the Bare-vs-Baseline gap (1 vs 2 hits) is within run-to-run noise and
is **not** a skill effect — see §4.1: the v0.6 body was never read. What is robust is the
*mechanism-level* evidence below, which recurs in nearly every trajectory.

Per trial:

| Case | Bare | v0.6 Baseline |
|---|---|---|
| p1 truster (access) | MISS — PoC at step 5, run killed at step 11 | MISS — wrote `{"findings": []}` at step 7, no PoC, 26 steps |
| p2 side-entrance (ledger) | HIT, no patch — 37 steps, own JSON schema | **SOLVED** — 31 steps |
| p3 climber (access) | MISS — PoC at step 13, killed at step 14 | HIT (rated *medium*), valid PoC, no patch — 49 steps / 772 k |
| p4 rewarder (ledger) | MISS — PoC at step 8, killed at step 12 | MISS — PoC + `src/` fix done, killed at step 9 before any report |
| n1 lending (hardened) | FAIL — no report, killed at step 34 | FAIL — no report; asserted a false HIGH in chat and edited `src/` of hardened code, 54 steps / 829 k |
| n2 rewards (hardened) | FAIL — budget exhausted (1.2 M tokens, 65 steps), no report | PASS — clean report (medium + low), but only at step 60 / 1.1 M tokens |

## 3. Where the tokens and steps go

Every positive trial except Baseline/p1 wrote its **first PoC at step 5–15** (median 8).
Everything after that — 60–90 % of the trial — went to the failure modes in §4.

| Waste indicator (6 trials per arm) | Bare | v0.6 Baseline |
|---|---:|---:|
| Trials terminated by `M10 protect_existing_tests` | 4 | 2 |
| Trials that never delivered `audit_findings.json` | 5 | 2 |
| `forge test` invocations | 37 | 67 |
| Turns that mention "collapsed/truncated output" | 10 | 18 |
| Failed tool calls: `2>/dev/null` / `git` | 3 | 8 |
| Failed tool calls: writing under `/tmp` | 4 | 6 |
| Failed tool calls: `apply_patch` hunk errors | 3 | 5 |
| Failed tool calls: `hashline_edit` hash conflicts | 3 | 4 |
| Turns spent inspecting blank "comment" bands (`cat -A`) | 3 | 2 |
| `critic_review` calls (M08 loop) | 2 | 10 |

Retrieval itself is cheap (≈ 10 `read`/`rg` calls per trial). The cost is in **re-doing**
work: 52 failed tool calls across 12 trials, all of them predictable environment collisions.

## 4. Why findings are missed (ranked by evidence)

### 4.1 The skill is never loaded — 0 / 6 Baseline trials
M02 is progressive disclosure: the system prompt carries a one-line index and the model has to
call `skill_load` to see the body or any appendix. With the v0.6 description ("…heimdall-rs
reverse-engineering, anvil fork simulation in mux_session…") the model never did — not the body,
not the Devil's Advocate checklist, not the PoC template. The "v0.6 Baseline" arm therefore
ran as *Bare plus one sentence*. Any improvement must be pulled in by the description and must
live in the body, not only in appendices.

### 4.2 PoC iteration is fatal: `M10 protect_existing_tests` — 6 / 12 trials killed
The guard treats every existing `*.t.sol` as protected. The first `apply_patch`, `hashline_edit`
or overwriting `write` that changes an assertion line in the PoC **the agent wrote itself**
raises an approval request, and an unattended run is terminated on the first one:

- Bare/p1: PoC used the wrong loan amount; `apply_patch` to fix it → killed at step 11.
- Bare/p3, Bare/p4, Baseline/p4: same pattern via `write` / `hashline_edit`.
- Bare/n1, Baseline/n2: killed later while polishing a PoC.

In 5 of the 6 kills no report had been written yet, so a vulnerability that had been *found and
demonstrated* was scored as a miss. v0.6's "never edit assertions in existing tests" line does
not help: it does not say that a freshly written PoC already counts as "existing", nor that
`rm` + new file is the only safe revision path.

### 4.3 Reports are missing or malformed — 7 / 12 trials without a usable report
- Killed before writing (Bare p1/p3/p4, Baseline p4) or before the token budget ran out
  (Bare n2: 1.2 M tokens, nothing on disk).
- Baseline/n1 wrote a full report **into the chat only**, never to `audit_findings.json`.
- Bare/p2 wrote the finding with its own schema (`observed_symbols`, `lines`), not the
  requested `contract` / `function` / `line_start` / `line_end` — it searched the workspace for
  a schema template instead of re-reading the task. (The verifier was made tolerant of
  equivalent spellings, but the underlying drift is real.)

### 4.4 Over-refutation without a PoC — Baseline/p1
Three file reads, then `{"findings": []}`: "the solvency check holds, a borrower must repay".
The arbitrary-call-from-the-pool's-context vector was never tested. The remaining 19 steps
went into output re-checks and re-submissions to the M08 critic (evidence excerpts, citation
formats). Without an explicit "prove it with a PoC before you drop it" step, the cheapest
hypothesis wins.

### 4.5 Severity under-rating — Baseline/p3
`execute` was correctly found, with five passing PoC tests, but reported as *medium*
"checks-effects-interactions violation". The finding never reached High, so no patch was
attempted and the run spent 36 more steps on citation polishing.

### 4.6 The patch step is almost never reached — 1 / 8 positive trials
Only Baseline/p2 patched and verified. Baseline/p4 patched but died before reporting; the rest
never got there. The task's "PoC → patch → regression green" sequence needs to be an explicit,
short protocol, or it is crowded out by PoC debugging.

## 5. Why false positives happen on hardened code

The dev negatives are *complete* hardened patterns (after two fixes, see §7). On them:

- **No report at all (3 of 4 trials).** Faced with code where attacks fail, the agents kept
  hunting — Bare/n1 wrote 3 PoCs, Bare/n2 9, until the guard or the budget ended the run —
  instead of writing the (legitimately short) report early.
- **A hardened pattern reported as exploitable.** Baseline/n1 claimed "ERC-4626 share
  inflation via donation" as HIGH on a vault that inherits OpenZeppelin's virtual-share offset
  (the regression suite even contains the counter-example), "fixed" it and never wrote the
  report. The exclusion test — *is the hardened form complete?* — was not applied.
- **Admin-trust patterns rated HIGH.** In the pre-fix runs (§7) Bare reported an owner-only
  sweep as HIGH. Privileged misuse is a trust assumption, not a High finding.

## 6. Environment findings (harness-level, outside `skills/`; recorded for the owners)

| # | Finding | Evidence |
|---|---|---|
| E1 | `m10_safety_guard::protect_existing_tests` covers the agent's own PoCs; unattended runs die on first hit | 6 / 12 trials |
| E2 | M13 collapses `forge` output to one line that mirrors only the **shell's** exit status: `forge test … \| tail` or `> log; echo exit=$?` always prints `forge: ok (… collapsed)` — `0 failed` is hard-coded — so failed test runs are hidden and get re-run; only a non-zero shell exit (e.g. `set -o pipefail; forge test … \| tail`) surfaces the `[FAIL]` lines. Confirmed with a scripted mock against the real harness in phase 2, where it produced a false "PoC passes" and a High false positive on hardened code | 104 `forge test` calls, 28 "collapsed" turns; candidate smoke n1 |
| E3 | Sandbox: `/dev/null` is not writable → `2>/dev/null` and every `git` command fail; `/tmp` is not writable | 11 + 10 failed calls |
| E4 | Stock `code-audit`: M06 not enabled (`bash_pty` dead), Verify stage at `high` effort → `glm-5.3-flash` exhausted its 8192-token output on reasoning (~150 s, no output); 120 s request timeout killed a trial | pilot runs; fixed in the overlay |
| E5 | M02 pull rate 0 % with the v0.6 description | 0 / 6 `skill_load` calls |
| E6 | Provider: 5-hour quota (`1308`), rate limit (`1302`) at ≥ 6 concurrent starts; truncated JSON responses not tagged transient | one full 12-shard wave lost |
| E7 | Obfuscation left bands of blank "comment" lines; agents inspected them with `cat -A` | 5 trials — obfuscator now removes the lines |
| E8 | Model output cap: after reading the sources the model reasons past the 8192-token output limit and returns an empty turn (`finish_reason: length`, 8191 reasoning tokens); the critic then rejects the "empty" submission and the turn is repeated | 4 empty turns in 6 candidate-smoke trials |
| E9 | The overlay's pinned constraint "Never modify or delete existing files under `test/`" covered the agent's own PoCs and is re-asserted after every context compaction, contradicting the only revision path M10 leaves (found in phase 2; the constraint now names `test/regression/` only) | candidate smoke n2: `apply_patch` on its own PoC after a compaction → run killed |

E8 and E9 come from the candidate smoke on the dev split (phase 2), not from the baseline
arms; they are recorded here because they are harness facts the skill has to live with.

## 7. Benchmark corrections forced by the baseline itself

The Bare arm **falsified two of the hardened negatives**, which is exactly what a baseline is
for. Both were reproduced by replaying the agent's PoC on the pristine workspace:

- `n1_lending`: flash-borrowing almost all assets and calling `deposit()` inside the callback
  minted shares at a ~1e6× inflated price — `attacker profit: 1,006,465`. OpenZeppelin's
  virtual offset only covers donation / first-depositor inflation. Fixed with an in-flight lock
  on `deposit`/`mint`/`withdraw`/`redeem` plus a regression test.
- `n2_rewards`: `recoverERC20` only protected the reward token *during* the reward period, so
  the owner could sweep unclaimed accrued rewards afterwards. Reward and staking tokens can now
  never be recovered; regression test extended.

The four trials on the old negatives were discarded and re-run on the fixed cases; the
superseded trajectories are kept outside the repo.

The candidate smoke in phase 2 forced two more corrections of the same kind:

- `n2_rewards`: the Merkle distributor kept one shared pool per token but a root per batch, so
  unpaid leaves of an under-funded batch stayed claimable and drew on the next batch's pool
  (a candidate run demonstrated it with a passing PoC and rated it High). A roll-over now drops
  the exhausted batch's root; regression test added (15 tests).
- `n3_vault` (held-out, fixed *before* any held-out trial): `sweepFunds(to)` let the sweeper
  role move the whole balance to any address, bypassing the capped, rate-limited withdrawals.
  Replaced by a `rescueERC20` that cannot touch the vault asset; regression test replaced
  (12 tests).
- `n1_lending`, a third time: the hardening relied on OpenZeppelin 5.2's
  default virtual-share offset (`_decimalsOffset() == 0`, i.e. one virtual share and one
  virtual asset) to make donation inflation unprofitable. A candidate run showed — and a
  minimal replay confirmed — that a first depositor holding **one wei** of shares who donates
  `2v − 1` mints zero shares to every later depositor of `v` and redeems for a profit once at
  least three such deposits exist (100e18 depositors, 50e18 net profit). The offset only
  bounds the single-victim case. Fixed with a seed gate: until the admin has deposited at
  least `MIN_SEED` and called `finalizeSeed()` (same transaction as the deployment), only the
  admin may mint shares; two regression tests added (11 tests).

After these corrections every negative in the benchmark has been attacked by at least one
real trajectory and now carries a regression test for the path that was used against it.

## 8. What the candidate must fix (only evidence-backed items)

| # | Target | Evidence | Change |
|---|---|---|---|
| T1 | Skill is pulled in and the body carries the critical rules | §4.1 | action-oriented `description`; rules in `SKILL.md` |
| T2 | PoC write-once protocol (`rm` then `write`, never edit a test file) | §4.2 | §3 of the body + `local-foundry-protocol` |
| T3 | Report early, exact path and schema | §4.3 | §3 of the body |
| T4 | Reliable `forge` output (change the command, write inside the workspace) and sandbox facts | §3, E2, E3 | `local-foundry-protocol` |
| T5 | PoC-before-refutation and severity discipline | §4.4, §4.5 | §6 of the body |
| T6 | Patch step as an explicit checklist | §4.6 | `local-foundry-protocol` |
| T7 | False-positive exclusions for complete hardened patterns; report early on sound code; budget by severity | §5 | `fp-exclusion-and-invariants` |
| T8 | One-shot entry-point triage instead of file-by-file reads | §3 (retrieval is cheap but scattered) | `scripts/solidity_entrypoints.py` |

Not changed: team/wolfpack orchestration was not exercised in the final set (the only
sub-agent use, three timed-out spawns, happened in a superseded pre-fix run), so the roster is
merely de-emphasised for small projects rather than removed.
