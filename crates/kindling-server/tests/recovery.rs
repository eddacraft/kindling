//! The daemon closes abandoned session capsules when it first opens a project.

mod support;

use hyper::StatusCode;
use kindling_service::{AppendObservationOptions, KindlingService, OpenCapsuleOptions};
use kindling_types::{CapsuleStatus, CapsuleType, ObservationInput, ObservationKind, ScopeIds};
use serde_json::json;
use support::TestDaemon;

const PROJECT: &str = "/tmp/kindling-test/recovery";
const HOUR_MS: i64 = 3_600_000;

fn wall_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64
}

fn session(id: &str) -> ScopeIds {
    ScopeIds {
        session_id: Some(id.to_string()),
        repo_id: Some(PROJECT.to_string()),
        ..Default::default()
    }
}

/// Open a hook session capsule at `opened_ago` and log one observation at
/// `last_seen_ago` (both in hours before now), directly in the project DB.
fn seed(svc: &KindlingService, scope: ScopeIds, opened_ago: i64, last_seen_ago: i64) -> String {
    seed_with_intent(
        svc,
        kindling_types::CLAUDE_CODE_SESSION_INTENT,
        scope,
        opened_ago,
        last_seen_ago,
    )
}

/// As [`seed`], with the capsule opened under `intent`.
fn seed_with_intent(
    svc: &KindlingService,
    intent: &str,
    scope: ScopeIds,
    opened_ago: i64,
    last_seen_ago: i64,
) -> String {
    let now = wall_now();
    let capsule = svc
        .open_capsule_at(
            OpenCapsuleOptions {
                kind: CapsuleType::Session,
                intent: intent.to_string(),
                scope_ids: scope.clone(),
                id: None,
            },
            now - opened_ago * HOUR_MS,
        )
        .unwrap();
    let ts = now - last_seen_ago * HOUR_MS;
    svc.append_observation_at(
        ObservationInput {
            id: None,
            kind: ObservationKind::Command,
            content: format!("work in {}", capsule.id),
            provenance: None,
            ts: Some(ts),
            scope_ids: scope,
            redacted: None,
        },
        AppendObservationOptions::default(),
        ts,
    )
    .unwrap();
    capsule.id
}

#[tokio::test]
async fn first_request_closes_abandoned_capsules_and_spares_live_ones() {
    let daemon = TestDaemon::start().await;
    let db_path = kindling_store::project_db_path(&daemon.kindling_home, PROJECT);
    let (abandoned, live, not_hook) = {
        let svc = KindlingService::open(&db_path).unwrap();
        (
            seed(&svc, session("s-crashed"), 30, 25),
            seed(&svc, session("s-live"), 30, 0),
            // Editor, SDK and CLI capsules idle for 30 days are never closed.
            [
                ("VS Code editor session", "s-vscode"),
                ("OpenCode session", "s-opencode"),
                ("refactor the parser", "s-cli"),
            ]
            .map(|(intent, sid)| seed_with_intent(&svc, intent, session(sid), 720, 720)),
        )
    };

    // Any data request opens the project, which runs the first pass.
    let mut c = daemon.connect().await;
    let resp = c
        .send(
            "GET",
            "/v1/capsules/open?sessionId=s-crashed",
            Some(PROJECT),
            None,
        )
        .await;
    assert_eq!(resp.status, StatusCode::OK);
    assert!(
        resp.json().is_null(),
        "the abandoned capsule is closed before the request runs"
    );
    let resp = c
        .send(
            "GET",
            "/v1/capsules/open?sessionId=s-live",
            Some(PROJECT),
            None,
        )
        .await;
    assert_eq!(resp.json()["id"], json!(live));

    // In the database: closed, with the recovery note attached.
    let svc = KindlingService::open(&db_path).unwrap();
    let capsule = svc.get_capsule(&abandoned).unwrap().unwrap();
    assert_eq!(capsule.status, CapsuleStatus::Closed);
    let note_id = capsule.observation_ids.last().expect("recovery note");
    let note = svc.get_observation(note_id).unwrap().unwrap();
    assert_eq!(note.provenance["sourceEvent"], json!("recovery-close"));
    assert_eq!(note.provenance["evidence"], json!("inferred"));
    assert_eq!(note.provenance["idleThresholdHours"], json!(24));
    assert_eq!(
        svc.get_capsule(&live).unwrap().unwrap().status,
        CapsuleStatus::Open
    );
    for id in &not_hook {
        let capsule = svc.get_capsule(id).unwrap().unwrap();
        assert_eq!(capsule.status, CapsuleStatus::Open, "{}", capsule.intent);
    }

    // SessionStart recent activity leaves the recovery note out.
    let resp = c
        .send(
            "POST",
            "/v1/context/session-start",
            Some(PROJECT),
            Some(json!({ "maxResults": 10, "scopeIds": { "repoId": PROJECT } })),
        )
        .await;
    assert_eq!(resp.status, StatusCode::OK);
    let context = resp.json()["additionalContext"]
        .as_str()
        .expect("recent activity")
        .to_string();
    assert!(
        context.contains(&format!("work in {abandoned}")),
        "{context}"
    );
    assert!(context.contains(&format!("work in {live}")), "{context}");
    assert!(!context.contains("kindling recovery"), "{context}");
}
