use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::{DomainError, DomainResult};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum EgressDecision {
    Allow,
    RequireApproval,
}

impl EgressDecision {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Allow => "ALLOW",
            Self::RequireApproval => "REQUIRE_APPROVAL",
        }
    }
}

impl FromStr for EgressDecision {
    type Err = DomainError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "ALLOW" => Ok(Self::Allow),
            "REQUIRE_APPROVAL" => Ok(Self::RequireApproval),
            _ => Err(DomainError::Validation(
                "Unsupported egress decision".into(),
            )),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum OutboundActor {
    User,
    Model,
}

impl OutboundActor {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::User => "USER",
            Self::Model => "MODEL",
        }
    }
}

impl FromStr for OutboundActor {
    type Err = DomainError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "USER" => Ok(Self::User),
            "MODEL" => Ok(Self::Model),
            _ => Err(DomainError::Validation("Unsupported outbound actor".into())),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutboundIntent {
    pub operation: String,
    pub destination: String,
    pub data_class: String,
    pub approved_by_user: bool,
    pub actor: OutboundActor,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutboundAuditEntry {
    pub id: i64,
    pub operation: String,
    pub destination: String,
    pub data_class: String,
    pub actor: OutboundActor,
    pub approved_by_user: bool,
    pub decision: EgressDecision,
    pub created_at: String,
}

pub trait OutboundAuditSink: Send + Sync {
    fn record_decision(
        &self,
        intent: &OutboundIntent,
        decision: EgressDecision,
    ) -> DomainResult<()>;
}

pub struct EgressPolicy<'a> {
    audit_sink: Option<&'a dyn OutboundAuditSink>,
}

impl<'a> EgressPolicy<'a> {
    pub fn new(audit_sink: Option<&'a dyn OutboundAuditSink>) -> Self {
        Self { audit_sink }
    }

    pub fn evaluate(&self, intent: &OutboundIntent) -> DomainResult<EgressDecision> {
        if intent.operation.trim().is_empty()
            || intent.destination.trim().is_empty()
            || intent.data_class.trim().is_empty()
        {
            return Err(DomainError::Validation(
                "Outbound intent is incomplete".into(),
            ));
        }
        let decision = if intent.approved_by_user {
            EgressDecision::Allow
        } else {
            EgressDecision::RequireApproval
        };
        if let Some(sink) = self.audit_sink {
            sink.record_decision(intent, decision)?;
        }
        Ok(decision)
    }

    pub fn require_allowed(&self, intent: &OutboundIntent) -> DomainResult<()> {
        if self.evaluate(intent)? != EgressDecision::Allow {
            return Err(DomainError::Permission(
                "Outbound operation requires explicit user approval".into(),
            ));
        }
        Ok(())
    }
}
