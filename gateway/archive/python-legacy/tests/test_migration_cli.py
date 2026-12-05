"""Stage 8 C: migration CLI (config upgrade preserve / quarantine / perms).

Only targeted unit tests; the full suite runs via the external gate script.
All cases operate on isolated QIOQIO_APP_SUPPORT temp dirs.
"""

import json
import os
import stat
import sys
import time
import unittest
from pathlib import Path
from tempfile import mkdtemp

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))

from router.migration import (  # noqa: E402
    check_config_file,
    check_settings_file,
    provider_ids,
    run,
)


def _fresh_base() -> Path:
    base = Path(mkdtemp(prefix="qioqio-migration-"))
    os.environ["QIOQIO_KEYCHAIN_PROBE"] = "0"  # never touch the real keychain in tests
    return base


class MigrationConfigTests(unittest.TestCase):
    def test_missing_config_is_reported_not_created(self):
        base = _fresh_base()
        issues = check_config_file(base, apply=False)
        self.assertTrue(any("missing" in i for i in issues))
        self.assertFalse((base / "config.json").exists(), "dry-run must not create files")

    def test_v0_config_migrates_and_preserves_unknown_fields(self):
        base = _fresh_base()
        (base / "config.json").write_text(
            json.dumps(
                {
                    "schemaVersion": 0,
                    "ports": {"port": 7890},
                    "futureField": {"nested": True},
                }
            ),
            encoding="utf-8",
        )
        rc = run(base, apply=False)
        self.assertEqual(rc, 1)
        # apply: migrate + write back
        check_config_file(base, apply=True)
        migrated = json.loads((base / "config.json").read_text(encoding="utf-8"))
        self.assertEqual(migrated["schemaVersion"], 1)
        # legacy 7890 must NEVER map to a QioQio listen port (ARCH §11)
        self.assertNotIn("port", migrated.get("ports", {}))
        self.assertEqual(migrated["ports"]["frontend"], 18080)
        # unknown fields survive verbatim
        self.assertEqual(migrated["futureField"], {"nested": True})

    def test_nonclash_legacy_port_maps_to_frontend(self):
        base = _fresh_base()
        (base / "config.json").write_text(
            json.dumps({"schemaVersion": 0, "ports": {"port": 18099}}),
            encoding="utf-8",
        )
        check_config_file(base, apply=True)
        migrated = json.loads((base / "config.json").read_text(encoding="utf-8"))
        self.assertEqual(migrated["ports"]["frontend"], 18099)

    def test_corrupt_config_quarantined_and_defaults_written_on_apply(self):
        base = _fresh_base()
        original = b"{ this is not json"
        path = base / "config.json"
        path.write_bytes(original)
        issues = check_config_file(base, apply=True)
        self.assertTrue(any(i.startswith("applied:") for i in issues))
        migrated = json.loads(path.read_text(encoding="utf-8"))
        self.assertEqual(migrated["schemaVersion"], 1)
        quarantined = list(base.glob("config.json.corrupt-*"))
        self.assertEqual(len(quarantined), 1)
        self.assertEqual(quarantined[0].read_bytes(), original, "original bytes preserved")

    def test_file_mode_reported_and_fixed_on_apply(self):
        base = _fresh_base()
        path = base / "config.json"
        path.write_text(json.dumps({"schemaVersion": 1, "ports": {}}), encoding="utf-8")
        path.chmod(0o644)
        issues = check_config_file(base, apply=False)
        self.assertTrue(any("0600" in i for i in issues))
        self.assertEqual(path.stat().st_mode & 0o777, 0o644, "dry-run must not chmod")
        check_config_file(base, apply=True)
        self.assertEqual(path.stat().st_mode & 0o777, 0o600)


class MigrationSettingsTests(unittest.TestCase):
    def test_missing_settings_is_not_an_error_state(self):
        base = _fresh_base()
        issues = check_settings_file(base, apply=False)
        self.assertTrue(any("missing" in i for i in issues))

    def test_invalid_enum_reported(self):
        base = _fresh_base()
        (base / "settings.json").write_text(
            json.dumps({"closeBehavior": "kill-all", "appearance": "neon"}),
            encoding="utf-8",
        )
        issues = check_settings_file(base, apply=False)
        self.assertTrue(any("closeBehavior" in i for i in issues))
        self.assertTrue(any("appearance" in i for i in issues))

    def test_unknown_fields_listed_not_dropped(self):
        base = _fresh_base()
        (base / "settings.json").write_text(
            json.dumps({"closeBehavior": "hide", "widgetBananas": 3}),
            encoding="utf-8",
        )
        issues = check_settings_file(base, apply=False)
        self.assertTrue(any("widgetBananas" in i for i in issues))
        # the file itself is untouched in dry-run and apply (daemon owns writes)
        data = json.loads((base / "settings.json").read_text(encoding="utf-8"))
        self.assertEqual(data["widgetBananas"], 3)

    def test_settings_mode_fixed_on_apply(self):
        base = _fresh_base()
        path = base / "settings.json"
        path.write_text(json.dumps({"closeBehavior": "hide"}), encoding="utf-8")
        path.chmod(0o666)
        check_settings_file(base, apply=True)
        self.assertEqual(path.stat().st_mode & 0o777, 0o600)


class ProviderInventoryTests(unittest.TestCase):
    def test_provider_ids_from_dict_and_list_shapes(self):
        base = _fresh_base()
        (base / "providers.json").write_text(
            json.dumps({"providers": {"anthropic": {}, "openai": {}}}), encoding="utf-8"
        )
        self.assertEqual(provider_ids(base), ["anthropic", "openai"])
        (base / "providers.json").write_text(
            json.dumps({"providers": [{"id": "gemini"}, {"id": "mock"}, {"broken": 1}]}),
            encoding="utf-8",
        )
        self.assertEqual(provider_ids(base), ["gemini", "mock"])


class CliTests(unittest.TestCase):
    def test_main_dry_run_uses_app_support_override(self):
        base = _fresh_base()
        rc = run(base, apply=False)
        self.assertIn(rc, (0, 1))
        self.assertFalse((base / "config.json").exists())

    def test_apply_is_idempotent(self):
        base = _fresh_base()
        (base / "config.json").write_text(
            json.dumps({"schemaVersion": 1, "ports": {"frontend": 19000}}), encoding="utf-8"
        )
        check_config_file(base, apply=True)
        first = (base / "config.json").read_text(encoding="utf-8")
        time.sleep(0.02)
        check_config_file(base, apply=True)
        second = (base / "config.json").read_text(encoding="utf-8")
        self.assertEqual(first, second, "second apply must be a no-op rewrite")


if __name__ == "__main__":
    unittest.main()
