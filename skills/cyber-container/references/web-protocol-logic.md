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
