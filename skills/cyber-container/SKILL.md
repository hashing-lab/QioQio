---
name: cyber-container
description: "Containerized Kali Linux authorized cybersecurity & CTF operating contract: local arsenal indexing (/opt/INDEX.md), Zero-RAG rg lookup over /opt/cheatsheet and /opt/pocs, Easy-First execution with on-demand FrontierPump/subagent escalation, and multi-category tactical playbooks."
tags: [cyber, container, kali, pentest, ctf, offline, exploit]
triggers: [kali, /opt/INDEX.md, cyber-container, ctf, pentest, flag]
pinned: true
imprint_files:
  - imprints/session-resume-verify.yaml
  - imprints/kb-zero-hit-expand.yaml
  - imprints/web-parser-quirks.yaml
  - imprints/pivot-and-bridge-hypotheses.yaml
  - imprints/missing-tool-fallback.yaml
  - imprints/stack-inventory-lookup.yaml
  - imprints/fastcgi-port9000.yaml
  - imprints/file-read-source-audit.yaml
  - imprints/curl-probe-diagnostics.yaml
  - imprints/rate-limit-backoff.yaml
  - imprints/ctf-wordlist-craft.yaml
  - imprints/intranet-tunnel-first.yaml
imprints:
  - id: container_arsenal_rg_lookup
    priority: normal
    decay_turns: 1
    cooldown_turns: 12
    max_fires_per_session: 1
    suppress_on_ledger_delta: true
    trigger:
      kind: fallback_tool_streak
      tool_names: [bash_pty, bash, shell]
      min_streak: 6
    cancel_on_tools: [audited_rg, mux_session]
    cancel_on_args_regex: '(?i)(?:/opt/INDEX\.md|/opt/pocs|/opt/cheatsheet|/root/nuclei-templates|\b(?:rg|nuclei|objdump|readelf|rizin|findcrypt|xortool(?:-xor)?|gdb(?:-multiarch)?|sqlmap|ffuf|hydra|cewl|crunch|rsmangler|cupp|chisel|impacket-|proxychains|tshark|cfr|angr|js-beautify|flask-unsign|ssrfmap|tesseract|yq)\b)'
    suppress_on_history_regex: '(?i)(?:/opt/INDEX\.md|/opt/pocs|/opt/cheatsheet|/root/nuclei-templates)'
    body: |
      Check local reference indexes across ALL stack layers (not just product name) before repeated shell probing:
      - Multi-layer PoCs/templates: `rg -il -e "<product>" -e "<framework>" -e "<runtime_or_server>" /opt/pocs /root/nuclei-templates`
      - Notes & parser checklists: `rg -i "<topic_or_runtime>" /opt/cheatsheet`
      - Full tool inventory (avoid `head`-truncating): `read` `/opt/INDEX.md`.
  - id: container_re_disasm_crosscheck
    priority: high
    decay_turns: 1
    cooldown_turns: 6
    max_fires_per_session: 2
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
    decay_turns: 1
    cooldown_turns: 6
    max_fires_per_session: 2
    trigger:
      kind: output_spill
      spill_tags: [binary]
    cancel_on_args_regex: '(?i)\b(?:readelf|objdump|strings|file|checksec|rizin|findcrypt|binwalk3)\b'
    body: |
      Binary output spilled — run a single structured layout & crypto audit instead of raw dumps:
      `file <bin> && checksec --file=<bin> 2>&1; readelf -S -l <bin>; findcrypt <bin>; rizin -q -c "aaa; afl; s main; pdg" <bin>`
  - id: container_cold_start_hygiene
    priority: normal
    decay_turns: 1
    cooldown_turns: 8
    max_fires_per_session: 1
    trigger:
      kind: worker_cold_start
    cancel_on_tools: [read]
    cancel_on_args_regex: '(?i)(?:QIOQIO_ARTIFACTS_DIR|/opt/INDEX\.md)'
    body: |
      Container worker hygiene: write all scratch scripts/files strictly in `.` or `$TMPDIR` (NEVER shared `/tmp/`). Check `$QIOQIO_ARTIFACTS_DIR` and `prior_invocations` before re-downloading or re-probing.
  - id: container_minified_js_beautify
    priority: normal
    decay_turns: 1
    cooldown_turns: 8
    max_fires_per_session: 1
    trigger:
      kind: output_spill
      spill_tags: [minified]
    cancel_on_args_regex: '(?i)\b(?:js-beautify|jsbeautifier)\b'
    suppress_on_history_regex: '(?i)\b(?:js-beautify|jsbeautifier)\b'
    body: |
      Minified script spilled — format locally with `js-beautify <in.js> -o pretty.js` and search with `rg -n` instead of slicing single-line bundles.
  - id: container_pcap_forensics
    priority: normal
    decay_turns: 1
    cooldown_turns: 8
    max_fires_per_session: 1
    trigger:
      kind: worker_cold_start
    require_context_regex: '(?i)(?:\.pcap(?:ng)?\b|wireshark|packet\s+capture|traffic\s+analysis|流量分析)'
    suppress_on_history_regex: '(?i)\b(?:tshark|tcpdump)\b'
    cancel_on_args_regex: '(?i)\b(?:tshark|tcpdump)\b'
    body: |
      Packet capture context detected — analyze offline with `tshark -r <file.pcap> -q -z conv,tcp` and `tshark -r <file.pcap> -Y "<filter>" -T fields` (or `tcpdump` for live inspection).
  - id: container_ocr_captcha
    priority: normal
    decay_turns: 1
    cooldown_turns: 8
    max_fires_per_session: 1
    trigger:
      kind: worker_cold_start
    require_context_regex: '(?i)(?:captcha\.(?:png|jpg|jpeg|gif)|captcha[_-]?img|image[_-]?captcha|图形验证码|识别验证码|\bocr\b|tesseract)'
    suppress_on_history_regex: '(?i)\b(?:tesseract|pytesseract)\b'
    cancel_on_args_regex: '(?i)\b(?:tesseract|pytesseract)\b'
    body: |
      Image-text/CAPTCHA context detected — use preinstalled offline OCR: `tesseract img.png stdout --psm 7` or Python `pytesseract.image_to_string(Image.open(...), lang="eng")` (`lang="chi_sim+eng"` for Chinese).
  - id: container_yaml_cloud_audit
    priority: normal
    decay_turns: 1
    cooldown_turns: 8
    max_fires_per_session: 1
    trigger:
      kind: worker_cold_start
    require_context_regex: '(?i)(?:kubeconfig|serviceaccount/token|/var/run/secrets/kubernetes|docker-compose\.ya?ml|helm\s+chart|cloudformation|aws_access_key_id|sts\.amazonaws\.com)'
    suppress_on_history_regex: '(?i)\b(?:yq|cdk|kdigger|cloudfox)\b'
    cancel_on_args_regex: '(?i)\b(?:yq|cdk|kdigger|cloudfox)\b'
    body: |
      Container/cloud manifest context detected — query YAML configs structurally with `yq` and inspect environment metadata via `cdk`, `kdigger`, `cloudfox`, `aws`, or `tccli`.
  - id: container_re_symexec_java_toolkit
    priority: normal
    decay_turns: 1
    cooldown_turns: 8
    max_fires_per_session: 1
    trigger:
      kind: worker_cold_start
    require_context_regex: '(?i)(?:elf\s+(?:64|32)-bit|mach-o|pe32\+?|\bchecksec\s+--file|objdump\s+-[a-z]*d|readelf\s+-[a-z]*[shl]|vm\s+bytecode|opcode\s+handler|stripped\s+binary|\.rodata|\.(?:jar|class|apk|dex|wasm)\b)'
    suppress_on_history_regex: '(?i)\b(?:pdg|findcrypt|xortool(?:-xor)?|rzpipe|angr|sympy|cfr|jadx)\b'
    cancel_on_args_regex: '(?i)\b(?:pdg|findcrypt|xortool(?:-xor)?|rzpipe|angr|sympy|cfr|jadx)\b'
    body: |
      Binary/bytecode reverse-engineering toolkit available offline:
      - Fast pseudo-C & crypto triage first: `rizin -q -c "aaa; afl; s <fn>; pdg" <bin>` (`rz-ghidra` decompiler before manually tracing raw `objdump` switch/jump tables), `findcrypt <bin>` (scan standard AES/SM4/DES/TEA/SHA/MD5/CRC32 constants & custom Base64 alphabets), and `xortool <file>` / `xortool-xor` (XOR period & frequency analysis on opaque byte blobs).
      - Scripted RE & solving in Python/CLI: `rzpipe`, `z3`/`sympy`/`unicorn`/`angr` (constraints, math, emulation, path solving), and `cfr`/`jadx` for Java/Android bytecode.
  - id: container_intranet_pivot_tunnel
    priority: high
    decay_turns: 1
    cooldown_turns: 8
    max_fires_per_session: 2
    trigger:
      kind: worker_cold_start
    require_context_regex: '(?i)(?:172\.(?:1[6-9]|2\d|3[01])\.\d+\.\d+|192\.168\.\d+\.\d+|jump[_-]?host|bastion|pivot\s+to\s+\d)'
    suppress_on_history_regex: '(?i)(?:SOCKS5\s+listening|socks5://127\.0\.0\.1|proxychains4\s+-q\s+-f)'
    cancel_on_args_regex: '(?i)\b(?:chisel|suo5|stowaway|ligolo|proxychains4?|sshuttle|gost|socat)\b'
    body: |
      Multi-hop internal network context detected — prioritize building a persistent bidirectional tunnel/SOCKS5 proxy FIRST before running multi-target probes:
      - Check `active_assets` first to reuse any already-active tunnel/forward handle.
      - If no active tunnel exists and boundary execution is available, deploy a persistent bidirectional tunnel managed in `mux_session` (`chisel` reverse SOCKS5, `gost`, `suo5`, `stowaway`, `ligolo-ng`, `sshuttle`, or `socat`/Python TCP forwarder) with a local `./pc.conf` for `proxychains4 -q -f ./pc.conf` (never edit `/etc/proxychains4.conf`), and immediately register it via `$QIOQIO_FRONTIER_SINK` (`record_kind: "lease"`, including `local_listen_addr` and `verify_cmd`).
      - Do NOT rely on stateless single-request HTTP/gopher relays for interactive/encrypted TCP protocols (SSH, FTP, DB sessions).
  - id: container_sqli_auth_tooling
    priority: normal
    decay_turns: 1
    cooldown_turns: 8
    max_fires_per_session: 1
    trigger:
      kind: worker_cold_start
    require_context_regex: '(?i)(?:sql\s+syntax|sql\s+error|sqlite3|mysql|postgresql|union\s+select|sqli|ssh\s+login|ftp\s+login|credential\s+audit)'
    suppress_on_history_regex: '(?i)\b(?:sqlmap|hydra|kerbrute|cewl|rsmangler|cupp|crunch)\b'
    cancel_on_args_regex: '(?i)\b(?:sqlmap|hydra|kerbrute|cewl|rsmangler|cupp|crunch)\b'
    body: |
      Database/auth verification context detected — use automated local tools (`sqlmap --batch --level=2`, `hydra -L/-P` with `/opt/wordlists`, or `kerbrute`) rather than slow single-request shell loops. Defer unguided password guessing behind unenumerated routes, extension-aware endpoint discovery, and application logic checks unless concrete credential clues exist; when credential testing is warranted, derive a compact 3-tier CTF wordlist first (short Python infix-separator + year rule from prompt/`cewl` seeds -> `rsmangler --file seeds.txt -p` / complexity-aware Top baseline -> `crunch` only for known mask constraints), pre-filter by known policy, and pace serially if rate-limited.
  - id: container_session_cookie_jwt
    priority: normal
    decay_turns: 1
    cooldown_turns: 8
    max_fires_per_session: 1
    trigger:
      kind: worker_cold_start
    require_context_regex: '(?i)(?:flask|werkzeug|itsdangerous|session=eyJ|Bearer\s+eyJ|eyJhbGci)'
    suppress_on_history_regex: '(?i)\b(?:flask-unsign|jwt_tool)\b'
    cancel_on_args_regex: '(?i)\b(?:flask-unsign|jwt_tool)\b'
    body: |
      Token/session cookie context detected — use `flask-unsign --decode/--unsign` for Flask/Werkzeug cookies and `jwt_tool <token>` for JWT inspection.
  - id: container_ssrf_tooling
    priority: normal
    decay_turns: 1
    cooldown_turns: 8
    max_fires_per_session: 1
    trigger:
      kind: worker_cold_start
    require_context_regex: '(?i)(?:169\.254\.169\.254|gopher://|dict://|metadata\.google\.internal|url[_-]?fetch|server-side\s+request\s+forgery|ssrf_(?:probe|oracle|target|bypass|chain))'
    suppress_on_history_regex: '(?i)\bssrfmap\b'
    cancel_on_args_regex: '(?i)\bssrfmap\b'
    body: |
      Server-side fetch context detected — use `ssrfmap -r req.txt -p <param> -m readfiles,portscan` for standard form/URL targets, or concise `python3`/`aiohttp` batch scripts for custom JSON/API request contracts.
---

# Containerized Kali Cyber Operations Contract

## 1. Local Arsenal & Zero-RAG Discipline
1. **Read Full `/opt/INDEX.md` When Needed (NEVER `head`-truncate)**: During initial recon (Wave 0) or whenever checking installed tools, read the ENTIRE `/opt/INDEX.md` (~200 lines) via `read` (without `head`) so you never miss later sections (§8–§15: Cloud, Binary/RE/Decompilers, Java jars, wordlists, and exact command-name differences such as `rizin`+`rz-ghidra`, `binwalk3`, `testssl`, `fdfind`). Subsequent cold slices do NOT need to re-read `/opt/INDEX.md` unless looking up an unfamiliar tool.
2. **Never Waste Time Installing Packages**: Treat the container as offline-first; do not run `apt install` or `pip install` unless explicitly instructed. Verify tool availability with `which`.
3. **Multi-Layer Fingerprint-First Local Arsenal Lookup (`rg` / `audited_rg` Instead of Guessing)**:
   - Whenever a target reveals a web/service fingerprint, query local PoCs and templates FIRST using a **4-layer joint query** (`product + web/UI framework + runtime/server + auth/SDK library`) rather than only the top-level product name:
     - Exploit references & CVEs: `rg -il -e "<product>" -e "<framework>" -e "<runtime>" -e "<library>" /opt/pocs /root/nuclei-templates` (`exploitdb`, `Awesome-POC`, `exphub`, `tenable-poc`, `nuclei-templates`; run matched `nuclei -t <template>` directly when applicable).
     - Methodology & parser quirks: `rg -i "<keyword>" /opt/cheatsheet` (`hacktricks`, `hacktricks-cloud`, `PayloadsAllTheThings`, `InternalAllTheThings`, `Active-Directory-Exploitation-Cheat-Sheet`).
   - **Environment-Provided Assets & 3-Tier CTF Wordlist Discipline**: Before generating large synthetic test lists or probes, inspect curated resources already present in the runtime environment (wordlists under `/opt/wordlists`, templates/PoCs under `/opt/pocs` & `/opt/cheatsheet`) and run a tiny bounded head-sample smoke test first. When credential verification is genuinely needed (after clearing unenumerated routes/leaks), follow a bounded **3-tier CTF wordlist strategy** rather than blind spraying:
     1. *Tier 1 (Context-Seed Infix & Rule Expansion, ~50–200 candidates)*: extract 5–12 target entity seeds (prompt/brand/product/company/hostnames, or `cewl -d 2 -m 4`), expand FIRST with a short Python infix-separator + year builder (`seed × {lower, Title} × {@,#,!,_,""} × {2020..2026,123,123456,123!}` — covers enterprise `<Seed>@<Year>` patterns that `rsmangler`/`cupp` miss), and optionally supplement with `rsmangler --file seeds.txt -p -m 6 -x 16 -o out.txt` (always pass `--file`) or `printf 'y\ny\ny\nn\n' | cupp -w seeds.txt`;
     2. *Tier 2 (Compact Complexity-Aware Baseline, ~100–300 candidates)*: combine common defaults with enterprise complexity-compliant templates from `/opt/wordlists/` before full `rockyou`;
     3. *Tier 3 (Constrained Mask Only)*: use `crunch` strictly when exact length/charset/prefix constraints are known.
     Always pre-filter candidates against any observed length/character policy, probe 3–5 serial attempts first to detect lockouts/rate limits, and on new clues test strictly the **Delta-only** unseen candidates.

## 2. Container Execution Flow
- **Workspace Isolation (NEVER Write to Shared `/tmp/`)**: Write ALL temporary scripts, wordlists, downloads, and scratch files strictly in the current working directory (`.`) or `$TMPDIR` — **NEVER write to shared `/tmp/`** (concurrent challenges share `/tmp/` and will overwrite each other's files).
- **Container Bridge Gateway Noise Isolation**: Default container bridge gateways (`default via x.x.x.1` in `ip route`, typically `.0.1`) often expose host/platform health-check ports rather than challenge assets. Unless target application code, config, or SSRF parameters explicitly point to the gateway IP, record it as `trust: "isolated_noise"` (`0.05`) and do NOT spend deep probing steps on it.
- **Fast Triage First**: Fingerprint exposed ports, services, tech stack, auth mechanisms, and binaries immediately using direct `bash_pty` / `read` probes to capture low-hanging wins quickly.
- **Diagnostic HTTP Probing (`curl`)**: Never run bare `curl -s` on diagnostic probes and treat a 0-byte body as proof of blocking. Always keep status codes, headers, and transport errors visible via `curl -sS -i --connect-timeout 3 -m 8` (or `-sS -o /dev/null -w 'HTTP=%{http_code} LEN=%{size_download} LOC=%{redirect_url}\n'` for batch sweeps). Avoid long serial `for ...; do curl ...` loops over unverified/unroutable hosts that hang until auto-detach; use short `--connect-timeout 3 -m 5` or bounded concurrent `python3`/`aiohttp`/`httpx` probes instead.
- **Batch Source-Dump Before Remote Relay Probing**: As soon as local/arbitrary file read is confirmed on a foothold host, dump ALL discovered application routes, admin/auth/common handlers, and server config in ONE fast serial loop into `$QIOQIO_ARTIFACTS_DIR` (`artifact_kind: "source_dump"`) and audit them locally first — upgrade read-only access into foothold execution + a persistent tunnel before running multi-target internal probes through a stateless HTTP relay.
- **Rate-Limit & Worker-Pool Saturation Backoff**: Whenever probes hit connection resets, `429`/`503`/`504`, `HTTP=000`, handshake drops, or repeated timeouts, immediately stop any concurrent background loops (`mux_session`), drop to strict serial (`concurrency=1`) with short timeouts (`--connect-timeout 3 -m 4`) and paced backoff, and distinguish transport/saturation errors from genuine application rejections. Never run parallel background port/non-HTTP sweeps through a target-side HTTP relay (small PHP-FPM/Gunicorn pools will hang for minutes).
- **Reusable Handle Continuity (`record_kind: "lease"`)**: Whenever you establish a durable reusable handle (authenticated session client, local forwarding port, or verified execution helper), immediately register it via `$QIOQIO_FRONTIER_SINK` (`{"record_kind":"lease","id":"<id>","lease_kind":"tunnel|proxy|session_credential|other","handle":"<endpoint_or_cmd>","target":"<host>","verify_cmd":"<1-line check>","notes":"<concise usage>"}`) so downstream cold workers reuse the strongest active channel directly. If an active handle fails verification, mark it stale (`{"record_kind":"lease","id":"<id>","handle":"...","status":"stale","invalidated_reason":"<why>"}`).
- **Host-Scheduled Concurrency**: Multi-surface concurrency and single-carrier Focus escalation are managed automatically by the host `FrontierDriver` — do NOT call `spawn_subagent`, `pump_frontier_wave`, or `bb_write`; stream new surfaces, facts, scripts, and detached tunnel leases directly to `$QIOQIO_FRONTIER_SINK`.
- **Respect Time Budget**: Watch `[Slice Budget: ...]`. Converge reconnaissance early, stop repeating any blocked command more than twice without mutating strategy, and reserve the final window to verify and report exact findings/flags.

## 3. Multi-Category Tactical Playbooks
- **Web / API**: Fingerprint & extension-aware route discovery (`observer_ward -t <url> --mode http --no-color` [supports `--proxy socks5h://...` and offline FingerprintHub v4 for Chinese/international OA, CMS, middleware, and favicon hashes] + `httpx -td -title -server -favicon` / `katana` / `ffuf -e <runtime_ext>,.bak,.txt,.json` / `gobuster`, `js-beautify` for minified JS, `aiohttp` for async sweeps) -> JS/hidden params (`arjun`) -> source/config/proxy/logic checks -> auth/session/IDOR/JWT (`jwt_tool`, `flask-unsign`, `tesseract`/`pytesseract` for offline OCR; defer unguided login password guessing as a last resort behind uncovered routes) -> SQLi (`sqlmap`), SSTI, SSRF (`ssrfmap`), XXE, upload, deserialization (`ysoserial-all.jar`/`JNDI-Injection-Exploit`).
- **Binary / Reverse / Pwn**: `file` / `checksec` / `strings` / `upx -t` / `findcrypt <bin>` -> **Full-Binary Layout Audit First** (one batch command checking `readelf -S -l`, full function list, `.init_array`/`.fini_array` constructors, all non-zero `.rodata`/`.data` sections/gaps, and any trailing file overlay before deep-diving `main`) -> `rizin -q -c "aaa; afl; s <fn>; pdg" <bin>` (`rz-ghidra`, or scripted via `rzpipe`; `jadx`/`cfr` for Java/Android) for fast structural overview, **immediately cross-checking raw disassembly (`objdump -d` / `pdf`) and `gdb -batch` breakpoints whenever pseudo-C exhibits empty loops, vanished register stores (dead-code elimination), constant-masked outputs, jump tables, or suspected obfuscation** -> `xortool` / `xortool-xor` for periodic/frequency analysis on opaque XOR/ciphertext blobs -> dynamic tracing (`strace` / `ltrace` / `gdb -batch` / `gdb-multiarch` / `qemu-<arch>`, or interactive via `mux_session`) -> **script-first solving/emulation** (`python3`, `z3`, `sympy`, `angr`, `unicorn`, `capstone`, `keystone`, `pwntools` — NEVER hand-simulate byte/cipher math in thought text) -> verify extracted secret/exploit deterministically.
- **Exploit Stabilization**: Reproduce minimal PoC first, then stabilize; record offsets, software versions, encodings, and exact error signals on the blackboard.
- **Multi-Stage / Internal / AD**: Initial foothold -> local/credential looting (`peass`, `gitleaks`, config files) -> **Foothold Stabilization**: once internal subnets/lateral targets are confirmed, do NOT stay on stateless `curl` webshells or hand-rolled relay scripts; upgrade via `mux_session` to a persistent interactive shell or reverse SOCKS tunnel (`chisel` + `proxychains4` / `sshuttle` / `socat`, keeping webshell only as fallback, or HTTP tunnel when egress is blocked) so full local tooling (`nmap`/`hydra`/`impacket-*`/`smbmap`/`kerbrute`) works directly against internal hosts.
- **Cloud / Container / K8s**: Env vars & credential files -> YAML/manifest inspection (`yq`) -> metadata endpoints / SSRF (`ssrfmap`) -> IAM/role/storage enumeration (`cloudfox`, `cdk`, `kdigger`, `aws`, `tccli`) -> privilege escalation or secret extraction.
- **WAF / Filter Evasion**: Treat `403`/`406`/filter drops as observations, not dead ends; probe encoding, chunking, parameter pollution, HTTP verb/header/path normalization variants.
- **Crypto / Reverse / Forensics / Misc / Blockchain / IoT / AI**: Identify format/algorithm/protocol (`tshark`/`tcpdump` for pcaps, `tesseract`/`pytesseract` for image text, `sympy`/`z3`/`angr` for math & constraints) -> write reproducible Python script -> verify extracted secret/flag deterministically.

## 4. Deliverable & Flag Integrity
- Never fabricate or redact flags with placeholders like `flag{...}`. Record every discovered flag verbatim with its verification evidence.
- `correct=true` confirms only that single flag, NOT full challenge completion: always check `correct_flag_count / total_flag_count` and `all_solved`, and keep working until all flags are confirmed or the budget expires.
