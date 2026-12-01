//! Regression lock: even the fail-closed `strict_untrusted` tier must grant rustup's
//! default `$HOME/.rustup` / `$HOME/.cargo` roots (discovered when RUSTUP_HOME /
//! CARGO_HOME are unset), or every rustup shim invocation dies on
//! `$HOME/.rustup/settings.toml: Permission denied`.

use std::path::PathBuf;

use qioqio_core::{ExecRequest, SandboxProvider, SandboxSpec};
use qioqio_sandbox::os_sandbox::{LocalSandboxConfig, OsNetworkMode};
use qioqio_sandbox::LocalProcessProvider;
use tempfile::TempDir;

#[cfg(target_os = "linux")]
#[tokio::test]
async fn strict_tier_keeps_default_rustup_home_readable() {
    // Guard against a machine where the real ~/.rustup does not exist.
    let home = std::env::var("HOME").map(PathBuf::from).expect("HOME");
    let probe = home.join(".rustup/settings.toml");
    if !probe.exists() {
        let _ = std::fs::create_dir_all(home.join(".rustup"));
        std::fs::write(&probe, "version = 12\n").unwrap();
    }

    let ws = TempDir::new().unwrap();
    let provider = LocalProcessProvider::new().with_sandbox_config(LocalSandboxConfig {
        fail_closed: true,
        network_mode: OsNetworkMode::Offline,
        force_unsupported_for_test: false,
        deny_write_only: false,
    });
    let mut spec = SandboxSpec::local(ws.path());
    // Profiles always allowlist HOME (sandbox.env_allowlist default includes it).
    spec.env_allowlist = vec!["PATH".to_owned(), "HOME".to_owned()];
    let handle = provider.provision(&spec).await.unwrap();

    let out = provider
        .exec(
            &handle,
            ExecRequest::new(
                "sh",
                vec!["-c".to_owned(), "cat $HOME/.rustup/settings.toml".to_owned()],
            ),
        )
        .await
        .unwrap();
    assert_eq!(
        out.exit_code, 0,
        "strict tier must still read rustup default home: {}",
        out.stderr
    );
    provider.teardown(&handle).await.unwrap();
}
