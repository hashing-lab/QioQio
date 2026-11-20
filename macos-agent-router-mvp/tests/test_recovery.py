import json
import os

from router.recovery import RecoveryJournal, recover_journal
from router.system_proxy import Snapshot


def make_snapshot():
    return Snapshot(
        captured_at="2026-11-20T00:00:00Z",
        active={
            "HTTPEnable": 1,
            "HTTPProxy": "127.0.0.1",
            "HTTPPort": 7890,
            "HTTPSEnable": 1,
            "HTTPSProxy": "127.0.0.1",
            "HTTPSPort": 7890,
        },
        services=[
            {
                "name": "Wi-Fi",
                "config": {
                    "HTTPEnable": 1,
                    "HTTPProxy": "127.0.0.1",
                    "HTTPPort": 7890,
                    "HTTPSEnable": 1,
                    "HTTPSProxy": "127.0.0.1",
                    "HTTPSPort": 7890,
                },
            }
        ],
    )


class FakeManager:
    def __init__(self, ours: bool = True, external: bool = False):
        self.ours = ours
        self.external = external
        self.restored = False
        self.restored_snapshot = None

    def is_ours(self, port):
        return self.ours

    def external_change(self, port):
        return self.external

    def restore(self, snapshot, expected_port=None):
        self.restored = True
        self.restored_snapshot = snapshot

    def matches_snapshot(self, snapshot):
        return self.restored

    def active(self):
        return {}


def test_journal_begin_and_phase(tmp_path):
    journal = RecoveryJournal(tmp_path / "recovery.json")
    payload = journal.begin(
        make_snapshot(),
        expected_port=18080,
        listen_host="127.0.0.1",
        mitm_port=18081,
        gateway_port=8787,
        control_port=18082,
        upstream="http://127.0.0.1:7890",
        selected_services=["Wi-Fi"],
    )
    assert payload["phase"] == "prepared"
    assert payload["ownerPid"] == os.getpid()
    assert journal.load()["snapshot"]["active"]["HTTPPort"] == 7890
    journal.update("applied")
    assert journal.load()["phase"] == "applied"


def test_prepared_without_proxy_change_does_not_restore(tmp_path):
    journal = RecoveryJournal(tmp_path / "recovery.json")
    journal.begin(
        make_snapshot(),
        expected_port=18080,
        listen_host="127.0.0.1",
        mitm_port=18081,
        gateway_port=8787,
        control_port=18082,
        upstream="",
        selected_services=["Wi-Fi"],
        owner_pid=999999,
    )
    manager = FakeManager(ours=False)
    result = recover_journal(journal, manager, force=True, probe=False)
    assert result["recovered"] is True
    assert result["reason"] == "nothing_to_restore"
    assert manager.restored is False
    assert journal.load()["phase"] == "restored"


def test_applied_restores_snapshot(tmp_path):
    journal = RecoveryJournal(tmp_path / "recovery.json")
    journal.begin(
        make_snapshot(),
        expected_port=18080,
        listen_host="127.0.0.1",
        mitm_port=18081,
        gateway_port=8787,
        control_port=18082,
        upstream="",
        selected_services=["Wi-Fi"],
        owner_pid=999999,
    )
    journal.update("applied")
    manager = FakeManager(ours=True)
    result = recover_journal(journal, manager, force=True, probe=False)
    assert result["recovered"] is True
    assert manager.restored is True
    assert journal.load()["phase"] == "restored"


def test_external_change_is_not_overwritten(tmp_path):
    journal = RecoveryJournal(tmp_path / "recovery.json")
    journal.begin(
        make_snapshot(),
        expected_port=18080,
        listen_host="127.0.0.1",
        mitm_port=18081,
        gateway_port=8787,
        control_port=18082,
        upstream="",
        selected_services=["Wi-Fi"],
    )
    journal.update("active")
    manager = FakeManager(ours=False, external=True)
    result = recover_journal(journal, manager, force=True, probe=False)
    assert result["externalChange"] is True
    assert manager.restored is False
    assert journal.load()["phase"] == "external_change"


def test_stale_owner_detection(tmp_path):
    journal = RecoveryJournal(tmp_path / "recovery.json")
    journal.begin(
        make_snapshot(),
        expected_port=18080,
        listen_host="127.0.0.1",
        mitm_port=18081,
        gateway_port=8787,
        control_port=18082,
        upstream="",
        selected_services=["Wi-Fi"],
        owner_pid=999999,
    )
    assert journal.is_stale() is True


def test_owner_alive_is_not_stale(tmp_path):
    journal = RecoveryJournal(tmp_path / "recovery.json")
    journal.begin(
        make_snapshot(),
        expected_port=18080,
        listen_host="127.0.0.1",
        mitm_port=18081,
        gateway_port=8787,
        control_port=18082,
        upstream="",
        selected_services=["Wi-Fi"],
    )
    assert journal.is_stale() is False
