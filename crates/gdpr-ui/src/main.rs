//! GDPR Hunter — Native Rust Dark Neumorphism desktop application.

mod app;
mod widgets;

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Instant;

use chrono::NaiveDate;
use gdpr_core::identity::IdentifierKind;
use gdpr_core::inference::ModelProposalParser;
use gdpr_core::investigation::{ArtifactKind, ArtifactRole};
use gdpr_core::response::ResponseChannel;
use gdpr_core::rights::{CaseRight, ErasureGround};
use gdpr_infra::InfraResult;
use gdpr_infra::backend::GdprBackend;
use gdpr_infra::database::Database;
use gdpr_infra::inference_client::{InferenceClient, InferenceFuture};
use gdpr_infra::mail_handoff::MailClientHandoff;
use gdpr_infra::paths::AppPaths;
use gdpr_infra::sensitive_store::SensitiveStore;
use iced::{Font, Size, window};
use serde_json::{Value, json};
use suite_ui::ThemeTokens;
use tokio_util::sync::CancellationToken;

use crate::app::GdprApp;

fn main() -> iced::Result {
    // Mandatory low-RAM thread & allocator arena sizing BEFORE initializing iced/tokio/rayon
    // (empirically validated on 18-core Meteor Lake: reduces PSS from ~78 MiB to ~20-33 MiB).
    // SAFETY: called single-threaded at the very beginning of main() before spawning any threads.
    unsafe {
        if std::env::var_os("TOKIO_WORKER_THREADS").is_none() {
            std::env::set_var("TOKIO_WORKER_THREADS", "2");
        }
        if std::env::var_os("RAYON_NUM_THREADS").is_none() {
            std::env::set_var("RAYON_NUM_THREADS", "2");
        }
        if std::env::var_os("MALLOC_ARENA_MAX").is_none() {
            std::env::set_var("MALLOC_ARENA_MAX", "2");
        }
    }

    let args: Vec<String> = std::env::args().collect();
    if args.iter().any(|a| a == "--bench-core") {
        run_core_benchmark();
        return Ok(());
    }

    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();

    let memory_keyring = args.iter().any(|a| a == "--memory-keyring")
        || std::env::var("GDPR_HUNTER_MEMORY_KEYRING").as_deref() == Ok("1");

    let initial_size = GdprApp::initial_window_size();

    iced::application(GdprApp::title, GdprApp::update, GdprApp::view)
        .theme(GdprApp::theme)
        .subscription(GdprApp::subscription)
        .default_font(Font::with_name(ThemeTokens::FONT_NAME))
        .window(window::Settings {
            size: initial_size,
            min_size: Some(Size::new(1100.0, 720.0)),
            exit_on_close_request: false,
            platform_specific: window::settings::PlatformSpecific {
                application_id: "gdpr-hunter".into(),
                ..window::settings::PlatformSpecific::default()
            },
            ..window::Settings::default()
        })
        .run_with(move || GdprApp::boot(memory_keyring))
}

struct NoopMail;
impl MailClientHandoff for NoopMail {
    fn open_message(&self, _r: &str, _s: &str, _b: &str) -> InfraResult<bool> {
        Ok(true)
    }
}

struct NoopInference;
impl InferenceClient for NoopInference {
    fn destination(&self) -> &str {
        "http://127.0.0.1:8080"
    }
    fn complete_json<'a>(
        &'a self,
        _m: &'a str,
        _s: &'a str,
        _u: &'a str,
        _c: CancellationToken,
    ) -> InferenceFuture<'a, InfraResult<Value>> {
        Box::pin(async { Ok(json!({"proposals": []})) })
    }
}

/// Apples-to-apples core pipeline benchmark identical to Python M0 `bench_core_pipeline`.
fn run_core_benchmark() {
    const SAMPLE_EMAIL: &[u8] = b"From: Marketing Team <promo@broker.example.com>\r\n\
Reply-To: privacy@broker.example.com\r\n\
Return-Path: <bounce@mailer.example.org>\r\n\
DKIM-Signature: v=1; a=rsa-sha256; d=broker.example.com; s=s1;\r\n\
Message-ID: <abc123@msg.broker.example.com>\r\n\
Content-Type: text/plain; charset=utf-8\r\n\r\n\
Hello, visit https://broker.example.com/optout?id=123 or call +39 02 1234 5678.\r\n";

    let key = [b'k'; 32];
    let mut times_ms = Vec::with_capacity(5);
    for run in 0..5 {
        let base =
            std::env::temp_dir().join(format!("gdpr-hunter-bench-{}-{run}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let t0 = Instant::now();
        let paths = AppPaths::from_roots(base.join("data"), base.join("config"));
        paths.ensure_dirs().expect("dirs");
        let db = Arc::new(Database::open(paths.database_path()).expect("open db"));
        db.initialize().expect("init db");
        let sensitive = Arc::new(SensitiveStore::from_bytes(key));
        let backend = GdprBackend::from_parts(
            paths,
            db,
            sensitive,
            Default::default(),
            Arc::new(NoopMail),
            Arc::new(NoopInference),
            "default".into(),
        );
        backend.set_display_name(Some("Mario Rossi")).expect("name");
        let mut ids = Vec::new();
        for idx in 0..5 {
            let ident = backend
                .add_identifier(
                    IdentifierKind::Email,
                    &format!("mario.{idx}@example.com"),
                    Some(&format!("account-{idx}")),
                )
                .expect("ident");
            ids.push(ident.id);
        }
        let target = backend
            .create_target(
                "Broker SpA",
                Some("broker.example.com"),
                Some("privacy@broker.example.com"),
            )
            .expect("target");
        let case = backend
            .create_case(target.id, CaseRight::Erasure)
            .expect("case");
        let approved = backend
            .approve_case_request(
                case.id,
                Some(ErasureGround::UnlawfulProcessing),
                &ids[..2],
                true,
            )
            .expect("approve");
        backend
            .submit_case(
                case.id,
                approved.id,
                NaiveDate::from_ymd_opt(2026, 9, 4).expect("date"),
                "IT",
                true,
            )
            .expect("submit");
        let body_text = "Response body text ".repeat(20);
        for idx in 0..20 {
            backend
                .record_case_response(
                    case.id,
                    ResponseChannel::Email,
                    NaiveDate::from_ymd_opt(2026, 9, 5).expect("date"),
                    Some(&format!("dpo{idx}@broker.example.com")),
                    Some(&format!("Re: GDPR request #{idx}")),
                    &body_text,
                    true,
                )
                .expect("resp");
        }
        let summaries = backend.list_case_responses(case.id).expect("list resp");
        assert_eq!(summaries.len(), 20);
        for s in &summaries {
            let _ = backend.get_case_response(s.id).expect("get resp");
        }
        let inv = backend
            .create_investigation(Some("Broker phone leak"))
            .expect("inv");
        let art = backend
            .import_artifact(
                inv.id,
                ArtifactKind::Email,
                ArtifactRole::Trigger,
                "message/rfc822",
                SAMPLE_EMAIL,
            )
            .expect("art");
        let ev = backend.analyze_artifact(inv.id, art.id).expect("analyze");
        let ev_ids: HashSet<i64> = ev.iter().map(|e| e.id).collect();
        let min_id = *ev_ids.iter().min().expect("min ev id");
        let parsed = ModelProposalParser::parse(
            &json!({
                "proposals": [{
                    "kind": "CLAIM",
                    "statement": "Broker SpA sent marketing email",
                    "evidence_ids": [min_id],
                    "confidence": 0.85
                }]
            }),
            &ev_ids,
        )
        .expect("parse");
        assert_eq!(parsed.len(), 1);
        let elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;
        times_ms.push(elapsed_ms);
        let _ = std::fs::remove_dir_all(&base);
    }
    let avg: f64 = times_ms.iter().sum::<f64>() / times_ms.len() as f64;
    let min = times_ms.iter().copied().fold(f64::INFINITY, f64::min);
    let max = times_ms.iter().copied().fold(0.0f64, f64::max);
    println!("CORE_PIPELINE_MS: avg={avg:.2} min={min:.2} max={max:.2} runs={times_ms:?}");
}
