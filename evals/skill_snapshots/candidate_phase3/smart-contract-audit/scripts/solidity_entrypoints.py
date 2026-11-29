#!/usr/bin/env python3
"""Static entry-point map for a Foundry project (stdlib only, executes nothing).

Prints who may call each external/public function under src/ and which risky
primitives its body uses, so the audit starts from the highest-yield entry points.

    python3 solidity_entrypoints.py [ROOT] [--max-lines N]

Triage aid, not proof. HOT = anyone can call it AND it moves tokens/ETH or does raw
calls/delegatecall. INTEGRITY[...] guards (nonReentrant, initializer) do not restrict
the caller. Never raises: unparsable files are reported and skipped.
"""
import argparse
import re
import sys
from pathlib import Path

TOKEN = re.compile(
    r"(?P<c>//[^\n]*|/\*(?:[^*]|\*(?!/))*\*/)"
    r"|(?P<s>(?:hex|unicode)?(?:\"(?:\\.|[^\"\\\n])*\"|'(?:\\.|[^'\\\n])*'))|(?P<o>.)",
    re.DOTALL,
)


def strip(src, keep_strings=False):
    """Blanks comments (and strings) while keeping every character position."""
    out = []
    for m in TOKEN.finditer(src):
        kind, text = m.lastgroup, m.group()
        if kind == "c":
            out.append("".join(ch if ch == "\n" else " " for ch in text))
        elif kind == "s" and not keep_strings:
            out.append('""')
        else:
            out.append(text)
    return "".join(out)


def close_brace(text, open_pos):
    depth = 0
    for i in range(open_pos, len(text)):
        if text[i] == "{":
            depth += 1
        elif text[i] == "}":
            depth -= 1
            if depth == 0:
                return i
    return len(text) - 1


def close_paren(text, open_pos):
    depth = 0
    for i in range(open_pos, len(text)):
        if text[i] == "(":
            depth += 1
        elif text[i] == ")":
            depth -= 1
            if depth == 0:
                return i
    return len(text) - 1


def squash(s, n=110):
    s = " ".join(s.split())
    return s if len(s) <= n else s[: n - 1] + "…"


INTEGRITY = {"nonreentrant", "nonreentrantview", "initializer", "reinitializer",
             "onlyinitializing", "onlyproxy", "notdelegated", "initializermodifier"}
ACCESS_PREFIX = ("only", "requires", "when", "auth", "has", "valid", "ensure", "check", "is")
RISK = {
    "delegatecall": re.compile(r"\bdelegatecall\b|\bDelegateCall\b"),
    "raw-call": re.compile(r"\.call\s*[({]|\.staticcall\s*\(|functionCall\w*\s*\(|\.send\s*\("),
    "eth-out": re.compile(r"\{\s*value\s*:|functionCallWithValue\s*\(|\.send\s*\("),
    "token-out": re.compile(r"\.transfer\s*\(|\.safeTransfer\s*\(|\.(?:withdraw|redeem|claim)\w*\s*\("),
    "token-pull": re.compile(r"\.transferFrom\s*\(|\.safeTransferFrom\s*\("),
    "unchecked": re.compile(r"\bunchecked\s*\{"),
    "assembly": re.compile(r"\bassembly\s*\{"),
    "tx.origin": re.compile(r"\btx\.origin\b"),
    "time/block": re.compile(r"block\.(?:timestamp|number|prevrandao|coinbase|basefee)\b"),
    "signature": re.compile(r"\becrecover\b|\bECDSA\b|\bSignatureChecker\b|\.recover\s*\("),
    "selfdestruct": re.compile(r"\bselfdestruct\b|\bsuicide\b"),
    "balance-invariant": re.compile(
        r"balanceOf\s*\(\s*address\s*\(\s*this\s*\)\s*\)\s*[=!<>]=?|address\s*\(\s*this\s*\)\.balance\s*[=!<>]=?"),
    "inline-sender-check": re.compile(r"msg\.sender\s*(?:!=|==)|(?:!=|==)\s*msg\.sender|\btx\.origin\b"),
}
MAP_WRITE = re.compile(r"\b([A-Za-z_]\w*)\s*\[[^\]\n]{0,80}\]\s*(?:=|\+=|-=)(?![=>])|\bdelete\s+([A-Za-z_]\w*)\s*\[")
VAR_WRITE = re.compile(r"\b([A-Za-z_]\w*)\s*(?:=|\+=|-=)(?![=>])")
LOCAL = re.compile(r"\b(?:uint\d*|int\d*|address|bool|bytes\d*|bytes32|[A-Z]\w*)\s+(?:memory|calldata|storage|public|private|internal)?\s*([A-Za-z_]\w*)\s*(?:=|;|,|\))")
CONTRACT = re.compile(r"\b(contract|interface|library|abstract\s+contract)\s+([A-Za-z_]\w*)([^{;]*)\{")
STAGE = {"external", "public", "internal", "private", "pure", "view", "payable", "virtual", "override", "returns"}
MOVES = {"delegatecall", "raw-call", "eth-out", "token-out", "selfdestruct"}


def remappings(root):
    """(prefix, target) pairs from remappings.txt and foundry.toml, longest prefix first."""
    pairs = []
    remap = root / "remappings.txt"
    if remap.is_file():
        for raw in remap.read_text(encoding="utf-8", errors="replace").splitlines():
            line = raw.split("#", 1)[0].strip()
            if "=" in line and not line.startswith("-") and ":" not in line.split("=", 1)[0]:
                prefix, target = line.split("=", 1)
                pairs.append((prefix.strip(), target.strip()))
    foundry = root / "foundry.toml"
    if foundry.is_file():
        pairs += [(m.group(1).strip(), m.group(2).strip())
                  for m in re.finditer(r'"([^"=]+)=([^"]*)"', foundry.read_text(errors="replace"))]
    return sorted(set(pairs), key=lambda pair: -len(pair[0]))


def classify_import(spec, pairs):
    for prefix, target in pairs:
        if spec.startswith(prefix):
            spec = target.rstrip("/") + "/" + spec[len(prefix):]
            break
    parts = [x for x in spec.split("/") if x and x != "."]
    return "lib/" + parts[1] if len(parts) > 1 and parts[0] == "lib" else "project"


def guard_kind(name, project_mods):
    """`access`, `integrity` or `custom` for a modifier name."""
    base = name.split("(")[0]
    if base.lower() in INTEGRITY or base.lower().startswith("nonreentrant"):
        return "integrity"
    if base.startswith(ACCESS_PREFIX):
        return "access"
    body = project_mods.get(base, "")
    if body:
        return "access" if re.search(r"msg\.sender|tx\.origin|[Rr]ole|owner\(\)", body) else "integrity"
    return "custom"


def members(body):
    """Top-level members of a contract body as (start, end, header) triples, where `end`
    excludes the member's closing brace/semicolon and `header` excludes its body."""
    out, start, i = [], 0, 0
    while i < len(body):
        if body[i] == "{":
            end = close_brace(body, i)
            out.append((start, end, body[start:i].strip()))
            i = start = end + 1
            continue
        if body[i] == ";":
            out.append((start, i, body[start:i].strip()))
            start = i + 1
        i += 1
    return [(s, e, h) for s, e, h in out if h]


def analyse(header, body_text, project_mods, params):
    match = re.match(r"function\s+([A-Za-z_]\w*)", header)
    op = header.find("(")
    cp = close_paren(header, op)
    rest = header[cp + 1:]
    returns = ""
    ret = re.search(r"\breturns\s*\(", rest)
    if ret:
        rp = close_paren(rest, ret.end() - 1)
        returns, rest = squash(rest[ret.end():rp]), rest[:ret.start()] + rest[rp + 1:]
    words = rest.split()
    visibility = next((w for w in words if w in ("external", "public", "internal", "private")), "internal")
    mutability = next((w for w in words if w in ("view", "pure", "payable")), "")
    mods = [re.match(r"[A-Za-z_]\w*", w).group() for w in words
            if re.match(r"[A-Za-z_]\w*", w) and w not in STAGE and not w.startswith("override")]
    kinds = [(mod, guard_kind(mod, project_mods)) for mod in mods]
    access = [mod for mod, kind in kinds if kind == "access"]
    integrity = [mod for mod, kind in kinds if kind == "integrity"]
    unknown = [mod for mod, kind in kinds if kind == "custom"]
    flags = [key for key, rx in RISK.items() if rx.search(body_text)]
    if "delegatecall" in flags:
        flags = [f for f in flags if f != "raw-call"] or ["delegatecall"]
    if RISK["inline-sender-check"].search(body_text):
        access.append("inline")
    call = RISK["raw-call"].search(body_text)
    if call and any(w.start() > call.start() for w in MAP_WRITE.finditer(body_text)):
        flags.append("mapping-write-after-call")
    locals_ = {x.group(1) for x in LOCAL.finditer(body_text)} | set(params)
    writes = {x.group(1) or x.group(2) for x in MAP_WRITE.finditer(body_text)}
    writes |= {x.group(1) for x in VAR_WRITE.finditer(body_text)} - locals_
    return {"name": match.group(1) if match else "?", "params": squash(header[op + 1:cp]),
            "visibility": visibility, "mutability": mutability, "returns": returns,
            "access": access, "integrity": integrity, "unknown": unknown, "flags": flags,
            "writes": sorted(w for w in writes if w and w[0].islower() and w not in ("i", "len", "success"))}


def param_names(header):
    op = header.find("(")
    return re.findall(r"[A-Za-z_]\w*(?=\s*[,)])", header[op + 1:close_paren(header, op)])


def parse_file(path, root, pairs):
    raw = path.read_text(encoding="utf-8", errors="replace")
    clean = strip(raw)
    mods = {}
    for m in re.finditer(r"\bmodifier\s+([A-Za-z_]\w*)", clean):
        brace = clean.find("{", m.end())
        semi = clean.find(";", m.end())
        if brace != -1 and (semi == -1 or brace < semi):
            mods[m.group(1)] = clean[brace + 1:close_brace(clean, brace)]
    imports = [f"{m.group(1)}->{classify_import(m.group(1), pairs)}"
               for m in re.finditer(r'import\s+(?:[^;]*?\bfrom\s+)?"([^"]+)"', strip(raw, True))]
    contracts = []
    for m in CONTRACT.finditer(clean):
        op = m.end() - 1
        body = clean[op + 1:close_brace(clean, op)]
        base_line = clean.count("\n", 0, op) + 1
        info = {"kind": m.group(1).split()[0], "name": m.group(2), "line": base_line,
                "bases": " ".join(m.group(3).replace("is", " ").split()), "mods": [], "state": [], "fns": []}
        for start, end, header in members(body):
            line = base_line + body.count("\n", 0, start) + 1
            head = header.split(None, 1)[0] if header else ""
            if head == "function":
                brace = body.find("{", start)
                fn = analyse(header, body[brace + 1:end] if brace != -1 else "", mods, param_names(header))
                fn["line"] = line
                info["fns"].append(fn)
            elif head == "modifier":
                info["mods"].append(re.match(r"modifier\s+(\w+)", header).group(1))
            elif head not in ("event", "error", "struct", "enum", "using", "type", "constructor", "receive", "fallback"):
                if "(" not in header.split("=")[0]:
                    info["state"].append(squash(header.rstrip(";"), 70))
        contracts.append(info)
    return {"file": path.relative_to(root).as_posix(), "imports": imports, "contracts": contracts}


def render(files, errors, max_lines):
    out = [f"project: {len(files)} src files, parse errors {len(errors)}",
           "legend: ACCESS[...]=caller restricted | INTEGRITY[...]=re-entrancy/init guard only, anyone may call"
           " | ?[...]=unresolved modifier | HOT=unrestricted + moves value/does raw calls"]
    out += [f"  ! {e}" for e in errors]
    hot = []
    for f in files:
        libs = sorted({i.split("->")[1] for i in f["imports"] if i.split("->")[1].startswith("lib/")})
        out.append(f"== {f['file']}" + (f"  libs: {','.join(libs)}" if libs else ""))
        for c in f["contracts"]:
            out.append(f"contract {c['name']}" + (f" is {c['bases']}" if c["bases"] else "") + f"  [{c['kind']}] L{c['line']}")
            if c["mods"]:
                out.append("  modifiers: " + ", ".join(c["mods"]))
            if c["state"]:
                out.append("  state: " + " | ".join(c["state"]))
            for fn in c["fns"]:
                if fn["visibility"] in ("internal", "private"):
                    continue
                guard = f"ACCESS[{','.join(fn['access'])}]" if fn["access"] else "PERMISSIONLESS"
                tag = (" HOT" if not fn["access"] and MOVES & set(fn["flags"])
                       and fn["mutability"] not in ("view", "pure") else "")
                if tag:
                    hot.append(f"{c['name']}.{fn['name']} ({f['file']}:{fn['line']})")
                extra = (f" INTEGRITY[{','.join(fn['integrity'])}]" if fn["integrity"] else "") + (
                    f" ?[{','.join(fn['unknown'])}]" if fn["unknown"] else "")
                out.append(f"  fn L{fn['line']:<4} {fn['name']}({fn['params']}) {fn['visibility']}"
                           f"{' ' + fn['mutability'] if fn['mutability'] else ''} {guard}{extra}"
                           f"{' -> ' + fn['returns'] if fn['returns'] else ''}{tag}")
                detail = ([f"flags {', '.join(fn['flags'])}"] if fn["flags"] else []) + (
                    [f"writes {', '.join(fn['writes'])}"] if fn["writes"] else [])
                if detail:
                    out.append("         " + " | ".join(detail))
    out += ["", "HOT: " + (", ".join(hot) if hot else "none")]
    return "\n".join(out[:max_lines]) + ("\n... truncated, raise --max-lines" if len(out) > max_lines else "")


def main(argv=None):
    parser = argparse.ArgumentParser(description="Static entry-point map for a Foundry project.")
    parser.add_argument("root", nargs="?", default=".")
    parser.add_argument("--max-lines", type=int, default=160)
    args = parser.parse_args(argv)
    root = Path(args.root).resolve()
    src = root / "src"
    if not src.is_dir():
        print(f"error: {src} is not a directory", file=sys.stderr)
        return 2
    pairs = remappings(root)
    files, errors = [], []
    for path in sorted(src.rglob("*.sol")):
        try:
            files.append(parse_file(path, root, pairs))
        except Exception as exc:  # a triage aid must never break the audit loop
            errors.append(f"{path.relative_to(root)}: {type(exc).__name__}: {exc}")
    print(render(files, errors, args.max_lines))
    return 0


if __name__ == "__main__":
    sys.exit(main())
