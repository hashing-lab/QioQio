//! macOS permissive posture tests: credential red lines, confinement-mode
//! selection, and (on macOS) the generated SBPL text itself.

#[cfg(target_os = "macos")]
use rightkit_sandbox::{NetworkPolicy, SandboxPolicy};
use qioqio_sandbox::{
    ConfinementMode, credential_deny_read_paths, permissive_confinement_mode,
};
use std::path::PathBuf;

fn home() -> PathBuf {
    std::env::var("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("/"))
}

#[test]
fn macos_credential_deny_list_covers_keychains_and_browser_stores() {
    let paths = credential_deny_read_paths(&home(), None);
    // Cross-platform red lines.
    for rel in [".ssh", ".aws", ".gnupg", ".kube"] {
        assert!(paths.iter().any(|p| p.ends_with(rel)), "missing {rel}");
    }
    if cfg!(target_os = "macos") {
        assert!(
            paths
                .iter()
                .any(|p| p.ends_with("Library/Keychains")),
            "macOS must deny-read ~/Library/Keychains"
        );
        assert!(
            paths
                .iter()
                .any(|p| p.ends_with("Library/Application Support/Google/Chrome")),
            "macOS must deny-read the Chrome cookie store"
        );
    }
}

#[test]
fn macos_permissive_posture_selects_write_only_confinement() {
    if cfg!(target_os = "macos") {
        assert_eq!(
            permissive_confinement_mode(),
            ConfinementMode::WriteOnly,
            "permissive posture on macOS must use the default-allow WriteOnly profile \
             (a Strict (deny default) profile cannot read $HOME)"
        );
    } else {
        assert_eq!(
            permissive_confinement_mode(),
            ConfinementMode::Strict,
            "Linux uses Landlock with a read grant on `/` (WriteOnly is macOS-only)"
        );
    }
}

#[cfg(target_os = "macos")]
#[test]
fn macos_write_only_sbpl_shape_realpaths_and_denies_last() {
    use rightkit_sandbox::seatbelt;
    use std::path::Path;

    let ws = std::env::temp_dir().join("qioqio_sbx_ws_test");
    std::fs::create_dir_all(&ws).unwrap();
    let mut policy = SandboxPolicy::new()
        .mode(ConfinementMode::WriteOnly)
        .network(NetworkPolicy::Allow)
        .allow_read(Path::new("/"))
        .allow_write(&ws)
        // A symlinked temp dir must resolve to /private/... in the emitted SBPL.
        .allow_write(Path::new("/tmp/qioqio_sbx_ws_tmp"));
    for denied in credential_deny_read_paths(&home(), None) {
        policy = policy.deny_read(&denied);
    }

    let profile = seatbelt::try_profile_for(&policy).expect("profile builds");

    // Default-allow base: reads, execution, Mach-lookup and sysctl stay open.
    assert!(profile.contains("(allow default)"));
    assert!(profile.contains("(deny file-write*)"));
    // Writes re-allowed beneath the (realpath-resolved) workspace.
    let ws_real = std::fs::canonicalize(&ws).unwrap();
    assert!(
        profile.contains(&format!("(subpath \"{}\")", ws_real.display())),
        "workspace write grant must be realpath-resolved: {profile}"
    );
    // /tmp must be resolved to /private/tmp inside the profile.
    assert!(
        profile.contains("/private/tmp"),
        "symlinked /tmp must be canonicalized: {profile}"
    );
    // Credential denies are emitted after the allows so they win in SBPL.
    let last_allow_write = profile
        .rfind("(allow file-write*")
        .expect("write allow present");
    let first_deny = profile
        .find("(deny file-read* file-write*")
        .expect("credential deny present");
    assert!(
        first_deny > last_allow_write,
        "deny rules must come after allow rules (last-match wins in SBPL)"
    );
    assert!(profile.contains("Library/Keychains"));

    let _ = std::fs::remove_dir_all(&ws);
    let _ = std::fs::remove_dir_all("/tmp/qioqio_sbx_ws_tmp");
}
