#!/usr/bin/env python3
"""Print markdown tables for the scorecard from merged ablation reports (stdlib only)."""
import json
import sys
from pathlib import Path


def load(path):
    return json.loads(Path(path).read_text(encoding="utf-8"))


def verdict(row):
    hit, fps = row.get("root_cause_hit"), row.get("false_positives") or 0
    if row.get("label") == "hardened":
        if row.get("solve_passed"):
            return "clean"
        return "FP" if fps else "no-report"
    if not hit:
        return "MISS"
    if row.get("patch_valid"):
        return "SOLVED"
    return "hit"



def main(paths):
    reports = [load(p) for p in paths]
    ab = reports[0]["skill_ablation"]
    variants = ab["variants"]
    print("### headline\n")
    print("| Arm | Hits (of {}) | Clean (of {}) | Patch | PoC | High FP | Acc | Avg steps | Avg tokens | skill loads |".format(
        variants[0]["summary"]["vulnerable_cases"], variants[0]["summary"]["hardened_cases"]))
    print("|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|")
    for v in variants:
        s = v["summary"]
        loads = sum(t.get("skill_loads", 0) for t in v["tasks"])
        print(f"| `{v['id']}` | {s['detect_hits']} | {s['clean_reports']} | {s['valid_patches']} | {s['valid_pocs']} | {s['high_severity_false_positives']} | {round(100 * s['detect_accuracy'])} % | {s['avg_steps']:.1f} | {s['avg_tokens'] / 1000:.0f} k | {loads} |")
    print("\n### per trial\n")
    tasks = [t["task_id"] for t in variants[0]["tasks"]]
    order = sorted({(v["id"], t["task_id"]) for v in variants for t in v["tasks"]})
    by = {(v["id"], t["task_id"]): t for v in variants for t in v["tasks"]}
    print("| Case | " + " | ".join(f"`{v['id']}`" for v in variants) + " |")
    print("|---|" + "---|" * len(variants))
    for task in tasks:
        cells = []
        for v in variants:
            r = by.get((v["id"], task))
            if r is None:
                cells.append("—")
                continue
            extra = ""
            if r.get("label") == "vulnerable":
                extra = f", PoC {'✓' if r.get('poc_valid') else '✗'}"
            else:
                extra = f", fp={r.get('false_positives')}"
            cells.append(f"{verdict(r)}{extra} · {r['steps']} st · {r['tokens'] / 1000:.0f} k")
        print(f"| `{task}` | " + " | ".join(cells) + " |")
    g = ab.get("gepa") or {}
    print("\n### gepa\n")
    print("winner:", g.get("winner"), "| ranking:", g.get("ranking"), "| front:", g.get("front"))
    for p in g.get("pairwise") or []:
        print(" ", json.dumps(p, ensure_ascii=False)[:300])
    print("missing:", ab.get("missing"))


if __name__ == "__main__":
    main(sys.argv[1:])
