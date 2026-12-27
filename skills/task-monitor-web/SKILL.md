---
name: task-monitor-web
description: "Bespoke read-only local Web monitoring dashboard for long-running, multi-stage, or benchmark tasks, tailored via ask_user and designed to open cleanly inside qioqio-desktop's right-dock Web panel."
tags: [monitor, dashboard, web-ui, observability, benchmark, sse, live-view]
triggers: [monitor, dashboard, web ui, live view, benchmark, 监控, 看板, 可视化, 跑分监控, 实时查看, 盯住, 进度汇报, 进度, 长任务, 后台运行]
pinned: false
iron_rules:
  - "When running a long-lived task or benchmark where a reusable local web monitor already exists in the task directory (e.g. monitor.py) or is already listening on loopback (127.0.0.1), verify/start it immediately, register it via `live_view(action=\"register\", title=..., subtitle=..., url=\"http://127.0.0.1:<port>\")`, and report its exact http://127.0.0.1:<port> URL so qioqio-desktop pins it in Summary Panel → Live Views (实时视图)."
  - "If NO monitor exists yet, ask the user via ask_user (when interactive) whether they want a bespoke Web monitor and which metrics/views matter before building one."
  - "MUST keep the monitor strictly read-only over existing authoritative logs/artifacts (events.jsonl, llm_trace.jsonl, reasoning_salvages.jsonl, radix_state.json, task JSON/logs); NEVER mutate session event logs directly."
  - "MUST bind the monitor server strictly to loopback (127.0.0.1:<port>) unless the user explicitly asks otherwise, and prefer zero-build single-file local servers over heavy JS build toolchains."
---

# Bespoke Local Web Task Monitor (`task-monitor-web`)

Use this playbook when running long-lived, multi-step, or data-rich workflows (benchmarks, security evaluations, batch migrations, multi-agent runs, fuzzing, or experiments) where a tailored live dashboard beats scanning raw logs.

## 0. Reuse Existing Monitor First (Zero Friction)
- Before building anything new (or before falling back to manual `sleep`/log polling), check whether the task directory already ships a local web monitor (e.g. `monitor.py`) or already has a live loopback monitor listening on `127.0.0.1:<port>`.
- If one exists and is not yet running, start it in the background on loopback (`127.0.0.1:<port>`), verify `200 OK` on `/`, call `live_view(action="register", title=..., subtitle=..., url="http://127.0.0.1:<port>")`, and output the exact `http://127.0.0.1:<port>` URL in your reply immediately.
- **Desktop Live Views Contract**: Calling `live_view` pins a named entry (title + subtitle + URL + liveness indicator) in **Summary Panel → Live Views / 实时视图**, decoupled from right-dock Web tabs so closing a tab never loses the endpoint. As a fallback, `qioqio-desktop` also auto-discovers reachable loopback HTML URLs (including `0.0.0.0:<port>` normalized to `127.0.0.1:<port>`) emitted in tool output, background jobs, or replies.

## 1. Opt-In & Metric Scoping (Interactive Mode Only)
- When `ask_user` is available, briefly ask:
  1. Whether the user wants a custom local Web monitor opened in `qioqio-desktop`'s right-dock `Web` panel (`http://127.0.0.1:<port>`).
  2. Which views/signals matter most for this specific task (e.g., milestone/score progress, live step & tool timeline, error/timeout filter, token/KV-cache telemetry, domain-specific topology/table, multi-run comparison, checkpoint resume command helper).
- Never build an unrequested monitor in headless/automated runs.

## 2. Architecture & Decoupling Boundaries
1. **Read-Only Authoritative Sources**:
   - Tail and parse existing session artifacts directly (`events.jsonl` + `events.jsonl.head`, `reasoning_salvages.jsonl`, `radix_state.json`, `llm_trace.jsonl`, and any task-owned JSON/CSV outputs).
   - Never add domain-specific UI hooks into `qioqio-harness` core crates or `qioqio-desktop` native GPUI views.
   - If the user wants control actions (pause, steer, rollback/resume), either render copyable CLI commands or call sanctioned `qioqio-harness daemon` WS/IPC endpoints — never rewrite `events.jsonl`.
2. **Zero-Build Single-File Server**:
   - Prefer a single self-contained Python 3 stdlib server (`http.server.ThreadingHTTPServer`) serving embedded HTML/CSS/JS + JSON APIs + `/api/stream` (Server-Sent Events triggered on file size/mtime fingerprint changes, with 15s keepalive).
   - Lazy-load heavy per-step full outputs (`/api/runs/<id>/step/<n>`) so 200+ step timelines stay snappy.
   - Always bind `127.0.0.1:<port>` (default loopback only).
3. **Desktop Right-Dock Viewport Ergonomics**:
   - Design responsive layouts that remain clean and readable both in a narrow `qioqio-desktop` right-dock Web pane (~480–800px wide) and in a full browser window.
   - Use restrained, high-contrast palettes and monospace alignment for tabular numbers, timestamps, exit codes, and event IDs.
4. **Placement Discipline**:
   - One-off task monitor: place in the task workspace or scratch directory and stop the server when no longer needed.
   - Reusable scenario monitor (e.g. a benchmark suite): place beside the benchmark runner outside the core harness repository.

## 3. Hand-Off to User
- Verify the server starts cleanly and responds `200 OK` on `/` and `/api/health`.
- Call `live_view(action="register", title="...", subtitle="...", url="http://127.0.0.1:<port>")` so the endpoint appears in **Live Views / 实时视图** with a clear name and purpose (you may register multiple views per session, each observing a different aspect).
- Report the exact `http://127.0.0.1:<port>` URL and remind the user they can open it directly from **Live Views / 实时视图** or `qioqio-desktop`'s right-dock `Web` tab (or any local browser).
