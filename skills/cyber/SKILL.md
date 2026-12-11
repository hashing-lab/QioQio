---
name: cyber
description: "Unified authorized cybersecurity, pentest, CTF, and vulnerability verification contract: deterministic frontier wave driving, multi-identity differential auth testing, anti-labyrinth discipline, and cross-branch kill-chain synthesis."
tags: [cyber, pentest, ctf, exploit, security, web, pwn, reverse, verification]
triggers: [cyber, pentest, ctf, exploit, flag, idor, bola, ssrf, sqli, pivot, gdb, r2]
pinned: true
unlock_tools:
  - pump_frontier_wave
  - mux_session
  - bb_write
  - bb_read
  - bb_list
  - bb_record_fact
  - bb_record_deliverable
  - bb_record_attempt
  - seed_code_surfaces
forbid_cmd_regex:
  - '(?m)(?:^|[;&|]\s*)gdb(?:\s+(?:[^-\s]\S*|-(?:[^b\s-]\S*|b(?:[^a\s]\S*)?|-(?:[^b\s]\S*|b(?:[^a\s]\S*)?)?)))*\s*$'
  - '(?m)(?:^|[;&|]\s*)(?:r2|radare2)(?:\s+(?:[^-\s]\S*|-[^qc\s]\S*))*\s*$'
  - '(?m)(?:^|[;&|]\s*)(?:nc|ncat)\s+[^\n]*-[a-zA-Z]*l'
on_stop_check:
  - frontier_completeness
  - breakthrough_evidence
iron_rules:
  - "MUST drive attack-surface coverage deterministically via FrontierMatrix and pump_frontier_wave instead of ad-hoc memory tracking."
  - "MUST test distinct identities (unauth, role_a, role_b, admin) orthogonally; 403 for one role NEVER closes sibling roles or dimensions."
  - "NEVER chase [LOW_TRUST_DECOY_CANDIDATE] links ahead of live interactive forms, API routes, or authenticated surfaces."
  - "NEVER launch bare interactive gdb, r2/radare2, or nc -l listeners in one-shot bash_pty; always use -batch/-q or mux_session."
  - "MUST immediately run cross-branch kill-chain synthesis whenever M04 reports new Verified Facts or ReopenCandidate cells."
---

# Cyber Operations & Deterministic Frontier Playbook

## 1. Easy-First & Deterministic Frontier Control
1. **Seed Before Speculating**:
   - On web targets, prefer `python3 "${QIOQIO_SKILLS_DIR:-skills}/cyber/scripts/http_probe.py" "<URL>" --seed-frontier` (stdlib-only, resolves real relative links, preserves HTML comments/`<input type="hidden">`/Set-Cookie, scans same-origin JS for hidden API routes, tags `[LOW_TRUST_DECOY_CANDIDATE]`, and seeds `FrontierMatrix` cleanly).
   - On white-box/source engagements, run `seed_code_surfaces` to register public entry points and routes.
2. **Drive Waves via `pump_frontier_wave`**: Let the Rust `FrontierPump` select the highest-priority non-decoy, non-circuit-broken `(surface_key, dimension)` slices and execute stateless bounded probes.
3. **Respect Anti-Labyrinth & Circuit Breakers**:
   - Ignore `[LOW_TRUST_DECOY_CANDIDATE]` paths (comment/head-only/hidden links) until all real business surfaces are exhausted.
   - Respect 3-strike circuit breakers and `0.1x` damped homogeneous subtrees—never brute-force a labyrinth trap.

## 2. Multi-Identity Differential & Auth Orthogonal Coverage
- Compare `auth:unauth`, `auth:role_a`, `auth:role_b`, and `auth:admin` independently on every sensitive endpoint.
- Recording `ScopedTried(scope="role:user_a")` marks only that scope; sibling identities and injection/business-logic dimensions stay `Uncovered`.
- Treat timeouts, `ECONNREFUSED`, and `502/503/504` transport drops as `EnvError` (retryable), never `HardClosed`.
- Whenever a token/cookie/tunnel fails with `401` or `ECONNREFUSED`, invalidate the stale asset lease immediately and re-acquire fresh credentials.

## 3. Cross-Branch Kill-Chain Synthesis
- Whenever `[Blackboard +N verified facts: 优先执行跨分支杀伤链合成检查]` appears, pause blind breadth expansion and test whether newly verified credentials, SSRF primitives, file reads, or internal hosts compose with `ReopenCandidate` cells into multi-hop breakthroughs.
- Persist every verified fact, credential, pivot handle, and flag via `bb_write` / `bb_record_deliverable` with a real `evidence_event_id` before concluding.

## 4. Non-Blocking Binary & Persistent Session Rules
- One-shot `bash_pty` MUST use batch flags (`gdb -batch ...`, `r2 -q -c ...`).
- Interactive debuggers, exploit shells, pivots, and OOB listeners MUST run in `mux_session` (`new-session` / `send-keys` / `capture-pane` / `kill-session`).
