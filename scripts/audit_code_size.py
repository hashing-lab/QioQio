#!/usr/bin/env python3
"""Lightweight monorepo Rust source-size and inline-test audit script.

Advisory governance tool: reports file size tiers, production vs. inline-test
breakdown, standalone test suites, and crate summaries without acting as a
hard CI line-count gate.
"""

from __future__ import annotations

import argparse
import json
import re
import subprocess
import sys
from collections import defaultdict
from pathlib import Path

STATIC_OR_FIXTURE_SUFFIXES = (
    "crates/desktop/src/domain/presets.rs",
    "crates/desktop/src/i18n/en_us.rs",
    "crates/desktop/src/i18n/zh_cn.rs",
    "crates/desktop/src/ui/brand_icons.rs",
)


def classify_file(rel_path: Path) -> str:
    posix = rel_path.as_posix()
    parts = rel_path.parts
    if parts[0] == "vendor":
        return "vendor"
    if "fixtures" in parts or posix.endswith(STATIC_OR_FIXTURE_SUFFIXES):
        return "static_or_fixture"
    if (
        "tests" in parts
        or rel_path.name == "tests.rs"
        or rel_path.name.startswith("tests_")
        or rel_path.name.endswith("_test.rs")
        or rel_path.name.endswith("_tests.rs")
    ):
        return "standalone_test"
    if "examples" in parts:
        return "example"
    return "production"


def count_inline_tests(lines: list[str]) -> int:
    total = len(lines)
    inline_test_lines = 0
    i = 0
    while i < total:
        stripped = lines[i].strip()
        if stripped.startswith("#[cfg(test)]"):
            j = i + 1
            while j < total and (
                lines[j].strip().startswith("#[")
                or lines[j].strip() == ""
                or lines[j].strip().startswith("//")
            ):
                j += 1
            if j < total and re.match(
                r"^(pub(\([^)]*\))?\s+)?mod\s+\w+\s*;", lines[j].strip()
            ):
                i = j + 1
                continue
            depth = 0
            started = False
            k = i
            while k < total:
                cleaned = re.sub(r"//.*", "", lines[k])
                depth += cleaned.count("{") - cleaned.count("}")
                if "{" in cleaned:
                    started = True
                k += 1
                if started and depth <= 0:
                    break
                if not started and ";" in cleaned and k > j:
                    break
            inline_test_lines += k - i
            i = k
            continue
        i += 1
    return inline_test_lines


def crate_of(rel_path: Path) -> str:
    parts = rel_path.parts
    if len(parts) >= 2 and parts[0] == "crates":
        return f"crates/{parts[1]}"
    if len(parts) >= 3 and parts[0] == "gateway" and parts[1] == "crates":
        return f"gateway/crates/{parts[2]}"
    if len(parts) >= 2 and parts[0] == "vendor":
        return f"vendor/{parts[1]}"
    return parts[0]


def prod_tier(prod_lines: int) -> str:
    if prod_lines > 2000:
        return ">2000 (split plan)"
    if prod_lines > 1500:
        return "1500-2000 (high risk)"
    if prod_lines > 1000:
        return "1000-1500 (split candidate)"
    if prod_lines > 800:
        return "800-1000 (review boundary)"
    if prod_lines > 500:
        return "500-800 (acceptable)"
    return "<=500 (recommended)"


def scan_repo(root: Path) -> dict:
    records = []
    crate_totals: dict[str, dict[str, int]] = defaultdict(
        lambda: {"files": 0, "total": 0, "prod": 0, "inline_test": 0, "standalone_test": 0}
    )

    for path in sorted(root.rglob("*.rs")):
        rel = path.relative_to(root)
        if any(part in ("target", ".git", ".qioqio-worktrees") for part in rel.parts):
            continue
        text = path.read_text(encoding="utf-8", errors="replace")
        lines = text.splitlines()
        total = len(lines)
        kind = classify_file(rel)
        inline_test = count_inline_tests(lines) if kind in ("production", "static_or_fixture") else 0
        prod = total - inline_test if kind in ("production", "static_or_fixture") else 0
        crate = crate_of(rel)

        records.append(
            {
                "path": rel.as_posix(),
                "crate": crate,
                "kind": kind,
                "total_lines": total,
                "prod_lines": prod,
                "inline_test_lines": inline_test,
                "inline_test_pct": round((inline_test / total * 100.0), 1) if total else 0.0,
            }
        )

        st = crate_totals[crate]
        st["files"] += 1
        st["total"] += total
        if kind == "standalone_test":
            st["standalone_test"] += total
        else:
            st["prod"] += prod
            st["inline_test"] += inline_test

    non_vendor_prod = [r for r in records if r["kind"] == "production"]
    inline_heavy = [
        r for r in non_vendor_prod if r["inline_test_lines"] >= 100
    ]
    prod_over_800 = [r for r in non_vendor_prod if r["prod_lines"] > 800]
    standalone_over_1000 = [
        r
        for r in records
        if r["kind"] == "standalone_test" and not r["path"].startswith("vendor/") and r["total_lines"] > 1000
    ]

    summary = {
        "total_rs_files": len(records),
        "total_lines": sum(r["total_lines"] for r in records),
        "non_vendor_prod_lines": sum(r["prod_lines"] for r in non_vendor_prod),
        "non_vendor_inline_test_lines": sum(r["inline_test_lines"] for r in non_vendor_prod),
        "non_vendor_standalone_test_lines": sum(
            r["total_lines"]
            for r in records
            if r["kind"] == "standalone_test" and not r["path"].startswith("vendor/")
        ),
        "static_or_fixture_lines": sum(
            r["total_lines"] for r in records if r["kind"] == "static_or_fixture"
        ),
        "vendor_lines": sum(r["total_lines"] for r in records if r["kind"] == "vendor"),
        "prod_over_800_count": len(prod_over_800),
        "prod_over_1000_count": sum(1 for r in non_vendor_prod if r["prod_lines"] > 1000),
        "prod_over_2000_count": sum(1 for r in non_vendor_prod if r["prod_lines"] > 2000),
        "inline_test_ge_100_count": len(inline_heavy),
        "inline_test_ge_200_count": sum(1 for r in inline_heavy if r["inline_test_lines"] >= 200),
        "standalone_test_over_1000_count": len(standalone_over_1000),
    }

    return {
        "summary": summary,
        "crates": dict(sorted(crate_totals.items())),
        "prod_over_800": sorted(prod_over_800, key=lambda r: -r["prod_lines"]),
        "inline_test_ge_100": sorted(inline_heavy, key=lambda r: -r["inline_test_lines"]),
        "standalone_over_1000": sorted(standalone_over_1000, key=lambda r: -r["total_lines"]),
        "files": records,
    }


def print_report(data: dict) -> None:
    s = data["summary"]
    print("=== QioQio Monorepo Source-Size & Test Audit (Advisory) ===")
    print(f"Total .rs files                  : {s['total_rs_files']}")
    print(f"Total physical lines             : {s['total_lines']}")
    print(f"  Non-vendor production lines    : {s['non_vendor_prod_lines']}")
    print(f"  Non-vendor inline test lines   : {s['non_vendor_inline_test_lines']}")
    print(f"  Non-vendor standalone tests    : {s['non_vendor_standalone_test_lines']}")
    print(f"  Static/fixture/i18n data       : {s['static_or_fixture_lines']}")
    print(f"  Vendor upstream lines          : {s['vendor_lines']}")
    print(
        f"Risk counts: >800 prod={s['prod_over_800_count']}, "
        f">1000 prod={s['prod_over_1000_count']}, "
        f">2000 prod={s['prod_over_2000_count']}, "
        f"inline>=100={s['inline_test_ge_100_count']}, "
        f"inline>=200={s['inline_test_ge_200_count']}, "
        f"standalone>1000={s['standalone_test_over_1000_count']}"
    )

    print("\n--- Production Files > 800 Lines (excluding vendor & static/fixtures) ---")
    for r in data["prod_over_800"]:
        print(
            f"  {r['prod_lines']:5d} prod | {r['inline_test_lines']:4d} inline | "
            f"{r['total_lines']:5d} total | {prod_tier(r['prod_lines']):28s} | {r['path']}"
        )

    print("\n--- Files with Inline #[cfg(test)] >= 100 Lines ---")
    for r in data["inline_test_ge_100"]:
        print(
            f"  {r['inline_test_lines']:4d} inline ({r['inline_test_pct']:4.1f}%) | "
            f"{r['prod_lines']:5d} prod | {r['path']}"
        )

    print("\n--- Standalone Test Files > 1000 Lines ---")
    for r in data["standalone_over_1000"]:
        print(f"  {r['total_lines']:5d} lines | {r['path']}")


def find_long_functions(lines: list[str], threshold: int = 150) -> list[tuple[str, int, int]]:
    """Return `(fn_name, start_line, line_count)` for Rust functions exceeding `threshold` lines."""
    fn_re = re.compile(r"^\s*(?:pub(?:\([^)]*\))?\s+)?(?:async\s+)?(?:unsafe\s+)?fn\s+([A-Za-z_]\w*)\b")
    results: list[tuple[str, int, int]] = []
    i = 0
    total = len(lines)
    while i < total:
        m = fn_re.match(lines[i])
        if not m:
            i += 1
            continue
        name = m.group(1)
        start = i + 1
        depth = 0
        started = False
        k = i
        while k < total:
            cleaned = re.sub(r"//.*", "", lines[k])
            depth += cleaned.count("{") - cleaned.count("}")
            if "{" in cleaned:
                started = True
            k += 1
            if started and depth <= 0:
                break
            if not started and ";" in cleaned and k > i:
                break
        span = k - i
        if started and span > threshold:
            results.append((name, start, span))
        i = max(k, i + 1)
    return results


def changed_line_ranges(root: Path, base_ref: str, staged: bool = False) -> dict[str, list[tuple[int, int]]]:
    """Return `{posix_path: [(start, end), ...]}` of added/modified line spans against `base_ref`."""
    cmd = ["git", "-C", str(root), "diff", "-U0"]
    if staged:
        cmd.append("--cached")
    cmd.append(base_ref)
    proc = subprocess.run(
        cmd,
        capture_output=True,
        text=True,
        check=False,
    )
    if proc.returncode != 0:
        return {}
    ranges: dict[str, list[tuple[int, int]]] = defaultdict(list)
    cur_path: str | None = None
    hunk_re = re.compile(r"^@@ -\d+(?:,\d+)? \+(\d+)(?:,(\d+))? @@")
    for line in proc.stdout.splitlines():
        if line.startswith("+++ b/"):
            cur_path = line[6:]
        elif cur_path and line.startswith("@@ "):
            m = hunk_re.match(line)
            if not m:
                continue
            start = int(m.group(1))
            count = int(m.group(2)) if m.group(2) is not None else 1
            if count > 0:
                ranges[cur_path].append((start, start + count - 1))
    return ranges


def overlaps_any(start: int, end: int, spans: list[tuple[int, int]]) -> bool:
    return any(s <= end and e >= start for s, e in spans)


def audit_diff(root: Path, base_ref: str | None, staged: bool = False) -> tuple[list[str], dict]:
    """Audit changed `.rs` files for patchwork smells: bloating >1000-line files, touched >150-line fns, multi-crate mixing."""
    ref = base_ref or "HEAD"
    cmd = ["git", "-C", str(root), "diff", "--numstat"]
    if staged:
        cmd.append("--cached")
    cmd.append(ref)
    proc = subprocess.run(
        cmd,
        capture_output=True,
        text=True,
        check=False,
    )
    if proc.returncode != 0:
        return [f"git diff failed: {proc.stderr.strip()}"], {"smells": [], "changed_rs": []}

    diff_ranges = changed_line_ranges(root, ref, staged=staged)
    changed_rs: list[dict] = []
    smells: list[str] = []
    touched_prod_crates: set[str] = set()
    for raw in proc.stdout.splitlines():
        parts = raw.split("\t")
        if len(parts) != 3:
            continue
        added_s, deleted_s, path_s = parts
        if not path_s.endswith(".rs") or added_s == "-" or deleted_s == "-":
            continue
        rel = Path(path_s)
        full = root / rel
        if not full.is_file():
            continue
        added, deleted = int(added_s), int(deleted_s)
        net = added - deleted
        kind = classify_file(rel)
        text = full.read_text(encoding="utf-8", errors="replace")
        lines = text.splitlines()
        inline_test = count_inline_tests(lines) if kind in ("production", "static_or_fixture") else 0
        prod = len(lines) - inline_test if kind in ("production", "static_or_fixture") else 0
        crate = crate_of(rel)
        entry = {
            "path": rel.as_posix(),
            "crate": crate,
            "kind": kind,
            "added": added,
            "deleted": deleted,
            "net": net,
            "prod_lines": prod,
        }
        changed_rs.append(entry)
        if kind != "production":
            continue
        if crate.startswith("crates/"):
            touched_prod_crates.add(crate)
        if prod > 1000 and net >= 60:
            smells.append(
                f"[PATCH-SMELL] {rel.as_posix()} grew by +{net} net lines to {prod} prod lines (>1000): "
                "extract a cohesive SSOT helper/submodule instead of appending patches."
            )
        file_spans = diff_ranges.get(rel.as_posix(), [])
        for fn_name, start_line, span in find_long_functions(lines[:prod], threshold=150):
            if overlaps_any(start_line, start_line + span - 1, file_spans):
                smells.append(
                    f"[LONG-FN] {rel.as_posix()}:{start_line} `fn {fn_name}` spans {span} lines (>150): "
                    "decompose orthogonal responsibilities."
                )

    if len(touched_prod_crates) >= 3:
        smells.append(
            f"[SCOPE-MIX] Diff modifies production code across {len(touched_prod_crates)} crates "
            f"({', '.join(sorted(touched_prod_crates))}): keep unrelated fixes in separate commits."
        )
    return smells, {"changed_rs": changed_rs, "smells": smells}


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--root", type=Path, default=Path(__file__).resolve().parent.parent)
    parser.add_argument("--json", action="store_true", help="Emit full JSON report")
    parser.add_argument(
        "--diff",
        nargs="?",
        const="HEAD",
        default=None,
        metavar="BASE_REF",
        help="Check changed .rs files against BASE_REF (default: HEAD) for patchwork smells",
    )
    parser.add_argument(
        "--staged",
        action="store_true",
        help="With --diff, inspect only staged (--cached) changes",
    )
    parser.add_argument(
        "--strict",
        action="store_true",
        help="Exit non-zero when --diff reports any patchwork smells",
    )
    args = parser.parse_args()

    if args.diff is not None:
        base_ref = None if args.diff == "HEAD" else args.diff
        smells, report = audit_diff(args.root, base_ref, staged=args.staged)
        if args.json:
            json.dump(report, sys.stdout, indent=2)
            sys.stdout.write("\n")
        else:
            print(f"=== QioQio Diff Anti-Patch Audit (base={args.diff}) ===")
            print(f"Changed .rs files: {len(report['changed_rs'])}")
            if not smells:
                print("No patchwork smells detected.")
            else:
                for item in smells:
                    print(f"  {item}")
        return 1 if (args.strict and smells) else 0

    data = scan_repo(args.root)
    if args.json:
        json.dump(data, sys.stdout, indent=2)
        sys.stdout.write("\n")
    else:
        print_report(data)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
