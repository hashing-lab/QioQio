//! 目录布局解析（QIOQIO_HOME 覆盖 → 测试隔离；默认
//! `$HOME/Library/Application Support/QioQio`）。
//!
//! 布局（与桌面壳 `app/src-tauri/src/lib.rs` 的读取路径对齐）：
//!
//! ```text
//! <home>/config.json                     # daemon 配置（0600，原子写）
//! <home>/settings.json                   # settings 存储（0600，原子写）
//! <home>/config/*.json                   # 策略存储（rules/endpoints/policy/providers/models）
//! <home>/runtime/router/state/           # 运行时 state（0700）
//! <home>/runtime/router/state/control-api-token   # Control API Bearer token（0600）
//! <home>/runtime/router/state/daemon.lock        # 单实例 flock
//! <home>/runtime/router/state/daemon-state.json  # 运行状态（0600）
//! <home>/runtime/router/state/runtime-ports.json # 解析后真实端口（0600）
//! <home>/runtime/router/state/ca/                # CA 存储（key 0600）
//! <home>/runtime/router/logs/events.jsonl        # 连接元数据事件（0600，按体积轮转）
//! <home>/runtime/router/store/                   # 持久化请求日志/去重正文/剥离媒体（0700/0600）
//! <home>/runtime/router/tmp/                     # 大请求流式溢写临时目录（0700/0600）
//! ```
//!
//! `QIOQIO_APP_SUPPORT` 与桌面壳同语义（第二优先级）；`QIOQIO_HOME` 供测试
//! 与 CLI 显式隔离（最高优先级）。

use std::path::{Path, PathBuf};

use crate::error::{DaemonError, Result};

/// 解析后的目录布局。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Paths {
    home: PathBuf,
    state_dir: PathBuf,
    logs_dir: PathBuf,
    policy_dir: PathBuf,
}

impl Paths {
    /// 按环境变量解析目录布局。
    #[must_use]
    pub fn resolve() -> Self {
        let override_dir = std::env::var("QIOQIO_HOME")
            .ok()
            .filter(|v| !v.trim().is_empty())
            .or_else(|| {
                std::env::var("QIOQIO_APP_SUPPORT")
                    .ok()
                    .filter(|v| !v.trim().is_empty())
            });
        let home = override_dir.map_or_else(
            || {
                let home_dir = std::env::var("HOME").unwrap_or_else(|_| ".".to_string());
                PathBuf::from(home_dir)
                    .join("Library")
                    .join("Application Support")
                    .join("QioQio")
            },
            PathBuf::from,
        );
        Self::under(Path::new(&home))
    }

    /// 以给定 home 构造（测试注入隔离目录）。
    #[must_use]
    pub fn under(home: &Path) -> Self {
        let runtime = home.join("runtime").join("router");
        Self {
            home: home.to_path_buf(),
            state_dir: runtime.join("state"),
            logs_dir: runtime.join("logs"),
            policy_dir: home.join("config"),
        }
    }

    /// home 根目录。
    #[must_use]
    pub fn home(&self) -> &Path {
        &self.home
    }

    /// 运行时 state 目录。
    #[must_use]
    pub fn state_dir(&self) -> &Path {
        &self.state_dir
    }

    /// 运行时本地二进制工具目录（`<home>/runtime/bin`，用于存放按需编译的 `scproxy` 等辅助程序）。
    #[must_use]
    pub fn runtime_bin_dir(&self) -> PathBuf {
        self.home.join("runtime").join("bin")
    }

    /// macOS SystemConfiguration helper（`scproxy`）默认路径。
    #[must_use]
    pub fn scproxy_helper_file(&self) -> PathBuf {
        self.runtime_bin_dir().join("scproxy")
    }

    /// config.json。
    #[must_use]
    pub fn config_file(&self) -> PathBuf {
        self.home.join("config.json")
    }

    /// settings.json。
    #[must_use]
    pub fn settings_file(&self) -> PathBuf {
        self.home.join("settings.json")
    }

    /// 策略存储目录（rules.json / endpoints.json / policy.json / providers.json）。
    #[must_use]
    pub fn policy_dir(&self) -> &Path {
        &self.policy_dir
    }

    /// 入站 TLS 指纹画像与手工绑定文件（`<home>/config/fingerprint-profiles.json`，0600）。
    #[must_use]
    pub fn fingerprint_profiles_file(&self) -> PathBuf {
        self.policy_dir.join("fingerprint-profiles.json")
    }

    /// Agent 注册表与已知/已忽略未知进程持久化文件（`<home>/config/agents.json`，0600）。
    #[must_use]
    pub fn agents_file(&self) -> PathBuf {
        self.policy_dir.join("agents.json")
    }

    /// Agent Profile 持久化文件（`<home>/config/agent-profiles.json`，0600）。
    #[must_use]
    pub fn agent_profiles_file(&self) -> PathBuf {
        self.policy_dir.join("agent-profiles.json")
    }

    /// 路由规则持久化文件（`<home>/config/rules.json`，0600）。
    #[must_use]
    pub fn rules_file(&self) -> PathBuf {
        self.policy_dir.join("rules.json")
    }

    /// 定时/周期调度任务持久化文件（`<home>/config/schedules.json`，0600）。
    #[must_use]
    pub fn schedules_file(&self) -> PathBuf {
        self.policy_dir.join("schedules.json")
    }

    /// Endpoint 注册表持久化文件（`<home>/config/endpoints.json`，0600）。
    #[must_use]
    pub fn endpoints_file(&self) -> PathBuf {
        self.policy_dir.join("endpoints.json")
    }

    /// 自定义 Web/LLM 协议规范文件（`<home>/config/custom-protocols.json`，0600）。
    #[must_use]
    pub fn custom_protocols_file(&self) -> PathBuf {
        self.policy_dir.join("custom-protocols.json")
    }

    /// 全局与 Endpoint Bypass 规则持久化文件（`<home>/config/policy.json`，0600）。
    #[must_use]
    pub fn policy_file(&self) -> PathBuf {
        self.policy_dir.join("policy.json")
    }

    /// 应用级 Legacy Bypass 覆盖文件（`<home>/config/overrides.json`，0600）。
    #[must_use]
    pub fn overrides_file(&self) -> PathBuf {
        self.policy_dir.join("overrides.json")
    }

    /// Onboarding 代理/配置快照备份目录（`<home>/backups`）。
    #[must_use]
    pub fn backups_dir(&self) -> PathBuf {
        self.home.join("backups")
    }

    /// Provider 注册表持久化文件（`<home>/config/providers.json`，0600，绝无密钥）。
    #[must_use]
    pub fn providers_file(&self) -> PathBuf {
        self.policy_dir.join("providers.json")
    }

    /// Provider 密钥更新时间元数据（`<home>/config/key-meta.json`，0600，仅时间戳、绝无密钥）。
    #[must_use]
    pub fn key_meta_file(&self) -> PathBuf {
        self.policy_dir.join("key-meta.json")
    }

    /// 模型选择策略持久化文件（`<home>/config/models.json`，0600）。
    #[must_use]
    pub fn models_file(&self) -> PathBuf {
        self.policy_dir.join("models.json")
    }

    /// Model Catalog 分离注册表持久化文件（`<home>/config/models-catalog.json`，0600）。
    #[must_use]
    pub fn models_catalog_file(&self) -> PathBuf {
        self.policy_dir.join("models-catalog.json")
    }

    /// 官方订阅账号元数据文件（`<home>/config/subscriptions.json`，0600，无 Token 明文）。
    #[must_use]
    pub fn subscriptions_file(&self) -> PathBuf {
        self.policy_dir.join("subscriptions.json")
    }

    /// Routing Groups 持久化文件（`<home>/config/routing-groups.json`，0600）。
    #[must_use]
    pub fn routing_groups_file(&self) -> PathBuf {
        self.policy_dir.join("routing-groups.json")
    }

    /// Intent Routing 持久化文件（`<home>/config/intent-routing.json`，0600）。
    #[must_use]
    pub fn intent_routing_file(&self) -> PathBuf {
        self.policy_dir.join("intent-routing.json")
    }

    /// Stage 06：Middleware 持久化文件（`<home>/config/middleware.json`，0600）。
    #[must_use]
    pub fn middleware_file(&self) -> PathBuf {
        self.policy_dir.join("middleware.json")
    }

    /// Stage 06：Gateway Hooks 持久化文件（`<home>/config/hooks.json`，0600）。
    #[must_use]
    pub fn hooks_file(&self) -> PathBuf {
        self.policy_dir.join("hooks.json")
    }

    /// Stage 07：Plugin Host 注册与生命周期状态持久化文件（`<home>/config/plugins.json`，0600）。
    #[must_use]
    pub fn plugins_file(&self) -> PathBuf {
        self.policy_dir.join("plugins.json")
    }

    /// Stage 07：外部 MCP Server 配置适配文件（`<home>/config/external-mcp.json`，0600，仅存元数据/环境变量键名）。
    #[must_use]
    pub fn external_mcp_file(&self) -> PathBuf {
        self.policy_dir.join("external-mcp.json")
    }

    /// 能力中心治理与策略持久化文件（`<home>/config/capabilities.json`，0600）。
    #[must_use]
    pub fn capabilities_file(&self) -> PathBuf {
        self.policy_dir.join("capabilities.json")
    }

    /// MCP Server 私有凭据与覆盖配置（`<home>/config/mcp-secrets.json`，0600，绝不进入快照或事件）。
    #[must_use]
    pub fn mcp_secrets_file(&self) -> PathBuf {
        self.policy_dir.join("mcp-secrets.json")
    }

    /// QioQio 自有本地 Skills 目录（`<home>/skills`）。
    #[must_use]
    pub fn skills_dir(&self) -> PathBuf {
        self.home.join("skills")
    }

    /// 能力上游数据源配置持久化文件（`<home>/config/capability-sources.json`，0600）。
    #[must_use]
    pub fn capability_sources_file(&self) -> PathBuf {
        self.policy_dir.join("capability-sources.json")
    }

    /// 能力版本检测缓存状态（`<home>/runtime/router/state/capability-updates.json`，0600）。
    #[must_use]
    pub fn capability_updates_state_file(&self) -> PathBuf {
        self.state_dir.join("capability-updates.json")
    }

    /// Control API Bearer token 文件（0600）。
    #[must_use]
    pub fn control_token_file(&self) -> PathBuf {
        self.state_dir.join("control-api-token")
    }

    /// 单实例 flock 文件。
    #[must_use]
    pub fn instance_lock_file(&self) -> PathBuf {
        self.state_dir.join("daemon.lock")
    }

    /// 运行状态文件（0600）。
    #[must_use]
    pub fn daemon_state_file(&self) -> PathBuf {
        self.state_dir.join("daemon-state.json")
    }

    /// 解析后的真实端口文件（0600；测试/工具发现用）。
    #[must_use]
    pub fn runtime_ports_file(&self) -> PathBuf {
        self.state_dir.join("runtime-ports.json")
    }

    /// Recovery journal（system proxy 事务的唯一持久化事实源；
    /// `GET /api/proxy/backup` 只读视图的数据来源）。
    #[must_use]
    pub fn recovery_journal_file(&self) -> PathBuf {
        self.state_dir.join("recovery.json")
    }

    /// 连接元数据事件 JSONL（0600）。
    #[must_use]
    pub fn events_log_file(&self) -> PathBuf {
        self.logs_dir.join("events.jsonl")
    }

    /// runtime/router 根目录。
    #[must_use]
    pub fn runtime_dir(&self) -> PathBuf {
        self.home.join("runtime").join("router")
    }

    /// 日志目录（`<runtime>/logs`）。
    #[must_use]
    pub fn logs_dir(&self) -> &Path {
        &self.logs_dir
    }

    /// 持久化请求日志与外置正文/媒体存储根目录（`<runtime>/store`）。
    #[must_use]
    pub fn store_dir(&self) -> PathBuf {
        self.runtime_dir().join("store")
    }

    /// 大文件流式溢写临时目录（`<runtime>/tmp`）。
    #[must_use]
    pub fn spool_dir(&self) -> PathBuf {
        self.runtime_dir().join("tmp")
    }

    /// CA 存储（`<state>/ca`，key 0600；绝不指向应用包）。
    #[must_use]
    pub fn ca_store(&self) -> qioqio_platform::CaStorePaths {
        qioqio_platform::CaStorePaths::under(&self.state_dir)
    }

    /// 创建目录布局（state/logs/policy/store/tmp 目录 0700）。
    ///
    /// # Errors
    /// mkdir/chmod 失败。
    pub fn ensure_layout(&self) -> Result<()> {
        use std::os::unix::fs::PermissionsExt;
        let store = self.store_dir();
        let meta = store.join("meta");
        let bodies = store.join("bodies");
        let chunks = store.join("chunks");
        let media = store.join("media");
        let spool = self.spool_dir();
        let bin_dir = self.runtime_bin_dir();
        for dir in [
            &self.state_dir,
            &self.logs_dir,
            &self.policy_dir,
            &store,
            &meta,
            &bodies,
            &chunks,
            &media,
            &spool,
            &bin_dir,
        ] {
            std::fs::create_dir_all(dir)?;
            std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
        }
        Ok(())
    }
}

/// 原子私有写：同目录 tempfile（0600）→ write → fsync → rename → 目录 fsync。
///
/// plan §5.1 的统一落盘 helper：config/settings/state/token 都走这里。
///
/// # Errors
/// 写入/落盘/改名失败。
pub fn write_private_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};

    let dir = path
        .parent()
        .ok_or_else(|| std::io::Error::other("path has no parent"))?;
    std::fs::create_dir_all(dir)?;
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| std::io::Error::other("path has no file name"))?
        .to_string();
    let tmp = dir.join(format!(".{file_name}.tmp-{}", std::process::id()));
    {
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&tmp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
    }
    std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600))?;
    std::fs::rename(&tmp, path)?;
    // 目录 fsync：rename 后让目录项也落盘。
    if let Ok(dir_file) = std::fs::File::open(dir) {
        let _ = dir_file.sync_all();
    }
    Ok(())
}

/// 读路径存在性 + 0600 校验结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileModeCheck {
    /// 文件存在且权限为 0600。
    Ok,
    /// 文件存在但权限过宽。
    TooOpen(u32),
    /// 文件不存在。
    Missing,
}

/// 检查文件权限模式（0600 审计；损坏文件返回 Missing 之外的模式）。
#[must_use]
pub fn file_mode(path: &Path) -> FileModeCheck {
    use std::os::unix::fs::PermissionsExt;
    match std::fs::metadata(path) {
        Ok(meta) => {
            let mode = meta.permissions().mode() & 0o777;
            if mode == 0o600 {
                FileModeCheck::Ok
            } else {
                FileModeCheck::TooOpen(mode)
            }
        }
        Err(_) => FileModeCheck::Missing,
    }
}

/// 确保已存在文件的权限收紧为 0600（迁移修复；不影响内容）。
///
/// # Errors
/// chmod 失败。
pub fn enforce_private_mode(path: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    if path.exists() {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    }
    Ok(())
}

/// 路径形状错误的便捷构造（`write_private_atomic` 内部已覆盖；导出供测试）。
///
/// # Errors
/// 恒返回 [`DaemonError::Other`]。
pub fn invalid_path_error(text: &str) -> DaemonError {
    DaemonError::Other(format!("invalid path: {text}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_home(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "qioqio-daemon-paths-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn layout_matches_tauri_reader_paths() {
        let home = temp_home("layout");
        let paths = Paths::under(&home);
        assert_eq!(
            paths.control_token_file(),
            home.join("runtime/router/state/control-api-token")
        );
        assert_eq!(paths.config_file(), home.join("config.json"));
        assert_eq!(paths.settings_file(), home.join("settings.json"));
        // CA 存储挂在 state 目录下，绝不指向应用包。
        assert_eq!(
            paths.ca_store().key_path(),
            home.join("runtime/router/state/ca/qioqio-ca.key")
        );
        std::fs::remove_dir_all(&home).unwrap();
    }

    #[test]
    fn atomic_private_write_is_0600_and_replaces() {
        let home = temp_home("atomic");
        let paths = Paths::under(&home);
        paths.ensure_layout().unwrap();
        let file = paths.control_token_file();
        write_private_atomic(&file, b"first").unwrap();
        assert_eq!(std::fs::read(&file).unwrap(), b"first");
        assert_eq!(file_mode(&file), FileModeCheck::Ok);
        write_private_atomic(&file, b"second").unwrap();
        assert_eq!(std::fs::read(&file).unwrap(), b"second");
        // 临时文件不残留。
        let leftovers: Vec<_> = std::fs::read_dir(file.parent().unwrap())
            .unwrap()
            .filter_map(std::result::Result::ok)
            .filter(|e| e.file_name().to_string_lossy().contains(".tmp-"))
            .collect();
        assert!(leftovers.is_empty(), "temp files must not leak");
        std::fs::remove_dir_all(&home).unwrap();
    }
}
