#!/usr/bin/env python3
"""Unit and bidirectional qioqio-harness interoperability tests for openfact_pack.py."""

from __future__ import annotations

import io
import json
import os
import subprocess
import sys
import tempfile
import unittest
from contextlib import redirect_stdout
from pathlib import Path

SCRIPT_DIR = Path(__file__).resolve().parent
REPO_ROOT = SCRIPT_DIR.parents[2]
sys.path.insert(0, str(SCRIPT_DIR))

import openfact_pack as ofp  # noqa: E402


def _find_qioqio_harness() -> Path | None:
    candidates = [
        Path("/data/cargo-target/qioqio-harness/release/qioqio-harness"),
        REPO_ROOT / "target/release/qioqio-harness",
        REPO_ROOT / "target/debug/qioqio-harness",
    ]
    for c in candidates:
        if c.is_file() and os.access(c, os.X_OK):
            return c
    return None


class OpenFactPackTests(unittest.TestCase):
    def _run_cli(self, argv: list[str]) -> tuple[int, dict]:
        buf = io.StringIO()
        with redirect_stdout(buf):
            rc = ofp.main(argv)
        raw = buf.getvalue().strip()
        return rc, (json.loads(raw) if raw.startswith("{") else {"raw": raw})

    def test_content_sha256_matches_rust_seed_pack_bit_for_bit(self) -> None:
        bench_dir = Path(os.environ.get("QIOQIO_BENCH_DIR") or (REPO_ROOT.parent / "qioqio-bench"))
        seed_dir = bench_dir / "tsec/seed-facts"
        if not (seed_dir / "facts.jsonl").is_file():
            self.skipTest("seed-facts fixture not present")
        pack = ofp.read_pack(seed_dir, verify_checksums=True)
        self.assertGreaterEqual(len(pack["facts"]), 19)
        for fact in pack["facts"]:
            recomputed = ofp.compute_content_sha256(
                vault=fact["vault"],
                kind=fact["kind"],
                title=fact["title"],
                claim=fact["claim"],
                excerpt=fact.get("excerpt"),
                surface=fact.get("surface") or "",
                scope=fact.get("scope") or {},
                tested_scope=fact.get("tested_scope"),
                untested_gap=fact.get("untested_gap"),
            )
            self.assertEqual(
                recomputed,
                fact["content_sha256"],
                f"content_sha256 drift on Rust fact {fact['id']} ({fact['surface']})",
            )

    def test_epistemic_gates_and_curation_lifecycle(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            pack_dir = Path(td) / "work-pack"
            rc, init_out = self._run_cli(["init", str(pack_dir), "--vault", "global", "--publisher", "ext-agent"])
            self.assertEqual(rc, 0)
            self.assertEqual(init_out["status"], "initialized")

            # 1. Anti-self-coronation: agent --verified without --human/--host-verified caps at observed
            rc, add_out = self._run_cli(
                [
                    "add",
                    str(pack_dir),
                    "--vault",
                    "global",
                    "--visibility",
                    "shareable",
                    "--kind",
                    "mechanism",
                    "--surface",
                    "http::multipart::bare_cr_differential",
                    "--component",
                    "proxy / wsgi",
                    "--title",
                    "Bare CR line terminator differential",
                    "--claim",
                    "Proxies may treat bare CR as a header terminator while downstream WSGI expects CRLF.",
                    "--evidence-locator",
                    "repro:bare_cr.py",
                    "--verified",
                    "--model",
                    "claude-sonnet",
                    "--role",
                    "research",
                    "--tag",
                    "http",
                ]
            )
            self.assertEqual(rc, 0)
            fact1 = add_out["fact"]
            self.assertEqual(fact1["verification_status"], "observed")
            self.assertTrue(any("anti-self-coronation" in n for n in add_out["notes"]))
            self.assertEqual(fact1["surface_root"], "http")

            # 2. Anti-false-disproof: negative_finding without tested_scope/untested_gap fails closed
            rc_bad, _ = self._run_cli(
                [
                    "add",
                    str(pack_dir),
                    "--kind",
                    "negative_finding",
                    "--title",
                    "Bad negative",
                    "--claim",
                    "Missing scope",
                ]
            )
            self.assertEqual(rc_bad, 1)

            # 3. Valid negative_finding succeeds with bounded_sample proof
            rc_neg, neg_out = self._run_cli(
                [
                    "add",
                    str(pack_dir),
                    "--vault",
                    "global",
                    "--visibility",
                    "shareable",
                    "--kind",
                    "negative_finding",
                    "--surface",
                    "acme::auth::reset_token",
                    "--title",
                    "Reset token uses 256-bit CSPRNG",
                    "--claim",
                    "Direct brute-force prediction is infeasible.",
                    "--tested-scope",
                    "Reviewed random_bytes(32) call in reset.php",
                    "--untested-gap",
                    "Did not test Host-header injection on reset links",
                    "--evidence-locator",
                    "src/reset.php:42",
                    "--host-verified",
                    "--verified",
                ]
            )
            self.assertEqual(rc_neg, 0)
            fact2 = neg_out["fact"]
            self.assertEqual(fact2["verification_status"], "verified")
            self.assertEqual(fact2["closure_proof"], "bounded_sample")

            # 4. Revise + link edge
            rc_rev, rev_out = self._run_cli(
                [
                    "revise",
                    str(pack_dir),
                    fact1["id"],
                    "--action",
                    "update_claim",
                    "--new-claim",
                    "Refined claim: verified across nginx + gunicorn.",
                    "--reason",
                    "Added gunicorn test",
                    "--mark-verified",
                    "--human",
                ]
            )
            self.assertEqual(rc_rev, 0)
            self.assertEqual(rev_out["fact"]["revision"], 2)
            self.assertEqual(rev_out["fact"]["verification_status"], "verified")

            rc_edge, _ = self._run_cli(
                [
                    "revise",
                    str(pack_dir),
                    fact1["id"],
                    "--action",
                    "link_edge",
                    "--target-id",
                    fact2["id"],
                    "--relation-kind",
                    "related_to",
                    "--reason",
                    "Same engagement web stack",
                ]
            )
            self.assertEqual(rc_edge, 0)

            # 5. Search works by query & surface prefix
            rc_s, s_out = self._run_cli(["search", str(pack_dir), "--query", "gunicorn", "--surface", "http::", "--json"])
            self.assertEqual(rc_s, 0)
            self.assertEqual(s_out["total_matched"], 1)
            self.assertEqual(s_out["facts"][0]["id"], fact1["id"])

            # 6. Verify passes cleanly
            rc_v, v_out = self._run_cli(["verify", str(pack_dir)])
            self.assertEqual(rc_v, 0)
            self.assertTrue(v_out["ok"])
            self.assertEqual(v_out["errors"], [])

    def test_export_redaction_and_verify_hygiene(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            pack_dir = Path(td) / "raw-pack"
            out_dir = Path(td) / "dist-dir"
            self._run_cli(
                [
                    "add",
                    str(pack_dir),
                    "--vault",
                    "global",
                    "--visibility",
                    "shareable",
                    "--title",
                    "Leaked secret check",
                    "--claim",
                    "Saw token sk-ant-abcdefghijklmnop1234 and path /home/alice/work/test.py",
                ]
            )
            # Raw pack fails verify due to unredacted secret
            rc_raw_v, raw_v = self._run_cli(["verify", str(pack_dir)])
            self.assertEqual(rc_raw_v, 1)
            self.assertTrue(any("unredacted secret" in e for e in raw_v["errors"]))

            # Export applies mandatory redaction
            rc_exp, exp_out = self._run_cli(
                ["export", str(pack_dir), "--out", str(out_dir), "--format", "dir", "--summary-md"]
            )
            self.assertEqual(rc_exp, 0)
            rr = exp_out["manifest"]["redaction_report"]
            self.assertEqual(rr["secrets_redacted"], 1)
            self.assertEqual(rr["local_paths_redacted"], 1)

            rc_clean_v, clean_v = self._run_cli(["verify", str(out_dir)])
            self.assertEqual(rc_clean_v, 0)
            self.assertTrue(clean_v["ok"])

    def test_bidirectional_roundtrip_with_qioqio_harness_cli(self) -> None:
        harness = _find_qioqio_harness()
        if harness is None:
            self.skipTest("prebuilt qioqio-harness binary not found")

        with tempfile.TemporaryDirectory() as td:
            td_path = Path(td)
            py_work = td_path / "py-work"
            py_dist_dir = td_path / "py-dist-dir"
            py_dist_tgz = td_path / "py-dist.ofpack.tar.gz"
            rust_facts_dir = td_path / "rust-facts"
            rust_reexport_tgz = td_path / "rust-reexport.ofpack.tar.gz"

            # 1. External agent authors facts + evidence + relation edge via openfact_pack.py
            rc1, a1 = self._run_cli(
                [
                    "add",
                    str(py_work),
                    "--vault",
                    "global",
                    "--visibility",
                    "shareable",
                    "--kind",
                    "mechanism",
                    "--aspect",
                    "runtime_and_trace",
                    "--surface",
                    "docker_net::bridge_dns::service_hostname",
                    "--component",
                    "Docker DNS",
                    "--title",
                    "Bridge containers resolve siblings via embedded DNS",
                    "--claim",
                    "Internal database containers resolve by compose service hostname inside the bridge network.",
                    "--evidence-kind",
                    "reproduction_run",
                    "--evidence-locator",
                    "docker:compose:dns_check",
                    "--host-verified",
                    "--verified",
                    "--model",
                    "external-agent",
                    "--role",
                    "research",
                    "--tag",
                    "docker",
                ]
            )
            self.assertEqual(rc1, 0)
            rc2, a2 = self._run_cli(
                [
                    "add",
                    str(py_work),
                    "--vault",
                    "global",
                    "--visibility",
                    "shareable",
                    "--kind",
                    "negative_finding",
                    "--surface",
                    "docker_net::vpn::bridge_subnet_routing",
                    "--title",
                    "External VPN lacks direct route to internal DB bridge",
                    "--claim",
                    "Direct TCP probes to internal DB bridge IPs fail from external VPN clients.",
                    "--tested-scope",
                    "TCP connect checks to internal bridge ports from VPN interface",
                    "--untested-gap",
                    "Did not test pivoting from an in-bridge container host",
                    "--evidence-locator",
                    "trace:vpn_route_check",
                    "--human",
                    "--verified",
                ]
            )
            self.assertEqual(rc2, 0)
            self._run_cli(
                [
                    "revise",
                    str(py_work),
                    a1["fact"]["id"],
                    "--action",
                    "link_edge",
                    "--target-id",
                    a2["fact"]["id"],
                    "--relation-kind",
                    "enables",
                    "--reason",
                    "Pivoting inside bridge bypasses external VPN isolation",
                ]
            )

            # 2. Export BOTH dir and POSIX USTAR .ofpack.tar.gz
            self.assertEqual(
                self._run_cli(
                    ["export", str(py_work), "--out", str(py_dist_dir), "--format", "dir", "--summary-md"]
                )[0],
                0,
            )
            self.assertEqual(
                self._run_cli(
                    ["export", str(py_work), "--out", str(py_dist_tgz), "--format", "archive", "--summary-md"]
                )[0],
                0,
            )
            self.assertEqual(self._run_cli(["verify", str(py_dist_tgz)])[0], 0)

            # 3. Real `qioqio-harness fact import` imports Python-generated .ofpack.tar.gz!
            proc_imp = subprocess.run(
                [str(harness), "fact", "--facts-dir", str(rust_facts_dir), "import", str(py_dist_tgz), "--json"],
                capture_output=True,
                text=True,
                check=False,
            )
            self.assertEqual(proc_imp.returncode, 0, proc_imp.stderr)
            imp_json = json.loads(proc_imp.stdout)
            self.assertEqual(imp_json["facts_inserted"], 2)
            self.assertEqual(imp_json["evidence_inserted"], 2)
            self.assertEqual(imp_json["edges_inserted"], 1)

            # 4. Real `qioqio-harness fact import` idempotently skips re-import of dir form!
            proc_imp2 = subprocess.run(
                [str(harness), "fact", "--facts-dir", str(rust_facts_dir), "import", str(py_dist_dir), "--json"],
                capture_output=True,
                text=True,
                check=False,
            )
            self.assertEqual(proc_imp2.returncode, 0, proc_imp2.stderr)
            imp2_json = json.loads(proc_imp2.stdout)
            self.assertEqual(imp2_json["facts_inserted"], 0)
            self.assertEqual(imp2_json["facts_skipped_identical"], 2)

            # 5. Real `qioqio-harness fact search` finds Python-authored facts via FTS5!
            proc_search = subprocess.run(
                [str(harness), "fact", "--facts-dir", str(rust_facts_dir), "search", "embedded DNS", "--json"],
                capture_output=True,
                text=True,
                check=False,
            )
            self.assertEqual(proc_search.returncode, 0, proc_search.stderr)
            self.assertIn(a1["fact"]["id"], proc_search.stdout)

            # 6. Reverse direction: `qioqio-harness fact export --format archive` -> Python verify + search!
            proc_exp = subprocess.run(
                [
                    str(harness),
                    "fact",
                    "--facts-dir",
                    str(rust_facts_dir),
                    "export",
                    "--vault",
                    "global",
                    "--format",
                    "archive",
                    "--summary-md",
                    "--out",
                    str(rust_reexport_tgz),
                    "--json",
                ],
                capture_output=True,
                text=True,
                check=False,
            )
            self.assertEqual(proc_exp.returncode, 0, proc_exp.stderr)
            rc_ver, ver_out = self._run_cli(["verify", str(rust_reexport_tgz)])
            self.assertEqual(rc_ver, 0, ver_out)
            self.assertEqual(ver_out["record_counts"]["facts"], 2)
            rc_ps, ps_out = self._run_cli(["search", str(rust_reexport_tgz), "--query", "bridge", "--json"])
            self.assertEqual(rc_ps, 0)
            self.assertEqual(ps_out["total_matched"], 2)


if __name__ == "__main__":
    unittest.main()
