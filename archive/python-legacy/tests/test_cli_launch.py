"""Stage 3 tests for the CLI surface: `launch --agent`, the explicit
unavailable policy, and `shim` subcommands (dry-run only).

Everything runs with an isolated AGENT_ROUTER_RUNTIME; the only subprocess
test is the `--on-unavailable direct` exec path, which uses a throwaway echo
script as the "agent".
"""

from __future__ import annotations

import json
import os
import subprocess
import sys
from pathlib import Path

import pytest

from router.cli import main

ROOT = Path(__file__).resolve().parents[1]


@pytest.fixture(autouse=True)
def isolated_runtime(tmp_path, monkeypatch):
    monkeypatch.setenv("AGENT_ROUTER_RUNTIME", str(tmp_path / "runtime"))
    monkeypatch.setenv("QIOQIO_APP_SUPPORT", str(tmp_path / "appsupport"))
    monkeypatch.setenv("QIOQIO_SHIM_DIR", str(tmp_path / "shims"))
    return tmp_path


def test_launch_agent_resolution_failure_is_explicit(capsys):
    code = main(["launch", "--agent", "no-such-agent-anywhere"])
    assert code == 2
    payload = json.loads(capsys.readouterr().out)
    assert payload["error"] == "agent_not_found"
    assert "no-such-agent-anywhere" in payload["detail"]


def test_launch_without_router_fails_loudly_by_default(capsys):
    code = main(["launch", "--attach-stdio", "--", sys.executable, "-c", "pass"])
    assert code == 2
    captured = capsys.readouterr()
    assert "router_unavailable" in captured.err
    assert "refusing to run direct" in captured.err


def test_launch_detached_without_router_fails_loudly_by_default(capsys):
    code = main(["launch", "--", sys.executable, "-c", "pass"])
    assert code == 2
    assert "router_unavailable" in capsys.readouterr().err


def test_shim_install_default_is_dry_run(tmp_path, capsys, monkeypatch):
    real_bin = tmp_path / "bin"
    real_bin.mkdir()
    real = real_bin / "codex"
    real.write_text("#!/bin/sh\necho codex\n", encoding="utf-8")
    real.chmod(0o755)
    monkeypatch.setenv("PATH", str(real_bin))
    code = main(["shim", "install", "--agent", "codex"])
    assert code == 0
    payload = json.loads(capsys.readouterr().out)
    assert payload["dryRun"] is True
    assert payload["plans"][0]["agent"] == "codex"
    assert "PATH" in payload["pathBlock"]
    shim_dir = Path(os.environ["QIOQIO_SHIM_DIR"])
    if shim_dir.exists():
        assert list(shim_dir.glob("*")) == [], "dry-run must not write shim files"
    assert "never edits shell config files" in json.dumps(payload)


def test_shim_install_with_yes_writes_shims_under_isolated_dir(tmp_path, capsys, monkeypatch):
    real_bin = tmp_path / "bin"
    real_bin.mkdir()
    for name in ("codex", "claude"):
        real = real_bin / name
        real.write_text("#!/bin/sh\necho real\n", encoding="utf-8")
        real.chmod(0o755)
    monkeypatch.setenv("PATH", str(real_bin))
    code = main(["shim", "install", "--agent", "codex", "--yes"])
    assert code == 0
    payload = json.loads(capsys.readouterr().out)
    assert payload["dryRun"] is False
    shim_file = Path(os.environ["QIOQIO_SHIM_DIR"]) / "codex"
    assert shim_file.exists()
    assert "--attach-stdio" in shim_file.read_text(encoding="utf-8")


def test_shim_status_reports_empty(worldless_tmp=None):
    code = main(["shim", "status"])
    assert code == 0


def test_shim_uninstall_reports_missing_without_error(tmp_path, capsys):
    code = main(["shim", "uninstall", "--agent", "codex"])
    assert code == 0
    payload = json.loads(capsys.readouterr().out)
    assert payload["plans"][0]["exists"] is False


def test_sessions_falls_back_to_local_registry(tmp_path, capsys):
    code = main(["sessions"])
    assert code == 0
    payload = json.loads(capsys.readouterr().out)
    assert payload == {"sessions": []}


def test_direct_mode_execs_real_binary_when_router_unavailable(tmp_path):
    """--on-unavailable direct must exec the real binary with a warning.

    os.execv replaces the CLI process, so this runs the CLI in a subprocess.
    """
    agent = tmp_path / "fake-agent"
    agent.write_text("#!/bin/sh\necho DIRECT-OK\n", encoding="utf-8")
    agent.chmod(0o755)
    env = dict(os.environ)
    env["AGENT_ROUTER_RUNTIME"] = str(tmp_path / "runtime")
    env["PYTHONPATH"] = str(ROOT)
    env.pop("HTTP_PROXY", None)
    completed = subprocess.run(
        [
            sys.executable,
            "-m",
            "router.cli",
            "launch",
            "--attach-stdio",
            "--on-unavailable",
            "direct",
            "--",
            str(agent),
        ],
        capture_output=True,
        text=True,
        cwd=str(ROOT),
        env=env,
        timeout=60,
    )
    assert "WITHOUT proxy" in completed.stderr
    assert "DIRECT-OK" in completed.stdout
    assert completed.returncode == 0


def test_fail_mode_refuses_direct_leak(tmp_path):
    """Default policy: router unavailable -> nonzero exit, agent never runs."""
    agent = tmp_path / "fake-agent"
    agent.write_text("#!/bin/sh\necho SHOULD-NOT-RUN\n", encoding="utf-8")
    agent.chmod(0o755)
    env = dict(os.environ)
    env["AGENT_ROUTER_RUNTIME"] = str(tmp_path / "runtime")
    env["PYTHONPATH"] = str(ROOT)
    completed = subprocess.run(
        [
            sys.executable,
            "-m",
            "router.cli",
            "launch",
            "--attach-stdio",
            "--",
            str(agent),
        ],
        capture_output=True,
        text=True,
        cwd=str(ROOT),
        env=env,
        timeout=60,
    )
    assert completed.returncode == 2
    assert "SHOULD-NOT-RUN" not in completed.stdout
    assert "router_unavailable" in completed.stderr
