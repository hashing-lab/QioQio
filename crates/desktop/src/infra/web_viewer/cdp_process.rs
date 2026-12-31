//! Safe Unix process-group lifecycle & orphan-reaper helpers for headless Chromium CDP.
//!
//! Keeps Chromium and all of its zygote/renderer/crashpad helper children inside a dedicated
//! process group (`process_group(0)`) so synchronous drop/abort terminates the full tree and
//! subsequent restarts on a persistent `--user-data-dir` can safely reap a prior `PPID=1` orphan.

use std::path::{Path, PathBuf};

use anyhow::Context as _;

pub(super) const CHROMIUM_PID_FILE: &str = "qioqio-cdp.pid";

pub(super) struct OwnedTempDir(PathBuf);

impl OwnedTempDir {
    pub(super) fn new(prefix: &str) -> anyhow::Result<Self> {
        let dir = std::env::temp_dir().join(format!("{prefix}{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&dir).context("create temporary incognito profile dir")?;
        Ok(Self(dir))
    }

    pub(super) fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for OwnedTempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Extracts `ws://...` from Chromium's stderr line `DevTools listening on ws://...`.
#[must_use]
pub fn parse_devtools_ws_url(line: &str) -> Option<String> {
    let idx = line.find("DevTools listening on ")?;
    let rest = line[idx + "DevTools listening on ".len()..].trim();
    rest.starts_with("ws://")
        .then(|| rest.split_whitespace().next().unwrap_or("").to_owned())
        .filter(|s| !s.is_empty())
}

/// Fallback parser for `<user_data_dir>/DevToolsActivePort` (2 lines: port and WebSocket path).
#[must_use]
pub fn read_devtools_active_port(user_data_dir: &Path) -> Option<String> {
    let contents = std::fs::read_to_string(user_data_dir.join("DevToolsActivePort")).ok()?;
    let mut lines = contents.lines().map(str::trim).filter(|l| !l.is_empty());
    let port: u16 = lines.next()?.parse().ok()?;
    let ws_path = lines.next()?;
    let path = if ws_path.starts_with('/') {
        ws_path.to_owned()
    } else {
        format!("/{ws_path}")
    };
    Some(format!("ws://127.0.0.1:{port}{path}"))
}

#[cfg(unix)]
pub(super) fn kill_unix_process_group(pid: u32) {
    if pid <= 1 {
        return;
    }
    let _ = std::process::Command::new("kill")
        .args(["-9", &format!("-{pid}")])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();
}

#[cfg(not(unix))]
pub(super) fn kill_unix_process_group(_pid: u32) {}

#[cfg(any(target_os = "linux", test))]
pub(super) fn parse_proc_stat_ppid(stat_line: &str) -> Option<u32> {
    // `/proc/<pid>/stat`: `<pid> (<comm>) <state> <ppid> ...`; comm may contain spaces/parens.
    let close_paren = stat_line.rfind(')')?;
    let fields: Vec<&str> = stat_line[close_paren + 1..].split_whitespace().collect();
    fields.get(1)?.parse::<u32>().ok()
}

#[cfg(any(target_os = "linux", test))]
pub(super) fn cmdline_matches_profile_dir(cmdline_nul_separated: &[u8], user_data_dir: &Path) -> bool {
    let expected = format!("--user-data-dir={}", user_data_dir.display());
    cmdline_nul_separated
        .split(|&b| b == 0)
        .any(|arg| std::str::from_utf8(arg).ok() == Some(expected.as_str()))
}

#[cfg(target_os = "linux")]
pub(super) fn reap_orphaned_chromium_for_profile(user_data_dir: &Path) {
    let pid_file = user_data_dir.join(CHROMIUM_PID_FILE);
    let Ok(raw) = std::fs::read_to_string(&pid_file) else {
        return;
    };
    let Ok(pid) = raw.trim().parse::<u32>() else {
        let _ = std::fs::remove_file(&pid_file);
        return;
    };
    if pid <= 1 || pid == std::process::id() {
        let _ = std::fs::remove_file(&pid_file);
        return;
    }
    let proc_dir = PathBuf::from(format!("/proc/{pid}"));
    let Ok(stat) = std::fs::read_to_string(proc_dir.join("stat")) else {
        let _ = std::fs::remove_file(&pid_file);
        return;
    };
    let Ok(cmdline) = std::fs::read(proc_dir.join("cmdline")) else {
        let _ = std::fs::remove_file(&pid_file);
        return;
    };
    // Only reap when the previous parent died (`PPID == 1`) AND the process owns this exact profile.
    if parse_proc_stat_ppid(&stat) == Some(1) && cmdline_matches_profile_dir(&cmdline, user_data_dir)
    {
        kill_unix_process_group(pid);
        let _ = std::fs::remove_file(&pid_file);
    }
}

#[cfg(not(target_os = "linux"))]
pub(super) fn reap_orphaned_chromium_for_profile(_user_data_dir: &Path) {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_proc_stat_ppid_and_matches_profile_cmdline() {
        assert_eq!(
            parse_proc_stat_ppid("856786 (chrome) S 1 856786 856786 0 -1"),
            Some(1)
        );
        assert_eq!(
            parse_proc_stat_ppid("12345 (chrome (worker)) S 999 12345 12345 0 -1"),
            Some(999)
        );
        assert_eq!(parse_proc_stat_ppid("malformed"), None);

        let dir = Path::new("/home/hunter/.qioqio/desktop/web-profile");
        let matching = b"/opt/google/chrome/google-chrome\0--headless=new\0--user-data-dir=/home/hunter/.qioqio/desktop/web-profile\0";
        let other = b"/opt/google/chrome/google-chrome\0--user-data-dir=/home/hunter/.config/google-chrome\0";
        assert!(cmdline_matches_profile_dir(matching, dir));
        assert!(!cmdline_matches_profile_dir(other, dir));
    }
}
