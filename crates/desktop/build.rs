include!("../../scripts/build_fingerprint.rs");

fn main() {
    let root = workspace_root_from_manifest();
    emit_common_build_metadata(&root);
    let desktop_fp = compute_scope_fingerprint(&root, FingerprintScope::Desktop);
    let cli_fp = compute_scope_fingerprint(&root, FingerprintScope::Cli);
    let daemon_fp = compute_scope_fingerprint(&root, FingerprintScope::Daemon);
    println!("cargo:rustc-env=QIOQIO_DESKTOP_SOURCE_FP={desktop_fp}");
    println!("cargo:rustc-env=QIOQIO_EXPECTED_CLI_SOURCE_FP={cli_fp}");
    println!("cargo:rustc-env=QIOQIO_EXPECTED_DAEMON_SOURCE_FP={daemon_fp}");
}
