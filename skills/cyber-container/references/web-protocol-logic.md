# Backend Web Protocol, Auth, Parser Consistency & Concurrency Checklist

Use this Stage-3 reference when auditing web applications, APIs, auth/session layers, reverse-proxy chains, GraphQL, or WebSockets.

## 1. Session Tokens & Signature Verification
- **Token entropy**: Verify session IDs and one-time tokens come from a CSPRNG, never plain PRNGs, predictable counters, or timestamp concatenations.
- **JWT / signed token validation**:
  - Confirm explicit algorithm allowlisting (reject `none` and symmetric/asymmetric algorithm confusion).
  - Verify full claim enforcement (`iss`, `aud`, `exp`, `nbf`) and constant-time MAC/digest comparison.

## 2. Deserialization & Cross-Language Encoding Consistency
- **Type boundaries**: Check whether untrusted input reaches native polymorphic object deserialization instead of strict schema-validated JSON/Protobuf.
- **Cross-service encoding & numeric fidelity**: Compare how edge proxies and polyglot backend services handle:
  - 64-bit integer precision loss (e.g., JS IEEE-754 float truncation vs 64-bit server integers).
  - Invalid UTF-8 sequences and Unicode normalization.
  - Duplicate JSON keys (first-key-wins vs last-key-overwrites) and form/query key normalization.

## 3. Atomicity, TOCTOU & Concurrency Race Conditions
- **Check-then-act (TOCTOU)**: Audit quota deductions, balance transfers, state transitions, and file checks to verify whether validation and mutation execute inside a single atomic DB conditional update, unique constraint, or transaction lock.
- **Deterministic race verification**: Use thread/async synchronization barriers (simultaneous burst arrival) or `-race` / ThreadSanitizer to verify idempotency keys and shared-state invariants under concurrency.

## 4. Reverse Proxy vs Upstream Parsing Consistency
- **HTTP framing & header hygiene**: Compare edge proxy and upstream handling of `Content-Length`, `Transfer-Encoding`, duplicate headers, malformed whitespace, and strict RFC framing.
- **Path normalization differentials**: Compare how proxy and backend normalize `..`, `//`, `;` path parameters, and percent-encoding (`%2e`, `%2f`, double-encoding).
- **Trusted forwarding headers**: Verify `X-Forwarded-For`, `Forwarded`, `X-Real-IP`, `X-Forwarded-Host`, and `X-Original-URL` are strictly overwritten at the trusted edge and never accepted raw from client input.
- **Reverse-proxy cache-key completeness**: Verify caching layers key entries on full `(scheme, Host/authority, method, normalized path, relevant Vary/auth headers)` rather than `method + path` alone, ensuring shared or unkeyed caches cannot serve mismatched upstream metadata (such as JWKS, OIDC discovery, or tenant responses) across different hosts.

## 5. GraphQL & WebSocket Contracts
- **GraphQL**: Check introspection exposure, query depth / alias count / complexity limits, batching behavior, and per-resolver object-level authorization (not just top-level query gating).
- **WebSocket lifecycle**: Check handshake `Origin` validation, max frame payload enforcement, per-message schema/auth validation, and token expiration/revocation propagation on long-lived connections.

## 6. Recon Hygiene, Honeypot Early-Stop & No-Egress RCE Exfiltration
- **First-hop redirect inspection**: Perform initial HTTP recon without auto-following redirects (`allow_redirects=False` / `curl -sS -i` without `-L`) to capture `3xx Location`, `Set-Cookie`, and intermediate proxy headers; follow redirects deliberately afterward so legitimate OAuth/SSO/login chains work intact.
- **Dynamic honeypot / tarpit early-stop**: Probe 2–3 random nonexistent paths or bogus credentials first; if status, size, and body structure stay identical across random invalid inputs, stop brute-forcing immediately, record the wildcard baseline, and pivot.
- **Target-safe scan pacing**: Rate-limit live template scanners and network fuzzers (e.g. `nuclei -rl 20 -c 10 -etags dos,fuzz`, bounded `ffuf -rate`) against target services; never throttle local offline cracking or binary compute.
- **5-way no-egress RCE exfiltration checklist**:
  1. Write output to a readable webroot or static assets directory and fetch over HTTP.
  2. Inline echo via HTTP response body, custom header, or triggered error message.
  3. Timing (`sleep`) or boolean status/branch side-channel.
  4. `Content-Length` / response-size differential encoding.
  5. Append to or inspect a readable application, access, or static log file.

## 7. Document, Diagram & Media Rendering Parser Boundaries
- **XML, SVG & Office parser hardening**: Verify XML, SVG, RSS/Atom, SAML, and Office-document parsers disable DTD processing, external entity resolution (XXE), and external XInclude/XSLT fetches by default.
- **HTML-to-PDF, Markdown & diagram renderers**: Audit headless-browser, PDF-converter, LaTeX, diagram (Mermaid/Graphviz/PlantUML), and Markdown rendering pipelines for outbound network egress controls, `file://` / local-include restrictions, script sandboxing, and sanitization order.
- **Media-processing & CLI wrapper pipelines**: Check ImageMagick/Ghostscript/FFmpeg/ExifTool security policies (coder/protocol allowlists and delegate restrictions) and verify wrapper code passes filenames via explicit argv arrays (`--` end-of-options separator) rather than shell interpolation or option-flag injection.

## 8. Template & Expression-Evaluation Boundaries
- **Data-vs-template separation**: Verify untrusted user input is supplied strictly as bound template variables rather than concatenated into template source strings, dynamic report/notification templates, or expression-language evaluators (Jinja2/Twig/Freemarker/Velocity/SpEL/OGNL/EL/JEXL).
- **Strict sandbox & context minimization**: Where user-editable templates or formulas are required, confirm a logic-less engine or hardened sandbox is enforced, dangerous globals/reflection/class-loader helpers are removed from context, and execution/recursion quotas are bounded.
- **Constrained evaluator & deserializer boundary verification**: When auditing restricted expression evaluators, custom serializers, or character-filtered interpreters, systematically inventory permitted character classes, reachable object-graph attributes, and state-mutation hooks in a minimal local reproduction harness before verifying end-to-end isolation guarantees.

## 9. File Upload, Archive Extraction & Write-Path Boundaries
- **Canonical path & symlink validation**: Verify file-read, upload, and write handlers canonicalize the resolved destination (`realpath`) inside an allowlisted root AFTER normalization, rejecting `..` traversal, null bytes, alternate path separators, and symlinks pointing outside the allowed directory.
- **Archive extraction validation**: Confirm ZIP/TAR/GZIP extractors validate every entry's resolved destination path against the staging root, reject absolute paths, parent-directory traversal, and external symlinks/hardlinks, and enforce file-count and decompressed-size limits.
- **Writable storage vs executable/template/config isolation**: Verify writable upload, temp, and cache directories stay strictly separated from executable webroots, template search paths, plugin loaders, and config files, and serve untrusted uploads with safe headers (`Content-Disposition: attachment`, `X-Content-Type-Options: nosniff`, isolated origin/CSP).

## 10. OAuth2, OIDC & JWT Key-Resolution Flow Boundaries
- **Key-resolution header allowlists**: Verify JWT verifiers never pass `kid` into unvalidated file paths, SQL queries, or remote lookups, and reject or strictly allowlist `jku`, `x5u`, `jwk`, and `x5c` headers against trusted issuer key sets.
- **Exact `redirect_uri`, `state` & PKCE enforcement**: Confirm authorization servers perform exact character-for-character `redirect_uri` matching (blocking wildcards, path-traversal normalization, and subdomain mismatches), bind single-use `state`/OIDC `nonce` values to the session, and enforce PKCE (`S256`) on public/SPA clients.
- **Token scope, audience & identity-binding checks**: Verify resource servers enforce `aud`, `iss`, client ID (`azp`), `scope`, and token type (`access_token` vs `id_token` vs `refresh_token`) per endpoint, and confirm SSO/account-linking callbacks verify ownership before binding external identities.

## 11. Multi-Step Chained Boundary Auditing
- **Correlate read-only leaks with control-plane boundaries**: When config files, source dumps, error traces, or debug responses surface application internals, systematically map them onto auth signing keys, reverse-proxy/vhost routing, template/parser/write-path handlers, and backend data-plane services (`skill_load(name="cyber-container", section="appendix", appendix_name="network-identity-host-audit")`) instead of auditing each endpoint in isolation.
- **Targeted offline reference lookup**: Whenever concrete frameworks, parser libraries, identity providers, or protocol components appear in headers, configs, or source, query `kb-search <component> <version_or_protocol> --limit 8` to pull documented boundary checks, version quirks, and checklists before broad probing.
