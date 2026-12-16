//! Integration tests for `KindlingService`.
//!
//! Behavioural parity with `KindlingService` in
//! `packages/kindling-core/src/service/kindling-service.ts`. Exact-ID parity
//! with the TS service is impossible (both sides mint random UUIDs for
//! defaulted ids), so time-sensitive and identity-sensitive assertions pass
//! explicit ids / timestamps through the deterministic `*_at` seams.

use kindling_service::{
    AppendObservationOptions, CloseCapsuleOptions, CreatePinOptions, KindlingService,
    OpenCapsuleOptions, ServiceError,
};
use kindling_types::{
    CapsuleStatus, CapsuleType, ObservationInput, ObservationKind, PinTargetType, RetrieveOptions,
    RetrievedEntity, ScopeIds,
};

fn service() -> KindlingService {
    KindlingService::open_in_memory().expect("open in-memory service")
}

fn session_scope(session: &str) -> ScopeIds {
    ScopeIds {
        session_id: Some(session.to_string()),
        ..Default::default()
    }
}

fn obs_input(content: &str, scope: ScopeIds) -> ObservationInput {
    ObservationInput {
        id: None,
        kind: ObservationKind::Message,
        content: content.to_string(),
        provenance: None,
        ts: None,
        scope_ids: scope,
        redacted: None,
    }
}

// ===== open_capsule =====

#[test]
fn open_capsule_happy_path() {
    let svc = service();
    let capsule = svc
        .open_capsule(OpenCapsuleOptions {
            kind: CapsuleType::Session,
            intent: "do the thing".to_string(),
            scope_ids: session_scope("s1"),
            id: None,
        })
        .expect("open capsule");

    assert_eq!(capsule.status, CapsuleStatus::Open);
    assert_eq!(capsule.intent, "do the thing");
    assert!(capsule.observation_ids.is_empty());
    assert!(capsule.closed_at.is_none());
    // Defaulted id is a bare UUID (no prefix).
    assert!(!capsule.id.is_empty());
    assert!(!capsule.id.contains('_'));

    // Persisted and retrievable.
    let fetched = svc.get_capsule(&capsule.id).expect("get").expect("present");
    assert_eq!(fetched.id, capsule.id);
}

#[test]
fn open_capsule_duplicate_session_conflict() {
    let svc = service();
    svc.open_capsule(OpenCapsuleOptions {
        kind: CapsuleType::Session,
        intent: "first".to_string(),
        scope_ids: session_scope("dup"),
        id: None,
    })
    .expect("first open");

    let err = svc
        .open_capsule(OpenCapsuleOptions {
            kind: CapsuleType::Session,
            intent: "second".to_string(),
            scope_ids: session_scope("dup"),
            id: None,
        })
        .expect_err("duplicate must conflict");

    assert!(matches!(err, ServiceError::Conflict(_)), "got {err:?}");
}

#[test]
fn open_capsule_non_session_allows_no_session_scope() {
    let svc = service();
    let capsule = svc
        .open_capsule(OpenCapsuleOptions {
            kind: CapsuleType::PocketflowNode,
            intent: "node run".to_string(),
            scope_ids: ScopeIds::default(),
            id: Some("explicit-id".to_string()),
        })
        .expect("open node capsule");
    assert_eq!(capsule.id, "explicit-id");
    assert_eq!(capsule.kind, CapsuleType::PocketflowNode);
}

#[test]
fn open_capsule_empty_intent_is_validation_error() {
    let svc = service();
    let err = svc
        .open_capsule(OpenCapsuleOptions {
            kind: CapsuleType::Session,
            intent: "   ".to_string(),
            scope_ids: session_scope("s2"),
            id: None,
        })
        .expect_err("empty intent rejected");
    assert!(matches!(err, ServiceError::Validation(_)), "got {err:?}");
}

// ===== close_capsule =====

#[test]
fn close_capsule_not_found() {
    let svc = service();
    let err = svc
        .close_capsule("nope", CloseCapsuleOptions::default())
        .expect_err("missing capsule");
    assert!(matches!(err, ServiceError::NotFound(_)), "got {err:?}");
}

#[test]
fn close_capsule_already_closed() {
    let svc = service();
    let capsule = svc
        .open_capsule(OpenCapsuleOptions {
            kind: CapsuleType::Session,
            intent: "to close".to_string(),
            scope_ids: session_scope("close1"),
            id: None,
        })
        .expect("open");

    svc.close_capsule(&capsule.id, CloseCapsuleOptions::default())
        .expect("first close");

    let err = svc
        .close_capsule(&capsule.id, CloseCapsuleOptions::default())
        .expect_err("second close");
    assert!(matches!(err, ServiceError::AlreadyClosed(_)), "got {err:?}");
}

#[test]
fn close_capsule_sets_status_and_closed_at() {
    let svc = service();
    let capsule = svc
        .open_capsule(OpenCapsuleOptions {
            kind: CapsuleType::Session,
            intent: "closing".to_string(),
            scope_ids: session_scope("close2"),
            id: None,
        })
        .expect("open");

    let closed = svc
        .close_capsule_at(
            &capsule.id,
            CloseCapsuleOptions::default(),
            1_700_000_000_000,
        )
        .expect("close");
    assert_eq!(closed.status, CapsuleStatus::Closed);
    assert_eq!(closed.closed_at, Some(1_700_000_000_000));
}

#[test]
fn close_capsule_generate_summary_persists_prefixed_summary() {
    let svc = service();
    let capsule = svc
        .open_capsule(OpenCapsuleOptions {
            kind: CapsuleType::Session,
            intent: "summarise".to_string(),
            scope_ids: session_scope("sum1"),
            id: None,
        })
        .expect("open");

    let closed = svc
        .close_capsule_at(
            &capsule.id,
            CloseCapsuleOptions {
                generate_summary: true,
                summary_content: Some("the work was done".to_string()),
                confidence: None,
            },
            1_700_000_000_000,
        )
        .expect("close with summary");
    assert_eq!(closed.status, CapsuleStatus::Closed);

    let summary = svc
        .get_latest_summary(&capsule.id)
        .expect("get summary")
        .expect("summary present");
    assert!(summary.id.starts_with("sum_"), "id was {}", summary.id);
    assert_eq!(summary.confidence, 1.0);
    assert_eq!(summary.capsule_id, capsule.id);
    assert_eq!(summary.content, "the work was done");
    assert!(summary.evidence_refs.is_empty());
    assert_eq!(summary.created_at, 1_700_000_000_000);
}

#[test]
fn close_capsule_generate_summary_on_empty_capsule_stores_nothing() {
    let svc = service();
    let capsule = svc
        .open_capsule(OpenCapsuleOptions {
            kind: CapsuleType::Session,
            intent: "no summary".to_string(),
            scope_ids: session_scope("sum2"),
            id: None,
        })
        .expect("open");

    svc.close_capsule(
        &capsule.id,
        CloseCapsuleOptions {
            generate_summary: true,
            summary_content: None,
            confidence: None,
        },
    )
    .expect("close");

    assert!(svc
        .get_latest_summary(&capsule.id)
        .expect("get summary")
        .is_none());
}

// ===== closing digest (SUMM-002) =====

fn open_session(svc: &KindlingService, session: &str) -> String {
    svc.open_capsule(OpenCapsuleOptions {
        kind: CapsuleType::Session,
        intent: "digest".to_string(),
        scope_ids: session_scope(session),
        id: None,
    })
    .expect("open")
    .id
}

fn append_to(
    svc: &KindlingService,
    capsule_id: &str,
    session: &str,
    kind: ObservationKind,
    content: &str,
    provenance: serde_json::Value,
) -> String {
    svc.append_observation(
        ObservationInput {
            id: None,
            kind,
            content: content.to_string(),
            provenance: provenance.as_object().cloned(),
            ts: None,
            scope_ids: session_scope(session),
            redacted: None,
        },
        AppendObservationOptions {
            capsule_id: Some(capsule_id.to_string()),
            validate: true,
        },
    )
    .expect("append")
    .observation
    .id
}

/// A captured session: a prompt, a file edit, a failing command, a subagent.
/// Returns the observation ids in that order.
fn seed_session(svc: &KindlingService, capsule_id: &str, session: &str) -> Vec<String> {
    vec![
        append_to(
            svc,
            capsule_id,
            session,
            ObservationKind::Message,
            "make the parser tests pass",
            serde_json::json!({"role": "user"}),
        ),
        append_to(
            svc,
            capsule_id,
            session,
            ObservationKind::FileDiff,
            "Tool: Edit\n\nFile: src/parser.rs\n\nAction: Edited file",
            serde_json::json!({"toolName": "Edit", "filePath": "src/parser.rs", "hasError": false}),
        ),
        append_to(
            svc,
            capsule_id,
            session,
            ObservationKind::Command,
            "Tool: Bash\n\n$ cargo test\n\n1 failed",
            serde_json::json!({"toolName": "Bash", "exitCode": 101, "hasError": false}),
        ),
        append_to(
            svc,
            capsule_id,
            session,
            ObservationKind::NodeEnd,
            "Subagent: Explore\n\nOutput:\nthe tokenizer lives in lexer.rs",
            serde_json::json!({"agentType": "Explore"}),
        ),
    ]
}

fn close_with_digest(svc: &KindlingService, capsule_id: &str) {
    svc.close_capsule_at(
        capsule_id,
        CloseCapsuleOptions {
            generate_summary: true,
            summary_content: None,
            // Ignored for a digest, which always records 0.5.
            confidence: Some(0.9),
        },
        1_700_000_000_000,
    )
    .expect("close");
}

#[test]
fn close_capsule_without_content_stores_a_digest_with_evidence() {
    let svc = service();
    let capsule = open_session(&svc, "dg1");
    let ids = seed_session(&svc, &capsule, "dg1");
    close_with_digest(&svc, &capsule);

    let summary = svc
        .get_latest_summary(&capsule)
        .expect("get summary")
        .expect("digest stored");
    assert_eq!(
        summary.content,
        "Session digest (built by kindling from this capsule's observations; not model-written)\n\
         \n\
         Files touched:\n\
         - src/parser.rs\n\
         \n\
         Failed commands:\n\
         - $ cargo test (exit 101)\n\
         \n\
         Recent prompts:\n\
         - make the parser tests pass\n\
         \n\
         Subagent results:\n\
         - Subagent: Explore Output: the tokenizer lives in lexer.rs"
    );
    assert_eq!(summary.confidence, 0.5);
    assert_eq!(summary.created_at, 1_700_000_000_000);
    assert_eq!(
        summary.evidence_refs,
        vec![
            ids[1].clone(),
            ids[2].clone(),
            ids[0].clone(),
            ids[3].clone()
        ]
    );

    // It is the scope's current summary for retrieval.
    let result = svc
        .retrieve(RetrieveOptions {
            query: "parser".to_string(),
            scope_ids: session_scope("dg1"),
            ..Default::default()
        })
        .expect("retrieve");
    assert_eq!(
        result.current_summary.map(|s| s.id),
        Some(summary.id.clone())
    );
}

#[test]
fn close_capsule_digest_is_deterministic() {
    let svc = service();
    let first = open_session(&svc, "dg2a");
    seed_session(&svc, &first, "dg2a");
    close_with_digest(&svc, &first);
    let second = open_session(&svc, "dg2b");
    seed_session(&svc, &second, "dg2b");
    close_with_digest(&svc, &second);

    let a = svc.get_latest_summary(&first).unwrap().unwrap();
    let b = svc.get_latest_summary(&second).unwrap().unwrap();
    assert_eq!(a.content, b.content);
    assert_eq!(a.evidence_refs.len(), b.evidence_refs.len());
}

#[test]
fn close_capsule_explicit_content_wins_over_the_digest() {
    let svc = service();
    let capsule = open_session(&svc, "dg3");
    seed_session(&svc, &capsule, "dg3");
    svc.close_capsule(
        &capsule,
        CloseCapsuleOptions {
            generate_summary: true,
            summary_content: Some("my own words".to_string()),
            confidence: Some(0.9),
        },
    )
    .expect("close");

    let summary = svc.get_latest_summary(&capsule).unwrap().unwrap();
    assert_eq!(summary.content, "my own words");
    assert_eq!(summary.confidence, 0.9);
    assert!(summary.evidence_refs.is_empty());
}

#[test]
fn close_capsule_without_generate_summary_stores_no_digest() {
    let svc = service();
    let capsule = open_session(&svc, "dg4");
    seed_session(&svc, &capsule, "dg4");
    svc.close_capsule(&capsule, CloseCapsuleOptions::default())
        .expect("close");
    assert!(svc.get_latest_summary(&capsule).unwrap().is_none());
}

/// Write `observation` straight to the store and link it to `capsule`,
/// skipping the service boundary's cleanup, as an import can.
fn insert_unsanitized(
    svc: &KindlingService,
    capsule: &str,
    observation: kindling_types::Observation,
) {
    let id = observation.id.clone();
    svc.store()
        .insert_observation(&observation)
        .expect("insert raw");
    svc.store()
        .attach_observation_to_capsule(capsule, &id)
        .expect("attach");
}

fn raw_observation(
    id: &str,
    kind: ObservationKind,
    content: &str,
    provenance: serde_json::Value,
    session: &str,
) -> kindling_types::Observation {
    kindling_types::Observation {
        id: id.to_string(),
        kind,
        content: content.to_string(),
        provenance: provenance.as_object().cloned().unwrap(),
        ts: 1,
        scope_ids: session_scope(session),
        redacted: false,
    }
}

/// The digest applies the service boundary's content cleanup to every line,
/// so an observation that reached the store without it (written straight to
/// the store here, as an import could) is masked in the digest: secrets.
#[test]
fn close_capsule_digest_masks_secrets() {
    let svc = service();
    let capsule = open_session(&svc, "dg5");
    let raw = "deploy with sk-ant-api03-AbCdEfGhIjKlMnOpQrStUvWxYz1234 now";
    insert_unsanitized(
        &svc,
        &capsule,
        raw_observation(
            "raw-secret",
            ObservationKind::Message,
            raw,
            serde_json::json!({"role": "user"}),
            "dg5",
        ),
    );
    close_with_digest(&svc, &capsule);

    let summary = svc.get_latest_summary(&capsule).unwrap().unwrap();
    assert!(
        !summary.content.contains("sk-ant-api03"),
        "{}",
        summary.content
    );
    assert!(
        summary
            .content
            .contains(&kindling_service::filter::mask_secrets(raw)),
        "{}",
        summary.content
    );
}

/// The same cleanup strips URL credentials and scrubs command variable
/// assignments, matching what the boundary stores for the same content.
#[test]
fn close_capsule_digest_strips_url_credentials_and_command_assignments() {
    let svc = service();
    let capsule = open_session(&svc, "dg8");
    insert_unsanitized(
        &svc,
        &capsule,
        raw_observation(
            "raw-url",
            ObservationKind::Message,
            "clone https://alice:hunter2@git.example.com/repo.git?token=sekrit",
            serde_json::json!({"role": "user"}),
            "dg8",
        ),
    );
    insert_unsanitized(
        &svc,
        &capsule,
        raw_observation(
            "raw-cmd",
            ObservationKind::Command,
            "Tool: Bash\n\n$ NPM_TOKEN=abc123secretvalue npm publish",
            serde_json::json!({"toolName": "Bash", "exitCode": 1}),
            "dg8",
        ),
    );
    close_with_digest(&svc, &capsule);

    let summary = svc.get_latest_summary(&capsule).unwrap().unwrap();
    for leaked in ["alice", "hunter2", "sekrit", "abc123secretvalue"] {
        assert!(
            !summary.content.contains(leaked),
            "{leaked} in {}",
            summary.content
        );
    }
    assert!(
        summary
            .content
            .contains("- $ NPM_TOKEN=[REDACTED] npm publish (exit 1)"),
        "{}",
        summary.content
    );
    assert!(
        summary.content.contains("git.example.com/repo.git"),
        "{}",
        summary.content
    );
    assert_eq!(summary.evidence_refs, ["raw-cmd", "raw-url"]);
}

/// A capsule holding a forgotten observation: the digest leaves it out, and
/// SUMM-001's insert trigger then redacts the digest itself, because other
/// lines may restate the forgotten one. Nothing of the session resurfaces.
#[test]
fn close_capsule_digest_of_a_capsule_with_a_forgotten_observation_is_redacted() {
    let svc = service();
    let capsule = open_session(&svc, "dg6");
    let ids = seed_session(&svc, &capsule, "dg6");
    svc.forget(&ids[0]).expect("forget the prompt");
    close_with_digest(&svc, &capsule);

    let summary = svc.get_latest_summary(&capsule).unwrap().unwrap();
    assert_eq!(summary.content, "[redacted]");
    assert!(!summary.evidence_refs.contains(&ids[0]));
    assert_eq!(summary.evidence_refs.len(), 3, "{summary:?}");
    let result = svc
        .retrieve(RetrieveOptions {
            query: "parser".to_string(),
            scope_ids: session_scope("dg6"),
            ..Default::default()
        })
        .expect("retrieve");
    assert!(result.current_summary.is_none(), "{result:?}");
    assert!(svc.latest_summary(&session_scope("dg6")).unwrap().is_none());
}

/// Forgetting an observation after close redacts the digest that used it.
#[test]
fn forget_after_close_redacts_the_digest() {
    let svc = service();
    let capsule = open_session(&svc, "dg7");
    let ids = seed_session(&svc, &capsule, "dg7");
    close_with_digest(&svc, &capsule);
    svc.forget(&ids[2]).expect("forget the command");

    let summary = svc.get_latest_summary(&capsule).unwrap().unwrap();
    assert_eq!(summary.content, "[redacted]");
    assert!(svc.latest_summary(&session_scope("dg7")).unwrap().is_none());
}

#[test]
fn close_capsule_invalid_confidence_is_validation_error() {
    let svc = service();
    let capsule = svc
        .open_capsule(OpenCapsuleOptions {
            kind: CapsuleType::Session,
            intent: "bad conf".to_string(),
            scope_ids: session_scope("conf1"),
            id: None,
        })
        .expect("open");

    let err = svc
        .close_capsule(
            &capsule.id,
            CloseCapsuleOptions {
                generate_summary: true,
                summary_content: Some("x".to_string()),
                confidence: Some(2.0),
            },
        )
        .expect_err("confidence out of range");
    assert!(matches!(err, ServiceError::Validation(_)), "got {err:?}");
}

// ===== append_observation =====

#[test]
fn append_observation_happy_path_is_retrievable() {
    let svc = service();
    let scope = session_scope("a1");
    let obs = svc
        .append_observation(
            obs_input("the quick brown fox", scope.clone()),
            AppendObservationOptions::default(),
        )
        .expect("append")
        .observation;

    assert!(!obs.id.is_empty());
    assert!(!obs.id.contains('_')); // bare UUID
    assert!(!obs.redacted);

    let result = svc
        .retrieve(RetrieveOptions {
            query: "fox".to_string(),
            scope_ids: scope,
            token_budget: None,
            max_candidates: None,
            include_redacted: None,
            query_mode: None,
            exclude_session_ids: Vec::new(),
        })
        .expect("retrieve");
    assert!(result.candidates.iter().any(|c| matches!(
        &c.entity,
        RetrievedEntity::Observation(o) if o.id == obs.id
    )));
}

#[test]
fn append_observation_attaches_to_capsule() {
    let svc = service();
    let scope = session_scope("a2");
    let capsule = svc
        .open_capsule(OpenCapsuleOptions {
            kind: CapsuleType::Session,
            intent: "attach".to_string(),
            scope_ids: scope.clone(),
            id: None,
        })
        .expect("open");

    let obs = svc
        .append_observation(
            obs_input("attached content", scope),
            AppendObservationOptions {
                capsule_id: Some(capsule.id.clone()),
                validate: true,
            },
        )
        .expect("append")
        .observation;

    let fetched = svc.get_capsule(&capsule.id).expect("get").expect("present");
    assert_eq!(fetched.observation_ids, vec![obs.id]);
}

#[test]
fn append_observation_empty_content_is_validation_error() {
    let svc = service();
    let err = svc
        .append_observation(
            obs_input("   ", session_scope("a3")),
            AppendObservationOptions::default(),
        )
        .expect_err("whitespace content rejected");
    assert!(matches!(err, ServiceError::Validation(_)), "got {err:?}");
}

#[test]
fn append_observation_validate_false_skips_validation() {
    let svc = service();
    // Whitespace content would normally fail validation; with validate:false
    // it is stored as-is (after secret masking, which leaves it untouched).
    let obs = svc
        .append_observation(
            obs_input("   ", session_scope("a4")),
            AppendObservationOptions {
                capsule_id: None,
                validate: false,
            },
        )
        .expect("append without validation")
        .observation;
    let stored = svc.get_observation(&obs.id).expect("get").expect("present");
    assert_eq!(stored.content, "   ");
}

#[test]
fn append_observation_masks_secrets_at_service_boundary() {
    let svc = service();
    // Pattern + expected mask come straight from the kindling-filter fixtures.
    let raw = "api_key=abcdef123456789 and more text";
    let expected = kindling_service::filter::mask_secrets(raw);
    assert_eq!(expected, "api_key=[REDACTED] and more text");

    let obs = svc
        .append_observation(
            obs_input(raw, session_scope("sec1")),
            AppendObservationOptions::default(),
        )
        .expect("append")
        .observation;

    // Returned observation already carries the masked content.
    assert_eq!(obs.content, expected);

    let stored = svc.get_observation(&obs.id).expect("get").expect("present");
    assert_eq!(stored.content, expected);
    assert!(!stored.content.contains("abcdef123456789"));
}

#[test]
fn append_observation_masks_anthropic_key() {
    let svc = service();
    let raw = "using sk-ant-api03-AbCdEfGhIjKlMnOpQrStUvWxYz1234 for auth";
    let obs = svc
        .append_observation(
            obs_input(raw, session_scope("sec2")),
            AppendObservationOptions::default(),
        )
        .expect("append")
        .observation;
    assert!(!obs
        .content
        .contains("sk-ant-api03-AbCdEfGhIjKlMnOpQrStUvWxYz1234"));
    assert_eq!(obs.content, kindling_service::filter::mask_secrets(raw));
}

#[test]
fn append_observation_reports_redaction_evidence() {
    let svc = service();
    // Two distinct secret classes in one payload: a credential assignment and a
    // bearer token. Evidence must count both and name both classes — never the
    // matched substrings.
    let raw = "api_key=abcdef123456789 and Bearer abcdefghijklmnopqrstuvwxyz here";
    let outcome = svc
        .append_observation(
            obs_input(raw, session_scope("evid1")),
            AppendObservationOptions::default(),
        )
        .expect("append");

    assert_eq!(outcome.redaction.count, 2, "two secrets were masked");
    assert_eq!(
        outcome.redaction.classes,
        vec![
            "credentialAssignment".to_string(),
            "bearerToken".to_string()
        ],
        "classes are reported in detection order"
    );

    // The evidence (and the whole outcome) must not leak any raw secret bytes:
    // only counts, class names, and the already-masked content.
    let debug = format!("{outcome:?}");
    assert!(
        !debug.contains("abcdef123456789"),
        "no raw credential leaks"
    );
    assert!(
        !debug.contains("abcdefghijklmnopqrstuvwxyz"),
        "no raw bearer token leaks"
    );
    assert!(outcome.observation.content.contains("[REDACTED]"));
}

#[test]
fn append_observation_clean_content_reports_empty_evidence() {
    let svc = service();
    let outcome = svc
        .append_observation(
            obs_input("nothing sensitive here", session_scope("evid2")),
            AppendObservationOptions::default(),
        )
        .expect("append");
    assert_eq!(outcome.redaction.count, 0);
    assert!(outcome.redaction.classes.is_empty());
}

#[test]
fn append_observation_reports_evidence_even_on_dedup() {
    let svc = service();
    let scope = session_scope("evid3");

    // First append seeds the id with clean content.
    let mut first = obs_input("clean original body", scope.clone());
    first.id = Some("evid-fixed".to_string());
    let first_out = svc
        .append_observation(first, AppendObservationOptions::default())
        .expect("first append");
    assert!(!first_out.deduplicated);
    assert_eq!(first_out.redaction.count, 0);

    // Replay the same id with secret-bearing content. The stored row wins
    // (deduplicated), but the evidence reflects THIS request's masking pass so
    // the caller still learns the replayed payload carried a secret.
    let mut second = obs_input("password=hunter2hunter2 in the replay", scope);
    second.id = Some("evid-fixed".to_string());
    let second_out = svc
        .append_observation(second, AppendObservationOptions::default())
        .expect("second append");
    assert!(second_out.deduplicated, "duplicate id deduplicates");
    assert_eq!(
        second_out.observation.content, "clean original body",
        "dedup returns the original stored row, unchanged"
    );
    assert_eq!(
        second_out.redaction.count, 1,
        "evidence reflects the incoming (replayed) content's masking"
    );
    assert_eq!(
        second_out.redaction.classes,
        vec!["credentialAssignment".to_string()]
    );
}

#[test]
fn append_observation_dedups_on_id_returns_existing_unchanged() {
    let svc = service();
    let scope = session_scope("dedup1");

    // First append with an explicit id → written, not deduplicated.
    let mut first = obs_input("the original content", scope.clone());
    first.id = Some("fixed-id".to_string());
    let first_out = svc
        .append_observation(first, AppendObservationOptions::default())
        .expect("first append");
    assert!(!first_out.deduplicated, "first append must not be a dedup");
    assert_eq!(first_out.observation.content, "the original content");
    assert_eq!(first_out.observation.id, "fixed-id");

    // Second append reuses the id but carries DIFFERENT content. The store
    // must ignore the write and the service must return the ORIGINAL stored
    // row, marked deduplicated — never the incoming content.
    let mut second = obs_input("a DIFFERENT body that must be discarded", scope);
    second.id = Some("fixed-id".to_string());
    let second_out = svc
        .append_observation(second, AppendObservationOptions::default())
        .expect("second append");
    assert!(second_out.deduplicated, "duplicate id must be deduplicated");
    assert_eq!(
        second_out.observation.content, "the original content",
        "dedup must return the original stored content, not the incoming one"
    );
    assert_eq!(second_out.observation.id, "fixed-id");

    // The stored row itself is unchanged.
    let stored = svc
        .get_observation("fixed-id")
        .expect("get")
        .expect("present");
    assert_eq!(stored.content, "the original content");
}

#[test]
fn append_observation_dedup_does_not_remask_or_mutate_stored_row() {
    let svc = service();
    let scope = session_scope("dedup2");

    // First append stores a clean (no-secret) body under a fixed id.
    let mut first = obs_input("plain stored body", scope.clone());
    first.id = Some("redact-id".to_string());
    let first_out = svc
        .append_observation(first, AppendObservationOptions::default())
        .expect("first append");
    assert_eq!(first_out.observation.content, "plain stored body");

    // A second append reuses the id with content that DOES contain a secret.
    // If the dedup path re-ran masking or overwrote the row, the stored content
    // would change; it must not. The returned row is the untouched original.
    let mut second = obs_input("api_key=abcdef123456789 leaked", scope);
    second.id = Some("redact-id".to_string());
    let second_out = svc
        .append_observation(second, AppendObservationOptions::default())
        .expect("second append");
    assert!(second_out.deduplicated);
    assert_eq!(
        second_out.observation.content, "plain stored body",
        "dedup must not re-mask or overwrite the stored row"
    );

    let stored = svc
        .get_observation("redact-id")
        .expect("get")
        .expect("present");
    assert_eq!(stored.content, "plain stored body");
    assert!(!stored.content.contains("[REDACTED]"));
}

#[test]
fn append_observation_replay_after_forget_keeps_redacted_row() {
    let svc = service();
    let scope = session_scope("dedup_forget");

    // Store an observation under a fixed id.
    let mut first = obs_input("content to be forgotten", scope.clone());
    first.id = Some("forget-replay-id".to_string());
    svc.append_observation(first, AppendObservationOptions::default())
        .expect("first append");

    // Forget it: content is redacted, the row (and its id) persists.
    svc.forget("forget-replay-id").expect("forget");
    let redacted = svc
        .get_observation("forget-replay-id")
        .expect("get")
        .expect("present");
    assert!(redacted.redacted);
    assert_eq!(redacted.content, "[redacted]");

    // Replay the same id with the original content. The id still exists, so the
    // store ignores the write and the service returns the EXISTING (redacted)
    // row, deduplicated. Forget wins; the original content is NOT restored.
    let mut replay = obs_input("content to be forgotten", scope);
    replay.id = Some("forget-replay-id".to_string());
    let out = svc
        .append_observation(replay, AppendObservationOptions::default())
        .expect("replay append");
    assert!(out.deduplicated, "replay of a forgotten id still dedups");
    assert!(
        out.observation.redacted,
        "the returned row stays redacted (forget wins over replay)"
    );
    assert_eq!(
        out.observation.content, "[redacted]",
        "replay must not resurrect the forgotten content"
    );

    let stored = svc
        .get_observation("forget-replay-id")
        .expect("get")
        .expect("present");
    assert!(stored.redacted);
    assert_eq!(stored.content, "[redacted]");
}

#[test]
fn append_observation_dedup_reattach_to_capsule_is_idempotent() {
    let svc = service();
    let scope = session_scope("dedup3");
    let capsule = svc
        .open_capsule(OpenCapsuleOptions {
            kind: CapsuleType::Session,
            intent: "dedup attach".to_string(),
            scope_ids: scope.clone(),
            id: None,
        })
        .expect("open");

    let mut first = obs_input("attached once", scope.clone());
    first.id = Some("attach-id".to_string());
    let opts = AppendObservationOptions {
        capsule_id: Some(capsule.id.clone()),
        validate: true,
    };
    svc.append_observation(first, opts.clone())
        .expect("first append");

    // Replay the same id, re-attaching to the same capsule. Must dedup and not
    // duplicate the capsule link.
    let mut second = obs_input("attached again (ignored)", scope);
    second.id = Some("attach-id".to_string());
    let out = svc.append_observation(second, opts).expect("second append");
    assert!(out.deduplicated);

    let fetched = svc.get_capsule(&capsule.id).expect("get").expect("present");
    assert_eq!(
        fetched.observation_ids,
        vec!["attach-id"],
        "re-attach of a deduplicated observation must not duplicate the link"
    );
}

// ===== pin / unpin / list_pins =====

#[test]
fn pin_has_prefix_and_ttl_expiry() {
    let svc = service();
    let scope = session_scope("p1");
    let pin = svc
        .pin_at(
            CreatePinOptions {
                target_type: PinTargetType::Observation,
                target_id: "obs-123".to_string(),
                note: Some("keep this".to_string()),
                ttl_ms: Some(1000),
                scope_ids: Some(scope.clone()),
            },
            5_000,
        )
        .expect("pin");

    assert!(pin.id.starts_with("pin_"), "id was {}", pin.id);
    assert_eq!(pin.created_at, 5_000);
    assert_eq!(pin.expires_at, Some(6_000));
    assert_eq!(pin.reason.as_deref(), Some("keep this"));

    // Active just before expiry.
    let active = svc.list_pins_at(Some(&scope), 5_999).expect("list active");
    assert!(active.iter().any(|p| p.id == pin.id));

    // Gone at/after expiry.
    let expired = svc.list_pins_at(Some(&scope), 6_000).expect("list expired");
    assert!(!expired.iter().any(|p| p.id == pin.id));
}

#[test]
fn pin_ttl_positive_overflow_is_validation_error() {
    let svc = service();
    let err = svc
        .pin_at(
            CreatePinOptions {
                target_type: PinTargetType::Observation,
                target_id: "obs-overflow-pos".to_string(),
                note: None,
                ttl_ms: Some(1),
                scope_ids: Some(session_scope("overflow-pos")),
            },
            i64::MAX,
        )
        .expect_err("positive overflow rejected");
    match err {
        ServiceError::Validation(errors) => {
            assert!(
                errors.iter().any(|e| e.field == "ttlMs"),
                "expected ttlMs overflow, got {errors:?}"
            );
        }
        other => panic!("expected Validation, got {other:?}"),
    }
}

#[test]
fn pin_ttl_negative_overflow_is_validation_error() {
    let svc = service();
    let err = svc
        .pin_at(
            CreatePinOptions {
                target_type: PinTargetType::Observation,
                target_id: "obs-overflow-neg".to_string(),
                note: None,
                ttl_ms: Some(-1),
                scope_ids: Some(session_scope("overflow-neg")),
            },
            i64::MIN,
        )
        .expect_err("negative overflow rejected");
    match err {
        ServiceError::Validation(errors) => {
            assert!(
                errors.iter().any(|e| e.field == "ttlMs"),
                "expected ttlMs overflow, got {errors:?}"
            );
        }
        other => panic!("expected Validation, got {other:?}"),
    }
}

#[test]
fn pin_without_ttl_never_expires() {
    let svc = service();
    let scope = session_scope("p2");
    let pin = svc
        .pin_at(
            CreatePinOptions {
                target_type: PinTargetType::Summary,
                target_id: "sum-1".to_string(),
                note: None,
                ttl_ms: None,
                scope_ids: Some(scope.clone()),
            },
            10,
        )
        .expect("pin");
    assert!(pin.expires_at.is_none());
    let active = svc
        .list_pins_at(Some(&scope), i64::MAX)
        .expect("list far future");
    assert!(active.iter().any(|p| p.id == pin.id));
}

#[test]
fn unpin_removes_pin() {
    let svc = service();
    let scope = session_scope("p3");
    let pin = svc
        .pin_at(
            CreatePinOptions {
                target_type: PinTargetType::Observation,
                target_id: "obs-x".to_string(),
                note: None,
                ttl_ms: None,
                scope_ids: Some(scope.clone()),
            },
            0,
        )
        .expect("pin");

    svc.unpin(&pin.id).expect("unpin");
    let pins = svc.list_pins_at(Some(&scope), 0).expect("list");
    assert!(!pins.iter().any(|p| p.id == pin.id));

    // Removing again is a NotFound error (store contract).
    let err = svc.unpin(&pin.id).expect_err("double unpin");
    assert!(matches!(err, ServiceError::Store(_)), "got {err:?}");
}

// ===== retrieve: pinned observation surfaces =====

#[test]
fn retrieve_surfaces_pinned_observation() {
    let svc = service();
    let scope = session_scope("r1");
    let obs = svc
        .append_observation(
            obs_input("pinned material here", scope.clone()),
            AppendObservationOptions::default(),
        )
        .expect("append")
        .observation;

    svc.pin_at(
        CreatePinOptions {
            target_type: PinTargetType::Observation,
            target_id: obs.id.clone(),
            note: None,
            ttl_ms: None,
            scope_ids: Some(scope.clone()),
        },
        1_000,
    )
    .expect("pin");

    let result = svc
        .retrieve_at(
            RetrieveOptions {
                query: "nomatch".to_string(),
                scope_ids: scope,
                token_budget: None,
                max_candidates: None,
                include_redacted: None,
                query_mode: None,
                exclude_session_ids: Vec::new(),
            },
            2_000,
        )
        .expect("retrieve");

    assert!(result.pins.iter().any(|p| matches!(
        &p.target,
        RetrievedEntity::Observation(o) if o.id == obs.id
    )));
}

// ===== forget =====

#[test]
fn forget_redacts_observation() {
    let svc = service();
    let obs = svc
        .append_observation(
            obs_input("sensitive note", session_scope("f1")),
            AppendObservationOptions::default(),
        )
        .expect("append")
        .observation;

    svc.forget(&obs.id).expect("forget");

    let stored = svc.get_observation(&obs.id).expect("get").expect("present");
    assert!(stored.redacted);
    assert_eq!(stored.content, "[redacted]");
}

/// GH-321: a second forget of the same observation must not corrupt the FTS
/// index. Before the fix, retrieval then failed with `fts_rank` NULL.
#[test]
fn forget_twice_keeps_retrieval_working() {
    let svc = service();
    let mut ids = Vec::new();
    for i in 0..5 {
        let obs = svc
            .append_observation(
                obs_input(&format!("alpha beta redacted {i}"), session_scope("s1")),
                AppendObservationOptions::default(),
            )
            .expect("append")
            .observation;
        ids.push(obs.id);
    }

    svc.forget(&ids[0]).expect("first forget");
    svc.forget(&ids[0])
        .expect("repeat forget is a no-op, not an error");

    for query in ["alpha", "redacted"] {
        let result = svc
            .retrieve(RetrieveOptions {
                query: query.to_string(),
                scope_ids: session_scope("s1"),
                token_budget: None,
                max_candidates: None,
                include_redacted: None,
                query_mode: None,
                exclude_session_ids: Vec::new(),
            })
            .unwrap_or_else(|e| panic!("retrieve {query:?} after double forget: {e:?}"));
        assert_eq!(result.candidates.len(), 4, "query {query:?}");
    }
}

#[test]
fn forget_missing_observation_errors() {
    let svc = service();
    let err = svc.forget("ghost").expect_err("missing");
    assert!(matches!(err, ServiceError::Store(_)), "got {err:?}");
}

// ===== read accessors =====

#[test]
fn get_open_capsule_for_session() {
    let svc = service();
    let capsule = svc
        .open_capsule(OpenCapsuleOptions {
            kind: CapsuleType::Session,
            intent: "live".to_string(),
            scope_ids: session_scope("open1"),
            id: None,
        })
        .expect("open");

    let found = svc
        .get_open_capsule("open1")
        .expect("get open")
        .expect("present");
    assert_eq!(found.id, capsule.id);

    assert!(svc
        .get_open_capsule("does-not-exist")
        .expect("get open")
        .is_none());
}

#[test]
fn get_summary_by_id() {
    let svc = service();
    let capsule = svc
        .open_capsule(OpenCapsuleOptions {
            kind: CapsuleType::Session,
            intent: "s".to_string(),
            scope_ids: session_scope("gs1"),
            id: None,
        })
        .expect("open");
    svc.close_capsule_at(
        &capsule.id,
        CloseCapsuleOptions {
            generate_summary: true,
            summary_content: Some("done".to_string()),
            confidence: Some(0.5),
        },
        1,
    )
    .expect("close");

    let latest = svc
        .get_latest_summary(&capsule.id)
        .expect("latest")
        .expect("present");
    let by_id = svc
        .get_summary(&latest.id)
        .expect("by id")
        .expect("present");
    assert_eq!(by_id.id, latest.id);
    assert_eq!(by_id.confidence, 0.5);
}

// ===== injection context =====

fn repo_scope(repo: &str) -> ScopeIds {
    ScopeIds {
        repo_id: Some(repo.to_string()),
        ..Default::default()
    }
}

#[test]
fn session_start_context_orders_recent_and_resolves_pins() {
    let svc = service();
    let scope = repo_scope("/r");

    // Three observations at increasing ts; newest must come first.
    let mut obs_ids = Vec::new();
    for (i, ts) in [(1, 1000_i64), (2, 2000), (3, 3000)] {
        let o = svc
            .append_observation_at(
                obs_input(&format!("obs {i}"), scope.clone()),
                AppendObservationOptions::default(),
                ts,
            )
            .expect("append")
            .observation;
        obs_ids.push(o.id);
    }

    // Pin the middle observation with a note.
    svc.pin_at(
        CreatePinOptions {
            target_type: PinTargetType::Observation,
            target_id: obs_ids[1].clone(),
            note: Some("keep this".to_string()),
            ttl_ms: None,
            scope_ids: Some(scope.clone()),
        },
        3000,
    )
    .expect("pin");

    let ctx = svc
        .session_start_context_at(&scope, 10, 3000)
        .expect("session start context");

    // Recent: newest first.
    let recent: Vec<&str> = ctx.recent.iter().map(|o| o.content.as_str()).collect();
    assert_eq!(recent, vec!["obs 3", "obs 2", "obs 1"]);

    // Pin resolved to target content + note.
    assert_eq!(ctx.pins.len(), 1);
    assert_eq!(ctx.pins[0].note.as_deref(), Some("keep this"));
    assert_eq!(ctx.pins[0].content.as_deref(), Some("obs 2"));
}

#[test]
fn session_start_context_respects_max_results_and_redaction() {
    let svc = service();
    let scope = repo_scope("/r");

    let mut ids = Vec::new();
    for (i, ts) in [(1, 1000_i64), (2, 2000), (3, 3000)] {
        let o = svc
            .append_observation_at(
                obs_input(&format!("obs {i}"), scope.clone()),
                AppendObservationOptions::default(),
                ts,
            )
            .expect("append")
            .observation;
        ids.push(o.id);
    }
    // Redact the newest — it must drop out.
    svc.forget(&ids[2]).expect("forget");

    let ctx = svc.session_start_context_at(&scope, 1, 4000).expect("ctx");
    // Cap of 1, redacted excluded → only "obs 2".
    assert_eq!(ctx.recent.len(), 1);
    assert_eq!(ctx.recent[0].content, "obs 2");
}

#[test]
fn session_start_context_excludes_expired_pins() {
    let svc = service();
    let scope = repo_scope("/r");
    let o = svc
        .append_observation_at(
            obs_input("target", scope.clone()),
            AppendObservationOptions::default(),
            1000,
        )
        .expect("append")
        .observation;
    // Pin expires at 1000 + 500 = 1500.
    svc.pin_at(
        CreatePinOptions {
            target_type: PinTargetType::Observation,
            target_id: o.id,
            note: None,
            ttl_ms: Some(500),
            scope_ids: Some(scope.clone()),
        },
        1000,
    )
    .expect("pin");

    // At now=2000 the pin has expired.
    let ctx = svc.session_start_context_at(&scope, 10, 2000).expect("ctx");
    assert!(ctx.pins.is_empty(), "expired pin must not appear");
}

#[test]
fn session_start_context_is_empty_when_nothing() {
    let svc = service();
    let ctx = svc
        .session_start_context_at(&repo_scope("/empty"), 10, 1000)
        .expect("ctx");
    assert!(ctx.is_empty());
}

#[test]
fn pre_compact_context_picks_latest_summary_and_resolves_pins() {
    let svc = service();
    let scope = repo_scope("/r");

    // Two capsules in the repo, each with a summary; newest summary wins.
    let cap1 = svc
        .open_capsule(OpenCapsuleOptions {
            kind: CapsuleType::PocketflowNode,
            intent: "c1".to_string(),
            scope_ids: scope.clone(),
            id: None,
        })
        .expect("open c1");
    svc.close_capsule_at(
        &cap1.id,
        CloseCapsuleOptions {
            generate_summary: true,
            summary_content: Some("older summary".to_string()),
            confidence: Some(0.7),
        },
        1000,
    )
    .expect("close c1");

    let cap2 = svc
        .open_capsule(OpenCapsuleOptions {
            kind: CapsuleType::PocketflowNode,
            intent: "c2".to_string(),
            scope_ids: scope.clone(),
            id: None,
        })
        .expect("open c2");
    svc.close_capsule_at(
        &cap2.id,
        CloseCapsuleOptions {
            generate_summary: true,
            summary_content: Some("newer summary".to_string()),
            confidence: Some(0.9),
        },
        2000,
    )
    .expect("close c2");

    // Pin a summary by id.
    let latest = svc
        .get_latest_summary(&cap2.id)
        .expect("get")
        .expect("present");
    svc.pin_at(
        CreatePinOptions {
            target_type: PinTargetType::Summary,
            target_id: latest.id.clone(),
            note: Some("summary pin".to_string()),
            ttl_ms: None,
            scope_ids: Some(scope.clone()),
        },
        2000,
    )
    .expect("pin");

    let ctx = svc
        .pre_compact_context_at(&scope, 2000)
        .expect("pre compact context");

    let summary = ctx.latest_summary.expect("a summary");
    assert_eq!(summary.content, "newer summary");

    assert_eq!(ctx.pins.len(), 1);
    assert_eq!(ctx.pins[0].note.as_deref(), Some("summary pin"));
    assert_eq!(ctx.pins[0].content.as_deref(), Some("newer summary"));
}

#[test]
fn pre_compact_context_is_empty_when_nothing() {
    let svc = service();
    let ctx = svc
        .pre_compact_context_at(&repo_scope("/empty"), 1000)
        .expect("ctx");
    assert!(ctx.is_empty());
    assert!(ctx.latest_summary.is_none());
}

#[test]
fn latest_summary_matches_the_pre_compact_summary() {
    let svc = service();
    let scope = repo_scope("/r");
    assert!(svc.latest_summary(&scope).expect("empty").is_none());

    for (intent, content, at) in [("c1", "older summary", 1000), ("c2", "newer summary", 2000)] {
        let cap = svc
            .open_capsule(OpenCapsuleOptions {
                kind: CapsuleType::PocketflowNode,
                intent: intent.to_string(),
                scope_ids: scope.clone(),
                id: None,
            })
            .expect("open");
        svc.close_capsule_at(
            &cap.id,
            CloseCapsuleOptions {
                generate_summary: true,
                summary_content: Some(content.to_string()),
                confidence: Some(0.9),
            },
            at,
        )
        .expect("close");
    }

    let latest = svc
        .latest_summary(&scope)
        .expect("latest")
        .expect("present");
    assert_eq!(latest.content, "newer summary");
    let ctx = svc.pre_compact_context_at(&scope, 2000).expect("ctx");
    assert_eq!(ctx.latest_summary, Some(latest));
    assert!(svc
        .latest_summary(&repo_scope("/other"))
        .expect("other scope")
        .is_none());
}

#[test]
fn stats_counts_without_exposing_redacted_content() {
    let svc = service();
    let scope = session_scope("s1");
    let capsule = svc
        .open_capsule(OpenCapsuleOptions {
            kind: CapsuleType::Session,
            intent: "stats".to_string(),
            scope_ids: scope.clone(),
            id: None,
        })
        .unwrap();
    let kept = svc
        .append_observation(
            obs_input("kept note", scope.clone()),
            AppendObservationOptions {
                capsule_id: Some(capsule.id.clone()),
                ..Default::default()
            },
        )
        .unwrap();
    let mut secret = obs_input("forget this secret", scope.clone());
    secret.kind = ObservationKind::Error;
    let forgotten = svc
        .append_observation(secret, AppendObservationOptions::default())
        .unwrap();
    svc.forget(&forgotten.observation.id).unwrap();
    svc.pin_at(
        CreatePinOptions {
            target_type: PinTargetType::Observation,
            target_id: kept.observation.id.clone(),
            note: None,
            ttl_ms: None,
            scope_ids: Some(scope.clone()),
        },
        1_000,
    )
    .unwrap();

    let stats = svc.stats_at(2_000).unwrap();
    assert_eq!(stats.observations.total, 2);
    assert_eq!(stats.observations.redacted, 1);
    let by_kind: std::collections::HashMap<_, _> =
        stats.observations.by_kind.iter().copied().collect();
    assert_eq!(by_kind[&ObservationKind::Message], 1);
    assert_eq!(by_kind[&ObservationKind::Error], 1);
    assert_eq!(stats.capsules.open, 1);
    assert_eq!(stats.pins.active, 1);
    // Counts only: nothing in the stats carries observation content.
    assert!(!format!("{stats:?}").contains("secret"));
    assert_eq!(stats, svc.stats_at(2_000).unwrap());
}

#[test]
fn append_observation_sanitizes_provenance_and_scope_ids_at_service_boundary() {
    let svc = service();
    let mut input = obs_input(
        "Tool: Bash\n\n$ API_KEY=abcdef123456789 CUSTOM_VAR=supersecretvalue cargo test",
        ScopeIds {
            session_id: Some("session-ok".to_string()),
            repo_id: Some("https://user:pass@example.com/repo?token=abcdef123456789".to_string()),
            agent_id: Some("agent token=abcdef123456789".to_string()),
            ..ScopeIds::default()
        },
    );
    input.provenance = serde_json::json!({
        "toolName": "Bash",
        "command": "API_KEY=abcdef123456789 CUSTOM_VAR=supersecretvalue cargo test",
        "url": "https://user:supersecretpass@example.com/api/v1/items?api_key=abcdef123456789&foo=bar#frag",
        "query": "Bearer abcdefghijklmnopqrstuvwxyz https://admin:pw@example.com/q?secret=1",
        "apiKey": "raw-unstructured-secret-value",
        "nested": {
            "authorization": "raw-header-value",
            "cmd": "ONLY_ASSIGNMENT=supersecretvalue",
            "items": [
                "ghp_ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789",
                "https://example.com/cb?code=oauthcode123"
            ]
        }
    })
    .as_object()
    .cloned();

    let outcome = svc
        .append_observation(input, AppendObservationOptions::default())
        .expect("append");

    assert!(outcome.redaction.count > 0);
    let stored = svc
        .get_observation(&outcome.observation.id)
        .expect("get")
        .expect("present");

    assert!(!stored.content.contains("abcdef123456789"));
    assert!(!stored.content.contains("supersecretvalue"));
    assert_eq!(stored.provenance["command"], serde_json::json!("cargo"));
    assert_eq!(
        stored.provenance["url"],
        serde_json::json!("https://example.com/api/v1/items")
    );
    let query = stored.provenance["query"].as_str().unwrap();
    assert!(!query.contains("abcdefghijklmnopqrstuvwxyz"));
    assert!(!query.contains("admin:pw"));
    assert!(!query.contains("secret=1"));
    assert_eq!(stored.provenance["apiKey"], serde_json::json!("[REDACTED]"));
    assert_eq!(
        stored.provenance["nested"]["authorization"],
        serde_json::json!("[REDACTED]")
    );
    assert!(stored.provenance["nested"].get("cmd").is_none());
    assert_eq!(
        stored.provenance["nested"]["items"][0],
        serde_json::json!("[REDACTED]")
    );
    assert_eq!(
        stored.provenance["nested"]["items"][1],
        serde_json::json!("https://example.com/cb")
    );
    assert_eq!(
        stored.scope_ids.repo_id.as_deref(),
        Some("https://example.com/repo")
    );
    assert_eq!(
        stored.scope_ids.agent_id.as_deref(),
        Some("agent token=[REDACTED]")
    );
}

/// A synthetic GitHub-token-shaped string, built at runtime so the source holds
/// no token literal. The service masks it wholesale to `[REDACTED]`.
fn fake_github_token(fill: char) -> String {
    format!("ghp_{}", fill.to_string().repeat(36))
}

#[test]
fn append_observation_keeps_provenance_values_whose_keys_collide_after_masking() {
    // GH-402: distinct keys that mask to the same text must not overwrite
    // each other. The first keeps the masked key; later ones get a
    // deterministic `~N` suffix that skips names already in the map.
    let svc = service();
    let mut input = obs_input("Tool: Bash\n\n$ ls", session_scope("prov-collide"));
    let mut nested = serde_json::Map::new();
    nested.insert(fake_github_token('C'), serde_json::json!(1));
    nested.insert(fake_github_token('D'), serde_json::json!(2));
    let mut provenance = serde_json::Map::new();
    provenance.insert(fake_github_token('A'), serde_json::json!("first"));
    provenance.insert(fake_github_token('B'), serde_json::json!("second"));
    provenance.insert("[REDACTED]~2".to_string(), serde_json::json!("literal"));
    provenance.insert("nested".to_string(), serde_json::Value::Object(nested));
    input.provenance = Some(provenance);

    let outcome = svc
        .append_observation(input, AppendObservationOptions::default())
        .expect("append");
    let stored = svc
        .get_observation(&outcome.observation.id)
        .expect("get")
        .expect("present");

    let keys: Vec<&str> = stored.provenance.keys().map(String::as_str).collect();
    assert_eq!(
        keys,
        ["[REDACTED]", "[REDACTED]~3", "[REDACTED]~2", "nested"]
    );
    assert_eq!(stored.provenance["[REDACTED]"], serde_json::json!("first"));
    assert_eq!(
        stored.provenance["[REDACTED]~3"],
        serde_json::json!("second")
    );
    assert_eq!(
        stored.provenance["[REDACTED]~2"],
        serde_json::json!("literal")
    );
    assert_eq!(
        stored.provenance["nested"],
        serde_json::json!({ "[REDACTED]": 1, "[REDACTED]~2": 2 })
    );
    let rendered = serde_json::to_string(&stored.provenance).unwrap();
    assert!(!rendered.contains("ghp_"));
    // Redaction evidence still counts every masked key.
    assert_eq!(outcome.redaction.count, 4);
    assert_eq!(outcome.redaction.classes, ["githubToken"]);
}

#[test]
fn append_observation_suffixes_keys_that_collide_without_secrets() {
    // GH-402: keys collide through URL sanitizing too, not only through
    // secret masking. A literal `~2` key placed before the colliders keeps
    // its name, and the suffix skips it.
    let svc = service();
    let mut input = obs_input("Tool: Bash\n\n$ ls", session_scope("prov-collide-url"));
    input.provenance = serde_json::json!({
        "https://example.com/x~2": "literal",
        "https://example.com/x?a=1": "first",
        "https://example.com/x?a=2": "second"
    })
    .as_object()
    .cloned();

    let outcome = svc
        .append_observation(input, AppendObservationOptions::default())
        .expect("append");
    let stored = svc
        .get_observation(&outcome.observation.id)
        .expect("get")
        .expect("present");
    assert_eq!(
        serde_json::Value::Object(stored.provenance.clone()),
        serde_json::json!({
            "https://example.com/x~2": "literal",
            "https://example.com/x": "first",
            "https://example.com/x~3": "second"
        })
    );
}

#[test]
fn append_observation_keeps_every_value_when_many_keys_collide() {
    // GH-402 regression guard: suffix assignment must stay linear in the
    // number of colliding keys. A search restarting at `~2` per key took
    // minutes for tens of thousands of keys; linear work takes well under a
    // second, so the bound below leaves a wide margin on slow machines.
    const KEYS: usize = 20_000;
    let svc = service();
    let mut input = obs_input("Tool: Bash\n\n$ ls", session_scope("prov-collide-many"));
    let mut provenance = serde_json::Map::new();
    for i in 0..KEYS {
        provenance.insert(format!("ghp_{i:036}"), serde_json::json!(i));
    }
    input.provenance = Some(provenance);

    let started = std::time::Instant::now();
    let outcome = svc
        .append_observation(input, AppendObservationOptions::default())
        .expect("append");
    let elapsed = started.elapsed();

    let stored = svc
        .get_observation(&outcome.observation.id)
        .expect("get")
        .expect("present");
    assert_eq!(stored.provenance.len(), KEYS);
    assert_eq!(stored.provenance["[REDACTED]"], serde_json::json!(0));
    assert_eq!(
        stored.provenance[&format!("[REDACTED]~{KEYS}")],
        serde_json::json!(KEYS - 1)
    );
    assert!(
        elapsed < std::time::Duration::from_secs(30),
        "sanitizing {KEYS} colliding keys took {elapsed:?}"
    );
}

#[test]
fn append_observation_omits_assignment_only_command_in_provenance() {
    let svc = service();
    let mut input = obs_input(
        "Tool: Bash\n\n$ EXPORT_SECRET=supersecretvalue",
        session_scope("prov-cmd"),
    );
    input.provenance = serde_json::json!({
        "toolName": "Bash",
        "command": "EXPORT_SECRET=supersecretvalue",
        "hasError": false
    })
    .as_object()
    .cloned();

    let outcome = svc
        .append_observation(input, AppendObservationOptions::default())
        .expect("append");
    let stored = svc
        .get_observation(&outcome.observation.id)
        .expect("get")
        .expect("present");
    assert!(!stored.content.contains("supersecretvalue"));
    assert!(stored.provenance.get("command").is_none());
    assert_eq!(stored.provenance["toolName"], serde_json::json!("Bash"));
}

#[test]
fn failed_close_rolls_back_summary_and_can_retry() {
    let svc = service();
    let capsule = svc
        .open_capsule(OpenCapsuleOptions {
            kind: CapsuleType::Session,
            intent: "rollback".into(),
            scope_ids: session_scope("rollback"),
            id: None,
        })
        .unwrap();
    svc.store().connection().execute_batch("CREATE TRIGGER fail_close BEFORE UPDATE OF status ON capsules BEGIN SELECT RAISE(ABORT, 'injected close failure'); END;").unwrap();
    let options = || CloseCapsuleOptions {
        generate_summary: true,
        summary_content: Some("summary".into()),
        confidence: None,
    };
    assert!(svc.close_capsule_at(&capsule.id, options(), 100).is_err());
    assert!(svc.get_latest_summary(&capsule.id).unwrap().is_none());
    let retained = svc.get_capsule(&capsule.id).unwrap().unwrap();
    assert_eq!(retained.status, CapsuleStatus::Open);
    assert_eq!(retained.closed_at, None);
    svc.store()
        .connection()
        .execute_batch("DROP TRIGGER fail_close")
        .unwrap();
    svc.close_capsule_at(&capsule.id, options(), 200).unwrap();
    assert_eq!(
        svc.get_latest_summary(&capsule.id)
            .unwrap()
            .unwrap()
            .created_at,
        200
    );
}

#[test]
fn failed_attachment_rolls_back_new_observation_but_preserves_dedup() {
    let svc = service();
    let input = || {
        let mut input = obs_input("original", ScopeIds::default());
        input.id = Some("retry-observation".into());
        input
    };
    let missing = || AppendObservationOptions {
        capsule_id: Some("missing".into()),
        ..Default::default()
    };
    assert!(svc.append_observation(input(), missing()).is_err());
    assert!(svc
        .store()
        .get_observation_by_id("retry-observation")
        .unwrap()
        .is_none());
    let first = svc.append_observation(input(), Default::default()).unwrap();
    assert!(!first.deduplicated);
    let mut replay = input();
    replay.content = "replacement".into();
    assert!(svc.append_observation(replay, missing()).is_err());
    assert_eq!(
        svc.store()
            .get_observation_by_id("retry-observation")
            .unwrap()
            .unwrap()
            .content,
        "original"
    );
    let capsule = svc
        .open_capsule(OpenCapsuleOptions {
            kind: CapsuleType::Session,
            intent: "retry".into(),
            scope_ids: session_scope("retry"),
            id: None,
        })
        .unwrap();
    for _ in 0..2 {
        assert!(
            svc.append_observation(
                input(),
                AppendObservationOptions {
                    capsule_id: Some(capsule.id.clone()),
                    ..Default::default()
                }
            )
            .unwrap()
            .deduplicated
        );
    }
    assert_eq!(
        svc.get_capsule(&capsule.id)
            .unwrap()
            .unwrap()
            .observation_ids,
        vec!["retry-observation"]
    );
}

#[test]
fn concurrent_closers_persist_only_the_winning_summary() {
    let path = std::env::temp_dir().join(format!("kindling-close-{}.sqlite", uuid::Uuid::new_v4()));
    let svc = KindlingService::open(&path).unwrap();
    let capsule = svc
        .open_capsule(OpenCapsuleOptions {
            kind: CapsuleType::Session,
            intent: "concurrent close".into(),
            scope_ids: session_scope("concurrent"),
            id: None,
        })
        .unwrap();
    let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
    let writers: Vec<_> = (0..2)
        .map(|i| {
            let path = path.clone();
            let id = capsule.id.clone();
            let barrier = barrier.clone();
            std::thread::spawn(move || {
                let svc = KindlingService::open(&path).unwrap();
                barrier.wait();
                svc.close_capsule_at(
                    &id,
                    CloseCapsuleOptions {
                        generate_summary: true,
                        summary_content: Some(format!("writer {i}")),
                        confidence: None,
                    },
                    100 + i,
                )
                .map(|_| i)
            })
        })
        .collect();
    let winners: Vec<_> = writers
        .into_iter()
        .filter_map(|w| w.join().unwrap().ok())
        .collect();
    assert_eq!(winners.len(), 1);
    let count: i64 = svc
        .store()
        .connection()
        .query_row("SELECT COUNT(*) FROM summaries", [], |r| r.get(0))
        .unwrap();
    assert_eq!(count, 1);
    assert_eq!(
        svc.get_latest_summary(&capsule.id)
            .unwrap()
            .unwrap()
            .content,
        format!("writer {}", winners[0])
    );
    drop(svc);
    std::fs::remove_file(path).unwrap();
}

// ===== abandoned session capsule recovery =====

const HOUR: i64 = 3_600_000;
const NOW: i64 = 1_800_000_000_000;
const DAY: i64 = 24 * HOUR;

/// Open a capsule the way the Claude Code hook does (its session intent), the
/// only kind recovery may close.
fn open_at(svc: &KindlingService, kind: CapsuleType, scope: ScopeIds, opened_at: i64) -> String {
    open_with_intent_at(
        svc,
        kind,
        kindling_types::CLAUDE_CODE_SESSION_INTENT,
        scope,
        opened_at,
    )
}

fn open_with_intent_at(
    svc: &KindlingService,
    kind: CapsuleType,
    intent: &str,
    scope: ScopeIds,
    opened_at: i64,
) -> String {
    svc.open_capsule_at(
        OpenCapsuleOptions {
            kind,
            intent: intent.to_string(),
            scope_ids: scope,
            id: None,
        },
        opened_at,
    )
    .expect("open capsule")
    .id
}

fn observe_at(svc: &KindlingService, scope: ScopeIds, ts: i64, capsule_id: Option<&str>) {
    let mut input = obs_input("did some work", scope);
    input.ts = Some(ts);
    svc.append_observation_at(
        input,
        AppendObservationOptions {
            capsule_id: capsule_id.map(str::to_string),
            validate: true,
        },
        ts,
    )
    .expect("append observation");
}

fn status_of(svc: &KindlingService, capsule_id: &str) -> CapsuleStatus {
    svc.get_capsule(capsule_id)
        .expect("get capsule")
        .expect("capsule exists")
        .status
}

#[test]
fn recovery_closes_session_capsule_idle_past_threshold_with_note() {
    let svc = service();
    let scope = ScopeIds {
        session_id: Some("s-old".to_string()),
        repo_id: Some("repo-1".to_string()),
        ..Default::default()
    };
    let id = open_at(&svc, CapsuleType::Session, scope.clone(), NOW - 30 * HOUR);
    observe_at(&svc, scope.clone(), NOW - 25 * HOUR, None);

    let closed = svc
        .recover_abandoned_capsules_at(NOW, DAY, 500)
        .expect("recover");
    assert_eq!(closed, vec![id.clone()]);

    let capsule = svc.get_capsule(&id).unwrap().unwrap();
    assert_eq!(capsule.status, CapsuleStatus::Closed);
    assert_eq!(capsule.closed_at, Some(NOW));
    assert!(
        svc.get_latest_summary(&id).unwrap().is_none(),
        "a recovery close writes no summary"
    );

    // The recovery note is the capsule's attached observation.
    assert_eq!(capsule.observation_ids.len(), 1);
    let note = svc
        .get_observation(&capsule.observation_ids[0])
        .unwrap()
        .unwrap();
    assert_eq!(note.kind, ObservationKind::Message);
    assert_eq!(note.ts, NOW);
    assert_eq!(note.scope_ids, scope);
    assert_eq!(
        note.provenance.get("sourceEvent"),
        Some(&serde_json::json!("recovery-close"))
    );
    assert_eq!(
        note.provenance.get("evidence"),
        Some(&serde_json::json!("inferred"))
    );
    assert_eq!(
        note.provenance.get("lastActivityAt"),
        Some(&serde_json::json!(NOW - 25 * HOUR))
    );
    assert_eq!(
        note.provenance.get("idleThresholdHours"),
        Some(&serde_json::json!(24))
    );
    assert!(
        note.content.contains("closed by kindling recovery"),
        "note explains the close: {}",
        note.content
    );
    assert_eq!(
        kindling_service::RECOVERY_CLOSE_SOURCE_EVENT,
        "recovery-close"
    );
}

#[test]
fn recovery_keeps_capsule_with_recent_session_activity() {
    let svc = service();
    let scope = session_scope("s-active");
    let id = open_at(&svc, CapsuleType::Session, scope.clone(), NOW - 30 * HOUR);
    observe_at(&svc, scope, NOW - 23 * HOUR, None);

    let closed = svc
        .recover_abandoned_capsules_at(NOW, DAY, 500)
        .expect("recover");
    assert!(closed.is_empty());
    assert_eq!(status_of(&svc, &id), CapsuleStatus::Open);
}

#[test]
fn recovery_uses_opened_at_when_capsule_has_no_observations() {
    let svc = service();
    let stale = open_at(
        &svc,
        CapsuleType::Session,
        session_scope("s-stale"),
        NOW - 25 * HOUR,
    );
    let fresh = open_at(
        &svc,
        CapsuleType::Session,
        session_scope("s-fresh"),
        NOW - 2 * HOUR,
    );

    let closed = svc
        .recover_abandoned_capsules_at(NOW, DAY, 500)
        .expect("recover");
    assert_eq!(closed, vec![stale.clone()]);
    assert_eq!(status_of(&svc, &stale), CapsuleStatus::Closed);
    assert_eq!(status_of(&svc, &fresh), CapsuleStatus::Open);
}

#[test]
fn recovery_uses_attached_observations_when_capsule_has_no_session() {
    let svc = service();
    let repo_scope = |repo: &str| ScopeIds {
        repo_id: Some(repo.to_string()),
        ..Default::default()
    };
    let recent = open_at(
        &svc,
        CapsuleType::Session,
        repo_scope("r1"),
        NOW - 30 * HOUR,
    );
    observe_at(&svc, repo_scope("r1"), NOW - 2 * HOUR, Some(&recent));
    let idle = open_at(
        &svc,
        CapsuleType::Session,
        repo_scope("r2"),
        NOW - 30 * HOUR,
    );
    observe_at(&svc, repo_scope("r2"), NOW - 25 * HOUR, Some(&idle));

    let closed = svc
        .recover_abandoned_capsules_at(NOW, DAY, 500)
        .expect("recover");
    assert_eq!(closed, vec![idle.clone()]);
    assert_eq!(status_of(&svc, &recent), CapsuleStatus::Open);
    assert_eq!(status_of(&svc, &idle), CapsuleStatus::Closed);
}

#[test]
fn recovery_never_closes_a_live_session_alongside_an_idle_one() {
    let svc = service();
    let idle = open_at(
        &svc,
        CapsuleType::Session,
        session_scope("s-idle"),
        NOW - 26 * HOUR,
    );
    observe_at(&svc, session_scope("s-idle"), NOW - 25 * HOUR, None);
    // A session that started long ago but is still active a minute ago.
    let live = open_at(
        &svc,
        CapsuleType::Session,
        session_scope("s-live"),
        NOW - 48 * HOUR,
    );
    observe_at(&svc, session_scope("s-live"), NOW - 60_000, None);

    let closed = svc
        .recover_abandoned_capsules_at(NOW, DAY, 500)
        .expect("recover");
    assert_eq!(closed, vec![idle.clone()]);
    assert_eq!(status_of(&svc, &live), CapsuleStatus::Open);
}

#[test]
fn recovery_skips_non_session_and_closed_capsules_but_closes_legacy_ids() {
    let svc = service();
    let node = open_at(
        &svc,
        CapsuleType::PocketflowNode,
        session_scope("s-node"),
        NOW - 48 * HOUR,
    );
    let done = open_at(
        &svc,
        CapsuleType::Session,
        session_scope("s-done"),
        NOW - 48 * HOUR,
    );
    svc.close_capsule_at(&done, CloseCapsuleOptions::default(), NOW - 47 * HOUR)
        .expect("close");
    let legacy = open_at(
        &svc,
        CapsuleType::Session,
        session_scope("session-1700000000000"),
        NOW - 48 * HOUR,
    );

    let closed = svc
        .recover_abandoned_capsules_at(NOW, DAY, 500)
        .expect("recover");
    assert_eq!(closed, vec![legacy.clone()]);
    assert_eq!(status_of(&svc, &node), CapsuleStatus::Open);
    let done_capsule = svc.get_capsule(&done).unwrap().unwrap();
    assert_eq!(done_capsule.closed_at, Some(NOW - 47 * HOUR));
    assert!(done_capsule.observation_ids.is_empty());
    assert_eq!(status_of(&svc, &legacy), CapsuleStatus::Closed);
}

#[test]
fn recovery_never_closes_capsules_opened_by_editors_sdks_or_the_cli() {
    let svc = service();
    // Each of these is idle for 30 days. Only the hook's intent is eligible.
    let others: Vec<String> = [
        "VS Code editor session",
        "OpenCode session",
        "fix the parser",
    ]
    .iter()
    .enumerate()
    .map(|(i, intent)| {
        open_with_intent_at(
            &svc,
            CapsuleType::Session,
            intent,
            session_scope(&format!("s-other-{i}")),
            NOW - 30 * DAY,
        )
    })
    .collect();
    // Near misses of the hook intent are not the hook intent.
    let near = open_with_intent_at(
        &svc,
        CapsuleType::Session,
        "claude code session",
        session_scope("s-near"),
        NOW - 30 * DAY,
    );
    let hook = open_at(
        &svc,
        CapsuleType::Session,
        session_scope("s-hook"),
        NOW - 30 * DAY,
    );

    let closed = svc
        .recover_abandoned_capsules_at(NOW, DAY, 500)
        .expect("recover");
    assert_eq!(closed, vec![hook]);
    for id in others.iter().chain(std::iter::once(&near)) {
        assert_eq!(status_of(&svc, id), CapsuleStatus::Open, "capsule {id}");
    }
    assert!(svc
        .abandoned_session_capsules_at(NOW, DAY, 500)
        .expect("list")
        .is_empty());
    for id in &others {
        assert!(!svc
            .recover_abandoned_capsule_at(id, NOW, DAY)
            .expect("recover one"));
    }
}

#[test]
fn recovery_pass_is_capped_oldest_first_and_converges() {
    let svc = service();
    let oldest = open_at(
        &svc,
        CapsuleType::Session,
        session_scope("a"),
        NOW - 50 * HOUR,
    );
    let middle = open_at(
        &svc,
        CapsuleType::Session,
        session_scope("b"),
        NOW - 40 * HOUR,
    );
    let newest = open_at(
        &svc,
        CapsuleType::Session,
        session_scope("c"),
        NOW - 30 * HOUR,
    );

    let first = svc
        .recover_abandoned_capsules_at(NOW, DAY, 2)
        .expect("pass 1");
    assert_eq!(first, vec![oldest, middle]);
    assert_eq!(status_of(&svc, &newest), CapsuleStatus::Open);

    let second = svc
        .recover_abandoned_capsules_at(NOW, DAY, 2)
        .expect("pass 2");
    assert_eq!(second, vec![newest]);
}

#[test]
fn recovery_pass_with_nothing_to_do_writes_nothing() {
    let svc = service();
    open_at(
        &svc,
        CapsuleType::Session,
        session_scope("s1"),
        NOW - 30 * HOUR,
    );
    svc.recover_abandoned_capsules_at(NOW, DAY, 500)
        .expect("first pass");
    let before = svc.stats_at(NOW).expect("stats");
    let changes_before = svc.store().connection().total_changes();

    let again = svc
        .recover_abandoned_capsules_at(NOW + 1, DAY, 500)
        .expect("second pass");
    assert!(again.is_empty());
    assert_eq!(svc.stats_at(NOW).expect("stats"), before);
    assert_eq!(
        svc.store().connection().total_changes(),
        changes_before,
        "an idle pass must not write"
    );
}

/// Idle means idle for *more than* the threshold: activity exactly `idle_ms`
/// ago keeps a capsule open, and one millisecond earlier closes it. Pins the
/// listing query's boundary.
#[test]
fn recovery_threshold_boundary_is_exclusive() {
    let svc = service();
    let at_limit_scope = session_scope("s-at-limit");
    let past_limit_scope = session_scope("s-past-limit");
    let at_limit = open_at(
        &svc,
        CapsuleType::Session,
        at_limit_scope.clone(),
        NOW - 30 * HOUR,
    );
    let past_limit = open_at(
        &svc,
        CapsuleType::Session,
        past_limit_scope.clone(),
        NOW - 30 * HOUR,
    );
    observe_at(&svc, at_limit_scope, NOW - DAY, None);
    observe_at(&svc, past_limit_scope, NOW - DAY - 1, None);

    let listed = svc
        .abandoned_session_capsules_at(NOW, DAY, 500)
        .expect("list");
    assert_eq!(listed, vec![past_limit.clone()]);

    let closed = svc
        .recover_abandoned_capsules_at(NOW, DAY, 500)
        .expect("recover");
    assert_eq!(closed, vec![past_limit.clone()]);
    assert_eq!(status_of(&svc, &at_limit), CapsuleStatus::Open);
    assert_eq!(status_of(&svc, &past_limit), CapsuleStatus::Closed);
}

/// The per-capsule re-check uses the same exclusive boundary as the listing,
/// so a capsule whose last activity is exactly `idle_ms` ago is not closed
/// even when it is passed in directly.
#[test]
fn recover_one_capsule_keeps_activity_exactly_at_the_threshold() {
    let svc = service();
    let at_limit_scope = session_scope("s-at-limit");
    let past_limit_scope = session_scope("s-past-limit");
    let at_limit = open_at(
        &svc,
        CapsuleType::Session,
        at_limit_scope.clone(),
        NOW - 30 * HOUR,
    );
    let past_limit = open_at(
        &svc,
        CapsuleType::Session,
        past_limit_scope.clone(),
        NOW - 30 * HOUR,
    );
    observe_at(&svc, at_limit_scope, NOW - DAY, None);
    observe_at(&svc, past_limit_scope, NOW - DAY - 1, None);

    assert!(!svc
        .recover_abandoned_capsule_at(&at_limit, NOW, DAY)
        .expect("recover at limit"));
    assert_eq!(status_of(&svc, &at_limit), CapsuleStatus::Open);
    assert!(svc
        .recover_abandoned_capsule_at(&past_limit, NOW, DAY)
        .expect("recover past limit"));
    assert_eq!(status_of(&svc, &past_limit), CapsuleStatus::Closed);
}

#[test]
fn recover_one_capsule_rechecks_activity_since_it_was_listed() {
    let svc = service();
    let scope = session_scope("s-race");
    let id = open_at(&svc, CapsuleType::Session, scope.clone(), NOW - 30 * HOUR);
    let listed = svc
        .abandoned_session_capsules_at(NOW, DAY, 500)
        .expect("list");
    assert_eq!(listed, vec![id.clone()]);

    // A hook writes to the session between the listing and the close.
    observe_at(&svc, scope, NOW - 1_000, None);
    assert!(!svc
        .recover_abandoned_capsule_at(&id, NOW, DAY)
        .expect("recover one"));
    assert_eq!(status_of(&svc, &id), CapsuleStatus::Open);
    // Already-closed or unknown capsules are a no-op, not an error.
    assert!(!svc
        .recover_abandoned_capsule_at("no-such-capsule", NOW, DAY)
        .expect("unknown id"));
}

#[test]
fn session_start_context_skips_recovery_notes() {
    let svc = service();
    let scope = session_scope("s-ctx");
    let id = open_at(&svc, CapsuleType::Session, scope.clone(), NOW - 30 * HOUR);
    observe_at(&svc, scope.clone(), NOW - 27 * HOUR, None);
    observe_at(&svc, scope.clone(), NOW - 26 * HOUR, None);
    observe_at(&svc, scope.clone(), NOW - 25 * HOUR, None);
    svc.recover_abandoned_capsules_at(NOW, DAY, 500)
        .expect("recover");
    assert_eq!(status_of(&svc, &id), CapsuleStatus::Closed);

    // The note is the newest observation in scope, yet recent activity skips
    // it and still fills `max_results` from real observations.
    let context = svc
        .session_start_context_at(&scope, 2, NOW)
        .expect("context");
    assert_eq!(context.recent.len(), 2);
    assert!(context
        .recent
        .iter()
        .all(|o| o.provenance.get("sourceEvent") != Some(&serde_json::json!("recovery-close"))));
    assert_eq!(context.recent[0].ts, NOW - 25 * HOUR);
    assert_eq!(context.recent[1].ts, NOW - 26 * HOUR);
}

// ===== forget redacts summaries (GH-365, SUMM-001) =====

fn retrieve_opts(query: &str, scope: ScopeIds, include_redacted: bool) -> RetrieveOptions {
    RetrieveOptions {
        query: query.to_string(),
        scope_ids: scope,
        token_budget: None,
        max_candidates: None,
        include_redacted: Some(include_redacted),
        query_mode: None,
        exclude_session_ids: Vec::new(),
    }
}

/// Open a capsule in `scope`, append one observation per entry of
/// `contents`, and close it at `closed_at` with `summary`. Returns the
/// capsule id and the observation ids.
fn summarized_capsule(
    svc: &KindlingService,
    scope: &ScopeIds,
    contents: &[&str],
    summary: &str,
    closed_at: i64,
) -> (String, Vec<String>) {
    let capsule = svc
        .open_capsule(OpenCapsuleOptions {
            kind: CapsuleType::PocketflowNode,
            intent: summary.to_string(),
            scope_ids: scope.clone(),
            id: None,
        })
        .expect("open");
    let ids = contents
        .iter()
        .map(|content| {
            svc.append_observation(
                obs_input(content, scope.clone()),
                AppendObservationOptions {
                    capsule_id: Some(capsule.id.clone()),
                    ..Default::default()
                },
            )
            .expect("append")
            .observation
            .id
        })
        .collect();
    svc.close_capsule_at(
        &capsule.id,
        CloseCapsuleOptions {
            generate_summary: true,
            summary_content: Some(summary.to_string()),
            confidence: Some(0.9),
        },
        closed_at,
    )
    .expect("close");
    (capsule.id, ids)
}

#[test]
fn forget_redacts_the_summary_of_every_capsule_holding_the_observation() {
    let svc = service();
    let scope = repo_scope("/r");
    let (old_cap, _) = summarized_capsule(&svc, &scope, &["harmless"], "older zebra summary", 1000);
    let (new_cap, ids) = summarized_capsule(
        &svc,
        &scope,
        &["token hunter2 leaked", "other"],
        "newer summary restating hunter2",
        2000,
    );

    svc.forget(&ids[0]).expect("forget");

    // Raw accessors return the summary with its content overwritten.
    let raw = svc
        .get_latest_summary(&new_cap)
        .expect("get")
        .expect("present");
    assert_eq!(raw.content, "[redacted]");
    let by_id = svc.get_summary(&raw.id).expect("get").expect("present");
    assert_eq!(by_id.content, "[redacted]");
    // The other capsule's summary is untouched.
    let kept = svc
        .get_latest_summary(&old_cap)
        .expect("get")
        .expect("present");
    assert_eq!(kept.content, "older zebra summary");

    // The current-summary tier falls back to the next eligible summary.
    for include_redacted in [false, true] {
        let result = svc
            .retrieve_at(
                retrieve_opts("hunter2", scope.clone(), include_redacted),
                3000,
            )
            .expect("retrieve");
        assert_eq!(
            result.current_summary.as_ref().map(|s| s.id.as_str()),
            Some(kept.id.as_str()),
            "include_redacted={include_redacted}"
        );
        // No summary candidate is the redacted one, even with includeRedacted,
        // and its placeholder is not searchable.
        for query in ["hunter2", "redacted", "restating"] {
            let result = svc
                .retrieve_at(retrieve_opts(query, scope.clone(), include_redacted), 3000)
                .expect("retrieve");
            assert!(
                !result.candidates.iter().any(|c| matches!(
                    &c.entity,
                    RetrievedEntity::Summary(s) if s.id == raw.id
                )),
                "query {query:?} include_redacted={include_redacted}"
            );
        }
    }

    // Pre-compact and resume use the next eligible summary too.
    let latest = svc.latest_summary(&scope).expect("latest").expect("some");
    assert_eq!(latest.id, kept.id);
    let ctx = svc.pre_compact_context_at(&scope, 3000).expect("ctx");
    assert_eq!(ctx.latest_summary.map(|s| s.id), Some(kept.id));
}

#[test]
fn forget_then_close_redacts_the_new_summary() {
    let svc = service();
    let scope = repo_scope("/r");
    let capsule = svc
        .open_capsule(OpenCapsuleOptions {
            kind: CapsuleType::PocketflowNode,
            intent: "c".to_string(),
            scope_ids: scope.clone(),
            id: None,
        })
        .expect("open");
    let obs = svc
        .append_observation(
            obs_input("password swordfish", scope.clone()),
            AppendObservationOptions {
                capsule_id: Some(capsule.id.clone()),
                ..Default::default()
            },
        )
        .expect("append")
        .observation;
    svc.forget(&obs.id).expect("forget");
    svc.close_capsule_at(
        &capsule.id,
        CloseCapsuleOptions {
            generate_summary: true,
            summary_content: Some("we used swordfish".to_string()),
            confidence: Some(0.9),
        },
        1000,
    )
    .expect("close");

    let summary = svc
        .get_latest_summary(&capsule.id)
        .expect("get")
        .expect("present");
    assert_eq!(summary.content, "[redacted]");
    let result = svc
        .retrieve_at(retrieve_opts("swordfish", scope.clone(), true), 2000)
        .expect("retrieve");
    assert!(result.current_summary.is_none());
    assert!(result.candidates.is_empty(), "{:?}", result.candidates);
    assert!(svc.latest_summary(&scope).expect("latest").is_none());
}

#[test]
fn pinned_redacted_summary_is_neither_injected_nor_retrieved() {
    let svc = service();
    let scope = repo_scope("/r");
    let (_, _) = summarized_capsule(&svc, &scope, &["fine"], "older summary", 1000);
    let (cap, ids) = summarized_capsule(&svc, &scope, &["secret"], "secret summary", 2000);
    let summary = svc.get_latest_summary(&cap).expect("get").expect("present");
    svc.pin_at(
        CreatePinOptions {
            target_type: PinTargetType::Summary,
            target_id: summary.id.clone(),
            note: Some("keep".to_string()),
            ttl_ms: None,
            scope_ids: Some(scope.clone()),
        },
        2000,
    )
    .expect("pin");
    svc.forget(&ids[0]).expect("forget");

    for include_redacted in [false, true] {
        let result = svc
            .retrieve_at(
                retrieve_opts("summary", scope.clone(), include_redacted),
                3000,
            )
            .expect("retrieve");
        assert!(
            result.pins.is_empty(),
            "include_redacted={include_redacted}"
        );
        // The newest summary is pinned and redacted, so the current-summary
        // tier stays empty, as for any pinned current summary (#351).
        assert!(
            result.current_summary.is_none(),
            "include_redacted={include_redacted}: {:?}",
            result.current_summary
        );
    }
    let ctx = svc.pre_compact_context_at(&scope, 3000).expect("ctx");
    assert!(ctx.pins.is_empty(), "{:?}", ctx.pins);
    let ctx = svc.session_start_context_at(&scope, 10, 3000).expect("ctx");
    assert!(ctx.pins.is_empty(), "{:?}", ctx.pins);

    // Once a newer summary exists, the tier shows it again.
    summarized_capsule(&svc, &scope, &["later"], "newest summary", 4000);
    let result = svc
        .retrieve_at(retrieve_opts("summary", scope.clone(), false), 5000)
        .expect("retrieve");
    assert!(result.pins.is_empty());
    assert_eq!(
        result.current_summary.map(|s| s.content),
        Some("newest summary".to_string())
    );
}

#[test]
fn export_and_import_treat_redacted_summaries_like_redacted_observations() {
    use kindling_service::{ExportBundleOptions, ImportOptions};

    let svc = service();
    let scope = repo_scope("/r");
    let (_, _) = summarized_capsule(&svc, &scope, &["fine"], "kept summary", 1000);
    let (cap, ids) = summarized_capsule(&svc, &scope, &["secret"], "secret summary", 2000);
    svc.forget(&ids[0]).expect("forget");

    // Left out by default, like redacted observations ...
    let bundle = svc
        .export(ExportBundleOptions {
            exported_at: 3000,
            ..Default::default()
        })
        .expect("export");
    let contents: Vec<_> = bundle
        .dataset
        .summaries
        .iter()
        .map(|s| s.content.as_str())
        .collect();
    assert_eq!(contents, ["kept summary"]);
    assert!(bundle.dataset.observations.iter().all(|o| !o.redacted));

    // ... and exported with their placeholder when redacted rows are asked for.
    let mut bundle = svc
        .export(ExportBundleOptions {
            include_redacted: true,
            exported_at: 3000,
            ..Default::default()
        })
        .expect("export");
    let redacted = bundle
        .dataset
        .summaries
        .iter()
        .find(|s| s.capsule_id == cap)
        .expect("redacted summary exported");
    assert_eq!(redacted.content, "[redacted]");

    // Imported into a fresh store, the summary of the capsule holding the
    // redacted observation is redacted again, so retrieval skips it. Restore
    // the original text first, as a bundle from an older exporter carries it.
    for summary in &mut bundle.dataset.summaries {
        if summary.capsule_id == cap {
            summary.content = "secret summary".to_string();
        }
    }
    let target = service();
    let result = target
        .import_at(&bundle, ImportOptions::default(), 3000)
        .expect("import");
    assert!(result.errors.is_empty(), "{:?}", result.errors);
    let imported = target
        .get_latest_summary(&cap)
        .expect("get")
        .expect("imported");
    assert_eq!(imported.content, "[redacted]");
    let result = target
        .retrieve_at(retrieve_opts("summary", scope.clone(), true), 4000)
        .expect("retrieve");
    assert_eq!(
        result.current_summary.map(|s| s.content),
        Some("kept summary".to_string())
    );
    assert!(!result
        .candidates
        .iter()
        .any(|c| matches!(&c.entity, RetrievedEntity::Summary(s) if s.capsule_id == cap)));
}
