//! 进程身份与控制：PID 复用防护的唯一实现点。
//!
//! 行为基准：archive/python-legacy/router/recovery.py `pid_alive` /
//! `process_started_at`（recovery.py:55-84）。`pid` 存活且 start time 与
//! 记录一致才算同一进程；PID 被系统复用后绝不能误杀新进程。
//!
//! 真实实现用只读的 `ps -p PID -o lstart=`（TZ=UTC0 + LC_ALL=C 子进程环境，
//! 输出固定英文格式，按 UTC 解析为 epoch）；终止进程走无 shell 的
//! `kill -TERM` 参数数组。自动化测试只注入 [`FakeProcessInfo`] /
//! [`FakeProcessControl`]，绝不触碰真实进程。

use std::collections::HashMap;
use std::path::PathBuf;
use std::process::Command;
use std::sync::Mutex;

use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};

use crate::error::{PlatformError, Result};

/// start time 比对容差（recovery.py:162 `abs(recorded - actual) > 2`）。
pub const START_TIME_TOLERANCE_SECS: f64 = 2.0;

/// 运行中进程的只读快照条目（用于 Agent 运行态核对与进程表关联）。
#[derive(Debug, Clone, PartialEq)]
pub struct ProcessEntry {
    pub pid: u32,
    pub parent_pid: Option<u32>,
    pub name: String,
    pub executable: Option<String>,
    pub args: Vec<String>,
    pub start_time: Option<f64>,
}

/// 进程信息查询（存活 + 稳定 start time）。
pub trait ProcessInfo: Send + Sync {
    /// 进程是否存活。
    fn is_alive(&self, pid: u32) -> bool;
    /// 进程 start time（epoch 秒）；未知返回 `None`（不编造）。
    fn start_time(&self, pid: u32) -> Option<f64>;
    /// 枚举当前进程列表（默认返回空；支持进程表探测的实现返回快照）。
    fn list_processes(&self) -> Vec<ProcessEntry> {
        Vec::new()
    }
    /// 记录值与实际值是否指向同一进程实例。
    fn matches_start_time(&self, pid: u32, recorded: Option<f64>) -> bool {
        match (recorded, self.start_time(pid)) {
            (Some(recorded), Some(actual)) => {
                (recorded - actual).abs() <= START_TIME_TOLERANCE_SECS
            }
            // 任一侧未知时不声称匹配：宁可不动作，也不误杀复用后的 PID。
            _ => false,
        }
    }
}

/// 进程控制（终止）抽象：真实实现只用 `kill` 子进程（无 shell、无 unsafe）。
pub trait ProcessControl: Send + Sync {
    /// 向进程发送 SIGTERM。
    ///
    /// # Errors
    /// 子进程启动失败时返回 [`PlatformError::Command`]。
    fn terminate(&self, pid: u32) -> Result<()>;
}

/// `ps`/`kill` 真实实现（只读探测 + SIGTERM；显式使用）。
#[derive(Debug, Default, Clone, Copy)]
pub struct PsProcessInfo;

impl PsProcessInfo {
    fn run_ps(&self, pid: u32, field: &str) -> Option<String> {
        let output = Command::new("/bin/ps")
            .arg("-p")
            .arg(pid.to_string())
            .arg("-o")
            .arg(field)
            .env("TZ", "UTC0")
            .env("LC_ALL", "C")
            .output()
            .ok()?;
        if !output.status.success() {
            return None;
        }
        let text = String::from_utf8(output.stdout).ok()?;
        Some(text)
    }
}

impl ProcessInfo for PsProcessInfo {
    fn is_alive(&self, pid: u32) -> bool {
        if pid == 0 {
            return false;
        }
        self.run_ps(pid, "pid=")
            .is_some_and(|text| !text.trim().is_empty())
    }

    fn start_time(&self, pid: u32) -> Option<f64> {
        if pid == 0 {
            return None;
        }
        let text = self.run_ps(pid, "lstart=")?;
        parse_lstart(&text)
    }

    fn list_processes(&self) -> Vec<ProcessEntry> {
        let mut sys = System::new();
        sys.refresh_processes_specifics(
            ProcessesToUpdate::All,
            true,
            ProcessRefreshKind::nothing()
                .without_tasks()
                .with_exe(UpdateKind::Always)
                .with_cmd(UpdateKind::Always),
        );
        sys.processes()
            .iter()
            .map(|(pid, proc)| {
                let start_secs = proc.start_time();
                ProcessEntry {
                    pid: pid.as_u32(),
                    parent_pid: proc.parent().map(Pid::as_u32),
                    name: proc.name().to_string_lossy().into_owned(),
                    executable: proc.exe().map(|p| p.to_string_lossy().into_owned()),
                    args: proc
                        .cmd()
                        .iter()
                        .map(|a| a.to_string_lossy().into_owned())
                        .collect(),
                    start_time: (start_secs > 0).then_some(start_secs as f64),
                }
            })
            .collect()
    }
}

impl ProcessControl for PsProcessInfo {
    fn terminate(&self, pid: u32) -> Result<()> {
        let status = Command::new("/bin/kill")
            .arg("-TERM")
            .arg(pid.to_string())
            .status()
            .map_err(|err| PlatformError::Command {
                argv0: "/bin/kill".into(),
                detail: err.to_string(),
            })?;
        // 目标可能已退出：只要 kill 自身执行成功即可。
        if !status.success() {
            return Err(PlatformError::Command {
                argv0: "/bin/kill".into(),
                detail: format!("kill -TERM {pid} exited non-zero"),
            });
        }
        Ok(())
    }
}

/// 解析 `ps -o lstart=`（TZ=UTC0）输出为 epoch 秒。
///
/// 格式固定为 `Www Mmm dd hh:mm:ss yyyy`（C locale），按 UTC 计算。
#[must_use]
pub fn parse_lstart(text: &str) -> Option<f64> {
    let line = text.lines().map(str::trim).find(|line| !line.is_empty())?;
    let mut parts = line.split_whitespace();
    // "Sat Nov 21 12:17:40 2026"：星期 月 日 时间 年。
    let _weekday = parts.next()?;
    let month = month_number(parts.next()?)?;
    let day: u32 = parts.next()?.parse().ok()?;
    let mut clock = parts.next()?.split(':');
    let hour: i64 = clock.next()?.parse().ok()?;
    let minute: i64 = clock.next()?.parse().ok()?;
    let second: i64 = clock.next()?.parse().ok()?;
    let year: i64 = parts.next()?.parse().ok()?;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    let days = days_from_civil(year, month, day) - days_from_civil(1970, 1, 1);
    Some((days * 86_400 + hour * 3_600 + minute * 60 + second) as f64)
}

/// 月份名（C locale）转 1-12。
#[must_use]
pub fn month_number(name: &str) -> Option<u32> {
    let normalized = name.trim().to_ascii_lowercase();
    let months = [
        "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
    ];
    months
        .iter()
        .position(|m| *m == normalized)
        .map(|index| (index + 1) as u32)
}

/// civil 日期 → 自 1970-01-01 的天数（Howard Hinnant 算法）。
#[must_use]
pub fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let y = if i64::from(month) <= 2 {
        year - 1
    } else {
        year
    };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400; // [0, 399]
    let m = i64::from(month);
    let d = i64::from(day);
    let mp = (m + 9) % 12; // Mar=0
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// 测试用进程表：`pid -> Some(start_time)` 表示存活；`None` 表示存活但
/// start time 未知（模拟 `ps` 滞后）；键缺失表示已退出。
#[derive(Debug, Default)]
pub struct FakeProcessInfo {
    entries: Mutex<HashMap<u32, Option<f64>>>,
    process_details: Mutex<HashMap<u32, ProcessEntry>>,
}

impl FakeProcessInfo {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// 标记进程存活（含 start time）。
    pub fn alive(&self, pid: u32, start_time: f64) {
        self.entries
            .lock()
            .expect("fake process table lock")
            .insert(pid, Some(start_time));
    }

    /// 注入包含可执行路径与参数行的完整进程条目（供 Agent 运行态识别测试）。
    pub fn spawn_entry(&self, entry: ProcessEntry) {
        let pid = entry.pid;
        let start_time = entry.start_time;
        self.entries
            .lock()
            .expect("fake process table lock")
            .insert(pid, start_time);
        self.process_details
            .lock()
            .expect("fake process details lock")
            .insert(pid, entry);
    }

    /// 标记进程存活但 start time 未知。
    pub fn alive_unknown_start(&self, pid: u32) {
        self.entries
            .lock()
            .expect("fake process table lock")
            .insert(pid, None);
    }

    /// 模拟进程退出。
    pub fn kill(&self, pid: u32) {
        self.entries
            .lock()
            .expect("fake process table lock")
            .remove(&pid);
        self.process_details
            .lock()
            .expect("fake process details lock")
            .remove(&pid);
    }

    /// 模拟 PID 被系统复用：同一 pid、不同 start time。
    pub fn reuse_pid(&self, pid: u32, new_start_time: f64) {
        self.alive(pid, new_start_time);
    }
}

impl ProcessInfo for FakeProcessInfo {
    fn is_alive(&self, pid: u32) -> bool {
        self.entries
            .lock()
            .expect("fake process table lock")
            .contains_key(&pid)
    }

    fn start_time(&self, pid: u32) -> Option<f64> {
        self.entries
            .lock()
            .expect("fake process table lock")
            .get(&pid)
            .and_then(|entry| *entry)
    }

    fn list_processes(&self) -> Vec<ProcessEntry> {
        self.process_details
            .lock()
            .expect("fake process details lock")
            .values()
            .cloned()
            .collect()
    }
}

/// 测试用控制：只记录，不发送信号。
#[derive(Debug, Default)]
pub struct FakeProcessControl {
    signals: Mutex<Vec<u32>>,
}

impl FakeProcessControl {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// 已收到的 SIGTERM 目标（顺序保持）。
    #[must_use]
    pub fn signals(&self) -> Vec<u32> {
        self.signals.lock().expect("fake control lock").clone()
    }
}

impl ProcessControl for FakeProcessControl {
    fn terminate(&self, pid: u32) -> Result<()> {
        self.signals.lock().expect("fake control lock").push(pid);
        Ok(())
    }
}

/// 真实 `ps` 只读探测的封装入口（scproxy/CLI 显式使用）。
#[must_use]
pub fn ps_binary() -> PathBuf {
    PathBuf::from("/bin/ps")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_lstart_utc() {
        // TZ=UTC0 下 ps 输出的固定格式；期望值与 `date -u` 对拍过。
        assert!((parse_lstart("Thu Jan  1 00:00:00 2026").unwrap() - 1_767_225_600.0).abs() < 1.0);
        assert!(
            (parse_lstart("Sat Nov 21 12:00:00 2026").unwrap() - 1_795_262_400.0).abs() < 1.0,
            "Nov 21 2026 12:00 UTC must be 1795262400"
        );
        // 闰年 2024-02-29（epoch 1709188215 = 19782 天 * 86400 + 23415s）。
        assert!((parse_lstart("Thu Feb 29 06:30:15 2024").unwrap() - 1_709_188_215.0).abs() < 1.0);
    }

    #[test]
    fn parse_lstart_rejects_garbage() {
        assert!(parse_lstart("").is_none());
        assert!(parse_lstart("not a date at all").is_none());
        assert!(parse_lstart("Sat Foo 21 12:00:00 2026").is_none());
        assert!(parse_lstart("Sat Nov 99 12:00:00 2026").is_none());
    }

    #[test]
    fn fake_process_info_pid_reuse_semantics() {
        let info = FakeProcessInfo::new();
        info.alive(1000, 100.0);
        assert!(info.is_alive(1000));
        assert!(info.matches_start_time(1000, Some(100.0)));
        assert!(info.matches_start_time(1000, Some(101.5))); // 容差 2s 内
        info.reuse_pid(1000, 999_999.0);
        // PID 复用：start time 不再匹配。
        assert!(info.is_alive(1000));
        assert!(!info.matches_start_time(1000, Some(100.0)));
        // 未知 start time：不声称匹配（宁可不动作）。
        info.alive_unknown_start(1001);
        assert!(info.is_alive(1001));
        assert!(!info.matches_start_time(1001, Some(50.0)));
        assert!(!info.matches_start_time(1001, None));
        info.kill(1000);
        assert!(!info.is_alive(1000));
    }

    #[test]
    fn fake_control_records_signals() {
        let control = FakeProcessControl::new();
        control.terminate(42).unwrap();
        control.terminate(43).unwrap();
        assert_eq!(control.signals(), vec![42, 43]);
    }

    #[test]
    fn real_ps_readonly_sanity() {
        use crate::clock::Clock;
        // 只读探测本进程（ps 不写任何系统状态；读写路径测试一律用 fake）。
        let info = PsProcessInfo;
        let pid = std::process::id();
        assert!(info.is_alive(pid), "current pid must be alive per ps");
        let start = info.start_time(pid);
        assert!(start.is_some(), "ps -o lstart= must return a start time");
        let now = crate::clock::SystemClock.now();
        assert!(
            start.unwrap() < now + 86_400.0,
            "start time must be in the past"
        );
        assert!(
            info.matches_start_time(pid, start),
            "self start time must match"
        );
        // macOS pid 上限 99999：该 pid 不可能存活。
        assert!(!info.is_alive(99_999_999));

        let procs = info.list_processes();
        assert!(
            procs.iter().any(|p| p.pid == pid),
            "sysinfo list_processes must find current test process {pid}"
        );
    }

    #[test]
    fn fake_spawn_entry_populates_and_cleans_list_processes() {
        let fake = FakeProcessInfo::new();
        fake.spawn_entry(ProcessEntry {
            pid: 4242,
            parent_pid: Some(1),
            name: "ChatGPT".to_string(),
            executable: Some("/Applications/ChatGPT.app/Contents/MacOS/ChatGPT".to_string()),
            args: vec!["/Applications/ChatGPT.app/Contents/MacOS/ChatGPT".to_string()],
            start_time: Some(1_700_000_000.0),
        });
        assert!(fake.is_alive(4242));
        let listed = fake.list_processes();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].pid, 4242);
        fake.kill(4242);
        assert!(fake.list_processes().is_empty());
    }
}
