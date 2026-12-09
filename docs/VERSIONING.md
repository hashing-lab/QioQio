# Versioning & Automated Release Policy

QioQio follows [Semantic Versioning 2.0.0](https://semver.org/) with **unbounded `0.y.z` minor versions**:

```text
0.8.0 -> 0.9.0 -> 0.10.0 -> 0.11.0 -> ... -> 0.12.0 -> ...
```

- Reaching `0.9.x` **never** auto-rolls into `1.0.0`.
- `1.0.0` is reserved for an explicit milestone decision via `major` or `--to 1.0.0`.

---

## Single Source of Truth (SSOT) & Synchronized Files

| File | Role | Notes |
|---|---|---|
| `Cargo.toml` (`[workspace.package].version`) | **Authoritative SSOT** | All 20 workspace crates inherit `version.workspace = true` |
| `Cargo.lock` | Synchronized | Only local workspace `[[package]]` entries (no `source = ...`) are updated |
| `gateway/extension/manifest.json` | Synchronized | Chrome MV3 `version` stays numeric `MAJOR.MINOR.PATCH`; prereleases also set `version_name` |
| `CHANGELOG.md` | Synchronized | `## [Unreleased]` promoted to `## [<version>] - YYYY-MM-DD` |

Packaging scripts (`gateway/packaging/build-release.sh`, `gateway/packaging/build-app.sh`) and runtime binaries (`env!("CARGO_PKG_VERSION")`) read directly from `Cargo.toml` / `scripts/version.py current`.

### Independent Schema & Protocol Versions (Never Coupled to App Version)

The following internal protocol/schema integer revisions evolve independently and MUST NOT be bumped automatically when cutting an app release:
- Gateway HTTP contract: `CONTRACT_VERSION` (`gateway/crates/qioqio-contract/src/version.rs`) & `DAEMON_API_REVISION` (`gateway/crates/qioqio-core/src/lib.rs`)
- Harness IPC protocol: `PROTOCOL_VERSION` (`crates/daemon/src/protocol.rs`)
- Desktop SQLite / config schemas: `SCHEMA_VERSION` (`crates/desktop/src/infra/db.rs`), `CURRENT_DESKTOP_CONFIG_VERSION` (`crates/desktop/src/infra/config.rs`)

---

## Agent & Maintainer Workflow (`scripts/version.py`)

### 1. Inspect Current Version & Next Candidates
```bash
python3 scripts/version.py current --json
python3 scripts/version.py next minor        # 0.9.0 -> 0.10.0 -> 0.11.0
python3 scripts/version.py next prerelease   # e.g. 0.10.0-rc.1 -> 0.10.0-rc.2
```

### 2. Verify Consistency (CI Gate)
```bash
python3 scripts/version.py check
python3 scripts/version.py check --tag v0.8.0 --require-changelog-entry
```

### 3. Dry-Run Preview Before Modifying Files
```bash
python3 scripts/version.py bump minor --dry-run --json
```

### 4. Cut a Local Release Commit & Annotated Tag (Safe, No Auto-Push)
```bash
python3 scripts/version.py release minor          # e.g. 0.9.0 -> 0.10.0
# Or prerelease & graduation:
python3 scripts/version.py release prerelease     # 0.10.0 -> 0.11.0-rc.1
python3 scripts/version.py release graduate       # 0.11.0-rc.1 -> 0.11.0
```
`release` verifies a clean working tree and unused tag, bumps all synchronized files, runs `check --require-changelog-entry` and `cargo check --workspace --all-targets --locked`, commits `chore(release): vX.Y.Z`, and creates annotated tag `vX.Y.Z`. Pass `--push` only when you explicitly intend to trigger `.github/workflows/release.yml`.

### 5. Local Rollback (Before Push)
```bash
git tag -d vX.Y.Z
git reset --hard HEAD~1
```
