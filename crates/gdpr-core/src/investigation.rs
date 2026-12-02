use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::{DomainError, DomainResult};

pub const MAX_ARTIFACT_BYTES: usize = 2 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum InvestigationStatus {
    Open,
    Analysing,
    Actionable,
    Concluded,
    Inconclusive,
    Archived,
}

impl InvestigationStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Open => "OPEN",
            Self::Analysing => "ANALYSING",
            Self::Actionable => "ACTIONABLE",
            Self::Concluded => "CONCLUDED",
            Self::Inconclusive => "INCONCLUSIVE",
            Self::Archived => "ARCHIVED",
        }
    }
}

impl FromStr for InvestigationStatus {
    type Err = DomainError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "OPEN" => Ok(Self::Open),
            "ANALYSING" => Ok(Self::Analysing),
            "ACTIONABLE" => Ok(Self::Actionable),
            "CONCLUDED" => Ok(Self::Concluded),
            "INCONCLUSIVE" => Ok(Self::Inconclusive),
            "ARCHIVED" => Ok(Self::Archived),
            _ => Err(DomainError::Validation(
                "Unsupported investigation status".into(),
            )),
        }
    }
}

pub fn validate_investigation_transition(
    current: InvestigationStatus,
    target: InvestigationStatus,
) -> DomainResult<()> {
    use InvestigationStatus::*;
    let allowed = matches!(
        (current, target),
        (Open, Analysing | Inconclusive | Archived)
            | (Analysing, Open | Actionable | Concluded | Inconclusive)
            | (Actionable, Analysing | Concluded | Inconclusive | Archived)
            | (Concluded, Analysing | Archived)
            | (Inconclusive, Analysing | Archived)
            | (Archived, Open)
    );
    if !allowed {
        return Err(DomainError::InvalidTransition(format!(
            "Invalid investigation transition: {} -> {}",
            current.as_str(),
            target.as_str()
        )));
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ArtifactKind {
    Sms,
    Email,
    Url,
    Text,
    CompanyResponse,
}

impl ArtifactKind {
    pub const ALL: [Self; 5] = [
        Self::Sms,
        Self::Email,
        Self::Url,
        Self::Text,
        Self::CompanyResponse,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Sms => "SMS",
            Self::Email => "EMAIL",
            Self::Url => "URL",
            Self::Text => "TEXT",
            Self::CompanyResponse => "COMPANY_RESPONSE",
        }
    }

    pub const fn display_label(self) -> &'static str {
        match self {
            Self::Sms => "SMS",
            Self::Email => "Email text",
            Self::Url => "URL",
            Self::Text => "Text",
            Self::CompanyResponse => "Company response",
        }
    }
}

impl fmt::Display for ArtifactKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.display_label())
    }
}

impl FromStr for ArtifactKind {
    type Err = DomainError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "SMS" => Ok(Self::Sms),
            "EMAIL" => Ok(Self::Email),
            "URL" => Ok(Self::Url),
            "TEXT" => Ok(Self::Text),
            "COMPANY_RESPONSE" => Ok(Self::CompanyResponse),
            _ => Err(DomainError::Validation(
                "Unsupported artifact kind or role".into(),
            )),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ArtifactRole {
    Trigger,
    Supporting,
    Response,
    Reference,
}

impl ArtifactRole {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Trigger => "TRIGGER",
            Self::Supporting => "SUPPORTING",
            Self::Response => "RESPONSE",
            Self::Reference => "REFERENCE",
        }
    }
}

impl FromStr for ArtifactRole {
    type Err = DomainError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "TRIGGER" => Ok(Self::Trigger),
            "SUPPORTING" => Ok(Self::Supporting),
            "RESPONSE" => Ok(Self::Response),
            "REFERENCE" => Ok(Self::Reference),
            _ => Err(DomainError::Validation(
                "Unsupported artifact kind or role".into(),
            )),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum EvidenceKind {
    ExtractedField,
    Observation,
    SourceStatement,
}

impl EvidenceKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ExtractedField => "EXTRACTED_FIELD",
            Self::Observation => "OBSERVATION",
            Self::SourceStatement => "SOURCE_STATEMENT",
        }
    }
}

impl FromStr for EvidenceKind {
    type Err = DomainError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "EXTRACTED_FIELD" => Ok(Self::ExtractedField),
            "OBSERVATION" => Ok(Self::Observation),
            "SOURCE_STATEMENT" => Ok(Self::SourceStatement),
            _ => Err(DomainError::Validation("Unsupported evidence kind".into())),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum EvidenceProvenance {
    UserStatement,
    DeterministicAnalysis,
    RemoteDocument,
    CompanyResponse,
    AuthoritativeSource,
}

impl EvidenceProvenance {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::UserStatement => "USER_STATEMENT",
            Self::DeterministicAnalysis => "DETERMINISTIC_ANALYSIS",
            Self::RemoteDocument => "REMOTE_DOCUMENT",
            Self::CompanyResponse => "COMPANY_RESPONSE",
            Self::AuthoritativeSource => "AUTHORITATIVE_SOURCE",
        }
    }
}

impl FromStr for EvidenceProvenance {
    type Err = DomainError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "USER_STATEMENT" => Ok(Self::UserStatement),
            "DETERMINISTIC_ANALYSIS" => Ok(Self::DeterministicAnalysis),
            "REMOTE_DOCUMENT" => Ok(Self::RemoteDocument),
            "COMPANY_RESPONSE" => Ok(Self::CompanyResponse),
            "AUTHORITATIVE_SOURCE" => Ok(Self::AuthoritativeSource),
            _ => Err(DomainError::Validation(
                "Unsupported evidence provenance".into(),
            )),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ClaimStatus {
    Hypothesis,
    Supported,
    Corroborated,
    Verified,
    Contradicted,
    Rejected,
}

impl ClaimStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Hypothesis => "HYPOTHESIS",
            Self::Supported => "SUPPORTED",
            Self::Corroborated => "CORROBORATED",
            Self::Verified => "VERIFIED",
            Self::Contradicted => "CONTRADICTED",
            Self::Rejected => "REJECTED",
        }
    }
}

impl FromStr for ClaimStatus {
    type Err = DomainError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "HYPOTHESIS" => Ok(Self::Hypothesis),
            "SUPPORTED" => Ok(Self::Supported),
            "CORROBORATED" => Ok(Self::Corroborated),
            "VERIFIED" => Ok(Self::Verified),
            "CONTRADICTED" => Ok(Self::Contradicted),
            "REJECTED" => Ok(Self::Rejected),
            _ => Err(DomainError::Validation("Unsupported claim status".into())),
        }
    }
}

pub fn validate_claim_transition(current: ClaimStatus, target: ClaimStatus) -> DomainResult<()> {
    use ClaimStatus::*;
    let allowed = matches!(
        (current, target),
        (Hypothesis, Supported | Contradicted | Rejected)
            | (Supported, Corroborated | Contradicted | Rejected)
            | (Corroborated, Verified | Contradicted | Rejected)
            | (Verified, Contradicted)
            | (Contradicted, Supported | Corroborated | Rejected)
    );
    if !allowed {
        return Err(DomainError::InvalidTransition(format!(
            "Invalid claim transition: {} -> {}",
            current.as_str(),
            target.as_str()
        )));
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ClaimProvenance {
    User,
    Deterministic,
    ModelInference,
}

impl ClaimProvenance {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::User => "USER",
            Self::Deterministic => "DETERMINISTIC",
            Self::ModelInference => "MODEL_INFERENCE",
        }
    }
}

impl FromStr for ClaimProvenance {
    type Err = DomainError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "USER" => Ok(Self::User),
            "DETERMINISTIC" => Ok(Self::Deterministic),
            "MODEL_INFERENCE" => Ok(Self::ModelInference),
            _ => Err(DomainError::Validation(
                "Unsupported claim provenance".into(),
            )),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum EvidenceRelation {
    Supports,
    Contradicts,
}

impl EvidenceRelation {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Supports => "SUPPORTS",
            Self::Contradicts => "CONTRADICTS",
        }
    }
}

impl FromStr for EvidenceRelation {
    type Err = DomainError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "SUPPORTS" => Ok(Self::Supports),
            "CONTRADICTS" => Ok(Self::Contradicts),
            _ => Err(DomainError::Validation(
                "Unsupported evidence relation".into(),
            )),
        }
    }
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Investigation {
    pub id: i64,
    pub identity_id: i64,
    pub title: Option<String>,
    pub status: InvestigationStatus,
    pub created_at: String,
    pub updated_at: String,
}

impl fmt::Debug for Investigation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Investigation")
            .field("id", &self.id)
            .field("identity_id", &self.identity_id)
            .field("status", &self.status.as_str())
            .field("created_at", &self.created_at)
            .field("updated_at", &self.updated_at)
            .finish()
    }
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Artifact {
    pub id: i64,
    pub storage_key: String,
    pub kind: ArtifactKind,
    pub media_type: String,
    pub byte_size: usize,
    pub created_at: String,
}

impl fmt::Debug for Artifact {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Artifact")
            .field("id", &self.id)
            .field("kind", &self.kind.as_str())
            .field("media_type", &self.media_type)
            .field("byte_size", &self.byte_size)
            .field("created_at", &self.created_at)
            .finish()
    }
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Evidence {
    pub id: i64,
    pub investigation_id: i64,
    pub artifact_id: Option<i64>,
    pub kind: EvidenceKind,
    pub provenance: EvidenceProvenance,
    pub value: Option<String>,
    pub source_locator: Option<String>,
    pub created_at: String,
}

impl fmt::Debug for Evidence {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Evidence")
            .field("id", &self.id)
            .field("investigation_id", &self.investigation_id)
            .field("artifact_id", &self.artifact_id)
            .field("kind", &self.kind.as_str())
            .field("provenance", &self.provenance.as_str())
            .field("created_at", &self.created_at)
            .finish()
    }
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct Claim {
    pub id: i64,
    pub investigation_id: i64,
    pub statement: String,
    pub status: ClaimStatus,
    pub provenance: ClaimProvenance,
    pub confidence: Option<f64>,
    pub created_at: String,
    pub updated_at: String,
}

impl fmt::Debug for Claim {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Claim")
            .field("id", &self.id)
            .field("investigation_id", &self.investigation_id)
            .field("status", &self.status.as_str())
            .field("provenance", &self.provenance.as_str())
            .field("confidence", &self.confidence)
            .field("created_at", &self.created_at)
            .field("updated_at", &self.updated_at)
            .finish()
    }
}

pub fn validate_confidence(confidence: f64) -> DomainResult<f64> {
    if !confidence.is_finite() || !(0.0..=1.0).contains(&confidence) {
        return Err(DomainError::Validation(
            "Claim confidence must be between 0 and 1".into(),
        ));
    }
    Ok(confidence)
}
