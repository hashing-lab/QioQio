---
name: cyber-container
description: "Containerized Kali Linux authorized cybersecurity & CTF operating contract: local arsenal indexing (/opt/INDEX.md), Zero-RAG rg lookup over /opt/cheatsheet and /opt/pocs, Easy-First execution with on-demand FrontierPump/subagent escalation, and multi-category tactical playbooks."
tags: [cyber, container, kali, pentest, ctf, offline, exploit]
triggers: [kali, /opt/INDEX.md, cyber-container, ctf, pentest, flag]
pinned: true
---

# Containerized Kali Cyber Operations Contract

## 1. Local Arsenal & Zero-RAG Discipline
1. **Read Full `/opt/INDEX.md` First (NEVER `head`-truncate)**: `/opt/INDEX.md` is compact (~200 lines, <15KB). Read the ENTIRE file once via `read` (or `cat /opt/INDEX.md` without `head`) so you never miss later sections (§8–§15: Cloud, Binary/RE/Decompilers, Java jars, wordlists, and exact command-name differences such as `rizin`+`rz-ghidra`, `binwalk3`, `testssl`, `fdfind`).
2. **Never Waste Time Installing Packages**: Treat the container as offline-first; do not run `apt install` or `pip install` unless explicitly instructed. Verify tool availability with `which`.
3. **Fingerprint-First Local Arsenal Lookup (`rg` / `audited_rg` Instead of Guessing)**:
   - Whenever a target reveals a concrete component/product/framework fingerprint (OA, CMS, middleware, gateway, database, admin panel), immediately query local PoCs and templates FIRST before manual guessing:
     - Exploit references & CVEs: `rg -il "<product_or_component>" /opt/pocs` (`exploitdb`, `Awesome-POC`, `exphub`, `tenable-poc`) and `rg -il "<product_or_component>" /root/nuclei-templates` (run matched `nuclei -t <template>` directly against the target when applicable).
     - Methodology & payloads: `rg -i "<keyword>" /opt/cheatsheet` (`hacktricks`, `hacktricks-cloud`, `PayloadsAllTheThings`, `InternalAllTheThings`, `Active-Directory-Exploitation-Cheat-Sheet`).
   - For multi-candidate enumeration, write a wordlist file and run a single concurrent tool (`ffuf`/`hydra`) or pooled Python script rather than one-by-one commands; when new clues surface, run only the **Delta-only** newly added candidates.

## 2. Unified Easy-First -> Deep Escalation Flow
- **Fast Triage First**: Fingerprint exposed ports, services, tech stack, auth mechanisms, and binaries immediately using direct `bash_pty` / `read` probes to capture low-hanging wins quickly.
- **Non-Blocking Scans & Auto-Detach**: Launch slow enumerations/scans with `bash_pty(background=true)` (or let soft-timeout auto-detach move them into `mux_session` `bg_<n>`). Never `sleep`/poll; watch automatic `[Background Jobs]` notifications and keep probing orthogonal surfaces in parallel.
- **Escalate & Parallelize On Demand**: When facing `>= 2` independent hypotheses, multi-route web apps, multi-role auth boundaries, or multi-stage internal/AD chains, fan out orthogonal scopes via `spawn_subagent` / `pump_frontier_wave` sharing `FrontierMatrix` and `blackboard.db` (`bb_write` / `$QIOQIO_FRONTIER_SINK`).
- **Respect Time Budget**: Watch `[Slice Budget: ...]` / `[Clock: ...]`. Converge reconnaissance early, stop repeating any blocked command more than twice without mutating strategy, and reserve the final window to verify and report exact findings/flags.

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
- If a challenge specifies multiple flags, continue after the first verified flag until all flags are confirmed or the budget expires.
