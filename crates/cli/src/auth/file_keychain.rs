//! Env-gated file-backed [`KeychainBackend`] for the Harness CLI
//! (task C3; docs/v0.8/CONTRACTS.md §2 D12).
//!
//! Purpose: platforms without an OS keychain backend (Linux/Windows today —
//! `GatewayAuthority` attaches no backend there) cannot execute
//! `auth migrate-gateway --apply` at all. Setting `QIOQIO_KEYCHAIN_FILE=<path>`
//! opts into a local file-backed keychain (0600, atomic writes) so the
//! migration path is exercisable end-to-end — mirroring the gateway daemon's
//! test-only `--insecure-test-keychain` gate. It is an explicit opt-in:
//!
//! - the env var is unset in normal operation (macOS keeps using the real OS
//!   keychain; other platforms keep reporting `has_key: false` honestly);
//! - the backing file is plaintext JSON and is therefore **insecure by
//!   design** — only point it at a private path inside a dedicated
//!   `QIOQIO_HOME` (tests use a temp dir); never at a git worktree;
//! - secret material never appears in errors, `Debug`, logs, or CLI output —
//!   failures carry only io/serde error classes and the file path.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use qioqio_platform::keychain::{KeyRef, KeychainBackend, SecretString};
use serde::{Deserialize, Serialize};

use super::migrate_gateway::write_private_file_atomic;

/// Env var enabling the file-backed keychain override.
pub const KEYCHAIN_FILE_ENV: &str = "QIOQIO_KEYCHAIN_FILE";

/// Returns the `QIOQIO_KEYCHAIN_FILE` override path when set to a non-blank
/// value.
pub fn file_keychain_override_path() -> Option<PathBuf> {
    std::env::var_os(KEYCHAIN_FILE_ENV)
        .filter(|raw| raw.to_str().is_none_or(|s| !s.trim().is_empty()))
        .map(PathBuf::from)
}

/// File-backed keychain: `service -> account -> {secret, updated_at}`.
///
/// Every operation re-reads the document (small file, latest-writer-wins) and
/// mutations rewrite it atomically with 0600 permissions.
#[derive(Debug)]
pub struct FileKeychain {
    path: PathBuf,
}

impl FileKeychain {
    #[must_use]
    pub fn new(path: PathBuf) -> Self {
        Self { path }
    }

    /// Backing file path (diagnostics only; never its content).
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    fn load_doc(&self) -> qioqio_platform::Result<FileKeychainDoc> {
        if !self.path.is_file() {
            return Ok(FileKeychainDoc::default());
        }
        let raw = std::fs::read_to_string(&self.path).map_err(|err| {
            qioqio_platform::PlatformError::Keychain(format!(
                "read '{}' failed: {err}",
                self.path.display()
            ))
        })?;
        serde_json::from_str(&raw).map_err(|err| {
            qioqio_platform::PlatformError::Keychain(format!(
                "parse '{}' failed: {err}",
                self.path.display()
            ))
        })
    }

    fn save_doc(&self, doc: &FileKeychainDoc) -> qioqio_platform::Result<()> {
        let bytes = serde_json::to_vec_pretty(doc).map_err(|err| {
            qioqio_platform::PlatformError::Keychain(format!(
                "serialize keychain document failed: {err}"
            ))
        })?;
        write_private_file_atomic(&self.path, &bytes).map_err(|err| {
            qioqio_platform::PlatformError::Keychain(format!("write keychain file: {err}"))
        })
    }
}

#[derive(Default, Serialize, Deserialize)]
struct FileKeychainDoc {
    /// `service -> account -> entry`.
    #[serde(default)]
    entries: BTreeMap<String, BTreeMap<String, FileKeychainEntry>>,
}

#[derive(Serialize, Deserialize)]
struct FileKeychainEntry {
    secret: String,
    /// Unix epoch seconds of the last successful save (this backend knows it
    /// exactly; the real OS keychain reports `None` instead of fabricating).
    updated_at: Option<f64>,
}

fn now_epoch_secs() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64()
}

impl KeychainBackend for FileKeychain {
    fn save(&self, key_ref: &KeyRef, secret: &SecretString) -> qioqio_platform::Result<()> {
        if key_ref.account.trim().is_empty() {
            return Err(qioqio_platform::PlatformError::Keychain(
                "provider id (keychain account) must not be empty".to_owned(),
            ));
        }
        if secret.is_empty() {
            return Err(qioqio_platform::PlatformError::Keychain(
                "key material must not be empty".to_owned(),
            ));
        }
        let mut doc = self.load_doc()?;
        doc.entries
            .entry(key_ref.service.clone())
            .or_default()
            .insert(
                key_ref.account.clone(),
                FileKeychainEntry {
                    secret: secret.expose_secret().to_owned(),
                    updated_at: Some(now_epoch_secs()),
                },
            );
        self.save_doc(&doc)
    }

    fn load(&self, key_ref: &KeyRef) -> qioqio_platform::Result<Option<SecretString>> {
        let doc = self.load_doc()?;
        Ok(doc
            .entries
            .get(&key_ref.service)
            .and_then(|accounts| accounts.get(&key_ref.account))
            .map(|entry| SecretString::new(entry.secret.clone())))
    }

    fn delete(&self, key_ref: &KeyRef) -> qioqio_platform::Result<bool> {
        let mut doc = self.load_doc()?;
        let removed = doc
            .entries
            .get_mut(&key_ref.service)
            .and_then(|accounts| accounts.remove(&key_ref.account))
            .is_some();
        if removed {
            self.save_doc(&doc)?;
        }
        Ok(removed)
    }

    fn exists(&self, key_ref: &KeyRef) -> qioqio_platform::Result<bool> {
        let doc = self.load_doc()?;
        Ok(doc
            .entries
            .get(&key_ref.service)
            .is_some_and(|accounts| accounts.contains_key(&key_ref.account)))
    }

    fn updated_at(&self, key_ref: &KeyRef) -> qioqio_platform::Result<Option<f64>> {
        let doc = self.load_doc()?;
        Ok(doc
            .entries
            .get(&key_ref.service)
            .and_then(|accounts| accounts.get(&key_ref.account))
            .and_then(|entry| entry.updated_at))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use qioqio_platform::keychain::FakeKeychain;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "qioqio-cli-file-keychain-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn file_keychain_round_trips_entries() {
        let dir = temp_dir("roundtrip");
        let kc = FileKeychain::new(dir.join("keychain.json"));
        let key = KeyRef::provider("c3-file");

        assert!(!kc.exists(&key).unwrap());
        kc.save(&key, &SecretString::new("sk-file-roundtrip-1234567890"))
            .unwrap();
        assert!(kc.exists(&key).unwrap());
        let loaded = kc.load(&key).unwrap().expect("entry present");
        assert_eq!(loaded.expose_secret(), "sk-file-roundtrip-1234567890");
        assert!(kc.updated_at(&key).unwrap().is_some_and(|t| t > 0.0));

        assert!(kc.delete(&key).unwrap());
        assert!(!kc.exists(&key).unwrap());
        assert!(kc.load(&key).unwrap().is_none());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn file_keychain_rejects_empty_material_and_errors_carry_no_secret() {
        let dir = temp_dir("empty");
        let kc = FileKeychain::new(dir.join("keychain.json"));
        let key = KeyRef::provider("c3-empty");
        let err = kc
            .save(&key, &SecretString::new(""))
            .expect_err("empty secret rejected");
        assert!(!format!("{err}").is_empty());
        let err = kc
            .save(
                &KeyRef {
                    service: "svc".to_owned(),
                    account: String::new(),
                },
                &SecretString::new("sk-anything-9876543210"),
            )
            .expect_err("empty account rejected");
        assert!(!format!("{err}").contains("sk-anything"));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn file_keychain_write_is_private_and_interops_with_keychain_backend_trait() {
        let dir = temp_dir("private");
        let path = dir.join("nested").join("keychain.json");
        let kc = FileKeychain::new(path.clone());
        kc.save(
            &KeyRef::provider("c3-priv"),
            &SecretString::new("sk-private-check-1122334455"),
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600, "keychain file must be 0600");
        }
        // Trait-object interop (how GatewayAuthority / apply_migration hold it).
        let backend: std::sync::Arc<dyn KeychainBackend> = std::sync::Arc::new(
            FileKeychain::new(path.clone()),
        );
        assert!(backend.exists(&KeyRef::provider("c3-priv")).unwrap());
        // Round-trip against the in-memory backend shape for parity.
        let fake = FakeKeychain::new();
        fake.save(&KeyRef::provider("c3-priv"), &SecretString::new("x".repeat(32)))
            .unwrap();
        assert!(fake.exists(&KeyRef::provider("c3-priv")).unwrap());
        std::fs::remove_dir_all(&dir).ok();
    }
}
