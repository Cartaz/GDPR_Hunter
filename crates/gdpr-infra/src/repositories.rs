//! SQLite repositories for GDPR Hunter aggregates with encrypted sensitive fields and lazy decryption.

use std::collections::HashSet;
use std::str::FromStr;
use std::sync::Arc;

use chrono::NaiveDate;
use gdpr_core::case::{Case, CaseDeadlineSnapshot, CaseEvent, CaseStatus};
use gdpr_core::egress::{
    EgressDecision, OutboundActor, OutboundAuditEntry, OutboundAuditSink, OutboundIntent,
};
use gdpr_core::identity::{Identifier, IdentifierKind, Identity};
use gdpr_core::investigation::{
    Artifact, ArtifactKind, ArtifactRole, Claim, ClaimProvenance, ClaimStatus, Evidence,
    EvidenceKind, EvidenceProvenance, EvidenceRelation, Investigation, InvestigationStatus,
};
use gdpr_core::outbound::{
    ApprovedOutboundRequest, ApprovedOutboundRequestSummary, CaseSubmissionBinding, DeliveryEvent,
    DeliveryEventType,
};
use gdpr_core::response::{CaseResponse, CaseResponseSummary, ResponseChannel};
use gdpr_core::rights::{CaseRight, ErasureGround};
use gdpr_core::target::Target;
use gdpr_core::timestamp::{format_iso_date, parse_iso_date, utc_now_iso};
use gdpr_core::{DomainError, DomainResult};
use rusqlite::{OptionalExtension, Row, params};
use sha2::{Digest, Sha256};

use crate::database::Database;
use crate::sensitive_store::SensitiveStore;
use crate::{InfraError, InfraResult};

// ---------------------------------------------------------------------------
// IdentityRepository
// ---------------------------------------------------------------------------

pub struct IdentityRepository {
    db: Arc<Database>,
    sensitive: Arc<SensitiveStore>,
}

impl IdentityRepository {
    pub fn new(db: Arc<Database>, sensitive: Arc<SensitiveStore>) -> Self {
        Self { db, sensitive }
    }

    pub fn get_or_create_identity(&self) -> InfraResult<Identity> {
        self.db.with_transaction(|tx| {
            let row: Option<(i64, Option<Vec<u8>>)> = tx
                .query_row(
                    "SELECT id, display_name_enc FROM identities ORDER BY id LIMIT 1",
                    [],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;

            if let Some((id, enc)) = row {
                let display_name = match enc {
                    Some(blob) => Some(self.sensitive.decrypt_text(&blob)?),
                    None => None,
                };
                return Ok(Identity { id, display_name });
            }

            let now = utc_now_iso();
            tx.execute(
                "INSERT INTO identities(display_name_enc, created_at, updated_at) VALUES (NULL, ?, ?)",
                params![now, now],
            )?;
            let id = tx.last_insert_rowid();
            Ok(Identity {
                id,
                display_name: None,
            })
        })
    }

    pub fn set_display_name(
        &self,
        identity_id: i64,
        display_name: Option<&str>,
    ) -> InfraResult<Identity> {
        let encrypted = match display_name {
            Some(s) if !s.is_empty() => Some(self.sensitive.encrypt_text(s)?),
            _ => None,
        };
        let now = utc_now_iso();
        self.db.with_transaction(|tx| {
            let changed = tx.execute(
                "UPDATE identities SET display_name_enc = ?, updated_at = ? WHERE id = ?",
                params![encrypted, now, identity_id],
            )?;
            if changed != 1 {
                return Err(InfraError::Domain(DomainError::NotFound(format!(
                    "Identity {identity_id} does not exist"
                ))));
            }
            Ok(Identity {
                id: identity_id,
                display_name: display_name.map(ToOwned::to_owned),
            })
        })
    }

    pub fn add_identifier(
        &self,
        identity_id: i64,
        kind: IdentifierKind,
        value: &str,
        label: Option<&str>,
    ) -> InfraResult<Identifier> {
        let now = utc_now_iso();
        let value_enc = self.sensitive.encrypt_text(value)?;
        let label_enc = match label {
            Some(l) if !l.is_empty() => Some(self.sensitive.encrypt_text(l)?),
            _ => None,
        };
        self.db.with_transaction(|tx| {
            tx.execute(
                "INSERT INTO identifiers(identity_id, kind, value_enc, label_enc, active, created_at, updated_at)
                 VALUES (?, ?, ?, ?, 1, ?, ?)",
                params![identity_id, kind.as_str(), value_enc, label_enc, now, now],
            )?;
            let id = tx.last_insert_rowid();
            Ok(Identifier {
                id,
                kind,
                value: value.to_owned(),
                label: label.map(ToOwned::to_owned),
                active: true,
            })
        })
    }

    pub fn list_identifiers(&self, identity_id: i64) -> InfraResult<Vec<Identifier>> {
        self.db.with_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT id, kind, value_enc, label_enc, active
                 FROM identifiers
                 WHERE identity_id = ?
                 ORDER BY id",
            )?;
            let rows = stmt.query_map(params![identity_id], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, Vec<u8>>(2)?,
                    r.get::<_, Option<Vec<u8>>>(3)?,
                    r.get::<_, i64>(4)?,
                ))
            })?;

            let mut out = Vec::new();
            for row in rows {
                let (id, kind_str, val_enc, lbl_enc, active) = row?;
                let kind = IdentifierKind::from_str(&kind_str)?;
                let value = self.sensitive.decrypt_text(&val_enc)?;
                let label = match lbl_enc {
                    Some(b) => Some(self.sensitive.decrypt_text(&b)?),
                    None => None,
                };
                out.push(Identifier {
                    id,
                    kind,
                    value,
                    label,
                    active: active != 0,
                });
            }
            Ok(out)
        })
    }
}

// ---------------------------------------------------------------------------
// TargetRepository
// ---------------------------------------------------------------------------

pub struct TargetRepository {
    db: Arc<Database>,
}

impl TargetRepository {
    pub fn new(db: Arc<Database>) -> Self {
        Self { db }
    }

    pub fn create(
        &self,
        name: &str,
        domain: Option<&str>,
        privacy_email: Option<&str>,
    ) -> InfraResult<Target> {
        self.db.with_transaction(|tx| {
            let res = tx.execute(
                "INSERT INTO targets(name, domain, privacy_email, created_at, updated_at)
                 VALUES (?, ?, ?, datetime('now'), datetime('now'))",
                params![name, domain, privacy_email],
            );
            if let Err(rusqlite::Error::SqliteFailure(err, _)) = &res
                && err.code == rusqlite::ErrorCode::ConstraintViolation
                && domain.is_some()
            {
                return Err(InfraError::Domain(DomainError::Validation(
                    "Target domain is already registered".into(),
                )));
            }
            res?;
            let id = tx.last_insert_rowid();
            tx.query_row(
                "SELECT * FROM targets WHERE id = ?",
                params![id],
                target_from_row,
            )
            .map_err(InfraError::Database)
        })
    }

    pub fn get(&self, target_id: i64) -> InfraResult<Option<Target>> {
        self.db.with_conn(|conn| {
            conn.query_row(
                "SELECT * FROM targets WHERE id = ?",
                params![target_id],
                target_from_row,
            )
            .optional()
            .map_err(InfraError::Database)
        })
    }

    pub fn list_all(&self) -> InfraResult<Vec<Target>> {
        self.db.with_conn(|conn| {
            let mut stmt =
                conn.prepare("SELECT * FROM targets ORDER BY name COLLATE NOCASE, id")?;
            let rows = stmt.query_map([], target_from_row)?;
            rows.collect::<Result<Vec<_>, _>>()
                .map_err(InfraError::Database)
        })
    }
}

fn target_from_row(row: &Row<'_>) -> rusqlite::Result<Target> {
    Ok(Target {
        id: row.get("id")?,
        name: row.get("name")?,
        domain: row.get("domain")?,
        privacy_email: row.get("privacy_email")?,
        created_at: row.get("created_at")?,
        updated_at: row.get("updated_at")?,
    })
}

// ---------------------------------------------------------------------------
// CaseRepository
// ---------------------------------------------------------------------------

pub struct CaseRepository {
    db: Arc<Database>,
}

impl CaseRepository {
    pub fn new(db: Arc<Database>) -> Self {
        Self { db }
    }

    pub fn create(&self, identity_id: i64, target_id: i64, right: CaseRight) -> InfraResult<Case> {
        self.db.with_transaction(|tx| {
            tx.execute(
                "INSERT INTO cases(
                    identity_id, target_id, right_type, status,
                    received_on, extension_notified_on,
                    deadline_jurisdiction, initial_due_on, extended_due_on,
                    holiday_dates_json, holiday_source, holiday_calendar_complete,
                    created_at, updated_at
                 ) VALUES (?, ?, ?, ?, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, datetime('now'), datetime('now'))",
                params![identity_id, target_id, right.as_str(), CaseStatus::Draft.as_str()],
            )?;
            let case_id = tx.last_insert_rowid();
            tx.execute(
                "INSERT INTO case_events(case_id, event_type, from_status, to_status, created_at)
                 VALUES (?, 'CREATED', NULL, ?, datetime('now'))",
                params![case_id, CaseStatus::Draft.as_str()],
            )?;
            let row = tx.query_row("SELECT * FROM cases WHERE id = ?", params![case_id], case_from_row_raw)?;
            case_from_raw(row)
        })
    }

    pub fn get(&self, case_id: i64) -> InfraResult<Option<Case>> {
        self.db.with_conn(|conn| {
            let raw = conn
                .query_row(
                    "SELECT * FROM cases WHERE id = ?",
                    params![case_id],
                    case_from_row_raw,
                )
                .optional()?;
            raw.map(case_from_raw).transpose()
        })
    }

    pub fn list_all(&self) -> InfraResult<Vec<Case>> {
        self.db.with_conn(|conn| {
            let mut stmt = conn.prepare("SELECT * FROM cases ORDER BY created_at DESC, id DESC")?;
            let raws = stmt
                .query_map([], case_from_row_raw)?
                .collect::<Result<Vec<_>, _>>()?;
            raws.into_iter().map(case_from_raw).collect()
        })
    }

    pub fn submit(
        &self,
        case_id: i64,
        expected: CaseStatus,
        approved_request_id: i64,
        received_on: NaiveDate,
        snapshot: &CaseDeadlineSnapshot,
    ) -> InfraResult<Case> {
        let holiday_strings: Vec<String> = snapshot
            .holiday_dates
            .iter()
            .map(|d| format_iso_date(*d))
            .collect();
        let holiday_dates_json = serde_json::to_string(&holiday_strings)
            .map_err(|e| InfraError::Schema(e.to_string()))?;

        self.db.with_transaction(|tx| {
            let changed = tx.execute(
                "UPDATE cases
                 SET status = ?, received_on = ?,
                     deadline_jurisdiction = ?, initial_due_on = ?, extended_due_on = ?,
                     holiday_dates_json = ?, holiday_source = ?, holiday_calendar_complete = ?,
                     updated_at = datetime('now')
                 WHERE id = ? AND status = ? AND received_on IS NULL",
                params![
                    CaseStatus::AwaitingResponse.as_str(),
                    format_iso_date(received_on),
                    snapshot.jurisdiction_code,
                    format_iso_date(snapshot.initial_due_on),
                    format_iso_date(snapshot.extended_due_on),
                    holiday_dates_json,
                    snapshot.holiday_source,
                    i64::from(snapshot.holiday_calendar_complete),
                    case_id,
                    expected.as_str(),
                ],
            )?;
            if changed != 1 {
                return Err(InfraError::Domain(DomainError::NotFound(
                    "Case changed, was already submitted, or no longer exists".into(),
                )));
            }

            let bound = tx.execute(
                "INSERT INTO case_submission_bindings(case_id, approved_request_id, confirmed_at)
                 SELECT ?, id, datetime('now')
                 FROM approved_outbound_requests
                 WHERE id = ? AND case_id = ?",
                params![case_id, approved_request_id, case_id],
            )?;
            if bound != 1 {
                return Err(InfraError::Domain(DomainError::NotFound(
                    "Approved request not found or does not belong to this case".into(),
                )));
            }

            tx.execute(
                "INSERT INTO case_events(case_id, event_type, from_status, to_status, created_at)
                 VALUES (?, 'REQUEST_SUBMITTED', ?, ?, datetime('now'))",
                params![
                    case_id,
                    expected.as_str(),
                    CaseStatus::AwaitingResponse.as_str()
                ],
            )?;
            let raw = tx.query_row(
                "SELECT * FROM cases WHERE id = ?",
                params![case_id],
                case_from_row_raw,
            )?;
            case_from_raw(raw)
        })
    }

    pub fn list_submission_bindings(&self) -> InfraResult<Vec<CaseSubmissionBinding>> {
        self.db.with_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT case_id, approved_request_id, confirmed_at
                 FROM case_submission_bindings
                 ORDER BY confirmed_at DESC, case_id DESC",
            )?;
            let rows = stmt.query_map([], |r| {
                Ok(CaseSubmissionBinding {
                    case_id: r.get(0)?,
                    approved_request_id: r.get(1)?,
                    confirmed_at: r.get(2)?,
                })
            })?;
            rows.collect::<Result<Vec<_>, _>>()
                .map_err(InfraError::Database)
        })
    }

    pub fn record_extension(&self, case_id: i64, notified_on: NaiveDate) -> InfraResult<Case> {
        self.db.with_transaction(|tx| {
            let changed = tx.execute(
                "UPDATE cases
                 SET extension_notified_on = ?, updated_at = datetime('now')
                 WHERE id = ? AND status = ? AND extension_notified_on IS NULL",
                params![
                    format_iso_date(notified_on),
                    case_id,
                    CaseStatus::AwaitingResponse.as_str(),
                ],
            )?;
            if changed != 1 {
                return Err(InfraError::Domain(DomainError::NotFound(
                    "Case changed, extension already recorded, or no longer awaits a response"
                        .into(),
                )));
            }
            tx.execute(
                "INSERT INTO case_events(case_id, event_type, from_status, to_status, created_at)
                 VALUES (?, 'EXTENSION_RECORDED', ?, ?, datetime('now'))",
                params![
                    case_id,
                    CaseStatus::AwaitingResponse.as_str(),
                    CaseStatus::AwaitingResponse.as_str(),
                ],
            )?;
            let raw = tx.query_row(
                "SELECT * FROM cases WHERE id = ?",
                params![case_id],
                case_from_row_raw,
            )?;
            case_from_raw(raw)
        })
    }

    pub fn transition(
        &self,
        case_id: i64,
        expected: CaseStatus,
        target: CaseStatus,
    ) -> InfraResult<Case> {
        self.db.with_transaction(|tx| {
            let changed = tx.execute(
                "UPDATE cases SET status = ?, updated_at = datetime('now')
                 WHERE id = ? AND status = ?",
                params![target.as_str(), case_id, expected.as_str()],
            )?;
            if changed != 1 {
                return Err(InfraError::Domain(DomainError::NotFound(
                    "Case changed or no longer exists".into(),
                )));
            }
            tx.execute(
                "INSERT INTO case_events(case_id, event_type, from_status, to_status, created_at)
                 VALUES (?, 'STATUS_CHANGED', ?, ?, datetime('now'))",
                params![case_id, expected.as_str(), target.as_str()],
            )?;
            let raw = tx.query_row(
                "SELECT * FROM cases WHERE id = ?",
                params![case_id],
                case_from_row_raw,
            )?;
            case_from_raw(raw)
        })
    }

    pub fn list_events(&self, case_id: i64) -> InfraResult<Vec<CaseEvent>> {
        self.db.with_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT id, case_id, event_type, from_status, to_status, created_at
                 FROM case_events
                 WHERE case_id = ?
                 ORDER BY id",
            )?;
            let rows = stmt.query_map(params![case_id], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, Option<String>>(3)?,
                    r.get::<_, Option<String>>(4)?,
                    r.get::<_, String>(5)?,
                ))
            })?;
            let mut out = Vec::new();
            for row in rows {
                let (id, cid, event_type, from_s, to_s, created_at) = row?;
                out.push(CaseEvent {
                    id,
                    case_id: cid,
                    event_type,
                    from_status: from_s.as_deref().map(CaseStatus::from_str).transpose()?,
                    to_status: to_s.as_deref().map(CaseStatus::from_str).transpose()?,
                    created_at,
                });
            }
            Ok(out)
        })
    }
}

struct RawCaseRow {
    id: i64,
    identity_id: i64,
    target_id: i64,
    right_type: String,
    status: String,
    received_on: Option<String>,
    extension_notified_on: Option<String>,
    deadline_jurisdiction: Option<String>,
    initial_due_on: Option<String>,
    extended_due_on: Option<String>,
    holiday_dates_json: Option<String>,
    holiday_source: Option<String>,
    holiday_calendar_complete: Option<i64>,
    created_at: String,
    updated_at: String,
}

fn case_from_row_raw(r: &Row<'_>) -> rusqlite::Result<RawCaseRow> {
    Ok(RawCaseRow {
        id: r.get("id")?,
        identity_id: r.get("identity_id")?,
        target_id: r.get("target_id")?,
        right_type: r.get("right_type")?,
        status: r.get("status")?,
        received_on: r.get("received_on")?,
        extension_notified_on: r.get("extension_notified_on")?,
        deadline_jurisdiction: r.get("deadline_jurisdiction")?,
        initial_due_on: r.get("initial_due_on")?,
        extended_due_on: r.get("extended_due_on")?,
        holiday_dates_json: r.get("holiday_dates_json")?,
        holiday_source: r.get("holiday_source")?,
        holiday_calendar_complete: r.get("holiday_calendar_complete")?,
        created_at: r.get("created_at")?,
        updated_at: r.get("updated_at")?,
    })
}

fn case_from_raw(raw: RawCaseRow) -> InfraResult<Case> {
    let snapshot = match (
        raw.deadline_jurisdiction,
        raw.initial_due_on,
        raw.extended_due_on,
        raw.holiday_dates_json,
        raw.holiday_source,
        raw.holiday_calendar_complete,
    ) {
        (None, None, None, None, None, None) => None,
        (Some(jur), Some(init_s), Some(ext_s), Some(hol_json), Some(src), Some(comp)) => {
            if comp != 0 && comp != 1 {
                return Err(InfraError::Schema(
                    "Persisted holiday calendar completeness is invalid".into(),
                ));
            }
            let raw_dates: Vec<String> = serde_json::from_str(&hol_json).map_err(|_| {
                InfraError::Schema("Persisted case deadline snapshot is malformed".into())
            })?;
            let holiday_dates = raw_dates
                .iter()
                .map(|d| parse_iso_date(d))
                .collect::<DomainResult<Vec<_>>>()?;
            Some(CaseDeadlineSnapshot {
                jurisdiction_code: jur,
                initial_due_on: parse_iso_date(&init_s)?,
                extended_due_on: parse_iso_date(&ext_s)?,
                holiday_dates,
                holiday_source: src,
                holiday_calendar_complete: comp == 1,
            })
        }
        _ => {
            return Err(InfraError::Schema(
                "Persisted case deadline snapshot is incomplete".into(),
            ));
        }
    };

    Ok(Case {
        id: raw.id,
        identity_id: raw.identity_id,
        target_id: raw.target_id,
        right: CaseRight::from_str(&raw.right_type)?,
        status: CaseStatus::from_str(&raw.status)?,
        created_at: raw.created_at,
        updated_at: raw.updated_at,
        received_on: raw.received_on,
        extension_notified_on: raw.extension_notified_on,
        deadline_snapshot: snapshot,
    })
}

// ---------------------------------------------------------------------------
// ApprovedOutboundRequestRepository
// ---------------------------------------------------------------------------

pub struct ApprovedOutboundRequestRepository {
    db: Arc<Database>,
    sensitive: Arc<SensitiveStore>,
}

impl ApprovedOutboundRequestRepository {
    pub fn new(db: Arc<Database>, sensitive: Arc<SensitiveStore>) -> Self {
        Self { db, sensitive }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn create(
        &self,
        case_id: i64,
        recipient_name: &str,
        recipient_email: &str,
        subject: &str,
        body: &str,
        legal_basis: &str,
        identifier_ids: &[i64],
        erasure_ground: Option<ErasureGround>,
        approved_at: &str,
    ) -> InfraResult<ApprovedOutboundRequest> {
        let email_enc = self.sensitive.encrypt_text(recipient_email)?;
        let subject_enc = self.sensitive.encrypt_text(subject)?;
        let body_enc = self.sensitive.encrypt_text(body)?;
        let ids_json =
            serde_json::to_string(identifier_ids).map_err(|e| InfraError::Schema(e.to_string()))?;

        self.db.with_transaction(|tx| {
            tx.execute(
                "INSERT INTO approved_outbound_requests(
                    case_id, recipient_name, recipient_email_enc, subject_enc, body_enc,
                    legal_basis, identifier_ids_json, erasure_ground, approved_at
                 ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
                params![
                    case_id,
                    recipient_name,
                    email_enc,
                    subject_enc,
                    body_enc,
                    legal_basis,
                    ids_json,
                    erasure_ground.map(ErasureGround::as_str),
                    approved_at,
                ],
            )?;
            let id = tx.last_insert_rowid();
            Ok(ApprovedOutboundRequest {
                id,
                case_id,
                recipient_name: recipient_name.to_owned(),
                recipient_email: recipient_email.to_owned(),
                subject: subject.to_owned(),
                body: body.to_owned(),
                legal_basis: legal_basis.to_owned(),
                identifier_ids: identifier_ids.to_vec(),
                erasure_ground,
                approved_at: approved_at.to_owned(),
            })
        })
    }

    /// Decrypts a single approved payload on explicit demand (never during bootstrap).
    pub fn get(&self, request_id: i64) -> InfraResult<Option<ApprovedOutboundRequest>> {
        self.db.with_conn(|conn| {
            let row = conn
                .query_row(
                    "SELECT id, case_id, recipient_name, recipient_email_enc, subject_enc, body_enc,
                            legal_basis, identifier_ids_json, erasure_ground, approved_at
                     FROM approved_outbound_requests WHERE id = ?",
                    params![request_id],
                    |r| {
                        Ok((
                            r.get::<_, i64>(0)?,
                            r.get::<_, i64>(1)?,
                            r.get::<_, String>(2)?,
                            r.get::<_, Vec<u8>>(3)?,
                            r.get::<_, Vec<u8>>(4)?,
                            r.get::<_, Vec<u8>>(5)?,
                            r.get::<_, String>(6)?,
                            r.get::<_, String>(7)?,
                            r.get::<_, Option<String>>(8)?,
                            r.get::<_, String>(9)?,
                        ))
                    },
                )
                .optional()?;

            let Some((
                id,
                case_id,
                recipient_name,
                email_enc,
                subject_enc,
                body_enc,
                legal_basis,
                ids_json,
                ground_str,
                approved_at,
            )) = row
            else {
                return Ok(None);
            };
            let (identifier_ids, erasure_ground) =
                parse_approved_metadata(&ids_json, ground_str.as_deref())?;
            Ok(Some(ApprovedOutboundRequest {
                id,
                case_id,
                recipient_name,
                recipient_email: self.sensitive.decrypt_text(&email_enc)?,
                subject: self.sensitive.decrypt_text(&subject_enc)?,
                body: self.sensitive.decrypt_text(&body_enc)?,
                legal_basis,
                identifier_ids,
                erasure_ground,
                approved_at,
            }))
        })
    }

    /// Metadata-only projection (lazy decryption invariant: never reads or decrypts ciphertext columns).
    pub fn list_summaries(&self) -> InfraResult<Vec<ApprovedOutboundRequestSummary>> {
        self.db.with_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT id, case_id, recipient_name, legal_basis,
                        identifier_ids_json, erasure_ground, approved_at
                 FROM approved_outbound_requests
                 ORDER BY approved_at DESC, id DESC",
            )?;
            let rows = stmt.query_map([], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, Option<String>>(5)?,
                    r.get::<_, String>(6)?,
                ))
            })?;
            let mut out = Vec::new();
            for row in rows {
                let (id, case_id, recipient_name, legal_basis, ids_json, ground_str, approved_at) =
                    row?;
                let (identifier_ids, erasure_ground) =
                    parse_approved_metadata(&ids_json, ground_str.as_deref())?;
                out.push(ApprovedOutboundRequestSummary {
                    id,
                    case_id,
                    recipient_name,
                    legal_basis,
                    identifier_ids,
                    erasure_ground,
                    approved_at,
                });
            }
            Ok(out)
        })
    }
}

fn parse_approved_metadata(
    ids_json: &str,
    ground_str: Option<&str>,
) -> InfraResult<(Vec<i64>, Option<ErasureGround>)> {
    let raw_ids: Vec<i64> = serde_json::from_str(ids_json).map_err(|_| {
        InfraError::Schema("Persisted approved outbound request metadata is malformed".into())
    })?;
    let mut seen = HashSet::with_capacity(raw_ids.len());
    for &id in &raw_ids {
        if id <= 0 || !seen.insert(id) {
            return Err(InfraError::Schema(
                "Persisted approved outbound request metadata is malformed".into(),
            ));
        }
    }
    let ground = ground_str.map(ErasureGround::from_str).transpose()?;
    Ok((raw_ids, ground))
}

// ---------------------------------------------------------------------------
// DeliveryEventRepository
// ---------------------------------------------------------------------------

pub struct DeliveryEventRepository {
    db: Arc<Database>,
}

impl DeliveryEventRepository {
    pub fn new(db: Arc<Database>) -> Self {
        Self { db }
    }

    pub fn record(
        &self,
        attempt_id: &str,
        approved_request_id: i64,
        event_type: DeliveryEventType,
        created_at: &str,
    ) -> InfraResult<DeliveryEvent> {
        let normalized = attempt_id.trim();
        if normalized.is_empty() {
            return Err(InfraError::Domain(DomainError::Validation(
                "Delivery attempt id cannot be empty".into(),
            )));
        }
        if approved_request_id <= 0 {
            return Err(InfraError::Domain(DomainError::Validation(
                "Approved request id must be positive".into(),
            )));
        }
        self.db.with_transaction(|tx| {
            tx.execute(
                "INSERT INTO outbound_delivery_events(attempt_id, approved_request_id, event_type, created_at)
                 VALUES (?, ?, ?, ?)",
                params![normalized, approved_request_id, event_type.as_str(), created_at],
            )?;
            let id = tx.last_insert_rowid();
            Ok(DeliveryEvent {
                id,
                attempt_id: normalized.to_owned(),
                approved_request_id,
                event_type,
                created_at: created_at.to_owned(),
            })
        })
    }

    pub fn list_events(&self) -> InfraResult<Vec<DeliveryEvent>> {
        self.db.with_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT id, attempt_id, approved_request_id, event_type, created_at
                 FROM outbound_delivery_events
                 ORDER BY id DESC",
            )?;
            map_delivery_events(stmt.query_map([], delivery_event_raw)?)
        })
    }

    pub fn list_latest_events(&self) -> InfraResult<Vec<DeliveryEvent>> {
        self.db.with_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT event.id, event.attempt_id, event.approved_request_id,
                        event.event_type, event.created_at
                 FROM outbound_delivery_events AS event
                 JOIN (
                     SELECT approved_request_id, MAX(id) AS latest_id
                     FROM outbound_delivery_events
                     GROUP BY approved_request_id
                 ) AS latest ON latest.latest_id = event.id
                 ORDER BY event.id DESC",
            )?;
            map_delivery_events(stmt.query_map([], delivery_event_raw)?)
        })
    }
}

type RawDeliveryRow = (i64, String, i64, String, String);

fn delivery_event_raw(r: &Row<'_>) -> rusqlite::Result<RawDeliveryRow> {
    Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
}

fn map_delivery_events(
    rows: impl Iterator<Item = rusqlite::Result<RawDeliveryRow>>,
) -> InfraResult<Vec<DeliveryEvent>> {
    let mut out = Vec::new();
    for row in rows {
        let (id, attempt_id, approved_request_id, event_str, created_at) = row?;
        out.push(DeliveryEvent {
            id,
            attempt_id,
            approved_request_id,
            event_type: DeliveryEventType::from_str(&event_str)?,
            created_at,
        });
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// CaseResponseRepository
// ---------------------------------------------------------------------------

pub struct CaseResponseRepository {
    db: Arc<Database>,
    sensitive: Arc<SensitiveStore>,
}

impl CaseResponseRepository {
    pub fn new(db: Arc<Database>, sensitive: Arc<SensitiveStore>) -> Self {
        Self { db, sensitive }
    }

    pub fn create(
        &self,
        case_id: i64,
        channel: ResponseChannel,
        received_on: NaiveDate,
        sender: Option<&str>,
        subject: Option<&str>,
        body: &str,
    ) -> InfraResult<CaseResponse> {
        let sender_enc = match sender {
            Some(s) => Some(self.sensitive.encrypt_text(s)?),
            None => None,
        };
        let subject_enc = match subject {
            Some(s) => Some(self.sensitive.encrypt_text(s)?),
            None => None,
        };
        let body_enc = self.sensitive.encrypt_text(body)?;

        self.db.with_transaction(|tx| {
            let inserted = tx.execute(
                "INSERT INTO case_responses(
                    case_id, channel, received_on, sender_enc, subject_enc, body_enc, recorded_at
                 )
                 SELECT id, ?, ?, ?, ?, ?, datetime('now')
                 FROM cases
                 WHERE id = ? AND status = 'AWAITING_RESPONSE'",
                params![
                    channel.as_str(),
                    format_iso_date(received_on),
                    sender_enc,
                    subject_enc,
                    body_enc,
                    case_id,
                ],
            )?;
            if inserted != 1 {
                return Err(InfraError::Domain(DomainError::NotFound(
                    "Case changed, does not exist, or no longer awaits a response".into(),
                )));
            }
            let id = tx.last_insert_rowid();
            let recorded_at: String = tx.query_row(
                "SELECT recorded_at FROM case_responses WHERE id = ?",
                params![id],
                |r| r.get(0),
            )?;
            Ok(CaseResponse {
                id,
                case_id,
                channel,
                received_on,
                sender: sender.map(ToOwned::to_owned),
                subject: subject.map(ToOwned::to_owned),
                body: body.to_owned(),
                recorded_at,
            })
        })
    }

    /// Explicit lazy decryption when user opens one response.
    pub fn get(&self, response_id: i64) -> InfraResult<Option<CaseResponse>> {
        self.db.with_conn(|conn| {
            let row = conn
                .query_row(
                    "SELECT id, case_id, channel, received_on, sender_enc, subject_enc, body_enc, recorded_at
                     FROM case_responses WHERE id = ?",
                    params![response_id],
                    |r| {
                        Ok((
                            r.get::<_, i64>(0)?,
                            r.get::<_, i64>(1)?,
                            r.get::<_, String>(2)?,
                            r.get::<_, String>(3)?,
                            r.get::<_, Option<Vec<u8>>>(4)?,
                            r.get::<_, Option<Vec<u8>>>(5)?,
                            r.get::<_, Vec<u8>>(6)?,
                            r.get::<_, String>(7)?,
                        ))
                    },
                )
                .optional()?;

            let Some((id, case_id, ch_s, rec_s, sender_enc, subject_enc, body_enc, recorded_at)) =
                row
            else {
                return Ok(None);
            };
            Ok(Some(CaseResponse {
                id,
                case_id,
                channel: ResponseChannel::from_str(&ch_s)?,
                received_on: parse_iso_date(&rec_s)?,
                sender: sender_enc
                    .as_deref()
                    .map(|b| self.sensitive.decrypt_text(b))
                    .transpose()?,
                subject: subject_enc
                    .as_deref()
                    .map(|b| self.sensitive.decrypt_text(b))
                    .transpose()?,
                body: self.sensitive.decrypt_text(&body_enc)?,
                recorded_at,
            }))
        })
    }

    /// Metadata-only listing (never reads or decrypts `body_enc`/`sender_enc`/`subject_enc`).
    pub fn list_summaries(&self, case_id: i64) -> InfraResult<Vec<CaseResponseSummary>> {
        self.db.with_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT id, case_id, channel, received_on, recorded_at
                 FROM case_responses
                 WHERE case_id = ?
                 ORDER BY received_on DESC, id DESC",
            )?;
            let rows = stmt.query_map(params![case_id], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                ))
            })?;
            let mut out = Vec::new();
            for row in rows {
                let (id, cid, ch_s, rec_s, recorded_at) = row?;
                out.push(CaseResponseSummary {
                    id,
                    case_id: cid,
                    channel: ResponseChannel::from_str(&ch_s)?,
                    received_on: parse_iso_date(&rec_s)?,
                    recorded_at,
                });
            }
            Ok(out)
        })
    }
}

// ---------------------------------------------------------------------------
// InvestigationRepository
// ---------------------------------------------------------------------------

pub struct NewEvidenceRow {
    pub kind: EvidenceKind,
    pub provenance: EvidenceProvenance,
    pub value: Option<String>,
    pub source_locator: Option<String>,
}

pub struct InvestigationRepository {
    db: Arc<Database>,
    sensitive: Arc<SensitiveStore>,
}

impl InvestigationRepository {
    pub fn new(db: Arc<Database>, sensitive: Arc<SensitiveStore>) -> Self {
        Self { db, sensitive }
    }

    pub fn create_investigation(
        &self,
        identity_id: i64,
        title: Option<&str>,
    ) -> InfraResult<Investigation> {
        let title_enc = match title {
            Some(t) if !t.is_empty() => Some(self.sensitive.encrypt_text(t)?),
            _ => None,
        };
        self.db.with_transaction(|tx| {
            tx.execute(
                "INSERT INTO investigations(identity_id, title_enc, status, created_at, updated_at)
                 VALUES (?, ?, ?, datetime('now'), datetime('now'))",
                params![identity_id, title_enc, InvestigationStatus::Open.as_str()],
            )?;
            let id = tx.last_insert_rowid();
            let (created_at, updated_at): (String, String) = tx.query_row(
                "SELECT created_at, updated_at FROM investigations WHERE id = ?",
                params![id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            Ok(Investigation {
                id,
                identity_id,
                title: title.map(ToOwned::to_owned),
                status: InvestigationStatus::Open,
                created_at,
                updated_at,
            })
        })
    }

    pub fn get_investigation(&self, investigation_id: i64) -> InfraResult<Option<Investigation>> {
        self.db.with_conn(|conn| {
            let row = conn
                .query_row(
                    "SELECT id, identity_id, title_enc, status, created_at, updated_at
                     FROM investigations WHERE id = ?",
                    params![investigation_id],
                    |r| {
                        Ok((
                            r.get::<_, i64>(0)?,
                            r.get::<_, i64>(1)?,
                            r.get::<_, Option<Vec<u8>>>(2)?,
                            r.get::<_, String>(3)?,
                            r.get::<_, String>(4)?,
                            r.get::<_, String>(5)?,
                        ))
                    },
                )
                .optional()?;
            match row {
                None => Ok(None),
                Some((id, identity_id, title_enc, status_s, created_at, updated_at)) => {
                    Ok(Some(Investigation {
                        id,
                        identity_id,
                        title: title_enc
                            .as_deref()
                            .map(|b| self.sensitive.decrypt_text(b))
                            .transpose()?,
                        status: InvestigationStatus::from_str(&status_s)?,
                        created_at,
                        updated_at,
                    }))
                }
            }
        })
    }

    pub fn list_investigations(&self) -> InfraResult<Vec<Investigation>> {
        self.db.with_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT id, identity_id, title_enc, status, created_at, updated_at
                 FROM investigations
                 ORDER BY created_at DESC, id DESC",
            )?;
            let rows = stmt.query_map([], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, Option<Vec<u8>>>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, String>(5)?,
                ))
            })?;
            let mut out = Vec::new();
            for row in rows {
                let (id, identity_id, title_enc, status_s, created_at, updated_at) = row?;
                out.push(Investigation {
                    id,
                    identity_id,
                    title: title_enc
                        .as_deref()
                        .map(|b| self.sensitive.decrypt_text(b))
                        .transpose()?,
                    status: InvestigationStatus::from_str(&status_s)?,
                    created_at,
                    updated_at,
                });
            }
            Ok(out)
        })
    }

    pub fn transition_investigation(
        &self,
        investigation_id: i64,
        expected: InvestigationStatus,
        target: InvestigationStatus,
    ) -> InfraResult<Investigation> {
        self.db.with_transaction(|tx| {
            let changed = tx.execute(
                "UPDATE investigations SET status = ?, updated_at = datetime('now')
                 WHERE id = ? AND status = ?",
                params![target.as_str(), investigation_id, expected.as_str()],
            )?;
            if changed != 1 {
                return Err(InfraError::Domain(DomainError::NotFound(
                    "Investigation changed or no longer exists".into(),
                )));
            }
            let (identity_id, title_enc, created_at, updated_at): (
                i64,
                Option<Vec<u8>>,
                String,
                String,
            ) = tx.query_row(
                "SELECT identity_id, title_enc, created_at, updated_at
                 FROM investigations WHERE id = ?",
                params![investigation_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )?;
            Ok(Investigation {
                id: investigation_id,
                identity_id,
                title: title_enc
                    .as_deref()
                    .map(|b| self.sensitive.decrypt_text(b))
                    .transpose()?,
                status: target,
                created_at,
                updated_at,
            })
        })
    }

    pub fn add_artifact_metadata(
        &self,
        investigation_id: i64,
        storage_key: &str,
        kind: ArtifactKind,
        media_type: &str,
        payload: &[u8],
        role: ArtifactRole,
    ) -> InfraResult<Artifact> {
        let hash_hex = hex::encode(Sha256::digest(payload));
        let content_hash_enc = self.sensitive.encrypt_text(&hash_hex)?;
        self.db.with_transaction(|tx| {
            tx.execute(
                "INSERT INTO artifacts(storage_key, kind, media_type, byte_size, content_hash_enc, created_at)
                 VALUES (?, ?, ?, ?, ?, datetime('now'))",
                params![
                    storage_key,
                    kind.as_str(),
                    media_type,
                    payload.len() as i64,
                    content_hash_enc,
                ],
            )?;
            let artifact_id = tx.last_insert_rowid();
            tx.execute(
                "INSERT INTO investigation_artifacts(investigation_id, artifact_id, role, attached_at)
                 VALUES (?, ?, ?, datetime('now'))",
                params![investigation_id, artifact_id, role.as_str()],
            )?;
            let created_at: String = tx.query_row(
                "SELECT created_at FROM artifacts WHERE id = ?",
                params![artifact_id],
                |r| r.get(0),
            )?;
            Ok(Artifact {
                id: artifact_id,
                storage_key: storage_key.to_owned(),
                kind,
                media_type: media_type.to_owned(),
                byte_size: payload.len(),
                created_at,
            })
        })
    }

    /// Atomically persists a fetched reference artifact together with all its evidence rows
    /// (request marker, redirect hops, final URL, and deterministic findings) in ONE transaction.
    pub fn record_research_unit(
        &self,
        investigation_id: i64,
        storage_key: &str,
        media_type: &str,
        payload: &[u8],
        evidence_rows: &[NewEvidenceRow],
    ) -> InfraResult<(Artifact, Vec<Evidence>)> {
        let hash_hex = hex::encode(Sha256::digest(payload));
        let content_hash_enc = self.sensitive.encrypt_text(&hash_hex)?;

        let mut encrypted_rows = Vec::with_capacity(evidence_rows.len());
        for row in evidence_rows {
            let val_enc = row
                .value
                .as_deref()
                .map(|v| self.sensitive.encrypt_text(v))
                .transpose()?;
            let loc_enc = row
                .source_locator
                .as_deref()
                .map(|l| self.sensitive.encrypt_text(l))
                .transpose()?;
            encrypted_rows.push((row, val_enc, loc_enc));
        }

        self.db.with_transaction(|tx| {
            tx.execute(
                "INSERT INTO artifacts(storage_key, kind, media_type, byte_size, content_hash_enc, created_at)
                 VALUES (?, ?, ?, ?, ?, datetime('now'))",
                params![
                    storage_key,
                    ArtifactKind::Text.as_str(),
                    media_type,
                    payload.len() as i64,
                    content_hash_enc,
                ],
            )?;
            let artifact_id = tx.last_insert_rowid();
            tx.execute(
                "INSERT INTO investigation_artifacts(investigation_id, artifact_id, role, attached_at)
                 VALUES (?, ?, ?, datetime('now'))",
                params![investigation_id, artifact_id, ArtifactRole::Reference.as_str()],
            )?;
            let art_created_at: String = tx.query_row(
                "SELECT created_at FROM artifacts WHERE id = ?",
                params![artifact_id],
                |r| r.get(0),
            )?;
            let artifact = Artifact {
                id: artifact_id,
                storage_key: storage_key.to_owned(),
                kind: ArtifactKind::Text,
                media_type: media_type.to_owned(),
                byte_size: payload.len(),
                created_at: art_created_at,
            };

            let mut created = Vec::with_capacity(encrypted_rows.len());
            for (row, val_enc, loc_enc) in &encrypted_rows {
                tx.execute(
                    "INSERT INTO evidence(
                        investigation_id, artifact_id, kind, provenance, value_enc, source_locator_enc, created_at
                     ) VALUES (?, ?, ?, ?, ?, ?, datetime('now'))",
                    params![
                        investigation_id,
                        artifact_id,
                        row.kind.as_str(),
                        row.provenance.as_str(),
                        val_enc,
                        loc_enc,
                    ],
                )?;
                let ev_id = tx.last_insert_rowid();
                let ev_created_at: String = tx.query_row(
                    "SELECT created_at FROM evidence WHERE id = ?",
                    params![ev_id],
                    |r| r.get(0),
                )?;
                created.push(Evidence {
                    id: ev_id,
                    investigation_id,
                    artifact_id: Some(artifact_id),
                    kind: row.kind,
                    provenance: row.provenance,
                    value: row.value.clone(),
                    source_locator: row.source_locator.clone(),
                    created_at: ev_created_at,
                });
            }
            Ok((artifact, created))
        })
    }

    pub fn list_artifacts(&self, investigation_id: i64) -> InfraResult<Vec<Artifact>> {
        self.db.with_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT a.id, a.storage_key, a.kind, a.media_type, a.byte_size, a.created_at
                 FROM artifacts AS a
                 JOIN investigation_artifacts AS ia ON ia.artifact_id = a.id
                 WHERE ia.investigation_id = ?
                 ORDER BY ia.attached_at, a.id",
            )?;
            let rows = stmt.query_map(params![investigation_id], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, i64>(4)?,
                    r.get::<_, String>(5)?,
                ))
            })?;
            let mut out = Vec::new();
            for row in rows {
                let (id, storage_key, kind_s, media_type, byte_size, created_at) = row?;
                out.push(Artifact {
                    id,
                    storage_key,
                    kind: ArtifactKind::from_str(&kind_s)?,
                    media_type,
                    byte_size: usize::try_from(byte_size).unwrap_or(0),
                    created_at,
                });
            }
            Ok(out)
        })
    }

    pub fn add_evidence(
        &self,
        investigation_id: i64,
        artifact_id: Option<i64>,
        kind: EvidenceKind,
        provenance: EvidenceProvenance,
        value: Option<&str>,
        source_locator: Option<&str>,
    ) -> InfraResult<Evidence> {
        let val_enc = value.map(|v| self.sensitive.encrypt_text(v)).transpose()?;
        let loc_enc = source_locator
            .map(|l| self.sensitive.encrypt_text(l))
            .transpose()?;
        self.db.with_transaction(|tx| {
            if let Some(aid) = artifact_id {
                let attached: Option<i64> = tx
                    .query_row(
                        "SELECT 1 FROM investigation_artifacts WHERE investigation_id = ? AND artifact_id = ?",
                        params![investigation_id, aid],
                        |r| r.get(0),
                    )
                    .optional()?;
                if attached.is_none() {
                    return Err(InfraError::Domain(DomainError::Validation(
                        "Evidence artifact is not attached to this investigation".into(),
                    )));
                }
            }
            tx.execute(
                "INSERT INTO evidence(
                    investigation_id, artifact_id, kind, provenance, value_enc, source_locator_enc, created_at
                 ) VALUES (?, ?, ?, ?, ?, ?, datetime('now'))",
                params![
                    investigation_id,
                    artifact_id,
                    kind.as_str(),
                    provenance.as_str(),
                    val_enc,
                    loc_enc,
                ],
            )?;
            let id = tx.last_insert_rowid();
            let created_at: String = tx.query_row(
                "SELECT created_at FROM evidence WHERE id = ?",
                params![id],
                |r| r.get(0),
            )?;
            Ok(Evidence {
                id,
                investigation_id,
                artifact_id,
                kind,
                provenance,
                value: value.map(ToOwned::to_owned),
                source_locator: source_locator.map(ToOwned::to_owned),
                created_at,
            })
        })
    }

    pub fn add_evidence_batch(
        &self,
        investigation_id: i64,
        artifact_id: i64,
        rows: &[NewEvidenceRow],
    ) -> InfraResult<Vec<Evidence>> {
        if rows.is_empty() {
            return Ok(Vec::new());
        }
        let mut encrypted = Vec::with_capacity(rows.len());
        for row in rows {
            let val_enc = row
                .value
                .as_deref()
                .map(|v| self.sensitive.encrypt_text(v))
                .transpose()?;
            let loc_enc = row
                .source_locator
                .as_deref()
                .map(|l| self.sensitive.encrypt_text(l))
                .transpose()?;
            encrypted.push((row, val_enc, loc_enc));
        }

        self.db.with_transaction(|tx| {
            let attached: Option<i64> = tx
                .query_row(
                    "SELECT 1 FROM investigation_artifacts WHERE investigation_id = ? AND artifact_id = ?",
                    params![investigation_id, artifact_id],
                    |r| r.get(0),
                )
                .optional()?;
            if attached.is_none() {
                return Err(InfraError::Domain(DomainError::Validation(
                    "Evidence artifact is not attached to this investigation".into(),
                )));
            }
            let mut created = Vec::with_capacity(encrypted.len());
            for (row, val_enc, loc_enc) in &encrypted {
                tx.execute(
                    "INSERT INTO evidence(
                        investigation_id, artifact_id, kind, provenance, value_enc, source_locator_enc, created_at
                     ) VALUES (?, ?, ?, ?, ?, ?, datetime('now'))",
                    params![
                        investigation_id,
                        artifact_id,
                        row.kind.as_str(),
                        row.provenance.as_str(),
                        val_enc,
                        loc_enc,
                    ],
                )?;
                let id = tx.last_insert_rowid();
                let created_at: String = tx.query_row(
                    "SELECT created_at FROM evidence WHERE id = ?",
                    params![id],
                    |r| r.get(0),
                )?;
                created.push(Evidence {
                    id,
                    investigation_id,
                    artifact_id: Some(artifact_id),
                    kind: row.kind,
                    provenance: row.provenance,
                    value: row.value.clone(),
                    source_locator: row.source_locator.clone(),
                    created_at,
                });
            }
            Ok(created)
        })
    }

    pub fn list_evidence(&self, investigation_id: i64) -> InfraResult<Vec<Evidence>> {
        self.db.with_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT id, investigation_id, artifact_id, kind, provenance, value_enc, source_locator_enc, created_at
                 FROM evidence
                 WHERE investigation_id = ?
                 ORDER BY id",
            )?;
            let rows = stmt.query_map(params![investigation_id], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, Option<i64>>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, Option<Vec<u8>>>(5)?,
                    r.get::<_, Option<Vec<u8>>>(6)?,
                    r.get::<_, String>(7)?,
                ))
            })?;
            let mut out = Vec::new();
            for row in rows {
                let (id, inv_id, art_id, kind_s, prov_s, val_enc, loc_enc, created_at) = row?;
                out.push(Evidence {
                    id,
                    investigation_id: inv_id,
                    artifact_id: art_id,
                    kind: EvidenceKind::from_str(&kind_s)?,
                    provenance: EvidenceProvenance::from_str(&prov_s)?,
                    value: val_enc
                        .as_deref()
                        .map(|b| self.sensitive.decrypt_text(b))
                        .transpose()?,
                    source_locator: loc_enc
                        .as_deref()
                        .map(|b| self.sensitive.decrypt_text(b))
                        .transpose()?,
                    created_at,
                });
            }
            Ok(out)
        })
    }

    pub fn create_claim(
        &self,
        investigation_id: i64,
        statement: &str,
        provenance: ClaimProvenance,
        confidence: Option<f64>,
    ) -> InfraResult<Claim> {
        let statement_enc = self.sensitive.encrypt_text(statement)?;
        self.db.with_transaction(|tx| {
            tx.execute(
                "INSERT INTO claims(
                    investigation_id, statement_enc, status, provenance, confidence, created_at, updated_at
                 ) VALUES (?, ?, ?, ?, ?, datetime('now'), datetime('now'))",
                params![
                    investigation_id,
                    statement_enc,
                    ClaimStatus::Hypothesis.as_str(),
                    provenance.as_str(),
                    confidence,
                ],
            )?;
            let id = tx.last_insert_rowid();
            let (created_at, updated_at): (String, String) = tx.query_row(
                "SELECT created_at, updated_at FROM claims WHERE id = ?",
                params![id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            Ok(Claim {
                id,
                investigation_id,
                statement: statement.to_owned(),
                status: ClaimStatus::Hypothesis,
                provenance,
                confidence,
                created_at,
                updated_at,
            })
        })
    }

    pub fn create_model_claim_with_supporting_evidence(
        &self,
        investigation_id: i64,
        statement: &str,
        confidence: f64,
        evidence_ids: &[i64],
    ) -> InfraResult<Claim> {
        if evidence_ids.is_empty() {
            return Err(InfraError::Domain(DomainError::Validation(
                "Model claim requires supporting evidence".into(),
            )));
        }
        let statement_enc = self.sensitive.encrypt_text(statement)?;
        self.db.with_transaction(|tx| {
            let mut found = HashSet::with_capacity(evidence_ids.len());
            for &eid in evidence_ids {
                let exists: Option<i64> = tx
                    .query_row(
                        "SELECT id FROM evidence WHERE investigation_id = ? AND id = ?",
                        params![investigation_id, eid],
                        |r| r.get(0),
                    )
                    .optional()?;
                if let Some(id) = exists {
                    found.insert(id);
                }
            }
            if found.len() != evidence_ids.len() {
                return Err(InfraError::Domain(DomainError::Validation(
                    "Model claim evidence must belong to this investigation".into(),
                )));
            }

            tx.execute(
                "INSERT INTO claims(
                    investigation_id, statement_enc, status, provenance, confidence, created_at, updated_at
                 ) VALUES (?, ?, ?, ?, ?, datetime('now'), datetime('now'))",
                params![
                    investigation_id,
                    statement_enc,
                    ClaimStatus::Hypothesis.as_str(),
                    ClaimProvenance::ModelInference.as_str(),
                    confidence,
                ],
            )?;
            let claim_id = tx.last_insert_rowid();
            for &eid in evidence_ids {
                tx.execute(
                    "INSERT INTO claim_evidence(claim_id, evidence_id, relation, attached_at)
                     VALUES (?, ?, ?, datetime('now'))",
                    params![claim_id, eid, EvidenceRelation::Supports.as_str()],
                )?;
            }
            let (created_at, updated_at): (String, String) = tx.query_row(
                "SELECT created_at, updated_at FROM claims WHERE id = ?",
                params![claim_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            Ok(Claim {
                id: claim_id,
                investigation_id,
                statement: statement.to_owned(),
                status: ClaimStatus::Hypothesis,
                provenance: ClaimProvenance::ModelInference,
                confidence: Some(confidence),
                created_at,
                updated_at,
            })
        })
    }

    pub fn list_claims(&self, investigation_id: i64) -> InfraResult<Vec<Claim>> {
        self.db.with_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT id, investigation_id, statement_enc, status, provenance, confidence, created_at, updated_at
                 FROM claims
                 WHERE investigation_id = ?
                 ORDER BY id",
            )?;
            let rows = stmt.query_map(params![investigation_id], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, Vec<u8>>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, Option<f64>>(5)?,
                    r.get::<_, String>(6)?,
                    r.get::<_, String>(7)?,
                ))
            })?;
            let mut out = Vec::new();
            for row in rows {
                let (id, inv_id, stmt_enc, status_s, prov_s, conf, created_at, updated_at) = row?;
                out.push(Claim {
                    id,
                    investigation_id: inv_id,
                    statement: self.sensitive.decrypt_text(&stmt_enc)?,
                    status: ClaimStatus::from_str(&status_s)?,
                    provenance: ClaimProvenance::from_str(&prov_s)?,
                    confidence: conf,
                    created_at,
                    updated_at,
                });
            }
            Ok(out)
        })
    }

    pub fn get_claim(&self, claim_id: i64) -> InfraResult<Option<Claim>> {
        self.db.with_conn(|conn| {
            let row = conn
                .query_row(
                    "SELECT id, investigation_id, statement_enc, status, provenance, confidence, created_at, updated_at
                     FROM claims WHERE id = ?",
                    params![claim_id],
                    |r| {
                        Ok((
                            r.get::<_, i64>(0)?,
                            r.get::<_, i64>(1)?,
                            r.get::<_, Vec<u8>>(2)?,
                            r.get::<_, String>(3)?,
                            r.get::<_, String>(4)?,
                            r.get::<_, Option<f64>>(5)?,
                            r.get::<_, String>(6)?,
                            r.get::<_, String>(7)?,
                        ))
                    },
                )
                .optional()?;
            match row {
                None => Ok(None),
                Some((id, inv_id, stmt_enc, status_s, prov_s, conf, created_at, updated_at)) => {
                    Ok(Some(Claim {
                        id,
                        investigation_id: inv_id,
                        statement: self.sensitive.decrypt_text(&stmt_enc)?,
                        status: ClaimStatus::from_str(&status_s)?,
                        provenance: ClaimProvenance::from_str(&prov_s)?,
                        confidence: conf,
                        created_at,
                        updated_at,
                    }))
                }
            }
        })
    }

    pub fn attach_evidence(
        &self,
        claim_id: i64,
        evidence_id: i64,
        relation: EvidenceRelation,
    ) -> InfraResult<()> {
        self.db.with_transaction(|tx| {
            let claim_inv: Option<i64> = tx
                .query_row(
                    "SELECT investigation_id FROM claims WHERE id = ?",
                    params![claim_id],
                    |r| r.get(0),
                )
                .optional()?;
            let ev_inv: Option<i64> = tx
                .query_row(
                    "SELECT investigation_id FROM evidence WHERE id = ?",
                    params![evidence_id],
                    |r| r.get(0),
                )
                .optional()?;
            let (Some(c_inv), Some(e_inv)) = (claim_inv, ev_inv) else {
                return Err(InfraError::Domain(DomainError::NotFound(
                    "Claim or evidence does not exist".into(),
                )));
            };
            if c_inv != e_inv {
                return Err(InfraError::Domain(DomainError::Validation(
                    "Claim and evidence must belong to the same investigation".into(),
                )));
            }
            tx.execute(
                "INSERT INTO claim_evidence(claim_id, evidence_id, relation, attached_at)
                 VALUES (?, ?, ?, datetime('now'))
                 ON CONFLICT(claim_id, evidence_id) DO UPDATE SET
                    relation = excluded.relation,
                    attached_at = excluded.attached_at",
                params![claim_id, evidence_id, relation.as_str()],
            )?;
            Ok(())
        })
    }

    pub fn supporting_evidence_count(&self, claim_id: i64) -> InfraResult<usize> {
        self.db.with_conn(|conn| {
            let count: i64 = conn.query_row(
                "SELECT COUNT(*) FROM claim_evidence WHERE claim_id = ? AND relation = ?",
                params![claim_id, EvidenceRelation::Supports.as_str()],
                |r| r.get(0),
            )?;
            Ok(usize::try_from(count).unwrap_or(0))
        })
    }

    pub fn update_claim_status(
        &self,
        claim_id: i64,
        expected: ClaimStatus,
        target: ClaimStatus,
    ) -> InfraResult<Claim> {
        self.db.with_transaction(|tx| {
            let changed = tx.execute(
                "UPDATE claims SET status = ?, updated_at = datetime('now')
                 WHERE id = ? AND status = ?",
                params![target.as_str(), claim_id, expected.as_str()],
            )?;
            if changed != 1 {
                return Err(InfraError::Domain(DomainError::NotFound(
                    "Claim changed or no longer exists".into(),
                )));
            }
            let (inv_id, stmt_enc, prov_s, conf, created_at, updated_at): (
                i64,
                Vec<u8>,
                String,
                Option<f64>,
                String,
                String,
            ) = tx.query_row(
                "SELECT investigation_id, statement_enc, provenance, confidence, created_at, updated_at
                 FROM claims WHERE id = ?",
                params![claim_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)),
            )?;
            Ok(Claim {
                id: claim_id,
                investigation_id: inv_id,
                statement: self.sensitive.decrypt_text(&stmt_enc)?,
                status: target,
                provenance: ClaimProvenance::from_str(&prov_s)?,
                confidence: conf,
                created_at,
                updated_at,
            })
        })
    }
}

// ---------------------------------------------------------------------------
// OutboundAuditRepository
// ---------------------------------------------------------------------------

pub struct OutboundAuditRepository {
    db: Arc<Database>,
    sensitive: Arc<SensitiveStore>,
}

impl OutboundAuditRepository {
    pub fn new(db: Arc<Database>, sensitive: Arc<SensitiveStore>) -> Self {
        Self { db, sensitive }
    }

    pub fn list_entries(&self) -> InfraResult<Vec<OutboundAuditEntry>> {
        self.db.with_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT id, operation, destination_enc, data_class, actor,
                        approved_by_user, decision, created_at
                 FROM outbound_audit
                 ORDER BY id",
            )?;
            let rows = stmt.query_map([], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, Vec<u8>>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, i64>(5)?,
                    r.get::<_, String>(6)?,
                    r.get::<_, String>(7)?,
                ))
            })?;
            let mut out = Vec::new();
            for row in rows {
                let (id, op, dest_enc, dc, actor_s, approved, dec_s, created_at) = row?;
                out.push(OutboundAuditEntry {
                    id,
                    operation: op,
                    destination: self.sensitive.decrypt_text(&dest_enc)?,
                    data_class: dc,
                    actor: OutboundActor::from_str(&actor_s)?,
                    approved_by_user: approved != 0,
                    decision: EgressDecision::from_str(&dec_s)?,
                    created_at,
                });
            }
            Ok(out)
        })
    }
}

impl OutboundAuditSink for OutboundAuditRepository {
    fn record_decision(
        &self,
        intent: &OutboundIntent,
        decision: EgressDecision,
    ) -> DomainResult<()> {
        let dest_enc = self
            .sensitive
            .encrypt_text(&intent.destination)
            .map_err(|e| DomainError::Internal(e.to_string()))?;
        self.db
            .with_transaction(|tx| {
                tx.execute(
                    "INSERT INTO outbound_audit(
                        operation, destination_enc, data_class, actor,
                        approved_by_user, decision, created_at
                     ) VALUES (?, ?, ?, ?, ?, ?, datetime('now'))",
                    params![
                        intent.operation,
                        dest_enc,
                        intent.data_class,
                        intent.actor.as_str(),
                        i64::from(intent.approved_by_user),
                        decision.as_str(),
                    ],
                )?;
                Ok(())
            })
            .map_err(|e| DomainError::Internal(e.to_string()))
    }
}
