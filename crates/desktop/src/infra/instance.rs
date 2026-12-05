//! Desktop foreground single-instance file lock (`0600` flock) and Unix socket wakeup,
//! plus strict `qioqio://extension/login?pairId=<id>` deep-link parsing.
//!
//! Relocated from legacy `gateway/app/src-tauri/src/instance.rs` with zero Tauri dependencies.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

#[cfg(unix)]
use std::os::unix::net::{UnixListener, UnixStream};

use fs2::FileExt;
use qioqio_platform::process::{ProcessInfo, PsProcessInfo};
use serde::Serialize;

/// Canonical single-instance lock file path (`<home>/runtime/router/state/app.lock`).
#[must_use]
pub fn app_lock_path(home: &Path) -> PathBuf {
    home.join("runtime")
        .join("router")
        .join("state")
        .join("app.lock")
}

/// Resolves the wakeup Unix socket path, falling back to `/tmp` when the path exceeds
/// macOS's 104-byte `sun_path` limit.
#[must_use]
pub fn app_socket_path(lock_path: &Path) -> PathBuf {
    let candidate = lock_path
        .parent()
        .map_or_else(|| PathBuf::from("app.sock"), |p| p.join("app.sock"));
    if candidate.as_os_str().len() <= 96 {
        return candidate;
    }
    let hash = fnv1a_64(lock_path.as_os_str().as_encoded_bytes());
    std::env::temp_dir().join(format!("qioqio-app-{hash:016x}.sock"))
}

fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for &b in bytes {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash
}

/// Holds the desktop single-instance exclusive file lock (`Drop` unlocks and removes socket).
pub struct AppInstanceLock {
    file: File,
    lock_path: PathBuf,
    sock_path: Option<PathBuf>,
    #[cfg(unix)]
    listener: Option<UnixListener>,
}

impl std::fmt::Debug for AppInstanceLock {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AppInstanceLock")
            .field("lock_path", &self.lock_path)
            .field("sock_path", &self.sock_path)
            .finish_non_exhaustive()
    }
}

#[derive(Debug)]
pub enum AcquireOutcome {
    Primary(AppInstanceLock),
    AlreadyRunning { pid: u32, activated: bool },
}

#[derive(Debug, Clone, PartialEq)]
struct HolderInfo {
    pid: u32,
    start_time: f64,
    sock: Option<PathBuf>,
}

fn read_holder(path: &Path) -> Option<HolderInfo> {
    let text = std::fs::read_to_string(path).ok()?;
    let mut pid = None;
    let mut start_time = None;
    let mut sock = None;
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("pid ") {
            pid = rest.trim().parse().ok();
        } else if let Some(rest) = line.strip_prefix("start_time ") {
            start_time = rest.trim().parse().ok();
        } else if let Some(rest) = line.strip_prefix("sock ") {
            let trimmed = rest.trim();
            if !trimmed.is_empty() {
                sock = Some(PathBuf::from(trimmed));
            }
        }
    }
    Some(HolderInfo {
        pid: pid?,
        start_time: start_time.unwrap_or(0.0),
        sock,
    })
}

fn notify_existing_instance(sock: &Path, command: &str) -> bool {
    #[cfg(unix)]
    {
        let Ok(mut stream) = UnixStream::connect(sock) else {
            return false;
        };
        let _ = stream.set_write_timeout(Some(Duration::from_millis(500)));
        let payload = if command.ends_with('\n') {
            command.to_string()
        } else {
            format!("{command}\n")
        };
        stream.write_all(payload.as_bytes()).is_ok()
    }
    #[cfg(not(unix))]
    {
        let _ = (sock, command);
        false
    }
}

impl AppInstanceLock {
    pub fn acquire(home: &Path) -> std::io::Result<AcquireOutcome> {
        Self::acquire_with_command(home, "show")
    }

    pub fn acquire_with_command(home: &Path, command: &str) -> std::io::Result<AcquireOutcome> {
        let lock_path = app_lock_path(home);
        Self::acquire_at_with_command(&lock_path, command)
    }

    pub fn acquire_at_with_command(
        lock_path: &Path,
        command: &str,
    ) -> std::io::Result<AcquireOutcome> {
        if let Some(parent) = lock_path.parent() {
            std::fs::create_dir_all(parent)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700));
            }
        }
        let mut opts = std::fs::OpenOptions::new();
        opts.create(true).truncate(false).write(true).read(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut file = opts.open(lock_path)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = file.metadata()?.permissions().mode() & 0o777;
            if mode != 0o600 {
                let _ = file.set_permissions(std::fs::Permissions::from_mode(0o600));
            }
        }

        if file.try_lock_exclusive().is_err() {
            let mut holder = HolderInfo {
                pid: 0,
                start_time: 0.0,
                sock: None,
            };
            for attempt in 0..5 {
                if let Some(found) = read_holder(lock_path) {
                    holder = found;
                    break;
                }
                if attempt < 4 {
                    std::thread::sleep(Duration::from_millis(20));
                }
            }
            let default_sock = app_socket_path(lock_path);
            let sock_to_notify = holder.sock.as_deref().unwrap_or(&default_sock);
            let mut activated = notify_existing_instance(sock_to_notify, command);
            if !activated && sock_to_notify != default_sock {
                activated = notify_existing_instance(&default_sock, command);
            }
            return Ok(AcquireOutcome::AlreadyRunning {
                pid: holder.pid,
                activated,
            });
        }

        let sock_path = app_socket_path(lock_path);
        #[cfg(unix)]
        let (listener, bound_sock_path) = {
            if let Some(sock_parent) = sock_path.parent() {
                let _ = std::fs::create_dir_all(sock_parent);
            }
            let _ = std::fs::remove_file(&sock_path);
            match UnixListener::bind(&sock_path) {
                Ok(listener) => {
                    use std::os::unix::fs::PermissionsExt;
                    let _ = std::fs::set_permissions(
                        &sock_path,
                        std::fs::Permissions::from_mode(0o600),
                    );
                    (Some(listener), Some(sock_path))
                }
                Err(_) => (None, None),
            }
        };
        #[cfg(not(unix))]
        let bound_sock_path: Option<PathBuf> = None;

        let pid = std::process::id();
        let start_time = PsProcessInfo.start_time(pid).unwrap_or(0.0);
        file.set_len(0)?;
        file.seek(SeekFrom::Start(0))?;
        if let Some(sock) = &bound_sock_path {
            write!(
                file,
                "pid {pid}\nstart_time {start_time:.3}\nsock {}\n",
                sock.display()
            )?;
        } else {
            write!(file, "pid {pid}\nstart_time {start_time:.3}\n")?;
        }
        file.sync_all()?;

        Ok(AcquireOutcome::Primary(Self {
            file,
            lock_path: lock_path.to_path_buf(),
            sock_path: bound_sock_path,
            #[cfg(unix)]
            listener,
        }))
    }

    #[must_use]
    pub fn lock_path(&self) -> &Path {
        &self.lock_path
    }

    #[cfg(unix)]
    pub fn take_activation_listener(&mut self) -> Option<UnixListener> {
        self.listener.take()
    }
}

#[cfg(unix)]
pub fn read_activation_command(mut stream: UnixStream) -> Option<String> {
    let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));
    let mut buf = [0u8; 512];
    let n = stream.read(&mut buf).ok()?;
    let cmd = String::from_utf8_lossy(&buf[..n]).trim().to_string();
    (!cmd.is_empty()).then_some(cmd)
}

impl Drop for AppInstanceLock {
    fn drop(&mut self) {
        if let Some(sock) = &self.sock_path {
            let _ = std::fs::remove_file(sock);
        }
        let _ = self.file.unlock();
    }
}

/// Parsed `qioqio://extension/login?pairId=<id>` deep-link.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExtensionLoginDeepLink {
    pub pair_id: String,
    pub raw_url: String,
}

fn is_valid_pair_id(id: &str) -> bool {
    (4..=80).contains(&id.len())
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

#[must_use]
pub fn parse_extension_login_uri(raw: &str) -> Option<ExtensionLoginDeepLink> {
    let trimmed = raw.trim();
    let rest = trimmed.strip_prefix("qioqio://")?;
    let (route_part, query) = rest.split_once('?')?;
    let route = route_part.trim_end_matches('/').to_ascii_lowercase();
    if route != "extension/login" && route != "extension-login" {
        return None;
    }
    let pair_id = query.split('&').find_map(|pair| {
        let (k, v) = pair.split_once('=')?;
        let key = k.trim();
        (key.eq_ignore_ascii_case("pairId") || key.eq_ignore_ascii_case("pair_id"))
            .then(|| v.trim())
    })?;
    if !is_valid_pair_id(pair_id) {
        return None;
    }
    Some(ExtensionLoginDeepLink {
        pair_id: pair_id.to_string(),
        raw_url: trimmed.to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn singleton_lock_blocks_second_acquire_and_notifies_primary() {
        let dir = tempfile::tempdir().expect("tempdir");
        let AcquireOutcome::Primary(mut first) = AppInstanceLock::acquire(dir.path()).unwrap()
        else {
            panic!("first acquire must succeed");
        };

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(first.lock_path())
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o600, "app.lock must be 0600");
        }

        #[cfg(unix)]
        let recv_handle = {
            let listener = first
                .take_activation_listener()
                .expect("activation listener must bind");
            listener.set_nonblocking(false).unwrap();
            std::thread::spawn(move || {
                let (stream, _) = listener.accept().unwrap();
                read_activation_command(stream)
            })
        };

        let second = AppInstanceLock::acquire(dir.path()).unwrap();
        match second {
            AcquireOutcome::AlreadyRunning { pid, activated } => {
                assert_eq!(pid, std::process::id());
                #[cfg(unix)]
                assert!(activated, "second launch must notify primary");
            }
            AcquireOutcome::Primary(_) => panic!("second acquire must be rejected"),
        }

        #[cfg(unix)]
        {
            let cmd = recv_handle.join().unwrap();
            assert_eq!(cmd.as_deref(), Some("show"));
        }

        let sock_path = first.sock_path.clone();
        drop(first);
        if let Some(sp) = sock_path {
            assert!(!sp.exists(), "socket should be removed when primary drops");
        }

        let AcquireOutcome::Primary(third) = AppInstanceLock::acquire(dir.path()).unwrap() else {
            panic!("re-acquire after drop must succeed");
        };
        drop(third);
    }

    #[test]
    fn long_lock_path_falls_back_to_short_socket_path() {
        let long_dir = PathBuf::from("/tmp").join("a".repeat(120)).join("app.lock");
        let sock = app_socket_path(&long_dir);
        assert!(sock.as_os_str().len() <= 96, "sock too long: {sock:?}");
    }

    #[test]
    fn extension_login_uri_validates_scheme_and_pair_id() {
        let ok = parse_extension_login_uri("qioqio://extension/login?pairId=pair_abc-1234")
            .expect("valid uri");
        assert_eq!(ok.pair_id, "pair_abc-1234");
        assert!(parse_extension_login_uri("https://extension/login?pairId=abcd").is_none());
        assert!(parse_extension_login_uri("qioqio://extension/login?pairId=a").is_none());
        assert!(parse_extension_login_uri("qioqio://extension/login?pairId=../bad").is_none());
    }
}
