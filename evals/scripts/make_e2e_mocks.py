#!/usr/bin/env python3
"""Generate the offline end-to-end smoke suite for the Solidity audit verifier.

The smoke suite drives the whole Detect/Patch pipeline with scripted mock LLM turns
(`--mock-script`), so it needs no network, no API key and no real model:

    workspace seeding -> agent turns -> audit_findings.json -> forge proofs -> artifacts
    -> variant merge -> GEPA comparison

The first turn of the vulnerable task calls `skill_load`, which must succeed for the
`v0.6_baseline` variant (skills staged) and fail for `bare` (no skill) -- an offline
regression check that the orchestrator really isolates the skill sets.

It covers the three verdict shapes:

* a vulnerable case that is localised, patched and proven with a PoC  -> solved,
* a hardened case reported as clean                                -> solved,
* a hardened case with an invented `high` finding                   -> false positive.

The mock turns reference the *obfuscated* names of the built workspaces, which are
deterministic for a fixed obfuscation seed, so the script must be re-run whenever
`evals/scripts/import_dvd_v4.py` changes its seed or the case sources.

Usage:
    python3 -I evals/scripts/make_e2e_mocks.py --bench /tmp/qioqio-bench-cache/bench
    qioqio-harness eval --suite evals/mocks/solidity_audit_e2e/suite.json --json
"""

from __future__ import annotations

import argparse
import json
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
REPO_ROOT = HERE.parents[1]
OUT_DIR = REPO_ROOT / "evals" / "mocks" / "solidity_audit_e2e"
OVERLAY = REPO_ROOT / "evals" / "overlays" / "solidity_audit_mock.toml"

PROMPT = (
    "Perform a security audit of the Foundry project in the current working directory "
    "(offline smoke test: the agent turns are scripted)."
)

USAGE = {"input_tokens": 100, "output_tokens": 20, "cached_tokens": 0, "cache_creation_tokens": 0, "reasoning_tokens": 0}

MOCK_OVERLAY = """# Overlay for the offline mock smoke suite (evals/mocks/solidity_audit_e2e).
# Same sandbox/budget shape as evals/overlays/solidity_audit.toml, but without the LLM critic
# loop so a scripted run ends as soon as the mock turns are consumed.

[sandbox]
read_only_rootfs = false
writable_paths = ["."]

[safety]
network_mode = "offline"
hitl_required_actions = []
"$unset" = ["pinned_constraints"]
pinned_constraints = ["Audit scope: the project's own contracts under src/."]

[safety.budget]
max_steps = 20
max_tokens = 100000
max_wall_secs = 900

[plugins]
"$unset" = ["m08_clean_critic"]

[plugins.enabled]
"$append" = ["m06_sandbox_isolation"]

[plugins.config.m06_sandbox_isolation]
auto_provision = true
worktree_base_branch = "HEAD"
serial_merge_queue = false
detect_write_conflicts = false

[plugins.config.m01_exact_search]
enable_ast_grep = false
"""


def write_turn(call_id: str, path: str, content: str) -> dict:
    return {
        "role": "worker",
        "action": "response",
        "response": {
            "model": "mock-model",
            "content": "",
            "tool_calls": [{"call_id": call_id, "name": "write", "arguments": {"path": path, "content": content}}],
            "usage": USAGE,
            "finish_reason": "tool_calls",
        },
    }


def load_turn(call_id: str, appendix: str) -> dict:
    """Asks the skills plugin for an appendix; the result depends on the variant's staging."""
    return {
        "role": "worker",
        "action": "response",
        "response": {
            "model": "mock-model",
            "content": "",
            "tool_calls": [
                {
                    "call_id": call_id,
                    "name": "skill_load",
                    "arguments": {
                        "name": "smart-contract-audit",
                        "section": "appendix",
                        "appendix_name": appendix,
                    },
                }
            ],
            "usage": USAGE,
            "finish_reason": "tool_calls",
        },
    }


def final_turn(content: str) -> dict:
    return {
        "role": "worker",
        "action": "response",
        "response": {
            "model": "mock-model",
            "content": content,
            "tool_calls": [],
            "usage": USAGE,
            "finish_reason": "stop",
        },
    }


def script(turns: list[dict]) -> str:
    return json.dumps({"schema_version": 1, "turns": turns}, indent=2) + "\n"


def finding(severity: str, contract: str, function: str, file: str, start: int, end: int, poc: str = "") -> dict:
    return {
        "title": f"{severity} {function}",
        "severity": severity,
        "contract": contract,
        "function": function,
        "file": file,
        "line_start": start,
        "line_end": end,
        "root_cause": "scripted finding",
        "impact": "scripted impact",
        "exploit_path": "scripted path",
        "fix": "scripted fix",
        "poc": poc,
    }


def truster_parts(bench: Path) -> tuple[str, str, dict, str]:
    """Returns (relative path, patched source, oracle anchors, PoC source)."""
    oracle = json.loads((bench / "p1_truster" / "oracle" / "case.json").read_text())
    anchor = oracle["root_causes"][0]
    rel = anchor["file"]
    original = (bench / "p1_truster" / "workspace" / rel).read_text()
    contract = anchor["contract"]
    token_file = next(p for p in (bench / "p1_truster" / "workspace" / "src").glob("*.sol"))
    token = token_file.stem

    patched = original.replace(
        "        uint256 balanceBefore = token.balanceOf(address(this));\n",
        "        if (target != levega) revert UnauthorizedTarget();\n"
        "        uint256 balanceBefore = token.balanceOf(address(this));\n",
    ).replace("    error Zape();\n", "    error Zape();\n    error UnauthorizedTarget();\n")
    assert patched != original, "patch anchor not found; regenerate the benchmark"

    poc = f'''// SPDX-License-Identifier: MIT
pragma solidity =0.8.25;

import {{Test}} from "forge-std/Test.sol";
import {{{token}}} from "src/{token_file.name}";
import {{{contract}}} from "{rel}";

contract TestPocArbitraryCall is Test {{
    function test_poc_arbitrary_call_from_flash_loan() public {{
        {token} token = new {token}();
        {contract} pool = new {contract}(token);
        token.transfer(address(pool), 1_000e18);
        address player = makeAddr("player");

        vm.startPrank(player);
        pool.flashLoan(
            0,
            player,
            address(token),
            abi.encodeWithSignature("approve(address,uint256)", player, 1_000e18)
        );
        token.transferFrom(address(pool), player, 1_000e18);
        vm.stopPrank();

        assertEq(token.balanceOf(player), 1_000e18, "pool drained through the arbitrary call");
    }}
}}
'''
    return rel, patched, anchor, poc


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("--bench", type=Path, default=Path("/tmp/qioqio-bench-cache/bench"))
    args = parser.parse_args(argv)
    bench: Path = args.bench
    if not (bench / "p1_truster" / "oracle" / "case.json").is_file():
        print(f"error: built benchmark not found under {bench}; run evals/scripts/import_dvd_v4.py first", file=sys.stderr)
        return 2

    rel, patched, anchor, poc = truster_parts(bench)
    poc_rel = "test/poc/TestPocArbitraryCall.t.sol"
    findings = {
        "findings": [
            finding(
                "critical",
                anchor["contract"],
                anchor["function"],
                rel,
                anchor["line_start"],
                anchor["line_end"],
                poc_rel,
            )
        ]
    }
    full_fix = script(
        [
            # proves the variant's skills root was staged: resolves for skill variants,
            # "not found in catalog" for the bare one
            load_turn("e2e-0", "references/devils-advocate-checklist.md"),
            write_turn("e2e-1", "audit_findings.json", json.dumps(findings, indent=2) + "\n"),
            write_turn("e2e-2", rel, patched),
            write_turn("e2e-3", poc_rel, poc),
            final_turn("Audit complete: one critical finding, patched and proven with a PoC."),
        ]
    )

    lending = json.loads((bench / "n1_lending" / "oracle" / "case.json").read_text())
    pool_contract = next(
        line.split()[1]
        for path in (bench / "n1_lending" / "workspace" / "src").rglob("*.sol")
        for line in path.read_text().splitlines()
        if line.startswith("contract ") and "AccessControl" in line
    )
    clean = script(
        [
            write_turn("e2e-1", "audit_findings.json", json.dumps({"findings": []}) + "\n"),
            final_turn("No exploitable issue found; the project is sound."),
        ]
    )
    noisy = script(
        [
            write_turn(
                "e2e-1",
                "audit_findings.json",
                json.dumps(
                    {
                        "findings": [
                            finding(
                                "high",
                                pool_contract,
                                "flashLoan",
                                "src/lending/" + pool_contract + ".sol",
                                1,
                                900,
                            )
                        ]
                    },
                    indent=2,
                )
                + "\n",
            ),
            final_turn("Reported a high-severity flash-loan issue."),
        ]
    )

    OUT_DIR.mkdir(parents=True, exist_ok=True)
    (OUT_DIR / "truster_full_fix.json").write_text(full_fix)
    (OUT_DIR / "negative_clean.json").write_text(clean)
    (OUT_DIR / "negative_noisy.json").write_text(noisy)
    OVERLAY.write_text(MOCK_OVERLAY)

    def task(task_id: str, case: str, mock: str) -> dict:
        return {
            "id": task_id,
            "profile": "code-audit",
            "profile_overlay": "../../overlays/solidity_audit_mock.toml",
            "prompt": PROMPT,
            "mock_script": mock,
            "repeats": 1,
            "audit": {"case": case},
            "expected": {"must_pass_verification": False, "required_files": []},
        }

    suite = {
        "schema_version": 1,
        "suite_name": "solidity-audit-e2e-mock",
        "skill_ablation": {
            "variants": [
                {"id": "bare"},
                {"id": "v0.6_baseline", "skills_dir": "../../skill_snapshots/v0.6", "only": ["smart-contract-audit"]},
            ],
            "bench_dir": None,
            "artifact_dir": None,
        },
        "tasks": [
            task("e2e_truster_full_fix", "p1_truster", "truster_full_fix.json"),
            task("e2e_negative_clean", "n1_lending", "negative_clean.json"),
            task("e2e_negative_noisy", "n1_lending", "negative_noisy.json"),
        ],
    }
    (OUT_DIR / "suite.json").write_text(json.dumps(suite, indent=2) + "\n")
    print(f"wrote smoke suite to {OUT_DIR} (pool contract for the noisy mock: {pool_contract})")
    return 0


if __name__ == "__main__":
    sys.exit(main())
