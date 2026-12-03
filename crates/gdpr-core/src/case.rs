use std::str::FromStr;

use chrono::NaiveDate;
use serde::{Deserialize, Serialize};

use crate::rights::CaseRight;
use crate::{DomainError, DomainResult};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum CaseStatus {
    Draft,
    AwaitingResponse,
    Completed,
    Cancelled,
}

impl CaseStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Draft => "DRAFT",
            Self::AwaitingResponse => "AWAITING_RESPONSE",
            Self::Completed => "COMPLETED",
            Self::Cancelled => "CANCELLED",
        }
    }
}

impl FromStr for CaseStatus {
    type Err = DomainError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "DRAFT" => Ok(Self::Draft),
            "AWAITING_RESPONSE" => Ok(Self::AwaitingResponse),
            "COMPLETED" => Ok(Self::Completed),
            "CANCELLED" => Ok(Self::Cancelled),
            _ => Err(DomainError::Validation("Unsupported case status".into())),
        }
    }
}

pub fn validate_case_transition(current: CaseStatus, target: CaseStatus) -> DomainResult<()> {
    let allowed = matches!(
        (current, target),
        (CaseStatus::Draft, CaseStatus::AwaitingResponse)
            | (CaseStatus::Draft, CaseStatus::Cancelled)
            | (CaseStatus::AwaitingResponse, CaseStatus::Completed)
            | (CaseStatus::AwaitingResponse, CaseStatus::Cancelled)
    );
    if !allowed {
        return Err(DomainError::InvalidTransition(format!(
            "Invalid case transition: {} -> {}",
            current.as_str(),
            target.as_str()
        )));
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CaseDeadlineSnapshot {
    pub jurisdiction_code: String,
    pub initial_due_on: NaiveDate,
    pub extended_due_on: NaiveDate,
    pub holiday_dates: Vec<NaiveDate>,
    pub holiday_source: String,
    pub holiday_calendar_complete: bool,
}

impl CaseDeadlineSnapshot {
    pub const fn public_holiday_review_required(&self) -> bool {
        !self.holiday_calendar_complete
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Case {
    pub id: i64,
    pub identity_id: i64,
    pub target_id: i64,
    pub right: CaseRight,
    pub status: CaseStatus,
    pub created_at: String,
    pub updated_at: String,
    pub received_on: Option<String>,
    pub extension_notified_on: Option<String>,
    pub deadline_snapshot: Option<CaseDeadlineSnapshot>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CaseEvent {
    pub id: i64,
    pub case_id: i64,
    pub event_type: String,
    pub from_status: Option<CaseStatus>,
    pub to_status: Option<CaseStatus>,
    pub created_at: String,
}
