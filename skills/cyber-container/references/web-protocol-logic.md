# Backend Web Protocol, Auth, Parser Consistency & Concurrency Checklist

Use this Stage-3 reference when auditing web applications, APIs, auth/session layers, reverse-proxy chains, JS/SSR stacks, GraphQL, WebSockets, or client/admin-bot boundaries.

## 0. First-60s Fingerprinting & White-Box Audit Sequence
- **Identify exact product/framework & version BEFORE guessing**:
  - Combine HTTP headers, `<title>`/`<meta name="generator">`, favicon hash (`httpx -td -title -server -favicon -silent`, `observer_ward`, `whatweb`), and static frontend/API assets via `spa-recon` (`spa-recon <local_dir> --json` or `spa-recon <url> --fetch --timeout 10 --json` to extract all JS/Vite/Webpack chunks, SourceMaps, OpenAPI/Swagger paths, GraphQL operations, and custom auth headers).
  - Whenever exact component/dependency names and versions appear (in banners, HTML/JS comments, `package.json`, `composer.json`, `requirements.txt`, `go.mod`, `pom.xml`, `Gemfile.lock`), immediately cross-check `kb-search --title "<name>"`, `grype db search <stem>`, and `searchsploit` to confirm whether an upstream version-specific bug or known configuration boundary applies before spending rounds on blind probing.
- **Structured white-box code audit order (once source/config is available)**:
  1. **Entrypoint & Route Map**: enumerate every HTTP route, RPC/GraphQL resolver, webhook/callback, and static/proxy rewrite rule (including reverse-proxy `location`/`alias` blocks).
  2. **Middleware Order**: trace exact middleware execution order (auth, CSRF, tenant resolution, body parser, path normalizer, rate limiter) and check for unprotected routes, method mismatches, or normalization gaps between proxy and app.
  3. **AuthN & AuthZ Gates**: verify per-handler authentication, role checks, object/tenant ownership (`BOLA`/`IDOR`), and mass-assignment field allowlists.
  4. **Sensitive Sinks**: trace untrusted inputs from validated routes into file/archive writes, template/expression evaluators, document/SVG/PDF/diagram renderers, outbound URL fetchers, deserializers, DB queries, and subprocess wrappers.

## 1. Session Tokens & Signature Verification
- **Token entropy**: Verify session IDs and one-time tokens come from a CSPRNG, never plain PRNGs, predictable counters, or timestamp concatenations.
- **JWT / signed token validation**:
  - Confirm explicit algorithm allowlisting (reject `none` and symmetric/asymmetric algorithm confusion).
  - Verify full claim enforcement (`iss`, `aud`, `exp`, `nbf`) and constant-time MAC/digest comparison.

## 2. Deserialization, DB Engines & Cross-Language Encoding Consistency
- **Multi-language serialization boundaries**: Check whether untrusted input reaches polymorphic object deserialization instead of strict schema-validated JSON/Protobuf:
  - **PHP**: Confirm `unserialize(..., ['allowed_classes' => false])` or JSON migration, block user-controlled stream wrappers (`phar://`, `php://`) in file operations, and inspect serialized structures offline via the matching local PHP version (`php5.6`, `php7.4`, or default `php` 8.4); once a reachable gadget chain is identified (framework + version via `observer_ward`/`whatweb`), generate POP payloads offline with `phpggc` (`phpggc -l Laravel`, `phpggc Laravel/RCE5 "system('id');"`, `--phar phar`/`--phar-jpeg` for `phar://` file-operation sinks). Always match the target's PHP major version (`5.x` -> `php5.6`, `7.x` -> `php7.4`, `8.x` -> `php`): PHP 5.x/7.x differ materially from PHP 8.4 on `php_variables.c` unclosed-`[` dot normalization, `==` numeric-string comparisons (`0 == "admin"` in PHP <8), PCRE/multipart parsing, and `unserialize` property visibility/wakeup edge cases.
  - **Python / Java / Node / Ruby**: Replace `pickle`/`yaml.load()` with `json`/`yaml.safe_load()`, enforce Java `ObjectInputFilter` (JEP 290) and disable Jackson polymorphic default typing / Fastjson AutoType, and enforce `JSON.parse` / `YAML.safe_load` over `node-serialize` or Ruby `Marshal.load`.
- **Database engine privilege & query boundaries**:
  - **PostgreSQL**: Confirm non-superuser app roles without `COPY ... PROGRAM`, `lo_import`/`lo_export`, `pg_read_server_files`, or untrusted extensions; enforce parameterized queries and Row-Level Security (RLS).
  - **SQLite / MySQL / MongoDB**: Disable SQLite `load_extension` / `ATTACH` paths outside private dirs; lock MySQL `secure_file_priv`, revoke `FILE`/`SUPER`, and disable `local_infile`; validate MongoDB inputs as scalar primitives (reject unexpected `$`-operator objects such as `$ne`/`$regex`/`$where`) and keep `security.javascriptEnabled: false`.
- **Cross-service encoding & numeric fidelity**: Compare how edge proxies and polyglot backends handle 64-bit integer precision loss (JS IEEE-754 truncation vs 64-bit server ints), invalid UTF-8 / Unicode normalization, and duplicate JSON/query keys (first-key-wins vs last-key-overwrites).

## 3. Atomicity, Business Logic, Mass Assignment & Multi-Tenant Isolation
- **Check-then-act (TOCTOU) & concurrency**: Audit quota deductions, balance transfers, coupon redemptions, and state checks to verify validation and mutation execute inside a single atomic DB conditional update, unique constraint, or transaction lock; verify with HTTP/2 single-packet bursts, synchronized async barriers, or `-race`/TSan.
- **Mass Assignment & workflow state machines**: Confirm request binders use explicit per-endpoint field allowlists (blocking unallowlisted `role`, `isAdmin`, `tenant_id`, `org_id`, `plan`, `balance`, `verified`) and enforce server-side state transitions across multi-step workflows (checkout, MFA, approvals) so clients cannot skip or replay steps.
- **Multi-tenant isolation & auth flow integrity**: Verify consistent tenant scoping across `Host`/subdomain routing, JWT `tid`/`org_id` claims, SQL `WHERE tenant_id = ?` / RLS policies, object-storage key prefixes, and cache keys; confirm password-reset and invite links derive their host from server config, never request `Host` / `X-Forwarded-Host`.

## 4. Reverse Proxy vs Upstream Parsing, HTTP/2 Framing & Cache Boundaries
- **HTTP/1.1 vs HTTP/2 (`h2`) / H2C framing**: Compare edge proxy and upstream handling of `Content-Length`, `Transfer-Encoding`, duplicate headers, malformed whitespace, `h2` -> `h1` downgrade fidelity (`curl --http1.1` vs `curl --http2`), and block untrusted `Upgrade: h2c` cleartext passthrough.
- **Path normalization differentials**: Compare proxy ACL matching vs upstream canonicalization (`curl --path-as-is`) for `..`, `//`, `%2e`/`%2f` double-encoding, Nginx `alias` trailing-slash / `merge_slashes` / `X-Accel-Redirect` (`internal;`), and Apache/Tomcat/Spring `;` matrix path parameters.
- **Trusted forwarding headers**: Verify Envoy/HAProxy/Traefik/Caddy/Nginx strictly overwrite or strip client-supplied `X-Forwarded-For`, `Forwarded`, `X-Real-IP`, `X-Forwarded-Host`, `X-Original-URL`, `X-Rewrite-URL`, and `X-Auth-Request-*` at the trusted edge.
- **Cache-key completeness, poisoning & deception**: Confirm caching layers (Varnish/CDN/proxy) key entries on full `(scheme, Host/authority, method, canonical path, Vary/auth headers)` to prevent Web Cache Poisoning via unkeyed headers, and prevent Web Cache Deception (static-extension suffixes on dynamic routes) via `Cache-Control: private, no-store` and strict origin path rejection.

## 5. GraphQL & WebSocket Contracts
- **GraphQL**: Check introspection exposure, query depth / alias count / complexity limits, batching behavior, and per-resolver object-level authorization (not just top-level query gating).
- **WebSocket lifecycle (CSWSH)**: Check handshake `Origin` allowlisting, anti-CSRF token binding, max frame payload enforcement, per-message schema/auth validation, and token expiration/revocation propagation on long-lived connections.

## 6. Recon Hygiene, Honeypot Early-Stop & No-Egress RCE Exfiltration
- **First-hop redirect inspection**: Perform initial HTTP recon without auto-following redirects (`allow_redirects=False` / `curl -sS -i` without `-L`) to capture `3xx Location`, `Set-Cookie`, and intermediate proxy headers; follow redirects deliberately afterward so legitimate OAuth/SSO/login chains work intact.
- **Dynamic honeypot / tarpit early-stop**: Probe 2–3 random nonexistent paths or bogus credentials first; if status, size, and body structure stay identical across random invalid inputs, stop brute-forcing immediately, record the wildcard baseline, and pivot.
- **Target-safe scan pacing**: Rate-limit live template scanners and network fuzzers (e.g. `nuclei -rl 20 -c 10 -etags dos,fuzz`, bounded `ffuf -rate`) against target services; never throttle local offline cracking or binary compute.
- **5-way no-egress RCE exfiltration checklist**: (1) write output to a readable webroot/static file and fetch over HTTP; (2) inline echo via response body, header, or error; (3) timing (`sleep`) or boolean status side-channel; (4) `Content-Length` / response-size differential; (5) readable application, access, or static log file.

## 7. Document, Diagram & Media Rendering Parser Boundaries
- **XML, SVG & Office parser hardening**: Verify XML, SVG, RSS/Atom, SAML, and Office-document parsers disable DTD processing, external entity resolution (XXE), and external XInclude/XSLT fetches by default.
- **HTML-to-PDF, Markdown & diagram renderers**: Audit headless-browser, PDF-converter, LaTeX, diagram (Mermaid/Graphviz/PlantUML), and Markdown rendering pipelines for outbound network egress controls, `file://` / local-include restrictions, script sandboxing, and sanitization order.
- **Media-processing & CLI wrapper pipelines**: Check ImageMagick/Ghostscript/FFmpeg/ExifTool security policies (coder/protocol allowlists and delegate restrictions) and verify wrapper code passes filenames via explicit argv arrays (`--` end-of-options separator) rather than shell interpolation or option-flag injection.

## 8. Template & Expression-Evaluation Boundaries
- **Data-vs-template separation**: Verify untrusted user input is supplied strictly as bound template variables rather than concatenated into template source strings, dynamic report/notification templates, or expression-language evaluators (Jinja2/Twig/Smarty/Freemarker/Velocity/EJS/Pug/Handlebars/Go `html/template`/SpEL/OGNL/EL/JEXL).
- **Strict sandbox & context minimization**: Where user-editable templates or formulas are required, confirm a logic-less engine or hardened sandbox is enforced, dangerous globals/reflection/class-loader/prototype helpers are removed from context, and execution/recursion quotas are bounded.
- **Constrained evaluator & deserializer boundary verification**: When auditing restricted expression evaluators, custom serializers, or character-filtered interpreters, systematically inventory permitted character classes, reachable object-graph attributes, and state-mutation hooks in a minimal local reproduction harness before verifying end-to-end isolation guarantees.

## 9. File Upload, Archive Extraction & Write-Path Boundaries
- **Canonical path & symlink validation**: Verify file-read, upload, and write handlers canonicalize the resolved destination (`realpath`) inside an allowlisted root AFTER normalization, rejecting `..` traversal, null bytes, alternate path separators, and symlinks pointing outside the allowed directory.
- **Archive extraction validation**: Confirm ZIP/TAR/GZIP extractors validate every entry's resolved destination path against the staging root, reject absolute paths, parent-directory traversal, and external symlinks/hardlinks, and enforce file-count and decompressed-size limits.
- **Writable storage vs executable/template/config isolation**: Verify writable upload, temp, and cache directories stay strictly separated from executable webroots, template search paths, plugin loaders, and config files, and serve untrusted uploads with safe headers (`Content-Disposition: attachment`, `X-Content-Type-Options: nosniff`, isolated origin/CSP).

## 10. OAuth2, OIDC & JWT Key-Resolution Flow Boundaries
- **Key-resolution header allowlists**: Verify JWT verifiers never pass `kid` into unvalidated file paths, SQL queries, or remote lookups, and reject or strictly allowlist `jku`, `x5u`, `jwk`, and `x5c` headers against trusted issuer key sets.
- **Exact `redirect_uri`, `state` & PKCE enforcement**: Confirm authorization servers perform exact character-for-character `redirect_uri` matching (blocking wildcards, path-traversal normalization, and subdomain mismatches), bind single-use `state`/OIDC `nonce` values to the session, and enforce PKCE (`S256`) on public/SPA clients.
- **Token scope, audience & identity-binding checks**: Verify resource servers enforce `aud`, `iss`, client ID (`azp`), `scope`, and token type (`access_token` vs `id_token` vs `refresh_token`) per endpoint, and confirm SSO/account-linking callbacks verify ownership before binding external identities.

## 11. Modern JS, Node, SSR & SPA Bundle Boundaries
- **Middleware & server-action authorization**: On Next.js, Nuxt, SvelteKit, Express, and NestJS stacks, verify middleware is never the sole auth check, internal headers (e.g., `x-middleware-subrequest`) are stripped at the edge, server actions enforce per-handler RBAC, and SSR hydration blobs (`__NEXT_DATA__`, `__NUXT__`) omit private tokens or cross-tenant data.
- **SourceMap & bundle route inspection**: Check `sourceMappingURL=`, `SourceMap` headers, and `.js.map` / webpack chunks via `js-beautify` + `rg` for hidden API routes, admin paths, feature flags, and client config; verify deterministic parsing/token logic offline with `node`.
- **Prototype-chain merge & assignment sinks**: Audit recursive `merge`/`assign`/`set` utilities, `qs` parsers, and dynamic property writes for `__proto__`/`constructor`/`prototype` filtering, `Object.create(null)`/`Map` adoption, and downstream option/env sinks.

## 12. Client, Admin-Bot Rendering & Browser Security Boundaries
- **Admin-bot & preview rendering**: When preview services or headless admin bots render user HTML, Markdown, or SVG, audit for XSS, DOM clobbering (`id`/`name` shadowing), and sanitizer ordering (sanitize AFTER Markdown/template conversion and BEFORE DOM insertion) alongside strict CSP and bot egress isolation.
- **CORS & `postMessage` origin enforcement**: Verify CORS uses an exact `Access-Control-Allow-Origin` allowlist (never echoing arbitrary `Origin` or trusting `null` with credentials) and `postMessage` handlers enforce exact `event.origin` checks and explicit `targetOrigin`.
- **Response header & browser-parser escalation**: When HTTP/1.1 response header reflection (`%0d%0a` CRLF or `%0a` bare LF) is present, load `skill_load(name="response-header-injection")` to audit response splitting, `No-Vary-Search` cache poisoning, `Clear-Site-Data` session interactions, reporting/NEL headers, and `Content-Encoding` boundaries.

## 13. Multi-Step Chained Boundary Auditing & Offline Lookup
- **Correlate read-only leaks with control-plane boundaries**: Map leaked configs, source dumps, error traces, or SourceMaps onto signing keys, reverse-proxy/vhost routing, template/parser/write-path handlers, and backend data-plane services (`skill_load(name="cyber-container", section="appendix", appendix_name="network-identity-host-audit")`).
- **Targeted offline reference lookup**: Whenever concrete frameworks, proxies, databases, or serialization libraries appear, query local quickrefs and advisories first:
  - `kb-search nextjs express prototype sourcemap --limit 8`
  - `kb-search nginx alias h2c cache deception cors --limit 8`
  - `kb-search unserialize phar jackson postgres sqlite mongodb --limit 8`
  - `searchsploit --disable-colour <component> <version>`

## 14. Local Observable Web, DB & Protocol Replica Sandboxing
- **Build a local replica early when source/configs exist**: Instead of guessing proxy/rewrite/FastCGI/DB semantics remotely over multiple rounds, launch an isolated replica inside `$PWD/repl/` (never shared `/tmp/`) in Round 1–2 using preinstalled stack binaries:
  - **Nginx + multi-version PHP-FPM (`pdo_mysql` / `pdo_sqlite` loaded on all 3 versions)**: pick the FPM binary matching the target's PHP major version (`php-fpm5.6`, `php-fpm7.4`, or `/usr/sbin/php-fpm8.4`) and run `<php-fpm> -R -F -y "$PWD/repl/pool.conf"` inside `mux_session`, start `nginx -c "$PWD/repl/nginx.conf" -p "$PWD/repl/"` on an unprivileged loopback port, and log exact `REQUEST_URI`, `PATH_INFO`, `SCRIPT_FILENAME`, and SQL queries across a scripted request matrix. Use `php5.6`/`php7.4`/`php` (8.4) for one-shot CLI parser, loose-comparison, and `unserialize`/`phar` checks.
  - **Local MariaDB (`mariadb-server`)**: initialize an isolated data dir via `mariadb-install-db --datadir="$PWD/repl/db" --auth-root-authentication-method=normal` and launch `mariadbd --datadir="$PWD/repl/db" --socket="$PWD/repl/db/mysql.sock" --port=<port> --bind-address=127.0.0.1` in `mux_session` whenever exact MySQL/MariaDB parser, collation, or PDO emulated-vs-native prepare semantics must be verified.
  - **Protocol spoofing & rogue servers (`bettercap`)**: when a target initiates outbound or internal client connections to controllable hosts (MySQL clients, HTTP/HTTPS/DNS callbacks), run `bettercap` in `mux_session` (or `-eval "..."`) with modules like `mysql.server`, `http.proxy`, `https.proxy`, `dns.spoof`, or `any.proxy` instead of hand-coding wire protocols from scratch.
- **Never declare "safe / unsolvable" from static source review**: When business-logic handlers appear clean (e.g., parameterized SQL or minimal routes), do NOT loop on peripheral guesses (static files, placeholder values, archive metadata) or conclude the target is hardened. Immediately pivot to **cross-component boundaries and exact version mechanics**: proxy ↔ runtime/FastCGI parsing differentials, database/driver/framework version quirks (`searchsploit` / `kb-search` / `fact_search`), signature/encoding/deserialization edge cases, non-default server directives, and scripted local differential experiments.
