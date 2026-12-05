//! CA 私钥存储路径与 CA trust 检测抽象。
//!
//! 约束（任务书 §4）：
//! - 私钥文件 0600、目录 0700；
//! - 不进日志（路径之外不落任何证书内容）、不进应用包（基础目录由调用方
//!   传入 runtime/state 目录，本 crate 绝不自行推导 bundle 路径）；
//! - CA trust 检测走 [`CaTrustProbe`] 抽象；自动化测试只用 fake，
//!   绝不触碰真实证书信任。
//!
//! 真实探测实现只做只读 presence 检测（`security find-certificate`），
//! 信任判定（SecTrust 评估）由 daemon 接线后显式提供——未实现前如实
//! 返回 `Unknown`，绝不伪造「已信任」。

use std::fs::{self, File, OpenOptions};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use crate::error::{PlatformError, Result};
use crate::scproxy::{CliRunner, StdRunner};

/// CA 私钥要求的文件模式。
pub const CA_KEY_MODE: u32 = 0o600;
/// CA 目录要求的模式。
pub const CA_DIR_MODE: u32 = 0o700;

/// CA 存储布局：`<base>/ca/{cert,key}`。
///
/// `base` 由 daemon/CLI 传入 runtime state 目录；本 crate 不推导、不缓存
/// 应用包路径（「不进应用包」由这一层结构保证）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CaStorePaths {
    base: PathBuf,
}

impl CaStorePaths {
    /// 以 state 目录为基（例如 `<runtime>/state`）。
    #[must_use]
    pub fn under(base: impl Into<PathBuf>) -> Self {
        Self { base: base.into() }
    }

    /// CA 目录。
    #[must_use]
    pub fn dir(&self) -> PathBuf {
        self.base.join("ca")
    }

    /// CA 证书路径。
    #[must_use]
    pub fn cert_path(&self) -> PathBuf {
        self.dir().join("qioqio-ca.crt")
    }

    /// CA 私钥路径（必须 0600）。
    #[must_use]
    pub fn key_path(&self) -> PathBuf {
        self.dir().join("qioqio-ca.key")
    }

    /// 创建目录（0700）。
    ///
    /// # Errors
    /// mkdir/设权限失败。
    pub fn ensure_layout(&self) -> Result<()> {
        fs::create_dir_all(self.dir())?;
        fs::set_permissions(self.dir(), fs::Permissions::from_mode(CA_DIR_MODE))?;
        Ok(())
    }

    /// 私钥文件当前模式是否为 0600。
    ///
    /// # Errors
    /// 元数据读取失败；文件不存在返回 `Ok(false)`（调用方决定是否生成）。
    pub fn key_mode_is_private(&self) -> Result<bool> {
        match fs::metadata(self.key_path()) {
            Ok(metadata) => Ok(metadata.permissions().mode() & 0o777 == CA_KEY_MODE),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(err) => Err(PlatformError::Io(err)),
        }
    }

    /// 强制私钥文件 0600（生成/迁移后的规范步骤）。
    ///
    /// # Errors
    /// 文件不存在或 chmod 失败。
    pub fn enforce_key_mode(&self) -> Result<()> {
        let path = self.key_path();
        let file = OpenOptions::new()
            .write(true)
            .create(false)
            .truncate(false)
            .mode(CA_KEY_MODE)
            .open(&path)?;
        drop(file);
        fs::set_permissions(&path, fs::Permissions::from_mode(CA_KEY_MODE))?;
        Ok(())
    }

    /// 以 0600 新建/覆写私钥（供 `ca init` 显式调用；绝不自动生成）。
    ///
    /// # Errors
    /// 目录创建或写盘失败。
    pub fn write_private_key(&self, pem: &[u8]) -> Result<()> {
        self.ensure_layout()?;
        let path = self.key_path();
        let mut file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(CA_KEY_MODE)
            .open(&path)?;
        std::io::Write::write_all(&mut file, pem)?;
        file.sync_all()?;
        drop(file);
        fs::set_permissions(&path, fs::Permissions::from_mode(CA_KEY_MODE))?;
        Ok(())
    }

    /// 以 0644 写证书（公钥材料；私钥绝不经此路径）。
    ///
    /// # Errors
    /// 目录创建或写盘失败。
    pub fn write_cert(&self, pem: &[u8]) -> Result<()> {
        self.ensure_layout()?;
        let path = self.cert_path();
        let mut file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o644)
            .open(&path)?;
        std::io::Write::write_all(&mut file, pem)?;
        file.sync_all()?;
        drop(file);
        Ok(())
    }

    /// 布局自检（doctor 用）：目录 0700 且私钥 0600（缺文件不算失败）。
    ///
    /// # Errors
    /// 元数据读取失败。
    pub fn audit(&self) -> Result<CaStoreAudit> {
        let dir_mode = fs::metadata(self.dir())
            .map(|metadata| metadata.permissions().mode() & 0o777)
            .map_err(PlatformError::Io)?;
        let key_exists = self.key_path().exists();
        let key_mode = if key_exists {
            fs::metadata(self.key_path())
                .map(|metadata| metadata.permissions().mode() & 0o777)
                .map_err(PlatformError::Io)?
        } else {
            0
        };
        Ok(CaStoreAudit {
            dir_mode,
            key_exists,
            key_mode,
        })
    }
}

/// 布局自检结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CaStoreAudit {
    pub dir_mode: u32,
    pub key_exists: bool,
    pub key_mode: u32,
}

impl CaStoreAudit {
    /// 是否合规（目录 0700，私钥存在则必须 0600）。
    #[must_use]
    pub fn is_clean(&self) -> bool {
        self.dir_mode == CA_DIR_MODE && (!self.key_exists || self.key_mode == CA_KEY_MODE)
    }
}

/// CA 身份（label 用于 Keychain 查询；cert_path 用于 SecTrust/verify）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CaIdentity {
    /// 证书 Common Name / Keychain label（如 `QioQio Local CA`）。
    pub label: String,
    /// 证书 PEM 路径（[`CaStorePaths::cert_path`]）。
    pub cert_path: PathBuf,
}

/// CA 信任状态。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TrustState {
    Trusted,
    NotTrusted,
    /// 无法确定（探测受限/未接线）——如实呈现，绝不猜测。
    Unknown(String),
}

/// CA trust 探测抽象（测试 fake；真实探测显式构造）。
pub trait CaTrustProbe: Send + Sync {
    /// 信任判定。
    ///
    /// # Errors
    /// 探测通道本身失败（与「未信任」区分开）。
    fn trust_state(&self, ca: &CaIdentity) -> Result<TrustState>;

    /// 证书是否存在于目标 keychain（presence ≠ trust）。
    ///
    /// # Errors
    /// 探测通道本身失败。
    fn cert_present(&self, ca: &CaIdentity) -> Result<bool>;
}

/// 测试 fake：直接配置期望状态。
#[derive(Debug, Default, Clone)]
pub struct FakeCaTrustProbe {
    pub state: Option<TrustState>,
    pub present: bool,
}

impl CaTrustProbe for FakeCaTrustProbe {
    fn trust_state(&self, _ca: &CaIdentity) -> Result<TrustState> {
        Ok(self.state.clone().unwrap_or(TrustState::NotTrusted))
    }

    fn cert_present(&self, _ca: &CaIdentity) -> Result<bool> {
        Ok(self.present)
    }
}

/// 真实探测（**显式构造**）：只读 presence 检测；
/// 信任判定需要 SecTrust（security-framework，daemon 接线），未实现前
/// 如实返回 `Unknown`。
pub struct SecurityCliCaProbe {
    runner: Box<dyn CliRunner>,
    keychain: Option<PathBuf>,
}

impl SecurityCliCaProbe {
    /// 显式构造。
    #[must_use]
    pub fn new() -> Self {
        Self {
            runner: Box::new(StdRunner),
            keychain: None,
        }
    }

    /// 注入 runner（测试断言 argv 形状）。
    #[must_use]
    pub fn with_runner(mut self, runner: Box<dyn CliRunner>) -> Self {
        self.runner = runner;
        self
    }

    /// 指定 keychain 路径（缺省为用户默认 search list）。
    #[must_use]
    pub fn with_keychain(mut self, path: PathBuf) -> Self {
        self.keychain = Some(path);
        self
    }
}

impl Default for SecurityCliCaProbe {
    fn default() -> Self {
        Self::new()
    }
}

impl CaTrustProbe for SecurityCliCaProbe {
    fn trust_state(&self, _ca: &CaIdentity) -> Result<TrustState> {
        // 只读 presence 无法证明 trust policy；SecTrust 接线前如实 Unknown。
        Ok(TrustState::Unknown(
            "trust policy evaluation (SecTrust) not wired in platform layer; \
             use presence + explicit trust action"
                .into(),
        ))
    }

    fn cert_present(&self, ca: &CaIdentity) -> Result<bool> {
        let mut argv = vec![
            "/usr/bin/security".to_string(),
            "find-certificate".to_string(),
            "-c".to_string(),
            ca.label.clone(),
        ];
        if let Some(keychain) = &self.keychain {
            argv.push(keychain.display().to_string());
        }
        match self
            .runner
            .run(&argv, None, std::time::Duration::from_secs(10))
        {
            Ok(_) => Ok(true),
            Err(PlatformError::Command { .. }) => Ok(false),
            Err(err) => Err(err),
        }
    }
}

/// `ca init` 的落盘路径决策器：给定 CA 生成器输出（PEM），写私钥（0600）
/// 与证书（0644），并返回审计结果。绝不把私钥内容写进日志。
///
/// # Errors
/// 落盘失败或写后自检发现权限不对。
pub fn install_ca_material(
    store: &CaStorePaths,
    cert_pem: &[u8],
    key_pem: &[u8],
) -> Result<CaStoreAudit> {
    store.write_cert(cert_pem)?;
    store.write_private_key(key_pem)?;
    let audit = store.audit()?;
    if !audit.is_clean() {
        return Err(PlatformError::CaKeyPermissions(
            store.key_path().display().to_string(),
        ));
    }
    Ok(audit)
}

/// 防御性检查：文件以 0600 打开后的实际模式（生成即私密，避免依赖 umask）。
pub fn ensure_file_mode(path: &Path, mode: u32) -> Result<()> {
    let file = File::open(path)?;
    drop(file);
    fs::set_permissions(path, fs::Permissions::from_mode(mode))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "qioqio-platform-ca-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos(),
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn layout_paths_live_under_base_not_bundle() {
        let base = temp_dir("paths");
        let store = CaStorePaths::under(&base);
        assert!(store.cert_path().starts_with(&base));
        assert!(store.key_path().starts_with(&base));
        assert_eq!(store.dir(), base.join("ca"));
        // 不含 bundle 特征路径。
        let rendered = store.key_path().display().to_string();
        assert!(
            !rendered.contains(".app/"),
            "CA key must not live in app bundle"
        );
        let _ = fs::remove_dir_all(base);
    }

    #[test]
    fn private_key_is_0600_and_dir_0700() {
        let base = temp_dir("modes");
        let store = CaStorePaths::under(&base);
        let audit = install_ca_material(
            &store,
            b"-----BEGIN CERTIFICATE-----\nTEST\n-----END CERTIFICATE-----\n",
            b"-----BEGIN PRIVATE KEY-----\nTEST\n-----END PRIVATE KEY-----\n",
        )
        .unwrap();
        assert!(audit.is_clean(), "audit must be clean: {audit:?}");
        assert_eq!(audit.key_mode, 0o600);
        assert_eq!(audit.dir_mode, 0o700);
        assert!(store.key_mode_is_private().unwrap());
        // 故意放宽权限 → enforce 修复。
        fs::set_permissions(store.key_path(), fs::Permissions::from_mode(0o644)).unwrap();
        assert!(!store.key_mode_is_private().unwrap());
        store.enforce_key_mode().unwrap();
        assert!(store.key_mode_is_private().unwrap());
        let _ = fs::remove_dir_all(base);
    }

    #[test]
    fn audit_missing_key_is_not_failure() {
        let base = temp_dir("missing");
        let store = CaStorePaths::under(&base);
        store.ensure_layout().unwrap();
        let audit = store.audit().unwrap();
        assert!(!audit.key_exists);
        assert!(audit.is_clean(), "missing key is not a dirty layout");
        let _ = fs::remove_dir_all(base);
    }

    #[test]
    fn fake_probe_reports_configured_state() {
        let probe = FakeCaTrustProbe {
            state: Some(TrustState::Trusted),
            present: true,
        };
        let ca = CaIdentity {
            label: "QioQio Local CA".into(),
            cert_path: PathBuf::from("/tmp/ca.crt"),
        };
        assert_eq!(probe.trust_state(&ca).unwrap(), TrustState::Trusted);
        assert!(probe.cert_present(&ca).unwrap());
        let untrusted = FakeCaTrustProbe::default();
        assert_eq!(untrusted.trust_state(&ca).unwrap(), TrustState::NotTrusted);
    }

    #[test]
    fn security_probe_presence_only_and_honest_unknown() {
        // presence 检测通过注入 runner 验证 argv 形状；trust_state 如实 Unknown。
        struct Runner;
        impl CliRunner for Runner {
            fn run(
                &self,
                argv: &[String],
                _stdin: Option<&str>,
                _timeout: std::time::Duration,
            ) -> Result<crate::scproxy::RunOutput> {
                assert_eq!(argv[0], "/usr/bin/security");
                assert_eq!(argv[1], "find-certificate");
                assert_eq!(argv[2], "-c");
                assert_eq!(argv[3], "QioQio Local CA");
                Ok(crate::scproxy::RunOutput::default())
            }
        }
        let probe = SecurityCliCaProbe::new().with_runner(Box::new(Runner));
        let ca = CaIdentity {
            label: "QioQio Local CA".into(),
            cert_path: PathBuf::from("/tmp/ca.crt"),
        };
        assert!(probe.cert_present(&ca).unwrap());
        let state = probe.trust_state(&ca).unwrap();
        assert!(
            matches!(state, TrustState::Unknown(_)),
            "presence must not fake trust: {state:?}"
        );
    }

    #[test]
    #[ignore = "runs read-only macOS /usr/bin/security find-certificate probe"]
    fn manual_isolated_ca_probe() {
        let probe = SecurityCliCaProbe::new();
        let fresh_untrusted = CaIdentity {
            label: format!("QioQio.Stage11ProbeCA.{}", std::process::id()),
            cert_path: PathBuf::from("/tmp/nonexistent-ca.crt"),
        };
        let fresh_present = probe.cert_present(&fresh_untrusted).expect("cert_present");
        let fresh_trust = probe.trust_state(&fresh_untrusted).expect("trust_state");
        assert!(!fresh_present, "uninstalled probe CA must report absent");
        assert!(matches!(fresh_trust, TrustState::Unknown(_)));

        let default_ca = CaIdentity {
            label: "QioQio Local CA".to_string(),
            cert_path: PathBuf::from("/tmp/qioqio-ca.crt"),
        };
        let default_present = probe.cert_present(&default_ca);
        println!(
            "STAGE11_CA_PROBE fresh_present={fresh_present} fresh_trust={fresh_trust:?} host_default_ca_present={default_present:?}"
        );
    }
}
