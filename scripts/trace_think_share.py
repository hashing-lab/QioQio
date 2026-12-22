#!/usr/bin/env python3
"""G0 Offline Baseline Telemetry Analyzer for llm_trace.jsonl files.

Computes per-challenge and per-round reasoning budget metrics without network calls:
- think_share: fraction of total LLM duration spent in long-thinking turns (>= soft chars or >= 30s)
  plus total reasoning_chars / output_tokens ratios
- p50 / p90 reasoning_chars and est_tokens (`ascii/4 + non_ascii`)
- msgs=1 cold-start reasoning_chars median
- cjk_ratio distribution across turns
- cache_read_tokens / input_tokens hit rate
- steps per 10 minutes
"""

from __future__ import annotations

import argparse
import glob
import json
import os
import statistics
import sys
from typing import Any


def estimate_tokens_and_cjk(text: str) -> tuple[int, float]:
    if not text:
        return 0, 0.0
    non_ascii = 0
    cjk = 0
    for ch in text:
        code = ord(ch)
        if code > 127:
            non_ascii += 1
            if 0x4E00 <= code <= 0x9FFF or 0x3400 <= code <= 0x4DBF or 0x3000 <= code <= 0x303F:
                cjk += 1
    ascii_chars = len(text) - non_ascii
    est_tokens = ascii_chars // 4 + non_ascii
    cjk_ratio = cjk / len(text)
    return est_tokens, cjk_ratio


def percentile(values: list[float], p: float) -> float:
    if not values:
        return 0.0
    s = sorted(values)
    idx = (len(s) - 1) * p
    lo = int(idx)
    hi = min(lo + 1, len(s) - 1)
    frac = idx - lo
    return s[lo] * (1.0 - frac) + s[hi] * frac


def analyze_trace(path: str, soft_chars: int, soft_secs: float) -> dict[str, Any]:
    reqs = 0
    tot_dur_s = 0.0
    long_dur_s = 0.0
    long_reqs = 0
    rc_chars_list: list[float] = []
    est_tok_list: list[float] = []
    cjk_list: list[float] = []
    cold_rc_list: list[float] = []
    tps_list: list[float] = []
    in_tok_total = 0
    cache_read_total = 0
    out_tok_total = 0
    disc_imprint_reqs = 0
    tool_call_turns = 0

    with open(path, "r", encoding="utf-8", errors="ignore") as f:
        for line in f:
            if not line.strip():
                continue
            try:
                o = json.loads(line)
            except Exception:
                continue
            reqs += 1
            dur_s = float(o.get("duration_ms") or o.get("elapsed_ms") or 0.0) / 1000.0
            tot_dur_s += dur_s

            req_obj = o.get("request") or {}
            msgs = o.get("messages") or req_obj.get("messages") or []
            resp = o.get("response") or {}
            rc = str(resp.get("reasoning_content") or resp.get("reasoning") or "")
            tcs = resp.get("tool_calls") or []
            if tcs:
                tool_call_turns += 1

            usage = o.get("usage") or resp.get("usage") or {}
            in_tok = int(usage.get("input_tokens") or usage.get("prompt_tokens") or 0)
            cache_r = int(
                usage.get("cache_read_tokens")
                or usage.get("cached_tokens")
                or usage.get("cache_read_input_tokens")
                or 0
            )
            out_tok = int(usage.get("output_tokens") or usage.get("completion_tokens") or 0)
            in_tok_total += in_tok
            cache_read_total += cache_r
            out_tok_total += out_tok

            est_tok, cjk_ratio = estimate_tokens_and_cjk(rc)
            rc_len = len(rc)
            rc_chars_list.append(float(rc_len))
            est_tok_list.append(float(est_tok))
            if rc_len > 0:
                cjk_list.append(cjk_ratio)
                if dur_s > 0.2:
                    tps_list.append(est_tok / dur_s)

            # Identify cold-start (first user turn: 1 message or 1 non-system message).
            non_sys = [m for m in msgs if isinstance(m, dict) and m.get("role") != "system"]
            if len(non_sys) <= 1:
                cold_rc_list.append(float(rc_len))

            if rc_len >= soft_chars or dur_s >= soft_secs:
                long_reqs += 1
                long_dur_s += dur_s

            if "Execution Discipline" in line or "STRICT EXECUTION DISCIPLINE" in line:
                disc_imprint_reqs += 1

    think_share = (long_dur_s / tot_dur_s) if tot_dur_s > 0 else 0.0
    cache_hit_ratio = (cache_read_total / in_tok_total) if in_tok_total > 0 else 0.0
    steps_per_10m = (reqs / (tot_dur_s / 600.0)) if tot_dur_s > 1.0 else 0.0

    rel = path
    if "challenges/" in path:
        rel = path.split("challenges/", 1)[1].replace("/session/llm_trace.jsonl", "")

    return {
        "slice": rel,
        "challenge": rel.split("/", 1)[0] if "/" in rel else rel,
        "reqs": reqs,
        "tool_turns": tool_call_turns,
        "tot_dur_s": round(tot_dur_s, 1),
        "long_reqs": long_reqs,
        "think_share_pct": round(think_share * 100.0, 1),
        "rc_p50": int(percentile(rc_chars_list, 0.50)),
        "rc_p90": int(percentile(rc_chars_list, 0.90)),
        "rc_max": int(max(rc_chars_list) if rc_chars_list else 0),
        "est_tok_p50": int(percentile(est_tok_list, 0.50)),
        "est_tok_p90": int(percentile(est_tok_list, 0.90)),
        "cold_rc_p50": int(percentile(cold_rc_list, 0.50)),
        "cold_rc_max": int(max(cold_rc_list) if cold_rc_list else 0),
        "cjk_p50": round(percentile(cjk_list, 0.50), 3),
        "cjk_p90": round(percentile(cjk_list, 0.90), 3),
        "tps_p50": round(percentile(tps_list, 0.50), 1),
        "cache_read_pct": round(cache_hit_ratio * 100.0, 1),
        "steps_per_10m": round(steps_per_10m, 1),
        "disc_imprint_reqs": disc_imprint_reqs,
        "out_tok_total": out_tok_total,
    }


def render_markdown(rows: list[dict[str, Any]]) -> str:
    if not rows:
        return "No llm_trace.jsonl files found."
    lines = [
        "| Slice | Reqs | Dur(s) | ThinkShare | RC p50/p90/max | EstTok p50/p90 | Cold(msgs=1) p50/max | CJK p50 | CacheRead% | Steps/10m | DiscImprint |",
        "| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |",
    ]
    for r in rows:
        lines.append(
            f"| `{r['slice']}` | {r['reqs']} | {r['tot_dur_s']:.0f} | **{r['think_share_pct']:.1f}%** "
            f"| {r['rc_p50']}/{r['rc_p90']}/{r['rc_max']} | {r['est_tok_p50']}/{r['est_tok_p90']} "
            f"| {r['cold_rc_p50']}/{r['cold_rc_max']} | {r['cjk_p50']:.2f} "
            f"| {r['cache_read_pct']:.1f}% | {r['steps_per_10m']:.1f} | {r['disc_imprint_reqs']} |"
        )
    med_share = statistics.median(r["think_share_pct"] for r in rows)
    med_rc_p50 = statistics.median(r["rc_p50"] for r in rows)
    med_rc_p90 = statistics.median(r["rc_p90"] for r in rows)
    med_cold = statistics.median(r["cold_rc_p50"] for r in rows)
    med_cache = statistics.median(r["cache_read_pct"] for r in rows)
    med_steps = statistics.median(r["steps_per_10m"] for r in rows)
    lines.append("")
    lines.append(
        f"**G0 Medians ({len(rows)} traces)**: "
        f"`think_share={med_share:.1f}%`, `rc_p50={med_rc_p50:.0f}`, `rc_p90={med_rc_p90:.0f}`, "
        f"`cold_rc_p50={med_cold:.0f}`, `cache_read={med_cache:.1f}%`, `steps/10m={med_steps:.1f}`"
    )
    return "\n".join(lines)


def main() -> int:
    bench_root = os.environ.get(
        "QIOQIO_BENCH_DIR",
        os.path.join(os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__)))), "qioqio-bench"),
    )
    ap = argparse.ArgumentParser(description="G0 offline reasoning baseline analyzer")
    ap.add_argument(
        "--root",
        default=os.path.join(bench_root, ".tsec-data", "challenges"),
        help="Root directory containing <challenge>/round-*/session/llm_trace.jsonl",
    )
    ap.add_argument("--soft-chars", type=int, default=4000, help="Long-thinking char threshold")
    ap.add_argument("--soft-secs", type=float, default=30.0, help="Long-thinking duration threshold (s)")
    ap.add_argument("--json", action="store_true", dest="as_json", help="Emit JSON output")
    args = ap.parse_args()

    pattern = os.path.join(args.root, "*", "round-*", "session", "llm_trace.jsonl")
    paths = sorted(glob.glob(pattern))
    rows = [analyze_trace(p, args.soft_chars, args.soft_secs) for p in paths]
    if args.as_json:
        print(json.dumps({"count": len(rows), "rows": rows}, ensure_ascii=False, indent=2))
    else:
        print(render_markdown(rows))
    return 0


if __name__ == "__main__":
    sys.exit(main())
