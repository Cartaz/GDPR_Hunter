//! Inference endpoint policy, strict model proposal parser, and one-use proposal review registry.

use std::collections::{HashMap, HashSet};
use std::net::IpAddr;
use std::str::FromStr;

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use rand::RngCore;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use url::Url;

use crate::network_policy::is_global_ip;
use crate::{DomainError, DomainResult};

pub const MAX_EVIDENCE_ITEMS: usize = 50;
pub const MAX_CONTEXT_CHARS: usize = 32_000;
pub const MAX_PROPOSALS: usize = 20;

pub const MODEL_ANALYSIS_SYSTEM_PROMPT: &str = "You analyse GDPR investigation evidence. Return JSON only with exactly one top-level key named proposals. Each proposal must be either {\"kind\":\"CLAIM\",\"statement\":string,\"evidence_ids\":[integer,...],\"confidence\":number} or {\"kind\":\"RESEARCH_EVIDENCE\",\"evidence_id\":integer,\"rationale\":string}. Use only evidence IDs present in the supplied context. Do not invent URLs, commands, tools, evidence, or actions. Claims are hypotheses for human review, not facts.";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum InferenceLocation {
    LocalProcess,
    UserApprovedLan,
    Remote,
}

impl InferenceLocation {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::LocalProcess => "LOCAL_PROCESS",
            Self::UserApprovedLan => "USER_APPROVED_LAN",
            Self::Remote => "REMOTE",
        }
    }
}

impl FromStr for InferenceLocation {
    type Err = DomainError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "LOCAL_PROCESS" => Ok(Self::LocalProcess),
            "USER_APPROVED_LAN" => Ok(Self::UserApprovedLan),
            "REMOTE" => Ok(Self::Remote),
            _ => Err(DomainError::Validation(
                "Unsupported inference location".into(),
            )),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InferenceEndpoint {
    pub url: String,
    pub location: InferenceLocation,
}

impl InferenceEndpoint {
    pub fn new(url: impl Into<String>, location: InferenceLocation) -> Self {
        Self {
            url: url.into(),
            location,
        }
    }

    pub fn validate(&self) -> DomainResult<Url> {
        let parsed = Url::parse(&self.url).map_err(|_| {
            DomainError::Validation("Inference endpoint must be an absolute HTTP(S) URL".into())
        })?;
        let scheme = parsed.scheme().to_ascii_lowercase();
        if (scheme != "http" && scheme != "https") || parsed.host_str().is_none() {
            return Err(DomainError::Validation(
                "Inference endpoint must be an absolute HTTP(S) URL".into(),
            ));
        }
        if !parsed.username().is_empty() || parsed.password().is_some() {
            return Err(DomainError::Validation(
                "Inference endpoint must not contain credentials".into(),
            ));
        }
        if parsed.query().is_some() || parsed.fragment().is_some() {
            return Err(DomainError::Validation(
                "Inference endpoint must not contain query or fragment".into(),
            ));
        }
        if parsed.path() != "" && parsed.path() != "/" {
            return Err(DomainError::Validation(
                "Inference endpoint must not include an API path".into(),
            ));
        }

        let raw_host = parsed
            .host_str()
            .unwrap_or("")
            .trim_start_matches('[')
            .trim_end_matches(']')
            .trim_end_matches('.')
            .to_ascii_lowercase();

        match self.location {
            InferenceLocation::LocalProcess => {
                if !matches!(raw_host.as_str(), "127.0.0.1" | "::1" | "localhost") {
                    return Err(DomainError::Validation(
                        "LOCAL_PROCESS inference must use a loopback endpoint".into(),
                    ));
                }
            }
            InferenceLocation::UserApprovedLan => {
                let ip = raw_host.parse::<IpAddr>().map_err(|_| {
                    DomainError::Validation(
                        "USER_APPROVED_LAN inference must use a literal private LAN address".into(),
                    )
                })?;
                if !is_private_lan_ip(ip) {
                    return Err(DomainError::Validation(
                        "USER_APPROVED_LAN inference must use a private LAN address".into(),
                    ));
                }
            }
            InferenceLocation::Remote => {
                if scheme != "https" {
                    return Err(DomainError::Validation(
                        "REMOTE inference must use HTTPS".into(),
                    ));
                }
                if raw_host == "localhost" {
                    return Err(DomainError::Validation(
                        "REMOTE inference must not use a local endpoint".into(),
                    ));
                }
                if let Ok(ip) = raw_host.parse::<IpAddr>()
                    && !is_global_ip(ip)
                {
                    return Err(DomainError::Validation(
                        "REMOTE inference must not use a non-public IP address".into(),
                    ));
                }
            }
        }

        Ok(parsed)
    }
}

fn is_private_lan_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => v4.is_private(),
        IpAddr::V6(v6) => (v6.segments()[0] & 0xfe00) == 0xfc00,
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ClaimProposal {
    pub statement: String,
    pub evidence_ids: Vec<i64>,
    pub confidence: f64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResearchEvidenceProposal {
    pub evidence_id: i64,
    pub rationale: String,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ModelProposal {
    Claim(ClaimProposal),
    ResearchEvidence(ResearchEvidenceProposal),
}

#[derive(Debug, Default, Clone, Copy)]
pub struct ModelProposalParser;

impl ModelProposalParser {
    pub fn parse(
        payload: &Value,
        available_evidence_ids: &HashSet<i64>,
    ) -> DomainResult<Vec<ModelProposal>> {
        let root = payload.as_object().ok_or_else(|| {
            DomainError::ProposalValidation(
                "Proposal response must be an object with string keys".into(),
            )
        })?;
        if root.len() != 1 || !root.contains_key("proposals") {
            return Err(DomainError::ProposalValidation(
                "Proposal response has unexpected or missing fields".into(),
            ));
        }
        let raw_proposals = root
            .get("proposals")
            .and_then(Value::as_array)
            .ok_or_else(|| DomainError::ProposalValidation("proposals must be a list".into()))?;
        if raw_proposals.len() > MAX_PROPOSALS {
            return Err(DomainError::ProposalValidation(
                "Too many model proposals".into(),
            ));
        }

        let mut parsed = Vec::with_capacity(raw_proposals.len());
        for (index, raw) in raw_proposals.iter().enumerate() {
            let item = raw.as_object().ok_or_else(|| {
                DomainError::ProposalValidation(format!(
                    "Proposal {index} must be an object with string keys"
                ))
            })?;
            let kind = item.get("kind").and_then(Value::as_str).ok_or_else(|| {
                DomainError::ProposalValidation(format!("Proposal {index} has unsupported kind"))
            })?;
            match kind {
                "CLAIM" => parsed.push(ModelProposal::Claim(Self::parse_claim(
                    item,
                    index,
                    available_evidence_ids,
                )?)),
                "RESEARCH_EVIDENCE" => parsed.push(ModelProposal::ResearchEvidence(
                    Self::parse_research(item, index, available_evidence_ids)?,
                )),
                _ => {
                    return Err(DomainError::ProposalValidation(format!(
                        "Proposal {index} has unsupported kind"
                    )));
                }
            }
        }
        Ok(parsed)
    }

    fn parse_claim(
        item: &serde_json::Map<String, Value>,
        index: usize,
        available_evidence_ids: &HashSet<i64>,
    ) -> DomainResult<ClaimProposal> {
        let expected = ["kind", "statement", "evidence_ids", "confidence"];
        if item.len() != expected.len() || !expected.iter().all(|k| item.contains_key(*k)) {
            return Err(DomainError::ProposalValidation(format!(
                "Proposal {index} has unexpected or missing fields"
            )));
        }

        let statement = Self::bounded_text(&item["statement"], "statement", 2_000)?;
        let raw_ids = item["evidence_ids"].as_array().ok_or_else(|| {
            DomainError::ProposalValidation("Claim proposal must cite evidence_ids".into())
        })?;
        if raw_ids.is_empty() {
            return Err(DomainError::ProposalValidation(
                "Claim proposal must cite evidence_ids".into(),
            ));
        }

        let mut evidence_ids = Vec::with_capacity(raw_ids.len());
        let mut seen = HashSet::with_capacity(raw_ids.len());
        for raw_id in raw_ids {
            let id = Self::parse_evidence_id(raw_id, available_evidence_ids)?;
            if !seen.insert(id) {
                return Err(DomainError::ProposalValidation(
                    "Claim proposal contains duplicate evidence_ids".into(),
                ));
            }
            evidence_ids.push(id);
        }

        let conf_val = &item["confidence"];
        if conf_val.is_boolean() {
            return Err(DomainError::ProposalValidation(
                "confidence must be numeric".into(),
            ));
        }
        let confidence = conf_val
            .as_f64()
            .ok_or_else(|| DomainError::ProposalValidation("confidence must be numeric".into()))?;
        if !confidence.is_finite() || !(0.0..=1.0).contains(&confidence) {
            return Err(DomainError::ProposalValidation(
                "confidence must be between 0 and 1".into(),
            ));
        }

        Ok(ClaimProposal {
            statement,
            evidence_ids,
            confidence,
        })
    }

    fn parse_research(
        item: &serde_json::Map<String, Value>,
        index: usize,
        available_evidence_ids: &HashSet<i64>,
    ) -> DomainResult<ResearchEvidenceProposal> {
        let expected = ["kind", "evidence_id", "rationale"];
        if item.len() != expected.len() || !expected.iter().all(|k| item.contains_key(*k)) {
            return Err(DomainError::ProposalValidation(format!(
                "Proposal {index} has unexpected or missing fields"
            )));
        }
        let evidence_id = Self::parse_evidence_id(&item["evidence_id"], available_evidence_ids)?;
        let rationale = Self::bounded_text(&item["rationale"], "rationale", 1_000)?;
        Ok(ResearchEvidenceProposal {
            evidence_id,
            rationale,
        })
    }

    fn bounded_text(value: &Value, label: &str, maximum: usize) -> DomainResult<String> {
        let s = value.as_str().ok_or_else(|| {
            DomainError::ProposalValidation(format!("{label} must be non-empty text"))
        })?;
        let normalized = s.trim();
        if normalized.is_empty() {
            return Err(DomainError::ProposalValidation(format!(
                "{label} must be non-empty text"
            )));
        }
        if normalized.chars().count() > maximum {
            return Err(DomainError::ProposalValidation(format!(
                "{label} is too long"
            )));
        }
        Ok(normalized.to_owned())
    }

    fn parse_evidence_id(
        value: &Value,
        available_evidence_ids: &HashSet<i64>,
    ) -> DomainResult<i64> {
        if value.is_boolean() || !value.is_i64() {
            return Err(DomainError::ProposalValidation(
                "Evidence id must be a positive integer".into(),
            ));
        }
        let id = value.as_i64().unwrap_or(0);
        if id <= 0 {
            return Err(DomainError::ProposalValidation(
                "Evidence id must be a positive integer".into(),
            ));
        }
        if !available_evidence_ids.contains(&id) {
            return Err(DomainError::ProposalValidation(
                "Model proposal references unavailable evidence".into(),
            ));
        }
        Ok(id)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ReviewProposal {
    pub token: String,
    pub investigation_id: i64,
    pub proposal: ModelProposal,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReviewedResearchRequest {
    pub investigation_id: i64,
    pub evidence_id: i64,
}

/// Owns ephemeral opaque one-use tokens for model proposals awaiting explicit human review.
#[derive(Debug, Default)]
pub struct ProposalReviewRegistry {
    proposals: HashMap<String, ReviewProposal>,
    tokens_by_investigation: HashMap<i64, HashSet<String>>,
}

impl ProposalReviewRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register(
        &mut self,
        investigation_id: i64,
        proposals: Vec<ModelProposal>,
    ) -> DomainResult<Vec<ReviewProposal>> {
        if investigation_id <= 0 {
            return Err(DomainError::Validation(
                "Investigation id must be positive".into(),
            ));
        }
        self.invalidate_investigation(investigation_id);

        let mut registered = Vec::with_capacity(proposals.len());
        let mut tokens = HashSet::with_capacity(proposals.len());
        for proposal in proposals {
            let token = self.new_token();
            let reviewed = ReviewProposal {
                token: token.clone(),
                investigation_id,
                proposal,
            };
            self.proposals.insert(token.clone(), reviewed.clone());
            tokens.insert(token);
            registered.push(reviewed);
        }
        if !tokens.is_empty() {
            self.tokens_by_investigation
                .insert(investigation_id, tokens);
        }
        Ok(registered)
    }

    pub fn peek_claim(&self, token: &str) -> DomainResult<(String, i64, ClaimProposal)> {
        let (norm, reviewed) = self.require_reviewed(token)?;
        match &reviewed.proposal {
            ModelProposal::Claim(claim) => Ok((norm, reviewed.investigation_id, claim.clone())),
            ModelProposal::ResearchEvidence(_) => Err(DomainError::Validation(
                "Only claim proposals can be accepted as claims".into(),
            )),
        }
    }

    pub fn consume(&mut self, token: &str) {
        if let Some(removed) = self.proposals.remove(token)
            && let Some(set) = self
                .tokens_by_investigation
                .get_mut(&removed.investigation_id)
        {
            set.remove(token);
            if set.is_empty() {
                self.tokens_by_investigation
                    .remove(&removed.investigation_id);
            }
        }
    }

    pub fn take_research(
        &mut self,
        token: &str,
        approved_by_user: bool,
    ) -> DomainResult<ReviewedResearchRequest> {
        let (norm, reviewed) = self.require_reviewed(token)?;
        let evidence_id = match &reviewed.proposal {
            ModelProposal::ResearchEvidence(res) => res.evidence_id,
            ModelProposal::Claim(_) => {
                return Err(DomainError::Validation(
                    "Only research proposals can be accepted for research".into(),
                ));
            }
        };
        if !approved_by_user {
            return Err(DomainError::Permission(
                "Model research requires explicit user review and approval".into(),
            ));
        }
        let req = ReviewedResearchRequest {
            investigation_id: reviewed.investigation_id,
            evidence_id,
        };
        self.consume(&norm);
        Ok(req)
    }

    pub fn discard(&mut self, token: &str) -> DomainResult<()> {
        let (norm, _) = self.require_reviewed(token)?;
        self.consume(&norm);
        Ok(())
    }

    pub fn invalidate_investigation(&mut self, investigation_id: i64) {
        if let Some(tokens) = self.tokens_by_investigation.remove(&investigation_id) {
            for token in tokens {
                self.proposals.remove(&token);
            }
        }
    }

    fn require_reviewed(&self, token: &str) -> DomainResult<(String, &ReviewProposal)> {
        let normalized = token.trim();
        if normalized.is_empty() {
            return Err(DomainError::Validation("Proposal token is required".into()));
        }
        let Some(reviewed) = self.proposals.get(normalized) else {
            return Err(DomainError::NotFound(
                "Proposal token is unknown, expired, or already used".into(),
            ));
        };
        Ok((normalized.to_owned(), reviewed))
    }

    fn new_token(&self) -> String {
        let mut buf = [0u8; 24];
        loop {
            rand::rngs::OsRng.fill_bytes(&mut buf);
            let token = URL_SAFE_NO_PAD.encode(buf);
            if !self.proposals.contains_key(&token) {
                return token;
            }
        }
    }
}
