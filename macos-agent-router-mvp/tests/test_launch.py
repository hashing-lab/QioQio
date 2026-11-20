import os
import time

from router.launch import LaunchRegistry, redact_args


def test_redact_sensitive_args():
    args = [
        "--model",
        "gpt-5",
        "--api-key",
        "sk-secret",
        "--token=abc",
        "-H",
        "Authorization: Bearer x",
    ]
    redacted = redact_args(args)
    assert "sk-secret" not in redacted
    assert "abc" not in redacted
    assert "Authorization: Bearer x" not in redacted
    assert "--model" in redacted


def test_registry_add_update_and_dead_pid(tmp_path):
    registry = LaunchRegistry(tmp_path / "launch.json")
    registry.add(
        {
            "launchSessionId": "launch-1",
            "rootPid": os.getpid(),
            "status": "running",
        }
    )
    assert registry.get("launch-1")["status"] == "running"
    registry.update("launch-1", status="exited", exitCode=0)
    assert registry.get("launch-1")["exitCode"] == 0

    registry.add(
        {
            "launchSessionId": "launch-dead",
            "rootPid": 999999,
            "status": "running",
        }
    )
    assert registry.get("launch-dead")["status"] == "exited"
