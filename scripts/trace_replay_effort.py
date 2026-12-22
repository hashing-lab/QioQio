#!/usr/bin/env python3
"""G1 Effort & Budget-Tokens Calibration Replay Script (Anthropic-compatible gateway).

Replays sampled requests from `llm_trace.jsonl` faithfully (including `static_system_prefix`,
`visible_tools`, structured `tool_use` / `tool_result` history, and `cache_control: ephemeral`
breakpoints) across configured reasoning effort levels (`high`, `medium`, `low`) and optional
`thinking.budget_tokens`, reporting:
- paired median reasoning_chars / est_tokens delta (medium vs high, low vs high)
- malformed tool-name rate (tool calls not in request `visible_tools` / `tools`)
- gateway `thinking.budget_tokens` acceptance vs rejection vs actual length effect
- `cache_read_input_tokens` retention across effort switches on the same prompt

Supports `--dry-run` for offline validation without making any network requests.
Never prints API keys, credentials, or raw response content.
"""

from __future__ import annotations

import argparse
import glob
import json
import os
from pathlib import Path
import statistics
import sys
import time
import urllib.error
import urllib.request
from typing import Any


def load_env_file(path: str) -> dict[str, str]:
    out: dict[str, str] = {}
    if not path or not os.path.isfile(path):
        return out
    with open(path, "r", encoding="utf-8", errors="ignore") as f:
        for line in f:
            s = line.strip()
            if not s or s.startswith("#") or "=" not in s:
                continue
            k, v = s.split("=", 1)
            out[k.strip()] = v.strip().strip('"').strip("'")
    return out


def est_tokens_and_cjk(text: str) -> tuple[int, float]:
    if not text:
        return 0, 0.0
    ascii_n = 0
    non_ascii_n = 0
    cjk_n = 0
    for ch in text:
        cp = ord(ch)
        if cp < 128:
            ascii_n += 1
        else:
            non_ascii_n += 1
            if (
                0x3000 <= cp <= 0x303F
                or 0x3040 <= cp <= 0x30FF
                or 0x3400 <= cp <= 0x4DBF
                or 0x4E00 <= cp <= 0x9FFF
                or 0xAC00 <= cp <= 0xD7AF
                or 0xF900 <= cp <= 0xFAFF
                or 0xFF00 <= cp <= 0xFFEF
            ):
                cjk_n += 1
    total = ascii_n + non_ascii_n
    return ascii_n // 4 + non_ascii_n, (cjk_n / total if total else 0.0)


def sample_requests(
    root: str,
    limit: int,
    min_rc: int,
    tool_filter: str = "any",
) -> list[dict[str, Any]]:
    pattern = os.path.join(root, "*", "round-*", "session", "llm_trace.jsonl")
    candidates: list[tuple[int, str, dict[str, Any]]] = []
    for p in sorted(glob.glob(pattern)):
        tag = p.split("challenges/", 1)[-1].replace("/session/llm_trace.jsonl", "")
        with open(p, "r", encoding="utf-8", errors="ignore") as f:
            for idx, line in enumerate(f, 1):
                if not line.strip():
                    continue
                try:
                    o = json.loads(line)
                except Exception:
                    continue
                req = o.get("request") or {}
                msgs = req.get("messages") or o.get("messages") or []
                resp = o.get("response") or {}
                rc = str(resp.get("reasoning_content") or resp.get("reasoning") or "")
                if not msgs or len(rc) < min_rc:
                    continue
                vis = req.get("visible_tools")
                raw_tools = req.get("tools") or []
                has_tools = (len(vis) > 0) if isinstance(vis, list) else (len(raw_tools) > 0)
                if tool_filter == "with_tools" and not has_tools:
                    continue
                if tool_filter == "tool_less" and has_tools:
                    continue
                candidates.append((len(rc), f"{tag}#req{idx}", o))
    candidates.sort(key=lambda x: x[0])
    if len(candidates) <= limit:
        return [{"sample_id": tag, "orig_rc": rlen, "entry": o} for rlen, tag, o in candidates]
    step = len(candidates) / limit
    picked = []
    for i in range(limit):
        rlen, tag, o = candidates[int(i * step)]
        picked.append({"sample_id": tag, "orig_rc": rlen, "entry": o})
    return picked


def _normalize_content_blocks(msg: dict[str, Any]) -> tuple[str, list[dict[str, Any]]]:
    role = str(msg.get("role") or "user")
    content = msg.get("content")
    if role == "tool":
        cid = str(msg.get("tool_call_id") or "call_0")
        text = content if isinstance(content, str) else json.dumps(content, ensure_ascii=False)
        return "user", [{"type": "tool_result", "tool_use_id": cid, "content": text or ""}]
    if role == "assistant":
        blocks: list[dict[str, Any]] = []
        if isinstance(content, str) and content:
            blocks.append({"type": "text", "text": content})
        for tc in msg.get("tool_calls") or []:
            if not isinstance(tc, dict):
                continue
            args = tc.get("arguments")
            if not isinstance(args, dict):
                try:
                    args = json.loads(args) if isinstance(args, str) else {}
                except Exception:
                    args = {}
            blocks.append(
                {
                    "type": "tool_use",
                    "id": str(tc.get("call_id") or tc.get("id") or "call_0"),
                    "name": str(tc.get("name") or "unknown"),
                    "input": args,
                }
            )
        if not blocks:
            blocks.append({"type": "text", "text": "."})
        return "assistant", blocks
    text = content if isinstance(content, str) else json.dumps(content, ensure_ascii=False)
    return "user", [{"type": "text", "text": text or "."}]


def to_anthropic_payload(
    entry: dict[str, Any],
    model: str,
    effort: str,
    budget_tokens: int | None,
    max_tokens: int,
    cache_breakpoints: bool = True,
) -> tuple[dict[str, Any], set[str]]:
    req = entry.get("request") or {}
    raw_msgs = req.get("messages") or entry.get("messages") or []
    raw_tools = req.get("tools") or entry.get("tools") or []
    visible_tools = req.get("visible_tools")
    visible_set = set(visible_tools) if isinstance(visible_tools, list) else None

    sys_parts: list[str] = []
    static_prefix = req.get("static_system_prefix")
    if isinstance(static_prefix, str) and static_prefix.strip():
        sys_parts.append(static_prefix)

    anth_msgs: list[dict[str, Any]] = []
    for m in raw_msgs:
        if not isinstance(m, dict):
            continue
        if m.get("role") == "system":
            c = m.get("content")
            if isinstance(c, str) and c.strip():
                sys_parts.append(c)
            continue
        role, blocks = _normalize_content_blocks(m)
        if anth_msgs and anth_msgs[-1]["role"] == role:
            anth_msgs[-1]["content"].extend(blocks)
        else:
            anth_msgs.append({"role": role, "content": blocks})
    if not anth_msgs or anth_msgs[0]["role"] != "user":
        anth_msgs.insert(0, {"role": "user", "content": [{"type": "text", "text": "Continue."}]})

    if cache_breakpoints and len(anth_msgs) >= 2:
        # Place an ephemeral cache breakpoint on the history boundary to measure KV-cache retention.
        last_hist_blocks = anth_msgs[-2]["content"]
        if last_hist_blocks and isinstance(last_hist_blocks[-1], dict):
            last_hist_blocks[-1] = {**last_hist_blocks[-1], "cache_control": {"type": "ephemeral"}}

    tools_out: list[dict[str, Any]] = []
    valid_names: set[str] = set()
    for t in raw_tools:
        if not isinstance(t, dict) or not t.get("name"):
            continue
        name = str(t["name"])
        if visible_set is not None and name not in visible_set:
            continue
        valid_names.add(name)
        schema = t.get("parameters_schema") or t.get("input_schema") or {"type": "object", "properties": {}}
        if isinstance(schema, dict) and "type" not in schema:
            schema = {"type": "object", "properties": schema}
        tools_out.append(
            {
                "name": name,
                "description": str(t.get("description") or ""),
                "input_schema": schema,
            }
        )
    if cache_breakpoints and tools_out:
        tools_out[-1]["cache_control"] = {"type": "ephemeral"}

    payload: dict[str, Any] = {
        "model": model,
        "max_tokens": max_tokens,
        "messages": anth_msgs,
        "output_config": {"effort": effort},
    }
    if sys_parts:
        sys_blocks = [{"type": "text", "text": p} for p in sys_parts]
        if cache_breakpoints:
            sys_blocks[-1]["cache_control"] = {"type": "ephemeral"}
        payload["system"] = sys_blocks
    if tools_out:
        payload["tools"] = tools_out
    if budget_tokens is not None:
        payload["thinking"] = {"type": "enabled", "budget_tokens": budget_tokens}
    return payload, valid_names


def call_anthropic(
    base_url: str,
    api_key: str,
    payload: dict[str, Any],
    timeout_s: float,
    max_429_retries: int = 3,
) -> dict[str, Any]:
    url = base_url.rstrip("/")
    if not url.endswith("/v1/messages"):
        url = f"{url}/v1/messages"
    body = json.dumps(payload).encode("utf-8")
    for attempt in range(max_429_retries + 1):
        req = urllib.request.Request(
            url,
            data=body,
            headers={
                "content-type": "application/json",
                "x-api-key": api_key,
                "anthropic-version": "2023-06-01",
            },
            method="POST",
        )
        t0 = time.monotonic()
        try:
            with urllib.request.urlopen(req, timeout=timeout_s) as resp:
                raw = json.loads(resp.read().decode("utf-8", errors="replace"))
            return {"ok": True, "status": 200, "elapsed_s": round(time.monotonic() - t0, 2), "body": raw}
        except urllib.error.HTTPError as exc:
            err_txt = exc.read().decode("utf-8", errors="replace")[:400]
            if exc.code == 429 and attempt < max_429_retries:
                backoff = 4.0 * (2**attempt)
                print(f"[replay] 429 rate-limited, sleeping {backoff:.0f}s (retry {attempt + 1}/{max_429_retries})", file=sys.stderr, flush=True)
                time.sleep(backoff)
                continue
            return {"ok": False, "status": exc.code, "elapsed_s": round(time.monotonic() - t0, 2), "error": err_txt}
        except Exception as exc:
            return {"ok": False, "status": 0, "elapsed_s": round(time.monotonic() - t0, 2), "error": str(exc)[:300]}
    return {"ok": False, "status": 429, "elapsed_s": 0.0, "error": "429 retries exhausted"}


def extract_metrics(res: dict[str, Any], valid_tool_names: set[str]) -> dict[str, Any]:
    if not res.get("ok"):
        return {"ok": False, "status": res.get("status"), "elapsed_s": res.get("elapsed_s"), "error": res.get("error")}
    body = res["body"]
    blocks = body.get("content") or []
    thinking_parts: list[str] = []
    text_chars = 0
    tool_calls = 0
    malformed = 0
    invalid_names: list[str] = []
    for b in blocks:
        if not isinstance(b, dict):
            continue
        btype = b.get("type")
        if btype == "thinking":
            thinking_parts.append(str(b.get("thinking") or ""))
        elif btype == "text":
            text_chars += len(str(b.get("text") or ""))
        elif btype == "tool_use":
            tool_calls += 1
            tname = str(b.get("name") or "")
            if valid_tool_names and tname not in valid_tool_names:
                malformed += 1
                invalid_names.append(tname)
    thinking_text = "\n".join(thinking_parts)
    est_tok, cjk_ratio = est_tokens_and_cjk(thinking_text)
    usage = body.get("usage") or {}
    in_tok = int(usage.get("input_tokens") or 0)
    cache_read = int(usage.get("cache_read_input_tokens") or 0)
    cache_create = int(usage.get("cache_creation_input_tokens") or 0)
    total_in = in_tok + cache_read + cache_create
    return {
        "ok": True,
        "elapsed_s": res["elapsed_s"],
        "thinking_chars": len(thinking_text),
        "thinking_est_tokens": est_tok,
        "cjk_ratio": round(cjk_ratio, 3),
        "text_chars": text_chars,
        "tool_calls": tool_calls,
        "malformed_tool_calls": malformed,
        "invalid_tool_names": invalid_names,
        "stop_reason": body.get("stop_reason"),
        "input_tokens": in_tok,
        "cache_read_tokens": cache_read,
        "cache_creation_tokens": cache_create,
        "cache_read_pct": round((cache_read / total_in * 100.0), 1) if total_in else 0.0,
        "output_tokens": int(usage.get("output_tokens") or 0),
    }


def main() -> int:
    bench_root = Path(os.environ.get("QIOQIO_BENCH_DIR") or (Path(__file__).resolve().parents[2] / "qioqio-bench"))
    ap = argparse.ArgumentParser(description="G1 effort/budget_tokens calibration replay")
    ap.add_argument("--root", default=str(bench_root / ".tsec-data/challenges"))
    ap.add_argument("--env-file", default=str(bench_root / ".env.tsec.local"))
    ap.add_argument("--samples", type=int, default=10)
    ap.add_argument("--min-rc", type=int, default=2000)
    ap.add_argument("--tool-filter", choices=["any", "with_tools", "tool_less"], default="any")
    ap.add_argument("--efforts", default="high,medium,low")
    ap.add_argument("--repeats", type=int, default=1)
    ap.add_argument("--budget-tokens", type=int, default=None)
    ap.add_argument("--max-tokens", type=int, default=8192)
    ap.add_argument("--delay-s", type=float, default=1.5)
    ap.add_argument("--timeout", type=float, default=120.0)
    ap.add_argument("--dry-run", action="store_true")
    ap.add_argument("--out", default="")
    args = ap.parse_args()

    env_map = load_env_file(args.env_file)
    base_url = os.environ.get("TSEC_LLM_URL") or env_map.get("TSEC_LLM_URL") or ""
    api_key = os.environ.get("TSEC_LLM_KEY") or env_map.get("TSEC_LLM_KEY") or ""
    model = os.environ.get("TSEC_LLM_MODEL") or env_map.get("TSEC_LLM_MODEL") or "glm-5.3"

    picked = sample_requests(args.root, args.samples, args.min_rc, args.tool_filter)
    efforts = [e.strip() for e in args.efforts.split(",") if e.strip()]
    if args.dry_run:
        preview = []
        for s in picked:
            p, vtools = to_anthropic_payload(s["entry"], model, efforts[0], args.budget_tokens, args.max_tokens)
            preview.append(
                {
                    "sample_id": s["sample_id"],
                    "orig_rc": s["orig_rc"],
                    "msgs": len(p["messages"]),
                    "tools": len(vtools),
                    "has_system": "system" in p,
                    "budget_tokens": args.budget_tokens,
                }
            )
        print(json.dumps({"dry_run": True, "model": model, "samples": len(picked), "efforts": efforts, "preview": preview[:5]}, indent=2))
        return 0

    if not base_url or not api_key:
        print("ERROR: TSEC_LLM_URL and TSEC_LLM_KEY required (set env or --env-file)", file=sys.stderr)
        return 2

    results: dict[str, list[dict[str, Any]]] = {e: [] for e in efforts}
    for s_idx, s in enumerate(picked, 1):
        for eff in efforts:
            payload, valid_tools = to_anthropic_payload(
                s["entry"], model, eff, args.budget_tokens, args.max_tokens
            )
            for rep in range(args.repeats):
                res = call_anthropic(base_url, api_key, payload, args.timeout)
                m = extract_metrics(res, valid_tools)
                m["sample_id"] = s["sample_id"]
                m["orig_rc"] = s["orig_rc"]
                m["msgs"] = len(payload["messages"])
                m["tools_count"] = len(valid_tools)
                results[eff].append(m)
                print(
                    f"[replay {s_idx}/{len(picked)} {s['sample_id']} eff={eff} rep={rep+1}] "
                    f"ok={m.get('ok')} rc={m.get('thinking_chars','-')} est={m.get('thinking_est_tokens','-')} "
                    f"tc={m.get('tool_calls','-')} mal={m.get('malformed_tool_calls','-')} "
                    f"cache={m.get('cache_read_tokens','-')}({m.get('cache_read_pct','-')}% ) t={m.get('elapsed_s','-')}s",
                    file=sys.stderr,
                    flush=True,
                )
                if args.delay_s > 0:
                    time.sleep(args.delay_s)

    summary: dict[str, Any] = {}
    for eff, rows in results.items():
        ok_rows = [r for r in rows if r.get("ok")]
        tot_tc = sum(r.get("tool_calls", 0) for r in ok_rows)
        tot_mal = sum(r.get("malformed_tool_calls", 0) for r in ok_rows)
        summary[eff] = {
            "total": len(rows),
            "ok": len(ok_rows),
            "thinking_chars_p50": int(statistics.median(r["thinking_chars"] for r in ok_rows)) if ok_rows else 0,
            "thinking_chars_mean": int(statistics.mean(r["thinking_chars"] for r in ok_rows)) if ok_rows else 0,
            "est_tokens_p50": int(statistics.median(r["thinking_est_tokens"] for r in ok_rows)) if ok_rows else 0,
            "elapsed_s_p50": round(statistics.median(r["elapsed_s"] for r in ok_rows), 2) if ok_rows else 0.0,
            "total_tool_calls": tot_tc,
            "malformed_tool_calls": tot_mal,
            "malformed_tool_rate": round(tot_mal / tot_tc, 4) if tot_tc else 0.0,
            "cache_read_p50": int(statistics.median(r["cache_read_tokens"] for r in ok_rows)) if ok_rows else 0,
            "cache_read_pct_p50": round(statistics.median(r["cache_read_pct"] for r in ok_rows), 1) if ok_rows else 0.0,
            "errors": [r.get("error") for r in rows if not r.get("ok")][:3],
        }

    # Paired per-sample comparison against the first effort (typically `high`).
    paired: dict[str, Any] = {}
    if len(efforts) >= 2:
        base_eff = efforts[0]
        base_by_id = {r["sample_id"]: r for r in results[base_eff] if r.get("ok")}
        for other in efforts[1:]:
            deltas_pct = []
            cache_deltas = []
            for r in results[other]:
                if not r.get("ok"):
                    continue
                b = base_by_id.get(r["sample_id"])
                if not b:
                    continue
                if b["thinking_chars"] > 0:
                    deltas_pct.append((r["thinking_chars"] - b["thinking_chars"]) / b["thinking_chars"] * 100.0)
                cache_deltas.append(r["cache_read_tokens"] - b["cache_read_tokens"])
            paired[f"{other}_vs_{base_eff}"] = {
                "pairs": len(deltas_pct),
                "thinking_chars_delta_pct_p50": round(statistics.median(deltas_pct), 1) if deltas_pct else None,
                "cache_read_delta_p50": int(statistics.median(cache_deltas)) if cache_deltas else None,
            }

    out_obj = {
        "model": model,
        "budget_tokens": args.budget_tokens,
        "summary": summary,
        "paired": paired,
        "details": results,
    }
    if args.out:
        os.makedirs(os.path.dirname(os.path.abspath(args.out)), exist_ok=True)
        with open(args.out, "w", encoding="utf-8") as f:
            json.dump(out_obj, f, ensure_ascii=False, indent=2)
    print(json.dumps({"summary": summary, "paired": paired}, ensure_ascii=False, indent=2))
    return 0


if __name__ == "__main__":
    sys.exit(main())
