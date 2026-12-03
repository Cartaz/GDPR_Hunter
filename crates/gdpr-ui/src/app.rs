//! Elm MVU application state, message handling, and pixel-faithful view for GDPR Hunter.

use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;
use std::time::Duration;

use chrono::Local;
use gdpr_core::case::{Case, CaseEvent, CaseStatus};
use gdpr_core::composer::RequestPreview;
use gdpr_core::identity::IdentifierKind;
use gdpr_core::inference::{ModelProposal, ReviewProposal};
use gdpr_core::investigation::{ArtifactKind, ArtifactRole, ClaimProvenance};
use gdpr_core::outbound::ApprovedOutboundRequestSummary;
use gdpr_core::response::{CaseResponse, CaseResponseSummary, ResponseChannel};
use gdpr_core::rights::{CaseRight, ErasureGround, RightsPolicy};
use gdpr_core::timestamp::parse_iso_date;
use gdpr_infra::InfraError;
use gdpr_infra::backend::{BootstrapState, GdprBackend, InvestigationDetail};
use gdpr_infra::paths::AppPaths;
use gdpr_infra::secret_store::{InMemorySecretBackend, OsSecretBackend, SecretStore};
use gdpr_infra::settings::{AppSettings, SettingsStore};
use iced::keyboard::{self, Key, Modifiers};
use iced::widget::{
    Column, Row, Space, checkbox, column, container, row, scrollable, stack, text, text_editor,
};
use iced::{Alignment, Element, Event, Length, Padding, Size, Subscription, Task, window};
use suite_ui::{ThemeTokens, styles, window_root};
use tokio_util::sync::CancellationToken;

use crate::widgets::{
    FONT_BOLD, FONT_EXTRABOLD, STATUS_ERROR_COLOR, action_button, badge_pill, card, eyebrow,
    inset_box, inset_record, modal_backdrop, nav_item, neu_compact_input, neu_pick,
    neu_pick_optional, neu_text_editor, neu_text_input, sidebar_rule, submit_button,
    subtle_divider,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PayloadOption {
    pub id: i64,
    pub label: String,
}

impl std::fmt::Display for PayloadOption {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.label)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ErasureGroundOption {
    None,
    Ground(ErasureGround),
}

impl std::fmt::Display for ErasureGroundOption {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::None => f.write_str("Select an Article 17 ground"),
            Self::Ground(g) => f.write_str(&g.display_option()),
        }
    }
}

#[derive(Debug, Clone)]
pub enum PendingConfirmation {
    ResearchArtifactUrls {
        investigation_id: i64,
        artifact_id: i64,
    },
    AnalyzeWithModel {
        investigation_id: i64,
    },
    AcceptModelClaim {
        investigation_id: i64,
        token: String,
    },
    ExecuteModelResearch {
        investigation_id: i64,
        token: String,
        evidence_id: i64,
    },
    ApproveRequest {
        case_id: i64,
        erasure_ground: Option<ErasureGround>,
        identifier_ids: Vec<i64>,
    },
    HandoffApprovedRequest {
        approved_request_id: i64,
    },
    SubmitCase {
        case_id: i64,
        approved_request_id: i64,
        received_on: String,
        jurisdiction: String,
    },
    RecordCaseResponse {
        case_id: i64,
    },
}

impl PendingConfirmation {
    fn title(&self) -> &'static str {
        match self {
            Self::ResearchArtifactUrls { .. } => "Confirm public research",
            Self::AnalyzeWithModel { .. } => "Confirm model analysis",
            Self::AcceptModelClaim { .. } => "Confirm model claim",
            Self::ExecuteModelResearch { .. } => "Confirm reviewed research",
            Self::ApproveRequest { .. } => "Confirm request approval",
            Self::HandoffApprovedRequest { .. } => "Confirm mail client handoff",
            Self::SubmitCase { .. } => "Confirm sent payload",
            Self::RecordCaseResponse { .. } => "Confirm response intake",
        }
    }

    fn message(&self) -> String {
        match self {
            Self::ResearchArtifactUrls { .. } => {
                "Fetch the public URLs deterministically extracted from this artifact? Network access will be restricted by the research policy.".into()
            }
            Self::AnalyzeWithModel { .. } => {
                "Send the bounded Evidence snapshot for this investigation to the configured inference endpoint and generate inert proposals for review?".into()
            }
            Self::AcceptModelClaim { .. } => {
                "Accept this model proposal as a MODEL_INFERENCE hypothesis backed by its cited Evidence?".into()
            }
            Self::ExecuteModelResearch { evidence_id, .. } => {
                format!(
                    "Research the public URL stored in Evidence #{evidence_id}? The model cannot choose or modify the destination; GDPR Hunter will resolve it from persisted Evidence and enforce network policy."
                )
            }
            Self::ApproveRequest { .. } => {
                "Persist an encrypted, immutable copy of exactly this recipient, subject and body as the user-approved outbound payload? This does not send, queue or hand off the message.".into()
            }
            Self::HandoffApprovedRequest {
                approved_request_id,
            } => {
                format!(
                    "Open approved payload #{approved_request_id} in the system mail client? GDPR Hunter will load exactly the immutable recipient, subject and body already approved. Opening the mail client is not proof that the message was sent."
                )
            }
            Self::SubmitCase {
                approved_request_id,
                received_on,
                ..
            } => {
                format!(
                    "Confirm that approved payload #{approved_request_id} was actually transmitted and that {received_on} is the controller receipt date to use for the GDPR deadline snapshot?"
                )
            }
            Self::RecordCaseResponse { .. } => {
                "Record this controller response exactly as entered? Sensitive response content will be encrypted locally. This does not classify compliance, alter the deadline, or complete the Case.".into()
            }
        }
    }
}

struct ResponseDraft {
    channel: ResponseChannel,
    received_on: String,
    sender: String,
    subject: String,
    body: text_editor::Content,
}

impl Default for ResponseDraft {
    fn default() -> Self {
        Self {
            channel: ResponseChannel::Email,
            received_on: today_iso(),
            sender: String::new(),
            subject: String::new(),
            body: text_editor::Content::new(),
        }
    }
}

#[derive(Debug, Clone)]
pub enum Message {
    // Identity
    DisplayNameChanged(String),
    SaveDisplayName,
    IdentifierKindChanged(IdentifierKind),
    IdentifierValueChanged(String),
    IdentifierLabelChanged(String),
    AddIdentifier,

    // Investigations
    InvestigationTitleChanged(String),
    CreateInvestigation,
    SelectInvestigation(i64),
    ArtifactKindChanged(ArtifactKind),
    ArtifactTextAction(text_editor::Action),
    ImportArtifact,
    AnalyzeArtifact(i64),
    AskResearchArtifact(i64),
    EvidenceValueChanged(String),
    EvidenceLocatorChanged(String),
    AddUserEvidence,
    ClaimStatementChanged(String),
    AddUserClaim,
    AskModelAnalysis,
    AskAcceptModelClaim(i64, String),
    AskExecuteModelResearch(i64, String, i64),
    DiscardModelProposal(i64, String),

    // Async background results
    ResearchFinished {
        investigation_id: i64,
        evidence_id: Option<i64>,
        result: Result<usize, String>,
    },
    ModelAnalysisFinished {
        investigation_id: i64,
        result: Result<Vec<ReviewProposal>, String>,
    },

    // Targets
    TargetNameChanged(String),
    TargetDomainChanged(String),
    TargetPrivacyEmailChanged(String),
    AddTarget,

    // Cases & Rights
    CaseRightChanged(CaseRight),
    ErasureGroundChanged(ErasureGroundOption),
    ToggleDisclosedIdentifier(i64, bool),
    JurisdictionChanged(String),
    CreateCase(i64),
    PreviewCaseRequest(i64),
    PreviewBodyAction(text_editor::Action),
    AskApproveRequest,
    AskHandoffApprovedRequest(i64),
    SubmissionPayloadChanged(i64, PayloadOption),
    SubmissionDateChanged(i64, String),
    AskSubmitCase(i64),
    ExtensionDateChanged(i64, String),
    RecordExtension(i64),
    TransitionCase(i64, CaseStatus),
    LoadTimeline(i64),

    // Inbound Responses (M21)
    OpenResponsesPanel(i64),
    ResponseChannelChanged(ResponseChannel),
    ResponseReceivedOnChanged(String),
    ResponseSenderChanged(String),
    ResponseSubjectChanged(String),
    ResponseBodyAction(text_editor::Action),
    AskRecordResponse,
    OpenResponseDetail(i64, i64),
    ResponseDetailBodyAction(text_editor::Action),

    // Confirmation modal
    ConfirmPending,
    CancelPending,

    // Lifecycle / window / signals
    WindowResized(Size),
    PersistGeometry(u64),
    RequestShutdown,
    EventOccurred(Event),
}

pub struct GdprApp {
    startup_error: Option<String>,
    backend: Option<Arc<GdprBackend>>,
    settings: AppSettings,
    settings_path: std::path::PathBuf,
    state: Option<BootstrapState>,

    // Identity inputs
    display_name_input: String,
    identifier_kind: IdentifierKind,
    identifier_value_input: String,
    identifier_label_input: String,

    // Investigation inputs & selection
    investigation_title_input: String,
    selected_investigation_id: Option<i64>,
    selected_investigation: Option<InvestigationDetail>,
    artifact_kind: ArtifactKind,
    artifact_text: text_editor::Content,
    evidence_value_input: String,
    evidence_locator_input: String,
    claim_statement_input: String,
    proposal_views: HashMap<i64, Vec<ReviewProposal>>,
    research_busy: bool,
    active_model_investigation_id: Option<i64>,
    active_cancel: Option<CancellationToken>,

    // Target inputs
    target_name_input: String,
    target_domain_input: String,
    target_email_input: String,

    // Case / Rights inputs
    selected_right: CaseRight,
    selected_erasure_ground: ErasureGroundOption,
    selected_identifier_ids: BTreeSet<i64>,
    jurisdiction_input: String,
    request_preview: Option<RequestPreview>,
    preview_body_content: text_editor::Content,
    submission_payload_by_case: HashMap<i64, i64>,
    submission_date_by_case: HashMap<i64, String>,
    extension_date_by_case: HashMap<i64, String>,

    // Timeline
    selected_timeline_case_id: Option<i64>,
    timeline_events: Vec<CaseEvent>,

    // Inbound responses (isolated per-case drafts!)
    selected_response_case_id: Option<i64>,
    response_summaries: Vec<CaseResponseSummary>,
    response_drafts: HashMap<i64, ResponseDraft>,
    selected_response: Option<CaseResponse>,
    response_detail_body: text_editor::Content,

    // Modal & status
    pending_confirmation: Option<PendingConfirmation>,
    status_message: String,
    status_is_error: bool,

    // Window geometry debounce generation
    geometry_generation: u64,
}

impl GdprApp {
    pub fn boot(memory_keyring: bool) -> (Self, Task<Message>) {
        let paths = AppPaths::default_xdg();
        let settings_path = paths.settings_path();
        let loaded_settings = SettingsStore::new(settings_path.clone()).load();

        let boot_result = if memory_keyring {
            let store = SecretStore::new(InMemorySecretBackend::new());
            GdprBackend::open_with_secrets(paths, &store)
        } else {
            let store = SecretStore::new(OsSecretBackend::new());
            GdprBackend::open_with_secrets(paths, &store)
        };

        let mut app = Self {
            startup_error: None,
            backend: None,
            settings: loaded_settings,
            settings_path,
            state: None,
            display_name_input: String::new(),
            identifier_kind: IdentifierKind::Email,
            identifier_value_input: String::new(),
            identifier_label_input: String::new(),
            investigation_title_input: String::new(),
            selected_investigation_id: None,
            selected_investigation: None,
            artifact_kind: ArtifactKind::Sms,
            artifact_text: text_editor::Content::new(),
            evidence_value_input: String::new(),
            evidence_locator_input: String::new(),
            claim_statement_input: String::new(),
            proposal_views: HashMap::new(),
            research_busy: false,
            active_model_investigation_id: None,
            active_cancel: None,
            target_name_input: String::new(),
            target_domain_input: String::new(),
            target_email_input: String::new(),
            selected_right: CaseRight::AccessProvenance,
            selected_erasure_ground: ErasureGroundOption::None,
            selected_identifier_ids: BTreeSet::new(),
            jurisdiction_input: String::new(),
            request_preview: None,
            preview_body_content: text_editor::Content::new(),
            submission_payload_by_case: HashMap::new(),
            submission_date_by_case: HashMap::new(),
            extension_date_by_case: HashMap::new(),
            selected_timeline_case_id: None,
            timeline_events: Vec::new(),
            selected_response_case_id: None,
            response_summaries: Vec::new(),
            response_drafts: HashMap::new(),
            selected_response: None,
            response_detail_body: text_editor::Content::new(),
            pending_confirmation: None,
            status_message: String::new(),
            status_is_error: false,
            geometry_generation: 0,
        };

        match boot_result {
            Ok((backend, settings)) => {
                app.settings = settings;
                match backend.load_bootstrap_state() {
                    Ok(bs) => {
                        app.display_name_input =
                            bs.identity.display_name.clone().unwrap_or_default();
                        app.state = Some(bs);
                        app.backend = Some(Arc::new(backend));
                    }
                    Err(err) => {
                        app.startup_error =
                            Some(format!("Application initialization failed: {err}"));
                    }
                }
            }
            Err(InfraError::ExistingArchiveKeyMissing) => {
                app.startup_error = Some(
                    "Existing GDPR Hunter data was found, but its encryption key is missing. \
                     Restore the original operating-system credential-store key before opening the archive. \
                     No replacement key was created and the archive was not modified."
                        .into(),
                );
            }
            Err(InfraError::SecretStoreUnavailable(msg)) => {
                app.startup_error = Some(format!(
                    "A secure operating-system credential store is required before GDPR Hunter can start. ({msg})"
                ));
            }
            Err(err) => {
                app.startup_error = Some(format!(
                    "Application initialization failed. Check the logs for details. ({err})"
                ));
            }
        }

        (app, Task::none())
    }

    pub fn initial_window_size() -> Size {
        let paths = AppPaths::default_xdg();
        let settings = SettingsStore::new(paths.settings_path()).load();
        Size::new(settings.window_width as f32, settings.window_height as f32)
    }

    pub fn title(&self) -> String {
        "GDPR Hunter".into()
    }

    pub fn theme(&self) -> iced::Theme {
        suite_ui::theme::app_theme()
    }

    pub fn subscription(&self) -> Subscription<Message> {
        let events = iced::event::listen().map(Message::EventOccurred);
        let signals = Subscription::run(posix_signal_stream);
        Subscription::batch([events, signals])
    }

    pub fn update(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::EventOccurred(Event::Keyboard(keyboard::Event::KeyPressed {
                key,
                modifiers,
                ..
            })) => {
                if modifiers.contains(Modifiers::CTRL)
                    && matches!(key.as_ref(), Key::Character("q") | Key::Character("Q"))
                {
                    return self.shutdown();
                }
                if key == Key::Named(keyboard::key::Named::Escape)
                    && self.pending_confirmation.is_some()
                {
                    self.pending_confirmation = None;
                }
                Task::none()
            }
            Message::EventOccurred(Event::Window(window::Event::Resized(size))) => {
                self.update(Message::WindowResized(size))
            }
            Message::EventOccurred(Event::Window(window::Event::CloseRequested)) => self.shutdown(),
            Message::EventOccurred(_) => Task::none(),

            Message::WindowResized(size) => {
                self.settings.window_width = (size.width.round() as u32).clamp(960, 3840);
                self.settings.window_height = (size.height.round() as u32).clamp(700, 2160);
                self.geometry_generation = self.geometry_generation.wrapping_add(1);
                let generation = self.geometry_generation;
                Task::perform(
                    async move {
                        tokio::time::sleep(Duration::from_millis(250)).await;
                        generation
                    },
                    Message::PersistGeometry,
                )
            }
            Message::PersistGeometry(generation) => {
                if generation == self.geometry_generation {
                    let _ = SettingsStore::new(self.settings_path.clone()).save(&self.settings);
                }
                Task::none()
            }
            Message::RequestShutdown => self.shutdown(),

            // --- Identity ---
            Message::DisplayNameChanged(v) => {
                self.display_name_input = v;
                Task::none()
            }
            Message::SaveDisplayName => {
                let Some(backend) = self.backend.clone() else {
                    return Task::none();
                };
                match backend.set_display_name(Some(&self.display_name_input)) {
                    Ok(identity) => {
                        if let Some(st) = &mut self.state {
                            st.identity = identity;
                        }
                        self.clear_request_preview();
                        self.set_ok("Profile saved locally.");
                    }
                    Err(e) => self.set_err(e.to_string()),
                }
                Task::none()
            }
            Message::IdentifierKindChanged(kind) => {
                self.identifier_kind = kind;
                Task::none()
            }
            Message::IdentifierValueChanged(v) => {
                self.identifier_value_input = v;
                Task::none()
            }
            Message::IdentifierLabelChanged(v) => {
                self.identifier_label_input = v;
                Task::none()
            }
            Message::AddIdentifier => {
                let Some(backend) = self.backend.clone() else {
                    return Task::none();
                };
                match backend.add_identifier(
                    self.identifier_kind,
                    &self.identifier_value_input,
                    Some(&self.identifier_label_input),
                ) {
                    Ok(ident) => {
                        if let Some(st) = &mut self.state {
                            st.identifiers.push(ident);
                        }
                        self.identifier_value_input.clear();
                        self.identifier_label_input.clear();
                        self.set_ok("Identifier encrypted and stored locally.");
                    }
                    Err(e) => self.set_err(e.to_string()),
                }
                Task::none()
            }

            // --- Investigations ---
            Message::InvestigationTitleChanged(v) => {
                self.investigation_title_input = v;
                Task::none()
            }
            Message::CreateInvestigation => {
                let Some(backend) = self.backend.clone() else {
                    return Task::none();
                };
                match backend.create_investigation(Some(&self.investigation_title_input)) {
                    Ok(inv) => {
                        let id = inv.id;
                        if let Some(st) = &mut self.state {
                            st.investigations.insert(0, inv);
                        }
                        self.investigation_title_input.clear();
                        self.reload_investigation(id);
                        self.set_ok("Investigation created locally.");
                    }
                    Err(e) => self.set_err(e.to_string()),
                }
                Task::none()
            }
            Message::SelectInvestigation(id) => {
                self.reload_investigation(id);
                Task::none()
            }
            Message::ArtifactKindChanged(kind) => {
                self.artifact_kind = kind;
                Task::none()
            }
            Message::ArtifactTextAction(action) => {
                self.artifact_text.perform(action);
                Task::none()
            }
            Message::ImportArtifact => {
                let (Some(backend), Some(inv_id)) =
                    (self.backend.clone(), self.selected_investigation_id)
                else {
                    return Task::none();
                };
                let text_payload = self.artifact_text.text();
                match backend.import_artifact(
                    inv_id,
                    self.artifact_kind,
                    ArtifactRole::Trigger,
                    "text/plain; charset=utf-8",
                    text_payload.as_bytes(),
                ) {
                    Ok(_) => {
                        self.artifact_text = text_editor::Content::new();
                        self.reload_investigation(inv_id);
                        self.set_ok("Artifact encrypted and attached.");
                    }
                    Err(e) => self.set_err(e.to_string()),
                }
                Task::none()
            }
            Message::AnalyzeArtifact(artifact_id) => {
                let (Some(backend), Some(inv_id)) =
                    (self.backend.clone(), self.selected_investigation_id)
                else {
                    return Task::none();
                };
                match backend.analyze_artifact(inv_id, artifact_id) {
                    Ok(created) => {
                        let count = created.len();
                        self.reload_investigation(inv_id);
                        if count > 0 {
                            self.set_ok(format!(
                                "{count} deterministic evidence item(s) extracted."
                            ));
                        } else {
                            self.set_ok(
                                "Artifact already fully analyzed or no supported findings found.",
                            );
                        }
                    }
                    Err(e) => self.set_err(e.to_string()),
                }
                Task::none()
            }
            Message::AskResearchArtifact(artifact_id) => {
                if !self.research_busy
                    && let Some(inv_id) = self.selected_investigation_id
                {
                    self.pending_confirmation = Some(PendingConfirmation::ResearchArtifactUrls {
                        investigation_id: inv_id,
                        artifact_id,
                    });
                }
                Task::none()
            }
            Message::EvidenceValueChanged(v) => {
                self.evidence_value_input = v;
                Task::none()
            }
            Message::EvidenceLocatorChanged(v) => {
                self.evidence_locator_input = v;
                Task::none()
            }
            Message::AddUserEvidence => {
                let (Some(backend), Some(inv_id)) =
                    (self.backend.clone(), self.selected_investigation_id)
                else {
                    return Task::none();
                };
                match backend.add_user_evidence(
                    inv_id,
                    None,
                    Some(&self.evidence_value_input),
                    Some(&self.evidence_locator_input),
                ) {
                    Ok(_) => {
                        self.evidence_value_input.clear();
                        self.evidence_locator_input.clear();
                        self.reload_investigation(inv_id);
                        self.set_ok("User-observed evidence recorded with provenance.");
                    }
                    Err(e) => self.set_err(e.to_string()),
                }
                Task::none()
            }
            Message::ClaimStatementChanged(v) => {
                self.claim_statement_input = v;
                Task::none()
            }
            Message::AddUserClaim => {
                let (Some(backend), Some(inv_id)) =
                    (self.backend.clone(), self.selected_investigation_id)
                else {
                    return Task::none();
                };
                match backend.create_claim(
                    inv_id,
                    &self.claim_statement_input,
                    ClaimProvenance::User,
                    None,
                ) {
                    Ok(_) => {
                        self.claim_statement_input.clear();
                        self.reload_investigation(inv_id);
                        self.set_ok("User hypothesis recorded.");
                    }
                    Err(e) => self.set_err(e.to_string()),
                }
                Task::none()
            }
            Message::AskModelAnalysis => {
                if self.active_model_investigation_id.is_none()
                    && let Some(inv_id) = self.selected_investigation_id
                {
                    self.pending_confirmation = Some(PendingConfirmation::AnalyzeWithModel {
                        investigation_id: inv_id,
                    });
                }
                Task::none()
            }
            Message::AskAcceptModelClaim(investigation_id, token) => {
                self.pending_confirmation = Some(PendingConfirmation::AcceptModelClaim {
                    investigation_id,
                    token,
                });
                Task::none()
            }
            Message::AskExecuteModelResearch(investigation_id, token, evidence_id) => {
                if !self.research_busy {
                    self.pending_confirmation = Some(PendingConfirmation::ExecuteModelResearch {
                        investigation_id,
                        token,
                        evidence_id,
                    });
                }
                Task::none()
            }
            Message::DiscardModelProposal(investigation_id, token) => {
                let Some(backend) = self.backend.clone() else {
                    return Task::none();
                };
                match backend.discard_model_proposal(&token) {
                    Ok(()) => {
                        self.remove_proposal_view(investigation_id, &token);
                        self.set_ok("Model proposal discarded.");
                    }
                    Err(e) => self.set_err(e.to_string()),
                }
                Task::none()
            }
            Message::ResearchFinished {
                investigation_id,
                evidence_id,
                result,
            } => {
                self.research_busy = false;
                self.active_cancel = None;
                match result {
                    Ok(count) => {
                        if let Some(eid) = evidence_id {
                            if count > 0 {
                                self.set_ok(format!(
                                    "{count} reviewed research evidence item(s) recorded from Evidence #{eid}."
                                ));
                            } else {
                                self.set_ok(format!(
                                    "Reviewed research for Evidence #{eid} completed with no new evidence."
                                ));
                            }
                        } else if count > 0 {
                            self.set_ok(format!("{count} research evidence item(s) recorded."));
                        } else {
                            self.set_ok("Research completed with no new evidence.");
                        }
                    }
                    Err(err) => self.set_err(err),
                }
                if self.selected_investigation_id == Some(investigation_id) {
                    self.reload_investigation(investigation_id);
                }
                Task::none()
            }
            Message::ModelAnalysisFinished {
                investigation_id,
                result,
            } => {
                self.active_model_investigation_id = None;
                self.active_cancel = None;
                match result {
                    Ok(proposals) => {
                        let count = proposals.len();
                        self.proposal_views.insert(investigation_id, proposals);
                        if count > 0 {
                            self.set_ok(format!("{count} model proposal(s) awaiting review."));
                        } else {
                            self.set_ok("Model analysis returned no proposals.");
                        }
                    }
                    Err(err) => self.set_err(err),
                }
                Task::none()
            }

            // --- Targets ---
            Message::TargetNameChanged(v) => {
                self.target_name_input = v;
                Task::none()
            }
            Message::TargetDomainChanged(v) => {
                self.target_domain_input = v;
                Task::none()
            }
            Message::TargetPrivacyEmailChanged(v) => {
                self.target_email_input = v;
                Task::none()
            }
            Message::AddTarget => {
                let Some(backend) = self.backend.clone() else {
                    return Task::none();
                };
                match backend.create_target(
                    &self.target_name_input,
                    Some(&self.target_domain_input),
                    Some(&self.target_email_input),
                ) {
                    Ok(_) => {
                        if let (Some(st), Ok(targets)) =
                            (&mut self.state, backend.target_repo.list_all())
                        {
                            st.targets = targets;
                        }
                        self.target_name_input.clear();
                        self.target_domain_input.clear();
                        self.target_email_input.clear();
                        self.set_ok("Target added locally.");
                    }
                    Err(e) => self.set_err(e.to_string()),
                }
                Task::none()
            }

            // --- Cases & Rights ---
            Message::CaseRightChanged(r) => {
                self.selected_right = r;
                Task::none()
            }
            Message::ErasureGroundChanged(g) => {
                self.selected_erasure_ground = g;
                self.clear_request_preview();
                Task::none()
            }
            Message::ToggleDisclosedIdentifier(id, checked) => {
                if checked {
                    self.selected_identifier_ids.insert(id);
                } else {
                    self.selected_identifier_ids.remove(&id);
                }
                self.clear_request_preview();
                Task::none()
            }
            Message::JurisdictionChanged(v) => {
                let upper: String = v.trim().to_ascii_uppercase().chars().take(2).collect();
                self.jurisdiction_input = upper;
                Task::none()
            }
            Message::CreateCase(target_id) => {
                let Some(backend) = self.backend.clone() else {
                    return Task::none();
                };
                match backend.create_case(target_id, self.selected_right) {
                    Ok(case) => {
                        if let Some(st) = &mut self.state {
                            st.cases.insert(0, case);
                        }
                        self.set_ok("Draft GDPR case created locally.");
                    }
                    Err(e) => self.set_err(e.to_string()),
                }
                Task::none()
            }
            Message::PreviewCaseRequest(case_id) => {
                let Some(backend) = self.backend.clone() else {
                    return Task::none();
                };
                let case_right = self
                    .state
                    .as_ref()
                    .and_then(|st| st.cases.iter().find(|c| c.id == case_id))
                    .map(|c| c.right);
                let ground = if case_right == Some(CaseRight::Erasure) {
                    match self.selected_erasure_ground {
                        ErasureGroundOption::Ground(g) => Some(g),
                        ErasureGroundOption::None => {
                            self.set_err(
                                "Select the Article 17 ground before previewing an erasure request.",
                            );
                            return Task::none();
                        }
                    }
                } else {
                    None
                };
                let ids: Vec<i64> = self.selected_identifier_ids.iter().copied().collect();
                match backend.preview_case_request(case_id, ground, &ids) {
                    Ok(preview) => {
                        self.preview_body_content = text_editor::Content::with_text(&preview.body);
                        self.request_preview = Some(preview);
                        self.set_ok(
                            "Deterministic request preview generated locally. Nothing has been sent.",
                        );
                    }
                    Err(e) => {
                        self.clear_request_preview();
                        self.set_err(e.to_string());
                    }
                }
                Task::none()
            }
            Message::PreviewBodyAction(action) => {
                // Read-only preview editor: allow cursor/selection/scroll, ignore edits!
                if !action.is_edit() {
                    self.preview_body_content.perform(action);
                }
                Task::none()
            }
            Message::AskApproveRequest => {
                if let Some(ref preview) = self.request_preview
                    && preview.recipient_email.is_some()
                {
                    self.pending_confirmation = Some(PendingConfirmation::ApproveRequest {
                        case_id: preview.case_id,
                        erasure_ground: preview.erasure_ground,
                        identifier_ids: preview.identifier_ids.clone(),
                    });
                }
                Task::none()
            }
            Message::AskHandoffApprovedRequest(approved_request_id) => {
                self.pending_confirmation = Some(PendingConfirmation::HandoffApprovedRequest {
                    approved_request_id,
                });
                Task::none()
            }
            Message::SubmissionPayloadChanged(case_id, opt) => {
                self.submission_payload_by_case.insert(case_id, opt.id);
                Task::none()
            }
            Message::SubmissionDateChanged(case_id, val) => {
                self.submission_date_by_case.insert(case_id, val);
                Task::none()
            }
            Message::AskSubmitCase(case_id) => {
                let jur = self.jurisdiction_input.trim().to_ascii_uppercase();
                if jur.is_empty() {
                    self.set_err(
                        "Enter the controller action jurisdiction before confirming submission.",
                    );
                    return Task::none();
                }
                let approved_request_id = self
                    .submission_payload_by_case
                    .get(&case_id)
                    .copied()
                    .or_else(|| {
                        self.state.as_ref().and_then(|st| {
                            st.approved_requests
                                .iter()
                                .find(|a| a.case_id == case_id)
                                .map(|a| a.id)
                        })
                    });
                let Some(approved_request_id) = approved_request_id else {
                    self.set_err("Approve an outbound payload before confirming submission.");
                    return Task::none();
                };
                let received_on = self
                    .submission_date_by_case
                    .get(&case_id)
                    .cloned()
                    .unwrap_or_else(today_iso);
                self.pending_confirmation = Some(PendingConfirmation::SubmitCase {
                    case_id,
                    approved_request_id,
                    received_on,
                    jurisdiction: jur,
                });
                Task::none()
            }
            Message::ExtensionDateChanged(case_id, val) => {
                self.extension_date_by_case.insert(case_id, val);
                Task::none()
            }
            Message::RecordExtension(case_id) => {
                let Some(backend) = self.backend.clone() else {
                    return Task::none();
                };
                let date_str = self
                    .extension_date_by_case
                    .get(&case_id)
                    .cloned()
                    .unwrap_or_else(today_iso);
                let notified_on = match parse_iso_date(&date_str) {
                    Ok(d) => d,
                    Err(e) => {
                        self.set_err(e.to_string());
                        return Task::none();
                    }
                };
                match backend.record_case_extension(case_id, notified_on) {
                    Ok(updated) => {
                        self.replace_case(updated);
                        self.reload_timeline(case_id);
                        self.set_ok("Extension notice recorded.");
                    }
                    Err(e) => self.set_err(e.to_string()),
                }
                Task::none()
            }
            Message::TransitionCase(case_id, target_status) => {
                let Some(backend) = self.backend.clone() else {
                    return Task::none();
                };
                match backend.transition_case(case_id, target_status) {
                    Ok(updated) => {
                        self.replace_case(updated);
                        self.reload_timeline(case_id);
                        self.set_ok(format!("Case moved to {}.", target_status.as_str()));
                    }
                    Err(e) => self.set_err(e.to_string()),
                }
                Task::none()
            }
            Message::LoadTimeline(case_id) => {
                self.reload_timeline(case_id);
                Task::none()
            }

            // --- Inbound Responses (M21) ---
            Message::OpenResponsesPanel(case_id) => {
                self.open_responses_panel(case_id);
                Task::none()
            }
            Message::ResponseChannelChanged(ch) => {
                if let Some(cid) = self.selected_response_case_id {
                    self.response_drafts.entry(cid).or_default().channel = ch;
                }
                Task::none()
            }
            Message::ResponseReceivedOnChanged(v) => {
                if let Some(cid) = self.selected_response_case_id {
                    self.response_drafts.entry(cid).or_default().received_on = v;
                }
                Task::none()
            }
            Message::ResponseSenderChanged(v) => {
                if let Some(cid) = self.selected_response_case_id {
                    self.response_drafts.entry(cid).or_default().sender = v;
                }
                Task::none()
            }
            Message::ResponseSubjectChanged(v) => {
                if let Some(cid) = self.selected_response_case_id {
                    self.response_drafts.entry(cid).or_default().subject = v;
                }
                Task::none()
            }
            Message::ResponseBodyAction(action) => {
                if let Some(cid) = self.selected_response_case_id {
                    self.response_drafts
                        .entry(cid)
                        .or_default()
                        .body
                        .perform(action);
                }
                Task::none()
            }
            Message::AskRecordResponse => {
                if let Some(case_id) = self.selected_response_case_id {
                    self.pending_confirmation =
                        Some(PendingConfirmation::RecordCaseResponse { case_id });
                }
                Task::none()
            }
            Message::OpenResponseDetail(response_id, case_id) => {
                if self.selected_response_case_id != Some(case_id) {
                    return Task::none();
                }
                let Some(backend) = self.backend.clone() else {
                    return Task::none();
                };
                match backend.get_case_response(response_id) {
                    Ok(resp) => {
                        if resp.case_id != case_id {
                            self.set_err(
                                "The selected response no longer belongs to the active Case view.",
                            );
                            return Task::none();
                        }
                        self.response_detail_body = text_editor::Content::with_text(&resp.body);
                        self.selected_response = Some(resp);
                    }
                    Err(e) => self.set_err(e.to_string()),
                }
                Task::none()
            }
            Message::ResponseDetailBodyAction(action) => {
                if !action.is_edit() {
                    self.response_detail_body.perform(action);
                }
                Task::none()
            }

            // --- Confirmation Modal ---
            Message::CancelPending => {
                self.pending_confirmation = None;
                Task::none()
            }
            Message::ConfirmPending => {
                let Some(action) = self.pending_confirmation.take() else {
                    return Task::none();
                };
                self.execute_confirmed_action(action)
            }
        }
    }

    fn execute_confirmed_action(&mut self, action: PendingConfirmation) -> Task<Message> {
        let Some(backend) = self.backend.clone() else {
            return Task::none();
        };
        match action {
            PendingConfirmation::ResearchArtifactUrls {
                investigation_id,
                artifact_id,
            } => {
                self.research_busy = true;
                let cancel = CancellationToken::new();
                self.active_cancel = Some(cancel.clone());
                self.set_ok(format!(
                    "Researching public URLs from artifact #{artifact_id}…"
                ));
                Task::perform(
                    async move {
                        let svc = GdprBackend::default_research_service();
                        backend
                            .research_artifact_urls(
                                investigation_id,
                                artifact_id,
                                true,
                                &svc,
                                cancel,
                            )
                            .await
                            .map(|ev| ev.len())
                            .map_err(|e| e.to_string())
                    },
                    move |result| Message::ResearchFinished {
                        investigation_id,
                        evidence_id: None,
                        result,
                    },
                )
            }
            PendingConfirmation::AnalyzeWithModel { investigation_id } => {
                self.active_model_investigation_id = Some(investigation_id);
                self.proposal_views.remove(&investigation_id);
                let cancel = CancellationToken::new();
                self.active_cancel = Some(cancel.clone());
                self.set_ok(format!(
                    "Generating model proposals for investigation #{investigation_id}…"
                ));
                Task::perform(
                    async move {
                        backend
                            .analyze_investigation_with_model(investigation_id, true, cancel)
                            .await
                            .map_err(|e| e.to_string())
                    },
                    move |result| Message::ModelAnalysisFinished {
                        investigation_id,
                        result,
                    },
                )
            }
            PendingConfirmation::AcceptModelClaim {
                investigation_id,
                token,
            } => {
                match backend.accept_model_claim_proposal(&token, true) {
                    Ok(_) => {
                        self.remove_proposal_view(investigation_id, &token);
                        self.reload_investigation(investigation_id);
                        self.set_ok("Reviewed model claim accepted as a hypothesis.");
                    }
                    Err(e) => self.set_err(e.to_string()),
                }
                Task::none()
            }
            PendingConfirmation::ExecuteModelResearch {
                investigation_id,
                token,
                evidence_id,
            } => match backend.take_model_research_proposal(&token, true) {
                Ok(req) => {
                    self.remove_proposal_view(investigation_id, &token);
                    self.research_busy = true;
                    let cancel = CancellationToken::new();
                    self.active_cancel = Some(cancel.clone());
                    self.set_ok(format!(
                        "Reviewed research for Evidence #{} started in the background.",
                        req.evidence_id
                    ));
                    Task::perform(
                        async move {
                            let svc = GdprBackend::default_research_service();
                            backend
                                .research_model_evidence(
                                    req.investigation_id,
                                    req.evidence_id,
                                    true,
                                    &svc,
                                    cancel,
                                )
                                .await
                                .map(|ev| ev.len())
                                .map_err(|e| e.to_string())
                        },
                        move |result| Message::ResearchFinished {
                            investigation_id: req.investigation_id,
                            evidence_id: Some(evidence_id),
                            result,
                        },
                    )
                }
                Err(e) => {
                    self.set_err(e.to_string());
                    Task::none()
                }
            },
            PendingConfirmation::ApproveRequest {
                case_id,
                erasure_ground,
                identifier_ids,
            } => {
                match backend.approve_case_request(case_id, erasure_ground, &identifier_ids, true) {
                    Ok(approved) => {
                        let summary = ApprovedOutboundRequestSummary {
                            id: approved.id,
                            case_id: approved.case_id,
                            recipient_name: approved.recipient_name,
                            legal_basis: approved.legal_basis,
                            identifier_ids: approved.identifier_ids,
                            erasure_ground: approved.erasure_ground,
                            approved_at: approved.approved_at,
                        };
                        if let Some(st) = &mut self.state {
                            st.approved_requests.insert(0, summary);
                        }
                        self.submission_payload_by_case.insert(case_id, approved.id);
                        self.set_ok(format!(
                            "Approved payload #{} persisted locally. Nothing has been sent.",
                            approved.id
                        ));
                    }
                    Err(e) => self.set_err(e.to_string()),
                }
                Task::none()
            }
            PendingConfirmation::HandoffApprovedRequest {
                approved_request_id,
            } => {
                match backend.handoff_approved_request(approved_request_id, true) {
                    Ok(result) => {
                        if let (Some(st), Ok(events)) =
                            (&mut self.state, backend.delivery_repo.list_latest_events())
                        {
                            st.delivery_events = events;
                        }
                        if result.accepted {
                            self.set_ok(format!(
                                "Approved payload #{approved_request_id} opened in the system mail client. Confirm submission only after you actually send it."
                            ));
                        } else {
                            self.set_err(
                                "The operating system did not accept the mail-client handoff. Nothing was sent.",
                            );
                        }
                    }
                    Err(e) => {
                        if let (Some(st), Ok(events)) =
                            (&mut self.state, backend.delivery_repo.list_latest_events())
                        {
                            st.delivery_events = events;
                        }
                        self.set_err(e.to_string());
                    }
                }
                Task::none()
            }
            PendingConfirmation::SubmitCase {
                case_id,
                approved_request_id,
                received_on,
                jurisdiction,
            } => {
                let parsed_date = match parse_iso_date(&received_on) {
                    Ok(d) => d,
                    Err(e) => {
                        self.set_err(e.to_string());
                        return Task::none();
                    }
                };
                match backend.submit_case(
                    case_id,
                    approved_request_id,
                    parsed_date,
                    &jurisdiction,
                    true,
                ) {
                    Ok(updated) => {
                        self.replace_case(updated);
                        if let (Some(st), Ok(bindings)) = (
                            &mut self.state,
                            backend.case_repo.list_submission_bindings(),
                        ) {
                            st.submission_bindings = bindings;
                        }
                        self.clear_request_preview();
                        self.reload_timeline(case_id);
                        self.set_ok(format!(
                            "Payload #{approved_request_id} bound to the submission with an immutable jurisdiction/deadline snapshot."
                        ));
                    }
                    Err(e) => self.set_err(e.to_string()),
                }
                Task::none()
            }
            PendingConfirmation::RecordCaseResponse { case_id } => {
                let draft = self.response_drafts.entry(case_id).or_default();
                let channel = draft.channel;
                let rec_str = draft.received_on.clone();
                let sender = draft.sender.clone();
                let subject = draft.subject.clone();
                let body = draft.body.text();

                let received_on = match parse_iso_date(&rec_str) {
                    Ok(d) => d,
                    Err(e) => {
                        self.set_err(e.to_string());
                        return Task::none();
                    }
                };
                match backend.record_case_response(
                    case_id,
                    channel,
                    received_on,
                    Some(&sender),
                    Some(&subject),
                    &body,
                    true,
                ) {
                    Ok(_) => {
                        self.response_drafts
                            .insert(case_id, ResponseDraft::default());
                        self.selected_response = None;
                        self.response_detail_body = text_editor::Content::new();
                        self.open_responses_panel(case_id);
                        self.set_ok("Controller response encrypted and recorded locally.");
                    }
                    Err(e) => self.set_err(e.to_string()),
                }
                Task::none()
            }
        }
    }

    fn shutdown(&mut self) -> Task<Message> {
        if let Some(cancel) = self.active_cancel.take() {
            cancel.cancel();
        }
        let _ = SettingsStore::new(self.settings_path.clone()).save(&self.settings);
        iced::exit()
    }

    fn clear_request_preview(&mut self) {
        self.request_preview = None;
        self.preview_body_content = text_editor::Content::new();
    }

    fn reload_investigation(&mut self, investigation_id: i64) {
        let Some(backend) = self.backend.clone() else {
            return;
        };
        match backend.get_investigation_detail(investigation_id) {
            Ok(detail) => {
                self.selected_investigation_id = Some(investigation_id);
                self.selected_investigation = Some(detail);
            }
            Err(e) => self.set_err(e.to_string()),
        }
    }

    fn reload_timeline(&mut self, case_id: i64) {
        let Some(backend) = self.backend.clone() else {
            return;
        };
        match backend.list_case_timeline(case_id) {
            Ok(events) => {
                self.selected_timeline_case_id = Some(case_id);
                self.timeline_events = events;
            }
            Err(e) => self.set_err(e.to_string()),
        }
    }

    fn open_responses_panel(&mut self, case_id: i64) {
        let Some(backend) = self.backend.clone() else {
            return;
        };
        let is_submitted = self
            .state
            .as_ref()
            .and_then(|st| st.cases.iter().find(|c| c.id == case_id))
            .is_some_and(|c| c.received_on.is_some());
        if !is_submitted {
            self.selected_response_case_id = None;
            self.response_summaries.clear();
            self.selected_response = None;
            self.response_detail_body = text_editor::Content::new();
            return;
        }
        let changed = self.selected_response_case_id != Some(case_id);
        self.selected_response_case_id = Some(case_id);
        if changed {
            self.selected_response = None;
            self.response_detail_body = text_editor::Content::new();
            self.response_drafts.entry(case_id).or_default();
        }
        match backend.list_case_responses(case_id) {
            Ok(summaries) => self.response_summaries = summaries,
            Err(e) => self.set_err(e.to_string()),
        }
    }

    fn replace_case(&mut self, updated: Case) {
        if let Some(st) = &mut self.state
            && let Some(slot) = st.cases.iter_mut().find(|c| c.id == updated.id)
        {
            *slot = updated;
        }
    }

    fn remove_proposal_view(&mut self, investigation_id: i64, token: &str) {
        if let Some(list) = self.proposal_views.get_mut(&investigation_id) {
            list.retain(|p| p.token != token);
        }
    }

    fn set_ok(&mut self, msg: impl Into<String>) {
        self.status_message = msg.into();
        self.status_is_error = false;
    }

    fn set_err(&mut self, msg: impl Into<String>) {
        self.status_message = msg.into();
        self.status_is_error = true;
    }

    fn target_name(&self, target_id: i64) -> String {
        self.state
            .as_ref()
            .and_then(|st| st.targets.iter().find(|t| t.id == target_id))
            .map(|t| t.name.clone())
            .unwrap_or_else(|| format!("Target #{target_id}"))
    }

    // =========================================================================
    // VIEW — Pixel-faithful Dark Neumorphism layout
    // =========================================================================

    pub fn view(&self) -> Element<'_, Message> {
        if let Some(ref err) = self.startup_error {
            return self.view_startup_error(err);
        }

        let mut layers = vec![
            row![self.view_sidebar(), sidebar_rule(), self.view_main()]
                .width(Length::Fill)
                .height(Length::Fill)
                .into(),
        ];
        if let Some(ref confirm) = self.pending_confirmation {
            layers.push(self.view_confirm_modal(confirm));
        }
        window_root(stack(layers)).into()
    }

    fn view_startup_error<'a>(&'a self, err: &'a str) -> Element<'a, Message> {
        let dialog = card(
            column![
                eyebrow("STARTUP BLOCKED"),
                text("GDPR Hunter").size(28).font(FONT_BOLD),
                text(err).size(14).color(STATUS_ERROR_COLOR),
                Space::new().height(12),
                action_button("Quit", true, Message::RequestShutdown),
            ]
            .spacing(12),
        )
        .width(Length::Fixed(560.0));

        container(dialog)
            .width(Length::Fill)
            .height(Length::Fill)
            .center_x(Length::Fill)
            .center_y(Length::Fill)
            .into()
    }

    fn view_sidebar(&self) -> Element<'_, Message> {
        let brand = container(
            row![
                text("GDPR ")
                    .size(20)
                    .font(FONT_EXTRABOLD)
                    .color(ThemeTokens::TEXT),
                text("HUNTER")
                    .size(20)
                    .font(FONT_EXTRABOLD)
                    .color(ThemeTokens::ACCENT),
            ]
            .align_y(Alignment::Center),
        )
        .padding(Padding {
            top: 0.0,
            right: 0.0,
            bottom: 38.0,
            left: 10.0,
        });

        let nav = column![
            nav_item("Dashboard", true, true, None),
            nav_item("Investigations", false, false, None),
            nav_item("Exposures", false, false, None),
            nav_item("Cases", false, false, None),
            nav_item("Targets", false, false, None),
        ]
        .spacing(13);

        container(column![brand, nav])
            .width(Length::Fixed(250.0))
            .height(Length::Fill)
            .padding(Padding::from([34.0, 24.0]))
            .into()
    }

    fn view_main(&self) -> Element<'_, Message> {
        let state = self.state.as_ref();
        let inv_count = state.map_or(0, |s| s.investigations.len());
        let target_count = state.map_or(0, |s| s.targets.len());
        let case_count = state.map_or(0, |s| s.cases.len());

        // Topbar
        let topbar = row![
            column![
                eyebrow("LOCAL-FIRST PRIVACY CONTROL"),
                text("GDPR Hunter").size(44).font(FONT_EXTRABOLD),
            ]
            .spacing(4),
            Space::new().width(Length::Fill),
            badge_pill("M21 — Response Intake"),
        ]
        .align_y(Alignment::Center);

        // Metric Grid (3 equal cards)
        let metrics = row![
            self.metric_card("Investigations", inv_count, "Evidence-driven"),
            self.metric_card("Targets", target_count, "Registered data holders"),
            self.metric_card("Cases", case_count, "Rights + calendar deadlines"),
        ]
        .spacing(24);

        // Row 1: Investigations + Evidence Workbench
        let row1 = row![
            container(self.view_investigations_card()).width(Length::FillPortion(105)),
            container(self.view_evidence_workbench_card()).width(Length::FillPortion(95)),
        ]
        .spacing(24);

        // Row 2: Target Registry + Cases / Rights Policy
        let row2 = row![
            container(self.view_targets_card()).width(Length::FillPortion(105)),
            container(self.view_cases_card()).width(Length::FillPortion(95)),
        ]
        .spacing(24);

        // Row 3: Inbound Correspondence + Response Detail
        let row3 = row![
            container(self.view_responses_card()).width(Length::FillPortion(105)),
            container(self.view_response_detail_card()).width(Length::FillPortion(95)),
        ]
        .spacing(24);

        // Row 4: Identity Vault + Timeline
        let row4 = row![
            container(self.view_identity_card()).width(Length::FillPortion(105)),
            container(self.view_timeline_card()).width(Length::FillPortion(95)),
        ]
        .spacing(24);

        // Status bar
        let status_color = if self.status_is_error {
            STATUS_ERROR_COLOR
        } else {
            ThemeTokens::MUTED
        };
        let status =
            container(text(&self.status_message).size(13).color(status_color)).padding(Padding {
                top: 12.0,
                right: 4.0,
                bottom: 8.0,
                left: 4.0,
            });

        let content = column![
            topbar,
            Space::new().height(10),
            metrics,
            row1,
            row2,
            row3,
            row4,
            status,
        ]
        .spacing(24)
        .padding(Padding::from([42.0, 52.0]));

        scrollable(content)
            .width(Length::Fill)
            .height(Length::Fill)
            .style(styles::neu_scrollbar)
            .into()
    }

    fn metric_card<'a>(
        &self,
        label: &'a str,
        count: usize,
        subtitle: &'a str,
    ) -> Element<'a, Message> {
        card(
            column![
                text(label).size(14).color(ThemeTokens::MUTED),
                Space::new().height(Length::Fill),
                text(count.to_string()).size(32).font(FONT_BOLD),
                Space::new().height(Length::Fill),
                text(subtitle).size(12).color(ThemeTokens::MUTED),
            ]
            .height(Length::Fixed(96.0)),
        )
        .width(Length::FillPortion(1))
        .into()
    }

    fn view_investigations_card(&self) -> Element<'_, Message> {
        let mut col = column![
            eyebrow("INVESTIGATOR CORE"),
            text("Investigations").size(23).font(FONT_BOLD),
            text("Create an evidence-backed investigation, analyze artifacts deterministically, perform explicitly approved public research, and request read-only model proposals for review.")
                .size(14)
                .color(ThemeTokens::MUTED),
            Space::new().height(14),
            text("Question or title").size(13).color(ThemeTokens::MUTED),
            neu_text_input(
                "Where did this company get my phone number?",
                &self.investigation_title_input,
                Some(Message::InvestigationTitleChanged),
            ),
            Space::new().height(4),
            submit_button("Create investigation", true, Message::CreateInvestigation),
            Space::new().height(12),
        ]
        .spacing(10);

        let invs = self
            .state
            .as_ref()
            .map(|s| s.investigations.as_slice())
            .unwrap_or(&[]);

        if invs.is_empty() {
            col = col.push(
                text("No investigations created yet.")
                    .size(14)
                    .color(ThemeTokens::MUTED),
            );
        } else {
            let mut list = Column::new().spacing(12);
            for inv in invs {
                let title = inv
                    .title
                    .clone()
                    .unwrap_or_else(|| format!("Investigation #{}", inv.id));
                let sub = format!("#{} · {}", inv.id, inv.status.as_str());
                list = list.push(inset_record(
                    row![
                        column![
                            text(title).size(14).font(FONT_BOLD),
                            text(sub).size(12).color(ThemeTokens::MUTED),
                        ]
                        .spacing(4)
                        .width(Length::Fill),
                        action_button("Inspect", true, Message::SelectInvestigation(inv.id)),
                    ]
                    .align_y(Alignment::Center)
                    .spacing(12),
                ));
            }
            col = col.push(list);
        }

        card(col).into()
    }

    fn view_evidence_workbench_card(&self) -> Element<'_, Message> {
        let Some(ref detail) = self.selected_investigation else {
            return card(
                column![
                    eyebrow("EVIDENCE WORKBENCH"),
                    text("Select an investigation").size(23).font(FONT_BOLD),
                    text("No investigation selected.")
                        .size(14)
                        .color(ThemeTokens::MUTED),
                    Space::new().height(Length::Fill),
                ]
                .spacing(10)
                .height(Length::Fixed(316.0)),
            )
            .into();
        };

        let inv_id = detail.investigation.id;
        let title = detail
            .investigation
            .title
            .clone()
            .unwrap_or_else(|| format!("Investigation #{inv_id}"));

        let mut col = column![
            eyebrow("EVIDENCE WORKBENCH"),
            text(title).size(23).font(FONT_BOLD),
            Space::new().height(8),
            // Artifact import form
            text("Artifact type").size(13).color(ThemeTokens::MUTED),
            neu_pick(
                &ArtifactKind::ALL[..],
                self.artifact_kind,
                "Artifact type",
                Message::ArtifactKindChanged,
            ),
            text("Raw artifact").size(13).color(ThemeTokens::MUTED),
            neu_text_editor(
                &self.artifact_text,
                "Paste SMS, raw email headers+body, URL, or response text",
                96.0,
                Some(Message::ArtifactTextAction),
            ),
            submit_button("Import encrypted artifact", true, Message::ImportArtifact),
            Space::new().height(10),
            // Manual evidence form
            text("Evidence observation").size(13).color(ThemeTokens::MUTED),
            neu_text_input(
                "Observed sender domain: example.com",
                &self.evidence_value_input,
                Some(Message::EvidenceValueChanged),
            ),
            text("Source locator").size(13).color(ThemeTokens::MUTED),
            neu_text_input(
                "sms.body or email.header.from",
                &self.evidence_locator_input,
                Some(Message::EvidenceLocatorChanged),
            ),
            submit_button("Add user-observed evidence", true, Message::AddUserEvidence),
            Space::new().height(10),
            // Claim form
            text("Claim / hypothesis").size(13).color(ThemeTokens::MUTED),
            neu_text_input(
                "Example Corp appears to possess this phone number",
                &self.claim_statement_input,
                Some(Message::ClaimStatementChanged),
            ),
            submit_button("Add hypothesis", true, Message::AddUserClaim),
            Space::new().height(10),
            // Model proposal review
            text("Model proposal review").size(14).font(FONT_BOLD),
            text("Evidence is sent only after explicit approval. Model output remains inert until you accept a backend-owned proposal.")
                .size(13)
                .color(ThemeTokens::MUTED),
            action_button(
                "Generate model proposals",
                self.active_model_investigation_id.is_none(),
                Message::AskModelAnalysis,
            ),
        ]
        .spacing(8);

        // Proposals list
        let proposals = self
            .proposal_views
            .get(&inv_id)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        if proposals.is_empty() {
            col = col.push(
                text("No model proposals awaiting review.")
                    .size(13)
                    .color(ThemeTokens::MUTED),
            );
        } else {
            for prop in proposals {
                let (ptitle, pdetail, primary_btn) = match &prop.proposal {
                    ModelProposal::Claim(c) => {
                        let ids_str = c
                            .evidence_ids
                            .iter()
                            .map(ToString::to_string)
                            .collect::<Vec<_>>()
                            .join(", ");
                        (
                            format!(
                                "Claim proposal · {}% confidence",
                                (c.confidence * 100.0).round() as i64
                            ),
                            format!("{} · Evidence {ids_str}", c.statement),
                            action_button(
                                "Accept claim",
                                true,
                                Message::AskAcceptModelClaim(inv_id, prop.token.clone()),
                            ),
                        )
                    }
                    ModelProposal::ResearchEvidence(r) => (
                        format!("Research proposal · Evidence #{}", r.evidence_id),
                        r.rationale.clone(),
                        action_button(
                            "Research evidence",
                            !self.research_busy,
                            Message::AskExecuteModelResearch(
                                inv_id,
                                prop.token.clone(),
                                r.evidence_id,
                            ),
                        ),
                    ),
                };
                col = col.push(inset_record(
                    row![
                        column![
                            text(ptitle).size(13).font(FONT_BOLD),
                            text(pdetail).size(12).color(ThemeTokens::MUTED),
                        ]
                        .spacing(4)
                        .width(Length::Fill),
                        row![
                            primary_btn,
                            action_button(
                                "Discard",
                                true,
                                Message::DiscardModelProposal(inv_id, prop.token.clone()),
                            ),
                        ]
                        .spacing(8),
                    ]
                    .align_y(Alignment::Center)
                    .spacing(10),
                ));
            }
        }

        // Investigation detail summary + artifacts + evidence + claims
        col = col.push(Space::new().height(8));
        col = col.push(
            column![
                text(format!(
                    "{} artifact(s) · {} evidence item(s) · {} claim(s)",
                    detail.artifacts.len(),
                    detail.evidence.len(),
                    detail.claims.len()
                ))
                .size(13)
                .font(FONT_BOLD),
                text(format!("State: {}", detail.investigation.status.as_str()))
                    .size(12)
                    .color(ThemeTokens::MUTED),
            ]
            .spacing(4),
        );

        for art in &detail.artifacts {
            col = col.push(inset_record(
                row![
                    column![
                        text(format!("Artifact #{} · {}", art.id, art.kind.as_str()))
                            .size(13)
                            .font(FONT_BOLD),
                        text(format!("{} · {} bytes", art.media_type, art.byte_size))
                            .size(12)
                            .color(ThemeTokens::MUTED),
                    ]
                    .spacing(4)
                    .width(Length::Fill),
                    row![
                        action_button("Analyze", true, Message::AnalyzeArtifact(art.id)),
                        action_button(
                            "Research URLs",
                            !self.research_busy,
                            Message::AskResearchArtifact(art.id),
                        ),
                    ]
                    .spacing(8),
                ]
                .align_y(Alignment::Center)
                .spacing(10),
            ));
        }

        for ev in &detail.evidence {
            let val = ev
                .value
                .as_deref()
                .or(ev.source_locator.as_deref())
                .unwrap_or("No display value");
            col = col.push(subtle_divider());
            col = col.push(
                column![
                    text(format!("Evidence #{} · {}", ev.id, ev.kind.as_str()))
                        .size(13)
                        .font(FONT_BOLD),
                    text(format!("{} · {val}", ev.provenance.as_str()))
                        .size(12)
                        .color(ThemeTokens::MUTED),
                ]
                .spacing(4),
            );
        }

        for cl in &detail.claims {
            col = col.push(subtle_divider());
            col = col.push(
                column![
                    text(format!("Claim #{} · {}", cl.id, cl.status.as_str()))
                        .size(13)
                        .font(FONT_BOLD),
                    text(format!("{} · {}", cl.provenance.as_str(), cl.statement))
                        .size(12)
                        .color(ThemeTokens::MUTED),
                ]
                .spacing(4),
            );
        }

        card(col).into()
    }

    fn view_targets_card(&self) -> Element<'_, Message> {
        let mut col = column![
            eyebrow("TARGET REGISTRY"),
            text("Add data holder").size(23).font(FONT_BOLD),
            Space::new().height(10),
            text("Name").size(13).color(ThemeTokens::MUTED),
            neu_text_input(
                "Example Corp",
                &self.target_name_input,
                Some(Message::TargetNameChanged),
            ),
            text("Domain").size(13).color(ThemeTokens::MUTED),
            neu_text_input(
                "example.com",
                &self.target_domain_input,
                Some(Message::TargetDomainChanged),
            ),
            text("Privacy email").size(13).color(ThemeTokens::MUTED),
            neu_text_input(
                "privacy@example.com",
                &self.target_email_input,
                Some(Message::TargetPrivacyEmailChanged),
            ),
            Space::new().height(4),
            submit_button("Add target", true, Message::AddTarget),
            Space::new().height(12),
        ]
        .spacing(10);

        let targets = self
            .state
            .as_ref()
            .map(|s| s.targets.as_slice())
            .unwrap_or(&[]);

        if targets.is_empty() {
            col = col.push(
                text("No targets registered yet.")
                    .size(14)
                    .color(ThemeTokens::MUTED),
            );
        } else {
            let mut list = Column::new().spacing(12);
            for t in targets {
                let sub = t
                    .domain
                    .as_deref()
                    .or(t.privacy_email.as_deref())
                    .unwrap_or("No public contact recorded");
                list = list.push(inset_record(
                    row![
                        column![
                            text(&t.name).size(14).font(FONT_BOLD),
                            text(sub).size(12).color(ThemeTokens::MUTED),
                        ]
                        .spacing(4)
                        .width(Length::Fill),
                        action_button("New case", true, Message::CreateCase(t.id)),
                    ]
                    .align_y(Alignment::Center)
                    .spacing(12),
                ));
            }
            col = col.push(list);
        }

        card(col).into()
    }

    fn view_cases_card(&self) -> Element<'_, Message> {
        let right_summary = RightsPolicy::get(self.selected_right)
            .map(|p| p.summary)
            .unwrap_or("");

        let ground_options: Vec<ErasureGroundOption> = std::iter::once(ErasureGroundOption::None)
            .chain(
                ErasureGround::ALL
                    .into_iter()
                    .map(ErasureGroundOption::Ground),
            )
            .collect();

        let ground_summary = match self.selected_erasure_ground {
            ErasureGroundOption::None => {
                "Used only for Article 17 requests. The selected ground becomes part of an approved payload only after explicit approval.".to_owned()
            }
            ErasureGroundOption::Ground(g) => {
                format!(
                    "{} It becomes part of an immutable payload only after explicit approval.",
                    RightsPolicy::get_erasure_ground(g).summary
                )
            }
        };

        // Identifiers to disclose fieldset
        let active_identifiers: Vec<_> = self
            .state
            .as_ref()
            .map(|s| s.identifiers.iter().filter(|i| i.active).collect())
            .unwrap_or_default();

        let mut id_col =
            column![text("Identifiers to disclose").size(13).font(FONT_BOLD),].spacing(8);

        if active_identifiers.is_empty() {
            id_col = id_col.push(
                text("No identifiers available. Add them in the Identity Vault if needed.")
                    .size(13)
                    .color(ThemeTokens::MUTED),
            );
        } else {
            for ident in active_identifiers {
                let label = match &ident.label {
                    Some(l) => format!("{} · {}: {}", ident.kind.as_str(), l, ident.value),
                    None => format!("{}: {}", ident.kind.as_str(), ident.value),
                };
                let checked = self.selected_identifier_ids.contains(&ident.id);
                let id = ident.id;
                id_col = id_col.push(
                    checkbox(checked)
                        .label(label)
                        .text_size(13)
                        .style(|theme, status| {
                            // The default outline of an empty box is nearly the colour of the page.
                            let mut style = checkbox::primary(theme, status);
                            style.border.color = ThemeTokens::ACCENT;
                            style
                        })
                        .on_toggle(move |v| Message::ToggleDisclosedIdentifier(id, v)),
                );
            }
        }
        id_col = id_col.push(
            text("Nothing from the Identity Vault is inserted automatically. Select only the identifiers needed to help the controller locate the relevant records.")
                .size(12)
                .color(ThemeTokens::MUTED),
        );

        let mut col = column![
            eyebrow("RIGHTS POLICY"),
            text("Cases").size(23).font(FONT_BOLD),
            text("Right for new cases").size(13).color(ThemeTokens::MUTED),
            neu_pick(
                &CaseRight::SUPPORTED[..],
                self.selected_right,
                "Select right",
                Message::CaseRightChanged,
            ),
            text(right_summary).size(13).color(ThemeTokens::MUTED),
            text("Article 17 ground for erasure requests")
                .size(13)
                .color(ThemeTokens::MUTED),
            neu_pick(
                ground_options,
                self.selected_erasure_ground.clone(),
                "Select an Article 17 ground",
                Message::ErasureGroundChanged,
            ),
            text(ground_summary).size(13).color(ThemeTokens::MUTED),
            inset_box(id_col),
            text("Controller action jurisdiction")
                .size(13)
                .color(ThemeTokens::MUTED),
            neu_text_input("IT", &self.jurisdiction_input, Some(Message::JurisdictionChanged)),
            text("Enter the two-letter country code for the place where the controller must act. A new submission can be recorded only by selecting an immutable approved payload and explicitly confirming that it was actually transmitted.")
                .size(12)
                .color(ThemeTokens::MUTED),
            Space::new().height(8),
        ]
        .spacing(10);

        let cases = self
            .state
            .as_ref()
            .map(|s| s.cases.as_slice())
            .unwrap_or(&[]);

        if cases.is_empty() {
            col = col.push(
                text("No cases created yet.")
                    .size(14)
                    .color(ThemeTokens::MUTED),
            );
        } else {
            let mut list = Column::new().spacing(12);
            for c in cases {
                list = list.push(self.view_case_row(c));
            }
            col = col.push(list);
        }

        // Request preview panel (only shown when previewed)
        if let Some(ref preview) = self.request_preview {
            let recipient_line = match &preview.recipient_email {
                Some(email) => format!("To: {} <{email}>", preview.recipient_name),
                None => format!(
                    "To: {} · no privacy email registered",
                    preview.recipient_name
                ),
            };
            col = col.push(Space::new().height(14));
            col = col.push(
                column![
                    text(format!("Request preview · {}", preview.legal_basis))
                        .size(15)
                        .font(FONT_BOLD),
                    text(recipient_line).size(13).color(ThemeTokens::MUTED),
                    text("Subject").size(13).color(ThemeTokens::MUTED),
                    neu_text_input("", &preview.subject, None::<fn(String) -> Message>),
                    text("Body").size(13).color(ThemeTokens::MUTED),
                    neu_text_editor(
                        &self.preview_body_content,
                        "",
                        220.0,
                        Some(Message::PreviewBodyAction),
                    ),
                    action_button(
                        "Approve exact payload",
                        preview.recipient_email.is_some(),
                        Message::AskApproveRequest,
                    ),
                    text("Approval stores an encrypted, immutable copy of exactly this generated recipient, subject and body. It may later be opened in the system mail client and, only after actual transmission, selected as the exact payload bound to the Case submission.")
                        .size(12)
                        .color(ThemeTokens::MUTED),
                ]
                .spacing(8),
            );
        }

        card(col).into()
    }

    fn view_case_row<'a>(&'a self, c: &'a Case) -> Element<'a, Message> {
        let policy = RightsPolicy::get(c.right).ok();
        let article = policy.map_or("Legacy", |p| p.article);
        let right_title = policy.map_or("Legacy unspecified case", |p| p.title);

        let mut info = column![
            text(self.target_name(c.target_id)).size(14).font(FONT_BOLD),
            text(format!(
                "Case #{} · {article} · {right_title} · {}",
                c.id,
                c.status.as_str()
            ))
            .size(12)
            .color(ThemeTokens::MUTED),
        ]
        .spacing(4);

        let approvals: Vec<&ApprovedOutboundRequestSummary> = self
            .state
            .as_ref()
            .map(|st| {
                st.approved_requests
                    .iter()
                    .filter(|a| a.case_id == c.id)
                    .collect()
            })
            .unwrap_or_default();

        if let Some(latest) = approvals.first() {
            info = info.push(
                text(format!(
                    "Latest approved payload #{} · {} · not automatically sent",
                    latest.id, latest.approved_at
                ))
                .size(12)
                .color(ThemeTokens::MUTED),
            );
            if let Some(dev) = self.state.as_ref().and_then(|st| {
                st.delivery_events
                    .iter()
                    .find(|d| d.approved_request_id == latest.id)
            }) {
                info = info.push(
                    text(format!(
                        "Latest mail handoff event: {} · {}",
                        dev.event_type.as_str(),
                        dev.created_at
                    ))
                    .size(12)
                    .color(ThemeTokens::MUTED),
                );
            }
        }

        let binding = self
            .state
            .as_ref()
            .and_then(|st| st.submission_bindings.iter().find(|b| b.case_id == c.id));
        if let Some(b) = binding {
            info = info.push(
                text(format!(
                    "Confirmed submitted payload #{} · bound {}",
                    b.approved_request_id, b.confirmed_at
                ))
                .size(12)
                .color(ThemeTokens::MUTED),
            );
        }

        if let Some(backend) = &self.backend
            && let Ok(Some(due)) = backend.effective_deadline_for(c)
        {
            let ext_suffix = if c.extension_notified_on.is_some() {
                " · extension recorded"
            } else {
                ""
            };
            info = info.push(
                text(format!("Tracked deadline: {due}{ext_suffix}"))
                    .size(12)
                    .color(ThemeTokens::MUTED),
            );
        }

        if let Some(ref snap) = c.deadline_snapshot {
            let review_state = if snap.public_holiday_review_required() {
                "local/public-holiday review required"
            } else {
                "holiday calendar complete"
            };
            info = info.push(
                text(format!(
                    "Deadline jurisdiction: {} · {review_state}",
                    snap.jurisdiction_code
                ))
                .size(12)
                .color(ThemeTokens::MUTED),
            );
            info = info.push(
                text(format!("Calendar source: {}", snap.holiday_source))
                    .size(12)
                    .color(ThemeTokens::MUTED),
            );
        } else if c.received_on.is_some() {
            let legacy_msg = if binding.is_some() {
                "Legacy deadline · no jurisdiction/calendar snapshot"
            } else {
                "Legacy submission · exact approved payload was not historically recorded"
            };
            info = info.push(text(legacy_msg).size(12).color(ThemeTokens::MUTED));
        }

        let mut actions_top = Row::new().spacing(8).align_y(Alignment::Center);
        if c.right != CaseRight::Unspecified {
            actions_top = actions_top.push(action_button(
                "Preview request",
                true,
                Message::PreviewCaseRequest(c.id),
            ));
        }
        if c.status == CaseStatus::Draft
            && let Some(latest) = approvals.first()
        {
            actions_top = actions_top.push(action_button(
                "Open approved payload",
                true,
                Message::AskHandoffApprovedRequest(latest.id),
            ));
        }
        if c.received_on.is_some() {
            actions_top = actions_top.push(action_button(
                "Responses",
                true,
                Message::OpenResponsesPanel(c.id),
            ));
        }
        actions_top =
            actions_top.push(action_button("Timeline", true, Message::LoadTimeline(c.id)));

        let mut actions_col = column![actions_top].spacing(8);

        if c.status == CaseStatus::Draft && c.right != CaseRight::Unspecified {
            let mut row_sub = Row::new().spacing(8).align_y(Alignment::Center);
            if !approvals.is_empty() {
                let options: Vec<PayloadOption> = approvals
                    .iter()
                    .map(|a| PayloadOption {
                        id: a.id,
                        label: format!("Payload #{} · {}", a.id, a.approved_at),
                    })
                    .collect();
                let selected_id = self
                    .submission_payload_by_case
                    .get(&c.id)
                    .copied()
                    .unwrap_or(approvals[0].id);
                let selected_opt = options.iter().find(|o| o.id == selected_id).cloned();
                let cid = c.id;
                row_sub = row_sub.push(
                    container(neu_pick_optional(
                        options,
                        selected_opt,
                        "Payload",
                        move |opt| Message::SubmissionPayloadChanged(cid, opt),
                    ))
                    .width(Length::Fixed(185.0)),
                );
                let date_val = self
                    .submission_date_by_case
                    .get(&c.id)
                    .map(String::as_str)
                    .unwrap_or("");
                let default_today = today_iso();
                let display_date = if date_val.is_empty() {
                    default_today.as_str()
                } else {
                    date_val
                };
                row_sub = row_sub.push(neu_compact_input(
                    "YYYY-MM-DD",
                    display_date,
                    112.0,
                    move |v| Message::SubmissionDateChanged(cid, v),
                ));
                row_sub = row_sub.push(action_button(
                    "Confirm sent payload",
                    true,
                    Message::AskSubmitCase(c.id),
                ));
            }
            row_sub = row_sub.push(action_button(
                "Cancel",
                true,
                Message::TransitionCase(c.id, CaseStatus::Cancelled),
            ));
            actions_col = actions_col.push(row_sub);
        } else if c.status == CaseStatus::AwaitingResponse {
            let mut row_aw = Row::new().spacing(8).align_y(Alignment::Center);
            if c.extension_notified_on.is_none() {
                let cid = c.id;
                let date_val = self
                    .extension_date_by_case
                    .get(&c.id)
                    .map(String::as_str)
                    .unwrap_or("");
                let default_today = today_iso();
                let display_date = if date_val.is_empty() {
                    default_today.as_str()
                } else {
                    date_val
                };
                row_aw = row_aw.push(neu_compact_input(
                    "YYYY-MM-DD",
                    display_date,
                    112.0,
                    move |v| Message::ExtensionDateChanged(cid, v),
                ));
                row_aw = row_aw.push(action_button(
                    "Record extension",
                    true,
                    Message::RecordExtension(c.id),
                ));
            }
            row_aw = row_aw.push(action_button(
                "Complete",
                true,
                Message::TransitionCase(c.id, CaseStatus::Completed),
            ));
            row_aw = row_aw.push(action_button(
                "Cancel",
                true,
                Message::TransitionCase(c.id, CaseStatus::Cancelled),
            ));
            actions_col = actions_col.push(row_aw);
        }

        inset_record(column![info, actions_col].spacing(10)).into()
    }

    fn view_responses_card(&self) -> Element<'_, Message> {
        let Some(case_id) = self.selected_response_case_id else {
            return card(
                column![
                    eyebrow("INBOUND CORRESPONDENCE"),
                    text("Select a submitted case").size(23).font(FONT_BOLD),
                    text("Use Responses on a submitted Case to inspect its correspondence.")
                        .size(14)
                        .color(ThemeTokens::MUTED),
                ]
                .spacing(10),
            )
            .into();
        };

        let case_item = self
            .state
            .as_ref()
            .and_then(|st| st.cases.iter().find(|c| c.id == case_id));
        let heading = match case_item {
            Some(c) => format!("Case #{case_id} · {}", self.target_name(c.target_id)),
            None => format!("Case #{case_id}"),
        };

        let mut col = column![
            eyebrow("INBOUND CORRESPONDENCE"),
            text(heading).size(23).font(FONT_BOLD),
        ]
        .spacing(10);

        if case_item.is_some_and(|c| c.status == CaseStatus::AwaitingResponse)
            && let Some(draft) = self.response_drafts.get(&case_id)
        {
            col = col.push(text("Channel").size(13).color(ThemeTokens::MUTED));
            col = col.push(neu_pick(
                &ResponseChannel::ALL[..],
                draft.channel,
                "Channel",
                Message::ResponseChannelChanged,
            ));
            col = col.push(text("Received on").size(13).color(ThemeTokens::MUTED));
            col = col.push(neu_text_input(
                "YYYY-MM-DD",
                &draft.received_on,
                Some(Message::ResponseReceivedOnChanged),
            ));
            col = col.push(text("Sender").size(13).color(ThemeTokens::MUTED));
            col = col.push(neu_text_input(
                "Optional",
                &draft.sender,
                Some(Message::ResponseSenderChanged),
            ));
            col = col.push(text("Subject").size(13).color(ThemeTokens::MUTED));
            col = col.push(neu_text_input(
                "Optional",
                &draft.subject,
                Some(Message::ResponseSubjectChanged),
            ));
            col = col.push(
                text("Response body / call notes")
                    .size(13)
                    .color(ThemeTokens::MUTED),
            );
            col = col.push(neu_text_editor(
                &draft.body,
                "Paste controller response or call notes",
                140.0,
                Some(Message::ResponseBodyAction),
            ));
            col = col.push(submit_button(
                "Record encrypted response",
                true,
                Message::AskRecordResponse,
            ));
            col = col.push(
                text("The response is preserved as entered. Recording it does not classify compliance, change the deadline, or complete the Case.")
                    .size(12)
                    .color(ThemeTokens::MUTED),
            );
        }

        if self.response_summaries.is_empty() {
            col = col.push(
                text("No controller responses recorded for this Case.")
                    .size(14)
                    .color(ThemeTokens::MUTED),
            );
        } else {
            for s in &self.response_summaries {
                col = col.push(inset_record(
                    row![
                        column![
                            text(format!("Response #{} · {}", s.id, s.channel.as_str()))
                                .size(13)
                                .font(FONT_BOLD),
                            text(format!(
                                "Received {} · recorded {}",
                                s.received_on, s.recorded_at
                            ))
                            .size(12)
                            .color(ThemeTokens::MUTED),
                        ]
                        .spacing(4)
                        .width(Length::Fill),
                        action_button("Open", true, Message::OpenResponseDetail(s.id, case_id)),
                    ]
                    .align_y(Alignment::Center)
                    .spacing(10),
                ));
            }
        }

        card(col).into()
    }

    fn view_response_detail_card(&self) -> Element<'_, Message> {
        let Some(ref resp) = self.selected_response else {
            return card(
                column![
                    eyebrow("RESPONSE DETAIL"),
                    text("No response selected").size(23).font(FONT_BOLD),
                    text("Choose a recorded response to decrypt and view it locally.")
                        .size(14)
                        .color(ThemeTokens::MUTED),
                ]
                .spacing(10),
            )
            .into();
        };

        card(
            column![
                eyebrow("RESPONSE DETAIL"),
                text(format!("Response #{}", resp.id))
                    .size(23)
                    .font(FONT_BOLD),
                text(format!(
                    "{} · received {} · recorded {}",
                    resp.channel.as_str(),
                    resp.received_on,
                    resp.recorded_at
                ))
                .size(13)
                .color(ThemeTokens::MUTED),
                text("Sender").size(13).color(ThemeTokens::MUTED),
                neu_text_input(
                    "",
                    resp.sender.as_deref().unwrap_or(""),
                    None::<fn(String) -> Message>,
                ),
                text("Subject").size(13).color(ThemeTokens::MUTED),
                neu_text_input(
                    "",
                    resp.subject.as_deref().unwrap_or(""),
                    None::<fn(String) -> Message>,
                ),
                text("Body / notes").size(13).color(ThemeTokens::MUTED),
                neu_text_editor(
                    &self.response_detail_body,
                    "",
                    200.0,
                    Some(Message::ResponseDetailBodyAction),
                ),
            ]
            .spacing(10),
        )
        .into()
    }

    fn view_identity_card(&self) -> Element<'_, Message> {
        let mut col = column![
            eyebrow("IDENTITY VAULT"),
            text("Local profile").size(23).font(FONT_BOLD),
            Space::new().height(10),
            text("Display name").size(13).color(ThemeTokens::MUTED),
            row![
                neu_text_input(
                    "Optional display name",
                    &self.display_name_input,
                    Some(Message::DisplayNameChanged),
                ),
                container(submit_button("Save", true, Message::SaveDisplayName))
                    .width(Length::Fixed(92.0)),
            ]
            .spacing(14)
            .align_y(Alignment::Center),
            Space::new().height(10),
            text("Identifier type").size(13).color(ThemeTokens::MUTED),
            neu_pick(
                &IdentifierKind::ALL[..],
                self.identifier_kind,
                "Identifier type",
                Message::IdentifierKindChanged,
            ),
            text("Value").size(13).color(ThemeTokens::MUTED),
            neu_text_input(
                "alice@example.com",
                &self.identifier_value_input,
                Some(Message::IdentifierValueChanged),
            ),
            text("Label").size(13).color(ThemeTokens::MUTED),
            neu_text_input(
                "Optional context, e.g. old account",
                &self.identifier_label_input,
                Some(Message::IdentifierLabelChanged),
            ),
            Space::new().height(4),
            submit_button("Add encrypted identifier", true, Message::AddIdentifier),
            Space::new().height(12),
        ]
        .spacing(10);

        let identifiers = self
            .state
            .as_ref()
            .map(|s| s.identifiers.as_slice())
            .unwrap_or(&[]);

        if identifiers.is_empty() {
            col = col.push(
                text("No identifiers stored yet.")
                    .size(14)
                    .color(ThemeTokens::MUTED),
            );
        } else {
            for (idx, ident) in identifiers.iter().enumerate() {
                if idx > 0 {
                    col = col.push(subtle_divider());
                }
                let title = match &ident.label {
                    Some(l) => format!("{} · {l}", ident.kind.as_str()),
                    None => ident.kind.as_str().to_owned(),
                };
                col = col.push(
                    column![
                        text(title).size(13).font(FONT_BOLD),
                        text(&ident.value).size(12).color(ThemeTokens::MUTED),
                    ]
                    .spacing(4),
                );
            }
        }

        card(col).into()
    }

    fn view_timeline_card(&self) -> Element<'_, Message> {
        let title = match self.selected_timeline_case_id {
            Some(cid) => format!("Case #{cid}"),
            None => "Select a case".into(),
        };

        let mut col =
            column![eyebrow("TIMELINE"), text(title).size(23).font(FONT_BOLD),].spacing(10);

        if self.selected_timeline_case_id.is_none() {
            col = col.push(text("No case selected.").size(14).color(ThemeTokens::MUTED));
        } else if self.timeline_events.is_empty() {
            col = col.push(
                text("No events recorded.")
                    .size(14)
                    .color(ThemeTokens::MUTED),
            );
        } else {
            for (idx, ev) in self.timeline_events.iter().enumerate() {
                if idx > 0 {
                    col = col.push(subtle_divider());
                }
                col = col.push(
                    column![
                        text(format_event_title(ev)).size(13).font(FONT_BOLD),
                        text(&ev.created_at).size(12).color(ThemeTokens::MUTED),
                    ]
                    .spacing(4),
                );
            }
        }

        card(col).into()
    }

    fn view_confirm_modal<'a>(&'a self, confirm: &'a PendingConfirmation) -> Element<'a, Message> {
        let dialog = container(
            column![
                eyebrow("EXPLICIT USER CONFIRMATION"),
                text(confirm.title()).size(20).font(FONT_BOLD),
                text(confirm.message()).size(14).color(ThemeTokens::TEXT),
                Space::new().height(8),
                row![
                    Space::new().width(Length::Fill),
                    action_button("Cancel", true, Message::CancelPending),
                    action_button("Confirm", true, Message::ConfirmPending),
                ]
                .spacing(12),
            ]
            .spacing(14),
        )
        .width(Length::Fixed(520.0))
        .padding(28.0)
        .style(styles::modal_box);

        container(dialog)
            .width(Length::Fill)
            .height(Length::Fill)
            .center_x(Length::Fill)
            .center_y(Length::Fill)
            .style(modal_backdrop)
            .into()
    }
}

fn format_event_title(ev: &CaseEvent) -> String {
    match ev.event_type.as_str() {
        "CREATED" => "Case created".into(),
        "REQUEST_SUBMITTED" => "Request submission recorded".into(),
        "EXTENSION_RECORDED" => "Deadline extension recorded".into(),
        _ => format!(
            "{} → {}",
            ev.from_status.map_or("?", CaseStatus::as_str),
            ev.to_status.map_or("?", CaseStatus::as_str)
        ),
    }
}

fn today_iso() -> String {
    Local::now().format("%Y-%m-%d").to_string()
}

/// Event-driven POSIX `SIGTERM`/`SIGINT` listener (zero polling timers).
/// First signal triggers clean graceful shutdown; second signal exits immediately.
fn posix_signal_stream() -> impl iced::futures::Stream<Item = Message> {
    iced::stream::channel(
        2,
        |mut output: iced::futures::channel::mpsc::Sender<Message>| async move {
            use iced::futures::SinkExt;
            use tokio::signal::unix::{SignalKind, signal};

            let mut sigterm = match signal(SignalKind::terminate()) {
                Ok(s) => s,
                Err(_) => std::future::pending().await,
            };
            let mut sigint = match signal(SignalKind::interrupt()) {
                Ok(s) => s,
                Err(_) => std::future::pending().await,
            };

            tokio::select! {
                _ = sigterm.recv() => {}
                _ = sigint.recv() => {}
            }
            let _ = output.send(Message::RequestShutdown).await;

            // Second signal forces immediate termination if graceful shutdown stalls.
            tokio::select! {
                _ = sigterm.recv() => std::process::exit(143),
                _ = sigint.recv() => std::process::exit(130),
            }
        },
    )
}
