---
name: code-audit
description: "Deterministic white-box security code audit playbook backed by M14 FrontierLedger and FrontierDriver: AST/static surface seeding via seed_code_surfaces and $QIOQIO_FRONTIER_SINK, cross-probe ProtocolInvariants, shallow baseline backoff, and file:line evidence verification."
tags: [code-audit, security-review, static-analysis, sast, audit, whitebox, vulnerability]
triggers: [code audit, security audit, vulnerability review, audit codebase, taint, access control, auth bypass]
unlock_tools:
  - seed_code_surfaces
  - frontier_upsert
  - frontier_record_result
  - frontier_record_evidence
  - frontier_register_invariant
  - pump_frontier_wave
on_stop_check:
  - frontier_completeness
iron_rules:
  - "MUST seed the entry-point denominator deterministically via seed_code_surfaces or $QIOQIO_FRONTIER_SINK before deep-diving individual files."
  - "MUST bind every reported finding or closure to concrete file:line citations and a real evidence_event_id via frontier_record_evidence / frontier_record_result."
  - "NEVER mark a surface HardClosed after shallow syntax/build/tool errors or partial single-branch checks; record ScopedTried(expandable=true) with the exact checked scope fingerprint."
  - "MUST register verified repository build, test, or middleware invariants via frontier_register_invariant (<=120 chars) so subsequent 0-history probes inherit them automatically."
prohibitions:
  on_reasoning_guard:
    - "PROHIBITED: Never trace deep multi-hop dataflow, state transitions, or byte/format math purely in thought text. Immediately verify via targeted code reads, search tools, or a minimal reproduction script."
imprints:
  - id: audit_structured_search_first
    priority: high
    decay_turns: 1
    cooldown_turns: 8
    max_fires_per_session: 2
    suppress_on_ledger_delta: true
    trigger:
      kind: fallback_tool_streak
      tool_names: [bash_pty, bash, shell]
      min_streak: 4
    cancel_on_tools: [audited_rg, ast_grep_wrapper, read]
    require_tools_unlocked: [audited_rg]
    body: |
      Prefer structured code-search tools over repeated shell loops so findings bind cleanly to exact `path:line` citations:
      - Exact symbol/callsite lookup: `audited_rg(pattern="<symbol>", path="<dir>")`
      - Structural AST pattern match (if unlocked): `ast_grep_wrapper(pattern="<ast>", lang="<lang>")`
      - Targeted verification: `read(path="<file>", offset=<line>, limit=120)`
  - id: audit_spill_targeted_read
    priority: normal
    decay_turns: 2
    cooldown_turns: 4
    trigger:
      kind: output_spill
      spill_tags: [truncated, minified]
    cancel_on_tools: [read, audited_rg]
    body: |
      Output spilled/truncated. Use `audited_rg` on the spill file or target path, then `read` exact line ranges around matched sinks instead of re-running wide dumps.
  - id: audit_post_compaction_resync
    priority: high
    decay_turns: 2
    cooldown_turns: 4
    trigger:
      kind: post_compaction
    cancel_on_tools: [read, audited_rg, frontier_record_evidence]
    body: |
      Context compacted — re-verify every reported `path:line` citation via `read`/`audited_rg` before emitting findings, keep unverified single-branch checks as `scoped_tried(expandable=true)`, and register verified build/middleware invariants via `frontier_register_invariant`.
  - id: audit_stall_narrow_hypothesis
    priority: high
    decay_turns: 1
    cooldown_turns: 4
    suppress_on_ledger_delta: true
    trigger:
      kind: stall_warning
      min_stall_steps: 2
    cancel_on_tools: [frontier_record_result, frontier_record_evidence]
    body: |
      Repeated identical check detected. Inspect `prior_invocations` or read the concrete callee definition, or record `outcome="scoped_tried"` (`expandable=true`) with the exact checked scope and advance to the next uncovered entry point.
---

# White-Box Code Audit & M14 Frontier Playbook

## 0. Hard Prohibitions
- **Zero Mental Dataflow/Math Simulation**: NEVER trace deep multi-hop taint chains, complex state transitions, or byte/format math purely in thought text; immediately verify with targeted file reads, search tools, or a minimal reproduction script.
- **Zero Uncited Findings or Premature `HardClosed`**: NEVER report a vulnerability without concrete `file:line` + `evidence_event_id`, and NEVER mark a surface `HardClosed` on build/tool errors or single-branch checks.

## 1. Deterministic Surface Seeding (`seed_code_surfaces` & `$QIOQIO_FRONTIER_SINK`)
1. **Enumerate the Denominator First**:
   - Run `seed_code_surfaces` on the target workspace to register public routes, RPC handlers, exported functions, and contract entry points into `M14::FrontierMatrix` automatically.
   - For custom frameworks, DSLs, or large `.spills/` analysis dumps, stream additional nodes directly into `$QIOQIO_FRONTIER_SINK` as JSONL:
     ```sh
     echo '{"uri":"src/api/billing.rs::refund","dims":["access_control","state_integrity"],"trust":"confirmed"}' >> "$QIOQIO_FRONTIER_SINK"
     ```
   - Mark verified reachable entry points as `"trust":"confirmed"` (blocks early stop until audited), static string/config hints as `"trust":"inferred"` (scheduled without deadlocking stop), and dead/commented code as `"trust":"isolated_noise"`.

## 2. Cross-Probe `ProtocolInvariant`s
- As soon as you verify a repository-wide technical invariant (auth middleware wiring, custom build/test flags, feature gates, sanitizer/framework rules), register it via `frontier_register_invariant(key, rule)` (`<= 120` chars, cap 10 active entries).
- Every 0-history cold audit probe automatically receives these invariants inside `<frontier_probe_slice>`, eliminating repeated build/config mistakes across waves.

## 3. Shallow Baseline & Exponential Backoff Discipline
- **Phase 1 Breadth Sweep**: Audit each `Confirmed Uncovered` entry point with a focused check covering authority/access control, input validation/taint sinks, and state/accounting invariants.
  - Record confirmed vulnerabilities via `frontier_record_evidence(kind="verified_fact" | "deliverable", ...)` citing exact `path:line` + `evidence_event_id` (and `.spills/` path for large traces).
  - Record subtle non-exploitable anomalies (missing checks, unsafe assumptions, weak preconditions) via `frontier_record_evidence(kind="interesting_primitive", ...)` so the stateless `Synthesizer` can chain cross-module primitives.
  - If a partial/scoped check yields zero findings, record `frontier_record_result(outcome="scoped_tried", scope="<checked_aspect>", expandable=true)` so the cell decays (`0.25^k`) behind remaining `Uncovered` surfaces instead of stalling breadth.
  - Only mark `HardClosed` when the complete security property is proven enforced in code (never on build failure, missing dependency, or single-path inspection).
- **Phase 2 Deepening Recall**: Once all `Confirmed Uncovered` entry points are covered, `FrontierDriver` automatically recalls non-exhausted `ScopedTried(expandable=true)` surfaces for deeper cross-file dataflow, race/reentrancy, or boundary analysis using strictly non-overlapping `scope` keys.
- **Profile Before Hypothesis (Opaque / Partially Stripped Transforms)**: When auditing obfuscated, serialized, or partially stripped data-transform routines, run a short `python3` script via `bash_pty` to measure byte-frequency distribution, entropy, and periodic autocorrelation first; prioritize low-depth compositions of locally observed constants/primitives before testing complex external schemes, and rank candidate outputs via soft structural/printable-ASCII scoring instead of unverified case-sensitive literal filters.
- **Invariant Falsification & `prior_invocations` Counterexample Reuse**: On entering `<frontier_probe_slice>`, inspect `prior_invocations` and `$QIOQIO_ARTIFACTS_DIR/invocations/` first to see which boundary inputs or counterexample scripts were already executed on this surface; build minimal differential repros that progressively falsify checked safety-invariant branches and focus exclusively on uncovered paths.
- **Zero Free-Text Handoff**: `M14` prohibits free-text scratchpads or subjective TODOs across cold waves; every handoff travels strictly through `EvidenceRecord`s, `ProtocolInvariant`s, and `FrontierMatrix` state.
