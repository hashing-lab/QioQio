#!/usr/bin/env python3
"""Reject additions to desktop style literals and direct Button constructors."""
import argparse
import json
from pathlib import Path
import re

ROOT = Path(__file__).resolve().parents[1]
UI = ROOT / "crates/desktop/src/ui"
BASELINE = ROOT / "scripts/ui_component_baseline.json"
EXEMPT = {"controls.rs", "brand_icons.rs", "file_icons.rs"}
NOISE = re.compile(
    r'/\*.*?\*/|//[^\n]*|(?:b)?r(?P<h>#{0,10})".*?"(?P=h)|(?:b)?"(?:\\.|[^"\\])*"|(?:b)?\x27(?:\\.|[^\\\x27\n])\x27',
    re.S,
)
RULES = {
    "direct-button": re.compile(r"\bButton::new\s*\("),
    "literal-color": re.compile(r"\b(?:rgb|rgba|hsla)\s*\(\s*[-.\d]"),
    "literal-radius": re.compile(r"\.rounded(?:_[a-z]+)?\s*\(\s*(?:px\(\s*)?[-.\d]"),
}

def inventory(ui=UI):
    result = {}
    for path in sorted(ui.rglob("*.rs")):
        key = path.relative_to(ui).as_posix()
        if key in EXEMPT or path.name.endswith("tests.rs"):
            continue
        masked = NOISE.sub(lambda m: re.sub(r"[^\n]", " ", m.group()), path.read_text())
        counts = {rule: len(pattern.findall(masked)) for rule, pattern in RULES.items()}
        if any(counts.values()):
            result[key] = {rule: count for rule, count in counts.items() if count}
    return result

def violations(found, baseline):
    return [
        f"{path}: {rule} {count} > {baseline.get(path, {}).get(rule, 0)}; use shared controls/theme or document a reviewed exception"
        for path, counts in found.items() for rule, count in counts.items()
        if count > baseline.get(path, {}).get(rule, 0)
    ]

def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--write-baseline", action="store_true", help="reviewed exception update; not for CI")
    args = parser.parse_args()
    found = inventory()
    if args.write_baseline:
        BASELINE.write_text(json.dumps(found, indent=2, sort_keys=True) + "\n")
        return
    errors = violations(found, json.loads(BASELINE.read_text()))
    if errors:
        parser.exit(1, "\n".join(errors) + "\n")

if __name__ == "__main__":
    main()
