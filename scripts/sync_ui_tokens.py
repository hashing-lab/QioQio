#!/usr/bin/env python3
"""Project the checked-in Signature colors into standalone browser surfaces."""
import argparse
from pathlib import Path
import re

ROOT = Path(__file__).resolve().parents[1]
THEME = ROOT / "crates/desktop/src/theme/palette.rs"
ROLES = {
    "canvas": "bg_canvas", "surface": "bg_surface", "raised": "bg_surface_elevated",
    "sunken": "bg_message_user", "hover": "bg_row_hover", "selection": "bg_row_active",
    "text": "text_primary", "secondary": "text_secondary", "muted": "text_muted",
    "line": "border", "focus": "border_focus", "accent": "accent", "on-accent": "on_accent",
    "success": "success", "warning": "warning", "warning-soft": "warning_soft",
    "danger": "danger", "danger-soft": "danger_soft",
}
TARGETS = [
    ("crates/daemon/assets/web_pwa/index.html", ":root", 4),
    ("gateway/extension/popup.css", ":root", 0),
    ("gateway/extension/content.js", ":host", 6),
    ("crates/plugins/src/m04_state_blackboard/dag_html.rs", ":root", 2),
    ("clients/apps/web/src/styles/tokens.css", ":root", 0),
]
START = "/* BEGIN QIOQIO SHARED TOKENS */"
END = "/* END QIOQIO SHARED TOKENS */"

def tokens(source, theme):
    body = source.split(f"pub fn qioqio_{theme}() -> Self {{", 1)[1].split("\n    pub fn ", 1)[0]
    fields = dict(re.findall(r"(?m)^\s*(\w+): rgba?\(0x([0-9A-Fa-f]{6,8})\)\.into\(\),", body))
    return {name: "#" + fields[field].upper() for name, field in ROLES.items()}

def css(selector, indent, light, dark):
    lines = [START, selector + " {", "  color-scheme: light dark;"]
    lines += [f"  --qio-{name}: {value};" for name, value in light.items()]
    lines += ["}", "@media (prefers-color-scheme: dark) {", "  " + selector + " {"]
    lines += [f"    --qio-{name}: {value};" for name, value in dark.items()]
    lines += ["  }", "}", END]
    return "\n".join(" " * indent + line for line in lines)

def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--check", action="store_true")
    args = parser.parse_args()
    source = THEME.read_text()
    light, dark = (tokens(source, theme) for theme in ("cream", "midnight"))
    changed = []
    for name, selector, width in TARGETS:
        file = ROOT / name
        previous = file.read_text()
        block = css(selector, width, light, dark)
        if name.endswith(".rs"):
            # The exported self-contained HTML sits inside Rust format!.
            block = block.replace("{", "{{").replace("}", "}}")
        updated, count = re.subn(rf"(?ms)^[ \t]*{re.escape(START)}.*?{re.escape(END)}", lambda _: block, previous)
        if count != 1:
            parser.error(f"{name}: expected exactly one generated token block")
        if updated != previous:
            changed.append(name)
            if not args.check:
                file.write_text(updated)
    if args.check and changed:
        parser.exit(1, "Run python3 scripts/sync_ui_tokens.py to refresh: " + ", ".join(changed) + "\n")

if __name__ == "__main__":
    main()
