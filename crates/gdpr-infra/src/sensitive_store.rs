//! Authenticated AES-256-GCM encryption compatible 1:1 with Python `SensitiveStore`.
//!
//! Wire format: `b"GH1"` (3 bytes) || `nonce` (12 bytes) || `ciphertext` || `tag` (16 bytes)
//! AAD: `b"GH1"`. Minimum valid payload length: 31 bytes.

use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes256Gcm, Nonce};
use rand::RngCore;
use zeroize::Zeroizing;

use crate::{InfraError, InfraResult};

pub const WIRE_VERSION: &[u8; 3] = b"GH1";
pub const NONCE_SIZE: usize = 12;
pub const TAG_SIZE: usize = 16;
pub const MIN_CIPHERTEXT_SIZE: usize = WIRE_VERSION.len() + NONCE_SIZE + TAG_SIZE;

pub struct SensitiveStore {
    _key_guard: Zeroizing<[u8; 32]>,
    cipher: Aes256Gcm,
}

impl SensitiveStore {
    pub fn new(master_key: Zeroizing<[u8; 32]>) -> Self {
        let cipher = Aes256Gcm::new_from_slice(&*master_key)
            .unwrap_or_else(|_| unreachable!("32-byte key is always valid for AES-256-GCM"));
        Self {
            _key_guard: master_key,
            cipher,
        }
    }

    pub fn from_bytes(key: [u8; 32]) -> Self {
        Self::new(Zeroizing::new(key))
    }

    pub fn encrypt_bytes(&self, plaintext: &[u8]) -> InfraResult<Vec<u8>> {
        let mut nonce_bytes = [0u8; NONCE_SIZE];
        rand::rngs::OsRng.fill_bytes(&mut nonce_bytes);
        let nonce = Nonce::from_slice(&nonce_bytes);
        let ciphertext = self
            .cipher
            .encrypt(
                nonce,
                Payload {
                    msg: plaintext,
                    aad: WIRE_VERSION,
                },
            )
            .map_err(|_| InfraError::Crypto("AES-256-GCM encryption failed".into()))?;

        let mut out = Vec::with_capacity(WIRE_VERSION.len() + NONCE_SIZE + ciphertext.len());
        out.extend_from_slice(WIRE_VERSION);
        out.extend_from_slice(&nonce_bytes);
        out.extend_from_slice(&ciphertext);
        Ok(out)
    }

    pub fn decrypt_bytes(&self, payload: &[u8]) -> InfraResult<Vec<u8>> {
        if payload.len() < MIN_CIPHERTEXT_SIZE || !payload.starts_with(WIRE_VERSION) {
            return Err(InfraError::Crypto(
                "Unsupported or malformed encrypted payload".into(),
            ));
        }
        let nonce_start = WIRE_VERSION.len();
        let ct_start = nonce_start + NONCE_SIZE;
        let nonce = Nonce::from_slice(&payload[nonce_start..ct_start]);
        let ciphertext = &payload[ct_start..];
        self.cipher
            .decrypt(
                nonce,
                Payload {
                    msg: ciphertext,
                    aad: WIRE_VERSION,
                },
            )
            .map_err(|_| InfraError::Crypto("Encrypted payload authentication failed".into()))
    }

    pub fn encrypt_text(&self, plaintext: &str) -> InfraResult<Vec<u8>> {
        self.encrypt_bytes(plaintext.as_bytes())
    }

    pub fn decrypt_text(&self, payload: &[u8]) -> InfraResult<String> {
        let bytes = Zeroizing::new(self.decrypt_bytes(payload)?);
        String::from_utf8(bytes.to_vec())
            .map_err(|_| InfraError::Crypto("Decrypted text is not valid UTF-8".into()))
    }
}
