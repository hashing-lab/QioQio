#!/usr/bin/env python3
"""Project the checked-in Signature colors into standalone browser surfaces."""
import argparse
from pathlib import Path
import re

ROOT = Path(__file__).resolve().parents[1]
THEME = ROOT / "crates/desktop/src/theme/palette.rs"
ROLES = {
    "canvas": "bg_canvas", "sidebar": "bg_sidebar", "surface": "bg_surface",
    "raised": "bg_surface_elevated", "sunken": "bg_message_user",
    "hover": "bg_row_hover", "selection": "bg_row_active",
    "code-inline": "bg_code_inline",
    "text": "text_primary", "secondary": "text_secondary", "muted": "text_muted",
    "line": "border", "line-subtle": "border_subtle", "focus": "border_focus",
    "accent": "accent", "on-accent": "on_accent", "accent-soft": "accent_soft",
    "success": "success", "success-soft": "success_soft",
    "warning": "warning", "warning-soft": "warning_soft",
    "danger": "danger", "danger-soft": "danger_soft",
    "diff-add-bg": "diff_add_bg", "diff-add-fg": "diff_add_fg",
    "diff-del-bg": "diff_del_bg", "diff-del-fg": "diff_del_fg",
}
TARGETS = [
    ("crates/daemon/assets/web_pwa/index.html", ":root", 4),
    ("gateway/extension/popup.css", ":root", 0),
    ("gateway/extension/content.js", ":host", 6),
    ("crates/plugins/src/m04_state_blackboard/dag_html.rs", ":root", 2),
    ("clients/apps/web/src/styles/tokens.css", ":root", 0),
]
WEB_THEMES_TARGET = "clients/apps/web/src/styles/tokens.css"
WEB_THEME_SPECS = [
    ("cream", "qioqio_cream", "light"),
    ("midnight", "qioqio_midnight", "dark"),
    ("light", "classic_light", "light"),
    ("night", "classic_night", "dark"),
]
START = "/* BEGIN QIOQIO SHARED TOKENS */"
END = "/* END QIOQIO SHARED TOKENS */"
WEB_THEMES_START = "/* BEGIN QIOQIO WEB THEMES */"
WEB_THEMES_END = "/* END QIOQIO WEB THEMES */"

def tokens_for_fn(source, fn_name):
    body = source.split(f"pub fn {fn_name}() -> Self {{", 1)[1].split("\n    pub fn ", 1)[0]
    fields = dict(re.findall(r"(?m)^\s*(\w+): rgba?\(0x([0-9A-Fa-f]{6,8})\)\.into\(\),", body))
    return {name: "#" + fields[field].upper() for name, field in ROLES.items()}

def tokens(source, theme):
    return tokens_for_fn(source, f"qioqio_{theme}")

def css(selector, indent, light, dark):
    lines = [START, selector + " {", "  color-scheme: light dark;"]
    lines += [f"  --qio-{name}: {value};" for name, value in light.items()]
    lines += ["}", "@media (prefers-color-scheme: dark) {", "  " + selector + " {"]
    lines += [f"    --qio-{name}: {value};" for name, value in dark.items()]
    lines += ["  }", "}", END]
    return "\n".join(" " * indent + line for line in lines)

def web_themes_css(source):
    lines = [WEB_THEMES_START]
    for slug, fn_name, scheme in WEB_THEME_SPECS:
        palette = tokens_for_fn(source, fn_name)
        lines.append(f':root[data-theme="{slug}"] {{')
        lines.append(f"  color-scheme: {scheme};")
        lines += [f"  --qio-{name}: {value};" for name, value in palette.items()]
        lines.append("}")
    lines.append(WEB_THEMES_END)
    return "\n".join(lines)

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
        if name == WEB_THEMES_TARGET and WEB_THEMES_START in updated:
            themes_block = web_themes_css(source)
            updated, tcount = re.subn(
                rf"(?ms)^[ \t]*{re.escape(WEB_THEMES_START)}.*?{re.escape(WEB_THEMES_END)}",
                lambda _: themes_block,
                updated,
            )
            if tcount != 1:
                parser.error(f"{name}: expected exactly one generated web themes block")
        if updated != previous:
            changed.append(name)
            if not args.check:
                file.write_text(updated)
    if args.check and changed:
        parser.exit(1, "Run python3 scripts/sync_ui_tokens.py to refresh: " + ", ".join(changed) + "\n")

if __name__ == "__main__":
    main()
