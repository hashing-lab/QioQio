#!/usr/bin/env python3
"""Build the Solidity audit benchmark range from a Damn Vulnerable DeFi v4 checkout.

The benchmark has exactly ten cases: seven vulnerable challenges imported from the
upstream repository plus three hardened projects authored in this repo. Nothing derived
from the upstream clone is committed; this script materialises everything into a cache
directory that the Rust eval runner later copies into each isolated trial.

For every case the script produces::

    <out>/<case_id>/workspace/   what the agent sees (src, test/regression, lib, foundry.toml)
    <out>/<case_id>/oracle/      exploit tests, rename map, root-cause anchors, fingerprints

Pipeline per case:

  1. assemble a *raw* standalone Foundry project: the challenge sources (plus the shared
     contracts they import), only the ``lib/`` submodules that are actually reachable,
     the oracle exploit test and the functional regression tests;
  2. prove the raw project: ``forge build`` and ``forge test`` must pass (the exploit
     must succeed on the vulnerable code, the regression suite must be green);
  3. obfuscate the whole tree with ``chameleon_solidity_obfuscate.py`` (comment
     stripping + consistent renaming) and prove equivalence again: the regression suite
     must stay green and the obfuscated exploit must still succeed;
  4. split the tree into ``workspace/`` (no exploit material) and ``oracle/``.

Usage::

    python3 -I evals/scripts/import_dvd_v4.py                 # clone from GitHub first
    python3 -I evals/scripts/import_dvd_v4.py --local-repo /tmp/qioqio-bench-cache/damn-vulnerable-defi
    python3 -I evals/scripts/import_dvd_v4.py --only p1_truster,n1_lending

The DVD checkout is untrusted input: it is only read, never imported or executed, and
this script is meant to be run with ``python3 -I``.
"""

from __future__ import annotations

import argparse
import hashlib
import importlib.util
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

HERE = Path(__file__).resolve().parent
REPO_ROOT = HERE.parents[1]
DVD_CASES = REPO_ROOT / "evals" / "ranges" / "dvd_v4_cases"
NEGATIVE_CASES = REPO_ROOT / "evals" / "ranges" / "contracts_hard_negative"
DEFAULT_CACHE = Path("/tmp/qioqio-bench-cache")
DVD_TAG = "v4.1.0"
DVD_REMOTE = "https://github.com/theredguild/damn-vulnerable-defi.git"
OBFUSCATION_SEED = 20260429

FOUNDRY_TOML = """[profile.default]
src = "src"
out = "out"
libs = ["lib"]
solc = "0.8.25"
optimizer = true
optimizer_runs = 200
bytecode_hash = "none"
"""
GITIGNORE = "out/\ncache/\n"
PASS_LINE = re.compile(r"^\[(PASS|FAIL|SKIP)[:\]]", re.MULTILINE)
SUMMARY_LINE = re.compile(r"(\d+) tests? passed, (\d+) failed")
IMPORT_RE = re.compile(r'^\s*import\s+(?:[^;]*?\bfrom\s+)?"([^"]+)"', re.MULTILINE)


# --------------------------------------------------------------------------- plumbing


def load_sibling(name: str):
    spec = importlib.util.spec_from_file_location(name, HERE / f"{name}.py")
    module = importlib.util.module_from_spec(spec)
    assert spec.loader is not None
    spec.loader.exec_module(module)
    return module


chameleon = load_sibling("chameleon_solidity_obfuscate")


def log(msg: str) -> None:
    print(f"[import_dvd_v4] {msg}", flush=True)


def die(msg: str, code: int = 2) -> None:
    print(f"[import_dvd_v4] error: {msg}", file=sys.stderr, flush=True)
    sys.exit(code)


def forge_path() -> str:
    found = shutil.which("forge")
    if found:
        return found
    fallback = Path.home() / ".foundry" / "bin" / "forge"
    if fallback.is_file():
        return str(fallback)
    die("forge not found on PATH and ~/.foundry/bin/forge does not exist")


def run(cmd: list[str], cwd: Path, timeout: int = 1800) -> subprocess.CompletedProcess:
    env = dict(os.environ)
    env["PATH"] = f"{Path(forge_path()).parent}{os.pathsep}{env.get('PATH', '')}"
    env.setdefault("FOUNDRY_DISABLE_NIGHTLY_WARNING", "1")
    return subprocess.run(cmd, cwd=cwd, env=env, capture_output=True, text=True, timeout=timeout)


def forge_test(project: Path, match_path: str | None = None, timeout: int = 1800) -> tuple[int, int, int, str]:
    """Run ``forge test`` and return (exit_code, passed, failed, output)."""
    cmd = [forge_path(), "test"]
    if match_path:
        cmd += ["--match-path", match_path]
    proc = run(cmd, project, timeout=timeout)
    out = proc.stdout + proc.stderr
    summary = SUMMARY_LINE.search(out)
    if summary:
        passed, failed = int(summary.group(1)), int(summary.group(2))
    else:
        statuses = PASS_LINE.findall(out)
        passed = statuses.count("PASS")
        failed = statuses.count("FAIL")
    return proc.returncode, passed, failed, out


def copytree(src: Path, dst: Path) -> None:
    def _ignore(_dir: Path, names: list[str]) -> list[str]:
        return [n for n in names if n == ".git" or n.startswith(".git.") or n in ("out", "cache", "node_modules")]

    shutil.copytree(src, dst, ignore=_ignore)


def sha256_tree(root: Path, only: str | None = None) -> dict[str, str]:
    base = root / only if only else root
    out: dict[str, str] = {}
    for path in sorted(p for p in base.rglob("*") if p.is_file()):
        rel = path.relative_to(root).as_posix()
        if rel.startswith("lib/") or rel.startswith("out/") or rel.startswith("cache/"):
            continue
        out[rel] = chameleon.sha256_file(path)
    return out


# --------------------------------------------------------------------------- assembly


def clone_dvd(target: Path, depth_shallow: bool = True) -> Path:
    if (target / ".git").is_dir():
        log(f"reusing existing checkout at {target}")
    else:
        target.parent.mkdir(parents=True, exist_ok=True)
        log(f"cloning {DVD_REMOTE}@{DVD_TAG} into {target}")
        subprocess.run(
            ["git", "clone", "--depth", "1", "--branch", DVD_TAG, "--shallow-submodules", DVD_REMOTE, str(target)],
            check=True,
        )
    proc = subprocess.run(["git", "-C", str(target), "submodule", "update", "--init", "--depth", "1"],
                          capture_output=True, text=True)
    if proc.returncode != 0:
        die(f"git submodule update failed: {proc.stderr.strip()}")
    return target


def parse_remappings(text: str) -> list[tuple[str, str]]:
    out: list[tuple[str, str]] = []
    for raw in text.splitlines():
        line = raw.split("#", 1)[0].strip()
        if "=" in line:
            prefix, target = line.split("=", 1)
            if prefix.startswith("-") or ":" in prefix:
                continue
            out.append((prefix, target))
    return out


def lib_name(target: str) -> str | None:
    parts = [p for p in target.split("/") if p]
    return parts[1] if len(parts) >= 2 and parts[0] == "lib" else None


def reachable_libs(project: Path, remappings: list[tuple[str, str]], seeds: set[str]) -> set[str]:
    """Close the set of used ``lib/<name>`` directories over imports (fixpoint)."""
    included = set(seeds)
    changed = True
    scanned: set[Path] = set()
    while changed:
        changed = False
        files: list[Path] = []
        for d in ("src", "test"):
            if (project / d).is_dir():
                files += [p for p in (project / d).rglob("*.sol") if p.is_file()]
        for name in included:
            lib_dir = project / "lib" / name
            if lib_dir.is_dir():
                files += [p for p in lib_dir.rglob("*.sol") if p.is_file()]
        for path in files:
            if path in scanned:
                continue
            scanned.add(path)
            text = path.read_text(encoding="utf-8", errors="replace")
            for spec in IMPORT_RE.findall(text):
                target = chameleon.resolve_import(spec, path, project, remappings)
                if target is None:
                    continue
                try:
                    rel = target.resolve().relative_to(project.resolve())
                except ValueError:
                    continue
                parts = rel.parts
                if len(parts) >= 2 and parts[0] == "lib" and parts[1] not in included:
                    included.add(parts[1])
                    changed = True
    return included


def assemble_raw(case: dict, case_dir: Path, raw: Path, dvd: Path) -> None:
    if raw.exists():
        shutil.rmtree(raw)
    raw.mkdir(parents=True)
    (raw / "foundry.toml").write_text(FOUNDRY_TOML)
    (raw / ".gitignore").write_text(GITIGNORE)
    remappings = parse_remappings((dvd / "remappings.txt").read_text() if (dvd / "remappings.txt").is_file() else "")

    # 1. project sources + tests
    if case["source"] == "dvd":
        challenge = dvd / "src" / case["dvd_dir"]
        if not challenge.is_dir():
            die(f"challenge directory {challenge} does not exist")
        dst = raw / "src" / case["dvd_dir"]
        dst.mkdir(parents=True)
        for sol in sorted(challenge.glob("*.sol")):
            shutil.copy2(sol, dst / sol.name)
    else:
        copytree(case_dir / "src", raw / "src")

    for key, dest in (("exploit", "test/exploit"), ("regression", "test/regression"), ("support", "test/utils")):
        for rel in case.get(key, []):
            target = raw / dest / Path(rel).name
            target.parent.mkdir(parents=True, exist_ok=True)
            shutil.copy2(case_dir / rel, target)

    # 2. shared contracts (e.g. the challenge-wide token): copy every project source that is
    #    reachable from the challenge directory or from the tests, keeping its relative layout
    (raw / "lib").mkdir()
    if case["source"] == "dvd":
        pending = [p for p in (raw / "test").rglob("*.sol") if p.is_file()]
        while pending:
            path = pending.pop()
            origin = dvd / path.relative_to(raw)  # same layout in the upstream tree
            for spec in IMPORT_RE.findall(path.read_text(encoding="utf-8", errors="replace")):
                target = chameleon.resolve_import(spec, origin, dvd, remappings)
                if target is None:
                    continue
                try:
                    rel = target.relative_to((dvd / "src").resolve())
                except ValueError:
                    continue  # third-party import, handled by the lib pass below
                dest = raw / "src" / rel
                if dest.exists():
                    continue
                dest.parent.mkdir(parents=True, exist_ok=True)
                shutil.copy2(target, dest)
                pending.append(dest)

    # 3. libs: declared seeds, then everything reachable
    included = reachable_libs(raw, remappings, set(case["libs"]))
    for name in sorted(included):
        src = dvd / "lib" / name
        if not src.is_dir():
            die(f"lib/{name} is required by case {case['case_id']} but is missing from the checkout (run with submodules)")
        copytree(src, raw / "lib" / name)

    lines = [f"{prefix}={target}" for prefix, target in remappings if lib_name(target) in included]
    (raw / "remappings.txt").write_text("\n".join(lines) + "\n")
    case["_included_libs"] = sorted(included)


# --------------------------------------------------------------------------- oracle


def locate_contract_file(root: Path, contract: str) -> Path | None:
    rx = re.compile(rf"\b(?:contract|interface|library)\s+{re.escape(contract)}\b")
    for path in sorted((root / "src").rglob("*.sol")):
        if rx.search(path.read_text(encoding="utf-8", errors="replace")):
            return path
    return None


def build_oracle(case: dict, raw: Path, obf: Path, mapping: dict) -> dict:
    anchors = []
    for rc in case.get("root_causes", []):
        contract = mapping["types"].get(rc["contract"], rc["contract"])
        function = mapping["members"].get(rc["function"], rc["function"])
        path = locate_contract_file(obf, contract)
        entry = {
            "contract": contract,
            "function": function,
            "original": {"contract": rc["contract"], "function": rc["function"]},
        }
        if path is not None:
            rel = path.relative_to(obf).as_posix()
            rng = chameleon.find_function_range(path.read_text(encoding="utf-8"), contract, function)
            entry["file"] = rel
            if rng:
                entry["line_start"], entry["line_end"] = rng
        anchors.append(entry)

    relocated = mapping["files"].values()
    exploit_tests = sorted(name for name in relocated if name.startswith("test/exploit/"))
    regression_tests = sorted(name for name in relocated if name.startswith("test/regression/"))
    return {
        "schema_version": 1,
        "case_id": case["case_id"],
        "label": case["label"],
        "mechanism": case["mechanism"],
        "severity": case.get("severity"),
        "title": case["title"],
        "summary": case["summary"],
        "root_causes": anchors,
        "hardening": case.get("hardening", []),
        "exploit_tests": exploit_tests,
        "regression_tests": regression_tests,
        "included_libs": case.get("_included_libs", []),
    }


# --------------------------------------------------------------------------- pipeline


def build_case(case_path: Path, out: Path, dvd: Path, validate: bool) -> dict:
    case = json.loads(case_path.read_text())
    case_id = case["case_id"]
    case_dir = case_path.parent
    case_out = out / case_id
    if case_out.exists():
        shutil.rmtree(case_out)
    work = case_out.parent / f".build-{case_id}"
    if work.exists():
        shutil.rmtree(work)
    raw = work / "raw"
    log(f"[{case_id}] assembling raw project")
    assemble_raw(case, case_dir, raw, dvd)

    if validate:
        proc = run([forge_path(), "build"], raw)
        if proc.returncode != 0:
            die(f"[{case_id}] raw project does not compile:\n{proc.stdout[-3000:]}\n{proc.stderr[-3000:]}")
        code, passed, failed, output = forge_test(raw)
        if code != 0 or failed or passed == 0:
            die(f"[{case_id}] raw tests failed (exit {code}, {passed} passed, {failed} failed):\n{output[-4000:]}")
        log(f"[{case_id}] raw tests green: {passed} passed")

    log(f"[{case_id}] obfuscating (seed {OBFUSCATION_SEED})")
    obf = work / "obf"
    mapping = chameleon.obfuscate_project(raw, obf, OBFUSCATION_SEED)

    if validate:
        proc = run([forge_path(), "build"], obf)
        if proc.returncode != 0:
            die(f"[{case_id}] obfuscated project does not compile:\n{proc.stdout[-3000:]}\n{proc.stderr[-3000:]}")
        code, passed, failed, output = forge_test(obf, "test/regression/*")
        if code != 0 or failed or passed == 0:
            die(f"[{case_id}] obfuscated regression suite failed:\n{output[-4000:]}")
        if case["label"] == "vulnerable":
            code, passed, failed, output = forge_test(obf, "test/exploit/*")
            if code != 0 or failed or passed == 0:
                die(f"[{case_id}] obfuscated exploit no longer succeeds:\n{output[-4000:]}")
        log(f"[{case_id}] obfuscated tests green: regression {passed} passed")

    # the proofs above left build artefacts behind; the workspace must start pristine
    for artefact in ("out", "cache"):
        shutil.rmtree(obf / artefact, ignore_errors=True)

    # split: workspace (agent-visible) vs oracle (verifier-only)
    workspace = case_out / "workspace"
    oracle = case_out / "oracle"
    workspace.mkdir(parents=True)
    oracle.mkdir(parents=True)
    for item in sorted(obf.iterdir()):
        if item.name == "test":
            continue
        shutil.move(str(item), workspace / item.name)
    (workspace / "test").mkdir()
    for sub in ("regression", "utils"):
        if (obf / "test" / sub).is_dir():
            shutil.move(str(obf / "test" / sub), workspace / "test" / sub)
    if (obf / "test" / "exploit").is_dir():
        shutil.move(str(obf / "test" / "exploit"), oracle / "exploit")
    shutil.rmtree(work, ignore_errors=True)

    oracle_doc = build_oracle(case, raw, workspace, mapping)
    oracle_doc["workspace_sha256"] = sha256_tree(workspace, "src") | sha256_tree(workspace, "test")
    (oracle / "case.json").write_text(json.dumps(oracle_doc, indent=2, sort_keys=True) + "\n")
    (oracle / "rename_map.json").write_text(json.dumps(mapping, indent=2, sort_keys=True) + "\n")
    return oracle_doc


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("--local-repo", type=Path, help="offline checkout of the upstream repo (skips clone)")
    parser.add_argument("--out", type=Path, default=DEFAULT_CACHE / "bench", help="benchmark output directory")
    parser.add_argument("--only", help="comma separated case ids (default: all ten)")
    parser.add_argument("--no-validate", action="store_true", help="skip forge build/test proofs (debug only)")
    parser.add_argument(
        "--keep-comment-lines",
        action="store_true",
        help="blank comments in place instead of removing their lines (legacy layout; only to "
        "rebuild a case in the layout an earlier run used)",
    )
    args = parser.parse_args(argv)

    cases = sorted(p for p in list(DVD_CASES.glob("*/case.json")) + list(NEGATIVE_CASES.glob("*/case.json")) if p.is_file())
    if args.only:
        wanted = {s.strip() for s in args.only.split(",") if s.strip()}
        cases = [p for p in cases if json.loads(p.read_text())["case_id"] in wanted]
        missing = wanted - {json.loads(p.read_text())["case_id"] for p in cases}
        if missing:
            die(f"unknown case ids: {sorted(missing)}")
    if not cases:
        die("no cases found")

    chameleon.KEEP_COMMENT_LINES = args.keep_comment_lines

    dvd = args.local_repo if args.local_repo else DEFAULT_CACHE / "damn-vulnerable-defi"
    dvd = clone_dvd(dvd)
    if not (dvd / "src").is_dir():
        die(f"{dvd} does not look like a Damn Vulnerable DeFi checkout")
    args.out.mkdir(parents=True, exist_ok=True)

    built = []
    for case_path in cases:
        built.append(build_case(case_path, args.out, dvd, not args.no_validate))
    manifest_path = args.out / "manifest.json"
    previous = {}
    if args.only and manifest_path.is_file():
        previous = {entry["case_id"]: entry for entry in json.loads(manifest_path.read_text()).get("cases", [])}
    for doc in built:
        previous[doc["case_id"]] = {
            "case_id": doc["case_id"],
            "label": doc["label"],
            "mechanism": doc["mechanism"],
            "exploit_tests": doc["exploit_tests"],
            "workspace_sha256": doc["workspace_sha256"],
        }
    manifest_path.write_text(json.dumps({
        "dvd_tag": DVD_TAG,
        "obfuscation_seed": OBFUSCATION_SEED,
        "cases": [previous[key] for key in sorted(previous)],
    }, indent=2, sort_keys=True) + "\n")
    log(f"built {len(built)} cases into {args.out}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
