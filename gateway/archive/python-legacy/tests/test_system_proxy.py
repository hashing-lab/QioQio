import copy

import pytest

from router.system_proxy import (
    ExternalProxyChange,
    Snapshot,
    SystemProxyError,
    SystemProxyManager,
)


class FakeBackend:
    def __init__(self):
        self.active = {
            "HTTPEnable": 1,
            "HTTPProxy": "127.0.0.1",
            "HTTPPort": 7890,
            "HTTPSEnable": 1,
            "HTTPSProxy": "127.0.0.1",
            "HTTPSPort": 7890,
            "SOCKSEnable": 1,
            "SOCKSProxy": "127.0.0.1",
            "SOCKSPort": 7890,
            "ProxyAutoConfigEnable": 0,
            "ProxyAutoDiscoveryEnable": 0,
            "ExceptionsList": ["localhost", "127.*"],
        }
        self.services = [
            {
                "name": "Wi-Fi",
                "serviceId": "wifi-id",
                "device": "en0",
                "enabled": True,
                "protocolEnabled": True,
                "config": {
                    "HTTPEnable": 1,
                    "HTTPProxy": "127.0.0.1",
                    "HTTPPort": 7890,
                    "HTTPSEnable": 1,
                    "HTTPSProxy": "127.0.0.1",
                    "HTTPSPort": 7890,
                    "SOCKSEnable": 1,
                    "SOCKSProxy": "127.0.0.1",
                    "SOCKSPort": 7890,
                    "ProxyAutoConfigEnable": 0,
                    "ProxyAutoDiscoveryEnable": 0,
                    "ExceptionsList": ["localhost", "127.*"],
                },
            }
        ]
        self.calls = []

    def loader(self):
        return {
            "capturedAt": "2026-11-20T00:00:00Z",
            "active": copy.deepcopy(self.active),
            "services": copy.deepcopy(self.services),
        }

    def runner(self, args):
        args = list(args)
        self.calls.append(args)
        command = args[1] if len(args) > 1 else ""
        service = args[2] if len(args) > 2 else ""
        if command == "-listallnetworkservices":
            return "An asterisk (*) denotes that a network service is disabled.\n" + "\n".join(
                item["name"] for item in self.services
            )
        if command == "-listnetworkserviceorder":
            return "\n".join(
                f"({i+1}) {item['name']}\n(Hardware Port: X, Device: {item['device']})"
                for i, item in enumerate(self.services)
            )
        if command == "-setwebproxy":
            self.active.update(
                HTTPEnable=1,
                HTTPProxy=args[3],
                HTTPPort=int(args[4]),
            )
            for item in self.services:
                if item["name"] == service:
                    item["config"].update(
                        HTTPEnable=1, HTTPProxy=args[3], HTTPPort=int(args[4])
                    )
        elif command == "-setsecurewebproxy":
            self.active.update(
                HTTPSEnable=1,
                HTTPSProxy=args[3],
                HTTPSPort=int(args[4]),
            )
            for item in self.services:
                if item["name"] == service:
                    item["config"].update(
                        HTTPSEnable=1, HTTPSProxy=args[3], HTTPSPort=int(args[4])
                    )
        elif command == "-setwebproxystate":
            self.active["HTTPEnable"] = 1 if args[3] == "on" else 0
            for item in self.services:
                if item["name"] == service:
                    item["config"]["HTTPEnable"] = 1 if args[3] == "on" else 0
        elif command == "-setsecurewebproxystate":
            self.active["HTTPSEnable"] = 1 if args[3] == "on" else 0
            for item in self.services:
                if item["name"] == service:
                    item["config"]["HTTPSEnable"] = 1 if args[3] == "on" else 0
        elif command == "-setsocksfirewallproxy":
            self.active.update(
                SOCKSEnable=1, SOCKSProxy=args[3], SOCKSPort=int(args[4])
            )
        elif command == "-setsocksfirewallproxystate":
            self.active["SOCKSEnable"] = 1 if args[3] == "on" else 0
        elif command == "-setautoproxystate":
            self.active["ProxyAutoConfigEnable"] = 1 if args[3] == "on" else 0
        elif command == "-setproxyautodiscovery":
            self.active["ProxyAutoDiscoveryEnable"] = 1 if args[3] == "on" else 0
        return ""


@pytest.fixture()
def backend():
    fake = FakeBackend()
    manager = SystemProxyManager(runner=fake.runner, snapshot_loader=fake.loader)
    return fake, manager


def test_snapshot_shape(backend):
    fake, manager = backend
    snapshot = manager.snapshot()
    assert snapshot.active["HTTPPort"] == 7890
    assert snapshot.service("Wi-Fi")["config"]["HTTPSPort"] == 7890


def test_apply_takeover_sets_both_http_and_https(backend):
    fake, manager = backend
    selected = manager.apply_takeover("127.0.0.1", 18080, services=["Wi-Fi"])
    assert selected == ["Wi-Fi"]
    assert fake.active["HTTPPort"] == 18080
    assert fake.active["HTTPSPort"] == 18080
    assert fake.active["SOCKSProxy"] == "127.0.0.1"
    assert fake.active["SOCKSPort"] == 7890  # SOCKS not taken over
    assert manager.verify_active("127.0.0.1", 18080)["ok"]


def test_takeover_refuses_active_pac(backend):
    fake, manager = backend
    fake.active["ProxyAutoConfigEnable"] = 1
    with pytest.raises(SystemProxyError, match="PAC"):
        manager.apply_takeover("127.0.0.1", 18080, services=["Wi-Fi"])


def test_restore_round_trip(backend):
    fake, manager = backend
    snapshot = manager.snapshot()
    manager.apply_takeover("127.0.0.1", 18080, services=["Wi-Fi"])
    manager.restore(snapshot, expected_port=18080)
    assert fake.active["HTTPPort"] == 7890
    assert fake.active["HTTPSPort"] == 7890
    assert manager.verify_active("127.0.0.1", 18080)["ok"] is False


def test_restore_refuses_external_change(backend):
    fake, manager = backend
    snapshot = manager.snapshot()
    manager.apply_takeover("127.0.0.1", 18080, services=["Wi-Fi"])
    # Simulate Clash or the user taking the proxy back.
    fake.active.update(HTTPEnable=1, HTTPProxy="127.0.0.1", HTTPPort=7890)
    fake.active.update(HTTPSEnable=1, HTTPSProxy="127.0.0.1", HTTPSPort=7890)
    with pytest.raises(ExternalProxyChange):
        manager.restore(snapshot, expected_port=18080)


def test_dry_run_does_not_write(backend):
    fake, manager = backend
    manager.apply_takeover(
        "127.0.0.1", 18080, services=["Wi-Fi"], dry_run=True
    )
    assert not any("-setwebproxy" in call for call in fake.calls)
    assert fake.active["HTTPPort"] == 7890


def test_verify_active_detects_mismatch(backend):
    _, manager = backend
    result = manager.verify_active("127.0.0.1", 18080)
    assert result["ok"] is False
    assert result["checks"] == {"http": False, "https": False}
