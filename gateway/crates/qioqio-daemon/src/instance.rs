//! 单实例文件锁（flock + PID/start-time 双重校验）。
//!
//! flock 在进程死亡时由 OS 自动释放；锁文件内写入的
//! `pid <pid>\nstart_time <sec>` 供审计与「持锁者是否存活」复核
//! （start time 来自 `platform::PsProcessInfo`，`ps -o lstart=` TZ=UTC 解析，
//! 绝不做 PID 复用误判）。

use std::path::Path;

use fs2::FileExt;
use qioqio_platform::process::{ProcessInfo, PsProcessInfo};

use crate::error::{DaemonError, Result};

/// 已获取的单实例锁（持有文件句柄，Drop 释放）。
pub struct InstanceLock {
    file: std::fs::File,
    path: std::path::PathBuf,
}

impl std::fmt::Debug for InstanceLock {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("InstanceLock")
            .field("path", &self.path)
            .finish_non_exhaustive()
    }
}

impl InstanceLock {
    /// 获取锁；被其他存活进程持有 → [`DaemonError::InstanceHeld`]。
    ///
    /// # Errors
    /// flock 失败（被持有）或锁文件 I/O 失败。
    pub fn acquire(path: &Path) -> Result<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let mut opts = std::fs::OpenOptions::new();
        opts.create(true).truncate(false).write(true).read(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let file = opts.open(path)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = file.metadata()?.permissions().mode() & 0o777;
            if mode != 0o600 {
                let _ = file.set_permissions(std::fs::Permissions::from_mode(0o600));
            }
        }
        file.try_lock_exclusive().map_err(|_| {
            let mut holder = HolderInfo {
                pid: 0,
                start_time: 0.0,
            };
            // 首个实例拿到 flock 到完成 write+sync 之间有极短窗口；短重试避免误读 pid=0。
            for attempt in 0..5 {
                if let Some(found) = read_holder(path) {
                    holder = found;
                    break;
                }
                if attempt < 4 {
                    std::thread::sleep(std::time::Duration::from_millis(20));
                }
            }
            // 只要 OS flock 明确被持有：同实例、pid 未知（极端并发窗口）均应返回 InstanceHeld；
            // 仅当读出明确非零 PID 且该进程已不存活时才报 stale 异常。
            let same_instance = holder.pid != 0
                && PsProcessInfo.matches_start_time(holder.pid, Some(holder.start_time));
            let pid_alive = holder.pid != 0 && PsProcessInfo.is_alive(holder.pid);
            if holder.pid == 0 || same_instance || (holder.start_time == 0.0 && pid_alive) {
                DaemonError::InstanceHeld { pid: holder.pid }
            } else if pid_alive {
                // start_time 存在微小偏差但进程仍活着且确实持有 OS flock，同样视为已运行。
                DaemonError::InstanceHeld { pid: holder.pid }
            } else {
                DaemonError::Other(format!(
                    "instance lock {} is held by a stale record (pid {} not alive); flock should have been released by the OS",
                    path.display(),
                    holder.pid
                ))
            }
        })?;
        let start_time = PsProcessInfo.start_time(std::process::id()).unwrap_or(0.0);
        let pid = std::process::id();
        let exe = std::env::current_exe()
            .map(|p| p.display().to_string())
            .unwrap_or_default();
        // 审计信息直接写进已锁定的同一文件句柄：原子 rename 会换 inode，
        // 让 flock 失去保护对象（锁文件绝不走 write_private_atomic）。
        {
            use std::io::{Seek, SeekFrom, Write};
            let mut locked = file;
            locked.set_len(0)?;
            locked.seek(SeekFrom::Start(0))?;
            if exe.is_empty() {
                write!(locked, "pid {pid}\nstart_time {start_time:.3}\n")?;
            } else {
                write!(locked, "pid {pid}\nstart_time {start_time:.3}\nexe {exe}\n")?;
            }
            locked.sync_all()?;
            Ok(Self {
                file: locked,
                path: path.to_path_buf(),
            })
        }
    }

    /// 锁文件路径。
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for InstanceLock {
    fn drop(&mut self) {
        let _ = self.file.unlock();
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct HolderInfo {
    pid: u32,
    start_time: f64,
}

fn read_holder(path: &Path) -> Option<HolderInfo> {
    let text = std::fs::read_to_string(path).ok()?;
    let mut pid = None;
    let mut start_time = None;
    for line in text.lines() {
        let mut parts = line.split_whitespace();
        match parts.next() {
            Some("pid") => pid = parts.next().and_then(|v| v.parse().ok()),
            Some("start_time") => start_time = parts.next().and_then(|v| v.parse().ok()),
            _ => {}
        }
    }
    Some(HolderInfo {
        pid: pid?,
        start_time: start_time.unwrap_or(0.0),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_lock(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "qioqio-daemon-instance-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir.join("daemon.lock")
    }

    #[test]
    fn second_acquire_on_same_home_is_rejected() {
        let path = temp_lock("held");
        let _first = InstanceLock::acquire(&path).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "daemon.lock must be 0600");
        }
        let err = InstanceLock::acquire(&path).unwrap_err();
        match err {
            DaemonError::InstanceHeld { pid } => {
                assert_eq!(pid, std::process::id(), "holder pid must be ours");
            }
            other => panic!("expected InstanceHeld, got {other:?}"),
        }
        // 释放后可再获取。
        let holder = read_holder(&path).unwrap();
        assert_eq!(holder.pid, std::process::id());
        drop(_first);
        let _second = InstanceLock::acquire(&path).unwrap();
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }
}
