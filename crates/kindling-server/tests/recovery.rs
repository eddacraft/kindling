//! The daemon closes abandoned Claude Code hook session capsules in the
//! background after it first opens a project, without delaying requests.
//!
//! Unix-only: the shared `support` daemon harness talks HTTP over a Unix
//! domain socket.

#![cfg(unix)]

mod support;

use hyper::StatusCode;
use kindling_service::{AppendObservationOptions, KindlingService, OpenCapsuleOptions};
use kindling_types::{CapsuleStatus, CapsuleType, ObservationInput, ObservationKind, ScopeIds};
use serde_json::json;
use std::time::{Duration, Instant};
use support::TestDaemon;

const PROJECT: &str = "/tmp/kindling-test/recovery";
const HOUR_MS: i64 = 3_600_000;
/// Outer bound so a stuck HTTP exchange fails the test instead of hanging the
/// suite. Recovery assertions still check elapsed after a completed request;
/// this deadline covers a request that never returns.
const REQUEST_GUARD: Duration = Duration::from_secs(5);
/// Per-request budget for a hook (the hook's capsule lookup gives up after
/// 500 ms).
const HOOK_BUDGET: Duration = Duration::from_millis(500);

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

/// Send one request, failing the test if it has not returned by `bound`.
async fn send_within(
    client: &mut support::Client,
    method: &str,
    path: &str,
    project: Option<&str>,
    body: Option<serde_json::Value>,
    bound: Duration,
) -> support::TestResponse {
    tokio::time::timeout(bound, client.send(method, path, project, body))
        .await
        .unwrap_or_else(|_| panic!("{method} {path} hung past {bound:?}"))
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

    // Any data request opens the project, which starts the first pass in the
    // background. The abandoned capsule is the newest candidate, so once it is
    // closed every older one (the 30-day non-hook capsules, were they
    // eligible) has been considered too.
    let mut c = daemon.connect().await;
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        assert!(
            !remaining.is_zero(),
            "the abandoned capsule was never closed"
        );
        let resp = send_within(
            &mut c,
            "GET",
            "/v1/capsules/open?sessionId=s-crashed",
            Some(PROJECT),
            None,
            remaining,
        )
        .await;
        assert_eq!(resp.status, StatusCode::OK);
        if resp.json().is_null() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let resp = send_within(
        &mut c,
        "GET",
        "/v1/capsules/open?sessionId=s-live",
        Some(PROJECT),
        None,
        REQUEST_GUARD,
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
    let resp = send_within(
        &mut c,
        "POST",
        "/v1/context/session-start",
        Some(PROJECT),
        Some(json!({ "maxResults": 10, "scopeIds": { "repoId": PROJECT } })),
        REQUEST_GUARD,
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

/// A backlog of 500 abandoned capsules does not delay the request that opens
/// the project, or captures made while the sweep runs; the sweep still
/// closes all of them, each once.
///
/// This is an end-to-end smoke test with a wall-clock budget. It cannot tell
/// a background pass from a synchronous one (500 closes can finish inside
/// the budget either way). The deterministic guards are the gated tests in
/// `src/lib.rs`, which hold a pass mid-sweep with a test hook.
#[tokio::test]
async fn a_large_backlog_is_swept_without_delaying_requests() {
    let daemon = TestDaemon::start().await;
    let db_path = kindling_store::project_db_path(&daemon.kindling_home, PROJECT);
    let seeded: Vec<String> = {
        let svc = KindlingService::open(&db_path).unwrap();
        (0..500)
            .map(|i| seed(&svc, session(&format!("s-backlog-{i}")), 30, 25))
            .collect()
    };
    let open_count = |svc: &KindlingService| -> i64 {
        svc.store()
            .connection()
            .query_row(
                "SELECT count(*) FROM capsules WHERE status = 'open'",
                [],
                |row| row.get(0),
            )
            .unwrap()
    };

    let mut c = daemon.connect().await;
    let append = |i: usize| {
        json!({
            "kind": "command",
            "content": format!("capture {i} during the sweep"),
            "scopeIds": { "sessionId": "s-live", "repoId": PROJECT },
        })
    };
    let started = Instant::now();
    let resp = send_within(
        &mut c,
        "POST",
        "/v1/observations",
        Some(PROJECT),
        Some(append(0)),
        HOOK_BUDGET,
    )
    .await;
    let first = started.elapsed();
    assert_eq!(resp.status, StatusCode::CREATED);
    assert!(first < HOOK_BUDGET, "first request took {first:?}");

    // Captures keep landing within budget while the sweep runs.
    let svc = KindlingService::open(&db_path).unwrap();
    let mut during_sweep = 0;
    let deadline = Instant::now() + Duration::from_secs(60);
    for i in 1.. {
        let open = open_count(&svc);
        if open == 0 {
            break;
        }
        assert!(Instant::now() < deadline, "{open} capsules still open");
        let started = Instant::now();
        let resp = send_within(
            &mut c,
            "POST",
            "/v1/observations",
            Some(PROJECT),
            Some(append(i)),
            HOOK_BUDGET,
        )
        .await;
        let took = started.elapsed();
        assert_eq!(resp.status, StatusCode::CREATED);
        assert!(took < HOOK_BUDGET, "append {i} took {took:?}");
        during_sweep += 1;
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    eprintln!("first request {first:?}; {during_sweep} appends during the sweep");

    let notes: i64 = svc
        .store()
        .connection()
        .query_row(
            "SELECT count(*) FROM observations
             WHERE json_extract(provenance, '$.sourceEvent') = 'recovery-close'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(notes, 500, "one recovery note per capsule");

    // The count above proves there is one recovery note per capsule; it does
    // not prove each note was attached to the capsule it was written for. Join
    // the notes back to their capsules and require an exact 1:1 match against
    // the seeded capsule ids.
    let note_capsules: Vec<String> = {
        let mut stmt = svc
            .store()
            .connection()
            .prepare(
                "SELECT co.capsule_id
                 FROM capsule_observations co
                 JOIN observations o ON o.id = co.observation_id
                 WHERE json_extract(o.provenance, '$.sourceEvent') = 'recovery-close'",
            )
            .unwrap();
        let rows = stmt.query_map([], |row| row.get::<_, String>(0)).unwrap();
        rows.collect::<Result<Vec<_>, _>>().unwrap()
    };
    let mut note_capsules = note_capsules;
    note_capsules.sort_unstable();
    let mut expected = seeded;
    expected.sort_unstable();
    assert_eq!(
        note_capsules, expected,
        "every recovery note attaches to exactly its own seeded capsule"
    );
}
