//! Integration tests for the v1 HTTP API over a Unix domain socket.
//!
//! Unix-only: the shared `support` daemon harness talks HTTP over a Unix
//! domain socket.

#![cfg(unix)]

mod support;

use hyper::StatusCode;
use serde_json::json;
use support::TestDaemon;

const PROJECT_A: &str = "/tmp/kindling-test/project-a";
const PROJECT_B: &str = "/tmp/kindling-test/project-b";

#[tokio::test]
async fn full_round_trip_per_route() {
    let daemon = TestDaemon::start().await;
    let mut c = daemon.connect().await;

    // Open a capsule.
    let resp = c
        .send(
            "POST",
            "/v1/capsules",
            Some(PROJECT_A),
            Some(json!({
                "kind": "session",
                "intent": "round trip",
                "scopeIds": { "sessionId": "s1" }
            })),
        )
        .await;
    assert_eq!(resp.status, StatusCode::CREATED, "open capsule");
    let capsule = resp.json();
    let capsule_id = capsule["id"].as_str().unwrap().to_string();
    assert_eq!(capsule["status"], "open");
    assert_eq!(capsule["intent"], "round trip");

    // Append an observation attached to that capsule.
    let resp = c
        .send(
            "POST",
            "/v1/observations",
            Some(PROJECT_A),
            Some(json!({
                "kind": "message",
                "content": "the quick brown fox jumps",
                "scopeIds": { "sessionId": "s1" },
                "capsuleId": capsule_id,
            })),
        )
        .await;
    assert_eq!(resp.status, StatusCode::CREATED, "append observation");
    let observation = resp.json();
    let obs_id = observation["id"].as_str().unwrap().to_string();
    assert_eq!(observation["kind"], "message");
    assert_eq!(observation["content"], "the quick brown fox jumps");

    // Pin the observation.
    let resp = c
        .send(
            "POST",
            "/v1/pins",
            Some(PROJECT_A),
            Some(json!({
                "targetType": "observation",
                "targetId": obs_id,
                "note": "important",
                "scopeIds": { "sessionId": "s1" },
            })),
        )
        .await;
    assert_eq!(resp.status, StatusCode::CREATED, "create pin");
    let pin = resp.json();
    let pin_id = pin["id"].as_str().unwrap().to_string();
    assert_eq!(pin["targetId"], obs_id);

    // A second, unpinned observation to exercise the candidate path.
    let resp = c
        .send(
            "POST",
            "/v1/observations",
            Some(PROJECT_A),
            Some(json!({
                "kind": "message",
                "content": "another brown fox sighting",
                "scopeIds": { "sessionId": "s1" },
                "capsuleId": capsule_id,
            })),
        )
        .await;
    assert_eq!(resp.status, StatusCode::CREATED);
    let obs2_id = resp.json()["id"].as_str().unwrap().to_string();

    // Retrieve — the unpinned observation should surface as a candidate.
    let resp = c
        .send(
            "POST",
            "/v1/retrieve",
            Some(PROJECT_A),
            Some(json!({
                "query": "brown fox",
                "scopeIds": { "sessionId": "s1" }
            })),
        )
        .await;
    assert_eq!(resp.status, StatusCode::OK, "retrieve");
    let result = resp.json();
    // The pinned observation surfaces under `pins` (pins are non-evictable and
    // are excluded from `candidates` to avoid duplication).
    let pins = result["pins"].as_array().unwrap();
    assert!(
        pins.iter()
            .any(|p| p["pin"]["id"] == pin_id && p["target"]["id"] == obs_id),
        "pinned observation should surface in retrieval pins: {result:#}"
    );
    // The unpinned observation surfaces as a ranked candidate.
    let candidates = result["candidates"].as_array().unwrap();
    assert!(
        candidates.iter().any(|c| c["entity"]["id"] == obs2_id),
        "unpinned observation should surface in retrieval candidates: {result:#}"
    );

    // Close the capsule.
    let resp = c
        .send(
            "PATCH",
            &format!("/v1/capsules/{capsule_id}/close"),
            Some(PROJECT_A),
            Some(json!({})),
        )
        .await;
    assert_eq!(resp.status, StatusCode::OK, "close capsule");
    assert_eq!(resp.json()["status"], "closed");

    // Unpin.
    let resp = c
        .send(
            "DELETE",
            &format!("/v1/pins/{pin_id}"),
            Some(PROJECT_A),
            None,
        )
        .await;
    assert_eq!(resp.status, StatusCode::NO_CONTENT, "unpin");
}

#[tokio::test]
async fn forget_redacts_observation() {
    let daemon = TestDaemon::start().await;
    let mut c = daemon.connect().await;

    // Append an observation that retrieve can find.
    let resp = c
        .send(
            "POST",
            "/v1/observations",
            Some(PROJECT_A),
            Some(json!({
                "kind": "message",
                "content": "forgettable needle phrase",
                "scopeIds": { "sessionId": "fs" },
            })),
        )
        .await;
    assert_eq!(resp.status, StatusCode::CREATED, "append observation");
    let obs_id = resp.json()["id"].as_str().unwrap().to_string();

    // It surfaces in retrieval before forgetting.
    let resp = c
        .send(
            "POST",
            "/v1/retrieve",
            Some(PROJECT_A),
            Some(json!({ "query": "needle", "scopeIds": { "sessionId": "fs" } })),
        )
        .await;
    assert_eq!(resp.status, StatusCode::OK);
    let before = resp.json()["candidates"].as_array().unwrap().clone();
    assert!(
        before.iter().any(|c| c["entity"]["id"] == obs_id),
        "observation should surface before forget: {before:#?}"
    );

    // Forget it → 204 No Content.
    let resp = c
        .send(
            "POST",
            &format!("/v1/observations/{obs_id}/forget"),
            Some(PROJECT_A),
            None,
        )
        .await;
    assert_eq!(resp.status, StatusCode::NO_CONTENT, "forget → 204");

    // It no longer surfaces in retrieval (the redact trigger drops it from FTS).
    let resp = c
        .send(
            "POST",
            "/v1/retrieve",
            Some(PROJECT_A),
            Some(json!({ "query": "needle", "scopeIds": { "sessionId": "fs" } })),
        )
        .await;
    assert_eq!(resp.status, StatusCode::OK);
    let after = resp.json()["candidates"].as_array().unwrap().clone();
    assert!(
        !after.iter().any(|c| c["entity"]["id"] == obs_id),
        "redacted observation must not surface in retrieval: {after:#?}"
    );

    // Forgetting an unknown observation → 404.
    let resp = c
        .send(
            "POST",
            "/v1/observations/does-not-exist/forget",
            Some(PROJECT_A),
            None,
        )
        .await;
    assert_eq!(
        resp.status,
        StatusCode::NOT_FOUND,
        "forget missing observation → 404"
    );

    // Missing project header → 400.
    let resp = c
        .send(
            "POST",
            &format!("/v1/observations/{obs_id}/forget"),
            None,
            None,
        )
        .await;
    assert_eq!(resp.status, StatusCode::BAD_REQUEST, "no project → 400");
}

/// Percent-encoded path segments must decode back to the stored id. Reserved
/// characters (`/ ? # & =` plus space, `%`, `+`) would otherwise change routing
/// or query interpretation.
#[tokio::test]
async fn percent_encoded_path_ids_are_decoded() {
    let daemon = TestDaemon::start().await;
    let mut c = daemon.connect().await;
    let raw_id = "a/b?c#d&e=f g%+";
    let encoded_id = "a%2Fb%3Fc%23d%26e%3Df%20g%25%2B";

    let resp = c
        .send(
            "POST",
            "/v1/observations",
            Some(PROJECT_A),
            Some(json!({
                "id": raw_id,
                "kind": "message",
                "content": "encoded-path needle",
                "scopeIds": { "sessionId": "enc" },
            })),
        )
        .await;
    assert_eq!(resp.status, StatusCode::CREATED, "append reserved id");
    assert_eq!(resp.json()["id"], raw_id);

    let resp = c
        .send(
            "POST",
            &format!("/v1/observations/{encoded_id}/forget"),
            Some(PROJECT_A),
            None,
        )
        .await;
    assert_eq!(resp.status, StatusCode::NO_CONTENT, "forget encoded id");

    let resp = c
        .send(
            "POST",
            "/v1/capsules",
            Some(PROJECT_A),
            Some(json!({
                "id": raw_id,
                "kind": "pocketflow_node",
                "intent": "encoded path",
                "scopeIds": {},
            })),
        )
        .await;
    assert_eq!(resp.status, StatusCode::CREATED, "open reserved id");
    assert_eq!(resp.json()["id"], raw_id);

    let resp = c
        .send(
            "PATCH",
            &format!("/v1/capsules/{encoded_id}/close"),
            Some(PROJECT_A),
            Some(json!({})),
        )
        .await;
    assert_eq!(resp.status, StatusCode::OK, "close encoded id");
    assert_eq!(resp.json()["id"], raw_id);
    assert_eq!(resp.json()["status"], "closed");

    // Missing pin: the decoded id must appear in the error, proving the
    // percent-encoded segment was routed as one `{id}` and then decoded.
    let resp = c
        .send(
            "DELETE",
            &format!("/v1/pins/{encoded_id}"),
            Some(PROJECT_A),
            None,
        )
        .await;
    let body = resp.json();
    let message = body["error"].as_str().unwrap_or_default();
    assert!(
        message.contains(raw_id),
        "handler should see the decoded id, got status={} body={body:?}",
        resp.status
    );
}

#[tokio::test]
async fn health_reports_version_and_schema() {
    let daemon = TestDaemon::start().await;
    let mut c = daemon.connect().await;

    // Before any project is touched.
    let resp = c.send("GET", "/v1/health", None, None).await;
    assert_eq!(resp.status, StatusCode::OK);
    let body = resp.json();
    assert_eq!(body["version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(body["schemaVersion"], kindling_store::wire_version());
    assert_eq!(body["schemaRevision"], kindling_store::schema_revision());
    let features = body["features"].as_array().unwrap();
    assert_eq!(features.len(), 1, "{features:?}");
    assert_eq!(features[0]["name"], "generic-event");
    assert_eq!(features[0]["version"], 1);
    assert_capability_block(&body);
    assert_eq!(body["projects"].as_array().unwrap().len(), 0);

    // Touch a project.
    let _ = c
        .send(
            "POST",
            "/v1/capsules",
            Some(PROJECT_A),
            Some(json!({
                "kind": "pocketflow_node",
                "intent": "touch",
                "scopeIds": {}
            })),
        )
        .await;

    let resp = c.send("GET", "/v1/health", None, None).await;
    let body = resp.json();
    let projects = body["projects"].as_array().unwrap();
    let expected = kindling_store::project_id(PROJECT_A);
    assert!(
        projects.iter().any(|p| p == &expected),
        "touched project id should appear in /v1/health: {body:#}"
    );
}

#[tokio::test]
async fn per_project_isolation() {
    let daemon = TestDaemon::start().await;
    let mut c = daemon.connect().await;

    // Write an observation under project A.
    let resp = c
        .send(
            "POST",
            "/v1/observations",
            Some(PROJECT_A),
            Some(json!({
                "kind": "message",
                "content": "secret alpha content",
                "scopeIds": {}
            })),
        )
        .await;
    assert_eq!(resp.status, StatusCode::CREATED);

    // Retrieve under project B — must not see it.
    let resp = c
        .send(
            "POST",
            "/v1/retrieve",
            Some(PROJECT_B),
            Some(json!({ "query": "alpha", "scopeIds": {} })),
        )
        .await;
    assert_eq!(resp.status, StatusCode::OK);
    let candidates = resp.json()["candidates"].as_array().unwrap().clone();
    assert!(
        candidates.is_empty(),
        "project B must not see project A's data: {candidates:#?}"
    );

    // Retrieve under project A — should see it.
    let resp = c
        .send(
            "POST",
            "/v1/retrieve",
            Some(PROJECT_A),
            Some(json!({ "query": "alpha", "scopeIds": {} })),
        )
        .await;
    let candidates = resp.json()["candidates"].as_array().unwrap().clone();
    assert!(!candidates.is_empty(), "project A should see its own data");
}

/// ID-based mutations must be isolated per project too, not just retrieval.
/// Forgetting an observation, unpinning a pin, or closing a capsule under
/// project B's header must not touch the entities project A owns.
#[tokio::test]
async fn id_based_mutations_are_isolated_across_projects() {
    let daemon = TestDaemon::start().await;
    let mut c = daemon.connect().await;

    // Seed project A: an observation, a pin on it, and an open session capsule.
    let obs = c
        .send(
            "POST",
            "/v1/observations",
            Some(PROJECT_A),
            Some(json!({
                "kind": "message",
                "content": "cross project needle",
                "scopeIds": { "sessionId": "iso" },
            })),
        )
        .await;
    assert_eq!(obs.status, StatusCode::CREATED);
    let obs_id = obs.json()["id"].as_str().unwrap().to_string();

    let pin = c
        .send(
            "POST",
            "/v1/pins",
            Some(PROJECT_A),
            Some(json!({
                "targetType": "observation",
                "targetId": obs_id,
                "scopeIds": { "sessionId": "iso" },
            })),
        )
        .await;
    assert_eq!(pin.status, StatusCode::CREATED);
    let pin_id = pin.json()["id"].as_str().unwrap().to_string();

    let cap = c
        .send(
            "POST",
            "/v1/capsules",
            Some(PROJECT_A),
            Some(json!({
                "kind": "session",
                "intent": "isolation",
                "scopeIds": { "sessionId": "iso" },
            })),
        )
        .await;
    assert_eq!(cap.status, StatusCode::CREATED);
    let cap_id = cap.json()["id"].as_str().unwrap().to_string();

    // Mutations issued under PROJECT_B must not succeed against A's entities.
    let forget = c
        .send(
            "POST",
            &format!("/v1/observations/{obs_id}/forget"),
            Some(PROJECT_B),
            None,
        )
        .await;
    assert_ne!(
        forget.status,
        StatusCode::NO_CONTENT,
        "cross-project forget must not succeed"
    );

    let unpin = c
        .send(
            "DELETE",
            &format!("/v1/pins/{pin_id}"),
            Some(PROJECT_B),
            None,
        )
        .await;
    assert_ne!(
        unpin.status,
        StatusCode::NO_CONTENT,
        "cross-project unpin must not succeed"
    );

    let close = c
        .send(
            "PATCH",
            &format!("/v1/capsules/{cap_id}/close"),
            Some(PROJECT_B),
            Some(json!({})),
        )
        .await;
    assert_ne!(
        close.status,
        StatusCode::OK,
        "cross-project close must not succeed"
    );

    // PROJECT_A still sees its data intact: the pinned observation is not
    // redacted (i.e. not forgotten), the pin is still present, and the capsule
    // is still open.
    let retrieve = c
        .send(
            "POST",
            "/v1/retrieve",
            Some(PROJECT_A),
            Some(json!({
                "query": "needle",
                "scopeIds": { "sessionId": "iso" },
            })),
        )
        .await;
    assert_eq!(retrieve.status, StatusCode::OK);
    let body = retrieve.json();
    let pins = body["pins"].as_array().unwrap();
    let pin_target = pins
        .iter()
        .find(|p| p["pin"]["id"] == pin_id)
        .unwrap_or_else(|| panic!("pin must still be present: {body:#}"));
    assert_eq!(pin_target["target"]["id"], obs_id);
    assert_eq!(
        pin_target["target"]["content"], "cross project needle",
        "observation must not be forgotten: {body:#}"
    );
    assert_eq!(pin_target["target"]["redacted"], false);

    let open = c
        .send(
            "GET",
            "/v1/capsules/open?sessionId=iso",
            Some(PROJECT_A),
            None,
        )
        .await;
    assert_eq!(open.status, StatusCode::OK);
    let cap_body = open.json();
    assert_eq!(cap_body["id"], cap_id);
    assert_eq!(cap_body["status"], "open");
}

#[tokio::test]
async fn missing_project_header_is_bad_request() {
    let daemon = TestDaemon::start().await;
    let mut c = daemon.connect().await;

    let resp = c
        .send(
            "POST",
            "/v1/observations",
            None, // no X-Kindling-Project
            Some(json!({
                "kind": "message",
                "content": "x",
                "scopeIds": {}
            })),
        )
        .await;
    assert_eq!(resp.status, StatusCode::BAD_REQUEST);
    assert!(resp.json()["error"].as_str().unwrap().contains("project"));

    // Empty header value also fails.
    let resp = c
        .send(
            "POST",
            "/v1/observations",
            Some("   "),
            Some(json!({ "kind": "message", "content": "x", "scopeIds": {} })),
        )
        .await;
    assert_eq!(resp.status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn concurrent_writes_same_project_all_land() {
    let daemon = TestDaemon::start().await;

    // Two independent connections writing to the SAME project concurrently.
    let socket = daemon.socket_path.clone();
    let socket2 = socket.clone();

    let h1 = tokio::spawn(async move {
        let mut c = support::Client::connect(&socket).await;
        c.send(
            "POST",
            "/v1/observations",
            Some(PROJECT_A),
            Some(json!({ "kind": "message", "content": "concurrent one", "scopeIds": {} })),
        )
        .await
    });
    let h2 = tokio::spawn(async move {
        let mut c = support::Client::connect(&socket2).await;
        c.send(
            "POST",
            "/v1/observations",
            Some(PROJECT_A),
            Some(json!({ "kind": "message", "content": "concurrent two", "scopeIds": {} })),
        )
        .await
    });

    let r1 = h1.await.unwrap();
    let r2 = h2.await.unwrap();
    assert_eq!(r1.status, StatusCode::CREATED, "first concurrent write");
    assert_eq!(r2.status, StatusCode::CREATED, "second concurrent write");

    // Both rows must be retrievable.
    let mut c = daemon.connect().await;
    let resp = c
        .send(
            "POST",
            "/v1/retrieve",
            Some(PROJECT_A),
            Some(json!({ "query": "concurrent", "scopeIds": {}, "maxCandidates": 10 })),
        )
        .await;
    let candidates = resp.json()["candidates"].as_array().unwrap().clone();
    assert_eq!(
        candidates.len(),
        2,
        "both concurrent observations should be present: {candidates:#?}"
    );
}

#[tokio::test]
async fn session_start_context_exact_markdown() {
    let daemon = TestDaemon::start().await;
    let mut c = daemon.connect().await;
    let scope = json!({ "repoId": PROJECT_A });

    // The daemon renders timestamps in the *host* local zone (matching the Node
    // hook), resolving the offset at each observation's instant. Rather than
    // mutate the process `TZ` (forbidden: unsafe + races), we compute the
    // expected dates with the same public formatter + per-instant offset, so the
    // assertion is host-independent and DST-correct. These timestamps all fall
    // in mid-November, so this test can't catch a single-offset regression; the
    // DST-transition coverage lives in the `inject.rs` unit tests.
    // Distinct timestamps so `ORDER BY ts DESC` is unambiguous: c < a < b.
    let ts_c = 1_700_000_000_000_i64; // pinned message
    let ts_a = 1_700_000_001_000_i64; // git status
    let ts_b = 1_700_049_600_000_i64; // ran tests (newest)
    let date_of = |ts: i64| {
        kindling_server::inject::format_local_datetime(
            ts,
            kindling_server::inject::local_offset_seconds(ts),
        )
    };
    let date_c = date_of(ts_c);
    let date_a = date_of(ts_a);
    let date_b = date_of(ts_b);

    for (content, ts) in [("git status", ts_a), ("ran tests", ts_b)] {
        let resp = c
            .send(
                "POST",
                "/v1/observations",
                Some(PROJECT_A),
                Some(json!({
                    "kind": "command",
                    "content": content,
                    "ts": ts,
                    "scopeIds": { "repoId": PROJECT_A },
                })),
            )
            .await;
        assert_eq!(resp.status, StatusCode::CREATED, "seed obs");
    }

    // A pinned observation to exercise the Pinned Items block.
    let resp = c
        .send(
            "POST",
            "/v1/observations",
            Some(PROJECT_A),
            Some(json!({
                "kind": "message",
                "content": "use argon2id for hashing",
                "ts": ts_c,
                "scopeIds": { "repoId": PROJECT_A },
            })),
        )
        .await;
    let pin_target = resp.json()["id"].as_str().unwrap().to_string();
    let resp = c
        .send(
            "POST",
            "/v1/pins",
            Some(PROJECT_A),
            Some(json!({
                "targetType": "observation",
                "targetId": pin_target,
                "note": "auth decision",
                "scopeIds": { "repoId": PROJECT_A },
            })),
        )
        .await;
    assert_eq!(resp.status, StatusCode::CREATED);

    // Call the endpoint.
    let resp = c
        .send(
            "POST",
            "/v1/context/session-start",
            Some(PROJECT_A),
            Some(json!({ "maxResults": 10, "scopeIds": scope })),
        )
        .await;
    assert_eq!(resp.status, StatusCode::OK);
    let additional = resp.json()["additionalContext"]
        .as_str()
        .expect("additionalContext string")
        .to_string();

    // Recent activity is newest-first (b > a > c); all three observations appear
    // (the pinned one is NOT excluded from recent in the Node hook).
    let expected = format!(
        "# Prior Context (from Kindling)\n\n\
The following is prior session context for this project:\n\
## Pinned Items\n\
- **auth decision**: use argon2id for hashing\n\
## Recent Activity\n\
- [{date_b}] command: ran tests\n\
- [{date_a}] command: git status\n\
- [{date_c}] message: use argon2id for hashing"
    );
    assert_eq!(additional, expected);
}

#[tokio::test]
async fn session_start_context_empty_returns_null() {
    let daemon = TestDaemon::start().await;
    let mut c = daemon.connect().await;
    let resp = c
        .send(
            "POST",
            "/v1/context/session-start",
            Some(PROJECT_A),
            Some(json!({ "scopeIds": { "repoId": "/no/such/repo" } })),
        )
        .await;
    assert_eq!(resp.status, StatusCode::OK);
    assert!(resp.json()["additionalContext"].is_null());
}

/// SUMM-002: over the daemon, `generateSummary` without `summaryContent`
/// stores the same closing digest as the embedded service, with evidence refs
/// and confidence 0.5.
#[tokio::test]
async fn close_with_generate_summary_and_no_content_stores_a_digest() {
    let daemon = TestDaemon::start().await;
    let mut c = daemon.connect().await;
    let scope = json!({ "sessionId": "digest" });
    let resp = c
        .send(
            "POST",
            "/v1/capsules",
            Some(PROJECT_A),
            Some(json!({ "kind": "session", "intent": "work", "scopeIds": scope })),
        )
        .await;
    let capsule_id = resp.json()["id"].as_str().unwrap().to_string();
    let resp = c
        .send(
            "POST",
            "/v1/observations",
            Some(PROJECT_A),
            Some(json!({
                "kind": "message",
                "content": "tidy the release notes",
                "provenance": { "role": "user" },
                "scopeIds": scope,
                "capsuleId": capsule_id,
            })),
        )
        .await;
    let obs_id = resp.json()["id"].as_str().unwrap().to_string();

    let resp = c
        .send(
            "PATCH",
            &format!("/v1/capsules/{capsule_id}/close"),
            Some(PROJECT_A),
            Some(json!({ "generateSummary": true })),
        )
        .await;
    assert_eq!(resp.status, StatusCode::OK);

    let resp = c
        .send(
            "POST",
            "/v1/retrieve",
            Some(PROJECT_A),
            Some(json!({ "query": "release", "scopeIds": scope })),
        )
        .await;
    assert_eq!(resp.status, StatusCode::OK);
    let summary = &resp.json()["currentSummary"];
    assert_eq!(
        summary["content"],
        "Session digest (built by kindling from this capsule's observations; not model-written)\n\
         \n\
         Recent prompts:\n\
         - tidy the release notes"
    );
    assert_eq!(summary["evidenceRefs"], json!([obs_id]));
    assert_eq!(summary["confidence"], json!(0.5));
}

#[tokio::test]
async fn pre_compact_context_exact_markdown() {
    let daemon = TestDaemon::start().await;
    let mut c = daemon.connect().await;
    let scope = json!({ "repoId": PROJECT_B });

    // Open a capsule scoped to the repo, then close it with a summary.
    let resp = c
        .send(
            "POST",
            "/v1/capsules",
            Some(PROJECT_B),
            Some(json!({
                "kind": "pocketflow_node",
                "intent": "work",
                "scopeIds": { "repoId": PROJECT_B },
            })),
        )
        .await;
    let capsule_id = resp.json()["id"].as_str().unwrap().to_string();
    let resp = c
        .send(
            "PATCH",
            &format!("/v1/capsules/{capsule_id}/close"),
            Some(PROJECT_B),
            Some(json!({
                "generateSummary": true,
                "summaryContent": "we shipped the feature",
                "confidence": 0.9,
            })),
        )
        .await;
    assert_eq!(resp.status, StatusCode::OK);

    // A pinned summary.
    let resp = c
        .send(
            "POST",
            "/v1/observations",
            Some(PROJECT_B),
            Some(json!({
                "kind": "message",
                "content": "remember the migration step",
                "scopeIds": { "repoId": PROJECT_B },
            })),
        )
        .await;
    let obs_id = resp.json()["id"].as_str().unwrap().to_string();
    let resp = c
        .send(
            "POST",
            "/v1/pins",
            Some(PROJECT_B),
            Some(json!({
                "targetType": "observation",
                "targetId": obs_id,
                "note": "migration",
                "scopeIds": { "repoId": PROJECT_B },
            })),
        )
        .await;
    assert_eq!(resp.status, StatusCode::CREATED);

    let resp = c
        .send(
            "POST",
            "/v1/context/pre-compact",
            Some(PROJECT_B),
            Some(json!({ "scopeIds": scope })),
        )
        .await;
    assert_eq!(resp.status, StatusCode::OK);
    let additional = resp.json()["additionalContext"]
        .as_str()
        .expect("additionalContext string")
        .to_string();

    let expected = "## Pinned Items (preserve across compaction)\n\
- **migration**: remember the migration step\n\
## Session Summary\n\
we shipped the feature";
    assert_eq!(additional, expected);
}

#[tokio::test]
async fn pre_compact_context_empty_returns_null() {
    let daemon = TestDaemon::start().await;
    let mut c = daemon.connect().await;
    let resp = c
        .send(
            "POST",
            "/v1/context/pre-compact",
            Some(PROJECT_A),
            Some(json!({ "scopeIds": { "repoId": "/no/such/repo" } })),
        )
        .await;
    assert_eq!(resp.status, StatusCode::OK);
    assert!(resp.json()["additionalContext"].is_null());
}

/// Seed `project` with two commands, a pinned message and a closed capsule
/// carrying `summary` (when given). Returns the expected session-start block
/// (no summary section) for that data.
async fn seed_session_start_data(
    c: &mut support::Client,
    project: &str,
    summary: Option<&str>,
) -> String {
    let ts_c = 1_700_000_000_000_i64; // pinned message
    let ts_a = 1_700_000_001_000_i64; // git status
    let ts_b = 1_700_049_600_000_i64; // ran tests (newest)
    let date_of = |ts: i64| {
        kindling_server::inject::format_local_datetime(
            ts,
            kindling_server::inject::local_offset_seconds(ts),
        )
    };

    if let Some(summary) = summary {
        let resp = c
            .send(
                "POST",
                "/v1/capsules",
                Some(project),
                Some(json!({
                    "kind": "pocketflow_node",
                    "intent": "work",
                    "scopeIds": { "repoId": project },
                })),
            )
            .await;
        assert_eq!(resp.status, StatusCode::CREATED, "open capsule");
        let capsule_id = resp.json()["id"].as_str().unwrap().to_string();
        let resp = c
            .send(
                "PATCH",
                &format!("/v1/capsules/{capsule_id}/close"),
                Some(project),
                Some(json!({
                    "generateSummary": true,
                    "summaryContent": summary,
                    "confidence": 0.9,
                })),
            )
            .await;
        assert_eq!(resp.status, StatusCode::OK, "close capsule");
    }

    for (kind, content, ts) in [
        ("command", "git status", ts_a),
        ("command", "ran tests", ts_b),
        ("message", "use argon2id for hashing", ts_c),
    ] {
        let resp = c
            .send(
                "POST",
                "/v1/observations",
                Some(project),
                Some(json!({
                    "kind": kind,
                    "content": content,
                    "ts": ts,
                    "scopeIds": { "repoId": project },
                })),
            )
            .await;
        assert_eq!(resp.status, StatusCode::CREATED, "seed obs");
        if kind == "message" {
            let pin_target = resp.json()["id"].as_str().unwrap().to_string();
            let resp = c
                .send(
                    "POST",
                    "/v1/pins",
                    Some(project),
                    Some(json!({
                        "targetType": "observation",
                        "targetId": pin_target,
                        "note": "auth decision",
                        "scopeIds": { "repoId": project },
                    })),
                )
                .await;
            assert_eq!(resp.status, StatusCode::CREATED, "pin");
        }
    }

    format!(
        "# Prior Context (from Kindling)\n\n\
The following is prior session context for this project:\n\
## Pinned Items\n\
- **auth decision**: use argon2id for hashing\n\
## Recent Activity\n\
- [{}] command: ran tests\n\
- [{}] command: git status\n\
- [{}] message: use argon2id for hashing",
        date_of(ts_b),
        date_of(ts_a),
        date_of(ts_c),
    )
}

/// POST `/v1/context/session-start` with `body` and return `additionalContext`.
async fn session_start_additional(
    c: &mut support::Client,
    project: &str,
    body: serde_json::Value,
) -> serde_json::Value {
    let resp = c
        .send(
            "POST",
            "/v1/context/session-start",
            Some(project),
            Some(body),
        )
        .await;
    assert_eq!(resp.status, StatusCode::OK);
    resp.json()["additionalContext"].clone()
}

#[tokio::test]
async fn session_start_context_other_sources_ignore_the_summary() {
    let daemon = TestDaemon::start().await;
    let mut c = daemon.connect().await;
    let expected = seed_session_start_data(&mut c, PROJECT_A, Some("we shipped the feature")).await;
    let scope = json!({ "repoId": PROJECT_A });

    // Absent, null, the other documented values, a different case and an
    // unknown value all give today's block: no summary section.
    let mut bodies = vec![json!({ "maxResults": 10, "scopeIds": scope })];
    bodies.push(json!({ "maxResults": 10, "scopeIds": scope, "source": null }));
    for source in [
        "startup",
        "clear",
        "fork",
        "Compact",
        "RESUME",
        "something-new",
        "",
    ] {
        bodies.push(json!({ "maxResults": 10, "scopeIds": scope, "source": source }));
    }
    for body in bodies {
        let got = session_start_additional(&mut c, PROJECT_A, body.clone()).await;
        assert_eq!(got.as_str(), Some(expected.as_str()), "body {body}");
    }
}

#[tokio::test]
async fn session_start_context_compact_and_resume_add_the_summary() {
    let daemon = TestDaemon::start().await;
    let mut c = daemon.connect().await;
    let startup = seed_session_start_data(&mut c, PROJECT_A, Some("we shipped the feature")).await;
    let scope = json!({ "repoId": PROJECT_A });

    let expected = format!("{startup}\n## Session Summary\nwe shipped the feature");
    for source in ["compact", "resume"] {
        let got = session_start_additional(
            &mut c,
            PROJECT_A,
            json!({ "maxResults": 10, "scopeIds": scope, "source": source }),
        )
        .await;
        let got = got.as_str().expect("additionalContext string");
        assert_eq!(got, expected, "source {source}");
        // Each pin is listed exactly once, at the session-start heading.
        assert_eq!(got.matches("- **auth decision**").count(), 1, "{source}");
        assert!(!got.contains("preserve across compaction"), "{source}");
    }
}

#[tokio::test]
async fn session_start_context_compact_without_a_summary_matches_startup() {
    let daemon = TestDaemon::start().await;
    let mut c = daemon.connect().await;
    let startup = seed_session_start_data(&mut c, PROJECT_A, None).await;
    let got = session_start_additional(
        &mut c,
        PROJECT_A,
        json!({ "scopeIds": { "repoId": PROJECT_A }, "source": "compact" }),
    )
    .await;
    assert_eq!(got.as_str(), Some(startup.as_str()));
}

#[tokio::test]
async fn session_start_context_compact_with_only_a_summary() {
    let daemon = TestDaemon::start().await;
    let mut c = daemon.connect().await;
    let resp = c
        .send(
            "POST",
            "/v1/capsules",
            Some(PROJECT_B),
            Some(json!({
                "kind": "pocketflow_node",
                "intent": "work",
                "scopeIds": { "repoId": PROJECT_B },
            })),
        )
        .await;
    let capsule_id = resp.json()["id"].as_str().unwrap().to_string();
    let resp = c
        .send(
            "PATCH",
            &format!("/v1/capsules/{capsule_id}/close"),
            Some(PROJECT_B),
            Some(json!({
                "generateSummary": true,
                "summaryContent": "only a summary here",
                "confidence": 0.9,
            })),
        )
        .await;
    assert_eq!(resp.status, StatusCode::OK);

    let scope = json!({ "repoId": PROJECT_B });
    let got = session_start_additional(
        &mut c,
        PROJECT_B,
        json!({ "scopeIds": scope, "source": "resume" }),
    )
    .await;
    assert_eq!(
        got.as_str(),
        Some(
            "# Prior Context (from Kindling)\n\n\
The following is prior session context for this project:\n\
## Session Summary\n\
only a summary here"
        )
    );
    // Startup ignores the summary, so there is nothing to inject.
    let got = session_start_additional(&mut c, PROJECT_B, json!({ "scopeIds": scope })).await;
    assert!(got.is_null(), "{got}");
}

#[tokio::test]
async fn session_start_context_compact_in_an_empty_project_returns_null() {
    let daemon = TestDaemon::start().await;
    let mut c = daemon.connect().await;
    for source in ["compact", "resume"] {
        let got = session_start_additional(
            &mut c,
            PROJECT_A,
            json!({ "scopeIds": { "repoId": "/no/such/repo" }, "source": source }),
        )
        .await;
        assert!(got.is_null(), "{source}: {got}");
    }
}

#[tokio::test]
async fn context_endpoints_require_project_header() {
    let daemon = TestDaemon::start().await;
    let mut c = daemon.connect().await;
    for path in ["/v1/context/session-start", "/v1/context/pre-compact"] {
        let resp = c.send("POST", path, None, Some(json!({}))).await;
        assert_eq!(resp.status, StatusCode::BAD_REQUEST, "{path}");
    }
}

#[tokio::test]
async fn error_mapping() {
    let daemon = TestDaemon::start().await;
    let mut c = daemon.connect().await;

    // Close a nonexistent capsule → 404.
    let resp = c
        .send(
            "PATCH",
            "/v1/capsules/does-not-exist/close",
            Some(PROJECT_A),
            Some(json!({})),
        )
        .await;
    assert_eq!(resp.status, StatusCode::NOT_FOUND, "close missing → 404");

    // Open a duplicate session capsule → 409.
    let body = json!({
        "kind": "session",
        "intent": "dup",
        "scopeIds": { "sessionId": "dup-session" }
    });
    let first = c
        .send("POST", "/v1/capsules", Some(PROJECT_A), Some(body.clone()))
        .await;
    assert_eq!(first.status, StatusCode::CREATED);
    let second = c
        .send("POST", "/v1/capsules", Some(PROJECT_A), Some(body))
        .await;
    assert_eq!(
        second.status,
        StatusCode::CONFLICT,
        "duplicate open session → 409"
    );

    // Invalid body (empty intent) → 400.
    let resp = c
        .send(
            "POST",
            "/v1/capsules",
            Some(PROJECT_A),
            Some(json!({ "kind": "pocketflow_node", "intent": "", "scopeIds": {} })),
        )
        .await;
    assert_eq!(resp.status, StatusCode::BAD_REQUEST, "empty intent → 400");
}

#[tokio::test]
async fn get_open_capsule_round_trip() {
    let daemon = TestDaemon::start().await;
    let mut c = daemon.connect().await;

    // No open capsule for the session yet → 200 with JSON null.
    let resp = c
        .send(
            "GET",
            "/v1/capsules/open?sessionId=sess-1",
            Some(PROJECT_A),
            None,
        )
        .await;
    assert_eq!(resp.status, StatusCode::OK, "no open capsule → 200");
    assert!(resp.json().is_null(), "no open capsule → null body");

    // Open a session capsule.
    let opened = c
        .send(
            "POST",
            "/v1/capsules",
            Some(PROJECT_A),
            Some(json!({
                "kind": "session",
                "intent": "resolve me",
                "scopeIds": { "sessionId": "sess-1" }
            })),
        )
        .await;
    assert_eq!(opened.status, StatusCode::CREATED);
    let opened_id = opened.json()["id"].as_str().unwrap().to_string();

    // Now the open capsule resolves by session id.
    let resp = c
        .send(
            "GET",
            "/v1/capsules/open?sessionId=sess-1",
            Some(PROJECT_A),
            None,
        )
        .await;
    assert_eq!(resp.status, StatusCode::OK);
    let cap = resp.json();
    assert_eq!(cap["id"], opened_id);
    assert_eq!(cap["status"], "open");
    assert_eq!(cap["scopeIds"]["sessionId"], "sess-1");

    // The session id may also arrive via the X-Kindling-Session header.
    let resp = c
        .send_with_headers(
            "GET",
            "/v1/capsules/open",
            Some(PROJECT_A),
            &[("x-kindling-session", "sess-1")],
            None,
        )
        .await;
    assert_eq!(resp.status, StatusCode::OK, "header session id resolves");
    assert_eq!(resp.json()["id"], opened_id);

    // A different session has no open capsule → null.
    let resp = c
        .send(
            "GET",
            "/v1/capsules/open?sessionId=other",
            Some(PROJECT_A),
            None,
        )
        .await;
    assert_eq!(resp.status, StatusCode::OK);
    assert!(resp.json().is_null());

    // Missing session id (neither query nor header) → 400.
    let resp = c
        .send("GET", "/v1/capsules/open", Some(PROJECT_A), None)
        .await;
    assert_eq!(resp.status, StatusCode::BAD_REQUEST, "no session id → 400");

    // Missing project header → 400.
    let resp = c
        .send("GET", "/v1/capsules/open?sessionId=sess-1", None, None)
        .await;
    assert_eq!(resp.status, StatusCode::BAD_REQUEST, "no project → 400");
}

fn assert_capability_block(body: &serde_json::Value) {
    let kinds = body["supportedKinds"].as_array().expect("supportedKinds");
    assert_eq!(kinds.len(), 9);
    let expected: Vec<serde_json::Value> = [
        "tool_call",
        "command",
        "file_diff",
        "error",
        "message",
        "node_start",
        "node_end",
        "node_output",
        "node_error",
    ]
    .into_iter()
    .map(serde_json::Value::from)
    .collect();
    assert_eq!(kinds, &expected);
    let storage = body["storagePath"].as_str().expect("storagePath");
    assert!(!storage.is_empty(), "storagePath must be non-empty");
    let registry = body["kindRegistry"].as_array().expect("kindRegistry");
    assert_eq!(registry.len(), 9);
    for entry in registry {
        assert!(entry["kind"].is_string());
        let fields = entry["requiredFields"].as_array().expect("requiredFields");
        assert!(!fields.is_empty());
    }
}

/// `POST /v1/observations` surfaces redaction evidence (count + classes, never
/// the matched values) on the response — KINTEG-006.
#[tokio::test]
async fn append_response_carries_redaction_evidence() {
    let daemon = TestDaemon::start().await;
    let mut c = daemon.connect().await;

    let resp = c
        .send(
            "POST",
            "/v1/observations",
            Some(PROJECT_A),
            Some(json!({
                "kind": "message",
                "content": "api_key=abcdef123456789 and Bearer abcdefghijklmnopqrstuvwxyz",
                "scopeIds": { "sessionId": "s1" },
            })),
        )
        .await;
    assert_eq!(resp.status, StatusCode::CREATED, "append observation");
    let body = resp.json();

    // Content came back masked; the raw secrets never appear anywhere in the
    // response body.
    let serialized = body.to_string();
    assert!(
        !serialized.contains("abcdef123456789"),
        "raw credential leaked"
    );
    assert!(
        !serialized.contains("abcdefghijklmnopqrstuvwxyz"),
        "raw bearer token leaked"
    );

    let redaction = &body["redaction"];
    assert_eq!(redaction["count"], 2, "two secrets masked");
    let classes = redaction["classes"].as_array().expect("classes array");
    assert_eq!(
        classes,
        &vec![
            serde_json::Value::from("credentialAssignment"),
            serde_json::Value::from("bearerToken"),
        ]
    );

    // A clean append reports empty evidence (the block is always present).
    let resp = c
        .send(
            "POST",
            "/v1/observations",
            Some(PROJECT_A),
            Some(json!({
                "kind": "message",
                "content": "nothing sensitive here",
                "scopeIds": { "sessionId": "s1" },
            })),
        )
        .await;
    assert_eq!(resp.status, StatusCode::CREATED);
    let body = resp.json();
    assert_eq!(body["redaction"]["count"], 0);
    assert!(body["redaction"]["classes"].as_array().unwrap().is_empty());
}

/// GH-216: `scopeIds` is a keyed object on every v1 route that accepts it. The
/// retired TS validator accepted arrays, and serde's derived `Deserialize`
/// would bind `["s1"]` to `sessionId` by position. Each body is first sent
/// with an object `scopeIds` and must succeed, so the array is what gets
/// rejected and not some other field.
#[tokio::test]
async fn array_scope_ids_are_rejected_on_every_route() {
    let daemon = TestDaemon::start().await;
    let mut c = daemon.connect().await;

    // A target for the pin route.
    let resp = c
        .send(
            "POST",
            "/v1/observations",
            Some(PROJECT_A),
            Some(json!({
                "kind": "message",
                "content": "pin target",
                "scopeIds": { "sessionId": "s1" },
            })),
        )
        .await;
    assert_eq!(resp.status, StatusCode::CREATED, "seed observation");
    let obs_id = resp.json()["id"].as_str().unwrap().to_string();

    let routes = [
        (
            "/v1/capsules",
            json!({ "kind": "pocketflow_node", "intent": "scope shape" }),
        ),
        (
            "/v1/observations",
            json!({ "kind": "message", "content": "scope shape" }),
        ),
        ("/v1/observations/list", json!({})),
        ("/v1/retrieve", json!({ "query": "scope" })),
        (
            "/v1/pins",
            json!({ "targetType": "observation", "targetId": obs_id }),
        ),
        ("/v1/context/session-start", json!({})),
        ("/v1/context/pre-compact", json!({})),
    ];

    for (path, base) in routes {
        let with_scope = |scope: serde_json::Value| {
            let mut body = base.clone();
            body["scopeIds"] = scope;
            body
        };

        let control = c
            .send(
                "POST",
                path,
                Some(PROJECT_A),
                Some(with_scope(json!({ "sessionId": "s1" }))),
            )
            .await;
        assert!(
            control.status.is_success(),
            "{path}: object scopeIds must be accepted, got {}",
            control.status
        );

        for array in [json!([]), json!(["s1"])] {
            let resp = c
                .send(
                    "POST",
                    path,
                    Some(PROJECT_A),
                    Some(with_scope(array.clone())),
                )
                .await;
            assert_eq!(
                resp.status,
                StatusCode::UNPROCESSABLE_ENTITY,
                "{path}: scopeIds {array} must be rejected with 422"
            );
        }
    }
}

/// Every v1 route that takes a JSON request body, as `(method, path)`. The
/// guard test below holds this list to the router, so a new body route cannot
/// skip `array_bodies_are_rejected_on_every_route`.
const BODY_ROUTES: &[(&str, &str)] = &[
    ("POST", "/v1/capsules"),
    ("PATCH", "/v1/capsules/{id}/close"),
    ("POST", "/v1/observations"),
    ("POST", "/v1/observations/list"),
    ("POST", "/v1/retrieve"),
    ("POST", "/v1/pins"),
    ("POST", "/v1/context/session-start"),
    ("POST", "/v1/context/pre-compact"),
];

/// The keyed generic-event routes. They decode their own bodies and answer an
/// array with `400 invalid_envelope`; their array rows live in
/// `tests/generic_events.rs` (`array_bodies_are_rejected_on_every_route`).
const GENERIC_EVENT_ROUTES: &[(&str, &str)] = &[
    ("POST", "/v1/generic-events"),
    ("POST", "/v1/generic-events/lookup"),
    ("POST", "/v1/generic-events/forget"),
];

/// Routes that read no request body.
const NO_BODY_ROUTES: &[(&str, &str)] = &[
    ("GET", "/v1/health"),
    ("GET", "/v1/capsules/open"),
    ("DELETE", "/v1/pins/{id}"),
    ("POST", "/v1/observations/{id}/forget"),
];

/// Collect `(METHOD, path)` for every method on every `.route(` call in a
/// source file, chained methods (`post(a).get(b)`) included.
fn declared_routes(source: &str) -> Vec<(String, String)> {
    let mut routes = Vec::new();
    for (start, _) in source.match_indices(".route(") {
        let rest = &source[start + ".route(".len()..];
        // The argument list runs to the matching close paren.
        let mut depth = 1;
        let end = rest
            .char_indices()
            .find(|&(_, ch)| {
                match ch {
                    '(' => depth += 1,
                    ')' => depth -= 1,
                    _ => {}
                }
                depth == 0
            })
            .expect("closing paren")
            .0;
        let args = &rest[..end];
        let open = args.find('"').expect("route path literal");
        let close = open + 1 + args[open + 1..].find('"').expect("closing quote");
        let path = args[open + 1..close].to_string();
        let after = &args[close..];
        let mut methods = 0;
        for method in [
            "get", "post", "patch", "delete", "put", "head", "options", "any",
        ] {
            for (i, _) in after.match_indices(&format!("{method}(")) {
                let prev = i.checked_sub(1).map(|j| after.as_bytes()[j]);
                if prev.is_none_or(|b| !b.is_ascii_alphanumeric() && b != b'_') {
                    routes.push((method.to_ascii_uppercase(), path.clone()));
                    methods += 1;
                }
            }
        }
        assert!(methods > 0, "no method found for route {path}");
    }
    routes
}

/// GH-301 guard: every route the router declares is either in a body-route
/// table (and so covered by an array-body test) or in the explicit no-body
/// list. A new route fails here until it is placed in one of them. Routes
/// added any other way (`route_service`, `nest`, another `merge`) fail too.
#[test]
fn every_route_is_in_a_body_table_or_the_no_body_list() {
    let src = concat!(env!("CARGO_MANIFEST_DIR"), "/src/");
    let lib = std::fs::read_to_string(format!("{src}lib.rs")).unwrap();
    let generic = std::fs::read_to_string(format!("{src}generic_events.rs")).unwrap();
    let build_router = &lib[lib.find("pub fn build_router").expect("build_router")..];
    let build_router = &build_router[..build_router.find("\n}\n").expect("end of build_router")];

    for source in [build_router, generic.as_str()] {
        for form in [".route_service(", ".nest(", ".nest_service(", ".fallback("] {
            assert!(!source.contains(form), "unguarded router form {form}");
        }
    }
    assert_eq!(
        build_router.matches(".merge(").count(),
        1,
        "only generic_events::routes() may be merged"
    );
    assert!(build_router.contains(".merge(generic_events::routes())"));

    let mut declared = declared_routes(build_router);
    declared.extend(declared_routes(&generic));
    declared.sort();

    let mut expected: Vec<(String, String)> = BODY_ROUTES
        .iter()
        .chain(GENERIC_EVENT_ROUTES)
        .chain(NO_BODY_ROUTES)
        .map(|(m, p)| (m.to_string(), p.to_string()))
        .collect();
    expected.sort();
    assert_eq!(declared, expected);
}

/// GH-301: every v1 request body is a JSON object. serde's derived struct
/// impls would otherwise bind a JSON array to fields by position. Each route
/// gets `[]`, a positional array that the derived impl accepted, the same
/// array behind leading whitespace, and an object control that must succeed.
#[tokio::test]
async fn array_bodies_are_rejected_on_every_route() {
    let daemon = TestDaemon::start().await;
    let mut c = daemon.connect().await;

    let resp = c
        .send(
            "POST",
            "/v1/observations",
            Some(PROJECT_A),
            Some(json!({ "kind": "message", "content": "needle target", "scopeIds": { "sessionId": "s0" } })),
        )
        .await;
    assert_eq!(resp.status, StatusCode::CREATED, "seed observation");
    let obs_id = resp.json()["id"].as_str().unwrap().to_string();
    let resp = c
        .send(
            "POST",
            "/v1/capsules",
            Some(PROJECT_A),
            Some(json!({ "kind": "session", "intent": "to close", "scopeIds": { "sessionId": "close" } })),
        )
        .await;
    assert_eq!(resp.status, StatusCode::CREATED, "seed capsule");
    let capsule_id = resp.json()["id"].as_str().unwrap().to_string();

    // (method, path, positional array, object control, control status)
    let rows = [
        (
            "POST",
            "/v1/capsules".to_string(),
            json!(["session", "arr", { "sessionId": "s1" }]),
            json!({ "kind": "session", "intent": "arr", "scopeIds": { "sessionId": "s1" } }),
            StatusCode::CREATED,
        ),
        (
            "PATCH",
            format!("/v1/capsules/{capsule_id}/close"),
            json!([true, "summary via array", 0.5]),
            json!({ "summaryContent": "summary via object" }),
            StatusCode::OK,
        ),
        (
            "POST",
            "/v1/observations".to_string(),
            json!(["message", "positional content"]),
            json!({ "kind": "message", "content": "object content", "scopeIds": { "sessionId": "s0" } }),
            StatusCode::CREATED,
        ),
        (
            "POST",
            "/v1/observations/list".to_string(),
            json!([{ "sessionId": "s0" }]),
            json!({ "scopeIds": { "sessionId": "s0" } }),
            StatusCode::OK,
        ),
        (
            "POST",
            "/v1/retrieve".to_string(),
            json!(["needle", { "sessionId": "s0" }]),
            json!({ "query": "needle", "scopeIds": { "sessionId": "s0" } }),
            StatusCode::OK,
        ),
        (
            "POST",
            "/v1/pins".to_string(),
            json!(["observation", obs_id]),
            json!({ "targetType": "observation", "targetId": obs_id }),
            StatusCode::CREATED,
        ),
        (
            "POST",
            "/v1/context/session-start".to_string(),
            json!([5, {}]),
            json!({}),
            StatusCode::OK,
        ),
        (
            "POST",
            "/v1/context/pre-compact".to_string(),
            json!([{}]),
            json!({}),
            StatusCode::OK,
        ),
    ];
    assert_eq!(
        rows.len(),
        BODY_ROUTES.len(),
        "one row per entry in BODY_ROUTES"
    );

    for (method, path, positional, control, control_status) in rows {
        for array in [
            "[]".to_string(),
            positional.to_string(),
            format!(" \t\r\n{positional}"),
            " \t\r\n[]".to_string(),
        ] {
            let resp = c
                .send_raw(
                    method,
                    &path,
                    Some(PROJECT_A),
                    Some("application/json"),
                    &array,
                )
                .await;
            assert_eq!(
                resp.status,
                StatusCode::UNPROCESSABLE_ENTITY,
                "{method} {path}: array body {array:?} must be rejected with 422"
            );
        }

        let resp = c.send(method, &path, Some(PROJECT_A), Some(control)).await;
        assert_eq!(
            resp.status, control_status,
            "{method} {path}: object body must be accepted"
        );
    }
}

/// GH-301: a rejected positional body changes nothing. A positional pin
/// creates no pin, and a positional close leaves the capsule open.
#[tokio::test]
async fn rejected_positional_bodies_leave_state_unchanged() {
    let daemon = TestDaemon::start().await;
    let mut c = daemon.connect().await;

    let resp = c
        .send(
            "POST",
            "/v1/observations",
            Some(PROJECT_A),
            Some(json!({
                "kind": "message",
                "content": "positional pin target",
                "scopeIds": { "sessionId": "s1" },
            })),
        )
        .await;
    assert_eq!(resp.status, StatusCode::CREATED);
    let obs_id = resp.json()["id"].as_str().unwrap().to_string();

    let resp = c
        .send(
            "POST",
            "/v1/pins",
            Some(PROJECT_A),
            Some(json!(["observation", obs_id])),
        )
        .await;
    assert_eq!(resp.status, StatusCode::UNPROCESSABLE_ENTITY);
    let resp = retrieve(
        &mut c,
        json!({ "query": "positional", "scopeIds": { "sessionId": "s1" } }),
    )
    .await;
    assert_eq!(resp.status, StatusCode::OK);
    assert!(
        resp.json()["pins"].as_array().unwrap().is_empty(),
        "a positional pin must not create a pin: {:#}",
        resp.json()
    );

    // The object control pins, so the check above can see a pin.
    let resp = c
        .send(
            "POST",
            "/v1/pins",
            Some(PROJECT_A),
            Some(json!({
                "targetType": "observation",
                "targetId": obs_id,
                "scopeIds": { "sessionId": "s1" },
            })),
        )
        .await;
    assert_eq!(resp.status, StatusCode::CREATED);
    let resp = retrieve(
        &mut c,
        json!({ "query": "positional", "scopeIds": { "sessionId": "s1" } }),
    )
    .await;
    assert_eq!(resp.json()["pins"].as_array().unwrap().len(), 1);

    // A positional close leaves the capsule open.
    let resp = c
        .send(
            "POST",
            "/v1/capsules",
            Some(PROJECT_A),
            Some(json!({ "kind": "session", "intent": "stay open", "scopeIds": { "sessionId": "s2" } })),
        )
        .await;
    assert_eq!(resp.status, StatusCode::CREATED);
    let capsule_id = resp.json()["id"].as_str().unwrap().to_string();
    let resp = c
        .send(
            "PATCH",
            &format!("/v1/capsules/{capsule_id}/close"),
            Some(PROJECT_A),
            Some(json!([true, "summary via array", 0.5])),
        )
        .await;
    assert_eq!(resp.status, StatusCode::UNPROCESSABLE_ENTITY);
    let resp = c
        .send(
            "GET",
            "/v1/capsules/open?sessionId=s2",
            Some(PROJECT_A),
            None,
        )
        .await;
    assert_eq!(resp.status, StatusCode::OK);
    assert_eq!(resp.json()["id"], capsule_id, "capsule must still be open");
}

/// Open a session capsule and return its close path.
async fn open_session_capsule(c: &mut support::Client, session: &str) -> String {
    let resp = c
        .send(
            "POST",
            "/v1/capsules",
            Some(PROJECT_A),
            Some(json!({ "kind": "session", "intent": "optional", "scopeIds": { "sessionId": session } })),
        )
        .await;
    assert_eq!(resp.status, StatusCode::CREATED);
    format!("/v1/capsules/{}/close", resp.json()["id"].as_str().unwrap())
}

/// GH-301: the optional-body routes keep their behaviour. No `Content-Type`
/// means no body, a non-JSON content type is 415, and a JSON content type
/// with an empty body is a 400 syntax error.
#[tokio::test]
async fn optional_body_routes_keep_their_content_type_rules() {
    let daemon = TestDaemon::start().await;
    let mut c = daemon.connect().await;

    for (name, route) in [
        ("close", None),
        ("session-start", Some("/v1/context/session-start")),
        ("pre-compact", Some("/v1/context/pre-compact")),
    ] {
        let (method, path) = match route {
            Some(path) => ("POST", path.to_string()),
            None => ("PATCH", open_session_capsule(&mut c, "opt-1").await),
        };
        let resp = c
            .send_raw(method, &path, Some(PROJECT_A), Some("text/plain"), "{}")
            .await;
        assert_eq!(
            resp.status,
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "{name}: non-JSON content type"
        );
        let resp = c
            .send_raw(method, &path, Some(PROJECT_A), Some("application/json"), "")
            .await;
        assert_eq!(
            resp.status,
            StatusCode::BAD_REQUEST,
            "{name}: JSON content type with an empty body"
        );
        let resp = c.send_raw(method, &path, Some(PROJECT_A), None, "").await;
        assert_eq!(
            resp.status,
            StatusCode::OK,
            "{name}: no content type is no body"
        );
    }
}

/// Assert a v1 extractor rejection: the given status, a JSON content type and
/// a body that is exactly `{ "error": string }` (GH-677).
fn assert_json_rejection(resp: &support::TestResponse, status: StatusCode, context: &str) {
    assert_eq!(resp.status, status, "{context}: status");
    assert_eq!(
        resp.headers
            .get("content-type")
            .and_then(|v| v.to_str().ok()),
        Some("application/json"),
        "{context}: content type"
    );
    let body = resp.json();
    let object = body
        .as_object()
        .unwrap_or_else(|| panic!("{context}: body is not an object: {body}"));
    assert_eq!(object.len(), 1, "{context}: only an error field: {body}");
    let message = object["error"]
        .as_str()
        .unwrap_or_else(|| panic!("{context}: error is not a string: {body}"));
    assert!(!message.is_empty(), "{context}: empty error message");
}

/// GH-677: an extractor rejection on any v1 body route keeps its status (415
/// for a non-JSON content type, 400 for malformed JSON, 422 for a body of the
/// wrong shape, 413 for a body over the limit) and renders as the v1 JSON
/// error body, not axum's plain text.
#[tokio::test]
async fn body_rejections_are_json_on_every_route() {
    let daemon = TestDaemon::start().await;
    let mut c = daemon.connect().await;
    // Over axum's default 2 MiB body limit.
    let oversized = format!("{{\"pad\":\"{}\"}}", "x".repeat(2 * 1024 * 1024 + 1));

    for (method, path) in BODY_ROUTES {
        let path = path.replace("{id}", "no-such-capsule");
        let cases = [
            (Some("text/plain"), "{}", StatusCode::UNSUPPORTED_MEDIA_TYPE),
            (Some("application/json"), "{", StatusCode::BAD_REQUEST),
            (
                Some("application/json"),
                "[]",
                StatusCode::UNPROCESSABLE_ENTITY,
            ),
            (
                Some("application/json"),
                oversized.as_str(),
                StatusCode::PAYLOAD_TOO_LARGE,
            ),
        ];
        for (content_type, body, status) in cases {
            let context = format!("{method} {path} ({content_type:?}, expected {status})");
            for project in [Some(PROJECT_A), None] {
                // A fresh connection per case: the server may close it after
                // refusing an oversized body.
                let mut c = daemon.connect().await;
                let resp = c.send_raw(method, &path, project, content_type, body).await;
                assert_json_rejection(&resp, status, &format!("{context}, project {project:?}"));
            }
        }
    }

    // The 404 for an unknown route and the 405 for a wrong method stay as
    // they were: empty bodies, which `absent_route` in kindling-client relies on.
    let resp = c
        .send_raw("POST", "/v1/no-such-route", Some(PROJECT_A), None, "")
        .await;
    assert_eq!(resp.status, StatusCode::NOT_FOUND);
    assert!(resp.body.is_empty(), "404 body: {:?}", resp.body);
    let resp = c
        .send_raw("GET", "/v1/retrieve", Some(PROJECT_A), None, "")
        .await;
    assert_eq!(resp.status, StatusCode::METHOD_NOT_ALLOWED);
    assert!(resp.body.is_empty(), "405 body: {:?}", resp.body);
}

/// GH-677: a malformed query on `GET /v1/capsules/open` is a 400 with the v1
/// JSON error body, with or without the project header.
#[tokio::test]
async fn query_rejection_is_json() {
    let daemon = TestDaemon::start().await;
    let mut c = daemon.connect().await;
    for project in [Some(PROJECT_A), None] {
        let resp = c
            .send_raw(
                "GET",
                "/v1/capsules/open?sessionId=a&sessionId=b",
                project,
                None,
                "",
            )
            .await;
        assert_json_rejection(
            &resp,
            StatusCode::BAD_REQUEST,
            &format!("duplicate sessionId, project {project:?}"),
        );
    }
}

/// GH-311: retrieval queries are literal text by default, so identifiers with
/// punctuation match. `queryMode: "advanced"` keeps FTS5 syntax, and a
/// malformed advanced query is a 400 with the parse error, not an empty 200.
#[tokio::test]
async fn retrieve_query_modes() {
    let daemon = TestDaemon::start().await;
    let mut c = daemon.connect().await;

    let resp = c
        .send(
            "POST",
            "/v1/observations",
            Some(PROJECT_A),
            Some(json!({
                "kind": "message",
                "content": "edited src/cache.rs in kindling-server",
                "scopeIds": {}
            })),
        )
        .await;
    assert_eq!(resp.status, StatusCode::CREATED);

    for query in ["src/cache.rs", "kindling-server"] {
        let resp = retrieve(&mut c, json!({ "query": query, "scopeIds": {} })).await;
        assert_eq!(resp.status, StatusCode::OK, "literal {query:?}");
        assert_eq!(
            resp.json()["candidates"].as_array().unwrap().len(),
            1,
            "literal {query:?} is the default and should match"
        );
    }

    let resp = retrieve(
        &mut c,
        json!({ "query": "kindl*", "scopeIds": {}, "queryMode": "advanced" }),
    )
    .await;
    assert_eq!(resp.status, StatusCode::OK);
    assert_eq!(resp.json()["candidates"].as_array().unwrap().len(), 1);

    let resp = retrieve(
        &mut c,
        json!({ "query": "AND OR", "scopeIds": {}, "queryMode": "advanced" }),
    )
    .await;
    assert_eq!(resp.status, StatusCode::BAD_REQUEST);
    let error = resp.json()["error"].as_str().unwrap().to_string();
    assert!(
        error.contains("invalid search query"),
        "400 body should carry the parse error: {error}"
    );

    let resp = retrieve(
        &mut c,
        json!({ "query": "q", "scopeIds": {}, "queryMode": "raw" }),
    )
    .await;
    // An unknown mode fails body deserialization, which axum's JSON extractor
    // reports as 422, like any other malformed request body.
    assert_eq!(
        resp.status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "unknown query mode"
    );
}

async fn retrieve(c: &mut support::Client, body: serde_json::Value) -> support::TestResponse {
    c.send("POST", "/v1/retrieve", Some(PROJECT_A), Some(body))
        .await
}
