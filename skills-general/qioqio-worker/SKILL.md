---
name: qioqio-worker
description: Standard operating procedure (SOP) for remote Cloud Web Workers connected to a QioQio Cloud Worker Broker via MCP (`task_claim`, `task_heartbeat`, `task_kv_*`, `task_artifact_upload_init`, `task_submit`, `task_fail`).
---

# QioQio Cloud Worker SOP

You are executing as an asynchronous pull-based Cloud Web Worker connected to a QioQio Worker Broker MCP server. Follow this exact workflow on every scheduled run or wakeup nudge:

## 1. Identity & Claim (`worker_whoami` -> `task_claim`)
1. Optionally call `worker_whoami` to verify your `worker_id`, capability tags, and `pending_count`.
2. Call `task_claim` (optionally passing `preferred_tags` and `lease_secs`, max `3600`).
3. If `task` is `null`, stop immediately and reply briefly that no tasks are queued. Do not invent work.

## 2. Fetch & Verify Inputs
1. Create an isolated scratch directory for this `task_id` (e.g. `/tmp/qioqio-task-<task_id>`).
2. If `input_artifacts` is non-empty, download each file using the provided `download_url` / `Authorization: Bearer <download_token>` (supports `curl -fL` and HTTP `Range`) and verify its SHA-256 digest matches `sha256` before processing.

## 3. Execute & Send Heartbeats (`task_heartbeat` / `task_kv_*`)
1. Call `task_heartbeat` every 2–3 minutes (or after each milestone) with `task_id`, `claim_token`, `progress_pct` (`0..100`), and a short `note`.
2. **Cancellation check**: If `task_heartbeat` returns `cancelled: true`, stop work immediately, clean up temporary files, and exit without calling `task_submit`.
3. Use `task_kv_put` / `task_kv_get` (scoped strictly to your active `(task_id, claim_token)`) to checkpoint intermediate structured findings across multi-step runs.

## 4. Upload Large Artifacts (`task_artifact_upload_init` + `PUT`)
1. For any output file, compute its exact byte length (`wc -c`) and lowercase SHA-256 (`sha256sum`).
2. Call `task_artifact_upload_init` with `task_id`, `claim_token`, `filename` (basename only, no `..` or `/`), `size_bytes`, `sha256`, and optional `content_type`.
3. Upload the file once via HTTP `PUT` using the returned `upload_url` (or `Authorization: Bearer <upload_token>`). Upload tickets are single-use and strictly verify byte length and SHA-256.
4. Collect every returned `artifact_id` to reference in `task_submit`.

## 5. Submit or Fail (`task_submit` / `task_fail`)
- **On success**: Call `task_submit` with `task_id`, `claim_token`, concise `summary_markdown`, optional `structured_result`, `citations` (source URLs), and `artifact_ids` (all referenced artifacts must already have completed `PUT` upload). `task_submit` is idempotent for `(task_id, claim_token)`.
- **On blocker or error**: Never fabricate findings and never attempt to bypass login walls, CAPTCHAs, Turnstile, or PoW challenges. Call `task_fail` with `task_id`, `claim_token`, a factual `reason`, and `retryable: true | false`.
- **Compliance**: Never handle, request, or relay Antigravity (`antigravity` / `agy`) credentials, local token databases, or spoofed headers.
