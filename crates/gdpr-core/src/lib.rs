//! Pure domain logic for GDPR Hunter (zero UI, OS, SQLite, or network I/O dependencies).

pub mod analyzer;
pub mod case;
pub mod composer;
pub mod deadline;
pub mod egress;
pub mod error;
pub mod identity;
pub mod inference;
pub mod investigation;
pub mod network_policy;
pub mod outbound;
pub mod response;
pub mod rights;
pub mod target;
pub mod timestamp;

pub use error::{DomainError, DomainResult};
