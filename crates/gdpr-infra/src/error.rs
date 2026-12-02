use gdpr_core::DomainError;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum InfraError {
    #[error("{0}")]
    Domain(#[from] DomainError),

    #[error("Existing GDPR Hunter data was found, but its encryption key is missing")]
    ExistingArchiveKeyMissing,

    #[error("No usable operating-system credential store is available: {0}")]
    SecretStoreUnavailable(String),

    #[error("Encrypted storage integrity error: {0}")]
    Crypto(String),

    #[error("Database error: {0}")]
    Database(#[from] rusqlite::Error),

    #[error("Database schema error: {0}")]
    Schema(String),

    #[error("Unsupported database schema version: {0}")]
    UnsupportedSchemaVersion(String),

    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("Platform error: {0}")]
    Platform(#[from] suite_platform::PlatformError),

    #[error("Network research error: {0}")]
    Research(String),

    #[error("Research operation was cancelled")]
    Cancelled,

    #[error("Inference error: {0}")]
    Inference(String),

    #[error("Mail client handoff failed: {0}")]
    MailHandoff(String),
}

pub type InfraResult<T> = Result<T, InfraError>;
