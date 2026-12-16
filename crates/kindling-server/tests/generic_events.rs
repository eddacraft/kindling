//! Wire-level tests for the daemon's keyed event routes.

use axum::body::{to_bytes, Body};
use axum::http::{Request, StatusCode};
use axum::Router;
use kindling_server::{build_router, AppState, PROJECT_HEADER};
use serde_json::{json, Value};
use tower::ServiceExt;

const PROJECT_A: &str = "/test/kindling/keyed-a";
const PROJECT_B: &str = "/test/kindling/keyed-b";
const APPEND: &str = "/v1/generic-events";
const LOOKUP: &str = "/v1/generic-events/lookup";
const FORGET: &str = "/v1/generic-events/forget";

fn envelope() -> Value {
    json!({
        "envelopeVersion": 1,
        "schemaName": "example.audit",
        "schemaVersion": 1,
        "key": "event-1",
        "scopeIds": { "sessionId": "session-1" },
        "payload": "eyJrIjoidiJ9"
    })
}

async fn post(
    router: &Router,
    route: &str,
    project: Option<&str>,
    body: Value,
) -> (StatusCode, Value) {
    let mut builder = Request::post(route).header("content-type", "application/json");
    if let Some(project) = project {
        builder = builder.header(PROJECT_HEADER, project);
    }
    let response = router
        .clone()
        .oneshot(builder.body(Body::from(body.to_string())).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    let json = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, json)
}

async fn assert_error(
    router: &Router,
    route: &str,
    project: Option<&str>,
    body: Value,
    status: StatusCode,
    code: &str,
    details: Value,
) {
    let (actual_status, error) = post(router, route, project, body).await;
    assert_eq!(actual_status, status, "{error}");
    assert_eq!(
        error,
        json!({
            "error": error["error"].as_str().expect("error message"),
            "code": code,
            "details": details,
        }),
    );
}

struct HeldFreeSpace {
    entered: std::sync::Arc<tokio::sync::Notify>,
    release: std::sync::mpsc::Receiver<()>,
}

impl kindling_service::FreeSpaceProbe for HeldFreeSpace {
    fn free_bytes(&self, _db_path: &std::path::Path) -> Option<u64> {
        self.entered.notify_one();
        self.release
            .recv_timeout(std::time::Duration::from_secs(5))
            .unwrap();
        Some(u64::MAX)
    }
}

#[tokio::test]
async fn held_keyed_probe_does_not_hold_the_project_writer() {
    use std::sync::{mpsc, Arc};
    use std::time::Duration;
    use tokio::sync::Notify;
    use tokio::time::timeout;

    let home = tempfile::tempdir().unwrap();
    let state = AppState::new(home.path().to_path_buf());
    let (release, hold) = mpsc::channel();
    let entered = Arc::new(Notify::new());
    state
        .service_for(PROJECT_A)
        .unwrap()
        .lock()
        .unwrap()
        .set_free_space_probe(Box::new(HeldFreeSpace {
            entered: entered.clone(),
            release: hold,
        }));
    let router = build_router(state, None);
    let keyed_router = router.clone();
    let keyed =
        tokio::spawn(async move { post(&keyed_router, APPEND, Some(PROJECT_A), envelope()).await });

    let budget = Duration::from_secs(2);
    timeout(budget, entered.notified())
        .await
        .expect("keyed probe started");
    let health = Request::get("/v1/health").body(Body::empty()).unwrap();
    let result = timeout(budget, router.clone().oneshot(health)).await;
    assert_eq!(result.unwrap().unwrap().status(), StatusCode::OK);
    let ordinary = timeout(budget, post(
        &router,
        "/v1/observations",
        Some(PROJECT_A),
        json!({ "kind": "message", "content": "write during keyed preparation", "scopeIds": {} }),
    )).await;
    release.send(()).unwrap();
    assert_eq!(
        ordinary.expect("writer stalled during keyed preparation").0,
        StatusCode::CREATED
    );
    assert_eq!(
        timeout(budget, keyed).await.unwrap().unwrap().0,
        StatusCode::CREATED
    );
}

/// Await `wait` and check it finished within `budget` of wall-clock time.
///
/// The async timeout alone is not enough on the current-thread test runtime:
/// it only fires when the runtime polls it, so work that blocks synchronously
/// inside a poll and then completes is reported as on time however long it
/// took. The elapsed check measures that case too.
async fn within<F: std::future::Future>(
    budget: std::time::Duration,
    what: &str,
    wait: F,
) -> F::Output {
    let start = std::time::Instant::now();
    let output = tokio::time::timeout(budget, wait)
        .await
        .unwrap_or_else(|_| panic!("{what}: still pending after {budget:?}"));
    let elapsed = start.elapsed();
    assert!(
        elapsed <= budget,
        "{what}: finished after {elapsed:?}, past its {budget:?} deadline; \
         something blocked the runtime thread instead of yielding"
    );
    output
}

#[tokio::test]
async fn cold_keyed_open_and_invalid_requests_have_bounded_waits() {
    use std::time::Duration;

    let home = tempfile::tempdir().unwrap();
    let path = kindling_store::project_db_path(home.path(), PROJECT_A);
    let external = kindling_service::KindlingService::open(&path).unwrap();
    let connection = external.store().connection();
    connection
        .execute_batch("PRAGMA journal_mode=DELETE; BEGIN EXCLUSIVE;")
        .unwrap();
    let state = AppState::new(home.path().to_path_buf());
    let router = build_router(state.clone(), None);

    let mut invalid = envelope();
    invalid["envelopeVersion"] = json!(2);
    within(
        Duration::from_millis(350),
        "an invalid append must not touch the contended database",
        assert_error(
            &router,
            APPEND,
            Some(PROJECT_A),
            invalid,
            StatusCode::BAD_REQUEST,
            "unsupported_envelope_version",
            json!({"supported": 1}),
        ),
    )
    .await;
    within(
        Duration::from_millis(350),
        "an invalid lookup must not touch the contended database",
        assert_error(
            &router,
            LOOKUP,
            Some(PROJECT_A),
            json!({"schemaName": "bad name", "key": "event-1"}),
            StatusCode::BAD_REQUEST,
            "invalid_envelope",
            json!({"field": "schemaName"}),
        ),
    )
    .await;

    within(
        Duration::from_secs(3),
        "the keyed cold open must finish before the ordinary 5s default",
        assert_error(
            &router,
            APPEND,
            Some(PROJECT_A),
            envelope(),
            StatusCode::SERVICE_UNAVAILABLE,
            "store_busy",
            Value::Null,
        ),
    )
    .await;
    assert!(state.known_project_ids().is_empty());

    connection.execute_batch("ROLLBACK").unwrap();
    let (status, _) = post(&router, APPEND, Some(PROJECT_A), envelope()).await;
    assert_eq!(
        status,
        StatusCode::CREATED,
        "a retry can initialize the project after the lock clears"
    );
}

#[tokio::test]
async fn keyed_routes_round_trip_and_isolate_projects() {
    let home = tempfile::tempdir().unwrap();
    let router = build_router(AppState::new(home.path().to_path_buf()), None);

    let (status, receipt) = post(&router, APPEND, Some(PROJECT_A), envelope()).await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(
        receipt["scope"]["projectId"],
        kindling_store::project_id(PROJECT_A)
    );
    assert_eq!(receipt["scope"]["sessionId"], "session-1");

    let (status, replay) = post(&router, APPEND, Some(PROJECT_A), envelope()).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(receipt, replay);

    let key = json!({ "schemaName": "example.audit", "key": "event-1" });
    let (status, found) = post(&router, LOOKUP, Some(PROJECT_A), key.clone()).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        found,
        json!({ "state": "found", "receipt": receipt, "payload": "eyJrIjoidiJ9" })
    );
    let (status, absent) = post(&router, LOOKUP, Some(PROJECT_B), key).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(absent, json!({ "state": "notFound" }));
}

#[tokio::test]
async fn wire_rejections_distinguish_field_size_version_and_detection() {
    let home = tempfile::tempdir().unwrap();
    let router = build_router(AppState::new(home.path().to_path_buf()), None);
    assert_error(
        &router,
        APPEND,
        None,
        envelope(),
        StatusCode::BAD_REQUEST,
        "missing_project",
        Value::Null,
    )
    .await;

    for (field, value, code, details) in [
        (
            "payload",
            json!("unencoded!"),
            "invalid_envelope",
            json!({ "field": "payload" }),
        ),
        (
            "payload",
            json!(""),
            "invalid_envelope",
            json!({ "field": "payload" }),
        ),
        (
            "envelopeVersion",
            json!(2),
            "unsupported_envelope_version",
            json!({ "supported": 1 }),
        ),
        (
            "key",
            json!("not a key"),
            "invalid_envelope",
            json!({ "field": "key" }),
        ),
    ] {
        let mut request = envelope();
        request[field] = value;
        assert_error(
            &router,
            APPEND,
            Some(PROJECT_A),
            request,
            StatusCode::BAD_REQUEST,
            code,
            details,
        )
        .await;
    }
    assert_error(
        &router,
        LOOKUP,
        Some(PROJECT_A),
        json!({ "schemaName": "Not valid", "key": "one" }),
        StatusCode::BAD_REQUEST,
        "invalid_envelope",
        json!({ "field": "schemaName" }),
    )
    .await;

    let mut request: kindling_types::GenericEvent = serde_json::from_value(envelope()).unwrap();
    let limit = kindling_types::GENERIC_EVENT_MAX_PAYLOAD_BYTES;
    request.payload = vec![0; limit as usize + 1];
    assert_error(
        &router,
        APPEND,
        Some(PROJECT_A),
        json!(request),
        StatusCode::PAYLOAD_TOO_LARGE,
        "payload_too_large",
        json!({ "limit": limit, "actual": limit + 1 }),
    )
    .await;
    request.payload.resize(limit as usize + 64 * 1024, 0);
    let (status, body) = post(&router, APPEND, Some(PROJECT_A), json!(request)).await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(body, Value::Null);

    request.payload = ["-----BEGIN ", "PRIVATE KEY-----"].concat().into_bytes();
    assert_error(
        &router, APPEND, Some(PROJECT_A), json!(request),
        StatusCode::UNPROCESSABLE_ENTITY, "secret_detected",
        json!({ "field": "payload", "classes": ["privateKeyBlock"], "count": 1, "detectorVersion": 1 }),
    ).await;
    let (status, found) = post(
        &router,
        LOOKUP,
        Some(PROJECT_A),
        json!({ "schemaName": "example.audit", "key": "event-1" }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(found, json!({ "state": "notFound" }));
}

#[tokio::test]
async fn wire_conflict_tombstone_and_digest_mismatch() {
    let home = tempfile::tempdir().unwrap();
    let state = AppState::new(home.path().to_path_buf());
    let router = build_router(state.clone(), None);
    let (status, receipt) = post(&router, APPEND, Some(PROJECT_A), envelope()).await;
    assert_eq!(status, StatusCode::CREATED);
    let mut conflicting = envelope();
    conflicting["payload"] = json!("YQ==");
    assert_error(
        &router,
        APPEND,
        Some(PROJECT_A),
        conflicting,
        StatusCode::CONFLICT,
        "key_conflict",
        json!({ "existing": receipt }),
    )
    .await;

    let service = state.service_for(PROJECT_A).unwrap();
    service
        .lock()
        .unwrap()
        .store()
        .connection()
        .execute(
            "UPDATE generic_events SET payload = X'4142' WHERE event_key = 'event-1'",
            [],
        )
        .unwrap();
    let key = json!({ "schemaName": "example.audit", "key": "event-1" });
    assert_error(
        &router,
        LOOKUP,
        Some(PROJECT_A),
        key.clone(),
        StatusCode::INTERNAL_SERVER_ERROR,
        "lookup_failed",
        json!({ "reason": "digest_mismatch" }),
    )
    .await;

    // Forget through the service to pin redactedAt; the route uses the wall clock.
    service
        .lock()
        .unwrap()
        .forget_generic_event("example.audit", "event-1", 1000)
        .unwrap();
    assert_error(
        &router,
        APPEND,
        Some(PROJECT_A),
        envelope(),
        StatusCode::CONFLICT,
        "key_redacted",
        json!({ "existing": receipt, "redactedAt": 1000 }),
    )
    .await;
    let (status, redacted) = post(&router, LOOKUP, Some(PROJECT_A), key).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        redacted,
        json!({ "state": "redacted", "receipt": receipt, "redactedAt": 1000 })
    );
}

struct FixedFreeSpace(u64);

impl kindling_service::FreeSpaceProbe for FixedFreeSpace {
    fn free_bytes(&self, _path: &std::path::Path) -> Option<u64> {
        Some(self.0)
    }
}

#[tokio::test]
async fn wire_quota_low_disk_busy_and_known_commit_failure() {
    use kindling_service::GenericEventServiceSettings;
    use std::time::Duration;

    let home = tempfile::tempdir().unwrap();
    let state = AppState::new(home.path().to_path_buf());
    let router = build_router(state.clone(), None);
    let service = state.service_for(PROJECT_A).unwrap();
    let mut settings = GenericEventServiceSettings {
        project_quota_bytes: Some(3),
        low_disk_floor_bytes: 10,
        keyed_busy_timeout: Duration::from_millis(10),
    };
    {
        let mut service = service.lock().unwrap();
        service.set_generic_event_settings(settings.clone());
        service.set_free_space_probe(Box::new(FixedFreeSpace(5)));
    }
    assert_error(
        &router,
        APPEND,
        Some(PROJECT_A),
        envelope(),
        StatusCode::INSUFFICIENT_STORAGE,
        "quota_exceeded",
        json!({ "limitBytes": 3, "usedBytes": 0 }),
    )
    .await;

    settings.project_quota_bytes = None;
    service
        .lock()
        .unwrap()
        .set_generic_event_settings(settings.clone());
    assert_error(
        &router,
        APPEND,
        Some(PROJECT_A),
        envelope(),
        StatusCode::INSUFFICIENT_STORAGE,
        "low_disk",
        json!({ "freeBytes": 5, "floorBytes": 10 }),
    )
    .await;

    settings.low_disk_floor_bytes = 0;
    service.lock().unwrap().set_generic_event_settings(settings);
    let external = kindling_service::KindlingService::open(&kindling_store::project_db_path(
        home.path(),
        PROJECT_A,
    ))
    .unwrap();
    let external_conn = external.store().connection();
    external_conn.execute_batch("BEGIN IMMEDIATE").unwrap();
    assert_error(
        &router,
        APPEND,
        Some(PROJECT_A),
        envelope(),
        StatusCode::SERVICE_UNAVAILABLE,
        "store_busy",
        Value::Null,
    )
    .await;
    external_conn.execute_batch("ROLLBACK").unwrap();

    service
        .lock()
        .unwrap()
        .store()
        .connection()
        .execute_batch(
            "CREATE TRIGGER reject_keyed BEFORE INSERT ON generic_events \
         BEGIN SELECT RAISE(ABORT, 'test rollback'); END;",
        )
        .unwrap();
    assert_error(
        &router,
        APPEND,
        Some(PROJECT_A),
        envelope(),
        StatusCode::INTERNAL_SERVER_ERROR,
        "commit_failed",
        Value::Null,
    )
    .await;
    let (status, found) = post(
        &router,
        LOOKUP,
        Some(PROJECT_A),
        json!({ "schemaName": "example.audit", "key": "event-1" }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(found, json!({ "state": "notFound" }));
}

#[tokio::test]
async fn health_advertises_keyed_limits() {
    let home = tempfile::tempdir().unwrap();
    let router = build_router(AppState::new(home.path().to_path_buf()), None);
    let response = router
        .oneshot(Request::get("/v1/health").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    let mut body: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(body["schemaVersion"], kindling_store::wire_version());
    assert_eq!(body["schemaRevision"], kindling_store::schema_revision());
    assert_eq!(
        body["features"],
        json!([{
            "name": "generic-event", "version": 1,
            "limits": {
                "maxPayloadBytes": 262144, "maxKeyBytes": 256, "maxSchemaNameBytes": 128,
                "secretDetectorVersion": 1
            }
        }])
    );
    body["features"].as_array_mut().unwrap().push(json!({
        "name": "future-feature", "version": 2, "limits": "future shape",
    }));
    let capability: kindling_types::Capability = serde_json::from_value(body).unwrap();
    assert_eq!(
        capability.features.last().unwrap().limits,
        Some(json!("future shape"))
    );
}

#[tokio::test]
async fn forget_route_tombstones_once_and_keeps_the_key_reserved() {
    let home = tempfile::tempdir().unwrap();
    let router = build_router(AppState::new(home.path().to_path_buf()), None);
    let key = json!({ "schemaName": "example.audit", "key": "event-1" });

    let (status, missing) = post(&router, FORGET, Some(PROJECT_A), key.clone()).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(missing, json!({ "state": "notFound" }));

    let (status, receipt) = post(&router, APPEND, Some(PROJECT_A), envelope()).await;
    assert_eq!(status, StatusCode::CREATED);

    let (status, first) = post(&router, FORGET, Some(PROJECT_A), key.clone()).await;
    assert_eq!(status, StatusCode::OK);
    let redacted_at = first["redactedAt"].as_i64().expect("redactedAt");
    assert!(redacted_at >= receipt["committedAt"].as_i64().unwrap());
    assert_eq!(
        first,
        json!({ "state": "redacted", "receipt": receipt, "redactedAt": redacted_at })
    );

    let (status, repeat) = post(&router, FORGET, Some(PROJECT_A), key.clone()).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        repeat, first,
        "a repeat forget keeps the original redactedAt"
    );

    let (status, lookup) = post(&router, LOOKUP, Some(PROJECT_A), key.clone()).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(lookup, first);
    assert_error(
        &router,
        APPEND,
        Some(PROJECT_A),
        envelope(),
        StatusCode::CONFLICT,
        "key_redacted",
        json!({ "existing": receipt, "redactedAt": redacted_at }),
    )
    .await;

    let (status, other) = post(&router, FORGET, Some(PROJECT_B), key.clone()).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        other,
        json!({ "state": "notFound" }),
        "keys are per project"
    );
}

/// Drop `router` and `state`, wait until the project's writer connection is
/// closed, then open fresh daemon state on the same kindling home, as a
/// restarted daemon would. The new state opens its own connections.
async fn reopen(home: &std::path::Path, state: AppState, router: Router) -> Router {
    use std::time::{Duration, Instant};

    let writer = std::sync::Arc::downgrade(&state.service_for(PROJECT_A).unwrap());
    drop(router);
    drop(state);
    // The first recovery pass holds the project until it finishes.
    let deadline = Instant::now() + Duration::from_secs(5);
    while writer.strong_count() > 0 {
        assert!(
            Instant::now() < deadline,
            "the first daemon state never closed its project"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    build_router(AppState::new(home.to_path_buf()), None)
}

#[tokio::test]
async fn tombstones_and_key_reservation_survive_reopening_the_daemon() {
    let home = tempfile::tempdir().unwrap();
    let state = AppState::new(home.path().to_path_buf());
    let router = build_router(state.clone(), None);
    let key = json!({ "schemaName": "example.audit", "key": "event-1" });

    let (status, receipt) = post(&router, APPEND, Some(PROJECT_A), envelope()).await;
    assert_eq!(status, StatusCode::CREATED);
    let (status, first) = post(&router, FORGET, Some(PROJECT_A), key.clone()).await;
    assert_eq!(status, StatusCode::OK);
    let redacted_at = first["redactedAt"].as_i64().expect("redactedAt");
    assert_eq!(
        first,
        json!({ "state": "redacted", "receipt": receipt, "redactedAt": redacted_at })
    );

    let router = reopen(home.path(), state, router).await;
    // The forget route stamps the wall clock, so wait until it has moved on:
    // a repeat forget that re-stamped the tombstone would then show it.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis()
        <= u128::try_from(redacted_at).unwrap()
    {
        assert!(
            std::time::Instant::now() < deadline,
            "the wall clock never passed redactedAt"
        );
        tokio::time::sleep(std::time::Duration::from_millis(1)).await;
    }

    let (status, lookup) = post(&router, LOOKUP, Some(PROJECT_A), key.clone()).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        lookup, first,
        "the reopened daemon reads the tombstone and its original receipt"
    );

    let (status, repeat) = post(&router, FORGET, Some(PROJECT_A), key.clone()).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        repeat, first,
        "a repeat forget after reopening keeps the original redactedAt"
    );

    let reserved = json!({ "existing": receipt, "redactedAt": redacted_at });
    assert_error(
        &router,
        APPEND,
        Some(PROJECT_A),
        envelope(),
        StatusCode::CONFLICT,
        "key_redacted",
        reserved.clone(),
    )
    .await;
    let mut different = envelope();
    different["payload"] = json!("YQ==");
    assert_error(
        &router,
        APPEND,
        Some(PROJECT_A),
        different,
        StatusCode::CONFLICT,
        "key_redacted",
        reserved,
    )
    .await;

    let (status, after) = post(&router, LOOKUP, Some(PROJECT_A), key).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        after, first,
        "a refused append leaves the tombstone as it was"
    );
}

#[tokio::test]
async fn forget_route_rejects_bad_requests_and_reports_unwritten_tombstones() {
    use kindling_service::GenericEventServiceSettings;
    use std::time::Duration;

    let home = tempfile::tempdir().unwrap();
    let state = AppState::new(home.path().to_path_buf());
    let router = build_router(state.clone(), None);
    let key = json!({ "schemaName": "example.audit", "key": "event-1" });

    assert_error(
        &router,
        FORGET,
        None,
        key.clone(),
        StatusCode::BAD_REQUEST,
        "missing_project",
        Value::Null,
    )
    .await;
    assert_error(
        &router,
        FORGET,
        Some(PROJECT_A),
        json!({ "schemaName": "example.audit", "key": "bad key" }),
        StatusCode::BAD_REQUEST,
        "invalid_envelope",
        json!({ "field": "key" }),
    )
    .await;
    assert_error(
        &router,
        FORGET,
        Some(PROJECT_A),
        json!({ "schemaName": "Example", "key": "event-1" }),
        StatusCode::BAD_REQUEST,
        "invalid_envelope",
        json!({ "field": "schemaName" }),
    )
    .await;

    let (status, _) = post(&router, APPEND, Some(PROJECT_A), envelope()).await;
    assert_eq!(status, StatusCode::CREATED);
    let service = state.service_for(PROJECT_A).unwrap();
    service
        .lock()
        .unwrap()
        .set_generic_event_settings(GenericEventServiceSettings {
            keyed_busy_timeout: Duration::from_millis(10),
            ..Default::default()
        });

    let external = kindling_service::KindlingService::open(&kindling_store::project_db_path(
        home.path(),
        PROJECT_A,
    ))
    .unwrap();
    let external_conn = external.store().connection();
    external_conn.execute_batch("BEGIN IMMEDIATE").unwrap();
    assert_error(
        &router,
        FORGET,
        Some(PROJECT_A),
        key.clone(),
        StatusCode::SERVICE_UNAVAILABLE,
        "store_busy",
        Value::Null,
    )
    .await;
    external_conn.execute_batch("ROLLBACK").unwrap();

    service
        .lock()
        .unwrap()
        .store()
        .connection()
        .execute_batch(
            "CREATE TRIGGER reject_forget BEFORE UPDATE ON generic_events \
         BEGIN SELECT RAISE(ABORT, 'test rollback'); END;",
        )
        .unwrap();
    assert_error(
        &router,
        FORGET,
        Some(PROJECT_A),
        key.clone(),
        StatusCode::INTERNAL_SERVER_ERROR,
        "commit_failed",
        Value::Null,
    )
    .await;
    let (status, found) = post(&router, LOOKUP, Some(PROJECT_A), key).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(found["state"], "found", "no tombstone was written");
}

async fn health_features(router: &Router) -> Value {
    let response = router
        .clone()
        .oneshot(Request::get("/v1/health").body(Body::empty()).unwrap())
        .await
        .unwrap();
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    serde_json::from_slice::<Value>(&bytes).unwrap()["features"].clone()
}

#[tokio::test]
async fn daemon_settings_set_the_enforced_quota_and_floor() {
    use kindling_server::GenericEventServerSettings;

    // A disabled floor never rejects, even with almost no free space.
    let home = tempfile::tempdir().unwrap();
    let mut settings = GenericEventServerSettings::default();
    settings.low_disk_floor_bytes = Some(0);
    let state = AppState::new(home.path().to_path_buf()).with_generic_event_settings(settings);
    let router = build_router(state.clone(), None);
    state
        .service_for(PROJECT_A)
        .unwrap()
        .lock()
        .unwrap()
        .set_free_space_probe(Box::new(FixedFreeSpace(1)));
    let (status, _) = post(&router, APPEND, Some(PROJECT_A), envelope()).await;
    assert_eq!(status, StatusCode::CREATED);

    // The quota the daemon advertises is the one it enforces.
    let home = tempfile::tempdir().unwrap();
    let mut settings = GenericEventServerSettings::default();
    settings.project_quota_bytes = Some(3);
    let state = AppState::new(home.path().to_path_buf()).with_generic_event_settings(settings);
    let router = build_router(state, None);
    assert_error(
        &router,
        APPEND,
        Some(PROJECT_A),
        envelope(),
        StatusCode::INSUFFICIENT_STORAGE,
        "quota_exceeded",
        json!({ "limitBytes": 3, "usedBytes": 0 }),
    )
    .await;
    let features = health_features(&router).await;
    assert_eq!(features[0]["limits"]["projectQuotaBytes"], 3);
}

#[tokio::test]
async fn default_daemon_settings_keep_the_64_mib_floor_and_no_quota() {
    let home = tempfile::tempdir().unwrap();
    let state = AppState::new(home.path().to_path_buf());
    let router = build_router(state.clone(), None);
    state
        .service_for(PROJECT_A)
        .unwrap()
        .lock()
        .unwrap()
        .set_free_space_probe(Box::new(FixedFreeSpace(64 * 1024 * 1024 - 1)));
    assert_error(
        &router,
        APPEND,
        Some(PROJECT_A),
        envelope(),
        StatusCode::INSUFFICIENT_STORAGE,
        "low_disk",
        json!({ "freeBytes": 64 * 1024 * 1024 - 1, "floorBytes": 64 * 1024 * 1024 }),
    )
    .await;
    let features = health_features(&router).await;
    assert_eq!(features[0]["name"], "generic-event", "{features:?}");
    assert!(features[0]["limits"].get("projectQuotaBytes").is_none());
}

async fn post_raw(router: &Router, route: &str, body: &str) -> (StatusCode, Value) {
    let request = Request::post(route)
        .header("content-type", "application/json")
        .header(PROJECT_HEADER, PROJECT_A)
        .body(Body::from(body.to_string()))
        .unwrap();
    let response = router.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

/// GH-301: the keyed routes take a JSON object only. An array, positional or
/// empty, behind leading whitespace or not, is the same `400 invalid_envelope`
/// on `envelope` that the Rust client maps to `InvalidEnvelope`.
#[tokio::test]
async fn array_bodies_are_rejected_on_every_route() {
    let home = tempfile::tempdir().unwrap();
    let router = build_router(AppState::new(home.path().to_path_buf()), None);

    let positional_envelope = json!([
        1,
        "example.audit",
        1,
        "event-1",
        { "sessionId": "session-1" },
        "eyJrIjoidiJ9"
    ]);
    let positional_key = json!(["example.audit", "event-1"]);
    let rows = [
        (APPEND, positional_envelope, envelope()),
        (
            LOOKUP,
            positional_key.clone(),
            json!({ "schemaName": "example.audit", "key": "event-1" }),
        ),
        (
            FORGET,
            positional_key,
            json!({ "schemaName": "example.audit", "key": "event-1" }),
        ),
    ];

    for (route, positional, control) in rows {
        for body in [
            "[]".to_string(),
            positional.to_string(),
            format!(" \t\r\n{positional}"),
            " \t\r\n[]".to_string(),
        ] {
            let (status, error) = post_raw(&router, route, &body).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{route} {body:?}: {error}");
            assert_eq!(error["code"], "invalid_envelope", "{route} {body:?}");
            assert_eq!(
                error["details"],
                json!({ "field": "envelope" }),
                "{route} {body:?}"
            );
        }
        let (status, body) = post(&router, route, Some(PROJECT_A), control).await;
        assert!(
            status.is_success(),
            "{route}: object control got {status}: {body}"
        );
    }
}

/// GH-301: a rejected positional forget leaves the event in place.
#[tokio::test]
async fn positional_forget_leaves_the_event_found() {
    let home = tempfile::tempdir().unwrap();
    let router = build_router(AppState::new(home.path().to_path_buf()), None);
    let key = json!({ "schemaName": "example.audit", "key": "event-1" });

    let (status, _) = post(&router, APPEND, Some(PROJECT_A), envelope()).await;
    assert_eq!(status, StatusCode::CREATED);
    let (status, _) = post_raw(&router, FORGET, r#"["example.audit","event-1"]"#).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, lookup) = post(&router, LOOKUP, Some(PROJECT_A), key).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(lookup["state"], "found", "{lookup}");
}

/// The object-only decode keeps serde's field paths, so a mistyped field is
/// still reported by name (the Rust client surfaces `details.field`).
#[tokio::test]
async fn object_decode_errors_keep_their_field() {
    let home = tempfile::tempdir().unwrap();
    let router = build_router(AppState::new(home.path().to_path_buf()), None);

    for (field, value, expected) in [
        ("envelopeVersion", json!("one"), "envelopeVersion"),
        ("schemaVersion", json!("one"), "schemaVersion"),
        ("scopeIds", json!(["session-1"]), "scopeIds"),
        ("scopeIds", json!({ "sessionId": 7 }), "scopeIds.sessionId"),
        ("payload", json!(7), "payload"),
    ] {
        let mut body = envelope();
        body[field] = value;
        assert_error(
            &router,
            APPEND,
            Some(PROJECT_A),
            body,
            StatusCode::BAD_REQUEST,
            "invalid_envelope",
            json!({ "field": expected }),
        )
        .await;
    }
}
