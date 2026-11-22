import sys

import pytest

from router.system_proxy import SystemProxyManager


@pytest.mark.skipif(sys.platform != "darwin", reason="macOS SystemConfiguration")
def test_real_snapshot_and_services():
    manager = SystemProxyManager()
    snapshot = manager.snapshot()
    assert isinstance(snapshot.active, dict)
    assert snapshot.services
    assert any(item.get("name") for item in snapshot.services)
    names = manager.service_names()
    assert names
    # Read-only: selecting services must not write anything.
    selected = manager.select_services("active")
    assert selected
