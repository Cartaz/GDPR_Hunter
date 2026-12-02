use serde::{Deserialize, Serialize};

use crate::case::Case;
use crate::identity::{Identifier, Identity};
use crate::rights::{CaseRight, ErasureGround, RightsPolicy};
use crate::target::Target;
use crate::{DomainError, DomainResult};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RequestPreview {
    pub case_id: i64,
    pub recipient_name: String,
    pub recipient_email: Option<String>,
    pub subject: String,
    pub body: String,
    pub legal_basis: String,
    pub identifier_ids: Vec<i64>,
    pub erasure_ground: Option<ErasureGround>,
}

/// Deterministic GDPR request text composer (Articles 12, 15, 17, 19, 21).
#[derive(Debug, Default, Clone, Copy)]
pub struct RequestComposer;

impl RequestComposer {
    pub fn compose(
        case: &Case,
        identity: &Identity,
        target: &Target,
        erasure_ground: Option<ErasureGround>,
        disclosed_identifiers: &[Identifier],
    ) -> DomainResult<RequestPreview> {
        let display_name = identity
            .display_name
            .as_deref()
            .map(str::trim)
            .unwrap_or("");
        if display_name.is_empty() {
            return Err(DomainError::Validation(
                "Set a display name before composing a GDPR request".into(),
            ));
        }

        let policy = RightsPolicy::get(case.right)?;

        let (subject, body) = match case.right {
            CaseRight::AccessProvenance => {
                Self::reject_unused_erasure_ground(erasure_ground)?;
                (
                    format!("GDPR Article 15 access request — {display_name}"),
                    Self::access_body(display_name, &target.name, disclosed_identifiers),
                )
            }
            CaseRight::Erasure => {
                let Some(ground_enum) = erasure_ground else {
                    return Err(DomainError::Validation(
                        "Select the Article 17 ground before previewing an erasure request".into(),
                    ));
                };
                let ground = RightsPolicy::get_erasure_ground(ground_enum);
                (
                    format!("GDPR Article 17 erasure request — {display_name}"),
                    Self::erasure_body(
                        display_name,
                        &target.name,
                        ground.article,
                        ground.summary,
                        disclosed_identifiers,
                    ),
                )
            }
            CaseRight::DirectMarketingObjection => {
                Self::reject_unused_erasure_ground(erasure_ground)?;
                (
                    format!("GDPR Article 21 direct marketing objection — {display_name}"),
                    Self::direct_marketing_body(display_name, &target.name, disclosed_identifiers),
                )
            }
            CaseRight::Unspecified => {
                return Err(DomainError::Validation(
                    "Legacy case has no supported GDPR request composition".into(),
                ));
            }
        };

        let mut identifier_ids: Vec<i64> = disclosed_identifiers.iter().map(|i| i.id).collect();
        identifier_ids.sort_unstable();

        Ok(RequestPreview {
            case_id: case.id,
            recipient_name: target.name.clone(),
            recipient_email: target.privacy_email.clone(),
            subject,
            body,
            legal_basis: policy.article.to_owned(),
            identifier_ids,
            erasure_ground,
        })
    }

    fn reject_unused_erasure_ground(erasure_ground: Option<ErasureGround>) -> DomainResult<()> {
        if erasure_ground.is_some() {
            return Err(DomainError::Validation(
                "Article 17 erasure grounds apply only to erasure cases".into(),
            ));
        }
        Ok(())
    }

    fn access_body(
        display_name: &str,
        target_name: &str,
        disclosed_identifiers: &[Identifier],
    ) -> String {
        let mut lines = vec![
            format!("Dear {target_name} Privacy Team,"),
            String::new(),
            format!(
                "My name is {display_name}. I am exercising my right of access under Article 15 GDPR."
            ),
            String::new(),
        ];
        lines.extend(Self::identifier_disclosure_lines(disclosed_identifiers));
        lines.extend([
            "Please confirm whether you process personal data concerning me. If you do, please provide:".into(),
            "- a copy of the personal data undergoing processing;".into(),
            "- the purposes of the processing and the categories of personal data concerned;".into(),
            "- the recipients or categories of recipients, including relevant third-country or international-organisation recipients;".into(),
            "- the envisaged retention period, or the criteria used to determine it;".into(),
            "- information about my rights to rectification, erasure, restriction and objection, and my right to lodge a complaint with a supervisory authority;".into(),
            "- where the data were not collected from me, any available information about their source;".into(),
            "- where applicable, meaningful information about automated decision-making, including relevant profiling, its logic, significance and envisaged consequences;".into(),
            "- where applicable, information about appropriate safeguards for transfers to a third country or international organisation.".into(),
            String::new(),
            "Please provide the response and copy in a commonly used electronic form where applicable.".into(),
            String::new(),
            Self::common_closing(display_name),
        ]);
        lines.join("\n")
    }

    fn erasure_body(
        display_name: &str,
        target_name: &str,
        ground_article: &str,
        ground_summary: &str,
        disclosed_identifiers: &[Identifier],
    ) -> String {
        let mut lines = vec![
            format!("Dear {target_name} Privacy Team,"),
            String::new(),
            format!(
                "My name is {display_name}. I am exercising my right to erasure under Article 17 GDPR."
            ),
            String::new(),
        ];
        lines.extend(Self::identifier_disclosure_lines(disclosed_identifiers));
        lines.extend([
            format!("The ground I rely on is {ground_article}: {ground_summary}"),
            String::new(),
            "Please erase the personal data concerning me without undue delay where the conditions of Article 17 are met and confirm the action taken.".into(),
            "If you rely on an exception under Article 17(3), please identify the applicable legal basis and explain why it applies to the processing concerned.".into(),
            "Where Article 19 applies, please also take the required steps regarding recipients of the data.".into(),
            String::new(),
            Self::common_closing(display_name),
        ]);
        lines.join("\n")
    }

    fn direct_marketing_body(
        display_name: &str,
        target_name: &str,
        disclosed_identifiers: &[Identifier],
    ) -> String {
        let mut lines = vec![
            format!("Dear {target_name} Privacy Team,"),
            String::new(),
            format!(
                "My name is {display_name}. Pursuant to Article 21(2) GDPR, I object to the processing of personal data concerning me for direct marketing purposes, including profiling to the extent that it is related to such direct marketing."
            ),
            String::new(),
        ];
        lines.extend(Self::identifier_disclosure_lines(disclosed_identifiers));
        lines.extend([
            "Under Article 21(3), please stop processing my personal data for those direct-marketing purposes and confirm that this objection has been recorded and applied.".into(),
            String::new(),
            Self::common_closing(display_name),
        ]);
        lines.join("\n")
    }

    fn identifier_disclosure_lines(identifiers: &[Identifier]) -> Vec<String> {
        if identifiers.is_empty() {
            return Vec::new();
        }
        let mut lines = vec![
            "To help you locate the relevant records, I choose to disclose the following identifiers for this request:".into(),
        ];
        for identifier in identifiers {
            let kind = identifier.kind.title_case_label();
            let label = identifier
                .label
                .as_deref()
                .map(collapse_whitespace)
                .unwrap_or_default();
            let value = collapse_whitespace(&identifier.value);
            let description = if label.is_empty() {
                kind.to_owned()
            } else {
                format!("{kind} ({label})")
            };
            lines.push(format!("- {description}: {value}"));
        }
        lines.push(
            "Please use these identifiers only as needed to identify the records relevant to this request.".into(),
        );
        lines.push(String::new());
        lines
    }

    fn common_closing(display_name: &str) -> String {
        format!(
            "Please respond without undue delay and in any event within one month of receipt, subject to Article 12(3) GDPR.\n\
If you decide not to act on this request, please provide the reasons and the information required by Article 12(4).\n\
If you have reasonable doubts about my identity, please request only the additional information necessary to confirm it in accordance with Article 12(6).\n\n\
Kind regards,\n{display_name}"
        )
    }
}

fn collapse_whitespace(input: &str) -> String {
    input.split_whitespace().collect::<Vec<_>>().join(" ")
}
