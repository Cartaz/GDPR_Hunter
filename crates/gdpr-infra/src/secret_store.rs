//! OS credential store compatible 1:1 with Python `keyring` / `secretstorage`.
//!
//! Service: `"gdpr-hunter"`, Username: `"master-encryption-key-v1"`.
//! Encoding: URL-safe Base64 with `=` padding (32 raw bytes = 44 ASCII chars).
//! Hard-fails with `InfraError::ExistingArchiveKeyMissing` if existing archive files
//! are found while the key is absent (never generates a replacement key).

use std::collections::HashMap;
use std::sync::Mutex;

use base64::Engine;
use base64::engine::general_purpose::{URL_SAFE, URL_SAFE_NO_PAD};
use rand::RngCore;
use zeroize::Zeroizing;

use crate::{InfraError, InfraResult};

pub const SERVICE_NAME: &str = "gdpr-hunter";
pub const MASTER_KEY_NAME: &str = "master-encryption-key-v1";

pub trait SecretBackend: Send + Sync {
    fn get_password(&self, service: &str, username: &str) -> Result<Option<String>, String>;
    fn set_password(
        &self,
        service: &str,
        username: &str,
        label: &str,
        secret: &str,
    ) -> Result<(), String>;
}

/// Native Freedesktop Secret Service (`org.freedesktop.secrets`) backend via `suite-dbus`.
#[derive(Debug, Default)]
pub struct OsSecretBackend {
    client: suite_dbus::LinuxSecretStore,
}

impl OsSecretBackend {
    pub fn new() -> Self {
        Self {
            client: suite_dbus::LinuxSecretStore::new(),
        }
    }
}

impl SecretBackend for OsSecretBackend {
    fn get_password(&self, service: &str, username: &str) -> Result<Option<String>, String> {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|e| e.to_string())?;
        rt.block_on(self.client.get_password(service, username))
            .map_err(|e| e.to_string())
    }

    fn set_password(
        &self,
        service: &str,
        username: &str,
        label: &str,
        secret: &str,
    ) -> Result<(), String> {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|e| e.to_string())?;
        rt.block_on(self.client.set_password(service, username, label, secret))
            .map_err(|e| e.to_string())
    }
}

/// Ephemeral in-memory backend for tests and isolated benchmarks (never touches KWallet).
#[derive(Debug, Default)]
pub struct InMemorySecretBackend {
    entries: Mutex<HashMap<(String, String), String>>,
}

impl InMemorySecretBackend {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_raw_key(key: [u8; 32]) -> Self {
        let backend = Self::new();
        let encoded = URL_SAFE.encode(key);
        let _ = backend.set_password(SERVICE_NAME, MASTER_KEY_NAME, MASTER_KEY_NAME, &encoded);
        backend
    }
}

impl SecretBackend for InMemorySecretBackend {
    fn get_password(&self, service: &str, username: &str) -> Result<Option<String>, String> {
        let guard = self
            .entries
            .lock()
            .map_err(|_| "mutex poisoned".to_owned())?;
        Ok(guard
            .get(&(service.to_owned(), username.to_owned()))
            .cloned())
    }

    fn set_password(
        &self,
        service: &str,
        username: &str,
        _label: &str,
        secret: &str,
    ) -> Result<(), String> {
        let mut guard = self
            .entries
            .lock()
            .map_err(|_| "mutex poisoned".to_owned())?;
        guard.insert((service.to_owned(), username.to_owned()), secret.to_owned());
        Ok(())
    }
}

pub struct SecretStore<B: SecretBackend = OsSecretBackend> {
    backend: B,
}

impl Default for SecretStore<OsSecretBackend> {
    fn default() -> Self {
        Self::new(OsSecretBackend::new())
    }
}

impl<B: SecretBackend> SecretStore<B> {
    pub fn new(backend: B) -> Self {
        Self { backend }
    }

    pub fn get_or_create_master_key(
        &self,
        create_if_missing: bool,
    ) -> InfraResult<Zeroizing<[u8; 32]>> {
        let existing = self
            .backend
            .get_password(SERVICE_NAME, MASTER_KEY_NAME)
            .map_err(InfraError::SecretStoreUnavailable)?;

        let Some(encoded) = existing else {
            if !create_if_missing {
                return Err(InfraError::ExistingArchiveKeyMissing);
            }
            let mut key = Zeroizing::new([0u8; 32]);
            rand::rngs::OsRng.fill_bytes(&mut *key);
            let encoded = Zeroizing::new(URL_SAFE.encode(*key));
            self.backend
                .set_password(
                    SERVICE_NAME,
                    MASTER_KEY_NAME,
                    "GDPR Hunter Master Encryption Key",
                    &encoded,
                )
                .map_err(InfraError::SecretStoreUnavailable)?;
            return Ok(key);
        };

        let trimmed = encoded.trim();
        let decoded = URL_SAFE
            .decode(trimmed)
            .or_else(|_| URL_SAFE_NO_PAD.decode(trimmed))
            .map_err(|e| {
                InfraError::SecretStoreUnavailable(format!("Invalid key encoding: {e}"))
            })?;

        let decoded = Zeroizing::new(decoded);
        if decoded.len() != 32 {
            return Err(InfraError::SecretStoreUnavailable(
                "Stored master key has an invalid length".into(),
            ));
        }
        let mut key = Zeroizing::new([0u8; 32]);
        key.copy_from_slice(&decoded);
        Ok(key)
    }
}
