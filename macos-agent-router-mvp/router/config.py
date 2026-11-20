"""Filesystem layout and small config helpers for the router runtime."""

from __future__ import annotations

import json
import os
import tempfile
from pathlib import Path
from typing import Any

ROOT = Path(__file__).resolve().parents[1]


def runtime_dir() -> Path:
    base = os.environ.get("AGENT_ROUTER_RUNTIME")
    if base:
        return Path(base).expanduser().resolve() / "router"
    return ROOT / ".runtime" / "router"


def config_dir() -> Path:
    base = os.environ.get("AGENT_ROUTER_CONFIG_DIR")
    if base:
        return Path(base).expanduser().resolve()
    return ROOT / "config"


def ensure_runtime() -> Path:
    path = runtime_dir()
    for sub in ("bin", "logs", "state", "config", "launch"):
        (path / sub).mkdir(parents=True, exist_ok=True)
    return path


def state_path(name: str) -> Path:
    return runtime_dir() / "state" / name


def log_path(name: str) -> Path:
    return runtime_dir() / "logs" / name


def endpoints_file() -> Path:
    return Path(os.environ.get("AGENT_ROUTER_ENDPOINTS", config_dir() / "endpoints.json"))


def policy_file() -> Path:
    return Path(os.environ.get("AGENT_ROUTER_POLICY", config_dir() / "policy.json"))


def policy_overrides_file() -> Path:
    return state_path("policy-overrides.json")


def recovery_journal_file() -> Path:
    return state_path("recovery.json")


def router_state_file() -> Path:
    return state_path("router.json")


def internal_token_file() -> Path:
    return state_path("internal-token")


def discovery_log_file() -> Path:
    return state_path("discovery.jsonl")


def launch_registry_file() -> Path:
    return state_path("launch-sessions.json")


def atomic_write_json(path: Path, payload: Any, mode: int = 0o600) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    fd, tmp = tempfile.mkstemp(prefix=path.name + ".", dir=str(path.parent))
    try:
        with os.fdopen(fd, "w", encoding="utf-8") as handle:
            json.dump(payload, handle, ensure_ascii=False, indent=2, sort_keys=True)
            handle.write("\n")
            handle.flush()
            os.fsync(handle.fileno())
        os.chmod(tmp, mode)
        os.replace(tmp, path)
    finally:
        try:
            os.unlink(tmp)
        except FileNotFoundError:
            pass


def read_json(path: Path, default: Any = None) -> Any:
    try:
        with path.open("r", encoding="utf-8") as handle:
            return json.load(handle)
    except (FileNotFoundError, json.JSONDecodeError, OSError):
        return default


def write_text_private(path: Path, text: str) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(text, encoding="utf-8")
    os.chmod(path, 0o600)
