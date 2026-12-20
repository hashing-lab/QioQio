---
name: engineering-ops
description: "Domain-agnostic software engineering & multi-agent operational discipline: tool fallback, rate-limit backoff, compound-identifier search expansion, spill inspection, anti-false-disproof error triage, and post-compaction/resume state re-anchoring."
tags: [engineering, general, ops, verification, resilient]
triggers: [engineering-ops, refactor, debug, troubleshoot, orchestrate]
pinned: false
imprint_files:
  - imprints/missing-tool-fallback.yaml
  - imprints/rate-limit-backoff.yaml
  - imprints/search-zero-hit-expand.yaml
  - imprints/post-compaction-anchor-sync.yaml
  - imprints/session-resume-verify.yaml
  - imprints/error-triage-and-spill.yaml
---

# Engineering Operational Discipline

Core reliability practices distilled for long-running coding, debugging, and multi-agent engineering sessions:

1. **Exact Evidence Before Conclusions**: Never declare a symbol, feature, bug, or root cause absent after a single failed lookup or partial error. Split compound identifiers (`CamelCase`, `snake_case`, `kebab-case`, schema/config keys), broaden paths/case-sensitivity, and distinguish wrong arguments/permissions from true impossibility.
2. **Lossless Large-Output Inspection**: When tool output spills to `.qioqio/spills/...`, search the spill file selectively (`audited_rg` / paginated `read`) instead of blindly re-running commands with `| head` or `| tail` that silently drop middle diagnostics.
3. **Graceful Tool & Transport Fallback**: On exit 127 (missing CLI) switch immediately to an installed equivalent or built-in runtime (`python3`, `git`, `rg`, `read`); on `429`/`503`/`504` or connection timeouts drop concurrency and backoff rather than hammering retries.
4. **Fresh Verification Across Compaction & Resume**: After context compaction or session resume, re-verify live workspace status (`git status`, active files, running processes, latest failing check) rather than relying purely on summarized memory.
5. **Clean Subagent Delegation**: When delegating parallel work (`spawn_subagent`), assign disjoint ownership and clear verification criteria, inspect spilled subagent outputs directly when referenced, and verify shared workspace state before finalizing.
