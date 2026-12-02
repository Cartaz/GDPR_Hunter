use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::{DomainError, DomainResult};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum CaseRight {
    Unspecified,
    AccessProvenance,
    Erasure,
    DirectMarketingObjection,
}

impl CaseRight {
    pub const SUPPORTED: [Self; 3] = [
        Self::AccessProvenance,
        Self::Erasure,
        Self::DirectMarketingObjection,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Unspecified => "UNSPECIFIED",
            Self::AccessProvenance => "ACCESS_PROVENANCE",
            Self::Erasure => "ERASURE",
            Self::DirectMarketingObjection => "DIRECT_MARKETING_OBJECTION",
        }
    }

    pub fn display_option(self) -> String {
        match RightsPolicy::get(self) {
            Ok(p) => format!("{} · {}", p.article, p.title),
            Err(_) => "Legacy unspecified case".into(),
        }
    }
}

impl fmt::Display for CaseRight {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.display_option())
    }
}

impl FromStr for CaseRight {
    type Err = DomainError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "UNSPECIFIED" => Ok(Self::Unspecified),
            "ACCESS_PROVENANCE" => Ok(Self::AccessProvenance),
            "ERASURE" => Ok(Self::Erasure),
            "DIRECT_MARKETING_OBJECTION" => Ok(Self::DirectMarketingObjection),
            _ => Err(DomainError::Validation("Unsupported GDPR right".into())),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ErasureGround {
    NoLongerNecessary,
    ConsentWithdrawn,
    Objection,
    UnlawfulProcessing,
    LegalObligation,
    ChildInformationSocietyServices,
}

impl ErasureGround {
    pub const ALL: [Self; 6] = [
        Self::NoLongerNecessary,
        Self::ConsentWithdrawn,
        Self::Objection,
        Self::UnlawfulProcessing,
        Self::LegalObligation,
        Self::ChildInformationSocietyServices,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::NoLongerNecessary => "NO_LONGER_NECESSARY",
            Self::ConsentWithdrawn => "CONSENT_WITHDRAWN",
            Self::Objection => "OBJECTION",
            Self::UnlawfulProcessing => "UNLAWFUL_PROCESSING",
            Self::LegalObligation => "LEGAL_OBLIGATION",
            Self::ChildInformationSocietyServices => "CHILD_INFORMATION_SOCIETY_SERVICES",
        }
    }

    pub fn display_option(self) -> String {
        let p = RightsPolicy::get_erasure_ground(self);
        format!("{} · {}", p.article, p.title)
    }
}

impl fmt::Display for ErasureGround {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.display_option())
    }
}

impl FromStr for ErasureGround {
    type Err = DomainError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "NO_LONGER_NECESSARY" => Ok(Self::NoLongerNecessary),
            "CONSENT_WITHDRAWN" => Ok(Self::ConsentWithdrawn),
            "OBJECTION" => Ok(Self::Objection),
            "UNLAWFUL_PROCESSING" => Ok(Self::UnlawfulProcessing),
            "LEGAL_OBLIGATION" => Ok(Self::LegalObligation),
            "CHILD_INFORMATION_SOCIETY_SERVICES" => Ok(Self::ChildInformationSocietyServices),
            _ => Err(DomainError::Validation(
                "Unsupported Article 17 erasure ground".into(),
            )),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ErasureGroundPolicy {
    pub ground: ErasureGround,
    pub article: &'static str,
    pub title: &'static str,
    pub summary: &'static str,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RightPolicy {
    pub right: CaseRight,
    pub article: &'static str,
    pub title: &'static str,
    pub summary: &'static str,
    pub request_points: &'static [&'static str],
    pub requires_case_specific_ground: bool,
}

pub struct RightsPolicy;

const ACCESS_POLICY: RightPolicy = RightPolicy {
    right: CaseRight::AccessProvenance,
    article: "Article 15",
    title: "Access and provenance",
    summary: "Request access to personal data and, where the data were not collected from the data subject, available information about their source.",
    request_points: &[
        "confirmation whether personal data are processed",
        "access to the personal data",
        "purposes and categories of processing",
        "recipients or categories of recipients",
        "available information about the source when data were not collected from the data subject",
    ],
    requires_case_specific_ground: false,
};

const ERASURE_POLICY: RightPolicy = RightPolicy {
    right: CaseRight::Erasure,
    article: "Article 17",
    title: "Erasure",
    summary: "Request erasure where at least one Article 17 ground applies; statutory exceptions may permit continued processing.",
    request_points: &[
        "identify the personal data to erase",
        "record the applicable erasure ground",
        "request confirmation of action taken",
    ],
    requires_case_specific_ground: true,
};

const MARKETING_POLICY: RightPolicy = RightPolicy {
    right: CaseRight::DirectMarketingObjection,
    article: "Article 21(2)-(3)",
    title: "Direct marketing objection",
    summary: "Object to processing for direct marketing; after such an objection, the personal data must no longer be processed for those purposes.",
    request_points: &[
        "object to processing for direct marketing",
        "include related profiling where applicable",
        "request confirmation that direct-marketing processing has stopped",
    ],
    requires_case_specific_ground: false,
};

const ERASURE_GROUNDS: [ErasureGroundPolicy; 6] = [
    ErasureGroundPolicy {
        ground: ErasureGround::NoLongerNecessary,
        article: "Article 17(1)(a)",
        title: "No longer necessary",
        summary: "The personal data are no longer necessary for the purposes for which they were collected or otherwise processed.",
    },
    ErasureGroundPolicy {
        ground: ErasureGround::ConsentWithdrawn,
        article: "Article 17(1)(b)",
        title: "Consent withdrawn",
        summary: "Consent is withdrawn and no other legal ground for the processing applies.",
    },
    ErasureGroundPolicy {
        ground: ErasureGround::Objection,
        article: "Article 17(1)(c)",
        title: "Objection to processing",
        summary: "An Article 21 objection applies and the conditions for erasure under Article 17(1)(c) are met.",
    },
    ErasureGroundPolicy {
        ground: ErasureGround::UnlawfulProcessing,
        article: "Article 17(1)(d)",
        title: "Unlawful processing",
        summary: "The personal data have been unlawfully processed.",
    },
    ErasureGroundPolicy {
        ground: ErasureGround::LegalObligation,
        article: "Article 17(1)(e)",
        title: "Legal obligation to erase",
        summary: "The personal data must be erased to comply with an applicable Union or Member State legal obligation.",
    },
    ErasureGroundPolicy {
        ground: ErasureGround::ChildInformationSocietyServices,
        article: "Article 17(1)(f)",
        title: "Child information-society services",
        summary: "The personal data were collected in relation to the offer of information-society services referred to in Article 8(1).",
    },
];

impl RightsPolicy {
    pub fn get(right: CaseRight) -> DomainResult<&'static RightPolicy> {
        match right {
            CaseRight::Unspecified => Err(DomainError::Validation(
                "Legacy case has no GDPR right assigned".into(),
            )),
            CaseRight::AccessProvenance => Ok(&ACCESS_POLICY),
            CaseRight::Erasure => Ok(&ERASURE_POLICY),
            CaseRight::DirectMarketingObjection => Ok(&MARKETING_POLICY),
        }
    }

    pub fn supported() -> &'static [RightPolicy] {
        const ALL: [RightPolicy; 3] = [ACCESS_POLICY, ERASURE_POLICY, MARKETING_POLICY];
        &ALL
    }

    pub fn get_erasure_ground(ground: ErasureGround) -> &'static ErasureGroundPolicy {
        match ground {
            ErasureGround::NoLongerNecessary => &ERASURE_GROUNDS[0],
            ErasureGround::ConsentWithdrawn => &ERASURE_GROUNDS[1],
            ErasureGround::Objection => &ERASURE_GROUNDS[2],
            ErasureGround::UnlawfulProcessing => &ERASURE_GROUNDS[3],
            ErasureGround::LegalObligation => &ERASURE_GROUNDS[4],
            ErasureGround::ChildInformationSocietyServices => &ERASURE_GROUNDS[5],
        }
    }

    pub fn erasure_grounds() -> &'static [ErasureGroundPolicy] {
        &ERASURE_GROUNDS
    }
}
