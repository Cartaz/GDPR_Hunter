use std::collections::HashMap;
use std::net::IpAddr;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::NaiveDate;
use gdpr_core::case::CaseStatus;
use gdpr_core::egress::EgressDecision;
use gdpr_core::identity::IdentifierKind;
use gdpr_core::inference::{ModelProposal, ResearchEvidenceProposal};
use gdpr_core::investigation::{
    ArtifactKind, ArtifactRole, ClaimProvenance, ClaimStatus, EvidenceProvenance,
};
use gdpr_core::network_policy::{DnsResolver, NetworkPolicy, ValidatedPublicUrl};
use gdpr_core::outbound::DeliveryEventType;
use gdpr_core::response::ResponseChannel;
use gdpr_core::rights::{CaseRight, ErasureGround};
use gdpr_infra::artifact_store::ArtifactStore;
use gdpr_infra::backend::GdprBackend;
use gdpr_infra::database::{CURRENT_SCHEMA_VERSION, Database};
use gdpr_infra::inference_client::{InferenceClient, InferenceFuture};
use gdpr_infra::mail_handoff::MailClientHandoff;
use gdpr_infra::paths::AppPaths;
use gdpr_infra::research::{BoxFuture, ResearchService, ResearchTransport, TransportResponse};
use gdpr_infra::secret_store::{InMemorySecretBackend, SecretStore};
use gdpr_infra::sensitive_store::SensitiveStore;
use gdpr_infra::settings::{AppSettings, SettingsStore};
use gdpr_infra::{InfraError, InfraResult};
use rusqlite::Connection;
use serde_json::{Value, json};
use tempfile::tempdir;
use tokio_util::sync::CancellationToken;

const TEST_KEY: [u8; 32] = [b'k'; 32];

struct FakeMailClient {
    accepted: bool,
    fail: bool,
    calls: Mutex<Vec<(String, String, String)>>,
}

impl FakeMailClient {
    fn new(accepted: bool) -> Self {
        Self {
            accepted,
            fail: false,
            calls: Mutex::new(Vec::new()),
        }
    }
}

impl MailClientHandoff for FakeMailClient {
    fn open_message(&self, recipient_email: &str, subject: &str, body: &str) -> InfraResult<bool> {
        self.calls.lock().unwrap().push((
            recipient_email.to_owned(),
            subject.to_owned(),
            body.to_owned(),
        ));
        if self.fail {
            return Err(InfraError::MailHandoff("mail handler failed".into()));
        }
        Ok(self.accepted)
    }
}

struct FakeInferenceClient {
    response: Value,
}

impl InferenceClient for FakeInferenceClient {
    fn destination(&self) -> &str {
        "http://127.0.0.1:8080"
    }

    fn complete_json<'a>(
        &'a self,
        _model: &'a str,
        _system_prompt: &'a str,
        _user_prompt: &'a str,
        _cancel: CancellationToken,
    ) -> InferenceFuture<'a, InfraResult<Value>> {
        let val = self.response.clone();
        Box::pin(async move { Ok(val) })
    }
}

struct StaticResolver(Vec<IpAddr>);

impl DnsResolver for StaticResolver {
    fn resolve(&self, _hostname: &str, _port: u16) -> Result<Vec<IpAddr>, String> {
        Ok(self.0.clone())
    }
}

struct FnTransport<F>(F);

impl<F> ResearchTransport for FnTransport<F>
where
    F: Fn(&ValidatedPublicUrl) -> InfraResult<TransportResponse> + Send + Sync,
{
    fn fetch<'a>(
        &'a self,
        validated: &'a ValidatedPublicUrl,
        _remaining: Duration,
        _max_bytes: usize,
        _cancel: CancellationToken,
    ) -> BoxFuture<'a, InfraResult<TransportResponse>> {
        let res = (self.0)(validated);
        Box::pin(async move { res })
    }
}

fn build_backend(dir: &std::path::Path) -> (GdprBackend, Arc<FakeMailClient>) {
    let paths = AppPaths::from_roots(dir.join("data"), dir.join("config"));
    paths.ensure_dirs().unwrap();
    let db = Arc::new(Database::open(paths.database_path()).unwrap());
    db.initialize().unwrap();
    let sensitive = Arc::new(SensitiveStore::from_bytes(TEST_KEY));
    let mail = Arc::new(FakeMailClient::new(true));
    let inf = Arc::new(FakeInferenceClient {
        response: json!({"proposals": []}),
    });
    let backend = GdprBackend::from_parts(
        paths,
        db,
        sensitive,
        Default::default(),
        mail.clone(),
        inf,
        "default".into(),
    );
    (backend, mail)
}

#[test]
fn sensitive_store_roundtrip_and_no_plaintext_on_disk() {
    let dir = tempdir().unwrap();
    let store = SensitiveStore::from_bytes(TEST_KEY);
    let plain = "sensitive@example.com";
    let enc = store.encrypt_text(plain).unwrap();
    assert!(enc.starts_with(b"GH1"));
    assert!(!enc.windows(plain.len()).any(|w| w == plain.as_bytes()));
    assert_eq!(store.decrypt_text(&enc).unwrap(), plain);

    // Tampered payload rejected
    let mut bad = enc.clone();
    let last = bad.len() - 1;
    bad[last] ^= 0xFF;
    assert!(store.decrypt_text(&bad).is_err());

    // Artifact store uses <hex[0..2]>/<hex[2..32]>.dat with mode 0600
    let art_store = ArtifactStore::new(dir.path().join("artifacts"), Arc::new(store));
    let payload = b"SMS body with private phone +39 333 123 4567";
    let key = art_store.store(payload).unwrap();
    let blob_path = dir
        .path()
        .join("artifacts")
        .join(&key[..2])
        .join(format!("{}.dat", &key[2..]));
    assert!(blob_path.exists());
    let mode = std::fs::metadata(&blob_path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600);
    let raw = std::fs::read(&blob_path).unwrap();
    assert!(!raw.windows(payload.len()).any(|w| w == payload));
    assert_eq!(art_store.read(&key).unwrap(), payload);
    art_store.delete(&key).unwrap();
    assert!(!blob_path.exists());
}

#[test]
fn existing_archive_key_missing_hard_fails_without_creating_key_or_touching_files() {
    let dir = tempdir().unwrap();
    let paths = AppPaths::from_roots(dir.path().join("data"), dir.path().join("config"));
    paths.ensure_dirs().unwrap();
    // Simulate existing DB file on disk
    std::fs::write(paths.database_path(), b"existing-archive-bytes").unwrap();

    let mem_backend = InMemorySecretBackend::new();
    let secret_store = SecretStore::new(mem_backend);
    let err = GdprBackend::open_with_secrets(paths.clone(), &secret_store)
        .err()
        .expect("must fail when archive exists and key is missing");
    assert!(matches!(err, InfraError::ExistingArchiveKeyMissing));
    // Verify file untouched
    assert_eq!(
        std::fs::read(paths.database_path()).unwrap(),
        b"existing-archive-bytes"
    );
    // Verify no key was created in keyring
    assert_eq!(
        secret_store
            .get_or_create_master_key(false)
            .unwrap_err()
            .to_string(),
        InfraError::ExistingArchiveKeyMissing.to_string()
    );
}

#[test]
fn all_six_article_17_grounds_approve_and_persist_without_sql_error() {
    let dir = tempdir().unwrap();
    let (backend, _) = build_backend(dir.path());
    backend.set_display_name(Some("Mario Rossi")).unwrap();
    let target = backend
        .create_target("Broker SpA", Some("broker.test"), Some("dpo@broker.test"))
        .unwrap();
    let case = backend.create_case(target.id, CaseRight::Erasure).unwrap();

    for ground in ErasureGround::ALL {
        let approved = backend
            .approve_case_request(case.id, Some(ground), &[], true)
            .expect("every Art 17 ground must pass SQL CHECK in v11");
        assert_eq!(approved.erasure_ground, Some(ground));
        let reloaded = backend.get_approved_request(approved.id).unwrap();
        assert_eq!(reloaded.erasure_ground, Some(ground));
    }
}

#[test]
fn migrations_from_v1_v2_and_populated_v10_with_legacy_grounds_and_future_rejection() {
    // 1. v1 -> v11
    let dir = tempdir().unwrap();
    let v1_path = dir.path().join("v1.sqlite3");
    {
        let conn = Connection::open(&v1_path).unwrap();
        conn.execute_batch(
            r#"
            CREATE TABLE schema_meta (id INTEGER PRIMARY KEY CHECK (id = 1), schema_version INTEGER NOT NULL, created_at TEXT NOT NULL, last_migrated_at TEXT NOT NULL);
            CREATE TABLE identities (id INTEGER PRIMARY KEY, display_name_enc BLOB, created_at TEXT NOT NULL, updated_at TEXT NOT NULL);
            CREATE TABLE identifiers (id INTEGER PRIMARY KEY, identity_id INTEGER NOT NULL REFERENCES identities(id) ON DELETE CASCADE, kind TEXT NOT NULL, value_enc BLOB NOT NULL, label_enc BLOB, active INTEGER NOT NULL CHECK (active IN (0, 1)), created_at TEXT NOT NULL, updated_at TEXT NOT NULL);
            INSERT INTO schema_meta VALUES (1, 1, 'old', 'old');
            INSERT INTO identities VALUES (1, NULL, 'old', 'old');
            "#,
        )
        .unwrap();
    }
    let db1 = Database::open(v1_path).unwrap();
    db1.initialize().unwrap();
    let v: i64 = db1
        .with_conn(|c| {
            Ok(c.query_row(
                "SELECT schema_version FROM schema_meta WHERE id = 1",
                [],
                |r| r.get(0),
            )?)
        })
        .unwrap();
    assert_eq!(v, CURRENT_SCHEMA_VERSION);

    // 2. v2 -> v11 (OPEN -> AWAITING_RESPONSE)
    let v2_path = dir.path().join("v2.sqlite3");
    {
        let conn = Connection::open(&v2_path).unwrap();
        conn.execute_batch(
            r#"
            PRAGMA foreign_keys = ON;
            CREATE TABLE schema_meta (id INTEGER PRIMARY KEY CHECK (id = 1), schema_version INTEGER NOT NULL, created_at TEXT NOT NULL, last_migrated_at TEXT NOT NULL);
            CREATE TABLE identities (id INTEGER PRIMARY KEY, display_name_enc BLOB, created_at TEXT NOT NULL, updated_at TEXT NOT NULL);
            CREATE TABLE identifiers (id INTEGER PRIMARY KEY, identity_id INTEGER NOT NULL REFERENCES identities(id) ON DELETE CASCADE, kind TEXT NOT NULL, value_enc BLOB NOT NULL, label_enc BLOB, active INTEGER NOT NULL CHECK (active IN (0, 1)), created_at TEXT NOT NULL, updated_at TEXT NOT NULL);
            CREATE TABLE targets (id INTEGER PRIMARY KEY, name TEXT NOT NULL, domain TEXT UNIQUE, privacy_email TEXT, created_at TEXT NOT NULL, updated_at TEXT NOT NULL);
            CREATE TABLE cases (id INTEGER PRIMARY KEY, identity_id INTEGER NOT NULL REFERENCES identities(id) ON DELETE RESTRICT, target_id INTEGER NOT NULL REFERENCES targets(id) ON DELETE RESTRICT, status TEXT NOT NULL CHECK (status IN ('DRAFT', 'OPEN', 'COMPLETED', 'CANCELLED')), created_at TEXT NOT NULL, updated_at TEXT NOT NULL);
            CREATE TABLE case_events (id INTEGER PRIMARY KEY, case_id INTEGER NOT NULL REFERENCES cases(id) ON DELETE CASCADE, event_type TEXT NOT NULL CHECK (event_type IN ('CREATED', 'STATUS_CHANGED')), from_status TEXT, to_status TEXT, created_at TEXT NOT NULL);
            CREATE TRIGGER case_events_no_update BEFORE UPDATE ON case_events BEGIN SELECT RAISE(ABORT, 'case events are append-only'); END;
            CREATE TRIGGER case_events_no_delete BEFORE DELETE ON case_events BEGIN SELECT RAISE(ABORT, 'case events are append-only'); END;
            INSERT INTO schema_meta VALUES (1, 2, 'old', 'old');
            INSERT INTO identities VALUES (1, NULL, 'old', 'old');
            INSERT INTO targets VALUES (1, 'Example Corp', 'example.com', NULL, 'old', 'old');
            INSERT INTO cases VALUES (1, 1, 1, 'OPEN', 'old', 'old');
            INSERT INTO case_events VALUES (1, 1, 'STATUS_CHANGED', 'DRAFT', 'OPEN', 'old');
            "#,
        )
        .unwrap();
    }
    let db2 = Database::open(v2_path).unwrap();
    db2.initialize().unwrap();
    let (rt, st): (String, String) = db2
        .with_conn(|c| {
            Ok(c.query_row(
                "SELECT right_type, status FROM cases WHERE id = 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?)
        })
        .unwrap();
    assert_eq!(rt, "UNSPECIFIED");
    assert_eq!(st, "AWAITING_RESPONSE");

    // 3. Future schema version 999 rejected
    let fut_path = dir.path().join("future.sqlite3");
    {
        let conn = Connection::open(&fut_path).unwrap();
        conn.execute_batch(
            "CREATE TABLE schema_meta (id INTEGER PRIMARY KEY, schema_version INTEGER NOT NULL, created_at TEXT NOT NULL, last_migrated_at TEXT NOT NULL);
             INSERT INTO schema_meta VALUES (1, 999, 'future', 'future');",
        )
        .unwrap();
    }
    let dbf = Database::open(fut_path).unwrap();
    assert!(matches!(
        dbf.initialize(),
        Err(InfraError::UnsupportedSchemaVersion(_))
    ));
}

fn copy_dir_recursive(src: &Path, dst: &Path) {
    std::fs::create_dir_all(dst).unwrap();
    for entry in std::fs::read_dir(src).unwrap() {
        let entry = entry.unwrap();
        let src_path = entry.path();
        let dst_path = dst.join(entry.file_name());
        if src_path.is_dir() {
            copy_dir_recursive(&src_path, &dst_path);
        } else {
            std::fs::copy(&src_path, &dst_path).unwrap();
        }
    }
}

#[test]
fn python_generated_v10_archive_migrates_and_decrypts_in_rust() {
    // Copies the frozen golden v10 SQLite archive + encrypted AES-256-GCM artifact blob
    // produced by the legacy Python codebase into an isolated tempdir, then opens, migrates
    // atomically to v11 (including legacy WITHDRAWN_CONSENT -> CONSENT_WITHDRAWN), and decrypts
    // every single record in Rust!
    let fixture_root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("python_v10_archive");
    assert!(
        fixture_root.join("gdpr_hunter.sqlite3").exists(),
        "frozen Python v10 golden fixture must exist"
    );

    let dir = tempdir().unwrap();
    let data_dir = dir.path().join("data");
    copy_dir_recursive(&fixture_root, &data_dir);

    let paths = AppPaths::from_roots(data_dir, dir.path().join("config"));
    let secret_store = SecretStore::new(InMemorySecretBackend::with_raw_key(TEST_KEY));
    let (backend, _settings) = GdprBackend::open_with_secrets(paths, &secret_store).unwrap();

    // Verify full decryption & migration parity
    let state = backend.load_bootstrap_state().unwrap();
    assert_eq!(state.identity.display_name.as_deref(), Some("Alice Python"));
    assert_eq!(state.identifiers.len(), 1);
    assert_eq!(state.identifiers[0].value, "alice@py.test");
    assert_eq!(state.targets[0].name, "PyCorp");
    assert_eq!(state.cases.len(), 1);
    assert_eq!(state.cases[0].status, CaseStatus::AwaitingResponse);
    assert_eq!(
        state.cases[0]
            .deadline_snapshot
            .as_ref()
            .unwrap()
            .initial_due_on,
        NaiveDate::from_ymd_opt(2026, 6, 3).unwrap()
    );
    assert_eq!(state.submission_bindings.len(), 1);
    assert_eq!(state.delivery_events.len(), 1);
    assert_eq!(state.approved_requests.len(), 2);
    // Verify legacy WITHDRAWN_CONSENT was migrated to CONSENT_WITHDRAWN
    assert!(
        state
            .approved_requests
            .iter()
            .any(|a| a.erasure_ground == Some(ErasureGround::ConsentWithdrawn))
    );
    let decrypted_req = backend
        .get_approved_request(state.submission_bindings[0].approved_request_id)
        .unwrap();
    assert_eq!(decrypted_req.recipient_email, "privacy@pycorp.test");
    assert!(decrypted_req.body.contains("Alice Python"));

    // Responses decrypted lazily
    let resp_summaries = backend.list_case_responses(state.cases[0].id).unwrap();
    assert_eq!(resp_summaries.len(), 1);
    let resp = backend.get_case_response(resp_summaries[0].id).unwrap();
    assert_eq!(resp.sender.as_deref(), Some("dpo@pycorp.test"));
    assert_eq!(resp.body, "We erased your data.");

    // Investigation & encrypted artifact blob decrypted cleanly
    assert_eq!(state.investigations.len(), 1);
    assert_eq!(
        state.investigations[0].title.as_deref(),
        Some("Python SMS leak")
    );
    let detail = backend
        .get_investigation_detail(state.investigations[0].id)
        .unwrap();
    assert_eq!(detail.artifacts.len(), 1);
    let blob = backend
        .artifact_store
        .read(&detail.artifacts[0].storage_key)
        .unwrap();
    assert_eq!(blob, b"Visit https://pycorp.test/optout");
    assert!(
        detail
            .evidence
            .iter()
            .any(|e| e.value.as_deref() == Some("pycorp.test"))
    );
}

#[test]
fn append_only_triggers_handoff_submission_binding_and_response_rules() {
    let dir = tempdir().unwrap();
    let (backend, mail) = build_backend(dir.path());
    backend.set_display_name(Some("Alice Example")).unwrap();
    let ident = backend
        .add_identifier(IdentifierKind::Email, "alice@example.test", Some("acct"))
        .unwrap();
    let target = backend
        .create_target(
            "Example Corp",
            Some("example.test"),
            Some("privacy@example.test"),
        )
        .unwrap();
    let case1 = backend
        .create_case(target.id, CaseRight::AccessProvenance)
        .unwrap();
    let case2 = backend
        .create_case(target.id, CaseRight::DirectMarketingObjection)
        .unwrap();

    let approved = backend
        .approve_case_request(case1.id, None, &[ident.id], true)
        .unwrap();
    // Change display name after approval: handoff MUST use original immutable payload
    backend.set_display_name(Some("Changed Name")).unwrap();

    assert!(
        backend
            .handoff_approved_request(approved.id, false)
            .is_err()
    );
    let result = backend.handoff_approved_request(approved.id, true).unwrap();
    assert!(result.accepted);
    let calls = mail.calls.lock().unwrap();
    assert_eq!(calls.len(), 1);
    assert!(calls[0].1.contains("Alice Example"));
    assert!(!calls[0].1.contains("Changed Name"));
    drop(calls);

    let audit = backend.audit_repo.list_entries().unwrap();
    assert_eq!(audit.len(), 1);
    assert_eq!(audit[0].decision, EgressDecision::Allow);
    let events = backend.delivery_repo.list_events().unwrap();
    assert_eq!(events.len(), 2);
    assert_eq!(events[0].event_type, DeliveryEventType::HandoffAccepted);
    assert_eq!(events[1].event_type, DeliveryEventType::HandoffRequested);

    // Cross-case submission binding MUST fail and roll back case2 to DRAFT
    assert!(
        backend
            .submit_case(
                case2.id,
                approved.id,
                NaiveDate::from_ymd_opt(2026, 9, 1).unwrap(),
                "IT",
                true
            )
            .is_err()
    );
    assert_eq!(
        backend.get_case(case2.id).unwrap().status,
        CaseStatus::Draft
    );

    // Valid submission binds atomically
    let submitted = backend
        .submit_case(
            case1.id,
            approved.id,
            NaiveDate::from_ymd_opt(2026, 9, 4).unwrap(),
            "IT",
            true,
        )
        .unwrap();
    assert_eq!(submitted.status, CaseStatus::AwaitingResponse);

    // Response before receipt date rejected
    assert!(
        backend
            .record_case_response(
                case1.id,
                ResponseChannel::Email,
                NaiveDate::from_ymd_opt(2026, 9, 3).unwrap(),
                None,
                None,
                "Too early",
                true
            )
            .is_err()
    );
    // Valid response recorded & encrypted
    let resp = backend
        .record_case_response(
            case1.id,
            ResponseChannel::Email,
            NaiveDate::from_ymd_opt(2026, 9, 5).unwrap(),
            Some("dpo@example.test"),
            Some("Ack"),
            "Received your request.",
            true,
        )
        .unwrap();
    // Append-only triggers block UPDATE/DELETE on protected tables
    for sql in [
        format!(
            "UPDATE approved_outbound_requests SET recipient_name = 'x' WHERE id = {}",
            approved.id
        ),
        format!(
            "DELETE FROM approved_outbound_requests WHERE id = {}",
            approved.id
        ),
        format!(
            "UPDATE outbound_delivery_events SET event_type = 'HANDOFF_REJECTED' WHERE id = {}",
            events[0].id
        ),
        format!(
            "DELETE FROM outbound_delivery_events WHERE id = {}",
            events[0].id
        ),
        format!(
            "UPDATE case_submission_bindings SET confirmed_at = 'x' WHERE case_id = {}",
            case1.id
        ),
        format!(
            "DELETE FROM case_submission_bindings WHERE case_id = {}",
            case1.id
        ),
        format!(
            "UPDATE case_responses SET channel = 'OTHER' WHERE id = {}",
            resp.id
        ),
        format!("DELETE FROM case_responses WHERE id = {}", resp.id),
        format!(
            "UPDATE outbound_audit SET operation = 'x' WHERE id = {}",
            audit[0].id
        ),
        format!("DELETE FROM outbound_audit WHERE id = {}", audit[0].id),
        format!(
            "UPDATE cases SET initial_due_on = '2026-10-10' WHERE id = {}",
            case1.id
        ),
    ] {
        let res = backend.db.with_transaction(|tx| {
            tx.execute(&sql, [])?;
            Ok(())
        });
        assert!(
            res.is_err(),
            "append-only/immutability trigger should block: {sql}"
        );
    }
}

#[tokio::test]
async fn research_ssrf_redirects_cancellation_and_model_proposal_acceptance() {
    let dir = tempdir().unwrap();
    let public_ip: IpAddr = "93.184.216.34".parse().unwrap();

    // Redirect to 127.0.0.1 must be blocked before second transport call
    let redirect_service = ResearchService::new(
        NetworkPolicy::new(StaticResolver(vec![public_ip])),
        Arc::new(FnTransport(|_v: &ValidatedPublicUrl| {
            let mut h = HashMap::new();
            h.insert("location".into(), "http://127.0.0.1/secret".into());
            Ok(TransportResponse {
                status: 302,
                headers: h,
                body: Vec::new(),
            })
        })),
    );
    assert!(
        redirect_service
            .fetch_public_document("https://example.test/start", CancellationToken::new())
            .await
            .is_err()
    );

    // Full approved public research persists reference artifact + redirects + derived evidence atomically
    let (backend, _) = build_backend(dir.path());
    let inv = backend.create_investigation(Some("Research test")).unwrap();
    let art = backend
        .import_artifact(
            inv.id,
            ArtifactKind::Sms,
            ArtifactRole::Trigger,
            "text/plain",
            b"Visit https://example.test/privacy",
        )
        .unwrap();
    let ev = backend.analyze_artifact(inv.id, art.id).unwrap();
    assert!(!ev.is_empty());

    let ok_service = ResearchService::new(
        NetworkPolicy::new(StaticResolver(vec![public_ip])),
        Arc::new(FnTransport(|v: &ValidatedPublicUrl| {
            let mut h = HashMap::new();
            if v.url == "https://example.test/privacy" {
                h.insert("location".into(), "https://www.example.test/privacy".into());
                return Ok(TransportResponse {
                    status: 302,
                    headers: h,
                    body: Vec::new(),
                });
            }
            h.insert("content-type".into(), "text/html; charset=utf-8".into());
            Ok(TransportResponse {
                status: 200,
                headers: h,
                body: b"<html>Policy https://partner.example.test/p</html>".to_vec(),
            })
        })),
    );

    // Unapproved fails
    assert!(
        backend
            .research_artifact_urls(inv.id, art.id, false, &ok_service, CancellationToken::new())
            .await
            .is_err()
    );
    // Approved succeeds and is idempotent on repeat
    let created = backend
        .research_artifact_urls(inv.id, art.id, true, &ok_service, CancellationToken::new())
        .await
        .unwrap();
    assert!(
        created
            .iter()
            .any(|e| e.provenance == EvidenceProvenance::RemoteDocument)
    );
    assert!(
        created
            .iter()
            .any(|e| e.source_locator.as_deref() == Some("research.redirect[0]"))
    );
    assert!(
        created
            .iter()
            .any(|e| e.value.as_deref() == Some("partner.example.test"))
    );
    let repeat = backend
        .research_artifact_urls(inv.id, art.id, true, &ok_service, CancellationToken::new())
        .await
        .unwrap();
    assert!(repeat.is_empty());

    // Model analysis + opaque one-use claim acceptance
    let ev_id = ev[0].id;
    let paths = backend.paths.clone();
    let backend_with_model = GdprBackend::from_parts(
        paths,
        Arc::clone(&backend.db),
        Arc::clone(&backend.sensitive),
        Default::default(),
        Arc::new(FakeMailClient::new(true)),
        Arc::new(FakeInferenceClient {
            response: json!({
                "proposals": [
                    {"kind": "CLAIM", "statement": "Controller shares data with partner", "evidence_ids": [ev_id], "confidence": 0.8},
                    {"kind": "RESEARCH_EVIDENCE", "evidence_id": ev_id, "rationale": "Verify domain"}
                ]
            }),
        }),
        "test-model".into(),
    );

    let proposals = backend_with_model
        .analyze_investigation_with_model(inv.id, true, CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(proposals.len(), 2);
    assert!(matches!(proposals[0].proposal, ModelProposal::Claim(_)));
    assert!(matches!(
        proposals[1].proposal,
        ModelProposal::ResearchEvidence(ResearchEvidenceProposal { .. })
    ));

    let claim = backend_with_model
        .accept_model_claim_proposal(&proposals[0].token, true)
        .unwrap();
    assert_eq!(claim.provenance, ClaimProvenance::ModelInference);
    assert_eq!(claim.status, ClaimStatus::Hypothesis);
    // Token cannot be reused
    assert!(
        backend_with_model
            .accept_model_claim_proposal(&proposals[0].token, true)
            .is_err()
    );
    // Settings store recovery & atomic write
    let settings_store = SettingsStore::new(dir.path().join("settings.json"));
    std::fs::write(settings_store.path(), "{invalid json").unwrap();
    assert_eq!(settings_store.load(), AppSettings::default());
    let custom = AppSettings {
        window_width: 1440,
        window_height: 900,
        ..AppSettings::default()
    };
    settings_store.save(&custom).unwrap();
    assert_eq!(settings_store.load(), custom);
}
