use std::path::PathBuf;
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

fn main() {
    let manifest_dir = std::env::var("CARGO_MANIFEST_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("."));
    let workspace_root = manifest_dir
        .ancestors()
        .find(|p| p.join(".git").exists())
        .map(PathBuf::from)
        .unwrap_or_else(|| manifest_dir.clone());

    let git_dir = workspace_root.join(".git");
    if git_dir.exists() {
        let head = git_dir.join("HEAD");
        if head.exists() {
            println!("cargo:rerun-if-changed={}", head.display());
            if let Ok(head_text) = std::fs::read_to_string(&head)
                && let Some(rel_ref) = head_text.trim().strip_prefix("ref: ")
            {
                let ref_path = git_dir.join(rel_ref);
                if ref_path.exists() {
                    println!("cargo:rerun-if-changed={}", ref_path.display());
                }
            }
        }
    }
    println!("cargo:rerun-if-changed=build.rs");

    let git_sha = Command::new("git")
        .args(["rev-parse", "--short=12", "HEAD"])
        .current_dir(&workspace_root)
        .output()
        .ok()
        .filter(|out| out.status.success())
        .map(|out| String::from_utf8_lossy(&out.stdout).trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "unknown".to_string());

    let profile = std::env::var("PROFILE")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "unknown".to_string());

    let build_ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);

    println!("cargo:rustc-env=QIOQIO_GIT_SHA={git_sha}");
    println!("cargo:rustc-env=QIOQIO_BUILD_PROFILE={profile}");
    println!("cargo:rustc-env=QIOQIO_BUILD_TIMESTAMP={build_ts}");
}
