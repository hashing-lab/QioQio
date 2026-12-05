"""Minimal model-selection interface.

This is deliberately not a task-difficulty classifier.  It supports:
  * a default provider/model
  * per-endpoint model
  * per-application model policy
  * manual override
  * basic session stickiness

The gateway only knows mock-fast/mock-strong in this MVP, so manual selections
are restricted to those values.  The interface is ready for real providers.
"""

from __future__ import annotations

import json
import threading
from dataclasses import dataclass
from pathlib import Path
from typing import Any

from router.config import config_dir, read_json


def models_file() -> Path:
    return config_dir() / "models.json"


DEFAULT_MODELS: dict[str, Any] = {
    "version": 1,
    "default": {"provider": "mock", "model": "mock-fast"},
    "endpoints": {},
    "applications": {},
    "sessions": {},
    "allowed_models": ["mock-fast", "mock-strong"],
}


@dataclass(frozen=True)
class ModelSelection:
    provider: str
    model: str
    source: str
    session_id: str = ""

    def to_dict(self) -> dict[str, Any]:
        return {
            "provider": self.provider,
            "model": self.model,
            "source": self.source,
            "sessionId": self.session_id or None,
        }


class ModelSelectionStrategy:
    def __init__(self, path: str | Path | None = None, data: dict[str, Any] | None = None):
        self.path = Path(path) if path else models_file()
        self._lock = threading.RLock()
        self._mtime_ns: int | None = None
        self._static = data is not None
        self._data = dict(DEFAULT_MODELS)
        self._sessions: dict[str, str] = {}
        if data is not None:
            self._apply(data)
        else:
            self.reload(force=True)

    def _apply(self, data: dict[str, Any]) -> None:
        merged = dict(DEFAULT_MODELS)
        if isinstance(data, dict):
            merged.update(data)
        with self._lock:
            self._data = merged
            self._sessions = {
                str(key): str(value)
                for key, value in (merged.get("sessions") or {}).items()
            }

    def reload(self, force: bool = False) -> bool:
        if self._static:
            return False
        try:
            mtime = self.path.stat().st_mtime_ns
        except OSError:
            if force:
                self._apply(DEFAULT_MODELS)
            return False
        if not force and self._mtime_ns == mtime:
            return False
        raw = read_json(self.path, None)
        if raw is None:
            if force:
                self._apply(DEFAULT_MODELS)
            return False
        self._apply(raw)
        self._mtime_ns = mtime
        return True

    def _selection(self, entry: Any, source: str, session_id: str = "") -> ModelSelection | None:
        if not isinstance(entry, dict):
            return None
        model = str(entry.get("model") or "")
        if not model:
            return None
        allowed = self._data.get("allowed_models") or []
        if allowed and model not in allowed:
            return None
        return ModelSelection(
            provider=str(entry.get("provider") or self._data.get("default", {}).get("provider") or "mock"),
            model=model,
            source=source,
            session_id=session_id,
        )

    def choose(
        self,
        *,
        endpoint_id: str = "",
        application_key: str = "",
        session_id: str = "",
        manual: dict[str, Any] | None = None,
    ) -> ModelSelection:
        self.reload()
        with self._lock:
            selection = self._selection(manual, "manual", session_id) if manual else None
            if selection is not None:
                return selection
            if session_id:
                sticky = self._sessions.get(session_id)
                if sticky:
                    selection = self._selection(
                        {"model": sticky, "provider": self._data.get("default", {}).get("provider")},
                        "session",
                        session_id,
                    )
                    if selection is not None:
                        return selection
            apps = self._data.get("applications") or {}
            if application_key and application_key in apps:
                selection = self._selection(apps[application_key], "application", session_id)
                if selection is not None:
                    self._remember(session_id, selection.model)
                    return selection
            endpoints = self._data.get("endpoints") or {}
            if endpoint_id and endpoint_id in endpoints:
                selection = self._selection(endpoints[endpoint_id], "endpoint", session_id)
                if selection is not None:
                    self._remember(session_id, selection.model)
                    return selection
            selection = self._selection(self._data.get("default"), "default", session_id)
            assert selection is not None
            self._remember(session_id, selection.model)
            return selection

    def _remember(self, session_id: str, model: str) -> None:
        if session_id:
            self._sessions[session_id] = model

    def snapshot(self) -> dict[str, Any]:
        self.reload()
        with self._lock:
            data = json.loads(json.dumps(self._data))
            data["sessions"] = dict(self._sessions)
            data["path"] = str(self.path)
            return data

    def write(self, data: dict[str, Any]) -> None:
        if not isinstance(data, dict):
            raise ValueError("model config must be an object")
        merged = dict(DEFAULT_MODELS)
        merged.update(data)
        allowed = merged.get("allowed_models") or ["mock-fast", "mock-strong"]
        for section in ("default", "endpoints", "applications"):
            entries = merged.get(section)
            if section == "default":
                entries = {"default": entries}
            if not isinstance(entries, dict):
                raise ValueError(f"{section} must be an object")
            for key, entry in entries.items():
                if not isinstance(entry, dict) or not entry.get("model"):
                    raise ValueError(f"{section}.{key} needs a model")
                if entry["model"] not in allowed:
                    raise ValueError(f"unsupported model: {entry['model']}")
        self.path.parent.mkdir(parents=True, exist_ok=True)
        tmp = self.path.with_suffix(self.path.suffix + ".tmp")
        tmp.write_text(json.dumps(merged, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
        tmp.replace(self.path)
        self._static = False
        self.reload(force=True)
