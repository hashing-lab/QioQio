"""Stage 3 tests for the PATH shim module (task D).

Everything runs against tmp directories via explicit ``target_dir``/path
arguments.  No real user shell file, no real ~/.local/share write, no PATH
modification happens in this suite.
"""

from __future__ import annotations

import json
import os
import stat
from pathlib import Path

import pytest

from router import shim
from router.shim import (
    SHIM_MARKER_BEGIN,
    SHIM_MARKER_END,
    ShimError,
    apply_path_block,
    install_shim,
    render_path_block,
    resolve_real_command,
    revert_path_block,
    shim_status,
    shim_script,
    uninstall_shim,
)


@pytest.fixture()
def world(tmp_path, monkeypatch):
    """A PATH with a 'real' agent and an isolated shim directory."""
    real_bin = tmp_path / "homebrew-bin"
    real_bin.mkdir()
    real = real_bin / "codex"
    real.write_text("#!/bin/sh\necho real-codex\n", encoding="utf-8")
    real.chmod(0o755)
    # Homebrew-style symlinked version layout.
    versions = tmp_path / "versions"
    versions.mkdir()
    (versions / "codex-2.0").write_text("#!/bin/sh\n", encoding="utf-8")
    (versions / "codex-2.0").chmod(0o755)
    (real_bin / "codex-symlink").symlink_to(versions / "codex-2.0")
    shim_home = tmp_path / "shim-dir"
    monkeypatch.setenv(shim.SHIM_DIR_ENV, str(shim_home))
    monkeypatch.setenv("PATH", str(real_bin))
    return {"real_bin": real_bin, "real": real, "shim_home": shim_home, "versions": versions}


def test_resolve_real_command_excludes_shim_dir(world):
    # Install a shim, put the shim dir first on PATH: resolution must still
    # return the real binary, never the shim.
    install_shim("codex", dry_run=False)
    resolved = resolve_real_command("codex", path=f"{world['shim_home']}:{world['real_bin']}")
    assert resolved == str(world["real"].resolve())
    assert str(world["shim_home"]) not in resolved


def test_resolve_real_command_returns_symlink_realpath(world):
    resolved = resolve_real_command("codex-symlink", path=str(world["real_bin"]))
    assert resolved == str(world["versions"] / "codex-2.0")


def test_resolve_real_command_missing_is_empty(world):
    assert resolve_real_command("definitely-not-installed") == ""
    assert resolve_real_command("") == ""


def test_resolve_ignores_shim_even_when_only_entry(world):
    install_shim("codex", dry_run=False)
    # PATH only contains the shim dir: no real binary -> empty (never the shim).
    assert resolve_real_command("codex", path=str(world["shim_home"])) == ""


def test_install_shim_dry_run_writes_nothing(world):
    plan = install_shim("codex", dry_run=True)
    assert plan["dryRun"] is True
    assert plan["target"] == str(world["real"].resolve())
    assert not plan.get("installed")
    assert not Path(plan["shimPath"]).exists()
    assert SHIM_MARKER_BEGIN in plan["pathBlock"]
    assert not list(world["shim_home"].glob("*"))


def test_install_shim_writes_idempotent_script_and_metadata(world):
    first = install_shim("codex", dry_run=False)
    assert first["installed"] is True
    shim_path = Path(first["shimPath"])
    assert shim_path.exists()
    mode = stat.S_IMODE(shim_path.stat().st_mode)
    assert mode & stat.S_IXUSR, "shim must be executable"
    body = shim_path.read_text(encoding="utf-8")
    assert body.startswith("#!/bin/sh")
    assert "qioqio cli-integration" in body
    # exec + "$@" keeps argv an array and preserves signals/exit codes.
    assert "exec env PYTHONPATH=" in body
    assert '--agent "codex"' in body
    assert '--attach-stdio' in body
    assert '--on-unavailable fail' in body
    assert '"$@"' in body
    metadata = json.loads((world["shim_home"] / "shims.json").read_text())
    assert metadata["codex"]["target"] == str(world["real"].resolve())
    # Re-install is idempotent (updates in place, no error).
    second = install_shim("codex", dry_run=False)
    assert second["alreadyInstalled"] is True
    assert Path(second["shimPath"]).read_text(encoding="utf-8") == body


def test_install_refuses_to_overwrite_non_shim_file(world):
    world["shim_home"].mkdir()
    victim = world["shim_home"] / "codex"
    victim.write_text("#!/bin/sh\necho not-a-qioqio-shim\n", encoding="utf-8")
    with pytest.raises(ShimError, match="never replaced|refusing"):
        install_shim("codex", dry_run=False)
    assert victim.read_text(encoding="utf-8") == "#!/bin/sh\necho not-a-qioqio-shim\n"


def test_install_missing_real_binary_fails_loudly(world):
    with pytest.raises(ShimError, match="no real"):
        install_shim("not-installed-agent", dry_run=False)


def test_uninstall_shim_removes_only_its_own_files(world):
    install_shim("codex", dry_run=False)
    plan = uninstall_shim("codex", dry_run=True)
    assert plan["dryRun"] is True
    assert Path(plan["shimPath"]).exists(), "dry-run must not delete"
    done = uninstall_shim("codex", dry_run=False)
    assert done["uninstalled"] is True
    assert not Path(done["shimPath"]).exists()
    metadata = json.loads((world["shim_home"] / "shims.json").read_text())
    assert "codex" not in metadata
    # Second uninstall reports absence honestly.
    again = uninstall_shim("codex", dry_run=False)
    assert again["exists"] is False
    assert "uninstalled" not in again and "cleanedMetadata" not in again


def test_uninstall_refuses_non_shim_file(world):
    world["shim_home"].mkdir()
    victim = world["shim_home"] / "claude"
    victim.write_text("#!/bin/sh\necho real-claude\n", encoding="utf-8")
    with pytest.raises(ShimError, match="not a QioQio shim"):
        uninstall_shim("claude", dry_run=False)
    assert victim.exists()


def test_shim_status_reports_shadowing(world):
    install_shim("codex", dry_run=False)
    # Shadowing is evaluated against the live PATH (shim dir first, as the
    # user would have it after applying the PATH block).
    world_path = f"{world['shim_home']}:{world['real_bin']}"
    os.environ["PATH"] = world_path
    rows = shim_status()
    assert len(rows) == 1
    row = rows[0]
    assert row["agent"] == "codex"
    assert row["installed"] is True
    assert row["targetExists"] is True
    assert row["shadowing"] is True
    # After uninstall the status is honest about absence.
    uninstall_shim("codex", dry_run=False)
    rows = shim_status()
    assert rows == [] or rows[0]["installed"] is False


# -- PATH block (library level; CLI never wires these to real rc files) -------


def test_render_path_block_contains_markers_and_dir(world):
    block = render_path_block(world["shim_home"])
    assert SHIM_MARKER_BEGIN in block and SHIM_MARKER_END in block
    assert str(world["shim_home"]) in block
    assert "export PATH=" in block


def test_apply_path_block_is_idempotent_and_backs_up(world):
    rc = world["shim_home"].parent / "zshrc"
    rc.write_text("export EDITOR=vim\n", encoding="utf-8")
    first = apply_path_block(rc, world["shim_home"])
    assert first["action"] == "inserted" and first["backup"]
    assert Path(first["backup"]).read_text(encoding="utf-8") == "export EDITOR=vim\n"
    text = rc.read_text(encoding="utf-8")
    assert text.count(SHIM_MARKER_BEGIN) == 1
    assert "export EDITOR=vim" in text
    # Applying again updates the same single block and keeps user content.
    second = apply_path_block(rc, world["shim_home"])
    assert second["action"] == "updated"
    assert rc.read_text(encoding="utf-8").count(SHIM_MARKER_BEGIN) == 1
    assert "export EDITOR=vim" in rc.read_text(encoding="utf-8")


def test_revert_path_block_restores_without_touching_user_lines(world):
    rc = world["shim_home"].parent / "zshrc"
    rc.write_text("export EDITOR=vim\n", encoding="utf-8")
    apply_path_block(rc, world["shim_home"])
    result = revert_path_block(rc)
    assert result["changed"] is True and result["backup"]
    restored = rc.read_text(encoding="utf-8")
    assert SHIM_MARKER_BEGIN not in restored
    assert "export EDITOR=vim" in restored
    # Reverting again is a no-op.
    again = revert_path_block(rc)
    assert again["changed"] is False


def test_shim_script_never_shells_out_user_args(world):
    script = shim_script("codex", "/opt/agents/codex", python="/usr/bin/python3", repo_root=Path("/repo"))
    # User arguments only travel as "$@" (array), never interpolated into a string.
    assert '"$@"' in script
    assert "--attach-stdio" in script
    # Explicit fail policy is baked into the shim (no silent direct fallback).
    assert "--on-unavailable fail" in script


def test_shim_dir_env_override_and_default(world, monkeypatch):
    monkeypatch.delenv(shim.SHIM_DIR_ENV, raising=False)
    monkeypatch.setenv("HOME", str(world["shim_home"].parent))
    assert shim.shim_dir() == world["shim_home"].parent / ".local" / "share" / "qioqio" / "bin"
