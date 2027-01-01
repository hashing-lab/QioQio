//! Keychain key 引用与密钥材料存储抽象。
//!
//! 行为基准：archive/python-legacy/router/providers.py 的
//! `MacOSKeychainStore`（providers.py:151-206）——密钥永不进 argv/stdout/
//! 日志/config；`security -w` 从 stdin 读 secret。真实 store 只在显式
//! 构造时使用；自动化测试注入 runner 或用 [`FakeKeychain`]。
//!
//! 与 qioqio-policy 的 `KeyStore`（只存 keyStored/keyUpdatedAt 元数据）
//! 互补：本 crate 是唯一持有密钥材料的抽象。

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::error::{PlatformError, Result};
use crate::scproxy::{CliRunner, RunOutput, StdRunner};

/// provider key 的默认 service 名（providers.py:160 一致）。
pub const PROVIDER_KEY_SERVICE: &str = "QioQio.ProviderKeys";

/// Keychain 条目引用（service + account 双键）。
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct KeyRef {
    pub service: String,
    pub account: String,
}

impl KeyRef {
    /// provider 密钥的标准引用。
    #[must_use]
    pub fn provider(provider_id: &str) -> Self {
        Self {
            service: PROVIDER_KEY_SERVICE.to_string(),
            account: provider_id.to_string(),
        }
    }
}

/// 密钥材料包装：Debug/Display 永不暴露内容。
///
/// 不实现 Serialize/Deserialize/AsRef<str>——杜绝意外序列化进日志或配置。
pub struct SecretString(String);

impl SecretString {
    #[must_use]
    pub fn new(secret: impl Into<String>) -> Self {
        Self(secret.into())
    }

    /// 显式取出（唯一读取口；调用方只允许传给 store/上游 TLS 栈）。
    #[must_use]
    pub fn expose_secret(&self) -> &str {
        &self.0
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.0.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl std::fmt::Debug for SecretString {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("SecretString([REDACTED])")
    }
}

/// Keychain 后端抽象。
pub trait KeychainBackend: Send + Sync {
    /// 保存/更新（幂等 upsert）。
    ///
    /// # Errors
    /// 底层 store 失败。
    fn save(&self, key_ref: &KeyRef, secret: &SecretString) -> Result<()>;

    /// 读取；不存在返回 `Ok(None)`。
    ///
    /// # Errors
    /// 底层 store 失败（非「不存在」）。
    fn load(&self, key_ref: &KeyRef) -> Result<Option<SecretString>>;

    /// 删除；返回是否真的删除了。
    ///
    /// # Errors
    /// 底层 store 失败。
    fn delete(&self, key_ref: &KeyRef) -> Result<bool>;

    /// 是否存在。
    ///
    /// # Errors
    /// 底层 store 失败。
    fn exists(&self, key_ref: &KeyRef) -> Result<bool>;

    /// 写入时间。真实 Keychain 不经 `security` CLI 暴露逐条时间戳
    /// （providers.py:201-206 同语义）→ 默认 `None`，绝不编造。
    ///
    /// # Errors
    /// 底层 store 失败。
    fn updated_at(&self, key_ref: &KeyRef) -> Result<Option<f64>> {
        let _ = key_ref;
        Ok(None)
    }
}

/// 测试/离线实现：内存表（`service+account -> (secret, stored_at)`）。
#[derive(Debug, Default)]
pub struct FakeKeychain {
    entries: Mutex<BTreeMap<KeyRef, (SecretString, f64)>>,
}

impl FakeKeychain {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }
}

impl KeychainBackend for FakeKeychain {
    fn save(&self, key_ref: &KeyRef, secret: &SecretString) -> Result<()> {
        if key_ref.account.is_empty() || secret.is_empty() {
            return Err(PlatformError::Keychain(
                "provider id and key are required".into(),
            ));
        }
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_secs_f64())
            .unwrap_or(0.0);
        self.entries.lock().expect("fake keychain lock").insert(
            key_ref.clone(),
            (SecretString::new(secret.expose_secret()), now),
        );
        Ok(())
    }

    fn load(&self, key_ref: &KeyRef) -> Result<Option<SecretString>> {
        Ok(self
            .entries
            .lock()
            .expect("fake keychain lock")
            .get(key_ref)
            .map(|(secret, _)| SecretString::new(secret.expose_secret())))
    }

    fn delete(&self, key_ref: &KeyRef) -> Result<bool> {
        Ok(self
            .entries
            .lock()
            .expect("fake keychain lock")
            .remove(key_ref)
            .is_some())
    }

    fn exists(&self, key_ref: &KeyRef) -> Result<bool> {
        Ok(self
            .entries
            .lock()
            .expect("fake keychain lock")
            .contains_key(key_ref))
    }

    fn updated_at(&self, key_ref: &KeyRef) -> Result<Option<f64>> {
        Ok(self
            .entries
            .lock()
            .expect("fake keychain lock")
            .get(key_ref)
            .map(|(_, stored_at)| *stored_at))
    }
}

/// macOS Keychain via `security` CLI（**显式构造**；写真实 Keychain 是
/// 用户授权操作，自动化测试不触碰——providers.py:151-158 语义）。
pub struct SecurityCliKeychain {
    runner: Box<dyn CliRunner>,
    security: PathBuf,
}

impl SecurityCliKeychain {
    /// 显式构造（真实 runner）。
    #[must_use]
    pub fn new() -> Self {
        Self {
            runner: Box::new(StdRunner),
            security: PathBuf::from("/usr/bin/security"),
        }
    }

    /// 注入 runner（测试断言 argv 形状 / stdin 路径）。
    #[must_use]
    pub fn with_runner(mut self, runner: Box<dyn CliRunner>) -> Self {
        self.runner = runner;
        self
    }

    /// 注入 security 路径。
    #[must_use]
    pub fn with_security(mut self, path: PathBuf) -> Self {
        self.security = path;
        self
    }

    fn argv(&self, parts: &[&str]) -> Vec<String> {
        let mut argv = vec![self.security.display().to_string()];
        argv.extend(parts.iter().map(|part| (*part).to_string()));
        argv
    }

    fn run(&self, parts: &[&str], stdin: Option<&str>) -> Result<RunOutput> {
        self.runner
            .run(&self.argv(parts), stdin, std::time::Duration::from_secs(10))
    }
}

impl Default for SecurityCliKeychain {
    fn default() -> Self {
        Self::new()
    }
}

impl KeychainBackend for SecurityCliKeychain {
    fn save(&self, key_ref: &KeyRef, secret: &SecretString) -> Result<()> {
        if key_ref.service.is_empty() || key_ref.account.is_empty() || secret.is_empty() {
            return Err(PlatformError::Keychain(
                "service, account, and secret are required".into(),
            ));
        }
        // `security add-generic-password -w` 无参数时会从 `/dev/tty` 提示交互输入并在
        // headless daemon 下无限阻塞；改用 `security -i`（stdin 脚本模式）+ `-X <hex>`：
        // 密钥既不进入进程 argv，也不触发 `/dev/tty` 阻塞，且能安全承载 JSON/引号/特殊字符。
        let service_q = validate_and_quote_security_arg("service", &key_ref.service)?;
        let account_q = validate_and_quote_security_arg("account", &key_ref.account)?;
        let hex_secret = encode_hex(secret.expose_secret().as_bytes());
        let cmd_line =
            format!("add-generic-password -U -s {service_q} -a {account_q} -X {hex_secret}\n");
        self.run(&["-i"], Some(&cmd_line))?;
        Ok(())
    }

    fn load(&self, key_ref: &KeyRef) -> Result<Option<SecretString>> {
        let output = match self.run(
            &[
                "find-generic-password",
                "-s",
                &key_ref.service,
                "-a",
                &key_ref.account,
                "-w",
            ],
            None,
        ) {
            Ok(output) => output,
            // 条目不存在（CLI 非零退出）→ 如实 None，不是错误。
            Err(PlatformError::Command { .. }) => return Ok(None),
            Err(err) => return Err(err),
        };
        let secret = output.stdout.trim_end_matches(['\r', '\n']);
        Ok(Some(SecretString::new(secret)))
    }

    fn delete(&self, key_ref: &KeyRef) -> Result<bool> {
        match self.run(
            &[
                "delete-generic-password",
                "-s",
                &key_ref.service,
                "-a",
                &key_ref.account,
            ],
            None,
        ) {
            Ok(_) => Ok(true),
            // item not found：视为已删除（幂等）。
            Err(PlatformError::Command { .. }) => Ok(false),
            Err(err) => Err(err),
        }
    }

    fn exists(&self, key_ref: &KeyRef) -> Result<bool> {
        match self.run(
            &[
                "find-generic-password",
                "-s",
                &key_ref.service,
                "-a",
                &key_ref.account,
            ],
            None,
        ) {
            Ok(_) => Ok(true),
            Err(PlatformError::Command { .. }) => Ok(false),
            Err(err) => Err(err),
        }
    }

    fn updated_at(&self, _key_ref: &KeyRef) -> Result<Option<f64>> {
        // security CLI 不暴露逐条时间戳；如实 None（providers.py:201-206）。
        Ok(None)
    }
}

fn validate_and_quote_security_arg(field: &str, value: &str) -> Result<String> {
    if value.is_empty() || value.chars().any(char::is_control) {
        return Err(PlatformError::Keychain(format!(
            "invalid {field}: empty or contains control characters"
        )));
    }
    let escaped = value.replace('\\', "\\\\").replace('"', "\\\"");
    Ok(format!("\"{escaped}\""))
}

fn encode_hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

/// 跨平台 0600 本地密钥保险库（Linux / Windows / 无 `/usr/bin/security` 环境）。
///
/// 使用原子临时文件 + `0o600` 属主只读权限写入 `<state>/keychain.vault.json`，
/// 避免在 Linux 上调用 macOS 专属的 `/usr/bin/security` 失败。
#[derive(Debug)]
pub struct FileVaultKeychain {
    path: PathBuf,
    lock: Mutex<()>,
}

#[derive(serde::Serialize, serde::Deserialize, Default)]
struct VaultDiskDoc {
    version: u32,
    entries: BTreeMap<String, VaultEntry>,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct VaultEntry {
    secret: String,
    updated_at: f64,
}

impl FileVaultKeychain {
    #[must_use]
    pub fn new(path: PathBuf) -> Self {
        Self {
            path,
            lock: Mutex::new(()),
        }
    }

    fn key_for(key_ref: &KeyRef) -> String {
        format!("{}::{}", key_ref.service, key_ref.account)
    }

    fn read_doc(&self) -> Result<VaultDiskDoc> {
        if !self.path.is_file() {
            return Ok(VaultDiskDoc {
                version: 1,
                entries: BTreeMap::new(),
            });
        }
        let raw = std::fs::read_to_string(&self.path)
            .map_err(|e| PlatformError::Keychain(format!("read vault failed: {e}")))?;
        serde_json::from_str::<VaultDiskDoc>(&raw)
            .map_err(|e| PlatformError::Keychain(format!("corrupted vault JSON: {e}")))
    }

    fn write_doc(&self, doc: &VaultDiskDoc) -> Result<()> {
        if let Some(parent) = self.path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| PlatformError::Keychain(format!("mkdir vault parent failed: {e}")))?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700));
            }
        }
        let payload = serde_json::to_vec(doc)
            .map_err(|e| PlatformError::Keychain(format!("serialize vault failed: {e}")))?;
        let tmp = self.path.with_extension(format!(
            "tmp.{}.{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos())
        ));
        {
            use std::io::Write;
            let mut opts = std::fs::OpenOptions::new();
            opts.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                opts.mode(0o600);
            }
            let mut f = opts
                .open(&tmp)
                .map_err(|e| PlatformError::Keychain(format!("open vault temp failed: {e}")))?;
            if let Err(e) = f.write_all(&payload).and_then(|()| f.sync_all()) {
                let _ = std::fs::remove_file(&tmp);
                return Err(PlatformError::Keychain(format!(
                    "write vault temp failed: {e}"
                )));
            }
        }
        if let Err(e) = std::fs::rename(&tmp, &self.path) {
            let _ = std::fs::remove_file(&tmp);
            return Err(PlatformError::Keychain(format!(
                "atomic rename vault failed: {e}"
            )));
        }
        Ok(())
    }
}

impl KeychainBackend for FileVaultKeychain {
    fn save(&self, key_ref: &KeyRef, secret: &SecretString) -> Result<()> {
        if key_ref.service.is_empty() || key_ref.account.is_empty() || secret.is_empty() {
            return Err(PlatformError::Keychain(
                "service, account, and secret are required".into(),
            ));
        }
        let _guard = self.lock.lock().expect("file vault lock");
        let mut doc = self.read_doc()?;
        doc.version = 1;
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs_f64())
            .unwrap_or(0.0);
        doc.entries.insert(
            Self::key_for(key_ref),
            VaultEntry {
                secret: secret.expose_secret().to_string(),
                updated_at: now,
            },
        );
        self.write_doc(&doc)
    }

    fn load(&self, key_ref: &KeyRef) -> Result<Option<SecretString>> {
        let _guard = self.lock.lock().expect("file vault lock");
        let doc = self.read_doc()?;
        Ok(doc
            .entries
            .get(&Self::key_for(key_ref))
            .map(|e| SecretString::new(&e.secret)))
    }

    fn delete(&self, key_ref: &KeyRef) -> Result<bool> {
        let _guard = self.lock.lock().expect("file vault lock");
        let mut doc = self.read_doc()?;
        let removed = doc.entries.remove(&Self::key_for(key_ref)).is_some();
        if removed {
            self.write_doc(&doc)?;
        }
        Ok(removed)
    }

    fn exists(&self, key_ref: &KeyRef) -> Result<bool> {
        let _guard = self.lock.lock().expect("file vault lock");
        let doc = self.read_doc()?;
        Ok(doc.entries.contains_key(&Self::key_for(key_ref)))
    }

    fn updated_at(&self, key_ref: &KeyRef) -> Result<Option<f64>> {
        let _guard = self.lock.lock().expect("file vault lock");
        let doc = self.read_doc()?;
        Ok(doc.entries.get(&Self::key_for(key_ref)).map(|e| e.updated_at))
    }
}

/// 选择当前操作系统的默认生产 Keychain 后端：
/// - macOS（存在 `/usr/bin/security`）：系统 Keychain（`SecurityCliKeychain`）；
/// - Linux / Windows / 无 `security` CLI 环境：0600 原子本地密钥保险库（`FileVaultKeychain`）。
#[must_use]
pub fn default_platform_keychain(vault_path: PathBuf) -> Arc<dyn KeychainBackend> {
    #[cfg(target_os = "macos")]
    {
        if std::path::Path::new("/usr/bin/security").is_file() {
            return Arc::new(SecurityCliKeychain::new());
        }
    }
    Arc::new(FileVaultKeychain::new(vault_path))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex as StdMutex};

    #[derive(Default)]
    struct RecordingRunner {
        calls: StdMutex<Vec<(Vec<String>, Option<String>)>>,
    }

    impl CliRunner for RecordingRunner {
        fn run(
            &self,
            argv: &[String],
            stdin: Option<&str>,
            _timeout: std::time::Duration,
        ) -> Result<RunOutput> {
            self.calls
                .lock()
                .expect("recording lock")
                .push((argv.to_vec(), stdin.map(ToString::to_string)));
            Ok(RunOutput {
                code: 0,
                stdout: String::new(),
                stderr: String::new(),
            })
        }
    }

    // 让 Box<dyn CliRunner> 与测试句柄共享同一 runner。
    impl CliRunner for Arc<RecordingRunner> {
        fn run(
            &self,
            argv: &[String],
            stdin: Option<&str>,
            timeout: std::time::Duration,
        ) -> Result<RunOutput> {
            (**self).run(argv, stdin, timeout)
        }
    }

    #[test]
    fn secret_string_never_leaks_through_debug() {
        let secret = SecretString::new("sk-super-secret-value");
        let debug = format!("{secret:?}");
        assert_eq!(debug, "SecretString([REDACTED])");
        assert!(!debug.contains("sk-super-secret-value"));
        assert!(!secret.is_empty());
        // Display 与 Serialize 都未实现（编译期保证）：密钥材料没有
        // 意外进入日志/配置的表达通道。
    }

    #[test]
    fn fake_keychain_roundtrip() {
        let store = FakeKeychain::new();
        let key_ref = KeyRef::provider("anthropic");
        assert!(!store.exists(&key_ref).unwrap());
        store
            .save(&key_ref, &SecretString::new("sk-ant-1"))
            .unwrap();
        assert!(store.exists(&key_ref).unwrap());
        let loaded = store.load(&key_ref).unwrap().unwrap();
        assert_eq!(loaded.expose_secret(), "sk-ant-1");
        assert!(store.updated_at(&key_ref).unwrap().is_some());
        assert!(store.delete(&key_ref).unwrap());
        assert!(!store.delete(&key_ref).unwrap());
        assert!(store.load(&key_ref).unwrap().is_none());
    }

    #[test]
    fn fake_keychain_rejects_empty() {
        let store = FakeKeychain::new();
        let key_ref = KeyRef::provider("");
        assert!(store.save(&key_ref, &SecretString::new("x")).is_err());
        let key_ref = KeyRef::provider("p");
        assert!(store.save(&key_ref, &SecretString::new("")).is_err());
    }

    #[test]
    fn security_cli_secret_never_in_argv() {
        let runner = Arc::new(RecordingRunner::default());
        let store = SecurityCliKeychain::new().with_runner(Box::new(runner.clone()));
        let key_ref = KeyRef::provider("openai");
        store
            .save(&key_ref, &SecretString::new("sk-openai-secret"))
            .unwrap();
        let calls = runner.calls.lock().expect("recording lock").clone();
        let (argv, stdin) = &calls[0];
        assert!(
            !argv.join(" ").contains("sk-openai-secret"),
            "secret leaked into argv: {argv:?}"
        );
        assert_eq!(
            argv,
            &vec!["/usr/bin/security".to_string(), "-i".to_string()]
        );
        let stdin_cmd = stdin
            .as_deref()
            .expect("command line must go through stdin");
        assert!(stdin_cmd.contains("add-generic-password"));
        assert!(stdin_cmd.contains("-U"));
        assert!(stdin_cmd.contains("QioQio.ProviderKeys"));
        assert!(stdin_cmd.contains("-X"));
        assert!(stdin_cmd.contains(&encode_hex(b"sk-openai-secret")));
        assert!(!stdin_cmd.contains("sk-openai-secret"));
    }

    #[test]
    fn security_cli_rejects_control_char_injection_in_key_ref() {
        let runner = Arc::new(RecordingRunner::default());
        let store = SecurityCliKeychain::new().with_runner(Box::new(runner.clone()));
        let bad_ref = KeyRef {
            service: "QioQio.ProviderKeys\nadd-generic-password".to_string(),
            account: "openai".to_string(),
        };
        assert!(store.save(&bad_ref, &SecretString::new("sec")).is_err());
        assert!(runner.calls.lock().unwrap().is_empty());
    }

    #[test]
    fn security_cli_load_not_found_returns_none_not_error() {
        struct NotFoundRunner;
        impl CliRunner for NotFoundRunner {
            fn run(
                &self,
                _argv: &[String],
                _stdin: Option<&str>,
                _timeout: std::time::Duration,
            ) -> Result<RunOutput> {
                Err(PlatformError::Command {
                    argv0: "security".into(),
                    detail: "The specified item could not be found".into(),
                })
            }
        }
        let store = SecurityCliKeychain::new().with_runner(Box::new(NotFoundRunner));
        let key_ref = KeyRef::provider("missing");
        assert!(store.load(&key_ref).unwrap().is_none());
        assert!(!store.exists(&key_ref).unwrap());
        assert!(!store.delete(&key_ref).unwrap());
        assert!(store.updated_at(&key_ref).unwrap().is_none());
    }

    #[test]
    fn security_cli_command_shapes() {
        let runner = Arc::new(RecordingRunner::default());
        let store = SecurityCliKeychain::new().with_runner(Box::new(runner.clone()));
        let key_ref = KeyRef::provider("openai");
        let _ = store.exists(&key_ref).unwrap();
        let _ = store.load(&key_ref);
        let _ = store.delete(&key_ref).unwrap();
        let verbs: Vec<String> = runner
            .calls
            .lock()
            .expect("recording lock")
            .iter()
            .map(|(argv, _)| argv[1].clone())
            .collect();
        assert_eq!(
            verbs,
            vec![
                "find-generic-password",
                "find-generic-password",
                "delete-generic-password",
            ]
        );
        // 查询/删除类命令不带 stdin。
        assert!(
            runner
                .calls
                .lock()
                .expect("recording lock")
                .iter()
                .all(|(_, stdin)| stdin.is_none())
        );
    }

    #[test]
    #[ignore = "probes macOS login Keychain under temporary service QioQio.Stage11Probe.<pid>"]
    fn manual_isolated_keychain_crud_probe() {
        struct ProbeCleanup<'a>(&'a SecurityCliKeychain, KeyRef);
        impl Drop for ProbeCleanup<'_> {
            fn drop(&mut self) {
                let _ = self.0.delete(&self.1);
            }
        }

        let store = SecurityCliKeychain::new();
        let service = format!("QioQio.Stage11Probe.{}", std::process::id());
        let api_ref = KeyRef {
            service: service.clone(),
            account: "probe-account".to_string(),
        };
        let json_ref = KeyRef {
            service,
            account: "probe-json-account".to_string(),
        };
        let _cleanup_api = ProbeCleanup(&store, api_ref.clone());
        let _cleanup_json = ProbeCleanup(&store, json_ref.clone());

        match store.save(&api_ref, &SecretString::new("s11-probe-secret")) {
            Ok(()) => {
                assert!(store.exists(&api_ref).expect("exists after save"));
                let loaded = store
                    .load(&api_ref)
                    .expect("load after save")
                    .expect("secret present");
                assert_eq!(loaded.expose_secret(), "s11-probe-secret");
                assert!(store.delete(&api_ref).expect("delete after load"));
                assert!(!store.exists(&api_ref).expect("absent after delete"));

                let json_secret = r#"{"access_token":"tok_123","refresh_token":"ref_456"}"#;
                store
                    .save(&json_ref, &SecretString::new(json_secret))
                    .expect("save json payload");
                assert!(store.exists(&json_ref).expect("json exists after save"));
                let loaded_json = store
                    .load(&json_ref)
                    .expect("load json")
                    .expect("json present");
                assert_eq!(loaded_json.expose_secret(), json_secret);
                assert!(store.delete(&json_ref).expect("delete json"));
                assert!(!store.exists(&json_ref).expect("json absent"));

                println!(
                    "STAGE11_KEYCHAIN_PROBE status=ok service={}",
                    api_ref.service
                );
            }
            Err(err) => {
                println!(
                    "STAGE11_KEYCHAIN_PROBE status=denied service={} error={err}",
                    api_ref.service
                );
            }
        }
    }

    #[test]
    fn file_vault_keychain_roundtrips_with_0600_permissions() {
        let dir = std::env::temp_dir().join(format!(
            "qioqio-vault-test-{}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let path = dir.join("keychain.vault.json");
        let vault = FileVaultKeychain::new(path.clone());
        let key_ref = KeyRef::provider("deepseek");

        assert!(!vault.exists(&key_ref).unwrap());
        vault
            .save(&key_ref, &SecretString::new("sk-vault-secret-123"))
            .unwrap();
        assert!(vault.exists(&key_ref).unwrap());
        assert_eq!(
            vault.load(&key_ref).unwrap().unwrap().expose_secret(),
            "sk-vault-secret-123"
        );
        assert!(vault.updated_at(&key_ref).unwrap().is_some());

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "vault file must be owner-only 0600");
        }

        // Reload from disk in a fresh FileVaultKeychain instance
        let reloaded = FileVaultKeychain::new(path.clone());
        assert_eq!(
            reloaded.load(&key_ref).unwrap().unwrap().expose_secret(),
            "sk-vault-secret-123"
        );
        assert!(reloaded.delete(&key_ref).unwrap());
        assert!(!reloaded.exists(&key_ref).unwrap());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
