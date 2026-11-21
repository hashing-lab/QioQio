import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
if str(ROOT) not in sys.path:
    sys.path.insert(0, str(ROOT))


import pytest  # noqa: E402


@pytest.fixture(autouse=True)
def _isolated_keystore(monkeypatch):
    """Never touch the user's real login Keychain from automated tests.

    Production wires ProviderRegistry with the real macOS Keychain store
    (PRIVACY-1).  Tests construct the same production objects, so the store
    selection is pinned to the in-process mock here; suites that exercise
    Keychain behaviour inject a fake runner explicitly (test_providers.py).
    """
    monkeypatch.setenv("QIOQIO_KEYSTORE", "memory")
