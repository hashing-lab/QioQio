"""Product-config migration CLI for installs/upgrades (stage 8 C).

Upgrade guarantee: user data is never overwritten by an installer.  The
daemon already migrates ``config.json`` on load (router/config.py::
migrate_qioqio_config: schemaVersion v0->v1, unknown fields preserved
verbatim, corrupt JSON quarantined).  This module exposes that as an
explicit, inspectable step for ``packaging/install-daemon.sh`` and manual
upgrades:

    python3 -m router.migration             # dry-run: report only
    python3 -m router.migration --apply     # write migrated config back

Checks (all read-only unless --apply):
  * config.json    schema migration notes; unknown-field preservation
  * settings.json  schema conformance (closeBehavior hide|quit,
                   appearance system|light|dark); unknown fields listed
  * file modes     0600 expected on config/settings (fixed on --apply)
  * providers.json id list only (keys NEVER live in this file)
  * Keychain       per-provider ``security find-generic-password`` presence
                   probe (metadata only; never prints secrets; disable with
                   QIOQIO_KEYCHAIN_PROBE=0 for tests/CI)

Exit codes: 0 clean, 1 issues found (dry-run), 2 hard error, 3 conflict
(apply refused because a step could not complete safely).
"""

from __future__ import annotations

import argparse
import json
import os
import stat
import subprocess
import sys
from pathlib import Path
from typing import Any

from router.config import (
    QIOQIO_CONFIG_SCHEMA_VERSION,
    app_support_dir,
    load_qioqio_config,
    qioqio_config_file,
    save_qioqio_config,
)

SETTINGS_KNOWN_FIELDS = (
    "closeBehavior",
    "appearance",
    "menubarIcon",
    "storeBodies",
    "logRetention",
    "redact",
    "timeout",
    "retries",
    "concurrency",
    "telemetry",
    "httpsInspection",
    "ingressIntent",
)
ENUM_FIELDS = {
    "closeBehavior": ("hide", "quit"),
    "appearance": ("system", "light", "dark"),
}
KEYCHAIN_SERVICE = "QioQio.ProviderKeys"


def _read_json(path: Path) -> Any:
    try:
        with path.open("r", encoding="utf-8") as handle:
            return json.load(handle)
    except (OSError, json.JSONDecodeError):
        return None


def _file_mode(path: Path) -> str | None:
    try:
        return stat.filemode(path.stat().st_mode)
    except OSError:
        return None


def check_config_file(base: Path, apply: bool) -> list[str]:
    """Migrate config.json; report notes.  Corrupt docs quarantine on --apply."""
    path = base / "config.json"
    issues: list[str] = []
    if not path.exists():
        issues.append(f"config.json missing (fresh install: daemon creates defaults) : {path}")
        return issues
    if not isinstance(_read_json(path), dict):
        issues.append(f"config.json is not valid JSON: {path}")
        if apply:
            # load_qioqio_config quarantines the original bytes and writes
            # defaults; it never silently overwrites.
            _, notes = load_qioqio_config(path)
            issues.extend(f"applied: {note}" for note in notes)
        return issues
    data = _read_json(path) or {}
    version = int(data.get("schemaVersion") or 0)
    if version < QIOQIO_CONFIG_SCHEMA_VERSION:
        issues.append(f"config schemaVersion {version} < {QIOQIO_CONFIG_SCHEMA_VERSION}")
    if apply:
        config, notes = load_qioqio_config(path)
        saved = save_qioqio_config(config, path)
        issues.append(f"applied: wrote migrated config to {saved}")
        issues.extend(f"applied: {note}" for note in notes)
    else:
        config, notes = load_qioqio_config(path)
        issues.extend(f"note: {note}" for note in notes)
    mode = _file_mode(path)
    if mode not in (None, "-rw-------"):
        issues.append(f"config.json mode is {mode}, expected -rw------- (0600)")
        if apply:
            path.chmod(0o600)
            issues.append("applied: chmod 600 config.json")
    return issues


def check_settings_file(base: Path, apply: bool) -> list[str]:
    """settings.json schema conformance; the daemon owns writes via Control API."""
    path = base / "settings.json"
    issues: list[str] = []
    if not path.exists():
        issues.append(f"settings.json missing (defaults apply; not an error): {path}")
        return issues
    data = _read_json(path)
    if not isinstance(data, dict):
        issues.append(f"settings.json is not valid JSON: {path}")
        return issues
    unknown = sorted(set(data) - set(SETTINGS_KNOWN_FIELDS))
    if unknown:
        issues.append(f"settings.json unknown fields (kept as-is, never dropped): {unknown}")
    for field, allowed in ENUM_FIELDS.items():
        if field in data and data[field] not in allowed:
            issues.append(f"settings.json {field}={data[field]!r} not in {allowed}")
    mode = _file_mode(path)
    if mode not in (None, "-rw-------"):
        issues.append(f"settings.json mode is {mode}, expected -rw------- (0600)")
        if apply:
            path.chmod(0o600)
            issues.append("applied: chmod 600 settings.json")
    return issues


def provider_ids(base: Path) -> list[str]:
    """Provider ids from config dir files; ids only, never secrets."""
    ids: list[str] = []
    for name in ("providers.json",):
        data = _read_json(base / name)
        if isinstance(data, dict):
            for key in ("providers",):
                table = data.get(key)
                if isinstance(table, dict):
                    ids.extend(str(k) for k in table)
                elif isinstance(table, list):
                    ids.extend(
                        str(item.get("id")) for item in table if isinstance(item, dict) and item.get("id")
                    )
    return sorted(set(ids))


def keychain_probe(provider_id: str) -> str:
    """'present' | 'absent' | 'skipped' | 'error' — metadata only, no secrets."""
    if os.environ.get("QIOQIO_KEYCHAIN_PROBE", "1") != "1":
        return "skipped"
    try:
        result = subprocess.run(
            ["security", "find-generic-password", "-s", KEYCHAIN_SERVICE, "-a", provider_id],
            capture_output=True,
            text=True,
            check=False,
            timeout=5,
        )
    except (OSError, subprocess.TimeoutExpired):
        return "error"
    if result.returncode == 0:
        return "present"
    if result.returncode == 44:
        return "absent"
    return "error"


def run(base: Path | None = None, apply: bool = False) -> int:
    root = base or app_support_dir()
    print(f"qioqio config migration (base: {root})  mode={'APPLY' if apply else 'DRY-RUN'}")
    issues: list[str] = []
    issues += check_config_file(root, apply)
    issues += check_settings_file(root, apply)

    ids = provider_ids(root)
    print(f"providers with ids: {ids or '[]'} (keys live only in Keychain)")
    for provider_id in ids:
        state = keychain_probe(provider_id)
        print(f"  keychain {provider_id}: {state}")
        if state == "error":
            issues.append(f"keychain probe failed for {provider_id}")

    if issues:
        print("\nfindings:")
        for issue in issues:
            print(f"  - {issue}")
    else:
        print("\nno findings; config already current")
    hard = [i for i in issues if i.startswith(("settings.json is not", "config.json is not"))]
    if apply and hard:
        print("\nAPPLY refused: 检测到需要人工处理的损坏文件（原文已隔离，见 findings）。")
        return 3
    return 1 if issues else 0


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(prog="router.migration", description=__doc__.splitlines()[0])
    parser.add_argument("--apply", action="store_true", help="write migrated config (default dry-run)")
    parser.add_argument(
        "--app-support",
        default=os.environ.get("QIOQIO_APP_SUPPORT", ""),
        help="override app-support dir (tests/isolation)",
    )
    args = parser.parse_args(argv)
    base = Path(args.app_support).expanduser() if args.app_support else None
    return run(base, apply=args.apply)


if __name__ == "__main__":
    sys.exit(main())
