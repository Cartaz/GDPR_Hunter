//! Infrastructure layer for GDPR Hunter:
//! - Encrypted sensitive storage (AES-256-GCM `GH1` wire-compatible with Python)
//! - OS Secret Service integration (`org.freedesktop.secrets` compatible with Python `keyring`)
//! - Atomic SQLite v1..v11 migrations & repositories (persistent connection, lazy decryption)
//! - SSRF DNS-pinned async public research & bounded OpenAI-compatible inference
//! - Native RFC 6068 mailto handoff & atomic XDG settings

pub mod artifact_store;
pub mod backend;
pub mod database;
pub mod error;
pub mod inference_client;
pub mod mail_handoff;
pub mod paths;
pub mod repositories;
pub mod research;
pub mod secret_store;
pub mod sensitive_store;
pub mod settings;

pub use error::{InfraError, InfraResult};
