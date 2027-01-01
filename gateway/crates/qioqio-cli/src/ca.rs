//! `qioqio ca init` / `ca info` 本地路径（daemon 停止时可用；plan §5.9）。
//!
//! 生成 ≠ 信任：本模块只写 0600 材料，绝不触碰 Keychain / 系统信任链。
//! 与 daemon `ca.rs` 同一 [`qioqio_platform::ca::install_ca_material`] 落盘
//! 路径（key 0600 / cert 0644 / 目录 0700）。

use std::path::Path;

use qioqio_platform::ca::{CaStorePaths, install_ca_material};

use crate::error::CliError;

/// 确保 CA 材料存在（存在即复用，绝不重签）。
///
/// # Errors
/// 生成/落盘/权限审计失败 → [`CliError::Local`]。
pub fn ensure_ca(store: &CaStorePaths) -> Result<(), CliError> {
    if store.cert_path().exists() && store.key_path().exists() {
        return Ok(());
    }
    store
        .ensure_layout()
        .map_err(|err| CliError::Local(format!("create CA layout: {err}")))?;
    let key_pair = rcgen::KeyPair::generate()
        .map_err(|err| CliError::Local(format!("generate CA key: {err}")))?;
    let mut params = rcgen::CertificateParams::new(Vec::new())
        .map_err(|err| CliError::Local(format!("CA params: {err}")))?;
    params
        .distinguished_name
        .push(rcgen::DnType::CommonName, "QioQio Local CA");
    params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
    params.key_usages = vec![
        rcgen::KeyUsagePurpose::DigitalSignature,
        rcgen::KeyUsagePurpose::KeyCertSign,
        rcgen::KeyUsagePurpose::CrlSign,
    ];
    let cert = params
        .self_signed(&key_pair)
        .map_err(|err| CliError::Local(format!("self-sign CA: {err}")))?;
    install_ca_material(
        store,
        cert.pem().as_bytes(),
        key_pair.serialize_pem().as_bytes(),
    )
    .map_err(|err| CliError::Local(format!("install CA material: {err}")))?;
    Ok(())
}

/// CA 状态展示（路径 + 存在性）。
#[must_use]
pub fn describe(store: &CaStorePaths) -> String {
    format!(
        "ca cert: {}\nca key:  {}\nexists:  {}",
        store.cert_path().display(),
        store.key_path().display(),
        store.cert_path().exists() && store.key_path().exists()
    )
}

/// 确认 key 文件是 0600（供测试断言；生产路径由 install_ca_material 自检）。
#[must_use]
pub fn key_is_private(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path)
        .map(|meta| meta.permissions().mode() & 0o777 == 0o600)
        .unwrap_or(false)
}
