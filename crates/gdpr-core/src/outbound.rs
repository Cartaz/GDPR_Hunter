use std::fmt;
use std::str::FromStr;

use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
use serde::{Deserialize, Serialize};

use crate::DomainError;
use crate::rights::ErasureGround;

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovedOutboundRequest {
    pub id: i64,
    pub case_id: i64,
    pub recipient_name: String,
    pub recipient_email: String,
    pub subject: String,
    pub body: String,
    pub legal_basis: String,
    pub identifier_ids: Vec<i64>,
    pub erasure_ground: Option<ErasureGround>,
    pub approved_at: String,
}

impl fmt::Debug for ApprovedOutboundRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ApprovedOutboundRequest")
            .field("id", &self.id)
            .field("case_id", &self.case_id)
            .field("recipient_name", &self.recipient_name)
            .field("recipient_email", &"<redacted>")
            .field("subject", &"<redacted>")
            .field("body", &"<redacted>")
            .field("legal_basis", &self.legal_basis)
            .field("identifier_ids", &self.identifier_ids)
            .field(
                "erasure_ground",
                &self.erasure_ground.map(ErasureGround::as_str),
            )
            .field("approved_at", &self.approved_at)
            .finish()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovedOutboundRequestSummary {
    pub id: i64,
    pub case_id: i64,
    pub recipient_name: String,
    pub legal_basis: String,
    pub identifier_ids: Vec<i64>,
    pub erasure_ground: Option<ErasureGround>,
    pub approved_at: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum DeliveryEventType {
    HandoffRequested,
    HandoffAccepted,
    HandoffRejected,
}

impl DeliveryEventType {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::HandoffRequested => "HANDOFF_REQUESTED",
            Self::HandoffAccepted => "HANDOFF_ACCEPTED",
            Self::HandoffRejected => "HANDOFF_REJECTED",
        }
    }
}

impl FromStr for DeliveryEventType {
    type Err = DomainError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "HANDOFF_REQUESTED" => Ok(Self::HandoffRequested),
            "HANDOFF_ACCEPTED" => Ok(Self::HandoffAccepted),
            "HANDOFF_REJECTED" => Ok(Self::HandoffRejected),
            _ => Err(DomainError::Validation(
                "Unsupported delivery event type".into(),
            )),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeliveryEvent {
    pub id: i64,
    pub attempt_id: String,
    pub approved_request_id: i64,
    pub event_type: DeliveryEventType,
    pub created_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeliveryAttemptResult {
    pub attempt_id: String,
    pub approved_request_id: i64,
    pub accepted: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CaseSubmissionBinding {
    pub case_id: i64,
    pub approved_request_id: i64,
    pub confirmed_at: String,
}

/// Safe characters for RFC 6068 mailbox encoding, matching Python `_MAILBOX_SAFE = "@+!$'*-._~"`.
const MAILBOX_ENCODE_SET: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'@')
    .remove(b'+')
    .remove(b'!')
    .remove(b'$')
    .remove(b'\'')
    .remove(b'*')
    .remove(b'-')
    .remove(b'.')
    .remove(b'_')
    .remove(b'~');

/// Unreserved RFC 3986 characters matching Python `urllib.parse.quote(s, safe="")`.
const QUERY_ENCODE_SET: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'.')
    .remove(b'_')
    .remove(b'~');

/// Normalizes line endings to CRLF as required by RFC 6068.
pub fn normalize_body_line_endings(body: &str) -> String {
    body.replace("\r\n", "\n")
        .replace('\r', "\n")
        .replace('\n', "\r\n")
}

/// Builds an RFC 6068 `mailto:` URI from an already-approved immutable message.
pub fn build_mailto_url(recipient_email: &str, subject: &str, body: &str) -> String {
    let recipient = utf8_percent_encode(recipient_email, MAILBOX_ENCODE_SET).to_string();
    let encoded_subject = utf8_percent_encode(subject, QUERY_ENCODE_SET).to_string();
    let crlf_body = normalize_body_line_endings(body);
    let encoded_body = utf8_percent_encode(&crlf_body, QUERY_ENCODE_SET).to_string();
    format!("mailto:{recipient}?subject={encoded_subject}&body={encoded_body}")
}
