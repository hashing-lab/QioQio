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
