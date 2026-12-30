#!/usr/bin/env python3
"""Deterministic anti-AI-slop and typography audit for QioQio Desktop (crates/desktop/src/ui/).

Checks:
  Hard violations (always exit 1):
    - hardcoded-font-size : .text_{2xs,xs,sm,base,lg,xl,2xl,3xl}() or .text_size(px(...))
    - prohibited-xsmall   : .xsmall() calls in crates/desktop/src/ui/

  Anti-slop advisories (reported; exit 1 only with --strict):
    - raw-hex-color       : rgb(0x...) / rgba(0x...) outside exempt icon/code/control files
    - adhoc-box-shadow    : BoxShadow::new(...) outside controls.rs
    - pill-chrome-sprawl  : .rounded_full() combined with .border_1() on non-circular controls
    - ai-slop-copy        : generic AI marketing/apology UI phrases
    - danger-non-destruct : ControlTone::Danger paired with Cancel/Deny/Reject labels

Usage:
  python3 skills/qioqio-desktop-ui/scripts/audit_ui_slop.py
  python3 skills/qioqio-desktop-ui/scripts/audit_ui_slop.py --changed
  python3 skills/qioqio-desktop-ui/scripts/audit_ui_slop.py --strict --files crates/desktop/src/ui/...
"""

from __future__ import annotations

import argparse
import json
import re
import subprocess
import sys
from dataclasses import asdict, dataclass
from pathlib import Path
from typing import Iterable

REPO_ROOT = Path(__file__).resolve().parents[3]
DEFAULT_UI_ROOT = REPO_ROOT / "crates" / "desktop" / "src" / "ui"

# Files where calibrated hex colors are intentionally owned (brand/file icons, syntax, scrims).
HEX_EXEMPT_SUFFIXES = (
    "brand_icons.rs",
    "file_icons.rs",
    "qr_code.rs",
    "controls.rs",
    "attachment_preview.rs",
    "document_preview.rs",
    "settings/appearance.rs",
)
HEX_EXEMPT_PARTS = (
    "code_view",
    "diff_panel",
    "document_preview",
)

HARD_FONT_RE = re.compile(
    r"\.text_(?:2?xs|sm|base|lg|xl|2xl|3xl)\(\)|\.text_size\(\s*px\("
)
XSMALL_RE = re.compile(r"\.xsmall\(\)")
RAW_HEX_RE = re.compile(r"\brgba?\(\s*0x(?!0{6,8}\b)[0-9A-Fa-f_]+\s*\)")
BOX_SHADOW_RE = re.compile(r"\bBoxShadow::new\(")
ROUNDED_FULL_BORDER_RE = re.compile(
    r"(?:\.rounded_full\(\).*\.border_1\(\)|\.border_1\(\).*\.rounded_full\(\))"
)
CIRCULAR_HINT_RE = re.compile(r"\.size(?:_|\()|\bsend_button\b|\bavatar\b|\bdot\b", re.IGNORECASE)
AI_SLOP_COPY_RE = re.compile(
    r'"[^"\n]*(?:'
    r"Are you sure\?|"
    r"\bOops!|"
    r"\bUnlock your\b|"
    r"\bSeamlessly\b|"
    r"\bSupercharge\b|"
    r"\bEffortlessly\b|"
    r"一键开启|全面赋能|无缝体验|哎呀"
    r')[^"\n]*"',
    re.IGNORECASE,
)
DANGER_NON_DESTRUCT_RE = re.compile(
    r"ControlTone::Danger[^\n]*(?:Cancel|Deny|Reject|取消|拒绝)|"
    r"(?:Cancel|Deny|Reject|取消|拒绝)[^\n]*ControlTone::Danger"
)
CFG_TEST_RE = re.compile(r"^\s*#\s*\[\s*cfg\s*\(\s*test\s*\)\s*\]")


@dataclass
class Finding:
    severity: str  # "error" | "advisory"
    rule: str
    path: str
    line: int
    snippet: str
    hint: str


def is_hex_exempt(rel_path: str) -> bool:
    if any(rel_path.endswith(suffix) for suffix in HEX_EXEMPT_SUFFIXES):
        return True
    parts = Path(rel_path).parts
    return any(part in HEX_EXEMPT_PARTS for part in parts)


def strip_line_comment(line: str) -> str:
    in_str = False
    escaped = False
    i = 0
    while i < len(line):
        ch = line[i]
        if escaped:
            escaped = False
            i += 1
            continue
        if ch == "\\" and in_str:
            escaped = True
            i += 1
            continue
        if ch == '"':
            in_str = not in_str
        elif not in_str and ch == "/" and i + 1 < len(line) and line[i + 1] == "/":
            return line[:i]
        i += 1
    return line


def iter_changed_ui_files() -> list[Path]:
    proc = subprocess.run(
        ["git", "status", "--porcelain", "--", "crates/desktop/src/ui"],
        cwd=REPO_ROOT,
        capture_output=True,
        text=True,
        check=False,
    )
    if proc.returncode != 0:
        return []
    files: list[Path] = []
    for raw in proc.stdout.splitlines():
        if len(raw) < 4:
            continue
        path_str = raw[3:].strip()
        if " -> " in path_str:
            path_str = path_str.split(" -> ", 1)[1].strip()
        p = (REPO_ROOT / path_str).resolve()
        if p.is_file() and p.suffix == ".rs" and not p.name.endswith("_tests.rs"):
            files.append(p)
    return sorted(set(files))


def iter_all_ui_files() -> list[Path]:
    if not DEFAULT_UI_ROOT.is_dir():
        return []
    return sorted(
        p
        for p in DEFAULT_UI_ROOT.rglob("*.rs")
        if not p.name.endswith("_tests.rs") and "tests" not in p.relative_to(DEFAULT_UI_ROOT).parts
    )


def scan_file(path: Path) -> list[Finding]:
    try:
        rel = str(path.resolve().relative_to(REPO_ROOT))
    except ValueError:
        rel = str(path)
    try:
        lines = path.read_text(encoding="utf-8").splitlines()
    except OSError:
        return []

    findings: list[Finding] = []
    hex_exempt = is_hex_exempt(rel)
    shadow_exempt = rel.endswith("crates/desktop/src/ui/controls.rs")

    for idx, raw_line in enumerate(lines, start=1):
        if CFG_TEST_RE.match(raw_line):
            break
        code = strip_line_comment(raw_line)
        if not code.strip():
            continue

        snippet = raw_line.strip()[:140]

        if HARD_FONT_RE.search(code):
            findings.append(
                Finding(
                    severity="error",
                    rule="hardcoded-font-size",
                    path=rel,
                    line=idx,
                    snippet=snippet,
                    hint="Use palette.fonts.* or palette.fs(...) instead of hardcoded font sizes.",
                )
            )

        if XSMALL_RE.search(code):
            findings.append(
                Finding(
                    severity="error",
                    rule="prohibited-xsmall",
                    path=rel,
                    line=idx,
                    snippet=snippet,
                    hint="Use ControlSize::Compact / palette.controls.compact_h instead of .xsmall().",
                )
            )

        if not hex_exempt and RAW_HEX_RE.search(code):
            findings.append(
                Finding(
                    severity="advisory",
                    rule="raw-hex-color",
                    path=rel,
                    line=idx,
                    snippet=snippet,
                    hint="Prefer DesktopPalette semantic color tokens over raw rgb()/rgba() hex literals.",
                )
            )

        if not shadow_exempt and BOX_SHADOW_RE.search(code):
            findings.append(
                Finding(
                    severity="advisory",
                    rule="adhoc-box-shadow",
                    path=rel,
                    line=idx,
                    snippet=snippet,
                    hint="Reuse controls::{style_floating_bubble, style_floating_panel, floating_bubble_shadow}.",
                )
            )

        if ROUNDED_FULL_BORDER_RE.search(code) and not CIRCULAR_HINT_RE.search(code):
            findings.append(
                Finding(
                    severity="advisory",
                    rule="pill-chrome-sprawl",
                    path=rel,
                    line=idx,
                    snippet=snippet,
                    hint="Verify this is not decorative status-chip/capsule sprawl; prefer status_label or plain actions.",
                )
            )

        if AI_SLOP_COPY_RE.search(code):
            findings.append(
                Finding(
                    severity="advisory",
                    rule="ai-slop-copy",
                    path=rel,
                    line=idx,
                    snippet=snippet,
                    hint="Replace generic/marketing AI copy with plain Action+Object or concrete factual phrasing.",
                )
            )

        if DANGER_NON_DESTRUCT_RE.search(code):
            findings.append(
                Finding(
                    severity="advisory",
                    rule="danger-non-destruct",
                    path=rel,
                    line=idx,
                    snippet=snippet,
                    hint="Reserve ControlTone::Danger strictly for irreversible/destructive confirms.",
                )
            )

    return findings


def resolve_targets(args: argparse.Namespace) -> list[Path]:
    if args.files:
        out: list[Path] = []
        for item in args.files:
            p = Path(item)
            if not p.is_absolute():
                p = REPO_ROOT / p
            if p.is_dir():
                out.extend(sorted(p.rglob("*.rs")))
            elif p.is_file():
                out.append(p)
        return sorted(set(out))
    if args.changed:
        return iter_changed_ui_files()
    return iter_all_ui_files()


def print_report(findings: Iterable[Finding], scanned_count: int, as_json: bool) -> tuple[int, int]:
    items = list(findings)
    errors = [f for f in items if f.severity == "error"]
    advisories = [f for f in items if f.severity == "advisory"]

    if as_json:
        print(
            json.dumps(
                {
                    "scanned_files": scanned_count,
                    "error_count": len(errors),
                    "advisory_count": len(advisories),
                    "findings": [asdict(f) for f in items],
                },
                ensure_ascii=False,
                indent=2,
            )
        )
        return len(errors), len(advisories)

    print(
        f"qioqio-desktop-ui audit: scanned {scanned_count} file(s) -> "
        f"{len(errors)} hard violation(s), {len(advisories)} advisory item(s)"
    )
    if errors:
        print("\n[HARD VIOLATIONS]")
        for f in errors:
            print(f"  {f.path}:{f.line} [{f.rule}] {f.snippet}")
            print(f"    -> {f.hint}")
    if advisories:
        by_rule: dict[str, int] = {}
        for f in advisories:
            by_rule[f.rule] = by_rule.get(f.rule, 0) + 1
        summary = ", ".join(f"{k}={v}" for k, v in sorted(by_rule.items()))
        print(f"\n[ANTI-SLOP ADVISORIES] ({summary})")
        for f in advisories[:40]:
            print(f"  {f.path}:{f.line} [{f.rule}] {f.snippet}")
        if len(advisories) > 40:
            print(f"  ... ({len(advisories) - 40} more advisory items; narrow with --changed or --files)")
    return len(errors), len(advisories)


def main() -> int:
    parser = argparse.ArgumentParser(description="Audit QioQio Desktop UI files for anti-slop & typography rules.")
    parser.add_argument("--changed", action="store_true", help="Scan only modified/untracked UI files from git status.")
    parser.add_argument("--files", nargs="+", help="Explicit file or directory paths to scan.")
    parser.add_argument("--strict", action="store_true", help="Exit non-zero on advisories as well as hard violations.")
    parser.add_argument("--json", action="store_true", help="Output findings as JSON.")
    args = parser.parse_args()

    targets = resolve_targets(args)
    all_findings: list[Finding] = []
    for target in targets:
        all_findings.extend(scan_file(target))

    err_count, adv_count = print_report(all_findings, len(targets), args.json)
    if err_count > 0:
        return 1
    if args.strict and adv_count > 0:
        return 2
    return 0


if __name__ == "__main__":
    sys.exit(main())
