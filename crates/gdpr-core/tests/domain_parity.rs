use std::collections::{BTreeSet, HashSet};
use std::net::IpAddr;

use chrono::NaiveDate;
use serde_json::json;

use gdpr_core::DomainError;
use gdpr_core::analyzer::ArtifactAnalyzer;
use gdpr_core::case::{Case, CaseStatus, validate_case_transition};
use gdpr_core::composer::RequestComposer;
use gdpr_core::deadline::{
    DeadlineEngine, ExtensionNoticeAssessment, HolidayCalendarProvider, ItalianHolidayCalendar,
    JurisdictionHolidayCalendar, normalize_jurisdiction_code,
};
use gdpr_core::egress::{EgressDecision, EgressPolicy, OutboundActor, OutboundIntent};
use gdpr_core::identity::{
    Identifier, IdentifierKind, Identity, select_identifiers_for_disclosure,
};
use gdpr_core::inference::{
    ClaimProposal, InferenceEndpoint, InferenceLocation, ModelProposal, ModelProposalParser,
    ProposalReviewRegistry, ResearchEvidenceProposal,
};
use gdpr_core::investigation::{
    ArtifactKind, ClaimStatus, EvidenceProvenance, InvestigationStatus, validate_claim_transition,
    validate_investigation_transition,
};
use gdpr_core::network_policy::{DnsResolver, NetworkPolicy, is_global_ip};
use gdpr_core::outbound::build_mailto_url;
use gdpr_core::rights::{CaseRight, ErasureGround, RightsPolicy};
use gdpr_core::target::{Target, validate_target_input};
use gdpr_core::timestamp::parse_utc_timestamp;

struct StaticResolver(Vec<IpAddr>);

impl DnsResolver for StaticResolver {
    fn resolve(&self, _hostname: &str, _port: u16) -> Result<Vec<IpAddr>, String> {
        Ok(self.0.clone())
    }
}

#[test]
fn italian_calendar_2026_holidays_and_incomplete_flag() {
    let cal = ItalianHolidayCalendar;
    let h2026 = cal.holidays(2026);
    assert!(h2026.contains(&NaiveDate::from_ymd_opt(2026, 4, 6).unwrap())); // Easter Monday
    assert!(h2026.contains(&NaiveDate::from_ymd_opt(2026, 6, 2).unwrap()));
    assert!(h2026.contains(&NaiveDate::from_ymd_opt(2026, 10, 4).unwrap()));
    assert!(h2026.contains(&NaiveDate::from_ymd_opt(2026, 12, 8).unwrap()));
    let h2025 = cal.holidays(2025);
    assert!(!h2025.contains(&NaiveDate::from_ymd_opt(2025, 10, 4).unwrap()));
    assert!(!cal.complete());
    assert!(cal.source().contains("L151/2025"));
    assert!(cal.holidays(2000).is_empty());
}

#[test]
fn holiday_provider_never_fabricates_unsupported_jurisdiction() {
    let provider = HolidayCalendarProvider::with_default_calendars();
    let snap = provider
        .snapshot(
            "de",
            NaiveDate::from_ymd_opt(2026, 1, 1).unwrap(),
            NaiveDate::from_ymd_opt(2026, 12, 31).unwrap(),
        )
        .unwrap();
    assert_eq!(snap.jurisdiction_code, "DE");
    assert!(snap.holidays.is_empty());
    assert_eq!(snap.source, "UNVERIFIED:DE");
    assert!(!snap.complete);
    assert!(normalize_jurisdiction_code("DEU").is_err());
    assert!(normalize_jurisdiction_code("1A").is_err());
}

#[test]
fn deadline_engine_month_clamping_weekend_and_holiday_roll() {
    let it = ItalianHolidayCalendar;
    let holidays = it.holidays(2026);
    let schedule = DeadlineEngine::calculate(
        NaiveDate::from_ymd_opt(2026, 5, 2).unwrap(),
        Some(&holidays),
        Some(false),
    );
    // 2026-06-02 is Republic Day in Italy -> rolls to 2026-06-03
    assert_eq!(
        schedule.initial_due_on,
        NaiveDate::from_ymd_opt(2026, 6, 3).unwrap()
    );
    assert!(schedule.public_holiday_review_required);

    // Jan 31 + 1 month -> Feb 28 (2026 is Sat) -> rolls to Mon Mar 2
    let jan31 = DeadlineEngine::calculate(
        NaiveDate::from_ymd_opt(2026, 1, 31).unwrap(),
        Some(&BTreeSet::new()),
        Some(true),
    );
    assert_eq!(
        jan31.initial_due_on,
        NaiveDate::from_ymd_opt(2026, 3, 2).unwrap()
    );
    assert_eq!(
        jan31.extended_due_on,
        NaiveDate::from_ymd_opt(2026, 4, 30).unwrap()
    );
    assert_eq!(
        DeadlineEngine::assess_extension_notice(
            NaiveDate::from_ymd_opt(2026, 3, 2).unwrap(),
            jan31
        ),
        ExtensionNoticeAssessment::Timely
    );
    assert_eq!(
        DeadlineEngine::assess_extension_notice(
            NaiveDate::from_ymd_opt(2026, 3, 3).unwrap(),
            jan31
        ),
        ExtensionNoticeAssessment::Late
    );

    // Incomplete calendar keeps uncertain extension in REVIEW_REQUIRED
    let incomplete = DeadlineEngine::calculate(
        NaiveDate::from_ymd_opt(2026, 1, 31).unwrap(),
        Some(&holidays),
        Some(false),
    );
    assert_eq!(
        DeadlineEngine::assess_extension_notice(
            NaiveDate::from_ymd_opt(2026, 3, 3).unwrap(),
            incomplete
        ),
        ExtensionNoticeAssessment::ReviewRequired
    );
}

#[test]
fn request_composer_all_rights_and_identifier_disclosure() {
    let identity = Identity {
        id: 1,
        display_name: Some("Alice Example".into()),
    };
    let target = Target {
        id: 1,
        name: "Example Corp".into(),
        domain: Some("example.test".into()),
        privacy_email: Some("privacy@example.test".into()),
        created_at: "2026-09-01".into(),
        updated_at: "2026-09-01".into(),
    };
    let case_art15 = Case {
        id: 1,
        identity_id: 1,
        target_id: 1,
        right: CaseRight::AccessProvenance,
        status: CaseStatus::Draft,
        created_at: "2026-09-01".into(),
        updated_at: "2026-09-01".into(),
        received_on: None,
        extension_notified_on: None,
        deadline_snapshot: None,
    };

    let p1 = RequestComposer::compose(&case_art15, &identity, &target, None, &[]).unwrap();
    let p2 = RequestComposer::compose(&case_art15, &identity, &target, None, &[]).unwrap();
    assert_eq!(p1, p2);
    assert_eq!(p1.subject, "GDPR Article 15 access request — Alice Example");
    assert_eq!(p1.legal_basis, "Article 15");
    assert!(p1.body.contains("copy of the personal data"));
    assert!(p1.body.contains("available information about their source"));
    assert!(p1.body.contains("Article 12(3)"));
    assert!(p1.body.contains("Article 12(4)"));
    assert!(p1.body.contains("Article 12(6)"));
    assert!(!p1.body.contains("disclose the following identifiers"));

    let ident = Identifier {
        id: 7,
        kind: IdentifierKind::Email,
        value: "alice@example.test".into(),
        label: Some("old account".into()),
        active: true,
    };
    let with_id =
        RequestComposer::compose(&case_art15, &identity, &target, None, &[ident]).unwrap();
    assert!(
        with_id
            .body
            .contains("- Email (old account): alice@example.test")
    );

    // All 6 erasure grounds work and are rejected on non-erasure cases
    assert_eq!(RightsPolicy::erasure_grounds().len(), 6);
    let mut case_art17 = case_art15.clone();
    case_art17.right = CaseRight::Erasure;
    assert!(RequestComposer::compose(&case_art17, &identity, &target, None, &[]).is_err());
    for ground in ErasureGround::ALL {
        let preview =
            RequestComposer::compose(&case_art17, &identity, &target, Some(ground), &[]).unwrap();
        assert_eq!(preview.legal_basis, "Article 17");
        assert!(preview.body.contains("Article 17(1)("));
        assert!(preview.body.contains("Article 17(3)"));
        assert!(preview.body.contains("Article 19"));
    }

    let mut case_art21 = case_art15.clone();
    case_art21.right = CaseRight::DirectMarketingObjection;
    let p21 = RequestComposer::compose(&case_art21, &identity, &target, None, &[]).unwrap();
    assert_eq!(p21.legal_basis, "Article 21(2)-(3)");
    assert!(p21.body.contains("Article 21(2)"));
    assert!(p21.body.contains("Article 21(3)"));
    assert!(
        RequestComposer::compose(
            &case_art21,
            &identity,
            &target,
            Some(ErasureGround::UnlawfulProcessing),
            &[]
        )
        .is_err()
    );
}

#[test]
fn mailto_rfc6068_encoding_matches_python() {
    let recipient = "privacy&tag=plus+test@example.test";
    let subject = "GDPR request — Alice + Example";
    let body = "Line one\nLine two & more? yes=1";
    let url = build_mailto_url(recipient, subject, body);
    assert!(url.starts_with("mailto:privacy%26tag%3Dplus+test@example.test?"));
    assert!(url.contains("%2B"));
    assert!(url.contains("%0D%0A"));
    assert!(url.contains("subject=GDPR%20request%20%E2%80%94%20Alice%20%2B%20Example"));
    assert!(url.contains("body=Line%20one%0D%0ALine%20two%20%26%20more%3F%20yes%3D1"));
}

#[test]
fn artifact_analyzer_sms_email_url_and_iso_date_guard() {
    let sms = ArtifactAnalyzer::analyze(
        ArtifactKind::Sms,
        b"Call +39 333 123 4567 or visit https://Lead.Example.com/path?x=1.",
    );
    let values: HashSet<&str> = sms.iter().map(|c| c.value.as_str()).collect();
    assert!(values.contains("+39 333 123 4567"));
    assert!(values.contains("https://Lead.Example.com/path?x=1"));
    assert!(values.contains("lead.example.com"));
    assert!(
        sms.iter()
            .all(|c| c.provenance == EvidenceProvenance::DeterministicAnalysis)
    );

    let iso_date =
        ArtifactAnalyzer::analyze(ArtifactKind::Text, b"Request received on 2026-08-25.");
    assert!(iso_date.is_empty());

    let file_url = ArtifactAnalyzer::analyze(ArtifactKind::Url, b"file:///home/user/private.txt");
    assert!(file_url.is_empty());

    let raw_email = b"From: Sales <sales@sender.example>\r\nReply-To: privacy@reply.example\r\nReturn-Path: <bounce@return.example>\r\nMessage-ID: <abc123@mail.example>\r\nDKIM-Signature: v=1; a=rsa-sha256; d=dkim.example; s=test; bh=x; b=y\r\nContent-Type: text/plain; charset=utf-8\r\n\r\nOpen https://track.example/campaign now.\r\n";
    let email = ArtifactAnalyzer::analyze(ArtifactKind::Email, raw_email);
    let evals: HashSet<&str> = email.iter().map(|c| c.value.as_str()).collect();
    for expected in [
        "sender.example",
        "reply.example",
        "return.example",
        "mail.example",
        "dkim.example",
        "track.example",
        "https://track.example/campaign",
    ] {
        assert!(evals.contains(expected), "missing {expected} in {evals:?}");
    }
}

#[test]
fn network_policy_ssrf_guards_and_ipv4_mapped_v6() {
    let public_ip: IpAddr = "93.184.216.34".parse().unwrap();
    let private_policy = NetworkPolicy::new(StaticResolver(vec!["127.0.0.1".parse().unwrap()]));
    assert!(
        private_policy
            .validate_public_url("https://example.test/path")
            .is_err()
    );

    let mixed_policy = NetworkPolicy::new(StaticResolver(vec![
        public_ip,
        "10.0.0.10".parse().unwrap(),
    ]));
    assert!(
        mixed_policy
            .validate_public_url("https://example.test/")
            .is_err()
    );

    let public_policy = NetworkPolicy::new(StaticResolver(vec![public_ip]));
    assert!(
        public_policy
            .validate_public_url("file:///etc/passwd")
            .is_err()
    );
    assert!(
        public_policy
            .validate_public_url("https://user:secret@example.test/")
            .is_err()
    );
    for bad in [
        "https://example.test:8443/",
        "https://example.test:80/",
        "http://example.test:443/",
    ] {
        assert!(
            public_policy.validate_public_url(bad).is_err(),
            "should reject {bad}"
        );
    }

    // Strict IP globalness checks
    assert!(is_global_ip("93.184.216.34".parse().unwrap()));
    for non_global in [
        "127.0.0.1",
        "10.0.0.1",
        "172.16.0.1",
        "192.168.1.1",
        "100.64.0.1",
        "169.254.1.1",
        "::1",
        "fc00::1",
        "fe80::1",
        "::ffff:127.0.0.1",
        "::ffff:10.0.0.1",
        "::ffff:100.64.0.5",
    ] {
        assert!(
            !is_global_ip(non_global.parse().unwrap()),
            "must reject non-global IP {non_global}"
        );
    }
}

#[test]
fn inference_endpoint_and_model_proposal_parser_guards() {
    assert!(
        InferenceEndpoint::new("http://127.0.0.1:8080", InferenceLocation::LocalProcess)
            .validate()
            .is_ok()
    );
    assert!(
        InferenceEndpoint::new("http://10.0.0.5:8080", InferenceLocation::LocalProcess)
            .validate()
            .is_err()
    );
    assert!(
        InferenceEndpoint::new(
            "http://192.168.1.50:8080",
            InferenceLocation::UserApprovedLan
        )
        .validate()
        .is_ok()
    );
    assert!(
        InferenceEndpoint::new("http://lan.local:8080", InferenceLocation::UserApprovedLan)
            .validate()
            .is_err()
    );
    assert!(
        InferenceEndpoint::new("http://api.example.com", InferenceLocation::Remote)
            .validate()
            .is_err()
    );
    assert!(
        InferenceEndpoint::new("https://api.example.com", InferenceLocation::Remote)
            .validate()
            .is_ok()
    );
    assert!(
        InferenceEndpoint::new("https://127.0.0.1", InferenceLocation::Remote)
            .validate()
            .is_err()
    );

    let avail: HashSet<i64> = [1, 2].into_iter().collect();
    let ok = ModelProposalParser::parse(
        &json!({
            "proposals": [
                {"kind": "CLAIM", "statement": "Hypothesis A", "evidence_ids": [1, 2], "confidence": 0.75},
                {"kind": "RESEARCH_EVIDENCE", "evidence_id": 1, "rationale": "Check policy"}
            ]
        }),
        &avail,
    )
    .unwrap();
    assert_eq!(ok.len(), 2);

    // Reject unknown evidence_id, extra keys, duplicate evidence_ids, out-of-range confidence
    assert!(
        ModelProposalParser::parse(
            &json!({"proposals": [{"kind": "CLAIM", "statement": "x", "evidence_ids": [99], "confidence": 0.5}]}),
            &avail
        )
        .is_err()
    );
    assert!(ModelProposalParser::parse(&json!({"proposals": [], "extra": true}), &avail).is_err());
    assert!(
        ModelProposalParser::parse(
            &json!({"proposals": [{"kind": "CLAIM", "statement": "x", "evidence_ids": [1, 1], "confidence": 0.5}]}),
            &avail
        )
        .is_err()
    );
    assert!(
        ModelProposalParser::parse(
            &json!({"proposals": [{"kind": "CLAIM", "statement": "x", "evidence_ids": [1], "confidence": 1.5}]}),
            &avail
        )
        .is_err()
    );
}

#[test]
fn proposal_review_registry_one_use_and_invalidation() {
    let mut reg = ProposalReviewRegistry::new();
    let registered = reg
        .register(
            1,
            vec![
                ModelProposal::Claim(ClaimProposal {
                    statement: "Claim".into(),
                    evidence_ids: vec![10],
                    confidence: 0.6,
                }),
                ModelProposal::ResearchEvidence(ResearchEvidenceProposal {
                    evidence_id: 10,
                    rationale: "Why".into(),
                }),
            ],
        )
        .unwrap();
    assert_eq!(registered.len(), 2);

    // Research requires explicit approval without consuming token
    assert!(matches!(
        reg.take_research(&registered[1].token, false),
        Err(DomainError::Permission(_))
    ));
    let req = reg.take_research(&registered[1].token, true).unwrap();
    assert_eq!(req.investigation_id, 1);
    assert_eq!(req.evidence_id, 10);
    // Second use fails
    assert!(matches!(
        reg.take_research(&registered[1].token, true),
        Err(DomainError::NotFound(_))
    ));

    // Re-registering invalidates previous tokens for that investigation
    let _next = reg.register(1, vec![]).unwrap();
    assert!(reg.peek_claim(&registered[0].token).is_err());
}

#[test]
fn state_machines_egress_disclosure_target_and_timestamps() {
    assert!(validate_case_transition(CaseStatus::Draft, CaseStatus::AwaitingResponse).is_ok());
    assert!(validate_case_transition(CaseStatus::Completed, CaseStatus::Draft).is_err());
    assert!(
        validate_investigation_transition(
            InvestigationStatus::Open,
            InvestigationStatus::Analysing
        )
        .is_ok()
    );
    assert!(validate_claim_transition(ClaimStatus::Rejected, ClaimStatus::Supported).is_err());

    let policy = EgressPolicy::new(None);
    let denied = OutboundIntent {
        operation: "PUBLIC_RESEARCH_FETCH".into(),
        destination: "https://example.com".into(),
        data_class: "PUBLIC_OR_OBSERVED_URL".into(),
        approved_by_user: false,
        actor: OutboundActor::User,
    };
    assert_eq!(
        policy.evaluate(&denied).unwrap(),
        EgressDecision::RequireApproval
    );
    assert!(policy.require_allowed(&denied).is_err());

    let ids = vec![
        Identifier {
            id: 2,
            kind: IdentifierKind::Email,
            value: "a@b.c".into(),
            label: None,
            active: true,
        },
        Identifier {
            id: 3,
            kind: IdentifierKind::Phone,
            value: "+39".into(),
            label: None,
            active: false,
        },
    ];
    assert_eq!(
        select_identifiers_for_disclosure(&ids, &[2]).unwrap().len(),
        1
    );
    assert!(select_identifiers_for_disclosure(&ids, &[3]).is_err());
    assert!(select_identifiers_for_disclosure(&ids, &[2, 2]).is_err());

    assert!(validate_target_input("Acme", Some("EXAMPLE.COM."), Some("p@example.com")).is_ok());
    assert!(validate_target_input("Acme", Some("not_a_domain"), None).is_err());
    assert!(validate_target_input("Acme", None, Some("bad email@example.com")).is_err());

    // Tolerant UTC timestamp parser accepts both SQLite datetime('now') and ISO-8601 Z
    assert!(parse_utc_timestamp("2026-09-01 12:34:56").is_ok());
    assert!(parse_utc_timestamp("2026-09-01T12:34:56.123456Z").is_ok());
    assert!(parse_utc_timestamp("2026-09-01T12:34:56+00:00").is_ok());
}
