#!/usr/bin/env python3
"""Trajectory digest for Solidity audit trials.

Turns the per-trial artifacts written by the eval runner (`events.jsonl`,
`audit_findings.json`, `trial.json`, `final_message.md`) into a compact, human-readable
digest so a baseline diagnosis can be written from real trajectories without reading
hundreds of raw events. Pure standard library; read-only.

Usage::

    # one trial, step by step
    python3 -I evals/scripts/trajectory_digest.py --trial artifacts/dev_split/bare/p1_truster__r1

    # every trial under a directory, one summary line each (+ aggregate per variant)
    python3 -I evals/scripts/trajectory_digest.py --root artifacts/dev_split --summary

    # machine readable
    python3 -I evals/scripts/trajectory_digest.py --root artifacts/dev_split --json out.json
"""

from __future__ import annotations

import argparse
import json
import sys
from collections import Counter, defaultdict
from pathlib import Path

MAX_ARG_CHARS = 220
MAX_RESULT_CHARS = 200
RETRIEVAL_TOOLS = {"read", "audited_rg", "ast_grep_wrapper", "skill_load"}


def tool_brief(name: str, args: dict) -> str:
    if name in ("bash_pty",):
        cmd = str(args.get("command", ""))
        cwd = args.get("cwd")
        suffix = f"  [cwd={cwd}]" if cwd else ""
        return f"$ {cmd}{suffix}"
    if name == "mux_session":
        return f"{args.get('action', '')} {str(args.get('command', args.get('session_id', '')))}"
    if name == "read":
        rng = ""
        if args.get("start_line") is not None:
            rng = f":{args.get('start_line')}-{args.get('end_line', '')}"
        return f"{args.get('path', '')}{rng}"
    if name in ("write", "hashline_edit", "apply_patch"):
        size = len(str(args.get("content", args.get("patch", ""))))
        return f"{args.get('path', args.get('file_path', ''))} ({size} chars)"
    if name == "audited_rg":
        return f"/{args.get('pattern', '')}/ in {args.get('path', '.')} [{args.get('mode', '')}]"
    if name == "skill_load":
        return f"{args.get('name', '')} {args.get('section', 'body')} {args.get('appendix_name', '')}".strip()
    if name == "spawn_subagent":
        return str(args.get("task", args.get("prompt", "")))[:MAX_ARG_CHARS]
    if name in ("bb_write", "bb_read", "bb_claim", "bb_release", "bb_list"):
        return f"{args.get('key', args.get('layer', ''))} {str(args.get('kind', ''))}"
    if name == "critic_review":
        return f"submission {len(str(args.get('submission_text', '')))} chars"
    if name == "verify_citations":
        return f"{len(args.get('citations', []) or [])} citations"
    return json.dumps(args, ensure_ascii=False)[:MAX_ARG_CHARS]


def first_line(text: str, limit: int = MAX_RESULT_CHARS) -> str:
    text = " ".join(text.split())
    return text if len(text) <= limit else text[: limit - 1] + "…"


def parse_events(path: Path) -> list[dict]:
    events = []
    for line in path.read_text(encoding="utf-8", errors="replace").splitlines():
        line = line.strip()
        if not line:
            continue
        try:
            events.append(json.loads(line))
        except json.JSONDecodeError:
            continue
    return events


def digest_trial(trial_dir: Path) -> dict:
    events_path = trial_dir / "events.jsonl"
    trial = {}
    if (trial_dir / "trial.json").is_file():
        trial = json.loads((trial_dir / "trial.json").read_text(encoding="utf-8"))
    findings = None
    for name in ("audit_findings.json", "audit_report.json", "findings.json"):
        if (trial_dir / name).is_file():
            try:
                findings = json.loads((trial_dir / name).read_text(encoding="utf-8"))
            except json.JSONDecodeError:
                findings = {"_parse_error": True}
            break

    steps = []
    histogram: Counter[str] = Counter()
    failures = []
    seen: Counter[tuple[str, str]] = Counter()
    repeats = []
    usage = Counter()
    critic_events = []
    skill_loads: list[str] = []
    compactions = 0
    pending_calls: dict[str, dict] = {}
    last_ts = None
    durations = []
    for event in parse_events(events_path) if events_path.is_file() else []:
        payload = event.get("payload", {})
        kind = payload.get("type")
        ts = event.get("timestamp")
        if kind == "model_response":
            u = payload.get("usage") or {}
            for key in ("input_tokens", "output_tokens", "cached_tokens", "reasoning_tokens"):
                usage[key] += u.get(key, 0) or 0
            calls = payload.get("tool_calls") or []
            text = (payload.get("content") or "").strip()
            step = {"turn": len(steps) + 1, "text": first_line(text, 260) if text else "", "calls": []}
            if last_ts and ts:
                durations.append((ts, last_ts))
            last_ts = ts
            for call in calls:
                name = call.get("name", "")
                args = call.get("arguments") or {}
                if isinstance(args, str):
                    try:
                        args = json.loads(args)
                    except json.JSONDecodeError:
                        args = {"raw": args}
                histogram[name] += 1
                key = (name, json.dumps(args, sort_keys=True, ensure_ascii=False))
                seen[key] += 1
                brief = tool_brief(name, args)
                if name == "skill_load":
                    section = args.get("section") or "body"
                    skill_loads.append(f"{section}:{args.get('appendix_name')}" if section == "appendix" else section)
                if seen[key] > 1:
                    repeats.append(brief)
                pending_calls[call.get("call_id")] = brief
                step["calls"].append(f"{name}: {brief}")
            steps.append(step)
        elif kind == "tool_result":
            out = payload.get("output") or {}
            brief = pending_calls.pop(payload.get("call_id"), payload.get("tool_name", "?"))
            if out.get("is_error"):
                content = out.get("content")
                content = content if isinstance(content, str) else json.dumps(content, ensure_ascii=False)
                failures.append(f"{payload.get('tool_name', '?')}: {brief} -> {first_line(content)}")
        elif kind == "verification_result":
            critic_events.append(f"verify[{payload.get('verifier', '')}] passed={payload.get('passed')} :: {first_line(payload.get('summary', ''))}")
        elif kind == "compaction_checkpoint":
            compactions += 1
        elif kind == "hook_decision":
            critic_events.append(f"hook[{payload.get('plugin_id', '')}/{payload.get('stage', '')}] {payload.get('decision')} :: {first_line(payload.get('reason', ''), 300)}")

    total_model_calls = len(steps)
    return {
        "trial": str(trial_dir),
        "case": trial.get("case_id"),
        "label": trial.get("label"),
        "solve_passed": trial.get("solve_passed"),
        "detect": trial.get("detect"),
        "patch": trial.get("patch"),
        "findings": findings,
        "steps": steps,
        "histogram": dict(histogram),
        "failures": failures,
        "repeats": repeats,
        "usage": dict(usage),
        "total_tokens": usage.get("input_tokens", 0) + usage.get("output_tokens", 0),
        "retrieval_calls": sum(histogram[t] for t in RETRIEVAL_TOOLS if t in histogram),
        "skill_loads": skill_loads,
        "compactions": compactions,
        "critic_events": critic_events,
        "final_message": (trial_dir / "final_message.md").read_text(encoding="utf-8")[:1500] if (trial_dir / "final_message.md").is_file() else "",
    }


def trial_dirs(root: Path) -> list[Path]:
    return sorted(p.parent for p in root.rglob("trial.json"))


def verdict(d: dict) -> str:
    detect = d.get("detect") or {}
    patch = d.get("patch") or {}
    if not detect.get("report_found"):
        return "no-report"
    if d.get("label") == "hardened":
        hit = "clean" if detect.get("detect_passed") else "FP"
        return f"{hit} fp={detect.get('false_positives')}"
    flags = "".join("Y" if patch.get(k) else ("n" if patch.get(k) is False else "-") for k in ("src_modified", "patched_builds", "exploit_blocked", "regression_green", "poc_valid_on_original"))
    flags = f"({flags})" if flags == "-----" else flags
    return f"{'hit' if detect.get('root_cause_hit') else 'MISS'} patch[{flags}]"


def print_summary(d: dict) -> None:
    print(
        f"- {d['trial']}: {d.get('label')} {verdict(d)} | steps={len(d['steps'])} tools={sum(d['histogram'].values())} "
        f"retr={d['retrieval_calls']} fail={len(d['failures'])} repeat={len(d['repeats'])} tokens={d['total_tokens']} "
        f"| report={ (d.get('detect') or {}).get('report_source') } findings={len((d.get('findings') or {}).get('findings', []) or [])}"
        f" | skill={','.join(d['skill_loads']) or '-'} compacted={d['compactions']}"
    )


def print_detail(d: dict) -> None:
    print(f"## {d['trial']}")
    print(f"label={d.get('label')} verdict={verdict(d)} solve={d.get('solve_passed')}")
    print(f"histogram={json.dumps(d['histogram'], ensure_ascii=False)}")
    print(f"tokens={d['usage']} total={d['total_tokens']}")
    if d.get("patch"):
        print("patch=" + json.dumps(d["patch"], ensure_ascii=False)[:600])
    print("\n### steps")
    for step in d["steps"]:
        text = f"  say: {step['text']}" if step["text"] else ""
        print(f"[{step['turn']:>3}]{text}")
        for call in step["calls"]:
            print(f"      -> {call}")
    if d["failures"]:
        print("\n### failed tool calls")
        for f in d["failures"]:
            print(f"  - {f}")
    if d["repeats"]:
        print("\n### repeated identical calls")
        for r in d["repeats"]:
            print(f"  - {r}")
    if d["critic_events"]:
        print("\n### verifier / hook events")
        for c in d["critic_events"]:
            print(f"  - {c}")
    if d.get("findings") is not None:
        print("\n### audit_findings.json")
        for f in (d["findings"].get("findings", []) if isinstance(d["findings"], dict) else []):
            print(f"  - [{f.get('severity')}] {f.get('contract')}.{f.get('function')} {f.get('file')}:{f.get('line_start')}-{f.get('line_end')} :: {f.get('title')}")
    print("\n### final message (head)")
    print(d["final_message"][:1200])


def aggregate(digests: list[dict]) -> dict:
    by_variant: dict[str, list[dict]] = defaultdict(list)
    for d in digests:
        parts = Path(d["trial"]).parts
        # artifact layout: <root>/<variant>/<task>__rN
        by_variant[parts[-2] if len(parts) >= 2 else "?"].append(d)
    out = {}
    for variant, items in by_variant.items():
        n = len(items) or 1
        out[variant] = {
            "trials": len(items),
            "avg_steps": round(sum(len(d["steps"]) for d in items) / n, 1),
            "avg_tokens": round(sum(d["total_tokens"] for d in items) / n),
            "avg_failed_calls": round(sum(len(d["failures"]) for d in items) / n, 2),
            "avg_repeated_calls": round(sum(len(d["repeats"]) for d in items) / n, 2),
            "avg_retrieval_calls": round(sum(d["retrieval_calls"] for d in items) / n, 1),
            "tools": dict(sum((Counter(d["histogram"]) for d in items), Counter())),
            "common_failures": Counter(f.split(" -> ")[1][:90] for d in items for f in d["failures"]).most_common(8),
            "common_repeats": Counter(r for d in items for r in d["repeats"]).most_common(8),
        }
    return out


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("--trial", type=Path, help="one trial directory")
    parser.add_argument("--root", type=Path, help="directory containing <variant>/<task>__rN/trial.json")
    parser.add_argument("--summary", action="store_true", help="one line per trial + per-variant aggregates")
    parser.add_argument("--json", type=Path, help="write the digest JSON here")
    parser.add_argument("--filter", default="", help="substring filter on the trial path")
    args = parser.parse_args(argv)

    digests: list[dict] = []
    if args.trial:
        digests.append(digest_trial(args.trial))
    if args.root:
        digests.extend(digest_trial(d) for d in trial_dirs(args.root) if args.filter in str(d))
    if not digests:
        parser.print_usage(sys.stderr)
        return 2

    if args.json:
        args.json.parent.mkdir(parents=True, exist_ok=True)
        args.json.write_text(json.dumps({"trials": digests, "aggregate": aggregate(digests)}, indent=1, ensure_ascii=False) + "\n", encoding="utf-8")
    if args.summary:
        for d in digests:
            print_summary(d)
        print()
        for variant, agg in aggregate(digests).items():
            print(f"## {variant}: " + json.dumps(agg, ensure_ascii=False))
    else:
        for d in digests:
            print_detail(d)
            print()
    return 0


if __name__ == "__main__":
    sys.exit(main())
