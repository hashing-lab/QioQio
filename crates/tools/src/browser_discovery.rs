//! Cross-platform Chromium/Chrome/Edge discovery shared by `ScreenshotTool` and Desktop Web Viewer.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};

/// Returns `true` if `name` is an existing file path (when containing separators) or
/// resolves to a file inside `$PATH`.
#[must_use]
pub fn is_executable_binary(name: &str) -> bool {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return false;
    }
    let path_env = std::env::var_os("PATH");
    resolve_binary_in_path(trimmed, path_env.as_deref()).is_some()
}

/// Discovers a Chromium-compatible browser binary for headless CDP / screenshot rendering.
///
/// Priority order:
/// 1. `explicit_override` (tilde-expanded regular file or `$PATH` binary)
/// 2. `QIOQIO_WEB_BROWSER` environment variable
/// 3. `QIOQIO_SCREENSHOT_BROWSER` environment variable
/// 4. Platform-standard browser binary paths and `$PATH` names
/// 5. Linux Playwright cache (`$HOME/.cache/ms-playwright/chromium-*/chrome-linux64/chrome` or `chrome-linux/chrome`)
#[must_use]
pub fn find_chromium_binary(explicit_override: Option<&str>) -> Option<PathBuf> {
    let web_env = std::env::var("QIOQIO_WEB_BROWSER").ok();
    let shot_env = std::env::var("QIOQIO_SCREENSHOT_BROWSER").ok();
    let home_dir = std::env::var_os("HOME").map(PathBuf::from);
    let path_env = std::env::var_os("PATH");
    find_chromium_binary_with(
        explicit_override,
        web_env.as_deref(),
        shot_env.as_deref(),
        home_dir.as_deref(),
        path_env.as_deref(),
        default_platform_candidates(),
    )
}

/// Returns localized installation guidance when no Chromium-compatible browser is found.
#[must_use]
pub fn chromium_install_guidance(locale_tag: &str) -> String {
    if locale_tag.trim().to_ascii_lowercase().starts_with("zh") {
        "未检测到可用的 Chromium / Google Chrome / Edge 浏览器。请安装 google-chrome 或 chromium，运行 `npx playwright install chromium`，或在「设置 -> 通用 -> 内嵌网页视图」中手动指定浏览器可执行文件路径（也可设置环境变量 QIOQIO_WEB_BROWSER）。可继续使用纯文本静态阅读模式或在系统浏览器中打开。".to_owned()
    } else {
        "No compatible Chromium, Google Chrome, or Microsoft Edge binary was found. Install `google-chrome` or `chromium`, run `npx playwright install chromium`, or set a custom browser executable path in Settings -> General -> Embedded Web Viewer (or `QIOQIO_WEB_BROWSER`). You can still use Static Reader mode or open the URL in your system browser.".to_owned()
    }
}

fn find_chromium_binary_with(
    explicit_override: Option<&str>,
    web_env: Option<&str>,
    shot_env: Option<&str>,
    home_dir: Option<&Path>,
    path_env: Option<&OsStr>,
    candidates: &[&str],
) -> Option<PathBuf> {
    if let Some(raw) = explicit_override.map(str::trim).filter(|s| !s.is_empty())
        && let Some(found) = resolve_override_candidate(raw, home_dir, path_env)
    {
        return Some(found);
    }

    for env_val in [web_env, shot_env] {
        if let Some(raw) = env_val.map(str::trim).filter(|s| !s.is_empty())
            && let Some(found) = resolve_override_candidate(raw, home_dir, path_env)
        {
            return Some(found);
        }
    }

    for candidate in candidates {
        if let Some(found) = resolve_binary_in_path(candidate, path_env) {
            return Some(found);
        }
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    if let Some(home) = home_dir
        && let Some(found) = find_playwright_chromium(home)
    {
        return Some(found);
    }

    let _ = home_dir;
    None
}

fn resolve_override_candidate(
    raw: &str,
    home_dir: Option<&Path>,
    path_env: Option<&OsStr>,
) -> Option<PathBuf> {
    let expanded = expand_tilde_with_home(raw, home_dir);
    if expanded.is_file() {
        return Some(expanded);
    }
    if Path::new(raw).components().count() == 1 {
        return resolve_binary_in_path(raw, path_env);
    }
    None
}

fn is_exec_file(path: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

fn resolve_binary_in_path(name: &str, path_env: Option<&OsStr>) -> Option<PathBuf> {
    let path = Path::new(name);
    if path.components().count() > 1 {
        return is_exec_file(path).then(|| path.to_path_buf());
    }
    let paths = path_env?;
    std::env::split_paths(paths)
        .map(|dir| dir.join(name))
        .find(|cand| is_exec_file(cand))
}

fn expand_tilde_with_home(raw: &str, home_dir: Option<&Path>) -> PathBuf {
    if let Some(home) = home_dir {
        if let Some(rest) = raw.strip_prefix("~/") {
            return home.join(rest);
        }
        if raw == "~" {
            return home.to_path_buf();
        }
    }
    PathBuf::from(raw)
}

fn default_platform_candidates() -> &'static [&'static str] {
    #[cfg(target_os = "macos")]
    {
        &[
            "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
            "/Applications/Chromium.app/Contents/MacOS/Chromium",
            "/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge",
            "google-chrome",
            "chromium",
        ]
    }
    #[cfg(target_os = "windows")]
    {
        &[
            "chrome.exe",
            "msedge.exe",
            r"C:\Program Files\Google\Chrome\Application\chrome.exe",
            r"C:\Program Files (x86)\Google\Chrome\Application\chrome.exe",
            r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe",
        ]
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        &[
            "google-chrome-stable",
            "google-chrome",
            "chromium",
            "chromium-browser",
            "microsoft-edge-stable",
            "microsoft-edge",
            "brave-browser",
        ]
    }
}

#[cfg(any(all(unix, not(target_os = "macos")), test))]
fn find_playwright_chromium(home_dir: &Path) -> Option<PathBuf> {
    let cache_dir = home_dir.join(".cache").join("ms-playwright");
    let entries = std::fs::read_dir(&cache_dir).ok()?;
    let mut dirs: Vec<(u64, String, PathBuf)> = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let Some(suffix) = name.strip_prefix("chromium-") else {
            continue;
        };
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let rev = suffix.parse::<u64>().unwrap_or(0);
        dirs.push((rev, name, path));
    }
    dirs.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
    for (_, _, dir) in dirs {
        for rel in ["chrome-linux64/chrome", "chrome-linux/chrome"] {
            let candidate = dir.join(rel);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsString;

    fn touch(path: &Path) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(path, b"#!/bin/sh\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755));
        }
    }

    #[test]
    fn discovery_respects_priority_explicit_then_web_env_then_shot_env_then_candidates_then_playwright() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        let bin_dir = temp.path().join("bin");
        let explicit_bin = temp.path().join("custom/my-chrome");
        let tilde_bin = home.join("opt/tilde-chrome");
        let web_env_bin = temp.path().join("env/web-chrome");
        let shot_env_bin = temp.path().join("env/shot-chrome");
        let path_cand = bin_dir.join("chromium");
        let pw_old = home.join(".cache/ms-playwright/chromium-1100/chrome-linux64/chrome");
        let pw_new = home.join(".cache/ms-playwright/chromium-1243/chrome-linux64/chrome");

        for p in [
            &explicit_bin,
            &tilde_bin,
            &web_env_bin,
            &shot_env_bin,
            &path_cand,
            &pw_old,
            &pw_new,
        ] {
            touch(p);
        }

        let path_env = OsString::from(bin_dir.as_os_str());
        let candidates = ["google-chrome-stable", "chromium"];

        // 1. Explicit override wins over env vars & PATH
        let found = find_chromium_binary_with(
            Some(explicit_bin.to_str().unwrap()),
            Some(web_env_bin.to_str().unwrap()),
            Some(shot_env_bin.to_str().unwrap()),
            Some(&home),
            Some(path_env.as_os_str()),
            &candidates,
        );
        assert_eq!(found.as_deref(), Some(explicit_bin.as_path()));

        // 1b. Tilde-expanded explicit override works
        let found_tilde = find_chromium_binary_with(
            Some("~/opt/tilde-chrome"),
            Some(web_env_bin.to_str().unwrap()),
            None,
            Some(&home),
            Some(path_env.as_os_str()),
            &candidates,
        );
        assert_eq!(found_tilde.as_deref(), Some(tilde_bin.as_path()));

        // 2. QIOQIO_WEB_BROWSER beats QIOQIO_SCREENSHOT_BROWSER and PATH
        let found_web_env = find_chromium_binary_with(
            None,
            Some(web_env_bin.to_str().unwrap()),
            Some(shot_env_bin.to_str().unwrap()),
            Some(&home),
            Some(path_env.as_os_str()),
            &candidates,
        );
        assert_eq!(found_web_env.as_deref(), Some(web_env_bin.as_path()));

        // 3. QIOQIO_SCREENSHOT_BROWSER beats PATH
        let found_shot_env = find_chromium_binary_with(
            None,
            None,
            Some(shot_env_bin.to_str().unwrap()),
            Some(&home),
            Some(path_env.as_os_str()),
            &candidates,
        );
        assert_eq!(found_shot_env.as_deref(), Some(shot_env_bin.as_path()));

        // 4. Platform candidate in PATH beats Playwright fallback
        let found_path = find_chromium_binary_with(
            None,
            None,
            None,
            Some(&home),
            Some(path_env.as_os_str()),
            &candidates,
        );
        assert_eq!(found_path.as_deref(), Some(path_cand.as_path()));

        // 5. Playwright fallback picks newest revision when PATH has no candidates
        assert_eq!(find_playwright_chromium(&home).as_deref(), Some(pw_new.as_path()));
    }

    #[test]
    fn install_guidance_is_localized() {
        assert!(chromium_install_guidance("zh-CN").contains("Chromium"));
        assert!(chromium_install_guidance("en-US").contains("QIOQIO_WEB_BROWSER"));
    }
}
