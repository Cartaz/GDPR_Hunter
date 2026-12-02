//! Encrypted artifact blob store (`artifacts/<hex[0..2]>/<hex[2..32]>.dat`, mode 0600).

use std::fs;
use std::path::PathBuf;
use std::sync::Arc;

use rand::RngCore;
use suite_platform::{atomic_write_bytes, ensure_dir_0700};

use crate::sensitive_store::SensitiveStore;
use crate::{InfraError, InfraResult};

pub struct ArtifactStore {
    root: PathBuf,
    sensitive: Arc<SensitiveStore>,
}

impl ArtifactStore {
    pub fn new(root: PathBuf, sensitive: Arc<SensitiveStore>) -> Self {
        Self { root, sensitive }
    }

    pub fn store(&self, payload: &[u8]) -> InfraResult<String> {
        ensure_dir_0700(&self.root)?;
        let mut raw_key = [0u8; 16];
        rand::rngs::OsRng.fill_bytes(&mut raw_key);
        let storage_key = hex::encode(raw_key);
        let destination = self.path_for(&storage_key)?;
        if let Some(parent) = destination.parent() {
            ensure_dir_0700(parent)?;
        }
        let encrypted = self.sensitive.encrypt_bytes(payload)?;
        atomic_write_bytes(&destination, &encrypted, 0o600)?;
        Ok(storage_key)
    }

    pub fn read(&self, storage_key: &str) -> InfraResult<Vec<u8>> {
        let path = self.path_for(storage_key)?;
        let raw = fs::read(&path)?;
        self.sensitive.decrypt_bytes(&raw)
    }

    pub fn delete(&self, storage_key: &str) -> InfraResult<()> {
        let path = self.path_for(storage_key)?;
        match fs::remove_file(&path) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(InfraError::Io(e)),
        }
        if let Some(parent) = path.parent() {
            let _ = fs::remove_dir(parent);
        }
        Ok(())
    }

    fn path_for(&self, storage_key: &str) -> InfraResult<PathBuf> {
        if storage_key.len() != 32
            || !storage_key
                .bytes()
                .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        {
            return Err(InfraError::Domain(gdpr_core::DomainError::Validation(
                "Invalid artifact storage key".into(),
            )));
        }
        Ok(self
            .root
            .join(&storage_key[..2])
            .join(format!("{}.dat", &storage_key[2..])))
    }
}
