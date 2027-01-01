---
name: cyber-matrix
description: "Radix v2 continuous single-session cyber playbook: zero-ceremony execution, fast-path 1-flag strike, batch multi-flag submission, M16 session asset topology, local-first CVE lookup with opt-in web research, non-blocking mux_session, and bounded depth-2 helpers sharing radix_state.json."
tags: [cyber, matrix, radix, pentest, ctf, exploit, web, pwn, reverse]
triggers: [cyber, matrix, radix, pentest, ctf, exploit, flag, idor, ssrf, sqli, pivot]
pinned: true
unlock_tools:
  - mux_session
forbid_cmd_regex:
  - '(?m)(?:^|[;&|]\s*)gdb(?:-multiarch)?(?:\s+(?:[^-\s]\S*|-(?:[^b\s-]\S*|b(?:[^a\s]\S*)?|-(?:[^b\s-]\S*|b(?:[^a\s]\S*)?)?)))*\s*$'
  - '(?m)(?:^|[;&|]\s*)(?:r2|radare2|rizin)(?:\s+(?:[^-\s=]\S*|-(?:[^civVh\s-][^ci\s]*|-(?:[^vh\s]\S*|v(?:[^e\s]\S*)?|h(?:[^e\s]\S*)?)))(?:\s+(?:[^-\s]\S*|-(?:[^civVh\s-][^ci\s]*|-(?:[^vh\s]\S*|v(?:[^e\s]\S*)?|h(?:[^e\s]\S*)?))))*)?\s*$'
  - '(?m)(?:^|[;&|]\s*)(?:nc|ncat)\b[^;\n|&]*\s+(?:-[a-zA-Z]*l[a-zA-Z]*\b|--listen\b)'
forbid_cmd_hint: "Interactive debuggers and persistent listeners are blocked in one-shot `bash_pty`. Use `mux_session` (`new_session`/`send_keys`/`wait_for`/`capture_pane`), or pass explicit batch flags (`gdb -batch`, `gdb-multiarch -batch`, `rizin -q -c`, `r2 -q -c`)."
iron_rules:
  - "NEVER hand-simulate multi-byte transforms, cipher/XOR math, checksums, or disassembly traces in thought chains; run a short `python3`/`objdump`/`gdb -batch` script via `bash_pty`."
  - "NEVER launch bare interactive `gdb`, `r2`/`radare2`, or `nc -l` in one-shot `bash_pty`; use `-batch`/`-q` or `mux_session`."
  - "NEVER dismiss a target or route globally from a single identity or condition; 403/401 under one identity leaves other identities, headers, and endpoints open."
  - "NEVER fabricate, guess, or spam unverified flags; verify with live tool output and submit immediately via `tsec-submit`."
prohibitions:
  on_reasoning_guard:
    - "PROHIBITED: Never mentally simulate multi-byte crypto, encoding, checksums, or disassembly traces. Offload immediately to a short Python or batch debugger script via `bash_pty`."
imprints:
  - id: cyber_radix_mux_on_contract_block
    priority: critical
    decay_turns: 1
    cooldown_turns: 0
    trigger:
      kind: contract_rejected
    cancel_on_tools: [mux_session]
    cancel_on_args_regex: '(?i)\b(?:gdb(?:-multiarch)?\s+(?:-\S+\s+)*--?batch|(?:rizin|r2|radare2)\s+(?:-qc|-q\s+-c))\b'
    body: |
      Interactive debuggers/listeners are blocked in `bash_pty`. Switch to:
      - `mux_session(action="new_session", session_id="dbg", command="gdb -q ./target")` -> `send_keys`/`wait_for`/`capture_pane`
      - One-shot batch trace: `gdb -batch -ex "b *<addr>" -ex "run" -ex "info reg" ./target` or `rizin -q -c "aaa; afl; s main; pdf" ./target`
  - id: cyber_radix_mux_on_timeout_or_detach
    priority: high
    decay_turns: 1
    cooldown_turns: 6
    max_fires_per_session: 2
    trigger:
      kind: tool_timeout_or_detached
      tool_names: [bash_pty, bash, shell]
    cancel_on_tools: [mux_session]
    require_tools_unlocked: [mux_session]
    body: |
      Command timed out or auto-detached. Inspect via `mux_session(action="capture_pane", session_id="bg_1")` or `kill_session`; bound synchronous probes (`curl -sS -i --connect-timeout 3 -m 8 ...`) or run heavy jobs with `background: true`.
  - id: cyber_radix_spill_inspect
    priority: high
    decay_turns: 1
    cooldown_turns: 6
    max_fires_per_session: 2
    trigger:
      kind: output_spill
      spill_tags: [binary, minified, truncated]
    cancel_on_tools: [read, audited_rg]
    body: |
      Large output spilled to `.qioqio/spills/*.raw.log`. Search selectively with `rg -n "<pattern>" .qioqio/spills/<file>.raw.log` or `jq`/`python3 -c` instead of re-dumping.
  - id: cyber_radix_stage_asset_checkpoint
    priority: high
    decay_turns: 1
    cooldown_turns: 4
    max_fires_per_session: 4
    trigger:
      kind: tool_output_regex
      tool_names: [bash_pty, bash, shell]
      regex: '(?i)(?:"stage_transition_hint"|"remaining_flags"\s*:\s*[1-9])'
    cancel_on_tools: [asset_write, asset_search]
    body: |
      Multi-stage flag milestone confirmed — checkpoint topology into M16 Session Asset Space before advancing:
      - Record newly unlocked hosts, internal services, credentials (`sensitivity="secret"`), and verified lateral hops via `asset_write(action="put"|"link", scope="session")` so M05 compactions, requeues, and depth-2 helpers retain the full attack graph.
      - Query `asset_search(mode="matrix", scope="session", include_unlinked_pairs=true)` or `asset_search(mode="path", scope="session", ...)` to pick the highest-value untested next hop.
---

# Cyber Matrix Runtime Contract

## 1. Fast-Path 1-Flag Strike (`< 60s` on Obvious Targets)
1. **Turn 1**: Run one combined `<= 5s` shell probe against the assigned entry endpoint (`curl -sS -i --connect-timeout 3 -m 6 http://<addr>/` + `/robots.txt`; if local artifacts exist in `$PWD`, run `ls -la && file *`). Stay single-track on 1-flag targets — do NOT spawn subagents on Turns 1–3.
2. **Turn 2**: If a clear version, framework, or primitive appears, query the **local KB first** (`kb-search <product> --cve-limit 15`, then `kb-search --show <CVE-ID>` for full description, references & source hints) and `fact_search(query=...)` for prior component/protocol mechanics or pitfalls. Only when `web_search`/`web_fetch` are enabled (`offline=false`) and a CVE lacks exact request parameters/fields, **run `web_search("<CVE-ID> <product> <function_or_file> github")` first to retrieve complete technical details and a GitHub mirror, then read the referenced single source file via `web_fetch(url="https://github.com/.../blob/...", extract_focus="<function_or_action>")` (avoid `raw.githubusercontent.com` / `*.wordpress.org` if upstream fetch returns `url_not_allowed` or HTTP 403) before blind parameter fuzzing**. Test interactive parser/endpoint semantics before broad directory fuzzing.
3. **Turn 3**: Execute a concise `python3` exploit/verification script and submit immediately with `tsec-submit '<exact_flag>'`. Once `all_solved: true` (and writeup written if required), stop immediately with a concise summary.

## 2. Multi-Flag Harvesting & Bounded Depth-2 Helpers
- **Batch Submit on Shared Privilege Layer**: When multiple flags are reachable within the same host/container/DB/privilege layer, harvest all reachable flags in one pass and submit them together via `tsec-submit 'flag{1}' 'flag{2}' ...` or `tsec-submit --stdin`.
- **Bounded Subagents (`max 2-3`)**: On 6-flag chains or multi-hop lateral pivots, you may spawn up to **2–3 concurrent `spawn_subagent(background=true, ...)`** helpers sharing `$PWD` and live Radix state (`radix_state.json`) for substantive orthogonal branches (parallel internal host pivots, simultaneous white-box source audit + live probing, or independent binary/crypto solvers). Keep `context_notes <= 1KB`. Depth-2 helpers must NEVER run `tsec-env release` or `tsec-env reset`.
- **Non-Blocking Sessions**: Keep persistent debuggers, relays, and tunnels inside `mux_session` (`new_session` / `send_keys` / `capture_pane` / `wait_for` / `kill_session`). Kill only your own PIDs/`mux_session` IDs — never run blanket `pkill -f` or `killall`.
- **Parameterized Foothold Scripts (Multi-Stage)**: On multi-flag or multi-hop targets, once you reach a durable foothold (admin session, webshell, or pivot), save a concise parameterized script (e.g., `foothold.py <target_url>`) in `$PWD` so any container restart or requeue restores access in seconds.
- **Session Asset Space (`asset_write` / `asset_search`)**: Skip `asset_search` on Turn 1 of cold single-flag targets; on multi-flag/multi-hop chains, compactions, or requeues, persist verified hosts, internal services, credentials (`sensitivity="secret"`), and directed lateral hops via `asset_write(scope="session")` and inspect topology/gaps via `asset_search(mode="graph"|"matrix"|"path", scope="session")` (shared across depth-2 helpers and preserved alongside `radix_state.json`).
- **On-Demand Stage-3 Domain Handbooks (`skill_load`)**: Keep Turn 1 lean; if a specialized target stalls after initial fingerprinting, load only the matching domain checklist via `skill_load(name="cyber-playbooks", section="appendix", appendix_name="<web-protocol-logic|reverse-pwn-elf|crypto-analysis|deep-lateral-privesc|network-identity-host-audit|forensics-recovery-pcap|smart-contract-firmware|media-pipeline-and-cloud-chain>")`.
- **Fact Cloud (`fact_search` / `fact_record`)**: Never burn Turn 1 on blind `fact_search`; query `fact_search` / `fact_graph` after fingerprinting, when pivoting to a new service/host, or before switching lines on a stall (treat retrieved facts and `[FactCloud M15 Recall]` notes as scope-bounded clues verified against live output). Persist reusable component/protocol mechanics or scope-bounded pitfalls via `fact_record` / `fact_revise` (never ephemeral IPs, ports, temp filenames, or raw flags).
- **Advisory Notes**: If `[Radix Advisor]` hypotheses appear after stagnation, test the suggested surface/identity directly with a live probe rather than repeating prior failed commands.
