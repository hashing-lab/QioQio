"""Optional, fully revocable PATH shims for CLI agent integration (stage 3 D).

A shim is a tiny POSIX script in a QioQio-owned bin directory:

    ~/.local/share/qioqio/bin/codex      -> `qioqio launch --agent codex -- "$@"`

so typing `codex` starts the *real* binary through the AgentLaunchManager
with a dedicated proxy entry.  Hard rules implemented here:

  * the real Homebrew/npm/installer binary is never overwritten; shims live
    only in the QioQio shim dir and refuse to replace non-QioQio files;
  * resolving the real executable always excludes the shim directory itself
    and records the symlink-realpath (Homebrew/versions);
  * the shell PATH block is idempotent, marker-delimited, backed up and
    fully reversible — and this round NOTHING ever writes the user's shell
    files: the block is only rendered for the user to paste, and every
    mutating function acts on explicit paths passed in (tests use tmp dirs).
  * when the router is unavailable the shim fails loudly by default; direct
    execution requires the user's explicit `--on-unavailable direct`.
"""

from __future__ import annotations

import json
import os
import shutil
import stat
import sys
import time
from pathlib import Path
from typing import Any

SHIM_DIR_ENV = "QIOQIO_SHIM_DIR"
SHIM_MARKER_BEGIN = "# >>> qioqio cli-integration >>>"
SHIM_MARKER_END = "# <<< qioqio cli-integration <<<"
SHIM_ID_LINE = "# qioqio cli-integration shim"
METADATA_FILE = "shims.json"

#: Well-known agent command names; `install` accepts any name.
KNOWN_AGENTS = ("codex", "claude")


class ShimError(RuntimeError):
    """Raised when a shim operation would violate a safety rule."""


def shim_dir(override: str | Path | None = None) -> Path:
    if override:
        return Path(override).expanduser().resolve()
    env = os.environ.get(SHIM_DIR_ENV)
    if env:
        return Path(env).expanduser().resolve()
    return Path.home() / ".local" / "share" / "qioqio" / "bin"


def metadata_path(directory: Path | None = None) -> Path:
    return shim_dir(directory) / METADATA_FILE


# -- real-binary resolution ---------------------------------------------------


def _path_entries(path: str | None = None) -> list[Path]:
    return [
        Path(entry)
        for entry in (path or os.environ.get("PATH") or os.defpath).split(os.pathsep)
        if entry
    ]


def resolve_real_command(
    name: str,
    *,
    exclude_dirs: list[Path | str] | None = None,
    path: str | None = None,
) -> str:
    """Resolve `name` to the real executable, skipping QioQio shims.

    Walks PATH in order but never returns anything inside the shim
    directory, so an installed shim can never resolve to itself.  Symlinks
    (Homebrew, version managers) are reported via realpath.  Returns "" when
    no real binary exists — callers must fail loudly, never shim-loop.
    """

    if not name or name.startswith("/"):
        if name and os.path.isfile(name):
            return str(Path(name).resolve())
        return ""
    excluded = [Path(item).resolve() for item in (exclude_dirs or [])]
    if not any(Path(shim_dir()).resolve() == item for item in excluded):
        excluded.append(shim_dir().resolve())
    for entry in _path_entries(path):
        try:
            resolved_entry = entry.resolve()
        except OSError:
            resolved_entry = entry
        if resolved_entry in excluded:
            continue
        candidate = entry / name
        if candidate.is_file() and os.access(candidate, os.X_OK):
            return str(Path(os.path.realpath(candidate)))
    return ""


def _read_metadata(directory: Path | None = None) -> dict[str, Any]:
    path = metadata_path(directory)
    try:
        data = json.loads(path.read_text(encoding="utf-8"))
    except (OSError, json.JSONDecodeError):
        return {}
    return data if isinstance(data, dict) else {}


def _write_metadata(metadata: dict[str, Any], directory: Path | None = None) -> None:
    path = metadata_path(directory)
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(metadata, ensure_ascii=False, indent=2, sort_keys=True) + "\n", encoding="utf-8")
    os.chmod(path, 0o644)


def _is_qioqio_shim(path: Path) -> bool:
    try:
        head = path.read_text(encoding="utf-8")[:200]
    except (OSError, UnicodeDecodeError):
        return False
    return SHIM_ID_LINE in head


def shim_script(name: str, target: str, *, python: str | None = None, repo_root: Path | None = None) -> str:
    """The shim script body.

    `exec` + "$@" keeps argv an array (no shell re-parsing of user
    arguments) and preserves signals/exit codes.  PYTHONPATH points at the
    router checkout recorded at install time.
    """

    python_bin = python or sys.executable
    root = repo_root or Path(__file__).resolve().parents[1]
    return (
        f"#!/bin/sh\n"
        f"{SHIM_ID_LINE} for {name}\n"
        f"# target: {target}\n"
        f"# installed-by: QioQio (revoke: qioqio shim uninstall --agent {name})\n"
        f'exec env PYTHONPATH="{root}" "{python_bin}" -m router.cli launch '
        f'--agent "{name}" --attach-stdio --from-shim --on-unavailable fail -- "$@"\n'
    )


def install_shim(
    name: str,
    *,
    target_dir: Path | str | None = None,
    dry_run: bool = True,
    force: bool = False,
    path: str | None = None,
) -> dict[str, Any]:
    """Plan (dry_run) or perform one shim install; idempotent.

    Never touches shell config files — the PATH block must be applied by the
    user (or a later, explicitly authorized round) via `render_path_block`.
    """

    directory = shim_dir(target_dir)
    target = resolve_real_command(name, path=path)
    if not target:
        raise ShimError(
            f"no real '{name}' found on PATH (outside the shim directory); "
            "install the agent first"
        )
    shim_path = directory / name
    existing_is_shim = shim_path.exists() and _is_qioqio_shim(shim_path)
    if shim_path.exists() and not existing_is_shim and not force:
        raise ShimError(
            f"refusing to overwrite non-QioQio file {shim_path}; "
            "the real binary is never replaced"
        )
    plan: dict[str, Any] = {
        "agent": name,
        "shimPath": str(shim_path),
        "target": target,
        "dryRun": bool(dry_run),
        "alreadyInstalled": existing_is_shim,
        "pathBlock": render_path_block(directory),
    }
    if dry_run:
        plan["script"] = shim_script(name, target)
        return plan
    directory.mkdir(parents=True, exist_ok=True)
    script = shim_script(name, target)
    shim_path.write_text(script, encoding="utf-8")
    shim_path.chmod(0o755)
    metadata = _read_metadata(directory)
    metadata[name] = {
        "target": target,
        "installedAt": time.strftime("%Y-%m-%dT%H:%M:%S%z"),
        "shimPath": str(shim_path),
    }
    _write_metadata(metadata, directory)
    plan["installed"] = True
    return plan


def uninstall_shim(
    name: str,
    *,
    target_dir: Path | str | None = None,
    dry_run: bool = True,
) -> dict[str, Any]:
    """Plan (dry_run) or perform shim removal; reports a missing shim."""
    directory = shim_dir(target_dir)
    shim_path = directory / name
    metadata = _read_metadata(directory)
    record = metadata.get(name)
    plan: dict[str, Any] = {
        "agent": name,
        "shimPath": str(shim_path),
        "dryRun": bool(dry_run),
        "exists": shim_path.exists(),
        "wasShim": bool(shim_path.exists() and _is_qioqio_shim(shim_path)),
        "record": record,
    }
    if shim_path.exists() and not plan["wasShim"]:
        raise ShimError(f"{shim_path} is not a QioQio shim; refusing to delete it")
    if dry_run:
        return plan
    if shim_path.exists():
        shim_path.unlink()
        plan["uninstalled"] = True
    if record is not None:
        metadata.pop(name, None)
        _write_metadata(metadata, directory)
        plan["cleanedMetadata"] = True
    return plan


def shim_status(target_dir: Path | str | None = None, *, path: str | None = None) -> list[dict[str, Any]]:
    """Actual shim state for the UI: installed, target alive, shadowing."""
    directory = shim_dir(target_dir)
    metadata = _read_metadata(directory)
    rows: list[dict[str, Any]] = []
    names = sorted(set(metadata) | {p.name for p in directory.glob("*") if p.is_file() and _is_qioqio_shim(p)})
    for name in names:
        record = metadata.get(name) or {}
        shim_path = directory / name
        target = record.get("target") or ""
        rows.append(
            {
                "agent": name,
                "shimPath": str(shim_path),
                "installed": shim_path.exists(),
                "target": target,
                "targetExists": bool(target and os.path.exists(target)),
                "recordedTargetMissing": bool(record) and not (target and os.path.exists(target)),
                "resolvableNow": resolve_real_command(name, path=path),
                "shadowing": bool(
                    shim_path.exists()
                    and shutil.which(name) == str(shim_path)
                ),
            }
        )
    return rows


# -- shell PATH block ---------------------------------------------------------


def render_path_block(directory: Path | None = None) -> str:
    """The marker-delimited PATH block for the user's shell rc file."""
    directory = shim_dir(directory)
    quoted = str(directory).replace('"', '\\"')
    return "\n".join(
        [
            SHIM_MARKER_BEGIN,
            "# QioQio CLI integration: `codex` / `claude` launch through the",
            "# QioQio router. Revoke any time with `qioqio shim uninstall`",
            "# and by removing this block.",
            f'export PATH="{quoted}:$PATH"',
            SHIM_MARKER_END,
        ]
    )


def apply_path_block(rc_path: Path, directory: Path | str | None = None) -> dict[str, Any]:
    """Idempotently insert the PATH block into an explicit rc file.

    Library-level helper operating only on the path given to it.  The CLI
    does NOT wire this to any real shell file in this round (unattended
    safety boundary); tests exercise it on tmp files only.  The first write
    creates a timestamped backup next to the file.
    """

    rc_path = Path(rc_path)
    directory = shim_dir(directory)
    original = rc_path.read_text(encoding="utf-8") if rc_path.exists() else ""
    if SHIM_MARKER_BEGIN in original:
        # Replace the existing block in place (idempotent update).
        before, _, rest = original.partition(SHIM_MARKER_BEGIN)
        _, _, after = rest.partition(SHIM_MARKER_END)
        updated = before + render_path_block(directory) + after
        backup = ""
        changed = updated != original
        if changed:
            backup = str(rc_path) + ".qioqio-backup-" + str(int(time.time()))
            _backup_file(rc_path, backup)
            rc_path.write_text(updated, encoding="utf-8")
        return {"path": str(rc_path), "changed": changed, "backup": backup, "action": "updated"}
    updated = original.rstrip("\n")
    prefix = (updated + "\n\n") if updated else ""
    updated = prefix + render_path_block(directory) + "\n"
    backup = str(rc_path) + ".qioqio-backup-" + str(int(time.time()))
    _backup_file(rc_path, backup)
    rc_path.write_text(updated, encoding="utf-8")
    return {"path": str(rc_path), "changed": True, "backup": backup, "action": "inserted"}


def revert_path_block(rc_path: Path) -> dict[str, Any]:
    """Remove the marker-delimited block (and only that block) from rc_path."""
    rc_path = Path(rc_path)
    if not rc_path.exists():
        return {"path": str(rc_path), "changed": False, "action": "missing"}
    original = rc_path.read_text(encoding="utf-8")
    if SHIM_MARKER_BEGIN not in original:
        return {"path": str(rc_path), "changed": False, "action": "no_block"}
    before, _, rest = original.partition(SHIM_MARKER_BEGIN)
    _, _, after = rest.partition(SHIM_MARKER_END)
    updated = before.rstrip("\n") + ("\n" + after.lstrip("\n") if after.strip() else "")
    backup = str(rc_path) + ".qioqio-backup-" + str(int(time.time()))
    _backup_file(rc_path, backup)
    rc_path.write_text(updated, encoding="utf-8")
    return {"path": str(rc_path), "changed": True, "backup": backup, "action": "removed"}


def _backup_file(rc_path: Path, backup_path: str) -> None:
    shutil.copy2(rc_path, backup_path)
    os.chmod(backup_path, stat.S_IMODE(rc_path.stat().st_mode) | 0o400)
