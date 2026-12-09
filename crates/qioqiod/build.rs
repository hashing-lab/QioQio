include!("../../scripts/build_fingerprint.rs");

fn main() {
    let root = workspace_root_from_manifest();
    emit_common_build_metadata(&root);
    let daemon_fp = compute_scope_fingerprint(&root, FingerprintScope::Daemon);
    println!("cargo:rustc-env=QIOQIO_DAEMON_SOURCE_FP={daemon_fp}");
}
