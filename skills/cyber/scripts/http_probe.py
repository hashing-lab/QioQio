#!/usr/bin/env python3
"""Context-aware HTTP/HTML surface prober for the `cyber` skill (Python 3 stdlib only).

Replaces blind stdout HTML scraping with real Request Base URL resolution:
- Preserves HTTP status, key security/auth headers, Set-Cookie, ALL HTML comments,
  and ALL `<input type="hidden">` fields verbatim.
- Resolves relative links, empty `<form action="">`, `<script src>`, and redirects
  against the true final request URL via `urllib.parse.urljoin`.
- Statically fetches same-origin `<script src>` bundles to extract hidden API routes.
- Flags paths that appear ONLY inside HTML comments, `<head>` non-rendering `<link>`
  tags, or hidden DOM nodes (`display:none` / `visibility:hidden` / `hidden`) as
  `[LOW_TRUST_DECOY_CANDIDATE]`.
- Optional `--seed-frontier` upserts canonical `target_origin` + `FrontierCell` records
  into `$QIOQIO_BLACKBOARD_PATH` (or `--bb-store`) via `qioqio-harness bb write`.
"""

from __future__ import annotations

import argparse
import datetime as dt
import json
import os
import re
import shutil
import ssl
import subprocess
import sys
import urllib.error
import urllib.parse
import urllib.request
from html.parser import HTMLParser
from typing import Any

KEY_HEADERS = {
    "server",
    "x-powered-by",
    "content-type",
    "location",
    "set-cookie",
    "www-authenticate",
    "access-control-allow-origin",
    "access-control-allow-credentials",
    "content-security-policy",
    "x-frame-options",
}

STATIC_EXTS = (
    ".css",
    ".png",
    ".jpg",
    ".jpeg",
    ".gif",
    ".ico",
    ".woff",
    ".woff2",
    ".ttf",
    ".eot",
    ".svg",
    ".map",
    ".webp",
)

NON_RENDER_RELS = ("alternate", "next", "prev", "prefetch", "canonical", "prerender")

RE_JS_API = re.compile(
    r"""["'](/(?:api|v[0-9]+|graphql|admin|auth|internal|rpc|upload|export|users?|portal|backup)[A-Za-z0-9_./:?=&%-]*)["']"""
)
RE_JS_FETCH = re.compile(
    r"""(?i)\b(?:fetch|axios\.(?:get|post|put|delete|patch)|open\s*\(\s*["'](?:GET|POST|PUT|DELETE|PATCH)["']\s*,)\s*\(?\s*["']([A-Za-z0-9_./:?=&%-]+)["']"""
)
RE_COMMENT_PATH = re.compile(r"""(?i)(?:https?://[^\s<>'"]+|/[a-z0-9][a-z0-9_./?&=%-]*)""")


def normalize_origin(url: str) -> str | None:
    p = urllib.parse.urlsplit(url)
    if p.scheme.lower() not in ("http", "https") or not p.hostname:
        return None
    scheme = p.scheme.lower()
    host = p.hostname
    port = p.port
    if (scheme == "http" and port in (None, 80)) or (scheme == "https" and port in (None, 443)):
        return f"{scheme}://{host}"
    return f"{scheme}://{host}:{port}"


def resolve_same_origin_path(
    raw: str, base_url: str, origin: str | None, filter_static: bool = True
) -> str | None:
    s = raw.strip().strip("\"' ,;")
    low = s.lower()
    if (
        not s
        or s.startswith("#")
        or low.startswith(("javascript:", "mailto:", "tel:", "data:", "blob:", "about:"))
    ):
        return None
    joined = urllib.parse.urljoin(base_url, s)
    j_origin = normalize_origin(joined)
    if origin and j_origin and j_origin.lower() != origin.lower():
        return None
    p = urllib.parse.urlsplit(joined)
    path = p.path or "/"
    if p.query:
        path = f"{path}?{p.query}"
    if len(path) < 2 or path.startswith("//"):
        return None
    if filter_static:
        pure_path = p.path.lower()
        if any(pure_path.endswith(ext) for ext in STATIC_EXTS):
            return None
    return path


def is_hidden_attrs(attrs: dict[str, str]) -> bool:
    if "hidden" in attrs:
        return True
    style = (attrs.get("style") or "").lower().replace(" ", "")
    return "display:none" in style or "visibility:hidden" in style


class SurfaceParser(HTMLParser):
    def __init__(self, base_url: str, origin: str | None) -> None:
        super().__init__(convert_charrefs=True)
        self.base_url = base_url
        self.origin = origin
        self.in_head = False
        self.in_title = False
        self.in_script = False
        self.hidden_depth = 0
        self.title_parts: list[str] = []
        self.comments: list[str] = []
        self.hidden_inputs: list[dict[str, str]] = []
        self.forms: list[dict[str, Any]] = []
        self._cur_form: dict[str, Any] | None = None
        self.trusted_routes: dict[str, dict[str, Any]] = {}
        self.suspicious_routes: dict[str, str] = {}
        self.script_srcs: list[str] = []
        self.inline_scripts: list[str] = []
        self._cur_script_chunks: list[str] = []

    def _add_trusted(self, path: str, method: str, source: str, dims: list[str]) -> None:
        if path not in self.trusted_routes or source == "form_action":
            self.trusted_routes[path] = {
                "surface_key": f"{method} {path}",
                "path": path,
                "source": source,
                "dimensions": dims,
            }

    def handle_starttag(self, tag: str, attrs_list: list[tuple[str, str | None]]) -> None:
        t = tag.lower()
        attrs = {k.lower(): (v if v is not None else "") for k, v in attrs_list}
        if t == "head":
            self.in_head = True
        elif t == "title" and self.in_head:
            self.in_title = True
        elif t == "script":
            self.in_script = True
            self._cur_script_chunks = []
            if "src" in attrs:
                p = resolve_same_origin_path(
                    attrs["src"], self.base_url, self.origin, filter_static=False
                )
                if p and p not in self.script_srcs:
                    self.script_srcs.append(p)

        if self.hidden_depth > 0 or is_hidden_attrs(attrs):
            self.hidden_depth += 1

        if t == "link" and self.in_head:
            rel = attrs.get("rel", "").lower()
            if any(nr in rel for nr in NON_RENDER_RELS) and "href" in attrs:
                p = resolve_same_origin_path(attrs["href"], self.base_url, self.origin)
                if p:
                    self.suspicious_routes.setdefault(p, "head_alternate_link")

        elif t == "form":
            method = (attrs.get("method") or "GET").strip().upper() or "GET"
            action_raw = attrs.get("action", "").strip()
            resolved = (
                resolve_same_origin_path(action_raw, self.base_url, self.origin)
                if action_raw
                else resolve_same_origin_path(self.base_url, self.base_url, self.origin)
            )
            self._cur_form = {
                "method": method,
                "action": resolved or "/",
                "fields": [],
                "hidden": self.hidden_depth > 0,
            }
            if resolved:
                if self.hidden_depth > 0:
                    self.suspicious_routes.setdefault(resolved, "hidden_dom_node")
                else:
                    self._add_trusted(
                        resolved,
                        method,
                        "form_action",
                        ["auth:unauth", "auth:role_a", "injection"],
                    )

        elif t in ("input", "select", "textarea"):
            name = attrs.get("name", "").strip()
            itype = attrs.get("type", "").strip().lower()
            val = attrs.get("value", "")
            if itype == "hidden" and (name or val):
                self.hidden_inputs.append({"name": name, "value": val})
            if self._cur_form is not None and name:
                label = f"{name}(hidden={val})" if itype == "hidden" else name
                self._cur_form["fields"].append(label)

        elif t == "a" and "href" in attrs:
            p = resolve_same_origin_path(attrs["href"], self.base_url, self.origin)
            if p:
                if self.hidden_depth > 0:
                    self.suspicious_routes.setdefault(p, "hidden_dom_node")
                else:
                    self._add_trusted(p, "GET", "anchor_href", ["auth:unauth", "auth:role_a"])

    def handle_endtag(self, tag: str) -> None:
        t = tag.lower()
        if t == "head":
            self.in_head = False
        elif t == "title":
            self.in_title = False
        elif t == "script":
            self.in_script = False
            body = "".join(self._cur_script_chunks).strip()
            if body:
                self.inline_scripts.append(body)
        elif t == "form" and self._cur_form is not None:
            self.forms.append(self._cur_form)
            self._cur_form = None
        if self.hidden_depth > 0:
            self.hidden_depth -= 1

    def handle_data(self, data: str) -> None:
        if self.in_title:
            self.title_parts.append(data)
        elif self.in_script:
            self._cur_script_chunks.append(data)

    def handle_comment(self, data: str) -> None:
        text = " ".join(data.split())
        if text:
            self.comments.append(text[:300])
        for m in RE_COMMENT_PATH.finditer(data):
            p = resolve_same_origin_path(m.group(0), self.base_url, self.origin)
            if p:
                self.suspicious_routes.setdefault(p, "html_comment")


def extract_js_routes(js_text: str, base_url: str, origin: str | None) -> list[str]:
    found: list[str] = []
    seen: set[str] = set()
    for rx in (RE_JS_FETCH, RE_JS_API):
        for m in rx.finditer(js_text):
            p = resolve_same_origin_path(m.group(1), base_url, origin)
            if p and p not in seen:
                seen.add(p)
                found.append(p)
    return found


def fetch_url(
    url: str,
    method: str,
    headers: dict[str, str],
    data: bytes | None,
    timeout: float,
) -> tuple[int, str, list[tuple[str, str]], str]:
    req = urllib.request.Request(url, data=data, headers=headers, method=method)
    ctx = ssl.create_default_context()
    ctx.check_hostname = False
    ctx.verify_mode = ssl.CERT_NONE
    try:
        with urllib.request.urlopen(req, timeout=timeout, context=ctx) as resp:
            status = getattr(resp, "status", 200)
            final_url = resp.geturl()
            hdrs = list(resp.headers.items())
            body = resp.read(512 * 1024).decode("utf-8", errors="replace")
            return status, final_url, hdrs, body
    except urllib.error.HTTPError as err:
        body = err.read(256 * 1024).decode("utf-8", errors="replace")
        return err.code, err.geturl(), list(err.headers.items()), body


def fnv1a_hex(data: bytes) -> str:
    h = 0xCBF29CE484222325
    for b in data:
        h ^= b
        h = (h * 0x100000001B3) & 0xFFFFFFFFFFFFFFFF
    return f"{h:016x}"


def slugify(raw: str) -> str:
    out = []
    prev_dash = False
    for ch in raw.lower():
        if ch.isalnum():
            out.append(ch)
            prev_dash = False
        elif not prev_dash:
            out.append("-")
            prev_dash = True
    s = "".join(out).strip("-")
    return (s[:48] if s else "item")


def derive_path_prefix(surface_key: str) -> str:
    cand = surface_key.split(" ", 1)[1].strip() if " " in surface_key else surface_key.strip()
    path_only = cand.split("?", 1)[0].split("#", 1)[0]
    segs = [s for s in path_only.split("/") if s]
    if not segs:
        return "/"
    if len(segs) == 1:
        return f"/{segs[0]}"
    return "/" + "/".join(segs[:-1])


def seed_frontier_blackboard(
    bb_store: str,
    origin: str | None,
    surfaces: list[dict[str, Any]],
) -> int:
    harness_bin = os.environ.get("QIOQIO_HARNESS_BIN") or shutil.which("qioqio-harness")
    if not harness_bin or not bb_store:
        return 0
    now_iso = dt.datetime.now(dt.timezone.utc).isoformat().replace("+00:00", "Z")
    seeded = 0

    def bb_exists(key: str) -> bool:
        p = subprocess.run(
            [harness_bin, "bb", "read", "--store", bb_store, "--backend", "sqlite_wal", "--key", key, "--json"],
            capture_output=True,
            text=True,
            timeout=10,
        )
        return p.returncode == 0 and p.stdout.strip() not in ("", "null", "None")

    def bb_write(key: str, layer: str, value_obj: Any) -> bool:
        p = subprocess.run(
            [
                harness_bin,
                "bb",
                "write",
                "--store",
                bb_store,
                "--backend",
                "sqlite_wal",
                "--key",
                key,
                "--layer",
                layer,
                "--kind",
                "fact",
                "--author",
                "http_probe",
                "--value",
                json.dumps(value_obj, ensure_ascii=False),
            ],
            capture_output=True,
            text=True,
            timeout=10,
        )
        return p.returncode == 0

    if origin:
        aid = f"target-origin-{fnv1a_hex(origin.encode())[:8]}"
        akey = f"frontier/asset/{aid}"
        if not bb_exists(akey):
            bb_write(
                akey,
                "core",
                {
                    "id": aid,
                    "kind": "target_origin",
                    "handle": origin,
                    "target": origin,
                    "status": "active",
                    "updated_at": now_iso,
                },
            )

    for surf in surfaces:
        skey = surf["surface_key"]
        is_decoy = bool(surf.get("is_decoy_candidate", False))
        prio = 0.05 if is_decoy else 1.0
        for dim in surf.get("dimensions", ["auth:unauth"]):
            h = fnv1a_hex(f"{skey}\0{dim}".encode())
            ckey = f"frontier/cell/{slugify(skey)}-{slugify(dim)}-{h[:10]}"
            if bb_exists(ckey):
                continue
            cell = {
                "cell_key": ckey,
                "surface_key": skey,
                "dimension": dim,
                "path_prefix": derive_path_prefix(skey),
                "state": {"status": "uncovered"},
                "base_priority": prio,
                "is_decoy_candidate": is_decoy,
                "consecutive_scoped_strikes": 0,
                "circuit_broken": False,
                "updated_at": now_iso,
            }
            if bb_write(ckey, "working", cell):
                seeded += 1
    return seeded


def probe(
    url: str,
    method: str = "GET",
    headers: dict[str, str] | None = None,
    data: bytes | None = None,
    timeout: float = 10.0,
    max_js: int = 5,
    seed_frontier: bool = False,
    bb_store: str | None = None,
) -> dict[str, Any]:
    hdrs = dict(headers or {})
    hdrs.setdefault("User-Agent", "qioqio-http-probe/1.0")
    status, final_url, resp_headers, body = fetch_url(url, method, hdrs, data, timeout)
    origin = normalize_origin(final_url)

    kept_headers = [(k, v) for k, v in resp_headers if k.lower() in KEY_HEADERS]
    parser = SurfaceParser(final_url, origin)
    parser.feed(body)
    parser.close()

    # Check header Location routes
    for k, v in kept_headers:
        if k.lower() == "location":
            p = resolve_same_origin_path(v, final_url, origin)
            if p:
                parser._add_trusted(p, "GET", "header_location", ["auth:unauth", "auth:role_a"])

    # Scan inline scripts + up to `max_js` same-origin external scripts
    js_routes: list[str] = []
    for inline in parser.inline_scripts:
        js_routes.extend(extract_js_routes(inline, final_url, origin))
    fetched_js: list[str] = []
    for src_path in parser.script_srcs[:max_js]:
        js_url = urllib.parse.urljoin(final_url, src_path)
        try:
            st, _, _, js_body = fetch_url(js_url, "GET", hdrs, None, min(timeout, 6.0))
            if 200 <= st < 400:
                fetched_js.append(src_path)
                js_routes.extend(extract_js_routes(js_body, js_url, origin))
        except Exception:
            continue

    for jr in js_routes:
        parser._add_trusted(jr, "API", "script_api_route", ["auth:unauth", "auth:role_a", "injection"])

    surfaces: list[dict[str, Any]] = []
    for path, info in sorted(parser.trusted_routes.items()):
        surfaces.append({**info, "is_decoy_candidate": False})
    for path, src_kind in sorted(parser.suspicious_routes.items()):
        if path in parser.trusted_routes:
            continue
        surfaces.append(
            {
                "surface_key": f"GET {path}",
                "path": path,
                "source": src_kind,
                "dimensions": ["auth:unauth"],
                "is_decoy_candidate": True,
            }
        )

    seeded_cells = 0
    if seed_frontier:
        store = bb_store or os.environ.get("QIOQIO_BLACKBOARD_PATH", "")
        seeded_cells = seed_frontier_blackboard(store, origin, surfaces)

    return {
        "request_url": url,
        "final_url": final_url,
        "origin": origin,
        "status": status,
        "title": " ".join("".join(parser.title_parts).split()),
        "headers": kept_headers,
        "forms": parser.forms,
        "hidden_inputs": parser.hidden_inputs,
        "comments": parser.comments,
        "scripts": parser.script_srcs,
        "scripts_scanned": fetched_js,
        "surfaces": surfaces,
        "seeded_frontier_cells": seeded_cells,
    }


def format_report(res: dict[str, Any]) -> str:
    lines = [f"[HTTP {res['status']}] {res['final_url']}"]
    if res["title"]:
        lines.append(f"Title: {res['title']}")
    if res["headers"]:
        lines.append("Headers: " + " | ".join(f"{k}: {v}" for k, v in res["headers"]))
    if res["forms"]:
        f_strs = []
        for f in res["forms"]:
            fields = f" [fields: {', '.join(f['fields'])}]" if f["fields"] else ""
            tag = " [HIDDEN_FORM]" if f.get("hidden") else ""
            f_strs.append(f"{f['method']} {f['action']}{fields}{tag}")
        lines.append("Forms: " + " ; ".join(f_strs))
    if res["hidden_inputs"]:
        hi = ", ".join(f"{h['name']}={h['value']!r}" for h in res["hidden_inputs"])
        lines.append(f"Hidden Inputs: {hi}")
    if res["comments"]:
        lines.append("HTML Comments:")
        for c in res["comments"][:20]:
            lines.append(f"  <!-- {c} -->")
    if res["scripts"]:
        lines.append("Scripts: " + ", ".join(res["scripts"]))
    trusted = [s["surface_key"] for s in res["surfaces"] if not s["is_decoy_candidate"]]
    decoys = [s for s in res["surfaces"] if s["is_decoy_candidate"]]
    if trusted:
        lines.append("Routes: " + ", ".join(trusted))
    for d in decoys:
        lines.append(f"[LOW_TRUST_DECOY_CANDIDATE] {d['path']} ({d['source']})")
    if res["seeded_frontier_cells"]:
        lines.append(f"FrontierMatrix Seeded: +{res['seeded_frontier_cells']} cells")
    return "\n".join(lines)


def main() -> int:
    ap = argparse.ArgumentParser(description="Context-aware HTTP/HTML/JS surface prober")
    ap.add_argument("url", help="Target URL (http://... or https://...)")
    ap.add_argument("-X", "--method", default="GET")
    ap.add_argument("-H", "--header", action="append", default=[], help="Extra header 'Name: Value'")
    ap.add_argument("-b", "--cookie", default="", help="Cookie header value")
    ap.add_argument("-d", "--data", default=None, help="Request body")
    ap.add_argument("--timeout", type=float, default=10.0)
    ap.add_argument("--max-js", type=int, default=5, help="Max same-origin external JS files to scan")
    ap.add_argument("--seed-frontier", action="store_true", help="Seed discovered routes into M04 FrontierMatrix")
    ap.add_argument("--bb-store", default="", help="Blackboard sqlite path (default: $QIOQIO_BLACKBOARD_PATH)")
    ap.add_argument("--json", action="store_true", help="Output structured JSON")
    args = ap.parse_args()

    headers: dict[str, str] = {}
    for h in args.header:
        if ":" in h:
            k, v = h.split(":", 1)
            headers[k.strip()] = v.strip()
    if args.cookie:
        headers["Cookie"] = args.cookie
    body_bytes = args.data.encode("utf-8") if args.data is not None else None

    try:
        res = probe(
            args.url,
            method=args.method,
            headers=headers,
            data=body_bytes,
            timeout=args.timeout,
            max_js=args.max_js,
            seed_frontier=args.seed_frontier,
            bb_store=args.bb_store or None,
        )
    except Exception as exc:
        print(f"ERROR probing {args.url}: {exc}", file=sys.stderr)
        return 1

    if args.json:
        print(json.dumps(res, ensure_ascii=False, indent=2))
    else:
        print(format_report(res))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
