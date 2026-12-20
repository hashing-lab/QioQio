---
name: openfact-curator
description: "Portable OpenFact (Fact Cloud) research & curation workflow for ANY AI agent (Claude Code, Codex, Cursor, Antigravity, qioqio-harness). Search, record, revise, verify, merge, and export deterministic, redacted OpenFact v1.0 packs (directory or .ofpack.tar.gz) via native `qioqio-harness fact-mcp` / `fact` CLI or the bundled zero-dependency Python CLI `scripts/openfact_pack.py`."
tags: [openfact, fact-cloud, research, curation, knowledge-pack, mcp, portable]
triggers: [openfact, fact cloud, fact pack, ofpack, curate facts, export facts, fact-mcp]
---

# OpenFact Curator — Portable Cross-Agent Fact Cloud Skill

Use this skill whenever an AI agent is researching a codebase, protocol, runtime, or vulnerability surface and needs to **read existing verified facts** and **emit reusable OpenFact v1.0 artifacts** (Git-friendly directories or `.ofpack.tar.gz` archives) that import losslessly into QioQio Fact Cloud (`qioqio-harness fact import`) or any other OpenFact-compatible agent.

## 1. Choose Execution Mode Automatically

Check whether `qioqio-harness` is available (`command -v qioqio-harness`):

| Mode | When to Use | Interface |
| --- | --- | --- |
| **Mode A1 — MCP (`fact-mcp`)** | Agent supports MCP (Claude Code, Codex, Cursor, Antigravity) AND `qioqio-harness` is installed | Mount `qioqio-harness fact-mcp` stdio server (exposes `fact_search`, `fact_get`, `fact_graph`, `fact_record`, `fact_revise`, `fact_feedback`, `fact_stats`) |
| **Mode A2 — Native CLI** | Agent runs shell commands AND `qioqio-harness` is installed | `qioqio-harness fact {search,get,graph,add,revise,export,import,stats}` |
| **Mode B — Standalone Python** | Any external environment **without** `qioqio-harness` (requires only Python 3.9+ stdlib) | `python3 <skill_dir>/scripts/openfact_pack.py {init,search,get,add,revise,merge,verify,export}` |

### Ready-to-Use MCP Server Config (Mode A1)

Add to any MCP-compatible client (`claude_desktop_config.json`, `.mcp.json`, Codex/Cursor MCP settings):

```json
{
  "mcpServers": {
    "openfact": {
      "command": "qioqio-harness",
      "args": [
        "fact-mcp",
        "--facts-dir", "/path/to/shared/facts",
        "--read-vaults", "global,domain/research",
        "--write-vault", "domain/research",
        "--caller", "external-agent"
      ]
    }
  }
}
```

Pass `--read-only` to expose read-only research lookups (`fact_search`, `fact_get`, `fact_graph`, `fact_stats`) without permitting writes.

---

## 2. Five Curation Iron Rules (Required in All Modes)

1. **Search-Before-Write (Zero Duplicates)**:
   - Before recording any new fact, search existing facts on the same `surface` prefix or `component`.
   - If an existing fact covers the same mechanism/component, **revise** it (`fact_revise` / `revise --action update_claim` or `add_evidence`) instead of inserting a near-duplicate.
2. **Canonical Schema & Naming Contract**:
   - `kind`: choose strictly from `invariant`, `observation`, `mechanism`, `negative_finding`, `hypothesis`, `constraint`.
   - `surface`: use deterministic `::` hierarchy `<stack_or_product>::<subsystem>::<mechanism>` (e.g., `php::runtime::nonfatal_include_side_effects`, `docker_net::bridge_dns::service_hostname_resolution`, `http::multipart::bare_cr_parser_differential`). Never put ephemeral IPs or URLs in `surface`.
   - `aspect`: choose from `structure_and_surface`, `state_and_identity`, `dataflow_and_input`, `computation_and_transform`, `runtime_and_trace`, `dependency_and_pivot`.
   - Always populate `scope` (`--component`, `--version-range`, `--subject`, `--environment`) and attach a concrete `--evidence-locator` (source file+line, CVE/GHSA ID, RFC/doc URL, or deterministic reproduction command).
3. **Epistemic Discipline (Anti-Self-Coronation & Anti-False-Disproof)**:
   - **Anti-Self-Coronation**: Agent-authored facts without deterministic host verification or human confirmation MUST stay at `observed` (with supporting evidence) or `hypothesis` (without evidence) — never self-promote unverified guesses to `verified`.
   - **Anti-False-Disproof**: NEVER record a `negative_finding` from a timeout, transport error, or inconclusive test (`env_error`/`inconclusive`). Every valid `negative_finding` MUST specify a non-empty `--tested-scope` AND a non-empty `--untested-gap`, defaulting to `closure_proof=bounded_sample`.
   - **Excerpt Ceiling**: Keep inline `--excerpt` `<= 4096` bytes; reference larger logs/files via `--evidence-locator`.
4. **Shareable Hygiene & Redaction Redlines (`visibility=shareable`)**:
   - **NEVER** include ephemeral container/bridge IPs (`10.x`, `172.16-31.x`, `192.168.x`), temporary local tunnel/listener ports, transient filenames, plaintext credentials/API keys/tokens, local user home paths (`/home/<user>/`, `/Users/<user>/`), or single-challenge spoilers/flags.
   - Phrase every shareable fact generically by **component + version range + protocol/runtime mechanism** so it transfers cleanly across engagements and repositories.
   - Put engagement-specific or unverified working notes in `visibility=private` (or a scoped vault like `engagement/<name>`), NOT `global/shareable`.
5. **Deterministic Export & Fail-Closed Verification**:
   - Every exported OpenFact Pack v1.0 MUST contain `manifest.json` (`pack_schema_version: "1.0"`, SHA-256 checksums for all 5 JSONLs, `redaction_report`), `facts.jsonl`, `evidence_refs.jsonl`, `relation_edges.jsonl`, `entity_aliases.jsonl`, `curation_log.jsonl`, and optional `SUMMARY.md`.
   - For `.ofpack.tar.gz` archives, always write POSIX `USTAR` regular-file entries (no PAX extended headers, no symlinks).
   - Before delivering or sharing a pack, run `verify` (and `qioqio-harness fact import --dry-run <pack>` when available) and confirm `errors == []` and `secrets_redacted == 0` / `local_paths_redacted == 0` on clean exports.

---

## 3. Standalone Workflow (`scripts/openfact_pack.py` — Zero Dependencies)

Set `PACK=./openfact-pack` (working directory) and `CLI=<skill_dir>/scripts/openfact_pack.py`:

```bash
# 1. Initialize a new pack (or merge an existing seed pack to search before writing)
python3 "$CLI" init "$PACK" --vault global --publisher research-team
python3 "$CLI" merge "$PACK" /path/to/existing-seed-pack

# 2. Search-Before-Write (works on both unpacked dirs and .ofpack.tar.gz)
python3 "$CLI" search "$PACK" --query "multipart parser" --surface "http::" --json

# 3. Record a new generalized fact (epistemic gates enforced automatically)
python3 "$CLI" add "$PACK" \
  --vault global --visibility shareable \
  --kind mechanism \
  --aspect dataflow_and_input \
  --surface "http::multipart::bare_cr_parser_differential" \
  --component "reverse-proxy / WSGI" \
  --subject "multipart header line-ending differential" \
  --title "Reverse-proxy vs WSGI multipart header differential on bare CR (0x0D)" \
  --claim "Some proxies treat bare CR (0x0D) as a header line terminator while downstream WSGI/framework parsers require CRLF, causing header boundary disagreement." \
  --evidence-kind reproduction_run \
  --evidence-locator "local_replica:nginx+wsgi:bare_cr_test.py" \
  --evidence-summary "Reproduced parser boundary split across proxy and backend" \
  --host-verified --verified \
  --model "claude-sonnet" --role "research" \
  --tag http --tag multipart

# 4. Record a bounded negative finding (requires --tested-scope and --untested-gap)
python3 "$CLI" add "$PACK" \
  --vault global --visibility shareable \
  --kind negative_finding \
  --surface "acme_cms::auth::password_reset_token" \
  --title "Password reset tokens are 256-bit CSPRNG in Acme CMS >= 4.2" \
  --claim "Direct token prediction is infeasible because random_bytes(32) generates 256-bit tokens." \
  --tested-scope "Static audit of reset.php token generator in v4.2.1" \
  --untested-gap "Did not audit Host-header poisoning or rate limiting on reset email delivery" \
  --closure-proof structural_proof \
  --evidence-kind static_citation \
  --evidence-locator "src/auth/reset.php:42-58"

# 5. Revise an existing fact instead of duplicating
python3 "$CLI" revise "$PACK" "<FACT_ID>" \
  --action update_claim \
  --new-claim "Refined claim incorporating v4.3 behavior..." \
  --reason "Confirmed behavior also holds in v4.3"

# 6. Export redacted shareable pack (Git dir AND/OR .ofpack.tar.gz) & verify
python3 "$CLI" export "$PACK" --out ./dist/openfact-pack --format dir --vault global --summary-md
python3 "$CLI" export "$PACK" --out ./dist/openfact-pack.ofpack.tar.gz --format archive --vault global --summary-md
python3 "$CLI" verify ./dist/openfact-pack
python3 "$CLI" verify ./dist/openfact-pack.ofpack.tar.gz
```

## 4. Importing External Agent Output Back Into QioQio Fact Cloud

Any pack produced by `openfact_pack.py` (directory or `.ofpack.tar.gz`) imports directly with full SHA-256 verification and non-destructive conflict detection:

```bash
# Dry-run validation first
qioqio-harness fact import --dry-run ./dist/openfact-pack.ofpack.tar.gz --json

# Conflict-safe merge into local Fact Cloud
qioqio-harness fact import ./dist/openfact-pack.ofpack.tar.gz --json
```

## 5. Native CLI Quick Reference (Mode A2 — When `qioqio-harness` Is Installed)

```bash
qioqio-harness fact search "multipart" --json
qioqio-harness fact add --vault global --visibility shareable --verified \
  --kind mechanism --surface "http::multipart::bare_cr_parser_differential" \
  --title "..." --claim "..." --evidence-locator "..." --json
qioqio-harness fact revise <FACT_ID> --action update_claim --new-claim "..." --reason "..." --json
qioqio-harness fact export --vault global --format archive --summary-md --out ./facts.ofpack.tar.gz --json
```
