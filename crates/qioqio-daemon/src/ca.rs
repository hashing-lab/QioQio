//! CA 生命周期：ensure（缺失则本地生成，0600，不自动信任）。
//!
//! plan §5.6：生成 ≠ 信任——只有显式 `ca trust`（Keychain 写入）才进系统
//! 信任链；本模块只负责材料落盘（`platform::ca::install_ca_material`，
//! key 0600 / cert 0644 / 目录 0700）与读取加载。

use qioqio_gateway::tls::LeafCertAuthority;
use qioqio_platform::ca::{CaStorePaths, install_ca_material};

use crate::error::{DaemonError, Result};

/// 确保 CA 材料存在并加载为 leaf 签发器（存在即复用，绝不重签）。
///
/// # Errors
/// 生成/落盘/权限审计/PEM 解析失败。
pub fn ensure_ca(store: &CaStorePaths) -> Result<LeafCertAuthority> {
    if store.cert_path().exists() && store.key_path().exists() {
        return Ok(LeafCertAuthority::from_platform_store(store)?);
    }
    store.ensure_layout()?;
    let key_pair = rcgen::KeyPair::generate()
        .map_err(|err| DaemonError::Other(format!("generate CA key: {err}")))?;
    let mut params = rcgen::CertificateParams::new(vec!["QioQio Local CA".to_string()])
        .map_err(|err| DaemonError::Other(format!("CA params: {err}")))?;
    params
        .distinguished_name
        .push(rcgen::DnType::CommonName, "QioQio Local CA");
    let cert = params
        .self_signed(&key_pair)
        .map_err(|err| DaemonError::Other(format!("self-sign CA: {err}")))?;
    let cert_pem = cert.pem();
    let key_pem = key_pair.serialize_pem();
    let audit = install_ca_material(store, cert_pem.as_bytes(), key_pem.as_bytes())?;
    debug_assert!(audit.is_clean(), "install_ca_material 已自检");
    Ok(LeafCertAuthority::from_platform_store(store)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::paths::{FileModeCheck, Paths};

    #[test]
    fn generates_once_and_reuses() {
        let home = std::env::temp_dir().join(format!(
            "qioqio-daemon-ca-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
        ));
        std::fs::create_dir_all(&home).unwrap();
        let paths = Paths::under(&home);
        paths.ensure_layout().unwrap();
        let store = paths.ca_store();
        let first = ensure_ca(&store).unwrap();
        let cert_a = first.ca_cert_der().clone();
        // 第二次调用复用（同一证书材料）。
        let second = ensure_ca(&store).unwrap();
        assert_eq!(second.ca_cert_der(), &cert_a);
        // key 0600。
        assert_eq!(
            crate::paths::file_mode(&store.key_path()),
            FileModeCheck::Ok
        );
        std::fs::remove_dir_all(&home).unwrap();
    }
}
