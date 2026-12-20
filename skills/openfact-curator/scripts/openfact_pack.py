#!/usr/bin/env python3
"""Zero-dependency standalone OpenFact Pack v1.0 CLI (`openfact_pack.py`).

Lets ANY external AI agent (Claude Code, Codex, Cursor, Antigravity, Gemini CLI,
or custom research scripts) search, create, revise, verify, merge, and export
OpenFact v1.0 packs (Git directory OR POSIX USTAR `.ofpack.tar.gz`) that are
100% schema- and checksum-compatible with `qioqio-harness fact import/export`,
without requiring the Rust binary or any third-party Python packages.
"""

from __future__ import annotations

import argparse
import datetime as dt
import hashlib
import io
import json
import os
import re
import sys
import tarfile
import uuid
from pathlib import Path
from typing import Any

PACK_SCHEMA_VERSION = "1.0"
MAX_EXCERPT_BYTES = 4096

FILE_MANIFEST = "manifest.json"
FILE_FACTS = "facts.jsonl"
FILE_EVIDENCE = "evidence_refs.jsonl"
FILE_EDGES = "relation_edges.jsonl"
FILE_ALIASES = "entity_aliases.jsonl"
FILE_CURATIONS = "curation_log.jsonl"
FILE_SUMMARY = "SUMMARY.md"

PAYLOAD_FILES = (
    FILE_FACTS,
    FILE_EVIDENCE,
    FILE_EDGES,
    FILE_ALIASES,
    FILE_CURATIONS,
)

VALID_KINDS = ("invariant", "observation", "mechanism", "negative_finding", "hypothesis", "constraint")
VALID_ASPECTS = (
    "structure_and_surface",
    "state_and_identity",
    "dataflow_and_input",
    "computation_and_transform",
    "runtime_and_trace",
    "dependency_and_pivot",
)
VALID_VISIBILITIES = ("shareable", "internal", "private")
VALID_CLOSURE_PROOFS = ("bounded_sample", "structural_proof", "specification_proof")
VALID_EVIDENCE_KINDS = (
    "deterministic_check",
    "runtime_trace",
    "static_citation",
    "reproduction_run",
    "external_doc",
    "human_review",
)
VALID_RELATIONS = (
    "requires",
    "enables",
    "reaches",
    "contradicts",
    "supersedes",
    "derived_from",
    "related_to",
)
VALID_OUTCOMES = ("confirmed_positive", "confirmed_negative", "inconclusive", "env_error")

# Mirrors crates/facts/src/pack/redactor.rs DefaultPackRedactor
_SECRET_PATTERNS = (
    re.compile(r"-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----[\s\S]*?-----END [A-Z0-9 ]*PRIVATE KEY-----"),
    re.compile(r"\bsk-(?:proj-|ant-)?[A-Za-z0-9_-]{16,}\b"),
    re.compile(r"\bgh[pousr]_[A-Za-z0-9]{20,}\b"),
    re.compile(r"\bAKIA[0-9A-Z]{16}\b"),
    re.compile(r"\bxox[baprs]-[A-Za-z0-9-]{10,}\b"),
    re.compile(
        r"(?i)\b(?:bearer|authorization|api[_-]?key|secret[_-]?key|access[_-]?token)\s*[:=]\s*['\"]?[A-Za-z0-9._/+=-]{12,}['\"]?"
    ),
)
_LOCAL_PATH_PATTERNS = (
    re.compile(r"/home/[A-Za-z0-9._-]+/"),
    re.compile(r"/Users/[A-Za-z0-9._-]+/"),
    re.compile(r"(?i)[A-Z]:\\Users\\[A-Za-z0-9._-]+\\"),
)
_EPHEMERAL_IP_RE = re.compile(
    r"\b(?:10\.\d{1,3}\.\d{1,3}\.\d{1,3}|172\.(?:1[6-9]|2\d|3[01])\.\d{1,3}\.\d{1,3}|192\.168\.\d{1,3}\.\d{1,3})\b"
)


def utc_now_rfc3339() -> str:
    return dt.datetime.now(dt.timezone.utc).isoformat().replace("+00:00", "Z")


def sha256_hex(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def extract_surface_root(surface: str) -> str:
    """Mirrors crates/facts/src/surface.rs::parse_structural_path root extraction."""
    s = surface.strip()
    if not s:
        return ""
    if "://" in s:
        scheme, after = s.split("://", 1)
        if scheme and all(c.isalnum() or c in "+.-" for c in scheme):
            m = re.search(r"[/?#\s]", after)
            auth = after[: m.start()] if m else after
            return f"{scheme}://{auth}"
    if "::" in s:
        parts = [p for p in s.split("::") if p]
        if len(parts) >= 2:
            return parts[0]
    if "/" in s:
        leading = s.startswith("/")
        segs = [p for p in s.split("/") if p]
        if len(segs) >= 2:
            return f"/{segs[0]}" if leading else segs[0]
    if "@" in s:
        idx = s.find("@")
        if 0 < idx < len(s) - 1:
            return s[idx + 1 :]
    return s.split()[0]


def compute_content_sha256(
    *,
    vault: str,
    kind: str,
    title: str,
    claim: str,
    excerpt: str | None,
    surface: str,
    scope: dict[str, Any],
    tested_scope: str | None,
    untested_gap: str | None,
) -> str:
    """Bit-identical to crates/facts/src/epistemic.rs::compute_content_sha256."""
    canonical = {
        "vault": vault,
        "kind": kind,
        "title": title,
        "claim": claim,
        "excerpt": excerpt,
        "surface": surface,
        "scope": {
            "subject": str(scope.get("subject") or ""),
            "component": str(scope.get("component") or ""),
            "version_range": str(scope.get("version_range") or ""),
            "environment": str(scope.get("environment") or ""),
            "preconditions": list(scope.get("preconditions") or []),
            "attributes": dict(sorted((scope.get("attributes") or {}).items())),
        },
        "tested_scope": tested_scope,
        "untested_gap": untested_gap,
    }
    # Matches Rust serde_json (with workspace preserve_order enabled) field order bit-for-bit.
    encoded = json.dumps(canonical, sort_keys=False, separators=(",", ":"), ensure_ascii=False).encode("utf-8")
    return sha256_hex(encoded)


def redact_text(text: str, report: dict[str, int], *, scrub_local_paths: bool = True) -> str:
    if not text:
        return ""
    out = text
    touched = False
    for rx in _SECRET_PATTERNS:
        out, n = rx.subn("[REDACTED_SECRET]", out)
        if n > 0:
            report["secrets_redacted"] += n
            touched = True
    if scrub_local_paths:
        for rx in _LOCAL_PATH_PATTERNS:
            out, n = rx.subn("<LOCAL_HOME>/", out)
            if n > 0:
                report["local_paths_redacted"] += n
                touched = True
    if touched:
        report["fields_touched"] += 1
    return out


def redact_fact(fact: dict[str, Any], report: dict[str, int]) -> dict[str, Any]:
    out = json.loads(json.dumps(fact))
    for field in ("title", "claim", "surface", "tested_scope", "untested_gap", "wait_condition", "excerpt"):
        if isinstance(out.get(field), str):
            out[field] = redact_text(out[field], report)
    scope = out.get("scope")
    if isinstance(scope, dict):
        for sf in ("subject", "component", "version_range", "environment"):
            if isinstance(scope.get(sf), str):
                scope[sf] = redact_text(scope[sf], report)
        if isinstance(scope.get("preconditions"), list):
            scope["preconditions"] = [redact_text(str(x), report) for x in scope["preconditions"]]
        if isinstance(scope.get("attributes"), dict):
            scope["attributes"] = {str(k): redact_text(str(v), report) for k, v in scope["attributes"].items()}
    return out


def _encode_jsonl(records: list[dict[str, Any]]) -> bytes:
    if not records:
        return b""
    lines = [json.dumps(r, ensure_ascii=False, separators=(",", ":")) for r in records]
    return ("\n".join(lines) + "\n").encode("utf-8")


def _parse_jsonl(raw: bytes | None) -> list[dict[str, Any]]:
    if not raw:
        return []
    out: list[dict[str, Any]] = []
    for line in raw.decode("utf-8").splitlines():
        s = line.strip()
        if not s:
            continue
        obj = json.loads(s)
        if isinstance(obj, dict):
            out.append(obj)
    return out


def _sanitize_archive_path(raw: str) -> str:
    clean = raw.lstrip("./").rstrip("/")
    if not clean or clean.startswith("/") or "\\" in clean or any(seg in ("", ".", "..") for seg in clean.split("/")):
        raise ValueError(f"unsafe archive entry path: {raw!r}")
    return clean


def load_pack_files(pack_path: Path) -> dict[str, bytes]:
    if pack_path.is_dir():
        files: dict[str, bytes] = {}
        for name in (FILE_MANIFEST, *PAYLOAD_FILES, FILE_SUMMARY):
            fp = pack_path / name
            if fp.is_file():
                files[name] = fp.read_bytes()
        return files
    if pack_path.is_file():
        files = {}
        with tarfile.open(pack_path, mode="r:gz") as tf:
            for member in tf.getmembers():
                if member.isdir():
                    continue
                if not member.isreg():
                    raise ValueError(f"disallowed tar entry type for {member.name!r}")
                clean = _sanitize_archive_path(member.name)
                extracted = tf.extractfile(member)
                if extracted is not None:
                    files[clean] = extracted.read()
        return files
    raise FileNotFoundError(f"pack path does not exist: {pack_path}")


def read_pack(pack_path: Path, *, verify_checksums: bool = True) -> dict[str, Any]:
    files = load_pack_files(pack_path)
    if FILE_MANIFEST not in files:
        raise ValueError(f"missing {FILE_MANIFEST} in {pack_path}")
    manifest = json.loads(files[FILE_MANIFEST].decode("utf-8"))
    version = str(manifest.get("pack_schema_version") or "")
    if version != PACK_SCHEMA_VERSION:
        raise ValueError(f"unsupported pack_schema_version {version!r} (expected {PACK_SCHEMA_VERSION!r})")
    if verify_checksums:
        for fname, expected in (manifest.get("sha256_checksums") or {}).items():
            if fname not in files:
                raise ValueError(f"manifest references missing file {fname!r}")
            actual = sha256_hex(files[fname])
            if actual != expected:
                raise ValueError(f"SHA-256 mismatch for {fname!r}: expected {expected}, got {actual}")
    return {
        "manifest": manifest,
        "facts": _parse_jsonl(files.get(FILE_FACTS)),
        "evidence_refs": _parse_jsonl(files.get(FILE_EVIDENCE)),
        "relation_edges": _parse_jsonl(files.get(FILE_EDGES)),
        "entity_aliases": _parse_jsonl(files.get(FILE_ALIASES)),
        "curation_log": _parse_jsonl(files.get(FILE_CURATIONS)),
    }


def render_summary_md(manifest: dict[str, Any], facts: list[dict[str, Any]]) -> str:
    counts = manifest["record_counts"]
    lines = [
        f"# OpenFact Pack Summary (`{manifest['bundle_id']}`)",
        "",
        f"- **Schema**: `{manifest['pack_schema_version']}`",
        f"- **Exported At**: `{manifest['exported_at']}`",
        f"- **Vaults**: `{', '.join(manifest.get('vaults') or [])}`",
        f"- **Visibility Ceiling**: `{manifest['visibility_ceiling']}`",
        f"- **Counts**: facts={counts['facts']}, evidence={counts['evidence_refs']}, edges={counts['relation_edges']}, aliases={counts['entity_aliases']}, curation={counts['curation_log']}",
        "",
        "## Facts",
        "",
    ]
    for f in facts:
        surf = f.get("surface") or "-"
        lines.append(
            f"- **[{f.get('verification_status', 'observed')}/{f.get('kind', 'observation')}]** `{surf}` — {f.get('title', '')} (`{f.get('id', '')}`)"
        )
        lines.append(f"  - {f.get('claim', '')}")
    lines.append("")
    return "\n".join(lines)


def write_deterministic_ustar_gz(dest: Path, entries: dict[str, bytes]) -> int:
    dest.parent.mkdir(parents=True, exist_ok=True)
    tmp = dest.with_name(dest.name + ".tmp")
    with tarfile.open(tmp, mode="w:gz", format=tarfile.USTAR_FORMAT) as tf:
        for name in sorted(entries.keys()):
            data = entries[name]
            info = tarfile.TarInfo(name=name)
            info.size = len(data)
            info.mtime = 0
            info.uid = 0
            info.gid = 0
            info.uname = ""
            info.gname = ""
            info.mode = 0o644
            tf.addfile(info, io.BytesIO(data))
    os.replace(tmp, dest)
    return dest.stat().st_size


def _visibility_ceiling(include_internal: bool, include_private: bool) -> str:
    if include_private:
        return "private"
    if include_internal:
        return "internal"
    return "shareable"


def _allows_visibility(vis: str, include_internal: bool, include_private: bool) -> bool:
    if vis == "shareable":
        return True
    if vis == "internal":
        return include_internal or include_private
    return include_private


def write_pack(
    out_path: Path,
    *,
    facts: list[dict[str, Any]],
    evidence_refs: list[dict[str, Any]],
    relation_edges: list[dict[str, Any]],
    entity_aliases: list[dict[str, Any]],
    curation_log: list[dict[str, Any]],
    pack_format: str = "dir",
    vaults: list[str] | None = None,
    include_internal: bool = True,
    include_private: bool = True,
    apply_redaction: bool = False,
    include_summary_md: bool = True,
    publisher: str | None = None,
    bundle_id: str | None = None,
) -> dict[str, Any]:
    vault_set = {v.strip() for v in (vaults or []) if v.strip()}
    filtered_facts = [
        f
        for f in facts
        if (not vault_set or f.get("vault") in vault_set)
        and _allows_visibility(str(f.get("visibility") or "private"), include_internal, include_private)
    ]
    fact_ids = {str(f["id"]) for f in filtered_facts}
    used_vaults = sorted({str(f["vault"]) for f in filtered_facts}) or sorted(vault_set)

    filtered_ev = [e for e in evidence_refs if str(e.get("fact_id")) in fact_ids]
    filtered_edges = [
        ed
        for ed in relation_edges
        if (str(ed.get("from_id")) in fact_ids or str(ed.get("to_id")) in fact_ids)
        and (not vault_set or ed.get("vault") in vault_set)
    ]
    filtered_aliases = [
        al for al in entity_aliases if (not used_vaults or al.get("vault") in used_vaults)
    ]
    filtered_cur = [c for c in curation_log if c.get("fact_id") in fact_ids]

    redaction_report = {"secrets_redacted": 0, "local_paths_redacted": 0, "fields_touched": 0}
    if apply_redaction:
        filtered_facts = [redact_fact(f, redaction_report) for f in filtered_facts]
        red_ev = []
        for e in filtered_ev:
            ec = dict(e)
            ec["locator"] = redact_text(str(ec.get("locator") or ""), redaction_report)
            ec["summary"] = redact_text(str(ec.get("summary") or ""), redaction_report)
            red_ev.append(ec)
        filtered_ev = red_ev
        red_ed = []
        for ed in filtered_edges:
            edc = dict(ed)
            edc["note"] = redact_text(str(edc.get("note") or ""), redaction_report)
            red_ed.append(edc)
        filtered_edges = red_ed
        red_al = []
        for al in filtered_aliases:
            alc = dict(al)
            alc["reason"] = redact_text(str(alc.get("reason") or ""), redaction_report)
            red_al.append(alc)
        filtered_aliases = red_al
        red_cur = []
        for cur in filtered_cur:
            cc = dict(cur)
            cc["reason"] = redact_text(str(cc.get("reason") or ""), redaction_report)
            red_cur.append(cc)
        filtered_cur = red_cur

    filtered_facts.sort(key=lambda r: str(r.get("id") or ""))
    filtered_ev.sort(key=lambda r: (str(r.get("fact_id") or ""), str(r.get("id") or "")))
    filtered_edges.sort(key=lambda r: str(r.get("id") or ""))
    filtered_aliases.sort(key=lambda r: str(r.get("id") or ""))
    filtered_cur.sort(key=lambda r: (str(r.get("recorded_at") or ""), str(r.get("id") or "")))

    blobs: dict[str, bytes] = {
        FILE_FACTS: _encode_jsonl(filtered_facts),
        FILE_EVIDENCE: _encode_jsonl(filtered_ev),
        FILE_EDGES: _encode_jsonl(filtered_edges),
        FILE_ALIASES: _encode_jsonl(filtered_aliases),
        FILE_CURATIONS: _encode_jsonl(filtered_cur),
    }
    checksums = {fname: sha256_hex(blobs[fname]) for fname in sorted(blobs.keys())}

    manifest: dict[str, Any] = {
        "pack_schema_version": PACK_SCHEMA_VERSION,
        "bundle_id": bundle_id or f"ofpack-{uuid.uuid4()}",
        "export_mode": "full",
        "exported_at": utc_now_rfc3339(),
        "vaults": used_vaults,
        "visibility_ceiling": _visibility_ceiling(include_internal, include_private),
        "record_counts": {
            "facts": len(filtered_facts),
            "evidence_refs": len(filtered_ev),
            "relation_edges": len(filtered_edges),
            "entity_aliases": len(filtered_aliases),
            "curation_log": len(filtered_cur),
        },
        "sha256_checksums": checksums,
        "redaction_report": redaction_report,
    }
    if publisher:
        manifest["publisher"] = publisher

    all_files: dict[str, bytes] = {
        FILE_MANIFEST: (json.dumps(manifest, ensure_ascii=False, indent=2) + "\n").encode("utf-8"),
        **blobs,
    }
    if include_summary_md:
        all_files[FILE_SUMMARY] = render_summary_md(manifest, filtered_facts).encode("utf-8")

    if pack_format == "archive":
        nbytes = write_deterministic_ustar_gz(out_path, all_files)
    else:
        out_path.mkdir(parents=True, exist_ok=True)
        nbytes = 0
        for fname, raw in all_files.items():
            (out_path / fname).write_bytes(raw)
            nbytes += len(raw)

    return {
        "manifest": manifest,
        "output_path": str(out_path),
        "bytes_written": nbytes,
    }


def _build_origin(author: str, model: str, role: str, session_id: str, is_human: bool) -> dict[str, Any]:
    if is_human:
        aid = author or "curator"
        return {
            "origin_key": f"human:{aid}",
            "model": "",
            "role": "human",
            "session_id": "",
            "agent_id": aid,
            "is_human": True,
        }
    m = model.strip()
    r = role.strip() or "research"
    if m and r:
        okey = f"{m}@{r}"
    elif m:
        okey = m
    else:
        okey = f"agent@{r}"
    return {
        "origin_key": okey,
        "model": m,
        "role": r,
        "session_id": session_id.strip(),
        "agent_id": author or okey,
        "is_human": False,
    }


def _gate_new_fact(args: argparse.Namespace) -> tuple[str, str | None, list[str]]:
    """Enforces OpenFact epistemic gates matching crates/facts/src/epistemic.rs."""
    notes: list[str] = []
    if args.excerpt and len(args.excerpt.encode("utf-8")) > MAX_EXCERPT_BYTES:
        raise ValueError(f"excerpt exceeds {MAX_EXCERPT_BYTES} bytes; store large outputs as EvidenceRef pointers")
    has_evidence = bool((args.evidence_locator or "").strip())
    closure_proof: str | None = args.closure_proof
    if args.kind == "negative_finding":
        if args.outcome_class in ("env_error", "inconclusive"):
            raise ValueError(
                f"outcome_class={args.outcome_class} cannot produce a negative_finding (anti-false-disproof gate)"
            )
        if not (args.tested_scope or "").strip() or not (args.untested_gap or "").strip():
            raise ValueError("negative_finding requires non-empty --tested-scope and --untested-gap")
        req_proof = closure_proof or "bounded_sample"
        if req_proof != "bounded_sample" and not has_evidence:
            notes.append(f"downgraded closure_proof from {req_proof} to bounded_sample (no supporting evidence)")
            closure_proof = "bounded_sample"
        else:
            closure_proof = req_proof

    can_verify = bool(args.human or (args.host_verified and has_evidence))
    if args.verified:
        requested = "verified"
    elif args.kind == "hypothesis":
        requested = "hypothesis"
    elif can_verify and has_evidence:
        requested = "verified"
    elif has_evidence:
        requested = "observed"
    else:
        requested = "hypothesis"

    if requested == "verified" and not can_verify:
        capped = "observed" if has_evidence else "hypothesis"
        notes.append(
            f"capped verification_status from verified to {capped} (anti-self-coronation: requires --human or --host-verified + --evidence-locator)"
        )
        return capped, closure_proof, notes
    return requested, closure_proof, notes


def _tokenize_search(text: str) -> list[str]:
    low = text.lower()
    toks = re.findall(r"[a-z0-9_.:/@-]{2,}", low)
    cjk = re.findall(r"[\u4e00-\u9fff]{2,}", low)
    for seg in cjk:
        toks.append(seg)
        for i in range(len(seg) - 1):
            toks.append(seg[i : i + 2])
    return toks


def cmd_init(args: argparse.Namespace) -> int:
    pack_dir = Path(args.pack_dir)
    if (pack_dir / FILE_MANIFEST).is_file() and not args.force:
        data = read_pack(pack_dir, verify_checksums=True)
        out = {"status": "existing_valid", "pack_dir": str(pack_dir), "manifest": data["manifest"]}
    else:
        res = write_pack(
            pack_dir,
            facts=[],
            evidence_refs=[],
            relation_edges=[],
            entity_aliases=[],
            curation_log=[],
            vaults=[args.vault],
            include_internal=True,
            include_private=True,
            include_summary_md=True,
            publisher=args.publisher,
        )
        out = {"status": "initialized", **res}
    print(json.dumps(out, ensure_ascii=False, indent=2))
    return 0


def cmd_search(args: argparse.Namespace) -> int:
    data = read_pack(Path(args.pack_path), verify_checksums=True)
    facts = data["facts"]
    q_terms = _tokenize_search(args.query or "")
    surf_prefix = (args.surface or "").strip().lower()
    comp_filter = (args.component or "").strip().lower()
    kind_filter = (args.kind or "").strip().lower()
    vault_filter = (args.vault or "").strip()

    scored: list[tuple[int, dict[str, Any]]] = []
    for f in facts:
        if f.get("lifecycle") == "archived" and not args.include_archived:
            continue
        if vault_filter and f.get("vault") != vault_filter:
            continue
        if kind_filter and str(f.get("kind") or "").lower() != kind_filter:
            continue
        f_surface = str(f.get("surface") or "").lower()
        if surf_prefix and not f_surface.startswith(surf_prefix):
            continue
        scope = f.get("scope") or {}
        f_comp = str(scope.get("component") or "").lower()
        if comp_filter and comp_filter not in f_comp and comp_filter not in f_surface:
            continue

        haystack = " ".join(
            [
                str(f.get("title") or ""),
                str(f.get("claim") or ""),
                str(f.get("surface") or ""),
                str(scope.get("subject") or ""),
                str(scope.get("component") or ""),
                str(scope.get("version_range") or ""),
                " ".join(str(t) for t in (f.get("tags") or [])),
            ]
        ).lower()
        score = 0
        if q_terms:
            matched = 0
            for t in q_terms:
                if t in f_surface:
                    score += 6
                    matched += 1
                elif t in str(f.get("title") or "").lower():
                    score += 4
                    matched += 1
                elif t in haystack:
                    score += 2
                    matched += 1
            if matched == 0:
                continue
            if matched == len(q_terms) and len(q_terms) > 1:
                score += 6
        else:
            score = 1
        if f.get("verification_status") in ("verified", "independently_reproduced"):
            score += 2
        scored.append((score, f))

    scored.sort(key=lambda pair: (-pair[0], str(pair[1].get("updated_at") or "")), reverse=False)
    # Sort descending by score, then descending by updated_at
    scored.sort(key=lambda pair: (pair[0], str(pair[1].get("updated_at") or "")), reverse=True)
    hits = [f for _, f in scored[: max(1, args.limit)]]
    status = "matched" if hits else "no_match"
    if args.json:
        print(
            json.dumps(
                {
                    "status": status,
                    "total_matched": len(scored),
                    "facts": hits,
                },
                ensure_ascii=False,
                indent=2,
            )
        )
    else:
        print(f"openfact search: {len(scored)} match(es) (showing {len(hits)})")
        for f in hits:
            print(
                f"  [{f.get('verification_status')}/{f.get('kind')}] {f.get('id')} | {f.get('surface') or '-'} | {f.get('title')}"
            )
            print(f"    {str(f.get('claim') or '')[:180]}")
    return 0


def cmd_get(args: argparse.Namespace) -> int:
    data = read_pack(Path(args.pack_path), verify_checksums=True)
    target = next((f for f in data["facts"] if f.get("id") == args.fact_id), None)
    if target is None:
        print(f"fact not found: {args.fact_id}", file=sys.stderr)
        return 1
    ev = [e for e in data["evidence_refs"] if e.get("fact_id") == args.fact_id]
    ed = [e for e in data["relation_edges"] if e.get("from_id") == args.fact_id or e.get("to_id") == args.fact_id]
    cur = [c for c in data["curation_log"] if c.get("fact_id") == args.fact_id]
    print(json.dumps({"fact": target, "evidence_refs": ev, "relation_edges": ed, "curation_log": cur}, ensure_ascii=False, indent=2))
    return 0


def cmd_add(args: argparse.Namespace) -> int:
    pack_dir = Path(args.pack_dir)
    if (pack_dir / FILE_MANIFEST).is_file():
        data = read_pack(pack_dir, verify_checksums=True)
    else:
        data = {
            "manifest": {},
            "facts": [],
            "evidence_refs": [],
            "relation_edges": [],
            "entity_aliases": [],
            "curation_log": [],
        }

    verification_status, closure_proof, notes = _gate_new_fact(args)
    now = utc_now_rfc3339()
    fid = args.id or str(uuid.uuid4())
    surface = (args.surface or "").strip()
    scope = {
        "subject": (args.subject or "").strip(),
        "component": (args.component or "").strip(),
        "version_range": (args.version_range or "").strip(),
        "environment": (args.environment or "").strip(),
        "preconditions": list(args.precondition or []),
        "attributes": {},
    }
    origin = _build_origin(args.author, args.model, args.role, args.session_id, args.human)
    content_sha = compute_content_sha256(
        vault=args.vault,
        kind=args.kind,
        title=args.title.strip(),
        claim=args.claim.strip(),
        excerpt=args.excerpt,
        surface=surface,
        scope=scope,
        tested_scope=args.tested_scope,
        untested_gap=args.untested_gap,
    )
    next_seq = max((int(f.get("seq") or 0) for f in data["facts"]), default=0) + 1
    fact: dict[str, Any] = {
        "seq": next_seq,
        "id": fid,
        "vault": args.vault.strip(),
        "visibility": args.visibility,
        "kind": args.kind,
        "title": args.title.strip(),
        "claim": args.claim.strip(),
        "surface": surface,
        "surface_root": extract_surface_root(surface),
        "dimension": args.aspect,
        "sub_anchors": list(args.sub_anchor or []),
        "scope": scope,
        "testability": args.testability,
        "verification_status": verification_status,
        "dispute_state": "none",
        "lifecycle": "active",
        "skill_refs": [],
        "tags": list(args.tag or []),
        "origin": origin,
        "revision": 1,
        "content_sha256": content_sha,
        "reuse_count": 0,
        "positive_yield_cnt": 0,
        "misdirection_cnt": 0,
        "created_at": now,
        "updated_at": now,
    }
    if args.excerpt is not None:
        fact["excerpt"] = args.excerpt
    if closure_proof is not None:
        fact["closure_proof"] = closure_proof
    if args.tested_scope is not None:
        fact["tested_scope"] = args.tested_scope
    if args.untested_gap is not None:
        fact["untested_gap"] = args.untested_gap
    if args.wait_condition is not None:
        fact["wait_condition"] = args.wait_condition

    data["facts"].append(fact)
    if (args.evidence_locator or "").strip():
        loc = args.evidence_locator.strip()
        data["evidence_refs"].append(
            {
                "id": str(uuid.uuid4()),
                "fact_id": fid,
                "relation": "supports",
                "evidence_kind": args.evidence_kind,
                "locator": loc,
                "summary": (args.evidence_summary or loc).strip(),
                "upstream_lineage_key": args.lineage_key or f"locator:{loc}",
                "origin": origin,
                "retired": False,
                "recorded_at": now,
            }
        )

    data["curation_log"].append(
        {
            "id": str(uuid.uuid4()),
            "vault": fact["vault"],
            "fact_id": fid,
            "kind": "create",
            "to_rev": 1,
            "actor": origin["origin_key"],
            "reason": args.reason or "recorded via openfact_pack.py",
            "diff": {"title": fact["title"], "verification_status": verification_status},
            "recorded_at": now,
        }
    )

    res = write_pack(
        pack_dir,
        facts=data["facts"],
        evidence_refs=data["evidence_refs"],
        relation_edges=data["relation_edges"],
        entity_aliases=data["entity_aliases"],
        curation_log=data["curation_log"],
        include_internal=True,
        include_private=True,
        include_summary_md=True,
        publisher=data.get("manifest", {}).get("publisher"),
    )
    print(json.dumps({"fact": fact, "notes": notes, "manifest": res["manifest"]}, ensure_ascii=False, indent=2))
    return 0


def cmd_revise(args: argparse.Namespace) -> int:
    pack_dir = Path(args.pack_dir)
    data = read_pack(pack_dir, verify_checksums=True)
    target = next((f for f in data["facts"] if f.get("id") == args.fact_id), None)
    if target is None:
        print(f"fact not found: {args.fact_id}", file=sys.stderr)
        return 1

    now = utc_now_rfc3339()
    origin = _build_origin(args.author, args.model, args.role, args.session_id, args.human)
    from_rev = int(target.get("revision") or 1)
    to_rev = from_rev + 1
    diff: dict[str, Any] = {}
    cur_kind = "revise"

    if args.action == "update_claim":
        if not (args.new_claim or "").strip():
            raise ValueError("--action update_claim requires --new-claim")
        diff = {"old_claim": target["claim"], "new_claim": args.new_claim.strip()}
        target["claim"] = args.new_claim.strip()
        if args.new_title:
            diff["old_title"] = target["title"]
            target["title"] = args.new_title.strip()
        if args.mark_verified and (args.human or args.host_verified):
            target["verification_status"] = "verified"
    elif args.action == "verify":
        if not (args.human or args.host_verified):
            raise ValueError("--action verify requires --human or --host-verified")
        cur_kind = "verify"
        target["verification_status"] = "verified"
        diff = {"verification_status": "verified"}
    elif args.action == "add_evidence":
        if not (args.evidence_locator or "").strip():
            raise ValueError("--action add_evidence requires --evidence-locator")
        loc = args.evidence_locator.strip()
        ev = {
            "id": str(uuid.uuid4()),
            "fact_id": target["id"],
            "relation": args.evidence_relation,
            "evidence_kind": args.evidence_kind,
            "locator": loc,
            "summary": (args.evidence_summary or loc).strip(),
            "upstream_lineage_key": args.lineage_key or f"locator:{loc}",
            "origin": origin,
            "retired": False,
            "recorded_at": now,
        }
        data["evidence_refs"].append(ev)
        diff = {"evidence_id": ev["id"], "locator": loc}
        to_rev = from_rev
    elif args.action == "challenge":
        cur_kind = "challenge"
        target["dispute_state"] = "contested"
        diff = {"dispute_state": "contested"}
    elif args.action == "refute":
        cur_kind = "refute"
        target["verification_status"] = "refuted"
        target["dispute_state"] = "resolved"
        diff = {"verification_status": "refuted"}
    elif args.action == "retract":
        cur_kind = "retract"
        target["lifecycle"] = "archived"
        diff = {"lifecycle": "archived"}
    elif args.action == "supersede":
        cur_kind = "supersede"
        target["verification_status"] = "superseded"
        if args.target_id:
            target["merged_into"] = args.target_id
        diff = {"verification_status": "superseded", "merged_into": args.target_id}
    elif args.action == "link_edge":
        if not args.target_id or not args.relation_kind:
            raise ValueError("--action link_edge requires --target-id and --relation-kind")
        edge = {
            "id": str(uuid.uuid4()),
            "vault": target["vault"],
            "from_kind": "fact",
            "from_id": target["id"],
            "to_kind": "fact",
            "to_id": args.target_id,
            "relation_kind": args.relation_kind,
            "fidelity": "direct",
            "constraint_keys": [],
            "status": "active",
            "note": args.reason,
            "origin_key": origin["origin_key"],
            "created_at": now,
            "updated_at": now,
        }
        data["relation_edges"].append(edge)
        diff = {"edge_id": edge["id"], "to_id": args.target_id, "relation_kind": args.relation_kind}
        to_rev = from_rev

    if args.visibility:
        target["visibility"] = args.visibility
    target["revision"] = to_rev
    target["updated_at"] = now
    target["content_sha256"] = compute_content_sha256(
        vault=target["vault"],
        kind=target["kind"],
        title=target["title"],
        claim=target["claim"],
        excerpt=target.get("excerpt"),
        surface=target.get("surface") or "",
        scope=target.get("scope") or {},
        tested_scope=target.get("tested_scope"),
        untested_gap=target.get("untested_gap"),
    )
    data["curation_log"].append(
        {
            "id": str(uuid.uuid4()),
            "vault": target["vault"],
            "fact_id": target["id"],
            "kind": cur_kind,
            "from_rev": from_rev,
            "to_rev": to_rev,
            "actor": origin["origin_key"],
            "reason": args.reason,
            "diff": diff,
            "recorded_at": now,
        }
    )

    res = write_pack(
        pack_dir,
        facts=data["facts"],
        evidence_refs=data["evidence_refs"],
        relation_edges=data["relation_edges"],
        entity_aliases=data["entity_aliases"],
        curation_log=data["curation_log"],
        include_internal=True,
        include_private=True,
        include_summary_md=True,
        publisher=data.get("manifest", {}).get("publisher"),
    )
    print(json.dumps({"fact": target, "manifest": res["manifest"]}, ensure_ascii=False, indent=2))
    return 0


def cmd_export(args: argparse.Namespace) -> int:
    data = read_pack(Path(args.pack_dir), verify_checksums=True)
    res = write_pack(
        Path(args.out),
        facts=data["facts"],
        evidence_refs=data["evidence_refs"],
        relation_edges=data["relation_edges"],
        entity_aliases=data["entity_aliases"],
        curation_log=data["curation_log"],
        pack_format=args.format,
        vaults=args.vault,
        include_internal=args.include_internal,
        include_private=args.include_private,
        apply_redaction=True,
        include_summary_md=args.summary_md,
        publisher=args.publisher,
    )
    print(json.dumps(res, ensure_ascii=False, indent=2))
    return 0


def cmd_merge(args: argparse.Namespace) -> int:
    dst_dir = Path(args.dst_pack_dir)
    src = read_pack(Path(args.src_pack_path), verify_checksums=True)
    if (dst_dir / FILE_MANIFEST).is_file():
        dst = read_pack(dst_dir, verify_checksums=True)
    else:
        dst = {
            "manifest": {},
            "facts": [],
            "evidence_refs": [],
            "relation_edges": [],
            "entity_aliases": [],
            "curation_log": [],
        }

    by_id = {f["id"]: f for f in dst["facts"]}
    inserted = updated = skipped = contested = 0
    for f in src["facts"]:
        fc = dict(f)
        if args.target_vault:
            fc["vault"] = args.target_vault
        fc["source_bundle_id"] = src["manifest"].get("bundle_id")
        existing = by_id.get(fc["id"])
        if existing is None:
            by_id[fc["id"]] = fc
            inserted += 1
        elif existing.get("content_sha256") == fc.get("content_sha256") and int(existing.get("revision") or 0) >= int(fc.get("revision") or 0):
            skipped += 1
        elif int(fc.get("revision") or 0) > int(existing.get("revision") or 0):
            by_id[fc["id"]] = fc
            updated += 1
        else:
            existing["dispute_state"] = "contested"
            contested += 1

    def _merge_by_id(a: list[dict[str, Any]], b: list[dict[str, Any]]) -> list[dict[str, Any]]:
        m = {r["id"]: r for r in a}
        for r in b:
            m.setdefault(r["id"], r)
        return list(m.values())

    res = write_pack(
        dst_dir,
        facts=list(by_id.values()),
        evidence_refs=_merge_by_id(dst["evidence_refs"], src["evidence_refs"]),
        relation_edges=_merge_by_id(dst["relation_edges"], src["relation_edges"]),
        entity_aliases=_merge_by_id(dst["entity_aliases"], src["entity_aliases"]),
        curation_log=_merge_by_id(dst["curation_log"], src["curation_log"]),
        include_internal=True,
        include_private=True,
        include_summary_md=True,
        publisher=dst.get("manifest", {}).get("publisher"),
    )
    print(
        json.dumps(
            {
                "source_bundle_id": src["manifest"].get("bundle_id"),
                "facts_inserted": inserted,
                "facts_updated": updated,
                "facts_skipped_identical": skipped,
                "conflicts_marked_contested": contested,
                "manifest": res["manifest"],
            },
            ensure_ascii=False,
            indent=2,
        )
    )
    return 0


def cmd_verify(args: argparse.Namespace) -> int:
    pack_path = Path(args.pack_path)
    errors: list[str] = []
    warnings: list[str] = []
    try:
        data = read_pack(pack_path, verify_checksums=True)
    except Exception as exc:
        print(json.dumps({"ok": False, "errors": [str(exc)], "warnings": []}, ensure_ascii=False, indent=2))
        return 1

    for idx, f in enumerate(data["facts"]):
        fid = f.get("id") or f"row#{idx}"
        for req in ("id", "vault", "visibility", "kind", "title", "claim", "revision", "content_sha256", "created_at", "updated_at"):
            if not f.get(req):
                errors.append(f"fact {fid}: missing required field '{req}'")
        if f.get("kind") == "negative_finding":
            if not (f.get("tested_scope") or "").strip() or not (f.get("untested_gap") or "").strip():
                errors.append(f"fact {fid}: negative_finding missing tested_scope or untested_gap")
        if isinstance(f.get("excerpt"), str) and len(f["excerpt"].encode("utf-8")) > MAX_EXCERPT_BYTES:
            errors.append(f"fact {fid}: excerpt exceeds {MAX_EXCERPT_BYTES} bytes")

        # Audit hygiene on shareable facts
        if f.get("visibility") == "shareable":
            blob = " ".join(str(f.get(k) or "") for k in ("title", "claim", "surface", "excerpt"))
            for rx in _SECRET_PATTERNS:
                if rx.search(blob):
                    errors.append(f"fact {fid}: unredacted secret pattern detected in shareable fact")
            for rx in _LOCAL_PATH_PATTERNS:
                if rx.search(blob):
                    warnings.append(f"fact {fid}: local home path detected in shareable fact")
            if _EPHEMERAL_IP_RE.search(blob):
                warnings.append(f"fact {fid}: private RFC1918 IP detected in shareable fact (avoid ephemeral container IPs)")

    ok = len(errors) == 0
    print(
        json.dumps(
            {
                "ok": ok,
                "bundle_id": data["manifest"].get("bundle_id"),
                "pack_schema_version": data["manifest"].get("pack_schema_version"),
                "record_counts": data["manifest"].get("record_counts"),
                "errors": errors,
                "warnings": warnings,
            },
            ensure_ascii=False,
            indent=2,
        )
    )
    return 0 if ok else 1


def build_parser() -> argparse.ArgumentParser:
    p = argparse.ArgumentParser(
        prog="openfact_pack.py",
        description="Zero-dependency OpenFact Pack v1.0 CLI compatible with qioqio-harness fact import/export",
    )
    sub = p.add_subparsers(dest="cmd", required=True)

    p_init = sub.add_parser("init", help="Initialize an empty OpenFact v1.0 pack directory")
    p_init.add_argument("pack_dir")
    p_init.add_argument("--vault", default="global")
    p_init.add_argument("--publisher", default=None)
    p_init.add_argument("--force", action="store_true")
    p_init.set_defaults(func=cmd_init)

    p_search = sub.add_parser("search", help="Search facts in an OpenFact Pack directory or .ofpack.tar.gz")
    p_search.add_argument("pack_path")
    p_search.add_argument("--query", default="")
    p_search.add_argument("--surface", default="")
    p_search.add_argument("--component", default="")
    p_search.add_argument("--kind", default="")
    p_search.add_argument("--vault", default="")
    p_search.add_argument("--limit", type=int, default=20)
    p_search.add_argument("--include-archived", action="store_true")
    p_search.add_argument("--json", action="store_true")
    p_search.set_defaults(func=cmd_search)

    p_get = sub.add_parser("get", help="Inspect full fact record, evidence, edges, and curation history")
    p_get.add_argument("pack_path")
    p_get.add_argument("fact_id")
    p_get.set_defaults(func=cmd_get)

    p_add = sub.add_parser("add", help="Add a new epistemically gated fact to an OpenFact Pack directory")
    p_add.add_argument("pack_dir")
    p_add.add_argument("--id", default=None)
    p_add.add_argument("--vault", default="global")
    p_add.add_argument("--visibility", choices=VALID_VISIBILITIES, default="shareable")
    p_add.add_argument("--kind", choices=VALID_KINDS, default="observation")
    p_add.add_argument("--title", required=True)
    p_add.add_argument("--claim", required=True)
    p_add.add_argument("--surface", default="")
    p_add.add_argument("--aspect", choices=VALID_ASPECTS, default="structure_and_surface")
    p_add.add_argument("--sub-anchor", action="append", default=[])
    p_add.add_argument("--subject", default="")
    p_add.add_argument("--component", default="")
    p_add.add_argument("--version-range", default="")
    p_add.add_argument("--environment", default="")
    p_add.add_argument("--precondition", action="append", default=[])
    p_add.add_argument("--testability", choices=("testable_now", "testable_conditionally", "claim_report_only"), default="testable_now")
    p_add.add_argument("--tested-scope", default=None)
    p_add.add_argument("--untested-gap", default=None)
    p_add.add_argument("--closure-proof", choices=VALID_CLOSURE_PROOFS, default=None)
    p_add.add_argument("--outcome-class", choices=VALID_OUTCOMES, default="confirmed_positive")
    p_add.add_argument("--wait-condition", default=None)
    p_add.add_argument("--excerpt", default=None)
    p_add.add_argument("--evidence-kind", choices=VALID_EVIDENCE_KINDS, default="deterministic_check")
    p_add.add_argument("--evidence-locator", default=None)
    p_add.add_argument("--evidence-summary", default=None)
    p_add.add_argument("--lineage-key", default=None)
    p_add.add_argument("--tag", action="append", default=[])
    p_add.add_argument("--verified", action="store_true")
    p_add.add_argument("--human", action="store_true", help="Mark author as human curator")
    p_add.add_argument("--host-verified", action="store_true", help="Confirm evidence was verified by deterministic host command")
    p_add.add_argument("--author", default="agent")
    p_add.add_argument("--model", default="")
    p_add.add_argument("--role", default="research")
    p_add.add_argument("--session-id", default="")
    p_add.add_argument("--reason", default="")
    p_add.set_defaults(func=cmd_add)

    p_rev = sub.add_parser("revise", help="Revise, add evidence, verify, challenge, refute, retract, or link an edge")
    p_rev.add_argument("pack_dir")
    p_rev.add_argument("fact_id")
    p_rev.add_argument(
        "--action",
        required=True,
        choices=("update_claim", "add_evidence", "verify", "challenge", "refute", "retract", "supersede", "link_edge"),
    )
    p_rev.add_argument("--reason", required=True)
    p_rev.add_argument("--new-claim", default=None)
    p_rev.add_argument("--new-title", default=None)
    p_rev.add_argument("--visibility", choices=VALID_VISIBILITIES, default=None)
    p_rev.add_argument("--mark-verified", action="store_true")
    p_rev.add_argument("--evidence-kind", choices=VALID_EVIDENCE_KINDS, default="deterministic_check")
    p_rev.add_argument("--evidence-relation", choices=("supports", "contradicts"), default="supports")
    p_rev.add_argument("--evidence-locator", default=None)
    p_rev.add_argument("--evidence-summary", default=None)
    p_rev.add_argument("--lineage-key", default=None)
    p_rev.add_argument("--target-id", default=None)
    p_rev.add_argument("--relation-kind", choices=VALID_RELATIONS, default=None)
    p_rev.add_argument("--human", action="store_true")
    p_rev.add_argument("--host-verified", action="store_true")
    p_rev.add_argument("--author", default="agent")
    p_rev.add_argument("--model", default="")
    p_rev.add_argument("--role", default="research")
    p_rev.add_argument("--session-id", default="")
    p_rev.set_defaults(func=cmd_revise)

    p_exp = sub.add_parser("export", help="Export a redacted, deterministic OpenFact Pack (dir or .ofpack.tar.gz)")
    p_exp.add_argument("pack_dir")
    p_exp.add_argument("--out", required=True)
    p_exp.add_argument("--format", choices=("dir", "archive"), default="dir")
    p_exp.add_argument("--vault", action="append", default=[])
    p_exp.add_argument("--include-internal", action="store_true")
    p_exp.add_argument("--include-private", action="store_true")
    p_exp.add_argument("--summary-md", action="store_true")
    p_exp.add_argument("--publisher", default=None)
    p_exp.set_defaults(func=cmd_export)

    p_mrg = sub.add_parser("merge", help="Merge another OpenFact Pack (dir or .ofpack.tar.gz) with SHA-256 verification")
    p_mrg.add_argument("dst_pack_dir")
    p_mrg.add_argument("src_pack_path")
    p_mrg.add_argument("--target-vault", default=None)
    p_mrg.set_defaults(func=cmd_merge)

    p_ver = sub.add_parser("verify", help="Verify pack schema, SHA-256 checksums, epistemic gates, and shareable hygiene")
    p_ver.add_argument("pack_path")
    p_ver.set_defaults(func=cmd_verify)

    return p


def main(argv: list[str] | None = None) -> int:
    parser = build_parser()
    args = parser.parse_args(argv)
    try:
        return int(args.func(args))
    except Exception as exc:
        print(f"openfact_pack.py error: {exc}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    raise SystemExit(main())
