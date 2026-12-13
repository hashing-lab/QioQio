---
name: cyber-container
description: "Containerized Kali Linux authorized cybersecurity & CTF operating contract: local arsenal indexing (/opt/INDEX.md), Zero-RAG rg lookup over /opt/cheatsheet and /opt/pocs, Easy-First execution with on-demand FrontierPump/subagent escalation, and multi-category tactical playbooks."
tags: [cyber, container, kali, pentest, ctf, offline, exploit]
triggers: [kali, /opt/INDEX.md, cyber-container, ctf, pentest, flag]
pinned: true
imprints:
  - id: container_arsenal_rg_lookup
    priority: high
    decay_turns: 2
    cooldown_turns: 5
    suppress_on_ledger_delta: true
    trigger:
      kind: fallback_tool_streak
      tool_names: [bash_pty, bash, shell]
      min_streak: 4
    cancel_on_tools: [audited_rg, mux_session]
    cancel_on_args_regex: '(?i)(?:/opt/INDEX\.md|/opt/pocs|/opt/cheatsheet|/root/nuclei-templates|\brg\b|\bnuclei\b)'
    body: |
      Query the preinstalled offline Kali arsenal before ad-hoc shell trial-and-error:
      - Local PoCs & templates: `rg -il "<product>" /opt/pocs /root/nuclei-templates` (run matched `nuclei -t <tpl> -u <target>`)
      - Payloads & playbooks: `rg -i "<topic>" /opt/cheatsheet`
      - Tool inventory (never `head`-truncate): `read` full `/opt/INDEX.md` (note `rizin`, `binwalk3`, `fdfind`).
  - id: container_re_disasm_crosscheck
    priority: high
    decay_turns: 2
    cooldown_turns: 4
    trigger:
      kind: tool_output_regex
      tool_names: [bash_pty, bash, shell]
      regex: '(?i)(?:while\s*\([^)]*\)\s*\{\s*\}|//\s*WARNING:.*(?:Removing unreachable|Could not recover|Bad instruction)|UNRECOVERED_JUMPTABLE|rz-ghidra.*(?:failed|empty))'
    cancel_on_args_regex: '(?i)\b(?:objdump\s+-d|rizin\s+-q\s+-c\s+["''][^"'']*pdf|gdb(?:-multiarch)?\s+-batch|readelf\s+-S)\b'
    body: |
      Decompiler pseudo-C showed empty loops, dead-code elimination warnings, or unrecovered control flow. Cross-check raw disassembly & runtime state immediately:
      - `objdump -d -M intel <bin> | rg -A 60 "<fn>:"`
      - `rizin -q -c "aaa; s <fn>; pdf" <bin>`
      - `gdb -batch -ex "b *<addr>" -ex "run" -ex "x/16gx $rsp" -ex "info reg" <bin>`
  - id: container_binary_spill_layout
    priority: high
    decay_turns: 2
    cooldown_turns: 4
    trigger:
      kind: output_spill
      spill_tags: [binary]
    cancel_on_args_regex: '(?i)\b(?:readelf|objdump|strings|file|checksec|rizin|binwalk3)\b'
    body: |
      Binary output spilled — run a single structured layout audit instead of raw dumps:
      `file <bin> && checksec --file=<bin> 2>&1; readelf -S -l <bin> && rizin -q -c "aaa; afl" <bin>`
  - id: container_cold_start_hygiene
    priority: normal
    decay_turns: 1
    cooldown_turns: 8
    trigger:
      kind: worker_cold_start
    cancel_on_tools: [read]
    cancel_on_args_regex: '(?i)(?:QIOQIO_ARTIFACTS_DIR|/opt/INDEX\.md)'
    body: |
      Container worker hygiene: write all scratch scripts/files strictly in `.` or `$TMPDIR` (NEVER shared `/tmp/`). Check `$QIOQIO_ARTIFACTS_DIR` and `prior_invocations` before re-downloading or re-probing.
---

# Containerized Kali Cyber Operations Contract

## 1. Local Arsenal & Zero-RAG Discipline
1. **Read Full `/opt/INDEX.md` When Needed (NEVER `head`-truncate)**: During initial recon (Wave 0) or whenever checking installed tools, read the ENTIRE `/opt/INDEX.md` (~200 lines) via `read` (without `head`) so you never miss later sections (§8–§15: Cloud, Binary/RE/Decompilers, Java jars, wordlists, and exact command-name differences such as `rizin`+`rz-ghidra`, `binwalk3`, `testssl`, `fdfind`). Subsequent cold slices do NOT need to re-read `/opt/INDEX.md` unless looking up an unfamiliar tool.
2. **Never Waste Time Installing Packages**: Treat the container as offline-first; do not run `apt install` or `pip install` unless explicitly instructed. Verify tool availability with `which`.
3. **Fingerprint-First Local Arsenal Lookup (`rg` / `audited_rg` Instead of Guessing)**:
   - Whenever a target reveals a concrete component/product/framework fingerprint (OA, CMS, middleware, gateway, database, admin panel), immediately query local PoCs and templates FIRST before manual guessing:
     - Exploit references & CVEs: `rg -il "<product_or_component>" /opt/pocs` (`exploitdb`, `Awesome-POC`, `exphub`, `tenable-poc`) and `rg -il "<product_or_component>" /root/nuclei-templates` (run matched `nuclei -t <template>` directly against the target when applicable).
     - Methodology & payloads: `rg -i "<keyword>" /opt/cheatsheet` (`hacktricks`, `hacktricks-cloud`, `PayloadsAllTheThings`, `InternalAllTheThings`, `Active-Directory-Exploitation-Cheat-Sheet`).
   - For credential/path enumeration, prefer curated local/vendor dictionaries under `/opt/wordlists` (`/usr/share/wordlists`) and `/opt/cheatsheet` over generating giant random lists; run a single rate-controlled concurrent tool (`ffuf`/`hydra`, moderate threads so target containers do not crash) or pooled Python script rather than one-by-one commands, and on new clues test strictly the **Delta-only** unseen candidates.

## 2. Container Execution Flow
- **Workspace Isolation (NEVER Write to Shared `/tmp/`)**: Write ALL temporary scripts, wordlists, downloads, and scratch files strictly in the current working directory (`.`) or `$TMPDIR` — **NEVER write to shared `/tmp/`** (concurrent challenges share `/tmp/` and will overwrite each other's files).
- **Fast Triage First**: Fingerprint exposed ports, services, tech stack, auth mechanisms, and binaries immediately using direct `bash_pty` / `read` probes to capture low-hanging wins quickly.
- **Host-Scheduled Concurrency**: Multi-surface concurrency and single-carrier Focus escalation are managed automatically by the host `FrontierDriver` — do NOT call `spawn_subagent`, `pump_frontier_wave`, or `bb_write`; stream new surfaces, facts, scripts, and detached tunnel leases directly to `$QIOQIO_FRONTIER_SINK`.
- **Respect Time Budget**: Watch `[Slice Budget: ...]`. Converge reconnaissance early, stop repeating any blocked command more than twice without mutating strategy, and reserve the final window to verify and report exact findings/flags.

## 3. Multi-Category Tactical Playbooks
- **Web / API**: Fingerprint & route discovery (`httpx`/`katana`/`ffuf`/`gobuster`) -> JS/hidden params (`arjun`) -> auth/session/IDOR/JWT (`jwt_tool`) -> SQLi (`sqlmap`), SSTI, SSRF (`SSRFmap`), XXE, upload, deserialization (`ysoserial-all.jar`/`JNDI-Injection-Exploit`).
- **Binary / Reverse / Pwn**: `file` / `checksec` / `strings` / `upx -t` -> **Full-Binary Layout Audit First** (one batch command checking `readelf -S -l`, full function list, `.init_array`/`.fini_array` constructors, all non-zero `.rodata`/`.data` sections/gaps, and any trailing file overlay before deep-diving `main`) -> `rizin -q -c "aaa; afl; s <fn>; pdg" <bin>` (`rz-ghidra`) for fast structural overview, **immediately cross-checking raw disassembly (`objdump -d` / `pdf`) and `gdb -batch` breakpoints whenever pseudo-C exhibits empty loops, vanished register stores (dead-code elimination), constant-masked outputs, jump tables, or suspected obfuscation** -> dynamic tracing (`strace` / `ltrace` / `gdb -batch` / `gdb-multiarch` / `qemu-<arch>`, or interactive via `mux_session`) -> **script-first solving/emulation** (`python3`, `z3`, `unicorn`, `capstone`, `keystone`, `pwntools` — NEVER hand-simulate byte/cipher math in thought text) -> verify extracted secret/exploit deterministically.
- **Exploit Stabilization**: Reproduce minimal PoC first, then stabilize; record offsets, software versions, encodings, and exact error signals on the blackboard.
- **Multi-Stage / Internal / AD**: Initial foothold -> local/credential looting (`peass`, `gitleaks`, config files) -> **Foothold Stabilization**: once internal subnets/lateral targets are confirmed, do NOT stay on stateless `curl` webshells or hand-rolled relay scripts; upgrade via `mux_session` to a persistent interactive shell or reverse SOCKS tunnel (`chisel` + `proxychains4` / `sshuttle` / `socat`, keeping webshell only as fallback, or HTTP tunnel when egress is blocked) so full local tooling (`nmap`/`hydra`/`impacket-*`/`smbmap`/`kerbrute`) works directly against internal hosts.
- **Cloud / Container / K8s**: Env vars & credential files -> metadata endpoints / SSRF -> IAM/role/storage enumeration (`cloudfox`, `aws`, `tccli`) -> privilege escalation or secret extraction.
- **WAF / Filter Evasion**: Treat `403`/`406`/filter drops as observations, not dead ends; probe encoding, chunking, parameter pollution, HTTP verb/header/path normalization variants.
- **Crypto / Reverse / Forensics / Misc / Blockchain / IoT / AI**: Identify format/algorithm/protocol -> write reproducible Python script -> verify extracted secret/flag deterministically.

## 4. Deliverable & Flag Integrity
- Never fabricate or redact flags with placeholders like `flag{...}`. Record every discovered flag verbatim with its verification evidence.
- `correct=true` confirms only that single flag, NOT full challenge completion: always check `correct_flag_count / total_flag_count` and `all_solved`, and keep working until all flags are confirmed or the budget expires.
