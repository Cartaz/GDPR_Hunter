use std::fmt;
use std::str::FromStr;

use chrono::NaiveDate;
use serde::{Deserialize, Serialize};

use crate::{DomainError, DomainResult};

pub const MAX_RESPONSE_METADATA_CHARS: usize = 1_000;
pub const MAX_RESPONSE_BODY_CHARS: usize = 200_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ResponseChannel {
    Email,
    PostalMail,
    WebPortal,
    Phone,
    Other,
}

impl ResponseChannel {
    pub const ALL: [Self; 5] = [
        Self::Email,
        Self::PostalMail,
        Self::WebPortal,
        Self::Phone,
        Self::Other,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Email => "EMAIL",
            Self::PostalMail => "POSTAL_MAIL",
            Self::WebPortal => "WEB_PORTAL",
            Self::Phone => "PHONE",
            Self::Other => "OTHER",
        }
    }

    pub const fn display_label(self) -> &'static str {
        match self {
            Self::Email => "Email",
            Self::PostalMail => "Postal mail",
            Self::WebPortal => "Web portal",
            Self::Phone => "Phone / call notes",
            Self::Other => "Other",
        }
    }
}

impl fmt::Display for ResponseChannel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.display_label())
    }
}

impl FromStr for ResponseChannel {
    type Err = DomainError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "EMAIL" => Ok(Self::Email),
            "POSTAL_MAIL" => Ok(Self::PostalMail),
            "WEB_PORTAL" => Ok(Self::WebPortal),
            "PHONE" => Ok(Self::Phone),
            "OTHER" => Ok(Self::Other),
            _ => Err(DomainError::Validation(
                "Unsupported response channel".into(),
            )),
        }
    }
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CaseResponse {
    pub id: i64,
    pub case_id: i64,
    pub channel: ResponseChannel,
    pub received_on: NaiveDate,
    pub sender: Option<String>,
    pub subject: Option<String>,
    pub body: String,
    pub recorded_at: String,
}

impl fmt::Debug for CaseResponse {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CaseResponse")
            .field("id", &self.id)
            .field("case_id", &self.case_id)
            .field("channel", &self.channel.as_str())
            .field("received_on", &self.received_on)
            .field("sender", &self.sender.as_ref().map(|_| "<redacted>"))
            .field("subject", &self.subject.as_ref().map(|_| "<redacted>"))
            .field("body", &"<redacted>")
            .field("recorded_at", &self.recorded_at)
            .finish()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CaseResponseSummary {
    pub id: i64,
    pub case_id: i64,
    pub channel: ResponseChannel,
    pub received_on: NaiveDate,
    pub recorded_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NormalizedResponseInput {
    pub sender: Option<String>,
    pub subject: Option<String>,
    pub body: String,
}

pub fn validate_response_input(
    sender: Option<&str>,
    subject: Option<&str>,
    body: &str,
) -> DomainResult<NormalizedResponseInput> {
    let normalized_sender = normalize_optional_meta(sender, "Sender")?;
    let normalized_subject = normalize_optional_meta(subject, "Subject")?;
    if body.trim().is_empty() {
        return Err(DomainError::Validation("Response body is required".into()));
    }
    if body.chars().count() > MAX_RESPONSE_BODY_CHARS {
        return Err(DomainError::Validation("Response body is too large".into()));
    }
    Ok(NormalizedResponseInput {
        sender: normalized_sender,
        subject: normalized_subject,
        body: body.to_owned(),
    })
}

fn normalize_optional_meta(value: Option<&str>, label: &str) -> DomainResult<Option<String>> {
    let normalized = value.map(str::trim).unwrap_or("");
    if normalized.is_empty() {
        return Ok(None);
    }
    if normalized.chars().count() > MAX_RESPONSE_METADATA_CHARS {
        return Err(DomainError::Validation(format!("{label} is too long")));
    }
    Ok(Some(normalized.to_owned()))
}
