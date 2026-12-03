//! SQLite persistence engine for GDPR Hunter.
//!
//! - Keeps one persistent `Mutex<Connection>` open (eliminating per-query open/close overhead).
//! - Enforces `PRAGMA foreign_keys = ON` and `0o700`/`0o600` filesystem permissions.
//! - Uses explicit atomic `BEGIN IMMEDIATE ... COMMIT` for fresh schema creation and every migration step.
//! - Supports seamless backward-compatible migration from schema v1..v10 to v11 (fixing Bug A1).

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use rusqlite::{Connection, OptionalExtension, params};
use suite_platform::ensure_dir_0700;

use crate::{InfraError, InfraResult};

pub const CURRENT_SCHEMA_VERSION: i64 = 11;

pub struct Database {
    path: PathBuf,
    conn: Mutex<Connection>,
}

impl Database {
    pub fn open(path: PathBuf) -> InfraResult<Self> {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            ensure_dir_0700(parent)?;
        }
        let conn = Connection::open(&path)?;
        let _ = fs::set_permissions(&path, fs::Permissions::from_mode(0o600));
        conn.pragma_update(None, "foreign_keys", "ON")?;
        let fk_enabled: i64 = conn.pragma_query_value(None, "foreign_keys", |r| r.get(0))?;
        if fk_enabled != 1 {
            return Err(InfraError::Schema(
                "SQLite foreign key enforcement could not be enabled".into(),
            ));
        }
        let _ = conn.busy_timeout(std::time::Duration::from_secs(5));
        let _ = conn.pragma_update(None, "journal_mode", "WAL");
        let _ = conn.pragma_update(None, "synchronous", "NORMAL");
        Ok(Self {
            path,
            conn: Mutex::new(conn),
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn initialize(&self) -> InfraResult<()> {
        let mut conn = self.lock_conn()?;
        let existing = existing_schema_version(&conn)?;
        match existing {
            None => {
                create_current_schema(&mut conn)?;
                return Ok(());
            }
            Some(v) if v > CURRENT_SCHEMA_VERSION => {
                return Err(InfraError::UnsupportedSchemaVersion(format!(
                    "Database schema version {v} is newer than supported version {CURRENT_SCHEMA_VERSION}"
                )));
            }
            Some(v) if v < 1 => {
                return Err(InfraError::UnsupportedSchemaVersion(format!(
                    "Database schema version {v} is not supported"
                )));
            }
            Some(mut version) => {
                while version < CURRENT_SCHEMA_VERSION {
                    version = migrate_step(&mut conn, version)?;
                }
            }
        }
        Ok(())
    }

    /// Executes a read-only closure against the serialized connection.
    pub fn with_conn<T>(&self, f: impl FnOnce(&Connection) -> InfraResult<T>) -> InfraResult<T> {
        let conn = self.lock_conn()?;
        f(&conn)
    }

    /// Executes an atomic `BEGIN IMMEDIATE` write transaction.
    pub fn with_transaction<T>(
        &self,
        f: impl FnOnce(&rusqlite::Transaction<'_>) -> InfraResult<T>,
    ) -> InfraResult<T> {
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let res = f(&tx)?;
        tx.commit()?;
        Ok(res)
    }

    fn lock_conn(&self) -> InfraResult<std::sync::MutexGuard<'_, Connection>> {
        self.conn
            .lock()
            .map_err(|_| InfraError::Schema("Database connection mutex poisoned".into()))
    }
}

fn existing_schema_version(conn: &Connection) -> InfraResult<Option<i64>> {
    let table_exists: Option<i64> = conn
        .query_row(
            "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'schema_meta'",
            [],
            |r| r.get(0),
        )
        .optional()?;
    if table_exists.is_none() {
        return Ok(None);
    }
    let val: Option<rusqlite::types::Value> = conn
        .query_row(
            "SELECT schema_version FROM schema_meta WHERE id = 1",
            [],
            |r| r.get(0),
        )
        .optional()
        .map_err(|_| InfraError::Schema("Database schema metadata is malformed".into()))?;
    match val {
        Some(rusqlite::types::Value::Integer(v)) => Ok(Some(v)),
        _ => Err(InfraError::Schema(
            "Database schema metadata is missing or invalid".into(),
        )),
    }
}

fn create_current_schema(conn: &mut Connection) -> InfraResult<()> {
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    tx.execute_batch(
        r#"
        CREATE TABLE schema_meta (
            id INTEGER PRIMARY KEY CHECK (id = 1),
            schema_version INTEGER NOT NULL,
            created_at TEXT NOT NULL,
            last_migrated_at TEXT NOT NULL
        );
        CREATE TABLE identities (
            id INTEGER PRIMARY KEY,
            display_name_enc BLOB,
            created_at TEXT NOT NULL,
            updated_at TEXT NOT NULL
        );
        CREATE TABLE identifiers (
            id INTEGER PRIMARY KEY,
            identity_id INTEGER NOT NULL REFERENCES identities(id) ON DELETE CASCADE,
            kind TEXT NOT NULL,
            value_enc BLOB NOT NULL,
            label_enc BLOB,
            active INTEGER NOT NULL CHECK (active IN (0, 1)),
            created_at TEXT NOT NULL,
            updated_at TEXT NOT NULL
        );
        CREATE INDEX idx_identifiers_identity_id ON identifiers(identity_id);
        "#,
    )?;
    create_targets_schema(&tx)?;
    create_case_schema_v6(&tx)?;
    create_investigation_schema_v4(&tx)?;
    create_outbound_audit_schema_v5(&tx)?;
    create_approved_outbound_request_schema_v11(&tx)?;
    create_outbound_delivery_event_schema_v8(&tx)?;
    create_case_submission_binding_schema_v9(&tx)?;
    create_case_response_schema_v10(&tx)?;
    tx.execute(
        "INSERT INTO schema_meta(id, schema_version, created_at, last_migrated_at)
         VALUES (1, ?, datetime('now'), datetime('now'))",
        params![CURRENT_SCHEMA_VERSION],
    )?;
    tx.commit()?;
    Ok(())
}

fn set_schema_version(conn: &Connection, expected: i64, target: i64) -> InfraResult<()> {
    let changed = conn.execute(
        "UPDATE schema_meta
         SET schema_version = ?, last_migrated_at = datetime('now')
         WHERE id = 1 AND schema_version = ?",
        params![target, expected],
    )?;
    if changed != 1 {
        return Err(InfraError::Schema(
            "Database schema version changed during migration".into(),
        ));
    }
    Ok(())
}

fn migrate_step(conn: &mut Connection, from_version: i64) -> InfraResult<i64> {
    match from_version {
        1 => {
            let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            create_m2_schema(&tx)?;
            set_schema_version(&tx, 1, 2)?;
            tx.commit()?;
            Ok(2)
        }
        2 => {
            migrate_v2_to_v3(conn)?;
            Ok(3)
        }
        3 => {
            let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            create_investigation_schema_v4(&tx)?;
            set_schema_version(&tx, 3, 4)?;
            tx.commit()?;
            Ok(4)
        }
        4 => {
            let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            create_outbound_audit_schema_v5(&tx)?;
            set_schema_version(&tx, 4, 5)?;
            tx.commit()?;
            Ok(5)
        }
        5 => {
            let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            tx.execute_batch(
                r#"
                ALTER TABLE cases ADD COLUMN deadline_jurisdiction TEXT;
                ALTER TABLE cases ADD COLUMN initial_due_on TEXT;
                ALTER TABLE cases ADD COLUMN extended_due_on TEXT;
                ALTER TABLE cases ADD COLUMN holiday_dates_json TEXT;
                ALTER TABLE cases ADD COLUMN holiday_source TEXT;
                ALTER TABLE cases ADD COLUMN holiday_calendar_complete INTEGER
                    CHECK (holiday_calendar_complete IS NULL OR holiday_calendar_complete IN (0, 1));
                "#,
            )?;
            create_case_deadline_snapshot_triggers(&tx)?;
            set_schema_version(&tx, 5, 6)?;
            tx.commit()?;
            Ok(6)
        }
        6 => {
            let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            create_approved_outbound_request_schema_v11(&tx)?;
            set_schema_version(&tx, 6, 7)?;
            tx.commit()?;
            Ok(7)
        }
        7 => {
            let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            create_outbound_delivery_event_schema_v8(&tx)?;
            set_schema_version(&tx, 7, 8)?;
            tx.commit()?;
            Ok(8)
        }
        8 => {
            let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            create_case_submission_binding_schema_v9(&tx)?;
            set_schema_version(&tx, 8, 9)?;
            tx.commit()?;
            Ok(9)
        }
        9 => {
            let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            create_case_response_schema_v10(&tx)?;
            set_schema_version(&tx, 9, 10)?;
            tx.commit()?;
            Ok(10)
        }
        10 => {
            migrate_v10_to_v11(conn)?;
            Ok(11)
        }
        other => Err(InfraError::UnsupportedSchemaVersion(format!(
            "No migration path from database schema version {other}"
        ))),
    }
}

fn migrate_v2_to_v3(conn: &mut Connection) -> InfraResult<()> {
    conn.pragma_update(None, "foreign_keys", "OFF")?;
    let result = (|| -> InfraResult<()> {
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        tx.execute_batch(
            r#"
            CREATE TABLE cases_v3 (
                id INTEGER PRIMARY KEY,
                identity_id INTEGER NOT NULL REFERENCES identities(id) ON DELETE RESTRICT,
                target_id INTEGER NOT NULL REFERENCES targets(id) ON DELETE RESTRICT,
                right_type TEXT NOT NULL CHECK (
                    right_type IN ('UNSPECIFIED', 'ACCESS_PROVENANCE', 'ERASURE', 'DIRECT_MARKETING_OBJECTION')
                ),
                status TEXT NOT NULL CHECK (
                    status IN ('DRAFT', 'AWAITING_RESPONSE', 'COMPLETED', 'CANCELLED')
                ),
                received_on TEXT,
                extension_notified_on TEXT,
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL
            );
            CREATE TABLE case_events_v3 (
                id INTEGER PRIMARY KEY,
                case_id INTEGER NOT NULL REFERENCES cases_v3(id) ON DELETE CASCADE,
                event_type TEXT NOT NULL CHECK (
                    event_type IN ('CREATED', 'STATUS_CHANGED', 'REQUEST_SUBMITTED', 'EXTENSION_RECORDED')
                ),
                from_status TEXT CHECK (
                    from_status IS NULL OR from_status IN ('DRAFT', 'AWAITING_RESPONSE', 'COMPLETED', 'CANCELLED')
                ),
                to_status TEXT CHECK (
                    to_status IS NULL OR to_status IN ('DRAFT', 'AWAITING_RESPONSE', 'COMPLETED', 'CANCELLED')
                ),
                created_at TEXT NOT NULL
            );
            INSERT INTO cases_v3(
                id, identity_id, target_id, right_type, status,
                received_on, extension_notified_on, created_at, updated_at
            )
            SELECT
                id, identity_id, target_id, 'UNSPECIFIED',
                CASE status WHEN 'OPEN' THEN 'AWAITING_RESPONSE' ELSE status END,
                NULL, NULL, created_at, updated_at
            FROM cases;
            INSERT INTO case_events_v3(id, case_id, event_type, from_status, to_status, created_at)
            SELECT
                id,
                case_id,
                event_type,
                CASE from_status WHEN 'OPEN' THEN 'AWAITING_RESPONSE' ELSE from_status END,
                CASE to_status WHEN 'OPEN' THEN 'AWAITING_RESPONSE' ELSE to_status END,
                created_at
            FROM case_events;
            DROP TRIGGER IF EXISTS case_events_no_update;
            DROP TRIGGER IF EXISTS case_events_no_delete;
            DROP TABLE case_events;
            DROP TABLE cases;
            ALTER TABLE cases_v3 RENAME TO cases;
            ALTER TABLE case_events_v3 RENAME TO case_events;
            CREATE INDEX idx_cases_identity_id ON cases(identity_id);
            CREATE INDEX idx_cases_target_id ON cases(target_id);
            CREATE INDEX idx_cases_status ON cases(status);
            CREATE INDEX idx_cases_right_type ON cases(right_type);
            CREATE INDEX idx_case_events_case_id ON case_events(case_id, id);
            "#,
        )?;
        create_case_event_triggers(&tx)?;
        let fk_violation: Option<String> = tx
            .query_row("PRAGMA foreign_key_check", [], |r| r.get(0))
            .optional()?;
        if fk_violation.is_some() {
            return Err(InfraError::Schema(
                "Foreign key violation during v2->v3 migration".into(),
            ));
        }
        set_schema_version(&tx, 2, 3)?;
        tx.commit()?;
        Ok(())
    })();
    let _ = conn.pragma_update(None, "foreign_keys", "ON");
    result
}

/// Atomic v10 -> v11 migration fixing Bug A1:
/// Realigns `approved_outbound_requests.erasure_ground` CHECK constraint to the canonical
/// domain enum names (`CONSENT_WITHDRAWN`, `OBJECTION`, `CHILD_INFORMATION_SOCIETY_SERVICES`),
/// mapping any legacy spellings while preserving all IDs, ciphertexts, foreign keys, and triggers.
fn migrate_v10_to_v11(conn: &mut Connection) -> InfraResult<()> {
    conn.pragma_update(None, "foreign_keys", "OFF")?;
    let result = (|| -> InfraResult<()> {
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        tx.execute_batch(
            r#"
            CREATE TABLE approved_outbound_requests_v11 (
                id INTEGER PRIMARY KEY,
                case_id INTEGER NOT NULL REFERENCES cases(id) ON DELETE RESTRICT,
                recipient_name TEXT NOT NULL,
                recipient_email_enc BLOB NOT NULL,
                subject_enc BLOB NOT NULL,
                body_enc BLOB NOT NULL,
                legal_basis TEXT NOT NULL,
                identifier_ids_json TEXT NOT NULL,
                erasure_ground TEXT CHECK (
                    erasure_ground IS NULL OR erasure_ground IN (
                        'NO_LONGER_NECESSARY', 'CONSENT_WITHDRAWN', 'OBJECTION',
                        'UNLAWFUL_PROCESSING', 'LEGAL_OBLIGATION', 'CHILD_INFORMATION_SOCIETY_SERVICES'
                    )
                ),
                approved_at TEXT NOT NULL
            );
            INSERT INTO approved_outbound_requests_v11(
                id, case_id, recipient_name, recipient_email_enc, subject_enc, body_enc,
                legal_basis, identifier_ids_json, erasure_ground, approved_at
            )
            SELECT
                id, case_id, recipient_name, recipient_email_enc, subject_enc, body_enc,
                legal_basis, identifier_ids_json,
                CASE erasure_ground
                    WHEN 'WITHDRAWN_CONSENT' THEN 'CONSENT_WITHDRAWN'
                    WHEN 'OBJECTION_NO_OVERRIDE' THEN 'OBJECTION'
                    WHEN 'CHILD_INFORMATION_SOCIETY' THEN 'CHILD_INFORMATION_SOCIETY_SERVICES'
                    ELSE erasure_ground
                END,
                approved_at
            FROM approved_outbound_requests;
            DROP TRIGGER IF EXISTS approved_outbound_requests_no_update;
            DROP TRIGGER IF EXISTS approved_outbound_requests_no_delete;
            DROP TABLE approved_outbound_requests;
            ALTER TABLE approved_outbound_requests_v11 RENAME TO approved_outbound_requests;
            CREATE INDEX idx_approved_outbound_requests_case_id
                ON approved_outbound_requests(case_id, id);
            CREATE TRIGGER approved_outbound_requests_no_update
            BEFORE UPDATE ON approved_outbound_requests
            BEGIN
                SELECT RAISE(ABORT, 'approved outbound requests are append-only');
            END;
            CREATE TRIGGER approved_outbound_requests_no_delete
            BEFORE DELETE ON approved_outbound_requests
            BEGIN
                SELECT RAISE(ABORT, 'approved outbound requests are append-only');
            END;
            "#,
        )?;
        let fk_violation: Option<String> = tx
            .query_row("PRAGMA foreign_key_check", [], |r| r.get(0))
            .optional()?;
        if fk_violation.is_some() {
            return Err(InfraError::Schema(
                "Foreign key violation during approval v11 migration".into(),
            ));
        }
        set_schema_version(&tx, 10, 11)?;
        tx.commit()?;
        Ok(())
    })();
    let _ = conn.pragma_update(None, "foreign_keys", "ON");
    result
}

fn create_targets_schema(conn: &Connection) -> InfraResult<()> {
    conn.execute_batch(
        r#"
        CREATE TABLE targets (
            id INTEGER PRIMARY KEY,
            name TEXT NOT NULL,
            domain TEXT UNIQUE,
            privacy_email TEXT,
            created_at TEXT NOT NULL,
            updated_at TEXT NOT NULL
        );
        "#,
    )?;
    Ok(())
}

fn create_m2_schema(conn: &Connection) -> InfraResult<()> {
    create_targets_schema(conn)?;
    conn.execute_batch(
        r#"
        CREATE TABLE cases (
            id INTEGER PRIMARY KEY,
            identity_id INTEGER NOT NULL REFERENCES identities(id) ON DELETE RESTRICT,
            target_id INTEGER NOT NULL REFERENCES targets(id) ON DELETE RESTRICT,
            status TEXT NOT NULL CHECK (status IN ('DRAFT', 'OPEN', 'COMPLETED', 'CANCELLED')),
            created_at TEXT NOT NULL,
            updated_at TEXT NOT NULL
        );
        CREATE INDEX idx_cases_identity_id ON cases(identity_id);
        CREATE INDEX idx_cases_target_id ON cases(target_id);
        CREATE INDEX idx_cases_status ON cases(status);
        CREATE TABLE case_events (
            id INTEGER PRIMARY KEY,
            case_id INTEGER NOT NULL REFERENCES cases(id) ON DELETE CASCADE,
            event_type TEXT NOT NULL CHECK (event_type IN ('CREATED', 'STATUS_CHANGED')),
            from_status TEXT CHECK (from_status IS NULL OR from_status IN ('DRAFT', 'OPEN', 'COMPLETED', 'CANCELLED')),
            to_status TEXT CHECK (to_status IS NULL OR to_status IN ('DRAFT', 'OPEN', 'COMPLETED', 'CANCELLED')),
            created_at TEXT NOT NULL
        );
        CREATE INDEX idx_case_events_case_id ON case_events(case_id, id);
        "#,
    )?;
    create_case_event_triggers(conn)
}

fn create_case_schema_v6(conn: &Connection) -> InfraResult<()> {
    conn.execute_batch(
        r#"
        CREATE TABLE cases (
            id INTEGER PRIMARY KEY,
            identity_id INTEGER NOT NULL REFERENCES identities(id) ON DELETE RESTRICT,
            target_id INTEGER NOT NULL REFERENCES targets(id) ON DELETE RESTRICT,
            right_type TEXT NOT NULL CHECK (
                right_type IN ('UNSPECIFIED', 'ACCESS_PROVENANCE', 'ERASURE', 'DIRECT_MARKETING_OBJECTION')
            ),
            status TEXT NOT NULL CHECK (
                status IN ('DRAFT', 'AWAITING_RESPONSE', 'COMPLETED', 'CANCELLED')
            ),
            received_on TEXT,
            extension_notified_on TEXT,
            deadline_jurisdiction TEXT,
            initial_due_on TEXT,
            extended_due_on TEXT,
            holiday_dates_json TEXT,
            holiday_source TEXT,
            holiday_calendar_complete INTEGER CHECK (
                holiday_calendar_complete IS NULL OR holiday_calendar_complete IN (0, 1)
            ),
            created_at TEXT NOT NULL,
            updated_at TEXT NOT NULL
        );
        CREATE INDEX idx_cases_identity_id ON cases(identity_id);
        CREATE INDEX idx_cases_target_id ON cases(target_id);
        CREATE INDEX idx_cases_status ON cases(status);
        CREATE INDEX idx_cases_right_type ON cases(right_type);
        CREATE TABLE case_events (
            id INTEGER PRIMARY KEY,
            case_id INTEGER NOT NULL REFERENCES cases(id) ON DELETE CASCADE,
            event_type TEXT NOT NULL CHECK (
                event_type IN ('CREATED', 'STATUS_CHANGED', 'REQUEST_SUBMITTED', 'EXTENSION_RECORDED')
            ),
            from_status TEXT CHECK (
                from_status IS NULL OR from_status IN ('DRAFT', 'AWAITING_RESPONSE', 'COMPLETED', 'CANCELLED')
            ),
            to_status TEXT CHECK (
                to_status IS NULL OR to_status IN ('DRAFT', 'AWAITING_RESPONSE', 'COMPLETED', 'CANCELLED')
            ),
            created_at TEXT NOT NULL
        );
        CREATE INDEX idx_case_events_case_id ON case_events(case_id, id);
        "#,
    )?;
    create_case_event_triggers(conn)?;
    create_case_deadline_snapshot_triggers(conn)?;
    Ok(())
}

fn create_case_event_triggers(conn: &Connection) -> InfraResult<()> {
    conn.execute_batch(
        r#"
        CREATE TRIGGER case_events_no_update
        BEFORE UPDATE ON case_events
        BEGIN
            SELECT RAISE(ABORT, 'case events are append-only');
        END;
        CREATE TRIGGER case_events_no_delete
        BEFORE DELETE ON case_events
        BEGIN
            SELECT RAISE(ABORT, 'case events are append-only');
        END;
        "#,
    )?;
    Ok(())
}

fn create_case_deadline_snapshot_triggers(conn: &Connection) -> InfraResult<()> {
    conn.execute_batch(
        r#"
        CREATE TRIGGER case_deadline_snapshot_complete
        BEFORE UPDATE OF
            deadline_jurisdiction, initial_due_on, extended_due_on,
            holiday_dates_json, holiday_source, holiday_calendar_complete
        ON cases
        WHEN NOT (
            (NEW.deadline_jurisdiction IS NULL AND NEW.initial_due_on IS NULL
             AND NEW.extended_due_on IS NULL AND NEW.holiday_dates_json IS NULL
             AND NEW.holiday_source IS NULL AND NEW.holiday_calendar_complete IS NULL)
            OR
            (NEW.deadline_jurisdiction IS NOT NULL AND NEW.initial_due_on IS NOT NULL
             AND NEW.extended_due_on IS NOT NULL AND NEW.holiday_dates_json IS NOT NULL
             AND NEW.holiday_source IS NOT NULL AND NEW.holiday_calendar_complete IS NOT NULL)
        )
        BEGIN
            SELECT RAISE(ABORT, 'case deadline snapshot must be complete');
        END;
        CREATE TRIGGER case_deadline_snapshot_immutable
        BEFORE UPDATE OF
            deadline_jurisdiction, initial_due_on, extended_due_on,
            holiday_dates_json, holiday_source, holiday_calendar_complete
        ON cases
        WHEN OLD.deadline_jurisdiction IS NOT NULL
          OR OLD.initial_due_on IS NOT NULL
          OR OLD.extended_due_on IS NOT NULL
          OR OLD.holiday_dates_json IS NOT NULL
          OR OLD.holiday_source IS NOT NULL
          OR OLD.holiday_calendar_complete IS NOT NULL
        BEGIN
            SELECT RAISE(ABORT, 'case deadline snapshot is immutable');
        END;
        "#,
    )?;
    Ok(())
}

fn create_investigation_schema_v4(conn: &Connection) -> InfraResult<()> {
    conn.execute_batch(
        r#"
        CREATE TABLE investigations (
            id INTEGER PRIMARY KEY,
            identity_id INTEGER NOT NULL REFERENCES identities(id) ON DELETE RESTRICT,
            title_enc BLOB,
            status TEXT NOT NULL CHECK (
                status IN ('OPEN', 'ANALYSING', 'ACTIONABLE', 'CONCLUDED', 'INCONCLUSIVE', 'ARCHIVED')
            ),
            created_at TEXT NOT NULL,
            updated_at TEXT NOT NULL
        );
        CREATE INDEX idx_investigations_identity_id ON investigations(identity_id);
        CREATE INDEX idx_investigations_status ON investigations(status);
        CREATE TABLE artifacts (
            id INTEGER PRIMARY KEY,
            storage_key TEXT NOT NULL UNIQUE,
            kind TEXT NOT NULL CHECK (kind IN ('SMS', 'EMAIL', 'URL', 'TEXT', 'COMPANY_RESPONSE')),
            media_type TEXT NOT NULL,
            byte_size INTEGER NOT NULL CHECK (byte_size >= 0),
            content_hash_enc BLOB NOT NULL,
            created_at TEXT NOT NULL
        );
        CREATE TABLE investigation_artifacts (
            investigation_id INTEGER NOT NULL REFERENCES investigations(id) ON DELETE CASCADE,
            artifact_id INTEGER NOT NULL REFERENCES artifacts(id) ON DELETE RESTRICT,
            role TEXT NOT NULL CHECK (role IN ('TRIGGER', 'SUPPORTING', 'RESPONSE', 'REFERENCE')),
            attached_at TEXT NOT NULL,
            PRIMARY KEY (investigation_id, artifact_id)
        );
        CREATE INDEX idx_investigation_artifacts_artifact_id ON investigation_artifacts(artifact_id);
        CREATE TABLE evidence (
            id INTEGER PRIMARY KEY,
            investigation_id INTEGER NOT NULL REFERENCES investigations(id) ON DELETE CASCADE,
            artifact_id INTEGER REFERENCES artifacts(id) ON DELETE SET NULL,
            kind TEXT NOT NULL CHECK (kind IN ('EXTRACTED_FIELD', 'OBSERVATION', 'SOURCE_STATEMENT')),
            provenance TEXT NOT NULL CHECK (
                provenance IN ('USER_STATEMENT', 'DETERMINISTIC_ANALYSIS', 'REMOTE_DOCUMENT', 'COMPANY_RESPONSE', 'AUTHORITATIVE_SOURCE')
            ),
            value_enc BLOB,
            source_locator_enc BLOB,
            created_at TEXT NOT NULL
        );
        CREATE INDEX idx_evidence_investigation_id ON evidence(investigation_id);
        CREATE INDEX idx_evidence_artifact_id ON evidence(artifact_id);
        CREATE TABLE claims (
            id INTEGER PRIMARY KEY,
            investigation_id INTEGER NOT NULL REFERENCES investigations(id) ON DELETE CASCADE,
            statement_enc BLOB NOT NULL,
            status TEXT NOT NULL CHECK (
                status IN ('HYPOTHESIS', 'SUPPORTED', 'CORROBORATED', 'VERIFIED', 'CONTRADICTED', 'REJECTED')
            ),
            provenance TEXT NOT NULL CHECK (provenance IN ('USER', 'DETERMINISTIC', 'MODEL_INFERENCE')),
            confidence REAL CHECK (confidence IS NULL OR (confidence >= 0.0 AND confidence <= 1.0)),
            created_at TEXT NOT NULL,
            updated_at TEXT NOT NULL
        );
        CREATE INDEX idx_claims_investigation_id ON claims(investigation_id);
        CREATE INDEX idx_claims_status ON claims(status);
        CREATE TABLE claim_evidence (
            claim_id INTEGER NOT NULL REFERENCES claims(id) ON DELETE CASCADE,
            evidence_id INTEGER NOT NULL REFERENCES evidence(id) ON DELETE CASCADE,
            relation TEXT NOT NULL CHECK (relation IN ('SUPPORTS', 'CONTRADICTS')),
            attached_at TEXT NOT NULL,
            PRIMARY KEY (claim_id, evidence_id)
        );
        CREATE INDEX idx_claim_evidence_evidence_id ON claim_evidence(evidence_id);
        CREATE TRIGGER artifacts_no_update
        BEFORE UPDATE ON artifacts
        BEGIN
            SELECT RAISE(ABORT, 'artifact metadata is immutable');
        END;
        "#,
    )?;
    Ok(())
}

fn create_outbound_audit_schema_v5(conn: &Connection) -> InfraResult<()> {
    conn.execute_batch(
        r#"
        CREATE TABLE outbound_audit (
            id INTEGER PRIMARY KEY,
            operation TEXT NOT NULL,
            destination_enc BLOB NOT NULL,
            data_class TEXT NOT NULL,
            actor TEXT NOT NULL CHECK (actor IN ('USER', 'MODEL')),
            approved_by_user INTEGER NOT NULL CHECK (approved_by_user IN (0, 1)),
            decision TEXT NOT NULL CHECK (decision IN ('ALLOW', 'REQUIRE_APPROVAL')),
            created_at TEXT NOT NULL
        );
        CREATE INDEX idx_outbound_audit_created_at ON outbound_audit(created_at, id);
        CREATE TRIGGER outbound_audit_no_update
        BEFORE UPDATE ON outbound_audit
        BEGIN
            SELECT RAISE(ABORT, 'outbound audit is append-only');
        END;
        CREATE TRIGGER outbound_audit_no_delete
        BEFORE DELETE ON outbound_audit
        BEGIN
            SELECT RAISE(ABORT, 'outbound audit is append-only');
        END;
        "#,
    )?;
    Ok(())
}

fn create_approved_outbound_request_schema_v11(conn: &Connection) -> InfraResult<()> {
    conn.execute_batch(
        r#"
        CREATE TABLE approved_outbound_requests (
            id INTEGER PRIMARY KEY,
            case_id INTEGER NOT NULL REFERENCES cases(id) ON DELETE RESTRICT,
            recipient_name TEXT NOT NULL,
            recipient_email_enc BLOB NOT NULL,
            subject_enc BLOB NOT NULL,
            body_enc BLOB NOT NULL,
            legal_basis TEXT NOT NULL,
            identifier_ids_json TEXT NOT NULL,
            erasure_ground TEXT CHECK (
                erasure_ground IS NULL OR erasure_ground IN (
                    'NO_LONGER_NECESSARY', 'CONSENT_WITHDRAWN', 'OBJECTION',
                    'UNLAWFUL_PROCESSING', 'LEGAL_OBLIGATION', 'CHILD_INFORMATION_SOCIETY_SERVICES'
                )
            ),
            approved_at TEXT NOT NULL
        );
        CREATE INDEX idx_approved_outbound_requests_case_id
            ON approved_outbound_requests(case_id, id);
        CREATE TRIGGER approved_outbound_requests_no_update
        BEFORE UPDATE ON approved_outbound_requests
        BEGIN
            SELECT RAISE(ABORT, 'approved outbound requests are append-only');
        END;
        CREATE TRIGGER approved_outbound_requests_no_delete
        BEFORE DELETE ON approved_outbound_requests
        BEGIN
            SELECT RAISE(ABORT, 'approved outbound requests are append-only');
        END;
        "#,
    )?;
    Ok(())
}

fn create_outbound_delivery_event_schema_v8(conn: &Connection) -> InfraResult<()> {
    conn.execute_batch(
        r#"
        CREATE TABLE outbound_delivery_events (
            id INTEGER PRIMARY KEY,
            attempt_id TEXT NOT NULL,
            approved_request_id INTEGER NOT NULL
                REFERENCES approved_outbound_requests(id) ON DELETE RESTRICT,
            event_type TEXT NOT NULL CHECK (
                event_type IN ('HANDOFF_REQUESTED', 'HANDOFF_ACCEPTED', 'HANDOFF_REJECTED')
            ),
            created_at TEXT NOT NULL
        );
        CREATE INDEX idx_outbound_delivery_events_request
            ON outbound_delivery_events(approved_request_id, id);
        CREATE INDEX idx_outbound_delivery_events_attempt
            ON outbound_delivery_events(attempt_id, id);
        CREATE TRIGGER outbound_delivery_events_no_update
        BEFORE UPDATE ON outbound_delivery_events
        BEGIN
            SELECT RAISE(ABORT, 'outbound delivery events are append-only');
        END;
        CREATE TRIGGER outbound_delivery_events_no_delete
        BEFORE DELETE ON outbound_delivery_events
        BEGIN
            SELECT RAISE(ABORT, 'outbound delivery events are append-only');
        END;
        "#,
    )?;
    Ok(())
}

fn create_case_submission_binding_schema_v9(conn: &Connection) -> InfraResult<()> {
    conn.execute_batch(
        r#"
        CREATE TABLE case_submission_bindings (
            case_id INTEGER PRIMARY KEY REFERENCES cases(id) ON DELETE RESTRICT,
            approved_request_id INTEGER NOT NULL UNIQUE
                REFERENCES approved_outbound_requests(id) ON DELETE RESTRICT,
            confirmed_at TEXT NOT NULL
        );
        CREATE TRIGGER case_submission_bindings_no_update
        BEFORE UPDATE ON case_submission_bindings
        BEGIN
            SELECT RAISE(ABORT, 'case submission bindings are append-only');
        END;
        CREATE TRIGGER case_submission_bindings_no_delete
        BEFORE DELETE ON case_submission_bindings
        BEGIN
            SELECT RAISE(ABORT, 'case submission bindings are append-only');
        END;
        "#,
    )?;
    Ok(())
}

fn create_case_response_schema_v10(conn: &Connection) -> InfraResult<()> {
    conn.execute_batch(
        r#"
        CREATE TABLE case_responses (
            id INTEGER PRIMARY KEY,
            case_id INTEGER NOT NULL REFERENCES cases(id) ON DELETE RESTRICT,
            channel TEXT NOT NULL CHECK (
                channel IN ('EMAIL', 'POSTAL_MAIL', 'WEB_PORTAL', 'PHONE', 'OTHER')
            ),
            received_on TEXT NOT NULL,
            sender_enc BLOB,
            subject_enc BLOB,
            body_enc BLOB NOT NULL,
            recorded_at TEXT NOT NULL
        );
        CREATE INDEX idx_case_responses_case_id
            ON case_responses(case_id, received_on, id);
        CREATE TRIGGER case_responses_no_update
        BEFORE UPDATE ON case_responses
        BEGIN
            SELECT RAISE(ABORT, 'case responses are append-only');
        END;
        CREATE TRIGGER case_responses_no_delete
        BEFORE DELETE ON case_responses
        BEGIN
            SELECT RAISE(ABORT, 'case responses are append-only');
        END;
        "#,
    )?;
    Ok(())
}
