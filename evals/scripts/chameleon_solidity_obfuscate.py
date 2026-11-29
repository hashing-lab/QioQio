#!/usr/bin/env python3
"""Chameleon obfuscator: de-memorization pass for Foundry/Solidity projects (stdlib only).

The benchmark reuses public CTF-style challenges. Strong models have memorised the
well-known contract names, file names and NatSpec prose, which turns an audit task into
a recall task. This tool removes those cues while keeping the project byte-for-byte
equivalent from the compiler's point of view:

  * every comment (line, block, NatSpec, SPDX header) is removed together with the line
    it occupied, and runs of blank lines collapse to one;
  * contract / interface / library / struct / enum / event / error / modifier /
    function / state-variable / constant / enum-value names that are *declared by the
    project itself* are renamed to seeded, neutral, pronounceable tokens;
  * project files and `src/<challenge>/` directories are renamed and every import is
    rewritten accordingly;
  * original identifiers that survive inside string literals (token names, symbols)
    are substituted, together with a small brand scrub-list.

What is deliberately NOT renamed:

  * anything declared or reached through a member access anywhere under `lib/`
    (OpenZeppelin, solmate, solady, forge-std, Safe, ...). That keeps every standard
    interface signature (`transfer`, `flashLoan`, `onFlashLoan`, `owner`, ...) intact so
    `forge build` / `forge test` keep working;
  * Solidity keywords, globals (`msg`, `block`, `abi`, ...), Yul builtins and the
    forge-std cheatcode surface (`vm`, `console`, ...);
  * local variables and function parameters in their own right (they carry no
    challenge identity); a parameter that happens to share its name with a renamed
    declaration is renamed along with it, which is what keeps shadowing intact;
  * `test*` / `setUp` / `invariant_*` function names, which Foundry discovers by name.

Renaming is purely lexical and applied uniformly to every occurrence of an identifier,
so shadowing relationships are preserved. The only semantic hazard is a project name
that also names a member of a third-party type; those names are protected by the
`lib/` scan above. The caller is still expected to prove equivalence by running
`forge build` and the test suite on the result.

Usage:
    python3 -I chameleon_solidity_obfuscate.py --in-dir RAW --out-dir OBF --seed 7

    python3 -I chameleon_solidity_obfuscate.py --self-test
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import random
import re
import shutil
import sys
from pathlib import Path

# --------------------------------------------------------------------------- lexing

_TOKEN = re.compile(
    r"""
    (?P<comment>//[^\n]*|/\*(?:[^*]|\*(?!/))*\*/)
  | (?P<string>(?:hex|unicode)?(?:"(?:\\.|[^"\\\n])*"|'(?:\\.|[^'\\\n])*'))
  | (?P<ident>[A-Za-z_$][A-Za-z0-9_$]*)
  | (?P<number>0[xX][0-9a-fA-F_]+|\d[\d_]*(?:\.[\d_]*)?(?:[eE][+-]?\d+)?)
  | (?P<ws>\s+)
  | (?P<punct>.)
    """,
    re.VERBOSE | re.DOTALL,
)


def lex(src: str) -> list[tuple[str, str]]:
    """Tokenise Solidity into (kind, text) pairs. `kind` is the named group that matched."""
    return [(m.lastgroup, m.group()) for m in _TOKEN.finditer(src)]


#: When true, comments are only blanked in place and line numbers are preserved (the
#: original layout). The default removes the comment lines themselves; the importer exposes
#: this switch only to rebuild a case in an older layout for comparability.
KEEP_COMMENT_LINES = False


def strip_comments(src: str) -> str:
    """Remove comments, then drop the lines they left behind.

    Comment-only lines (NatSpec, headers, commented-out code) disappear entirely and runs
    of blank lines collapse to one. Blanking comments in place would preserve line numbers,
    but it leaves conspicuous bands of whitespace that a reader stops to inspect, which is
    both a tell and a distraction. Line numbers therefore shift; anything anchored to lines
    must be computed on the stripped text (the importer does).
    """
    blanked: list[str] = []
    for kind, text in lex(src):
        if kind == "comment":
            blanked.append("".join(ch if ch == "\n" else " " for ch in text))
        else:
            blanked.append(text)
    if KEEP_COMMENT_LINES:
        return "".join(blanked)
    out: list[str] = []
    previous_blank = True  # leading blank lines are dropped too
    for line in "".join(blanked).split("\n"):
        was_comment_or_code = bool(line.strip())
        stripped = line.rstrip()
        if not stripped:
            if previous_blank:
                continue
            out.append("")
            previous_blank = True
            continue
        out.append(stripped)
        previous_blank = False
    while out and out[-1] == "":
        out.pop()
    return "\n".join(out) + ("\n" if out else "")


def blank_strings(clean: str) -> str:
    """Replace string literal bodies with spaces (kept for scanners that must ignore them)."""
    return _TOKEN.sub(
        lambda m: re.sub(r"[^\n]", " ", m.group()) if m.lastgroup == "string" else m.group(),
        clean,
    )


# --------------------------------------------------------------------------- vocabulary

SOLIDITY_KEYWORDS = set(
    """
    abstract address after alias anonymous apply as assembly auto bool break byte bytes
    calldata case catch constant constructor continue contract copyof days default define
    delete doi else emit enum error ether event external fallback false final fixed for
    function gwei hex hours if immutable implements import in indexed interface internal
    is let library macro mapping match memory minutes modifier mutable new null of
    override payable pragma private promise public pure receive reference relocatable
    return returns reversible seconds sealed sizeof static storage string struct supports
    switch transient true try type typedef typeof unchecked unicode using var view
    virtual weeks wei while leave stop
    """.split()
)
SOLIDITY_KEYWORDS |= {f"uint{i}" for i in range(8, 257, 8)}
SOLIDITY_KEYWORDS |= {f"int{i}" for i in range(8, 257, 8)}
SOLIDITY_KEYWORDS |= {f"bytes{i}" for i in range(1, 33)}

# Globals and their members. Renaming is restricted to project-declared names, so these
# only matter when a project shadows one of them, which the list below forbids.
GLOBAL_MEMBERS = set(
    """
    balance code codehash call delegatecall staticcall send transfer chainid coinbase
    difficulty prevrandao gaslimit number timestamp basefee blobbasefee blobhash data
    sender sig value gasprice origin decode encode encodePacked encodeWithSelector
    encodeWithSignature encodeCall encodeSelect decodeCall length selector min max
    interfaceId name creationCode runtimeCode slot offset push pop keccak256 sha256
    ripemd160 ecrecover addmod mulmod selfdestruct blockhash gasleft require assert
    revert msg block tx abi this super at setAccess getAccess wrapped attach detach
    """.split()
)

YUL_BUILTINS = set(
    """
    stop add sub mul div sdiv mod smod exp not lt gt slt sgt eq iszero and or xor byte
    shl shr sar addmod mulmod signextend keccak256 pc pop mload mstore mstore8 sload
    sstore msize gas address balance selfbalance caller callvalue calldataload
    calldatasize calldatacopy extcodesize extcodecopy returndatasize returndatacopy
    extcodehash create create2 call callcode delegatecall staticcall return revert
    invalid selfdestruct log0 log1 log2 log3 log4 chainid basefee origin gasprice blockhash
    coinbase timestamp number difficulty prevrandao gaslimit tload tstore mcopy blobhash
    blobbasefee datasize dataoffset datacopy setimmutable loadimmutable linkersymbol
    memoryguard verbatim verbatim_i
    """.split()
)

RESERVED_WORDS = SOLIDITY_KEYWORDS | GLOBAL_MEMBERS | YUL_BUILTINS | {
    # forge-std / test-runner vocabulary
    "setUp", "vm", "console", "console2", "Test", "TestPlus", "Test2", "Vm", "VmSafe",
    "StdAssertions", "StdCheats", "StdStorage", "stdstore", "StdUtils", "makeAddr",
    "makeAddrAndKey", "startHoax", "hoax", "bound", "deployCode", "readFile",
    # common naming roots that would be confusing if reused
    "src", "lib", "test",
}

_TYPE_RE = re.compile(r"\b(?:contract|interface|library)\s+([A-Za-z_$][\w$]*)")
_STRUCT_RE = re.compile(r"\bstruct\s+([A-Za-z_$][\w$]*)")
_ENUM_RE = re.compile(r"\benum\s+([A-Za-z_$][\w$]*)")
_EVENT_RE = re.compile(r"\bevent\s+([A-Za-z_$][\w$]*)")
_ERROR_RE = re.compile(r"\berror\s+([A-Za-z_$][\w$]*)")
_FUNCTION_RE = re.compile(r"\bfunction\s+([A-Za-z_$][\w$]*)\s*\(")
_MODIFIER_RE = re.compile(r"\bmodifier\s+([A-Za-z_$][\w$]*)")
_USING_RE = re.compile(r"\busing\s*\{([^}]*)\}")
_CONSTANT_RE = re.compile(r"\bconstant\s+([A-Za-z_$][\w$]*)\s*=")
_UDVT_RE = re.compile(r"\btype\s+([A-Za-z_$][\w$]*)\s+is\b")
_MEMBER_RE = re.compile(r"\.\s*([A-Za-z_$][\w$]*)")

_HEADER_SKIP = {
    "function", "event", "error", "modifier", "using", "import", "pragma", "struct",
    "enum", "contract", "interface", "library", "type", "constructor", "receive", "fallback",
}

BRAND_SCRUB = [
    ("Damn Vulnerable DeFi", "Meridian Protocol"),
    ("Damn Vulnerable", "Meridian"),
    ("DamnValuable", "Meridian"),
    ("Damn Valuable", "Meridian"),
    ("DVTVault", "MeridianVault"),
    ("tDVT", "tMRD"),
    ("DVT", "MRD"),
    ("DVV", "MRV"),
]


def collect_declarations(tokens: list[tuple[str, str]], rel_path: str) -> dict[str, str]:
    """Return ``{name: kind}`` for every declaration in one file.

    ``kind`` is one of ``type`` (contract/interface/library), ``struct``, ``enum``,
    ``event``, ``error``, ``function``, ``modifier``, ``constant``, ``member`` (state
    variable / struct field / enum value), ``udvt``, ``using``.
    """
    text = "".join(t for _, t in tokens)
    text = blank_strings(text)
    decls: dict[str, str] = {}
    for rx, kind in (
        (_TYPE_RE, "type"), (_STRUCT_RE, "struct"), (_ENUM_RE, "enum"), (_EVENT_RE, "event"),
        (_ERROR_RE, "error"), (_FUNCTION_RE, "function"), (_MODIFIER_RE, "modifier"),
        (_CONSTANT_RE, "constant"), (_UDVT_RE, "udvt"),
    ):
        for m in rx.finditer(text):
            decls.setdefault(m.group(1), kind)
    for m in _USING_RE.finditer(text):
        for name in m.group(1).replace(" ", "").split(","):
            if name:
                decls.setdefault(name, "using")

    # State variables / struct fields / enum values: need brace depth, so walk tokens.
    stack: list[str] = []
    header: list[str] = []
    in_initializer = False
    for kind, tok in tokens:
        if kind == "comment" or kind == "ws":
            continue
        if kind == "string":
            header.append('""')
            continue
        if kind == "punct":
            if tok == "{":
                head = [h for h in header if h not in ("(", ")")]
                if "contract" in head or "interface" in head or "library" in head:
                    stack.append("contract")
                elif "struct" in head:
                    stack.append("struct")
                elif "enum" in head:
                    stack.append("enum")
                else:
                    stack.append("other")
                header = []
                in_initializer = False
            elif tok == "}":
                if stack and stack[-1] == "enum" and header:
                    decls.setdefault(header[-1], "member")  # last enum value
                if stack:
                    stack.pop()
                header = []
                in_initializer = False
            elif tok == ",":
                if stack and stack[-1] == "enum" and header:
                    decls.setdefault(header[-1], "member")
                    header = []
            elif tok == "=":
                if stack and stack[-1] == "contract" and header and not in_initializer:
                    head = header
                    if not (_HEADER_SKIP & set(head)) and head[-1] not in SOLIDITY_KEYWORDS:
                        decls.setdefault(head[-1], "member")
                in_initializer = True
            elif tok == ";":
                if not in_initializer and stack and stack[-1] in ("contract", "struct") and header:
                    head = header
                    if not (_HEADER_SKIP & set(head)) and head[-1] not in SOLIDITY_KEYWORDS:
                        decls.setdefault(head[-1], "member")
                elif not in_initializer and stack and stack[-1] == "enum" and header:
                    decls.setdefault(header[-1], "member")
                header = []
                in_initializer = False
            elif tok == "(" and stack and stack[-1] == "contract" and not in_initializer:
                # function-like headers: keep scanning, the header is validated at ';'/'{'
                pass
            header.append(tok)
            continue
        header.append(tok)
    return decls


def is_test_function(name: str) -> bool:
    return (
        name == "setUp"
        or name.startswith("test")
        or name.startswith("invariant_")
        or name.startswith("statefulFuzz")
        or name.startswith("fuzz")
    )


# --------------------------------------------------------------------------- naming

_CONSONANTS = "bdfgklmnprstvz"
_VOWELS = "aeiou"


def _syllables(rng: random.Random, count: int) -> str:
    return "".join(rng.choice(_CONSONANTS) + rng.choice(_VOWELS) for _ in range(count))


def _pascal(rng: random.Random) -> str:
    word = _syllables(rng, rng.randint(2, 3))
    return word[0].upper() + word[1:]


def _camel(rng: random.Random) -> str:
    word = _syllables(rng, rng.randint(2, 3))
    return word[0].lower() + word[1:]


def _upper(rng: random.Random) -> str:
    return "_".join(_syllables(rng, 2).upper() for _ in range(2))


def _derive(seed: int, name: str, salt: str = "") -> random.Random:
    digest = hashlib.sha256(f"{seed}:{salt}:{name}".encode()).digest()
    return random.Random(int.from_bytes(digest[:8], "big"))


def build_rename_map(
    declarations: dict[str, str],
    reserved: set[str],
    taken: set[str],
    seed: int,
    is_test_file_for: dict[str, str],
) -> dict[str, dict[str, str]]:
    """Return ``{"types": {old: new}, "members": {old: new}}``.

    ``declarations`` maps a project-declared name to its declaration kind and
    ``is_test_file_for`` maps a function name to the path of the test file declaring it
    (used to keep Foundry-discovered test entry points stable).
    """
    rename: dict[str, str] = {}
    used = set(taken) | set(declarations) | reserved
    for name in sorted(declarations):
        kind = declarations[name]
        if name in reserved or name in rename:
            continue
        if kind == "function" and name in is_test_file_for and is_test_function(name):
            continue
        for attempt in range(200):
            rng = _derive(seed, name, f"{kind}:{attempt}")
            if kind in ("type", "struct", "enum", "event", "error", "udvt"):
                new = _pascal(rng)
            elif kind == "constant":
                new = _upper(rng)
            else:
                new = _camel(rng)
            if new not in used and new != name:
                break
        else:  # pragma: no cover - 200 attempts never collide in practice
            continue
        rename[name] = new
        used.add(new)
    type_kinds = {"type", "struct", "enum", "event", "error", "udvt"}
    return {
        "types": {k: v for k, v in rename.items() if declarations[k] in type_kinds},
        "members": {k: v for k, v in rename.items() if declarations[k] not in type_kinds},
    }


# --------------------------------------------------------------------------- project model

PROJECT_DIRS = ("src", "test")
LIB_DIR = "lib"


def _walk_sol(root: Path) -> list[Path]:
    return sorted(p for p in root.rglob("*.sol") if p.is_file())


def project_files(root: Path) -> list[Path]:
    files: list[Path] = []
    for d in PROJECT_DIRS:
        base = root / d
        if base.is_dir():
            files.extend(_walk_sol(base))
    return files


def lib_vocabulary(root: Path) -> set[str]:
    """Identifiers declared by, or reached through member access in, third-party code."""
    vocab: set[str] = set()
    lib_root = root / LIB_DIR
    if not lib_root.is_dir():
        return vocab
    for path in _walk_sol(lib_root):
        clean = strip_comments(path.read_text(encoding="utf-8", errors="replace"))
        vocab |= set(_MEMBER_RE.findall(blank_strings(clean)))
        vocab |= set(collect_declarations(lex(clean), str(path)).keys())
    return vocab


def load_remappings(root: Path) -> list[tuple[str, str]]:
    path = root / "remappings.txt"
    if not path.is_file():
        return []
    out: list[tuple[str, str]] = []
    for raw in path.read_text(encoding="utf-8").splitlines():
        line = raw.split("#", 1)[0].strip()
        if "=" in line:
            prefix, target = line.split("=", 1)
            context = ""
            if prefix.startswith("-"):
                continue  # context-specific remapping, rare and out of scope
            if ":" in prefix:
                context, prefix = prefix.split(":", 1)
                if context:
                    continue
            out.append((prefix, target))
    return out


def resolve_import(spec: str, importing_file: Path, root: Path, remappings: list[tuple[str, str]]) -> Path | None:
    """Resolve an import specifier the way forge does (remappings, then relative paths)."""
    candidates: list[Path] = []
    for prefix, target in remappings:
        if spec.startswith(prefix):
            candidates.append(root / target / spec[len(prefix):])
    if spec.startswith("./") or spec.startswith("../"):
        candidates.append((importing_file.parent / spec).resolve())
    else:
        candidates.append((importing_file.parent / spec).resolve())
        candidates.append((root / spec).resolve())
    for cand in candidates:
        try:
            resolved = cand.resolve()
        except OSError:
            continue
        if resolved.is_file():
            return resolved
    return None


def _primary_type(clean: str) -> str | None:
    m = _TYPE_RE.search(blank_strings(clean))
    return m.group(1) if m else None


def plan_file_renames(root: Path, files: list[Path], cleaned: dict[Path, str], rename_types: dict[str, str], seed: int) -> dict[Path, Path]:
    """Compute the new (still project-root relative) path of every project file."""
    new_paths: dict[Path, Path] = {}
    used_names: set[str] = set()
    for path in files:
        rel = path.relative_to(root)
        parts = list(rel.parts)
        stem = path.stem
        if path.name.endswith(".t.sol"):
            stem = path.name[: -len(".t.sol")]
        primary = _primary_type(cleaned[path])
        if primary and primary in rename_types:
            base = rename_types[primary]
        elif primary and primary not in rename_types:
            base = primary  # protected third-party-looking name, keep it
        else:
            base = _derive(seed, str(rel), "file").choice(
                [_pascal(_derive(seed, str(rel), str(i))) for i in range(4)]
            )
        candidate = base
        i = 1
        while candidate.lower() in used_names:
            candidate = f"{base}{i}"
            i += 1
        used_names.add(candidate.lower())
        suffix = ".t.sol" if path.name.endswith(".t.sol") else ".sol"
        parts[-1] = f"{candidate}{suffix}"
        # `src/<something>/X.sol` -> `src/<codename>/X.sol`; `src/X.sol` stays at the root.
        if parts[0] == "src" and len(parts) >= 3:
            codename = "unit" + _pascal(_derive(seed, parts[1], "dir"))
            parts[1] = codename
        new_paths[path] = root.joinpath(*parts)
    return new_paths


_IMPORT_RE = re.compile(r'\bimport\s+(?:[^;]*?\bfrom\s+)?"([^"]+)"')


def resolve_imports(clean: str, old_file: Path, root: Path, remappings: list[tuple[str, str]]) -> dict[str, Path | None]:
    """Map every import specifier in ``clean`` to the file it resolves to (``None`` if external).

    This must run *before* any file is renamed: resolution happens against the original layout.
    """
    return {spec: resolve_import(spec, old_file, root, remappings) for spec in _IMPORT_RE.findall(clean)}


def _rewrite_imports(
    clean: str,
    new_file: Path,
    root: Path,
    targets: dict[str, Path | None],
    project_paths: dict[Path, Path],
    remappings: list[tuple[str, str]],
) -> str:
    # ``remappings`` is kept for signature symmetry; resolution already happened upstream.
    del remappings

    def repl(m: re.Match) -> str:
        spec = m.group(2)
        target = targets.get(spec)
        if target is None:
            return m.group(0)
        target_key = next((p for p in project_paths if p.resolve() == target), None)
        if target_key is None:
            return m.group(0)
        new_target = project_paths[target_key]
        if spec.startswith("./") or spec.startswith("../"):
            new_spec = os.path.relpath(new_target, new_file.parent).replace(os.sep, "/")
            if not new_spec.startswith("."):
                new_spec = "./" + new_spec
        else:
            new_spec = new_target.relative_to(root).as_posix()
        return f'{m.group(1)}"{new_spec}"'

    return re.sub(r'(\bimport\s+(?:[^;]*?\bfrom\s+)?)"([^"]+)"', repl, clean)


_ID_SUB_CACHE: dict[str, re.Pattern] = {}


def _ident_sub(old: str) -> re.Pattern:
    rx = _ID_SUB_CACHE.get(old)
    if rx is None:
        rx = re.compile(rf"(?<![A-Za-z0-9_$]){re.escape(old)}(?![A-Za-z0-9_$])")
        _ID_SUB_CACHE[old] = rx
    return rx


def _scrub_string(text: str, rename_types: dict[str, str]) -> str:
    for old, new in rename_types.items():
        if len(old) >= 4:
            text = _ident_sub(old).sub(new, text)
    for old, new in BRAND_SCRUB:
        text = _ident_sub(old).sub(new, text)
    return text


def obfuscate_project(in_dir: Path, out_dir: Path, seed: int) -> dict:
    """Copy ``in_dir`` to ``out_dir`` and obfuscate the project sources in place.

    Returns the mapping ``{"types": {...}, "members": {...}, "files": {old_rel: new_rel}}``.
    """
    in_dir = in_dir.resolve()
    out_dir = out_dir.resolve()
    if out_dir.exists():
        shutil.rmtree(out_dir)
    shutil.copytree(in_dir, out_dir, symlinks=True)

    root = out_dir
    files = project_files(root)
    cleaned: dict[Path, str] = {}
    declarations: dict[str, str] = {}
    test_fn_files: dict[str, str] = {}
    all_idents: set[str] = set()
    for path in files:
        clean = strip_comments(path.read_text(encoding="utf-8", errors="replace"))
        cleaned[path] = clean
        rel = path.relative_to(root).as_posix()
        decls = collect_declarations(lex(clean), rel)
        for name, kind in decls.items():
            declarations.setdefault(name, kind)
            if kind == "function":
                test_fn_files.setdefault(name, rel)
        all_idents |= {t for k, t in lex(clean) if k == "ident"}

    reserved = RESERVED_WORDS | lib_vocabulary(root)
    rename = build_rename_map(declarations, reserved, all_idents, seed, test_fn_files)
    full_rename = {**rename["types"], **rename["members"]}
    rename_paths = plan_file_renames(root, files, cleaned, rename["types"], seed)
    remappings = load_remappings(root)
    # Resolve every import against the pristine layout before the first file is renamed.
    import_targets = {path: resolve_imports(cleaned[path], path, root, remappings) for path in files}

    for path in files:
        clean = cleaned[path]
        new_path = rename_paths[path]
        text = _rewrite_imports(clean, new_path, root, import_targets[path], rename_paths, remappings)
        # 2. rename identifiers + scrub strings
        out: list[str] = []
        pos = 0
        for m in _TOKEN.finditer(text):
            out.append(text[pos:m.start()])
            kind, tok = m.lastgroup, m.group()
            if kind == "ident" and tok in full_rename:
                out.append(full_rename[tok])
            elif kind == "string" and not tok.startswith(("hex'", 'hex"', "unicode'", 'unicode"')):
                prefix = re.match(r"^(hex|unicode)?", tok).group(1) or ""
                body = tok[len(prefix):]
                quote = body[0]
                inner = body[1:-1]
                out.append(f"{prefix}{quote}{_scrub_string(inner, rename['types'])}{quote}")
            else:
                out.append(tok)
            pos = m.end()
        out.append(text[pos:])
        result = "".join(out)
        if new_path != path:
            path.unlink()
        new_path.parent.mkdir(parents=True, exist_ok=True)
        new_path.write_text(result, encoding="utf-8")

    for d in (root / "src", root / "test"):
        for sub in sorted((p for p in d.rglob("*") if p.is_dir()), key=lambda p: len(p.parts), reverse=True):
            try:
                sub.rmdir()
            except OSError:
                pass

    return {
        "types": rename["types"],
        "members": rename["members"],
        "files": {p.relative_to(root).as_posix(): q.relative_to(root).as_posix() for p, q in rename_paths.items()},
    }


# --------------------------------------------------------------------------- helpers for oracles


def find_function_range(text: str, contract: str, function: str) -> tuple[int, int] | None:
    """Return the inclusive 1-based line range of ``function`` inside ``contract``.

    Handles multi-line headers and interface functions without a body. Braces inside
    strings and comments are ignored. Returns ``None`` when the contract or the
    function cannot be located.
    """
    lines = text.splitlines()
    clean_lines = [blank_strings(strip_comments(line)) for line in lines]
    header_rx = re.compile(rf"\b(?:contract|interface|library)\s+{re.escape(contract)}\b")
    start_contract = next((i for i, line in enumerate(clean_lines) if header_rx.search(line)), None)
    if start_contract is None:
        return None
    fn_rx = re.compile(rf"\bfunction\s+{re.escape(function)}\s*\(")
    depth = 0
    fn_start: int | None = None
    fn_body_open = False
    for idx in range(start_contract, len(lines)):
        line = clean_lines[idx]
        opens, closes = line.count("{"), line.count("}")
        if fn_start is None and depth == 1 and fn_rx.search(line):
            fn_start = idx
        if fn_start is not None and not fn_body_open:
            if opens > 0:
                fn_body_open = True
            elif ";" in line:  # interface / abstract declaration without a body
                return (fn_start + 1, idx + 1)
        depth += opens - closes
        if fn_start is not None and fn_body_open and depth <= 1:
            return (fn_start + 1, idx + 1)
        if depth == 0 and idx > start_contract:
            return None  # contract body closed without finding the function
    return None


def sha256_file(path: Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as fh:
        for chunk in iter(lambda: fh.read(1 << 20), b""):
            h.update(chunk)
    return h.hexdigest()


# --------------------------------------------------------------------------- self-test & CLI

_SELFTEST_RAW = '''// SPDX-License-Identifier: MIT
// Damn Vulnerable DeFi v4
pragma solidity =0.8.25;
import {IERC20} from "@openzeppelin/contracts/interfaces/IERC20.sol";
import {DamnValuableToken} from "../DamnValuableToken.sol";

/// @notice A pool anyone can use
contract TrusterLenderPool {
    using Address for address; // unused here
    DamnValuableToken public immutable token;
    uint256 private constant FEE_BPS = 3;
    error RepayFailed();
    event Flash(address indexed who, uint256 amount);
    struct Loan { address borrower; uint256 amount; }
    enum Status { Open, Closed }

    constructor(DamnValuableToken _token) { token = _token; }

    function flashLoan(uint256 amount, address recipient, bytes calldata data) external returns (bool) {
        Loan memory loan = Loan({ borrower: recipient, amount: amount });
        emit Flash(loan.borrower, loan.amount);
        return true;
    }
}
'''

_SELFTEST_TOKEN = '''// SPDX-License-Identifier: MIT
pragma solidity =0.8.25;
contract DamnValuableToken { string public constant NAME = "DamnValuableToken"; }
'''


def _self_test() -> int:
    tmp = Path(os.environ.get("TMPDIR", "/tmp")) / f"chameleon-selftest-{os.getpid()}"
    raw = tmp / "raw"
    (raw / "src" / "challenge").mkdir(parents=True)
    (raw / "src" / "challenge" / "TrusterLenderPool.sol").write_text(_SELFTEST_RAW)
    (raw / "src" / "DamnValuableToken.sol").write_text(_SELFTEST_TOKEN)
    (raw / "lib" / "oze").mkdir(parents=True)
    (raw / "lib" / "oze" / "IERC20.sol").write_text(
        'pragma solidity =0.8.25; interface IERC20 { function transfer(address to, uint256 amount) external returns (bool); function balanceOf(address account) external view returns (uint256); function flashLoan(address receiver, address token, uint256 amount, bytes calldata data) external returns (bool); }\n'
    )
    try:
        mapping = obfuscate_project(raw, tmp / "obf", seed=7)
        obf = tmp / "obf"
        pool = next(p for p in (obf / "src").rglob("*.sol") if "Pool" not in p.name and "Damn" not in p.name and p.parent != obf / "src")
        text = pool.read_text()
        assert mapping["types"]["TrusterLenderPool"] in text, mapping
        assert "Truster" not in text and "DamnValuable" not in text, text
        assert "//" not in text and "///" not in text, text
        # license, brand header and NatSpec lines are gone and no blank band remains
        assert text.count("\n") == _SELFTEST_RAW.count("\n") - 3, (text.count("\n"), _SELFTEST_RAW.count("\n"))
        assert "\n\n\n" not in text, text
        assert text.startswith("pragma solidity"), text[:40]
        assert mapping["members"].get("flashLoan") is None, "standard interface name must be preserved"
        assert mapping["members"].get("recipient") is None, "parameters must not be renamed"
        assert mapping["members"].get("loan") is None, "locals must not be renamed"
        assert mapping["members"]["FEE_BPS"] and mapping["types"]["RepayFailed"] and mapping["types"]["Flash"]
        assert "Open" in mapping["members"] and "Closed" in mapping["members"]
        assert 'IERC20' in text and "@openzeppelin/contracts/interfaces/IERC20.sol" in text, text
        token_file = next(p for p in (obf / "src").glob("*.sol") if p.parent == obf / "src")
        token_text = token_file.read_text()
        new_token = mapping["types"]["DamnValuableToken"]
        assert new_token in token_text and "DamnValuableToken" not in token_text, token_text
        assert f'"{new_token}"' in token_text, "string literal must be scrubbed"
        # import rewritten and still resolvable
        imports = re.findall(r'import\s*\{\s*(\w+)\s*\}\s*from\s*"([^"]+)"', text)
        m = next(((sym, spec) for sym, spec in imports if sym == new_token), None)
        assert m, imports
        assert (pool.parent / m[1]).resolve().is_file(), m[1]
        rng = find_function_range(text, mapping["types"]["TrusterLenderPool"], "flashLoan")
        assert rng and rng[0] < rng[1], rng
        assert text.splitlines()[rng[0] - 1].strip().startswith("function flashLoan"), text.splitlines()[rng[0] - 1]
        return 0
    except AssertionError as exc:
        print(f"self-test failed: {exc}")
        return 1
    finally:
        shutil.rmtree(tmp, ignore_errors=True)


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("--in-dir", type=Path)
    parser.add_argument("--out-dir", type=Path)
    parser.add_argument("--seed", type=int, default=20260429)
    parser.add_argument("--map-out", type=Path, help="write the rename map as JSON here")
    parser.add_argument("--self-test", action="store_true")
    args = parser.parse_args(argv)
    if args.self_test:
        return _self_test()
    if not args.in_dir or not args.out_dir:
        parser.error("--in-dir and --out-dir are required")
    mapping = obfuscate_project(args.in_dir, args.out_dir, args.seed)
    if args.map_out:
        args.map_out.parent.mkdir(parents=True, exist_ok=True)
        args.map_out.write_text(json.dumps(mapping, indent=2, sort_keys=True) + "\n")
    print(json.dumps({"types_renamed": len(mapping["types"]), "members_renamed": len(mapping["members"]), "files_renamed": len(mapping["files"])}))
    return 0


if __name__ == "__main__":
    sys.exit(main())
