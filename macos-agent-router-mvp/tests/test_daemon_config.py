"""Stage-1 daemon configuration tests: PortsConfig validation, schema
migration, unknown-field preservation, corruption quarantine and the
single-instance lock."""

import json
import os
import subprocess
import sys
import time

import pytest

from router.config import (
    PortsConfig,
    QioqioConfig,
    load_qioqio_config,
    migrate_qioqio_config,
    qioqio_config_file,
    save_qioqio_config,
)
from router.orchestrator import InstanceBusyError, InstanceLock


def test_ports_defaults_match_contract():
    ports = PortsConfig()
    assert ports.to_dict() == {
        "frontend": 18080,
        "mitm": 18081,
        "gateway": 8787,
        "control": 18082,
        "socks": 18083,
        "socksEnabled": False,
        "launchPool": [18100, 18199],
        "upstream": "auto",
    }
    ports.validate()


@pytest.mark.parametrize(
    "mutation, message",
    [
        ({"frontend": 70}, "outside"),
        ({"frontend": 18081}, "conflict"),
        ({"gateway": 18100}, "launchPool"),
        ({"upstream": "http://127.0.0.1:18080"}, "upstream"),
        ({"upstream": "ftp://x"}, "upstream"),
        ({"upstream": "http://127.0.0.1:notaport"}, "notaport"),
    ],
)
def test_ports_validation_rejects_contract_violations(mutation, message):
    data = PortsConfig().to_dict()
    data.update(mutation)
    ports = PortsConfig.from_dict(data)
    with pytest.raises(ValueError, match=message):
        ports.validate()


def test_socks_disabled_may_not_reserve_pool_ports():
    # socks disabled: its default 18083 stays outside the pool anyway; but an
    # explicitly configured in-pool socks port is fine while disabled.
    ports = PortsConfig.from_dict({**PortsConfig().to_dict(), "socks": 18100, "socksEnabled": False})
    ports.validate()
    ports = PortsConfig.from_dict({**PortsConfig().to_dict(), "socks": 18100, "socksEnabled": True})
    with pytest.raises(ValueError, match="launchPool"):
        ports.validate()


def test_load_missing_config_returns_defaults(tmp_path, monkeypatch):
    monkeypatch.setattr("router.config.qioqio_config_file", lambda: tmp_path / "config.json")
    config, notes = load_qioqio_config()
    assert notes == []
    assert config.ports.frontend == 18080
    assert config.schema_version == 1


def test_save_load_roundtrip_preserves_unknown_fields(tmp_path, monkeypatch):
    monkeypatch.setattr("router.config.qioqio_config_file", lambda: tmp_path / "config.json")
    config = QioqioConfig()
    config.unknown["futureSection"] = {"nested": [1, 2, 3]}
    save_qioqio_config(config)
    loaded, notes = load_qioqio_config()
    assert notes == []
    assert loaded.unknown["futureSection"] == {"nested": [1, 2, 3]}
    # The persisted file keeps the unknown section verbatim.
    raw = json.loads((tmp_path / "config.json").read_text())
    assert raw["futureSection"] == {"nested": [1, 2, 3]}
    assert raw["schemaVersion"] == 1


def test_migration_v0_maps_legacy_frontend_port():
    config, notes = migrate_qioqio_config(
        {
            "ports": {"port": 18888, "mitm": 18081},
            "someLegacyKey": {"keep": True},
        }
    )
    assert config.ports.frontend == 18888
    assert config.schema_version == 1
    assert any("mapped legacy ports.port" in note for note in notes)
    assert config.unknown.get("someLegacyKey") == {"keep": True}


def test_migration_drops_clash_default_port():
    # The old prototype's 7890 default must never become a QioQio port.
    config, notes = migrate_qioqio_config({"ports": {"port": 7890}})
    assert "frontend" not in config.ports.to_dict() or config.ports.frontend != 7890
    assert any("Clash upstream collision" in note for note in notes)


def test_corrupt_config_is_quarantined(tmp_path, monkeypatch):
    config_file = tmp_path / "config.json"
    config_file.parent.mkdir(parents=True, exist_ok=True)
    config_file.write_text("{ not valid json !!", encoding="utf-8")
    monkeypatch.setattr("router.config.qioqio_config_file", lambda: config_file)
    config, notes = load_qioqio_config()
    assert config.ports.frontend == 18080
    assert any("quarantined" in note for note in notes)
    quarantined = list(tmp_path.glob("config.json.corrupt-*"))
    assert len(quarantined) == 1
    assert "not valid json" in quarantined[0].read_text(encoding="utf-8")
    # A fresh valid config was written in place of the corrupt one.
    assert json.loads(config_file.read_text())["schemaVersion"] == 1


def test_non_object_config_uses_defaults(tmp_path, monkeypatch):
    config_file = tmp_path / "config.json"
    config_file.write_text("[1, 2, 3]", encoding="utf-8")
    monkeypatch.setattr("router.config.qioqio_config_file", lambda: config_file)
    config, notes = load_qioqio_config()
    assert config.schema_version == 1
    assert notes


def test_config_permissions_are_restricted(tmp_path, monkeypatch):
    config_file = tmp_path / "config.json"
    monkeypatch.setattr("router.config.qioqio_config_file", lambda: config_file)
    save_qioqio_config(QioqioConfig())
    mode = (tmp_path / "config.json").stat().st_mode & 0o777
    assert mode == 0o600


def test_instance_lock_excludes_second_holder(tmp_path):
    lock = InstanceLock(tmp_path / "daemon.lock")
    info = lock.acquire()
    assert info["pid"] == os.getpid()
    holder = InstanceLock(tmp_path / "daemon.lock").holder()
    assert holder is not None and holder["pid"] == os.getpid()
    with pytest.raises(InstanceBusyError):
        InstanceLock(tmp_path / "daemon.lock").acquire()
    lock.release()
    assert InstanceLock(tmp_path / "daemon.lock").holder() is None


def test_instance_lock_freed_after_holder_sigkill(tmp_path):
    """SIGKILL simulation: the OS releases flock, so a dead holder never
    wedges the next start (PID alone is not trusted)."""
    lock_path = tmp_path / "daemon.lock"
    script = (
        "import sys, time\n"
        f"sys.path.insert(0, {str(__import__('pathlib').Path(__file__).resolve().parents[1])!r})\n"
        "from router.orchestrator import InstanceLock\n"
        f"InstanceLock({str(lock_path)!r}).acquire()\n"
        "time.sleep(30)\n"
    )
    proc = subprocess.Popen([sys.executable, "-I", "-c", script])
    deadline = time.time() + 10
    while time.time() < deadline:
        if InstanceLock(lock_path).holder() is not None:
            break
        time.sleep(0.1)
    assert InstanceLock(lock_path).holder() is not None, "holder did not acquire lock"
    proc.kill()
    proc.wait(timeout=10)
    deadline = time.time() + 5
    while time.time() < deadline:
        if InstanceLock(lock_path).holder() is None:
            break
        time.sleep(0.1)
    assert InstanceLock(lock_path).holder() is None


def test_launch_allowlist_defaults_fail_closed(monkeypatch, tmp_path):
    """PRIVACY-3: an *absent* security.launchAllowlist defaults to the product
    pair (codex/claude); an explicit empty list is a deliberate deny-all; an
    explicit list is honored verbatim."""
    from router.config import DEFAULT_LAUNCH_ALLOWLIST, QioqioConfig, load_qioqio_config

    monkeypatch.setenv("QIOQIO_APP_SUPPORT", str(tmp_path / "appsupport"))
    config, _ = load_qioqio_config()
    assert config.launch_allowlist == list(DEFAULT_LAUNCH_ALLOWLIST)
    assert config.launch_allowlist, "default must not be fail-open"

    config_file = tmp_path / "appsupport" / "config.json"
    config_file.parent.mkdir(parents=True, exist_ok=True)
    import json

    config_file.write_text(
        json.dumps({"schemaVersion": 1, "security": {"launchAllowlist": []}}),
        encoding="utf-8",
    )
    config, _ = load_qioqio_config()
    assert config.launch_allowlist == []

    config_file.write_text(
        json.dumps({"schemaVersion": 1, "security": {"launchAllowlist": ["/usr/local/bin/codex"]}}),
        encoding="utf-8",
    )
    config, _ = load_qioqio_config()
    assert config.launch_allowlist == ["/usr/local/bin/codex"]

    # A brand-new QioqioConfig() (e.g. state.config is None) is deny-listed to
    # the product pair, never empty.
    assert QioqioConfig().launch_allowlist == list(DEFAULT_LAUNCH_ALLOWLIST)
