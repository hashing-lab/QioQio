#!/usr/bin/env python3
"""Unit tests for scripts/audit_code_size.py anti-patch diff auditing."""

from __future__ import annotations

import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

SCRIPTS_DIR = Path(__file__).resolve().parent.parent
if str(SCRIPTS_DIR) not in sys.path:
    sys.path.insert(0, str(SCRIPTS_DIR))

import audit_code_size as acs  # noqa: E402


def _git(repo: Path, *args: str) -> None:
    subprocess.run(
        ["git", "-C", str(repo), *args],
        check=True,
        capture_output=True,
        text=True,
    )


class AuditCodeSizeTests(unittest.TestCase):
    def test_classify_file_recognizes_tests_prefix(self) -> None:
        self.assertEqual(
            acs.classify_file(Path("crates/cli/src/wiring/tests_cyber_invariance.rs")),
            "standalone_test",
        )
        self.assertEqual(
            acs.classify_file(Path("crates/plugins/src/m17_radix_control/endpoint_map.rs")),
            "production",
        )

    def test_find_long_functions_only_flags_over_threshold(self) -> None:
        short_fn = ["fn small() {"] + ["    let _ = 1;"] * 10 + ["}"]
        long_fn = ["pub fn huge() {"] + ["    let _ = 2;"] * 155 + ["}"]
        hits = acs.find_long_functions(short_fn + long_fn, threshold=150)
        self.assertEqual(len(hits), 1)
        self.assertEqual(hits[0][0], "huge")
        self.assertEqual(hits[0][1], len(short_fn) + 1)

    def test_audit_diff_detects_patch_smell_and_ignores_untouched_long_fn(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            repo = Path(tmp)
            _git(repo, "init")
            _git(repo, "config", "user.email", "test@example.com")
            _git(repo, "config", "user.name", "Test")

            big_file = repo / "crates/alpha/src/big.rs"
            big_file.parent.mkdir(parents=True, exist_ok=True)
            untouched_long = ["fn legacy_long() {"] + ["    let _ = 1;"] * 160 + ["}"]
            filler = [f"fn f{i}() {{}}" for i in range(900)]
            big_file.write_text("\n".join(untouched_long + filler) + "\n", encoding="utf-8")

            _git(repo, "add", ".")
            _git(repo, "commit", "-m", "init")

            # Append 70 small lines without touching legacy_long()
            extra = [f"fn extra{i}() {{}}" for i in range(70)]
            big_file.write_text(
                "\n".join(untouched_long + filler + extra) + "\n", encoding="utf-8"
            )

            smells, _ = acs.audit_diff(repo, None)
            self.assertTrue(any("[PATCH-SMELL]" in s for s in smells), smells)
            self.assertFalse(any("legacy_long" in s for s in smells), smells)

    def test_audit_diff_detects_multi_crate_scope_mix(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            repo = Path(tmp)
            _git(repo, "init")
            _git(repo, "config", "user.email", "test@example.com")
            _git(repo, "config", "user.name", "Test")

            for name in ("alpha", "beta", "gamma"):
                p = repo / f"crates/{name}/src/lib.rs"
                p.parent.mkdir(parents=True, exist_ok=True)
                p.write_text("pub fn v() -> u32 { 1 }\n", encoding="utf-8")
            _git(repo, "add", ".")
            _git(repo, "commit", "-m", "init")

            for name in ("alpha", "beta", "gamma"):
                p = repo / f"crates/{name}/src/lib.rs"
                p.write_text("pub fn v() -> u32 { 2 }\n", encoding="utf-8")

            smells, _ = acs.audit_diff(repo, None)
            self.assertTrue(any("[SCOPE-MIX]" in s for s in smells), smells)


if __name__ == "__main__":
    unittest.main()
