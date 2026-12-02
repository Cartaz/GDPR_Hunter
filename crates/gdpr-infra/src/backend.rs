//! Unified application backend coordinating all GDPR Hunter services, persistence,
//! egress auditing, research, model analysis, and lazy decryption.

use std::collections::HashSet;
use std::sync::{Arc, Mutex};

use chrono::NaiveDate;
use gdpr_core::DomainError;
use gdpr_core::analyzer::ArtifactAnalyzer;
use gdpr_core::case::{
    Case, CaseDeadlineSnapshot, CaseEvent, CaseStatus, validate_case_transition,
};
use gdpr_core::composer::{RequestComposer, RequestPreview};
use gdpr_core::deadline::{
    DeadlineEngine, DeadlineSchedule, ExtensionNoticeAssessment, HolidayCalendarProvider,
};
use gdpr_core::egress::{EgressPolicy, OutboundActor, OutboundIntent};
use gdpr_core::identity::{
    Identifier, IdentifierKind, Identity, normalize_identifier_input,
    select_identifiers_for_disclosure,
};
use gdpr_core::inference::{
    MAX_CONTEXT_CHARS, MAX_EVIDENCE_ITEMS, MODEL_ANALYSIS_SYSTEM_PROMPT, ModelProposalParser,
    ProposalReviewRegistry, ReviewProposal, ReviewedResearchRequest,
};
use gdpr_core::investigation::{
    Artifact, ArtifactKind, ArtifactRole, Claim, ClaimProvenance, ClaimStatus, Evidence,
    EvidenceKind, EvidenceProvenance, EvidenceRelation, Investigation, InvestigationStatus,
    MAX_ARTIFACT_BYTES, validate_claim_transition, validate_confidence,
    validate_investigation_transition,
};
use gdpr_core::network_policy::DnsResolver;
use gdpr_core::outbound::{
    ApprovedOutboundRequest, ApprovedOutboundRequestSummary, CaseSubmissionBinding,
    DeliveryAttemptResult, DeliveryEvent, DeliveryEventType,
};
use gdpr_core::response::{
    CaseResponse, CaseResponseSummary, ResponseChannel, validate_response_input,
};
use gdpr_core::rights::{CaseRight, ErasureGround, RightsPolicy};
use gdpr_core::target::{Target, validate_target_input};
use gdpr_core::timestamp::{parse_iso_date, utc_now_iso};
use serde_json::json;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::artifact_store::ArtifactStore;
use crate::database::Database;
use crate::inference_client::{HttpInferenceService, InferenceClient};
use crate::mail_handoff::{MailClientHandoff, SystemMailClientHandoff};
use crate::paths::AppPaths;
use crate::repositories::{
    ApprovedOutboundRequestRepository, CaseRepository, CaseResponseRepository,
    DeliveryEventRepository, IdentityRepository, InvestigationRepository, NewEvidenceRow,
    OutboundAuditRepository, TargetRepository,
};
use crate::research::{PinnedReqwestTransport, ResearchService};
use crate::secret_store::{SecretBackend, SecretStore};
use crate::sensitive_store::SensitiveStore;
use crate::settings::{AppSettings, SettingsStore};
use crate::{InfraError, InfraResult};

type EvidenceDedupKey = (
    Option<i64>,
    EvidenceKind,
    EvidenceProvenance,
    Option<String>,
    Option<String>,
);
type ResearchFingerprint = (EvidenceProvenance, Option<String>, Option<String>);

/// Non-content bootstrap snapshot loaded at startup (lazy decryption invariant:
/// never includes decrypted `case_responses` or `approved_outbound_requests` bodies!).
#[derive(Debug, Clone)]
pub struct BootstrapState {
    pub identity: Identity,
    pub identifiers: Vec<Identifier>,
    pub targets: Vec<Target>,
    pub cases: Vec<Case>,
    pub approved_requests: Vec<ApprovedOutboundRequestSummary>,
    pub delivery_events: Vec<DeliveryEvent>,
    pub submission_bindings: Vec<CaseSubmissionBinding>,
    pub investigations: Vec<Investigation>,
}

#[derive(Debug, Clone)]
pub struct InvestigationDetail {
    pub investigation: Investigation,
    pub artifacts: Vec<Artifact>,
    pub evidence: Vec<Evidence>,
    pub claims: Vec<Claim>,
}

pub struct GdprBackend {
    pub paths: AppPaths,
    pub db: Arc<Database>,
    pub sensitive: Arc<SensitiveStore>,
    pub identity_repo: IdentityRepository,
    pub target_repo: TargetRepository,
    pub case_repo: CaseRepository,
    pub approved_repo: ApprovedOutboundRequestRepository,
    pub delivery_repo: DeliveryEventRepository,
    pub response_repo: CaseResponseRepository,
    pub investigation_repo: InvestigationRepository,
    pub audit_repo: OutboundAuditRepository,
    pub artifact_store: ArtifactStore,
    pub holiday_provider: HolidayCalendarProvider,
    pub mail_client: Arc<dyn MailClientHandoff>,
    pub inference_client: Arc<dyn InferenceClient>,
    pub inference_model: String,
    pub proposal_registry: Mutex<ProposalReviewRegistry>,
}

impl GdprBackend {
    /// Production bootstrap from XDG paths + secret backend.
    /// Enforces the hard-fail `ExistingArchiveKeyMissing` guard BEFORE opening/migrating SQLite!
    pub fn open_with_secrets<B: SecretBackend>(
        paths: AppPaths,
        secret_store: &SecretStore<B>,
    ) -> InfraResult<(Self, AppSettings)> {
        let mut settings = SettingsStore::new(paths.settings_path()).load();
        let archive_exists = paths.archive_exists();
        let master_key = secret_store.get_or_create_master_key(!archive_exists)?;
        paths.ensure_dirs()?;

        let sensitive = Arc::new(SensitiveStore::new(master_key));
        let db = Arc::new(Database::open(paths.database_path())?);
        db.initialize()?;

        let endpoint = settings.validated_inference_endpoint();
        let inference_client: Arc<dyn InferenceClient> =
            Arc::new(HttpInferenceService::new(endpoint)?);

        let backend = Self::from_parts(
            paths,
            db,
            sensitive,
            HolidayCalendarProvider::with_default_calendars(),
            Arc::new(SystemMailClientHandoff),
            inference_client,
            settings.inference_model.clone(),
        );
        Ok((backend, settings))
    }

    pub fn from_parts(
        paths: AppPaths,
        db: Arc<Database>,
        sensitive: Arc<SensitiveStore>,
        holiday_provider: HolidayCalendarProvider,
        mail_client: Arc<dyn MailClientHandoff>,
        inference_client: Arc<dyn InferenceClient>,
        inference_model: String,
    ) -> Self {
        let artifact_store = ArtifactStore::new(paths.artifacts_dir(), Arc::clone(&sensitive));
        Self {
            paths,
            identity_repo: IdentityRepository::new(Arc::clone(&db), Arc::clone(&sensitive)),
            target_repo: TargetRepository::new(Arc::clone(&db)),
            case_repo: CaseRepository::new(Arc::clone(&db)),
            approved_repo: ApprovedOutboundRequestRepository::new(
                Arc::clone(&db),
                Arc::clone(&sensitive),
            ),
            delivery_repo: DeliveryEventRepository::new(Arc::clone(&db)),
            response_repo: CaseResponseRepository::new(Arc::clone(&db), Arc::clone(&sensitive)),
            investigation_repo: InvestigationRepository::new(
                Arc::clone(&db),
                Arc::clone(&sensitive),
            ),
            audit_repo: OutboundAuditRepository::new(Arc::clone(&db), Arc::clone(&sensitive)),
            db,
            sensitive,
            artifact_store,
            holiday_provider,
            mail_client,
            inference_client,
            inference_model,
            proposal_registry: Mutex::new(ProposalReviewRegistry::new()),
        }
    }

    pub fn load_bootstrap_state(&self) -> InfraResult<BootstrapState> {
        let identity = self.identity_repo.get_or_create_identity()?;
        let identifiers = self.identity_repo.list_identifiers(identity.id)?;
        let targets = self.target_repo.list_all()?;
        let cases = self.case_repo.list_all()?;
        let approved_requests = self.approved_repo.list_summaries()?;
        let delivery_events = self.delivery_repo.list_latest_events()?;
        let submission_bindings = self.case_repo.list_submission_bindings()?;
        let investigations = self.investigation_repo.list_investigations()?;
        Ok(BootstrapState {
            identity,
            identifiers,
            targets,
            cases,
            approved_requests,
            delivery_events,
            submission_bindings,
            investigations,
        })
    }

    // --- Identity ---

    pub fn set_display_name(&self, display_name: Option<&str>) -> InfraResult<Identity> {
        let identity = self.identity_repo.get_or_create_identity()?;
        let normalized = display_name.map(str::trim).filter(|s| !s.is_empty());
        self.identity_repo.set_display_name(identity.id, normalized)
    }

    pub fn add_identifier(
        &self,
        kind: IdentifierKind,
        value: &str,
        label: Option<&str>,
    ) -> InfraResult<Identifier> {
        let (norm_val, norm_lbl) = normalize_identifier_input(value, label)?;
        let identity = self.identity_repo.get_or_create_identity()?;
        self.identity_repo
            .add_identifier(identity.id, kind, &norm_val, norm_lbl.as_deref())
    }

    // --- Targets ---

    pub fn create_target(
        &self,
        name: &str,
        domain: Option<&str>,
        privacy_email: Option<&str>,
    ) -> InfraResult<Target> {
        let norm = validate_target_input(name, domain, privacy_email)?;
        self.target_repo.create(
            &norm.name,
            norm.domain.as_deref(),
            norm.privacy_email.as_deref(),
        )
    }

    pub fn get_target(&self, target_id: i64) -> InfraResult<Target> {
        self.target_repo
            .get(target_id)?
            .ok_or_else(|| InfraError::Domain(DomainError::NotFound("Target not found".into())))
    }

    // --- Cases & Deadlines ---

    pub fn create_case(&self, target_id: i64, right: CaseRight) -> InfraResult<Case> {
        RightsPolicy::get(right)?;
        let target = self.get_target(target_id)?;
        let identity = self.identity_repo.get_or_create_identity()?;
        self.case_repo.create(identity.id, target.id, right)
    }

    pub fn get_case(&self, case_id: i64) -> InfraResult<Case> {
        self.case_repo
            .get(case_id)?
            .ok_or_else(|| InfraError::Domain(DomainError::NotFound("Case not found".into())))
    }

    pub fn preview_case_request(
        &self,
        case_id: i64,
        erasure_ground: Option<ErasureGround>,
        identifier_ids: &[i64],
    ) -> InfraResult<RequestPreview> {
        let case = self.get_case(case_id)?;
        let identity = self.identity_repo.get_or_create_identity()?;
        let target = self.get_target(case.target_id)?;
        let available = self.identity_repo.list_identifiers(identity.id)?;
        let disclosed = select_identifiers_for_disclosure(&available, identifier_ids)?;
        Ok(RequestComposer::compose(
            &case,
            &identity,
            &target,
            erasure_ground,
            &disclosed,
        )?)
    }

    pub fn approve_case_request(
        &self,
        case_id: i64,
        erasure_ground: Option<ErasureGround>,
        identifier_ids: &[i64],
        approved_by_user: bool,
    ) -> InfraResult<ApprovedOutboundRequest> {
        if !approved_by_user {
            return Err(InfraError::Domain(DomainError::Permission(
                "Outbound request approval requires explicit user approval".into(),
            )));
        }
        let case = self.get_case(case_id)?;
        if case.status != CaseStatus::Draft {
            return Err(InfraError::Domain(DomainError::Validation(
                "Only a draft case can create a new approved outbound payload".into(),
            )));
        }
        let preview = self.preview_case_request(case_id, erasure_ground, identifier_ids)?;
        let Some(recipient_email) = preview.recipient_email else {
            return Err(InfraError::Domain(DomainError::Validation(
                "Set a target privacy email before approving an outbound request".into(),
            )));
        };
        let now = utc_now_iso();
        self.approved_repo.create(
            case_id,
            &preview.recipient_name,
            &recipient_email,
            &preview.subject,
            &preview.body,
            &preview.legal_basis,
            &preview.identifier_ids,
            erasure_ground,
            &now,
        )
    }

    pub fn get_approved_request(&self, request_id: i64) -> InfraResult<ApprovedOutboundRequest> {
        self.approved_repo.get(request_id)?.ok_or_else(|| {
            InfraError::Domain(DomainError::NotFound(
                "Approved outbound request not found".into(),
            ))
        })
    }

    pub fn handoff_approved_request(
        &self,
        approved_request_id: i64,
        approved_by_user: bool,
    ) -> InfraResult<DeliveryAttemptResult> {
        if !approved_by_user {
            return Err(InfraError::Domain(DomainError::Permission(
                "Mail-client handoff requires explicit user approval".into(),
            )));
        }
        if approved_request_id <= 0 {
            return Err(InfraError::Domain(DomainError::Validation(
                "Approved request id must be positive".into(),
            )));
        }
        let request = self.get_approved_request(approved_request_id)?;
        let case = self.get_case(request.case_id)?;
        if case.status != CaseStatus::Draft {
            return Err(InfraError::Domain(DomainError::Validation(
                "Only a draft case can hand off an approved request".into(),
            )));
        }

        let egress = EgressPolicy::new(Some(&self.audit_repo));
        egress.require_allowed(&OutboundIntent {
            operation: "SYSTEM_MAIL_CLIENT_HANDOFF".into(),
            destination: request.recipient_email.clone(),
            data_class: "APPROVED_GDPR_REQUEST".into(),
            approved_by_user: true,
            actor: OutboundActor::User,
        })?;

        let attempt_id = Uuid::new_v4().simple().to_string();
        self.delivery_repo.record(
            &attempt_id,
            approved_request_id,
            DeliveryEventType::HandoffRequested,
            &utc_now_iso(),
        )?;

        let accepted = match self.mail_client.open_message(
            &request.recipient_email,
            &request.subject,
            &request.body,
        ) {
            Ok(ok) => ok,
            Err(err) => {
                let _ = self.delivery_repo.record(
                    &attempt_id,
                    approved_request_id,
                    DeliveryEventType::HandoffRejected,
                    &utc_now_iso(),
                );
                return Err(err);
            }
        };

        let terminal = if accepted {
            DeliveryEventType::HandoffAccepted
        } else {
            DeliveryEventType::HandoffRejected
        };
        self.delivery_repo
            .record(&attempt_id, approved_request_id, terminal, &utc_now_iso())?;

        Ok(DeliveryAttemptResult {
            attempt_id,
            approved_request_id,
            accepted,
        })
    }

    pub fn submit_case(
        &self,
        case_id: i64,
        approved_request_id: i64,
        received_on: NaiveDate,
        jurisdiction_code: &str,
        confirmed_by_user: bool,
    ) -> InfraResult<Case> {
        if !confirmed_by_user {
            return Err(InfraError::Domain(DomainError::Permission(
                "Recording a sent payload requires explicit user confirmation".into(),
            )));
        }
        if approved_request_id <= 0 {
            return Err(InfraError::Domain(DomainError::Validation(
                "Approved request id must be positive".into(),
            )));
        }
        let case = self.get_case(case_id)?;
        if case.right == CaseRight::Unspecified {
            return Err(InfraError::Domain(DomainError::Validation(
                "Legacy case must be recreated with a GDPR right before submission".into(),
            )));
        }
        validate_case_transition(case.status, CaseStatus::AwaitingResponse)?;

        let (_initial_nom, extended_nom) = DeadlineEngine::nominal_due_dates(received_on);
        let start = NaiveDate::from_ymd_opt(received_on.year(), 1, 1).unwrap_or(received_on);
        let end = NaiveDate::from_ymd_opt(extended_nom.year(), 12, 31).unwrap_or(extended_nom);
        let cal_snap = self
            .holiday_provider
            .snapshot(jurisdiction_code, start, end)?;
        let schedule = DeadlineEngine::calculate(
            received_on,
            Some(&cal_snap.holidays),
            Some(cal_snap.complete),
        );
        let snapshot = CaseDeadlineSnapshot {
            jurisdiction_code: cal_snap.jurisdiction_code,
            initial_due_on: schedule.initial_due_on,
            extended_due_on: schedule.extended_due_on,
            holiday_dates: cal_snap.holidays.into_iter().collect(),
            holiday_source: cal_snap.source,
            holiday_calendar_complete: cal_snap.complete,
        };
        self.case_repo.submit(
            case_id,
            case.status,
            approved_request_id,
            received_on,
            &snapshot,
        )
    }

    pub fn record_case_extension(&self, case_id: i64, notified_on: NaiveDate) -> InfraResult<Case> {
        let case = self.get_case(case_id)?;
        let Some(ref received_str) = case.received_on else {
            return Err(InfraError::Domain(DomainError::Validation(
                "Only a submitted case awaiting response can record an extension".into(),
            )));
        };
        if case.status != CaseStatus::AwaitingResponse {
            return Err(InfraError::Domain(DomainError::Validation(
                "Only a submitted case awaiting response can record an extension".into(),
            )));
        }
        if case.extension_notified_on.is_some() {
            return Err(InfraError::Domain(DomainError::Validation(
                "An extension has already been recorded".into(),
            )));
        }
        let received_on = parse_iso_date(received_str)?;
        if notified_on < received_on {
            return Err(InfraError::Domain(DomainError::Validation(
                "Extension notice cannot precede the recorded request receipt date".into(),
            )));
        }
        let schedule = self
            .deadline_for(&case)?
            .ok_or_else(|| InfraError::Schema("Submitted case has no deadline inputs".into()))?;
        if DeadlineEngine::assess_extension_notice(notified_on, schedule)
            == ExtensionNoticeAssessment::Late
        {
            return Err(InfraError::Domain(DomainError::Validation(
                "Extension notice was not recorded within the initial one-month deadline".into(),
            )));
        }
        self.case_repo.record_extension(case_id, notified_on)
    }

    pub fn transition_case(&self, case_id: i64, target_status: CaseStatus) -> InfraResult<Case> {
        if target_status == CaseStatus::AwaitingResponse {
            return Err(InfraError::Domain(DomainError::Validation(
                "Submit the case to enter AWAITING_RESPONSE".into(),
            )));
        }
        let case = self.get_case(case_id)?;
        validate_case_transition(case.status, target_status)?;
        self.case_repo
            .transition(case_id, case.status, target_status)
    }

    pub fn list_case_timeline(&self, case_id: i64) -> InfraResult<Vec<CaseEvent>> {
        self.get_case(case_id)?;
        self.case_repo.list_events(case_id)
    }

    pub fn deadline_for(&self, case: &Case) -> InfraResult<Option<DeadlineSchedule>> {
        let Some(ref received_str) = case.received_on else {
            return Ok(None);
        };
        let received_on = parse_iso_date(received_str)?;
        if let Some(ref snap) = case.deadline_snapshot {
            return Ok(Some(DeadlineSchedule {
                received_on,
                initial_due_on: snap.initial_due_on,
                extended_due_on: snap.extended_due_on,
                public_holiday_review_required: snap.public_holiday_review_required(),
            }));
        }
        Ok(Some(DeadlineEngine::calculate(received_on, None, None)))
    }

    pub fn effective_deadline_for(&self, case: &Case) -> InfraResult<Option<NaiveDate>> {
        let Some(schedule) = self.deadline_for(case)? else {
            return Ok(None);
        };
        if let Some(ref ext_str) = case.extension_notified_on {
            let ext_date = parse_iso_date(ext_str)?;
            if DeadlineEngine::assess_extension_notice(ext_date, schedule)
                == ExtensionNoticeAssessment::Timely
            {
                return Ok(Some(schedule.extended_due_on));
            }
        }
        Ok(Some(schedule.initial_due_on))
    }

    // --- Responses (M21) ---

    #[allow(clippy::too_many_arguments)]
    pub fn record_case_response(
        &self,
        case_id: i64,
        channel: ResponseChannel,
        received_on: NaiveDate,
        sender: Option<&str>,
        subject: Option<&str>,
        body: &str,
        confirmed_by_user: bool,
    ) -> InfraResult<CaseResponse> {
        if !confirmed_by_user {
            return Err(InfraError::Domain(DomainError::Permission(
                "Recording a controller response requires explicit user confirmation".into(),
            )));
        }
        if case_id <= 0 {
            return Err(InfraError::Domain(DomainError::Validation(
                "Case id must be positive".into(),
            )));
        }
        let case = self.get_case(case_id)?;
        let Some(ref case_received_str) = case.received_on else {
            return Err(InfraError::Domain(DomainError::Validation(
                "Only a submitted case awaiting response can record a controller response".into(),
            )));
        };
        if case.status != CaseStatus::AWAITING_RESPONSE_ALIAS() {
            return Err(InfraError::Domain(DomainError::Validation(
                "Only a submitted case awaiting response can record a controller response".into(),
            )));
        }
        if received_on < parse_iso_date(case_received_str)? {
            return Err(InfraError::Domain(DomainError::Validation(
                "Controller response cannot precede the recorded request receipt date".into(),
            )));
        }
        let norm = validate_response_input(sender, subject, body)?;
        self.response_repo.create(
            case_id,
            channel,
            received_on,
            norm.sender.as_deref(),
            norm.subject.as_deref(),
            &norm.body,
        )
    }

    pub fn list_case_responses(&self, case_id: i64) -> InfraResult<Vec<CaseResponseSummary>> {
        if case_id <= 0 {
            return Err(InfraError::Domain(DomainError::Validation(
                "Case id must be positive".into(),
            )));
        }
        self.get_case(case_id)?;
        self.response_repo.list_summaries(case_id)
    }

    pub fn get_case_response(&self, response_id: i64) -> InfraResult<CaseResponse> {
        if response_id <= 0 {
            return Err(InfraError::Domain(DomainError::Validation(
                "Response id must be positive".into(),
            )));
        }
        self.response_repo.get(response_id)?.ok_or_else(|| {
            InfraError::Domain(DomainError::NotFound("Case response not found".into()))
        })
    }

    // --- Investigations, Artifacts, Evidence, Claims ---

    pub fn create_investigation(&self, title: Option<&str>) -> InfraResult<Investigation> {
        let identity = self.identity_repo.get_or_create_identity()?;
        let normalized = title.map(str::trim).filter(|s| !s.is_empty());
        self.investigation_repo
            .create_investigation(identity.id, normalized)
    }

    pub fn get_investigation_detail(
        &self,
        investigation_id: i64,
    ) -> InfraResult<InvestigationDetail> {
        let investigation = self.require_investigation(investigation_id)?;
        let artifacts = self.investigation_repo.list_artifacts(investigation_id)?;
        let evidence = self.investigation_repo.list_evidence(investigation_id)?;
        let claims = self.investigation_repo.list_claims(investigation_id)?;
        Ok(InvestigationDetail {
            investigation,
            artifacts,
            evidence,
            claims,
        })
    }

    pub fn transition_investigation(
        &self,
        investigation_id: i64,
        target: InvestigationStatus,
    ) -> InfraResult<Investigation> {
        let inv = self.require_investigation(investigation_id)?;
        validate_investigation_transition(inv.status, target)?;
        self.investigation_repo
            .transition_investigation(investigation_id, inv.status, target)
    }

    pub fn import_artifact(
        &self,
        investigation_id: i64,
        kind: ArtifactKind,
        role: ArtifactRole,
        media_type: &str,
        payload: &[u8],
    ) -> InfraResult<Artifact> {
        self.require_investigation(investigation_id)?;
        if payload.is_empty() {
            return Err(InfraError::Domain(DomainError::Validation(
                "Artifact payload cannot be empty".into(),
            )));
        }
        if payload.len() > MAX_ARTIFACT_BYTES {
            return Err(InfraError::Domain(DomainError::Validation(
                "Artifact exceeds the current size limit".into(),
            )));
        }
        let norm_media = media_type.trim().to_ascii_lowercase();
        if norm_media.is_empty() {
            return Err(InfraError::Domain(DomainError::Validation(
                "Artifact media type is required".into(),
            )));
        }
        let storage_key = self.artifact_store.store(payload)?;
        match self.investigation_repo.add_artifact_metadata(
            investigation_id,
            &storage_key,
            kind,
            &norm_media,
            payload,
            role,
        ) {
            Ok(art) => Ok(art),
            Err(err) => {
                let _ = self.artifact_store.delete(&storage_key);
                Err(err)
            }
        }
    }

    pub fn analyze_artifact(
        &self,
        investigation_id: i64,
        artifact_id: i64,
    ) -> InfraResult<Vec<Evidence>> {
        self.require_investigation(investigation_id)?;
        let artifacts = self.investigation_repo.list_artifacts(investigation_id)?;
        let Some(artifact) = artifacts.into_iter().find(|a| a.id == artifact_id) else {
            return Err(InfraError::Domain(DomainError::NotFound(
                "Artifact is not attached to this investigation".into(),
            )));
        };
        let payload = self.artifact_store.read(&artifact.storage_key)?;
        let findings = ArtifactAnalyzer::analyze(artifact.kind, &payload);
        let existing: HashSet<EvidenceDedupKey> = self
            .investigation_repo
            .list_evidence(investigation_id)?
            .into_iter()
            .map(|e| {
                (
                    e.artifact_id,
                    e.kind,
                    e.provenance,
                    e.value,
                    e.source_locator,
                )
            })
            .collect();

        let mut to_insert = Vec::new();
        for c in findings {
            let key = (
                Some(artifact_id),
                c.kind,
                c.provenance,
                Some(c.value.clone()),
                Some(c.source_locator.clone()),
            );
            if !existing.contains(&key) {
                to_insert.push(NewEvidenceRow {
                    kind: c.kind,
                    provenance: c.provenance,
                    value: Some(c.value),
                    source_locator: Some(c.source_locator),
                });
            }
        }
        self.investigation_repo
            .add_evidence_batch(investigation_id, artifact_id, &to_insert)
    }

    pub fn add_user_evidence(
        &self,
        investigation_id: i64,
        artifact_id: Option<i64>,
        value: Option<&str>,
        source_locator: Option<&str>,
    ) -> InfraResult<Evidence> {
        self.require_investigation(investigation_id)?;
        let norm_val = value.map(str::trim).filter(|s| !s.is_empty());
        let norm_loc = source_locator.map(str::trim).filter(|s| !s.is_empty());
        if norm_val.is_none() && norm_loc.is_none() {
            return Err(InfraError::Domain(DomainError::Validation(
                "Evidence requires a value or source locator".into(),
            )));
        }
        self.investigation_repo.add_evidence(
            investigation_id,
            artifact_id,
            EvidenceKind::Observation,
            EvidenceProvenance::UserStatement,
            norm_val,
            norm_loc,
        )
    }

    pub fn create_claim(
        &self,
        investigation_id: i64,
        statement: &str,
        provenance: ClaimProvenance,
        confidence: Option<f64>,
    ) -> InfraResult<Claim> {
        self.require_investigation(investigation_id)?;
        let normalized = statement.trim();
        if normalized.is_empty() {
            return Err(InfraError::Domain(DomainError::Validation(
                "Claim statement is required".into(),
            )));
        }
        if let Some(c) = confidence {
            validate_confidence(c)?;
        }
        self.investigation_repo
            .create_claim(investigation_id, normalized, provenance, confidence)
    }

    pub fn attach_evidence(
        &self,
        claim_id: i64,
        evidence_id: i64,
        relation: EvidenceRelation,
    ) -> InfraResult<()> {
        self.investigation_repo
            .attach_evidence(claim_id, evidence_id, relation)
    }

    pub fn transition_claim(&self, claim_id: i64, target: ClaimStatus) -> InfraResult<Claim> {
        let claim = self
            .investigation_repo
            .get_claim(claim_id)?
            .ok_or_else(|| {
                InfraError::Domain(DomainError::NotFound("Claim does not exist".into()))
            })?;
        validate_claim_transition(claim.status, target)?;
        let supporting = self
            .investigation_repo
            .supporting_evidence_count(claim_id)?;
        if target == ClaimStatus::Supported && supporting < 1 {
            return Err(InfraError::Domain(DomainError::Validation(
                "Supported claims require supporting evidence".into(),
            )));
        }
        if matches!(target, ClaimStatus::Corroborated | ClaimStatus::Verified) && supporting < 2 {
            return Err(InfraError::Domain(DomainError::Validation(
                "Corroborated or verified claims require at least two supporting evidence items"
                    .into(),
            )));
        }
        self.investigation_repo
            .update_claim_status(claim_id, claim.status, target)
    }

    // --- Bounded Public Research (atomic per document) ---

    pub async fn research_artifact_urls<R: DnsResolver>(
        &self,
        investigation_id: i64,
        artifact_id: i64,
        approved_by_user: bool,
        research_service: &ResearchService<R>,
        cancel: CancellationToken,
    ) -> InfraResult<Vec<Evidence>> {
        self.require_investigation(investigation_id)?;
        if cancel.is_cancelled() {
            return Err(InfraError::Cancelled);
        }
        let source_evidence: Vec<Evidence> = self
            .investigation_repo
            .list_evidence(investigation_id)?
            .into_iter()
            .filter(|e| {
                e.artifact_id == Some(artifact_id)
                    && e.provenance == EvidenceProvenance::DeterministicAnalysis
                    && e.value.as_deref().is_some_and(is_http_url)
            })
            .collect();
        if source_evidence.is_empty() {
            return Err(InfraError::Domain(DomainError::Validation(
                "Analyze the artifact before researching its public URLs".into(),
            )));
        }

        let mut existing = self.research_fingerprints(investigation_id)?;
        let mut created = Vec::new();
        for source in &source_evidence {
            let chunk = self
                .research_url_evidence(
                    investigation_id,
                    source,
                    &mut existing,
                    approved_by_user,
                    OutboundActor::User,
                    research_service,
                    cancel.clone(),
                )
                .await?;
            created.extend(chunk);
        }
        Ok(created)
    }

    pub async fn research_model_evidence<R: DnsResolver>(
        &self,
        investigation_id: i64,
        evidence_id: i64,
        approved_by_user: bool,
        research_service: &ResearchService<R>,
        cancel: CancellationToken,
    ) -> InfraResult<Vec<Evidence>> {
        self.require_investigation(investigation_id)?;
        if cancel.is_cancelled() {
            return Err(InfraError::Cancelled);
        }
        if evidence_id <= 0 {
            return Err(InfraError::Domain(DomainError::Validation(
                "Evidence id must be positive".into(),
            )));
        }
        let source = self
            .investigation_repo
            .list_evidence(investigation_id)?
            .into_iter()
            .find(|e| e.id == evidence_id)
            .ok_or_else(|| {
                InfraError::Domain(DomainError::NotFound(
                    "Evidence is not attached to this investigation".into(),
                ))
            })?;
        let mut existing = self.research_fingerprints(investigation_id)?;
        self.research_url_evidence(
            investigation_id,
            &source,
            &mut existing,
            approved_by_user,
            OutboundActor::Model,
            research_service,
            cancel,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn research_url_evidence<R: DnsResolver>(
        &self,
        investigation_id: i64,
        source: &Evidence,
        existing: &mut HashSet<ResearchFingerprint>,
        approved_by_user: bool,
        actor: OutboundActor,
        research_service: &ResearchService<R>,
        cancel: CancellationToken,
    ) -> InfraResult<Vec<Evidence>> {
        if cancel.is_cancelled() {
            return Err(InfraError::Cancelled);
        }
        let Some(source_url) = source.value.as_deref().filter(|u| is_http_url(u)) else {
            return Err(InfraError::Domain(DomainError::Validation(
                "Research Evidence must contain an HTTP(S) URL".into(),
            )));
        };
        let marker = format!("research.request:{source_url}");
        let fingerprint = (
            EvidenceProvenance::RemoteDocument,
            Some(source_url.to_owned()),
            Some(marker.clone()),
        );
        if existing.contains(&fingerprint) {
            return Ok(Vec::new());
        }

        let egress = EgressPolicy::new(Some(&self.audit_repo));
        egress.require_allowed(&OutboundIntent {
            operation: "PUBLIC_RESEARCH_FETCH".into(),
            destination: source_url.to_owned(),
            data_class: "PUBLIC_OR_OBSERVED_URL".into(),
            approved_by_user,
            actor,
        })?;

        let document = research_service
            .fetch_public_document(source_url, cancel.clone())
            .await?;

        if cancel.is_cancelled() {
            return Err(InfraError::Cancelled);
        }

        if document.body.is_empty() {
            return Err(InfraError::Research(
                "Fetched remote document is empty".into(),
            ));
        }

        let storage_key = self.artifact_store.store(&document.body)?;

        let mut rows = vec![NewEvidenceRow {
            kind: EvidenceKind::Observation,
            provenance: EvidenceProvenance::RemoteDocument,
            value: Some(source_url.to_owned()),
            source_locator: Some(marker),
        }];
        for (idx, hop) in document.redirects.iter().enumerate() {
            rows.push(NewEvidenceRow {
                kind: EvidenceKind::Observation,
                provenance: EvidenceProvenance::RemoteDocument,
                value: Some(format!(
                    "{} {} -> {}",
                    hop.status, hop.source_url, hop.destination_url
                )),
                source_locator: Some(format!("research.redirect[{idx}]")),
            });
        }
        rows.push(NewEvidenceRow {
            kind: EvidenceKind::Observation,
            provenance: EvidenceProvenance::RemoteDocument,
            value: Some(document.final_url.clone()),
            source_locator: Some("research.final_url".into()),
        });
        for finding in ArtifactAnalyzer::analyze(ArtifactKind::Text, &document.body) {
            rows.push(NewEvidenceRow {
                kind: finding.kind,
                provenance: finding.provenance,
                value: Some(finding.value),
                source_locator: Some(finding.source_locator),
            });
        }

        match self.investigation_repo.record_research_unit(
            investigation_id,
            &storage_key,
            &document.content_type,
            &document.body,
            &rows,
        ) {
            Ok((_artifact, created)) => {
                existing.insert(fingerprint);
                Ok(created)
            }
            Err(err) => {
                let _ = self.artifact_store.delete(&storage_key);
                Err(err)
            }
        }
    }

    pub fn default_research_service() -> ResearchService {
        ResearchService::new(Default::default(), Arc::new(PinnedReqwestTransport))
    }

    // --- Bounded Model Analysis & Opaque One-Use Proposal Review ---

    pub async fn analyze_investigation_with_model(
        &self,
        investigation_id: i64,
        approved_by_user: bool,
        cancel: CancellationToken,
    ) -> InfraResult<Vec<ReviewProposal>> {
        self.require_investigation(investigation_id)?;
        let evidence = self.investigation_repo.list_evidence(investigation_id)?;
        if evidence.is_empty() {
            return Err(InfraError::Domain(DomainError::Validation(
                "Model analysis requires existing evidence".into(),
            )));
        }
        if evidence.len() > MAX_EVIDENCE_ITEMS {
            return Err(InfraError::Domain(DomainError::Validation(
                "Investigation has too many evidence items for one model analysis".into(),
            )));
        }
        let available_ids: HashSet<i64> = evidence.iter().map(|e| e.id).collect();
        let rows: Vec<_> = evidence
            .iter()
            .map(|e| {
                json!({
                    "id": e.id,
                    "kind": e.kind.as_str(),
                    "provenance": e.provenance.as_str(),
                    "value": e.value,
                    "source_locator": e.source_locator,
                })
            })
            .collect();
        let user_prompt = serde_json::to_string(&json!({
            "investigation_id": investigation_id,
            "evidence": rows,
        }))
        .map_err(|e| InfraError::Inference(e.to_string()))?;

        if user_prompt.chars().count() > MAX_CONTEXT_CHARS {
            return Err(InfraError::Domain(DomainError::Validation(
                "Investigation evidence exceeds the model-analysis context limit".into(),
            )));
        }

        let egress = EgressPolicy::new(Some(&self.audit_repo));
        egress.require_allowed(&OutboundIntent {
            operation: "MODEL_INFERENCE".into(),
            destination: self.inference_client.destination().to_owned(),
            data_class: "INVESTIGATION_EVIDENCE".into(),
            approved_by_user,
            actor: OutboundActor::User,
        })?;

        let raw_payload = self
            .inference_client
            .complete_json(
                &self.inference_model,
                MODEL_ANALYSIS_SYSTEM_PROMPT,
                &user_prompt,
                cancel,
            )
            .await?;

        let proposals = ModelProposalParser::parse(&raw_payload, &available_ids)?;
        let mut reg = self
            .proposal_registry
            .lock()
            .map_err(|_| InfraError::Schema("Proposal registry mutex poisoned".into()))?;
        Ok(reg.register(investigation_id, proposals)?)
    }

    pub fn accept_model_claim_proposal(
        &self,
        token: &str,
        approved_by_user: bool,
    ) -> InfraResult<Claim> {
        let (norm_token, investigation_id, proposal) = {
            let reg = self
                .proposal_registry
                .lock()
                .map_err(|_| InfraError::Schema("Proposal registry mutex poisoned".into()))?;
            reg.peek_claim(token)?
        };
        if !approved_by_user {
            return Err(InfraError::Domain(DomainError::Permission(
                "Model claim requires explicit user review and approval".into(),
            )));
        }
        self.require_investigation(investigation_id)?;
        let normalized_stmt = proposal.statement.trim();
        if normalized_stmt.is_empty() {
            return Err(InfraError::Domain(DomainError::Validation(
                "Model claim statement is required".into(),
            )));
        }
        validate_confidence(proposal.confidence)?;
        let claim = self
            .investigation_repo
            .create_model_claim_with_supporting_evidence(
                investigation_id,
                normalized_stmt,
                proposal.confidence,
                &proposal.evidence_ids,
            )?;
        let mut reg = self
            .proposal_registry
            .lock()
            .map_err(|_| InfraError::Schema("Proposal registry mutex poisoned".into()))?;
        reg.consume(&norm_token);
        Ok(claim)
    }

    pub fn take_model_research_proposal(
        &self,
        token: &str,
        approved_by_user: bool,
    ) -> InfraResult<ReviewedResearchRequest> {
        let mut reg = self
            .proposal_registry
            .lock()
            .map_err(|_| InfraError::Schema("Proposal registry mutex poisoned".into()))?;
        Ok(reg.take_research(token, approved_by_user)?)
    }

    pub fn discard_model_proposal(&self, token: &str) -> InfraResult<()> {
        let mut reg = self
            .proposal_registry
            .lock()
            .map_err(|_| InfraError::Schema("Proposal registry mutex poisoned".into()))?;
        Ok(reg.discard(token)?)
    }

    fn require_investigation(&self, investigation_id: i64) -> InfraResult<Investigation> {
        self.investigation_repo
            .get_investigation(investigation_id)?
            .ok_or_else(|| {
                InfraError::Domain(DomainError::NotFound("Investigation does not exist".into()))
            })
    }

    fn research_fingerprints(
        &self,
        investigation_id: i64,
    ) -> InfraResult<HashSet<ResearchFingerprint>> {
        Ok(self
            .investigation_repo
            .list_evidence(investigation_id)?
            .into_iter()
            .map(|e| (e.provenance, e.value, e.source_locator))
            .collect())
    }
}

fn is_http_url(s: &str) -> bool {
    let lower = s.to_ascii_lowercase();
    lower.starts_with("http://") || lower.starts_with("https://")
}

trait CaseStatusExt {
    #[allow(non_snake_case)]
    fn AWAITING_RESPONSE_ALIAS() -> Self;
}

impl CaseStatusExt for CaseStatus {
    fn AWAITING_RESPONSE_ALIAS() -> Self {
        CaseStatus::AwaitingResponse
    }
}

use chrono::Datelike;
