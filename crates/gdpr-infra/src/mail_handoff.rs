//! Narrow native adapter opening an already-approved immutable message in the OS mail client.

use gdpr_core::outbound::build_mailto_url;

use crate::{InfraError, InfraResult};

pub trait MailClientHandoff: Send + Sync {
    fn open_message(&self, recipient_email: &str, subject: &str, body: &str) -> InfraResult<bool>;
}

/// Opens an RFC 6068 `mailto:` URI via `suite_dbus::open_uri`.
#[derive(Debug, Default)]
pub struct SystemMailClientHandoff;

impl MailClientHandoff for SystemMailClientHandoff {
    fn open_message(&self, recipient_email: &str, subject: &str, body: &str) -> InfraResult<bool> {
        let mailto = build_mailto_url(recipient_email, subject, body);
        match suite_dbus::open_uri(&mailto) {
            Ok(()) => Ok(true),
            Err(err) => Err(InfraError::MailHandoff(err)),
        }
    }
}
