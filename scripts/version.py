#!/usr/bin/env python3
"""QioQio monorepo SemVer management and automated release tool.

Rules:
- Single source of truth (SSOT): root Cargo.toml [workspace.package].version.
- Unbounded 0.y.z minor progression: 0.8.0 -> 0.9.0 -> 0.10.0 -> 0.11.0 -> ...
  (never auto-rolls 0.9 into 1.0.0; 1.0.0 requires explicit `major` or `--to`).
- Synchronizes Cargo.toml, Cargo.lock (workspace crates only),
  gateway/extension/manifest.json, and CHANGELOG.md.
"""

from __future__ import annotations

import argparse
import datetime as dt
import functools
import glob
import json
import re
import subprocess
import sys
import tomllib
from dataclasses import dataclass
from pathlib import Path
from typing import Any

SEMVER_RE = re.compile(
    r"^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)"
    r"(?:-([0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*))?$"
)
PRERELEASE_ID_RE = re.compile(r"^[0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*$")
PRERELEASE_NUM_SUFFIX_RE = re.compile(r"^(.+)\.(0|[1-9][0-9]*)$")
CONVENTIONAL_COMMIT_RE = re.compile(r"^([a-zA-Z]+)(?:\([^)]*\))?(!)?:\s*(.+)$")


class VersionError(Exception):
    """Domain error for invalid versions, drift, or preflight failures."""


def _validate_prerelease(pre: str) -> None:
    if not PRERELEASE_ID_RE.match(pre):
        raise VersionError(f"Invalid SemVer prerelease identifier: {pre!r}")
    for part in pre.split("."):
        if part.isdigit() and len(part) > 1 and part.startswith("0"):
            raise VersionError(
                f"Numeric prerelease identifier must not have leading zeros: {part!r}"
            )


def _prerelease_cmp_key(pre: str) -> list[tuple[int, int | str]]:
    parts: list[tuple[int, int | str]] = []
    for ident in pre.split("."):
        if ident.isdigit():
            parts.append((0, int(ident)))
        else:
            parts.append((1, ident))
    return parts


@functools.total_ordering
@dataclass(frozen=True)
class SemVer:
    """Strict SemVer 2.0.0 representation (without build metadata)."""

    major: int
    minor: int
    patch: int
    prerelease: str | None = None

    @classmethod
    def parse(cls, raw: str) -> "SemVer":
        s = raw.strip()
        if s.startswith("v"):
            s = s[1:]
        match = SEMVER_RE.match(s)
        if not match:
            raise VersionError(f"Invalid SemVer string: {raw!r}")
        major, minor, patch = int(match.group(1)), int(match.group(2)), int(match.group(3))
        prerelease = match.group(4)
        if prerelease is not None:
            _validate_prerelease(prerelease)
        return cls(major=major, minor=minor, patch=patch, prerelease=prerelease)

    @property
    def core(self) -> str:
        return f"{self.major}.{self.minor}.{self.patch}"

    @property
    def tag(self) -> str:
        return f"v{self}"

    def __str__(self) -> str:
        if self.prerelease is None:
            return self.core
        return f"{self.core}-{self.prerelease}"

    def __lt__(self, other: object) -> bool:
        if not isinstance(other, SemVer):
            return NotImplemented
        a_core = (self.major, self.minor, self.patch)
        b_core = (other.major, other.minor, other.patch)
        if a_core != b_core:
            return a_core < b_core
        if self.prerelease is None and other.prerelease is None:
            return False
        if self.prerelease is None:
            return False  # stable > prerelease
        if other.prerelease is None:
            return True  # prerelease < stable
        return _prerelease_cmp_key(self.prerelease) < _prerelease_cmp_key(other.prerelease)


def compute_next(
    current: SemVer,
    kind: str,
    pre: str | None = None,
    bump_base: str = "minor",
) -> SemVer:
    """Compute the next SemVer without capping minor at 0.9."""
    if kind == "patch":
        if current.prerelease is not None:
            raise VersionError(
                f"Cannot bump patch on prerelease {current}; use 'graduate' or '--to'"
            )
        return SemVer(current.major, current.minor, current.patch + 1, None)

    if kind == "minor":
        # Unbounded minor progression: 0.9.x -> 0.10.0, 0.10.x -> 0.11.0.
        return SemVer(current.major, current.minor + 1, 0, None)

    if kind == "major":
        return SemVer(current.major + 1, 0, 0, None)

    if kind == "graduate":
        if current.prerelease is None:
            raise VersionError(f"Version {current} is already stable; cannot graduate")
        return SemVer(current.major, current.minor, current.patch, None)

    if kind == "prerelease":
        if pre is not None:
            _validate_prerelease(pre)
        if current.prerelease is not None:
            match = PRERELEASE_NUM_SUFFIX_RE.match(current.prerelease)
            if match:
                label, num_str = match.group(1), match.group(2)
                if pre is None or pre == label:
                    next_pre = f"{label}.{int(num_str) + 1}"
                else:
                    next_pre = f"{pre}.1"
            else:
                if pre is None or pre == current.prerelease:
                    next_pre = f"{current.prerelease}.1"
                else:
                    next_pre = f"{pre}.1"
            return SemVer(current.major, current.minor, current.patch, next_pre)

        if bump_base not in ("patch", "minor", "major"):
            raise VersionError(f"Unsupported --bump-base: {bump_base!r}")
        base = compute_next(current, bump_base)
        label = pre or "rc"
        return SemVer(base.major, base.minor, base.patch, f"{label}.1")

    raise VersionError(f"Unsupported bump kind: {kind!r}")


@dataclass(frozen=True)
class WorkspaceCrate:
    rel_path: str
    name: str
    uses_workspace_version: bool
    explicit_version: str | None


@dataclass(frozen=True)
class WorkspaceInfo:
    root: Path
    version: SemVer
    crates: list[WorkspaceCrate]


def discover_workspace(root: Path) -> WorkspaceInfo:
    """Discover root workspace version and all deduplicated member crates."""
    cargo_toml_path = root / "Cargo.toml"
    if not cargo_toml_path.is_file():
        raise VersionError(f"Missing root Cargo.toml at {cargo_toml_path}")

    with cargo_toml_path.open("rb") as f:
        root_doc = tomllib.load(f)

    ws = root_doc.get("workspace")
    if not isinstance(ws, dict):
        raise VersionError("Root Cargo.toml has no [workspace] table")

    ws_pkg = ws.get("package")
    if not isinstance(ws_pkg, dict) or "version" not in ws_pkg:
        raise VersionError("Root Cargo.toml missing [workspace.package].version")

    raw_ver = ws_pkg["version"]
    if not isinstance(raw_ver, str):
        raise VersionError("[workspace.package].version must be a string")
    version = SemVer.parse(raw_ver)

    patterns = ws.get("members", [])
    excludes = {
        (root / ex).resolve()
        for ex in ws.get("exclude", [])
        if isinstance(ex, str)
    }

    seen_dirs: set[Path] = set()
    member_dirs: list[Path] = []
    for pattern in patterns:
        if not isinstance(pattern, str):
            continue
        abs_pattern = str(root / pattern)
        for match_str in sorted(glob.glob(abs_pattern)):
            p = Path(match_str).resolve()
            if not p.is_dir():
                continue
            if p in excludes or not (p / "Cargo.toml").is_file():
                continue
            if p not in seen_dirs:
                seen_dirs.add(p)
                member_dirs.append(p)

    member_dirs.sort(key=lambda p: p.relative_to(root.resolve()).as_posix())
    crates: list[WorkspaceCrate] = []
    for mdir in member_dirs:
        rel = mdir.relative_to(root.resolve()).as_posix()
        with (mdir / "Cargo.toml").open("rb") as f:
            mdoc = tomllib.load(f)
        pkg = mdoc.get("package")
        if not isinstance(pkg, dict) or "name" not in pkg:
            raise VersionError(f"Member {rel}/Cargo.toml missing [package].name")
        pkg_name = str(pkg["name"])
        pkg_ver = pkg.get("version")
        uses_ws = isinstance(pkg_ver, dict) and pkg_ver.get("workspace") is True
        explicit_ver = pkg_ver if isinstance(pkg_ver, str) else None
        crates.append(
            WorkspaceCrate(
                rel_path=rel,
                name=pkg_name,
                uses_workspace_version=uses_ws,
                explicit_version=explicit_ver,
            )
        )

    return WorkspaceInfo(root=root, version=version, crates=crates)


def _run_git(root: Path, args: list[str], check: bool = True) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        ["git", *args],
        cwd=root,
        text=True,
        capture_output=True,
        check=check,
    )


def _is_git_repo(root: Path) -> bool:
    try:
        res = _run_git(root, ["rev-parse", "--is-inside-work-tree"], check=False)
        return res.returncode == 0 and res.stdout.strip() == "true"
    except FileNotFoundError:
        return False


def _latest_git_tag(root: Path) -> str | None:
    if not _is_git_repo(root):
        return None
    res = _run_git(root, ["tag", "--list", "v*", "--sort=-v:refname"], check=False)
    if res.returncode != 0:
        return None
    tags = [line.strip() for line in res.stdout.splitlines() if line.strip()]
    return tags[0] if tags else None


def _commits_since_tag(root: Path, tag: str | None) -> list[str]:
    if not _is_git_repo(root):
        return []
    rev_range = f"{tag}..HEAD" if tag else "HEAD"
    res = _run_git(root, ["log", rev_range, "--format=%s"], check=False)
    if res.returncode != 0:
        return []
    return [
        line.strip()
        for line in res.stdout.splitlines()
        if line.strip() and not line.strip().startswith("chore(release):")
    ]


def _render_cargo_toml(content: str, target: SemVer) -> str:
    lines = content.splitlines(keepends=True)
    section = ""
    replaced = 0
    out: list[str] = []
    header_re = re.compile(r"^\s*\[([^\]]+)\]\s*(?:#.*)?$")
    ver_re = re.compile(r'^(\s*version\s*=\s*")([^"]*)(".*)$')

    for line in lines:
        stripped = line.strip()
        if not stripped.startswith("#"):
            h_match = header_re.match(stripped)
            if h_match:
                section = h_match.group(1).strip()
        if section == "workspace.package":
            v_match = ver_re.match(line.rstrip("\r\n"))
            if v_match:
                ending = line[len(line.rstrip("\r\n")) :]
                line = f"{v_match.group(1)}{target}{v_match.group(3)}{ending}"
                replaced += 1
        out.append(line)

    if replaced != 1:
        raise VersionError(
            f"Expected exactly 1 version field in [workspace.package], found {replaced}"
        )
    return "".join(out)


def _iter_cargo_lock_packages(content: str) -> list[dict[str, Any]]:
    """Parse [[package]] blocks into metadata dicts preserving source span."""
    lines = content.splitlines(keepends=True)
    blocks: list[dict[str, Any]] = []
    cur_start: int | None = None

    def flush(end_idx: int) -> None:
        if cur_start is None:
            return
        name: str | None = None
        version: str | None = None
        has_source = False
        ver_line_idx: int | None = None
        for idx in range(cur_start + 1, end_idx):
            s = lines[idx].strip()
            if s.startswith("name = "):
                m = re.match(r'^name\s*=\s*"([^"]+)"', s)
                if m:
                    name = m.group(1)
            elif s.startswith("version = "):
                m = re.match(r'^version\s*=\s*"([^"]+)"', s)
                if m:
                    version = m.group(1)
                    ver_line_idx = idx
            elif s.startswith("source = "):
                has_source = True
        blocks.append(
            {
                "name": name,
                "version": version,
                "has_source": has_source,
                "ver_line_idx": ver_line_idx,
            }
        )

    for i, line in enumerate(lines):
        if line.strip() == "[[package]]":
            flush(i)
            cur_start = i
    flush(len(lines))
    return blocks


def _render_cargo_lock(content: str, workspace_names: set[str], target: SemVer) -> str:
    lines = content.splitlines(keepends=True)
    blocks = _iter_cargo_lock_packages(content)
    seen_local: set[str] = set()
    ver_re = re.compile(r'^(\s*version\s*=\s*")([^"]*)(".*)$')

    for blk in blocks:
        name = blk["name"]
        if name in workspace_names and not blk["has_source"]:
            idx = blk["ver_line_idx"]
            if idx is None:
                raise VersionError(f"Cargo.lock entry for {name!r} has no version line")
            line = lines[idx]
            m = ver_re.match(line.rstrip("\r\n"))
            if not m:
                raise VersionError(f"Malformed version line in Cargo.lock for {name!r}")
            ending = line[len(line.rstrip("\r\n")) :]
            lines[idx] = f"{m.group(1)}{target}{m.group(3)}{ending}"
            seen_local.add(name)

    missing = sorted(workspace_names - seen_local)
    if missing:
        raise VersionError(f"Workspace crates missing from Cargo.lock: {', '.join(missing)}")
    return "".join(lines)


def _render_extension_manifest(content: str, target: SemVer) -> str:
    data = json.loads(content)
    if not isinstance(data, dict):
        raise VersionError("manifest.json must be a JSON object")

    new_data: dict[str, Any] = {}
    inserted_version = False
    for key, val in data.items():
        if key == "version_name":
            continue
        if key == "version":
            new_data["version"] = target.core
            if target.prerelease is not None:
                new_data["version_name"] = str(target)
            inserted_version = True
        else:
            new_data[key] = val

    if not inserted_version:
        raise VersionError("manifest.json missing 'version' key")

    return json.dumps(new_data, indent=2, ensure_ascii=False) + "\n"


def _group_commits_to_changelog(commits: list[str]) -> list[str]:
    added: list[str] = []
    fixed: list[str] = []
    changed: list[str] = []

    for msg in commits:
        m = CONVENTIONAL_COMMIT_RE.match(msg)
        if m:
            kind = m.group(1).lower()
            subject = m.group(3).strip()
            entry = f"- {subject}"
            if kind == "feat":
                added.append(entry)
            elif kind == "fix":
                fixed.append(entry)
            else:
                changed.append(entry)
        else:
            changed.append(f"- {msg}")

    lines: list[str] = []
    for title, items in (("Added", added), ("Fixed", fixed), ("Changed", changed)):
        if items:
            if lines:
                lines.append("")
            lines.append(f"### {title}")
            lines.extend(items)

    if not lines:
        return ["- Maintenance release."]
    return lines


def _render_changelog(
    content: str,
    target: SemVer,
    release_date: str,
    commits: list[str],
) -> tuple[str, list[str]]:
    if re.search(rf"^## \[{re.escape(str(target))}\](?:\s|$)", content, flags=re.MULTILINE):
        raise VersionError(f"CHANGELOG.md already contains section ## [{target}]")

    lines = content.splitlines()
    unreleased_idx: int | None = None
    next_heading_idx: int | None = None
    for i, line in enumerate(lines):
        if line.strip() == "## [Unreleased]":
            unreleased_idx = i
        elif unreleased_idx is not None and line.startswith("## ["):
            next_heading_idx = i
            break

    if unreleased_idx is None:
        raise VersionError("CHANGELOG.md missing '## [Unreleased]' heading")

    end_idx = next_heading_idx if next_heading_idx is not None else len(lines)
    raw_body = lines[unreleased_idx + 1 : end_idx]

    meaningful = [
        ln
        for ln in raw_body
        if ln.strip() and not (ln.strip().startswith("<!--") and ln.strip().endswith("-->"))
    ]
    if meaningful:
        # Trim outer blank lines from existing Unreleased content.
        trimmed = list(raw_body)
        while trimmed and not trimmed[0].strip():
            trimmed.pop(0)
        while trimmed and not trimmed[-1].strip():
            trimmed.pop()
        section_body = trimmed
    else:
        section_body = _group_commits_to_changelog(commits)

    new_lines = (
        lines[: unreleased_idx + 1]
        + ["", f"## [{target}] - {release_date}", ""]
        + section_body
        + ([""] if end_idx < len(lines) else [])
        + lines[end_idx:]
    )
    rendered = "\n".join(new_lines).rstrip() + "\n"
    return rendered, section_body


def extract_changelog_notes(content: str, version: SemVer) -> str:
    lines = content.splitlines()
    pattern = re.compile(rf"^## \[{re.escape(str(version))}\](?:\s+-\s+.*)?$")
    start_idx: int | None = None
    end_idx = len(lines)

    for i, line in enumerate(lines):
        if start_idx is None:
            if pattern.match(line.strip()):
                start_idx = i + 1
        elif line.startswith("## ["):
            end_idx = i
            break

    if start_idx is None:
        raise VersionError(f"CHANGELOG.md has no section for version {version}")

    body = lines[start_idx:end_idx]
    while body and not body[0].strip():
        body.pop(0)
    while body and not body[-1].strip():
        body.pop()
    return "\n".join(body) + ("\n" if body else "")


def run_check(
    ws: WorkspaceInfo,
    tag: str | None = None,
    require_changelog_entry: bool = False,
) -> list[str]:
    """Return list of human-readable errors (empty means pass)."""
    errors: list[str] = []
    expected = str(ws.version)

    # 1. Workspace members inherit workspace version.
    for crate in ws.crates:
        if not crate.uses_workspace_version:
            errors.append(
                f"{crate.rel_path}/Cargo.toml ({crate.name}) must use `version.workspace = true` "
                f"(found {crate.explicit_version!r})"
            )

    # 2. Cargo.lock workspace entries match.
    lock_path = ws.root / "Cargo.lock"
    if lock_path.is_file():
        blocks = _iter_cargo_lock_packages(lock_path.read_text(encoding="utf-8"))
        local_versions = {
            blk["name"]: blk["version"]
            for blk in blocks
            if blk["name"] is not None and not blk["has_source"]
        }
        for crate in ws.crates:
            if crate.name not in local_versions:
                errors.append(f"Cargo.lock missing local workspace package {crate.name!r}")
            elif local_versions[crate.name] != expected:
                errors.append(
                    f"Cargo.lock version mismatch for {crate.name!r}: "
                    f"got {local_versions[crate.name]!r}, expected {expected!r}"
                )

    # 3. Browser extension manifest.json matches core + prerelease version_name.
    manifest_path = ws.root / "gateway" / "extension" / "manifest.json"
    if manifest_path.is_file():
        try:
            mdata = json.loads(manifest_path.read_text(encoding="utf-8"))
            m_ver = mdata.get("version")
            m_vname = mdata.get("version_name")
            if m_ver != ws.version.core:
                errors.append(
                    f"gateway/extension/manifest.json version mismatch: "
                    f"got {m_ver!r}, expected {ws.version.core!r}"
                )
            if ws.version.prerelease is not None:
                if m_vname != expected:
                    errors.append(
                        f"gateway/extension/manifest.json version_name mismatch: "
                        f"got {m_vname!r}, expected {expected!r}"
                    )
            elif m_vname is not None:
                errors.append(
                    f"gateway/extension/manifest.json must not set version_name on stable release "
                    f"(found {m_vname!r})"
                )
        except json.JSONDecodeError as exc:
            errors.append(f"Invalid JSON in gateway/extension/manifest.json: {exc}")

    # 4. CHANGELOG.md invariants.
    changelog_path = ws.root / "CHANGELOG.md"
    if changelog_path.is_file():
        ch_text = changelog_path.read_text(encoding="utf-8")
        if "## [Unreleased]" not in ch_text:
            errors.append("CHANGELOG.md missing '## [Unreleased]' heading")
        if require_changelog_entry:
            try:
                extract_changelog_notes(ch_text, ws.version)
            except VersionError as exc:
                errors.append(str(exc))
    elif require_changelog_entry:
        errors.append("CHANGELOG.md not found (required by --require-changelog-entry)")

    # 5. Tag match check.
    if tag is not None:
        normalized_tag = tag.removeprefix("refs/tags/")
        if normalized_tag != ws.version.tag:
            errors.append(
                f"Tag {normalized_tag!r} does not match workspace version tag {ws.version.tag!r}"
            )

    return errors


def _managed_files(root: Path) -> list[Path]:
    candidates = [
        root / "Cargo.toml",
        root / "Cargo.lock",
        root / "gateway" / "extension" / "manifest.json",
        root / "CHANGELOG.md",
    ]
    return [p for p in candidates if p.is_file()]


def _cmd_current(ws: WorkspaceInfo, as_json: bool) -> int:
    latest_tag = _latest_git_tag(ws.root)
    commits = _commits_since_tag(ws.root, latest_tag)
    next_candidates: dict[str, str | None] = {
        "minor": str(compute_next(ws.version, "minor")),
        "major": str(compute_next(ws.version, "major")),
        "prerelease_rc": str(compute_next(ws.version, "prerelease", pre="rc")),
    }
    if ws.version.prerelease is None:
        next_candidates["patch"] = str(compute_next(ws.version, "patch"))
        next_candidates["graduate"] = None
    else:
        next_candidates["patch"] = None
        next_candidates["graduate"] = str(compute_next(ws.version, "graduate"))

    if as_json:
        payload = {
            "version": str(ws.version),
            "core": ws.version.core,
            "major": ws.version.major,
            "minor": ws.version.minor,
            "patch": ws.version.patch,
            "prerelease": ws.version.prerelease,
            "tag": ws.version.tag,
            "workspace_crates": len(ws.crates),
            "latest_git_tag": latest_tag,
            "commits_since_tag": len(commits),
            "next_candidates": next_candidates,
        }
        print(json.dumps(payload, indent=2, ensure_ascii=False))
    else:
        print(str(ws.version))
    return 0


def _cmd_next(
    ws: WorkspaceInfo,
    kind: str,
    pre: str | None,
    bump_base: str,
    as_json: bool,
) -> int:
    nxt = compute_next(ws.version, kind, pre=pre, bump_base=bump_base)
    if as_json:
        print(
            json.dumps(
                {
                    "current": str(ws.version),
                    "next": str(nxt),
                    "tag": nxt.tag,
                },
                indent=2,
                ensure_ascii=False,
            )
        )
    else:
        print(str(nxt))
    return 0


def _cmd_check(
    ws: WorkspaceInfo,
    tag: str | None,
    require_changelog_entry: bool,
    as_json: bool,
) -> int:
    errors = run_check(ws, tag=tag, require_changelog_entry=require_changelog_entry)
    ok = len(errors) == 0
    if as_json:
        print(
            json.dumps(
                {
                    "ok": ok,
                    "version": str(ws.version),
                    "tag": ws.version.tag,
                    "workspace_crates": len(ws.crates),
                    "errors": errors,
                },
                indent=2,
                ensure_ascii=False,
            )
        )
    else:
        if ok:
            print(f"OK: workspace version {ws.version} ({len(ws.crates)} crates) is consistent.")
        else:
            for err in errors:
                print(f"ERROR: {err}", file=sys.stderr)
    return 0 if ok else 1


def _resolve_target(
    current: SemVer,
    kind: str | None,
    to: str | None,
    pre: str | None,
    bump_base: str,
    allow_downgrade: bool,
) -> SemVer:
    if bool(kind) == bool(to):
        raise VersionError("Specify exactly one of bump kind or --to <version>")
    target = SemVer.parse(to) if to else compute_next(current, kind or "", pre=pre, bump_base=bump_base)
    if not allow_downgrade and target <= current:
        raise VersionError(
            f"Target version {target} must be greater than current {current} "
            "(pass --allow-downgrade to override)"
        )
    return target


def _perform_bump(
    ws: WorkspaceInfo,
    target: SemVer,
    release_date: str,
    no_changelog: bool,
    no_lock: bool,
    dry_run: bool,
) -> dict[str, Any]:
    root = ws.root
    updates: list[tuple[Path, str]] = []
    changed_files: list[str] = []
    changelog_preview: list[str] = []

    cargo_toml_path = root / "Cargo.toml"
    new_cargo_toml = _render_cargo_toml(cargo_toml_path.read_text(encoding="utf-8"), target)
    updates.append((cargo_toml_path, new_cargo_toml))
    changed_files.append("Cargo.toml")

    lock_path = root / "Cargo.lock"
    if not no_lock and lock_path.is_file():
        ws_names = {c.name for c in ws.crates}
        new_lock = _render_cargo_lock(lock_path.read_text(encoding="utf-8"), ws_names, target)
        updates.append((lock_path, new_lock))
        changed_files.append("Cargo.lock")

    manifest_path = root / "gateway" / "extension" / "manifest.json"
    if manifest_path.is_file():
        new_manifest = _render_extension_manifest(manifest_path.read_text(encoding="utf-8"), target)
        updates.append((manifest_path, new_manifest))
        changed_files.append("gateway/extension/manifest.json")

    changelog_path = root / "CHANGELOG.md"
    if not no_changelog and changelog_path.is_file():
        latest_tag = _latest_git_tag(root)
        commits = _commits_since_tag(root, latest_tag)
        new_changelog, preview = _render_changelog(
            changelog_path.read_text(encoding="utf-8"),
            target=target,
            release_date=release_date,
            commits=commits,
        )
        updates.append((changelog_path, new_changelog))
        changed_files.append("CHANGELOG.md")
        changelog_preview = preview

    if not dry_run:
        for path, content in updates:
            path.write_text(content, encoding="utf-8")

        if not no_lock and lock_path.is_file():
            try:
                res = subprocess.run(
                    ["cargo", "metadata", "--locked", "--format-version", "1", "--no-deps"],
                    cwd=root,
                    text=True,
                    capture_output=True,
                    check=False,
                )
                if res.returncode != 0:
                    raise VersionError(
                        f"cargo metadata --locked failed after Cargo.lock update:\n{res.stderr.strip()}"
                    )
            except FileNotFoundError:
                pass

        refreshed = discover_workspace(root)
        errors = run_check(refreshed, require_changelog_entry=not no_changelog)
        if errors:
            raise VersionError("Post-bump check failed:\n" + "\n".join(errors))

    return {
        "previous": str(ws.version),
        "version": str(target),
        "tag": target.tag,
        "dry_run": dry_run,
        "changed_files": changed_files,
        "changelog_preview": changelog_preview,
    }


def _cmd_bump(ws: WorkspaceInfo, args: argparse.Namespace) -> int:
    target = _resolve_target(
        current=ws.version,
        kind=args.kind,
        to=args.to,
        pre=args.pre,
        bump_base=args.bump_base,
        allow_downgrade=args.allow_downgrade,
    )
    release_date = args.date or dt.date.today().isoformat()
    result = _perform_bump(
        ws=ws,
        target=target,
        release_date=release_date,
        no_changelog=args.no_changelog,
        no_lock=args.no_lock,
        dry_run=args.dry_run,
    )
    if getattr(args, "json", False):
        print(json.dumps(result, indent=2, ensure_ascii=False))
    else:
        prefix = "[DRY-RUN] " if args.dry_run else ""
        print(f"{prefix}Bumped version: {result['previous']} -> {result['version']}")
        print(f"{prefix}Files: {', '.join(result['changed_files'])}")
    return 0


def _cmd_release(ws: WorkspaceInfo, args: argparse.Namespace) -> int:
    root = ws.root
    if not _is_git_repo(root):
        raise VersionError(f"{root} is not a git repository")

    target = _resolve_target(
        current=ws.version,
        kind=args.kind,
        to=args.to,
        pre=args.pre,
        bump_base=args.bump_base,
        allow_downgrade=False,
    )

    if not args.allow_dirty:
        status = _run_git(root, ["status", "--porcelain"]).stdout.strip()
        if status:
            raise VersionError(
                "Git working tree is not clean; commit/stash changes or pass --allow-dirty"
            )

    tag_exists = _run_git(
        root, ["rev-parse", "-q", "--verify", f"refs/tags/{target.tag}"], check=False
    )
    if tag_exists.returncode == 0:
        raise VersionError(f"Git tag {target.tag!r} already exists")

    release_date = args.date or dt.date.today().isoformat()
    result = _perform_bump(
        ws=ws,
        target=target,
        release_date=release_date,
        no_changelog=False,
        no_lock=False,
        dry_run=args.dry_run,
    )

    if args.dry_run:
        result["commit_message"] = f"chore(release): {target.tag}"
        result["pushed"] = False
        if getattr(args, "json", False):
            print(json.dumps(result, indent=2, ensure_ascii=False))
        else:
            print(f"[DRY-RUN] Would release {result['previous']} -> {target} (tag {target.tag})")
            print(f"[DRY-RUN] Files: {', '.join(result['changed_files'])}")
        return 0

    if not args.skip_tests:
        check_res = subprocess.run(
            ["cargo", "check", "--workspace", "--all-targets", "--locked"],
            cwd=root,
            text=True,
            capture_output=True,
            check=False,
        )
        if check_res.returncode != 0:
            raise VersionError(
                f"cargo check --workspace --all-targets --locked failed:\n{check_res.stderr.strip()}"
            )

    managed = [str(p.relative_to(root)) for p in _managed_files(root)]
    _run_git(root, ["add", "--", *managed])
    commit_msg = f"chore(release): {target.tag}"
    _run_git(root, ["commit", "-m", commit_msg])
    _run_git(root, ["tag", "-a", target.tag, "-m", f"Release {target.tag}"])

    pushed = False
    if args.push:
        _run_git(root, ["push"])
        _run_git(root, ["push", "origin", target.tag])
        pushed = True

    result["commit_message"] = commit_msg
    result["pushed"] = pushed
    result["push_hint"] = f"git push && git push origin {target.tag}"

    if getattr(args, "json", False):
        print(json.dumps(result, indent=2, ensure_ascii=False))
    else:
        print(f"Created release commit and tag {target.tag}")
        if not pushed:
            print(f"Next: {result['push_hint']}")
    return 0


def _cmd_notes(ws: WorkspaceInfo, version_str: str | None, as_json: bool) -> int:
    target = SemVer.parse(version_str) if version_str else ws.version
    changelog_path = ws.root / "CHANGELOG.md"
    if not changelog_path.is_file():
        raise VersionError("CHANGELOG.md not found")
    notes = extract_changelog_notes(changelog_path.read_text(encoding="utf-8"), target)
    if as_json:
        print(
            json.dumps(
                {"version": str(target), "tag": target.tag, "notes": notes},
                indent=2,
                ensure_ascii=False,
            )
        )
    else:
        sys.stdout.write(notes)
    return 0


def build_parser() -> argparse.ArgumentParser:
    common = argparse.ArgumentParser(add_help=False)
    common.add_argument(
        "--root",
        type=Path,
        default=argparse.SUPPRESS,
        help="Workspace root directory (defaults to repository root)",
    )
    common.add_argument(
        "--json",
        action="store_true",
        default=argparse.SUPPRESS,
        help="Emit machine-readable JSON output",
    )

    parser = argparse.ArgumentParser(
        prog="version.py",
        description="QioQio SemVer 0.y.z version & release manager",
        parents=[common],
    )
    sub = parser.add_subparsers(dest="command", required=True)

    sub.add_parser("current", parents=[common], help="Show current workspace version")

    p_next = sub.add_parser("next", parents=[common], help="Compute next SemVer")
    p_next.add_argument("kind", choices=["patch", "minor", "major", "prerelease", "graduate"])
    p_next.add_argument("--pre", default=None, help="Prerelease label (default: rc)")
    p_next.add_argument(
        "--bump-base",
        choices=["patch", "minor", "major"],
        default="minor",
        help="Base bump when starting a prerelease from a stable version",
    )

    p_check = sub.add_parser("check", parents=[common], help="Verify version consistency")
    p_check.add_argument("--tag", default=None, help="Assert tag vX.Y.Z matches workspace version")
    p_check.add_argument(
        "--require-changelog-entry",
        action="store_true",
        help="Require CHANGELOG.md to contain ## [<version>]",
    )

    p_bump = sub.add_parser("bump", parents=[common], help="Update version files")
    p_bump.add_argument(
        "kind",
        nargs="?",
        choices=["patch", "minor", "major", "prerelease", "graduate"],
        default=None,
    )
    p_bump.add_argument("--to", default=None, help="Explicit target SemVer")
    p_bump.add_argument("--pre", default=None, help="Prerelease label (default: rc)")
    p_bump.add_argument(
        "--bump-base",
        choices=["patch", "minor", "major"],
        default="minor",
    )
    p_bump.add_argument("--date", default=None, help="Release date (YYYY-MM-DD)")
    p_bump.add_argument("--no-changelog", action="store_true", help="Do not update CHANGELOG.md")
    p_bump.add_argument("--no-lock", action="store_true", help="Do not update Cargo.lock")
    p_bump.add_argument("--allow-downgrade", action="store_true")
    p_bump.add_argument("--dry-run", action="store_true")

    p_rel = sub.add_parser(
        "release",
        parents=[common],
        help="Bump version, verify workspace, commit, and create annotated git tag",
    )
    p_rel.add_argument(
        "kind",
        nargs="?",
        choices=["patch", "minor", "major", "prerelease", "graduate"],
        default=None,
    )
    p_rel.add_argument("--to", default=None, help="Explicit target SemVer")
    p_rel.add_argument("--pre", default=None, help="Prerelease label (default: rc)")
    p_rel.add_argument(
        "--bump-base",
        choices=["patch", "minor", "major"],
        default="minor",
    )
    p_rel.add_argument("--date", default=None, help="Release date (YYYY-MM-DD)")
    p_rel.add_argument("--allow-dirty", action="store_true")
    p_rel.add_argument("--skip-tests", action="store_true")
    p_rel.add_argument("--push", action="store_true")
    p_rel.add_argument("--dry-run", action="store_true")

    p_notes = sub.add_parser(
        "notes", parents=[common], help="Extract release notes from CHANGELOG.md"
    )
    p_notes.add_argument("--version", default=None, help="Target version (defaults to current)")

    return parser


def main(argv: list[str] | None = None) -> int:
    parser = build_parser()
    args = parser.parse_args(argv)
    default_root = Path(__file__).resolve().parent.parent
    root = getattr(args, "root", default_root).resolve()
    as_json = bool(getattr(args, "json", False))

    try:
        ws = discover_workspace(root)
        if args.command == "current":
            return _cmd_current(ws, as_json=as_json)
        if args.command == "next":
            return _cmd_next(ws, args.kind, args.pre, args.bump_base, as_json=as_json)
        if args.command == "check":
            return _cmd_check(
                ws,
                tag=args.tag,
                require_changelog_entry=args.require_changelog_entry,
                as_json=as_json,
            )
        if args.command == "bump":
            return _cmd_bump(ws, args)
        if args.command == "release":
            return _cmd_release(ws, args)
        if args.command == "notes":
            return _cmd_notes(ws, version_str=args.version, as_json=as_json)
        raise VersionError(f"Unknown command: {args.command}")
    except VersionError as exc:
        if as_json:
            print(json.dumps({"ok": False, "error": str(exc)}, indent=2, ensure_ascii=False))
        else:
            print(f"ERROR: {exc}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    raise SystemExit(main())
