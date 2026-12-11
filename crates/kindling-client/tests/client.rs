//! Integration tests for `kindling-client` against a real in-process daemon.
//!
//! UDS-specific: `TestDaemon` binds a Unix domain socket, so the whole suite is
//! Unix-only. The platform-agnostic TCP transport (the Windows path) is covered
//! by `tests/tcp.rs`, which runs on every platform.
#![cfg(unix)]

mod support;

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use kindling_client::{
    Client, ClientConfig, ClientError, CloseCapsuleBody, CreatePinBody, PreCompactContextOptions,
    SessionStartContextOptions, Spawner, Transport,
};
use kindling_server::serve;
use kindling_types::{CapsuleType, ObservationInput, ObservationKind, PinTargetType, ScopeIds};
use serde_json::Map;
use support::{schema_version_u32, temp_server_config, TestDaemon};

const PROJECT_A: &str = "/tmp/kindling-client-test/project-a";
const PROJECT_B: &str = "/tmp/kindling-client-test/project-b";

fn message_input(content: &str) -> ObservationInput {
    ObservationInput {
        id: None,
        kind: ObservationKind::Message,
        content: content.to_string(),
        provenance: None,
        ts: None,
        scope_ids: ScopeIds {
            session_id: Some("s1".to_string()),
            ..Default::default()
        },
        redacted: None,
    }
}

/// 1. Warm-call round-trip exercising every method.
#[tokio::test]
async fn warm_call_round_trip_all_methods() {
    let daemon = TestDaemon::start().await;
    let client = daemon.client(PROJECT_A);

    // open_capsule
    let capsule = client
        .open_capsule(
            CapsuleType::Session,
            "round trip",
            ScopeIds {
                session_id: Some("s1".to_string()),
                ..Default::default()
            },
            None,
        )
        .await
        .expect("open capsule");
    assert_eq!(capsule.intent, "round trip");
    assert_eq!(capsule.kind, CapsuleType::Session);

    // append_observation (with project header + capsule attachment)
    let obs = client
        .append_observation(
            message_input("the quick brown fox jumps"),
            Some(capsule.id.clone()),
            None,
        )
        .await
        .expect("append observation")
        .observation;
    assert_eq!(obs.kind, ObservationKind::Message);
    assert_eq!(obs.content, "the quick brown fox jumps");

    // a second, unpinned observation to surface as a candidate
    let obs2 = client
        .append_observation(
            message_input("another brown fox sighting"),
            Some(capsule.id.clone()),
            None,
        )
        .await
        .expect("append observation 2")
        .observation;

    // pin
    let pin = client
        .pin(CreatePinBody {
            target_type: PinTargetType::Observation,
            target_id: obs.id.clone(),
            note: Some("important".to_string()),
            ttl_ms: None,
            scope_ids: Some(ScopeIds {
                session_id: Some("s1".to_string()),
                ..Default::default()
            }),
        })
        .await
        .expect("create pin");
    assert_eq!(pin.target_id, obs.id);

    // retrieve — the unpinned observation surfaces as a candidate, the pinned
    // one under pins
    let result = client
        .retrieve(kindling_types::RetrieveOptions {
            query: "brown fox".to_string(),
            scope_ids: ScopeIds {
                session_id: Some("s1".to_string()),
                ..Default::default()
            },
            token_budget: None,
            max_candidates: None,
            include_redacted: None,
            query_mode: None,
            exclude_session_ids: Vec::new(),
        })
        .await
        .expect("retrieve");
    assert!(
        result
            .pins
            .iter()
            .any(|p| p.pin.id == pin.id && p.target_id() == obs.id),
        "pinned observation should surface in retrieval pins: {result:#?}"
    );
    assert!(
        result.candidates.iter().any(|c| c.entity_id() == obs2.id),
        "unpinned observation should surface as a candidate: {result:#?}"
    );

    // close_capsule
    let closed = client
        .close_capsule(&capsule.id, CloseCapsuleBody::default())
        .await
        .expect("close capsule");
    assert_eq!(closed.status, kindling_types::CapsuleStatus::Closed);

    // unpin
    client.unpin(&pin.id).await.expect("unpin");
}

/// `forget` redacts an observation so it no longer surfaces in retrieval, and a
/// missing id maps to an `Api { status: 404 }`.
#[tokio::test]
async fn forget_redacts_observation() {
    let daemon = TestDaemon::start().await;
    let client = daemon.client(PROJECT_A);

    let obs = client
        .append_observation(message_input("forgettable client needle"), None, None)
        .await
        .expect("append observation")
        .observation;

    // Surfaces before forgetting.
    let before = client
        .retrieve(kindling_types::RetrieveOptions {
            query: "needle".to_string(),
            scope_ids: ScopeIds {
                session_id: Some("s1".to_string()),
                ..Default::default()
            },
            token_budget: None,
            max_candidates: None,
            include_redacted: None,
            query_mode: None,
            exclude_session_ids: Vec::new(),
        })
        .await
        .expect("retrieve before forget");
    assert!(
        before.candidates.iter().any(|c| c.entity_id() == obs.id),
        "observation should surface before forget: {before:#?}"
    );

    // Forget it.
    client.forget(&obs.id).await.expect("forget");

    // No longer surfaces.
    let after = client
        .retrieve(kindling_types::RetrieveOptions {
            query: "needle".to_string(),
            scope_ids: ScopeIds {
                session_id: Some("s1".to_string()),
                ..Default::default()
            },
            token_budget: None,
            max_candidates: None,
            include_redacted: None,
            query_mode: None,
            exclude_session_ids: Vec::new(),
        })
        .await
        .expect("retrieve after forget");
    assert!(
        !after.candidates.iter().any(|c| c.entity_id() == obs.id),
        "redacted observation must not surface after forget: {after:#?}"
    );

    // A missing observation id → Api 404.
    let err = client
        .forget("does-not-exist")
        .await
        .expect_err("forget missing → error");
    match err {
        ClientError::Api { status, message } => {
            assert_eq!(status, 404);
            assert!(!message.is_empty(), "404 message should be surfaced");
        }
        other => panic!("expected Api 404, got {other:?}"),
    }
}

/// Capsule / pin / observation ids with reserved URI characters must round-trip
/// through the path-segment endpoints. Unencoded `/`, `?`, `#`, `&`, `=`,
/// space, `%`, or `+` would change routing or make the request URI ill-formed.
#[tokio::test]
async fn reserved_character_ids_round_trip_through_path_endpoints() {
    let daemon = TestDaemon::start().await;
    let client = daemon.client(PROJECT_A);
    let reserved_id = "a/b?c#d&e=f g%+";

    let mut obs_input = message_input("reserved-id needle");
    obs_input.id = Some(reserved_id.to_string());
    let obs = client
        .append_observation(obs_input, None, None)
        .await
        .expect("append observation with reserved id")
        .observation;
    assert_eq!(obs.id, reserved_id);

    client
        .forget(reserved_id)
        .await
        .expect("forget observation with reserved id");

    let capsule = client
        .open_capsule(
            CapsuleType::PocketflowNode,
            "reserved id close",
            ScopeIds::default(),
            Some(reserved_id.to_string()),
        )
        .await
        .expect("open capsule with reserved id");
    assert_eq!(capsule.id, reserved_id);

    let closed = client
        .close_capsule(reserved_id, CloseCapsuleBody::default())
        .await
        .expect("close capsule with reserved id");
    assert_eq!(closed.status, kindling_types::CapsuleStatus::Closed);
    assert_eq!(closed.id, reserved_id);

    // Pin ids are generated, but unpin still interpolates the caller-supplied
    // id into the path. A missing reserved id must reach the daemon (404/500
    // from the store) rather than fail as an ill-formed URI.
    let err = client
        .unpin(reserved_id)
        .await
        .expect_err("unpin missing reserved id → error");
    match err {
        ClientError::Api { status, message } => {
            assert!(
                status == 404 || status == 500,
                "expected a routed API error, got {status}: {message}"
            );
            assert!(
                message.contains(reserved_id),
                "daemon should see the decoded id, got {message:?}"
            );
        }
        other => panic!("expected Api error after encoding, got {other:?}"),
    }
}

/// 2a. health() returns the daemon's schema version and capability block.
#[tokio::test]
async fn health_reports_schema_version() {
    let daemon = TestDaemon::start().await;
    let client = daemon.client(PROJECT_A);

    let health = client.health().await.expect("health");
    assert_eq!(health.schema_version, schema_version_u32());
    assert!(!health.version.is_empty());
    assert_eq!(health.supported_kinds.len(), 9);
    assert_eq!(health.supported_kinds[0], "tool_call");
    assert_eq!(health.supported_kinds[8], "node_error");
    assert!(!health.storage_path.is_empty());
    assert_eq!(health.kind_registry.len(), 9);
    for entry in &health.kind_registry {
        assert!(!entry.required_fields.is_empty());
    }

    // Emit the captured response shape for launch-verification evidence.
    let captured = serde_json::json!({
        "version": health.version,
        "schemaVersion": health.schema_version,
        "supportedKinds": health.supported_kinds,
        "storagePath": health.storage_path,
        "kindRegistry": health.kind_registry,
        "projects": health.projects,
    });
    eprintln!(
        "HEALTH_CAPABILITY_RESPONSE={}",
        serde_json::to_string_pretty(&captured).expect("serialize health")
    );
}

/// 2b. A wrong expected schema version yields SchemaMismatch.
#[tokio::test]
async fn health_schema_mismatch() {
    let daemon = TestDaemon::start().await;
    let actual = schema_version_u32();
    let wrong = actual + 999;
    let client = daemon.client_with_schema(PROJECT_A, wrong);

    let err = client.health().await.expect_err("should mismatch");
    match err {
        ClientError::SchemaMismatch {
            expected,
            actual: got,
        } => {
            assert_eq!(expected, wrong);
            assert_eq!(got, actual);
        }
        other => panic!("expected SchemaMismatch, got {other:?}"),
    }
}

/// 3. Cold-spawn: socket does not exist initially; the spawner starts the
/// daemon on demand; the first call triggers spawn → poll → connect. Measures
/// cold-spawn latency.
#[tokio::test]
async fn cold_spawn_starts_daemon() {
    // Build a server config whose socket does NOT exist yet.
    let (config, _home, socket_path) = temp_server_config();
    // Hold the temp dir alive for the duration of the test.

    // The spawner starts the in-process daemon exactly when invoked.
    let spawned = Arc::new(AtomicBool::new(false));
    let spawned_flag = Arc::clone(&spawned);
    let config_for_spawn = config.clone();
    let spawner = Spawner::custom(move || {
        spawned_flag.store(true, Ordering::SeqCst);
        let cfg = config_for_spawn.clone();
        tokio::spawn(async move { serve(cfg).await });
        Ok(())
    });

    let client = Client::with_config(ClientConfig {
        socket_path: socket_path.clone(),
        port_path: socket_path.with_extension("port"),
        project_root: PROJECT_A.to_string(),
        expected_schema_version: schema_version_u32(),
        connect_timeout: Duration::from_secs(1),
        poll_interval: Duration::from_millis(5),
        spawn: spawner,
        transport: Transport::Uds,
        spawn_log_path: None,
    });

    assert!(!socket_path.exists(), "socket must not pre-exist");

    let start = Instant::now();
    // First call must trigger spawn, poll, connect, and succeed.
    let health = client.health().await.expect("cold-spawn health");
    let elapsed = start.elapsed();

    assert!(spawned.load(Ordering::SeqCst), "spawner should have run");
    assert_eq!(health.schema_version, schema_version_u32());
    // Generous bound; APS target is <100ms on a dev machine.
    assert!(
        elapsed < Duration::from_secs(1),
        "cold-spawn latency {elapsed:?} exceeded 1s"
    );
    eprintln!("cold-spawn latency: {elapsed:?}");

    // A follow-up data call should also succeed against the now-running daemon.
    let _ = client
        .open_capsule(
            CapsuleType::Session,
            "after cold spawn",
            ScopeIds::default(),
            None,
        )
        .await
        .expect("post-spawn open capsule");
}

/// 4. Connection refused without a binary: a nonexistent socket plus a spawner
/// that fails → ClientError::Unavailable within the budget, never a hang.
#[tokio::test]
async fn refused_without_binary_is_unavailable() {
    let dir = tempfile::tempdir().unwrap();
    let socket_path: PathBuf = dir.path().join("nonexistent.sock");

    let client = Client::with_config(ClientConfig {
        socket_path: socket_path.clone(),
        port_path: dir.path().join("nonexistent.port"),
        project_root: PROJECT_A.to_string(),
        expected_schema_version: schema_version_u32(),
        connect_timeout: Duration::from_millis(200),
        poll_interval: Duration::from_millis(10),
        // Spawner that fails like a missing binary would (ENOENT on `kindling`).
        spawn: Spawner::custom(|| {
            Err(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "kindling binary not found",
            ))
        }),
        transport: Transport::Uds,
        spawn_log_path: None,
    });

    // Wrap in a timeout so a hang fails the test rather than blocking forever.
    let result = tokio::time::timeout(Duration::from_secs(3), client.health()).await;
    let outcome = result.expect("call must not hang");
    match outcome {
        Err(ClientError::Unavailable(msg)) => {
            assert!(
                msg.contains("spawn") || msg.contains("not found"),
                "message should explain the failure: {msg}"
            );
        }
        other => panic!("expected Unavailable, got {other:?}"),
    }
}

/// Spawn failures append a timestamped diagnostic line to the configured spawn log.
#[tokio::test]
async fn spawn_failure_writes_spawn_log() {
    let dir = tempfile::tempdir().unwrap();
    let socket_path: PathBuf = dir.path().join("nonexistent.sock");
    let log_path = dir.path().join("spawn.log");

    let client = Client::with_config(ClientConfig {
        socket_path: socket_path.clone(),
        port_path: dir.path().join("nonexistent.port"),
        project_root: PROJECT_A.to_string(),
        expected_schema_version: schema_version_u32(),
        connect_timeout: Duration::from_millis(200),
        poll_interval: Duration::from_millis(10),
        spawn: Spawner::custom(|| {
            Err(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "kindling binary not found (test)",
            ))
        }),
        transport: Transport::Uds,
        spawn_log_path: Some(log_path.clone()),
    });

    let _ = client.health().await;

    // The log write is detached from the call so a slow log filesystem
    // cannot hold it. Wait for a complete, newline-terminated line rather
    // than assuming the write is synchronous: the file can exist before
    // the line has been flushed.
    let mut log = String::new();
    for _ in 0..200 {
        if let Ok(contents) = std::fs::read_to_string(&log_path) {
            if contents.contains('\n') {
                log = contents;
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(!log.is_empty(), "spawn log line was not written within 2s");
    assert!(
        log.contains("failed to spawn kindling daemon"),
        "log should describe spawn failure: {log}"
    );
    assert!(
        log.contains("kindling binary not found"),
        "log should include underlying error: {log}"
    );
    assert!(
        log.starts_with('['),
        "log line should be timestamped: {log}"
    );
}

/// 5. API error mapping: closing a nonexistent capsule → Api { status: 404 }.
#[tokio::test]
async fn api_error_mapping_404() {
    let daemon = TestDaemon::start().await;
    let client = daemon.client(PROJECT_A);

    let err = client
        .close_capsule("does-not-exist", CloseCapsuleBody::default())
        .await
        .expect_err("should be 404");
    match err {
        ClientError::Api { status, message } => {
            assert_eq!(status, 404);
            assert!(!message.is_empty(), "404 message should be surfaced");
        }
        other => panic!("expected Api 404, got {other:?}"),
    }
}

/// `get_open_capsule` returns `None` before a capsule is open, then resolves
/// the open session capsule once one exists.
#[tokio::test]
async fn get_open_capsule_resolves_session_capsule() {
    let daemon = TestDaemon::start().await;
    let client = daemon.client(PROJECT_A);

    // No open capsule yet → None.
    let none = client
        .get_open_capsule("sess-x")
        .await
        .expect("get_open_capsule before open");
    assert!(none.is_none(), "no capsule open yet → None");

    // Open a session capsule.
    let opened = client
        .open_capsule(
            CapsuleType::Session,
            "resolve me",
            ScopeIds {
                session_id: Some("sess-x".to_string()),
                ..Default::default()
            },
            None,
        )
        .await
        .expect("open capsule");

    // Now it resolves.
    let found = client
        .get_open_capsule("sess-x")
        .await
        .expect("get_open_capsule after open")
        .expect("capsule should be open");
    assert_eq!(found.id, opened.id);
    assert_eq!(found.scope_ids.session_id.as_deref(), Some("sess-x"));

    // A different session id resolves to None.
    let other = client
        .get_open_capsule("nope")
        .await
        .expect("get_open_capsule other session");
    assert!(other.is_none(), "different session → None");
}

/// 5b. A 400 (empty intent) also maps to Api with a surfaced message.
#[tokio::test]
async fn api_error_mapping_400() {
    let daemon = TestDaemon::start().await;
    let client = daemon.client(PROJECT_A);

    let err = client
        .open_capsule(CapsuleType::PocketflowNode, "", ScopeIds::default(), None)
        .await
        .expect_err("empty intent should be 400");
    match err {
        ClientError::Api { status, message } => {
            assert_eq!(status, 400);
            assert!(!message.is_empty());
        }
        other => panic!("expected Api 400, got {other:?}"),
    }
}

/// 6. Per-project isolation via two clients on the same daemon.
#[tokio::test]
async fn per_project_isolation_via_client() {
    let daemon = TestDaemon::start().await;
    let client_a = daemon.client(PROJECT_A);
    let client_b = daemon.client(PROJECT_B);

    let mut input = message_input("secret alpha content");
    input.scope_ids = ScopeIds::default();
    client_a
        .append_observation(input, None, None)
        .await
        .expect("write under A");

    // Project B must not see A's data.
    let res_b = client_b
        .retrieve(kindling_types::RetrieveOptions {
            query: "alpha".to_string(),
            scope_ids: ScopeIds::default(),
            token_budget: None,
            max_candidates: None,
            include_redacted: None,
            query_mode: None,
            exclude_session_ids: Vec::new(),
        })
        .await
        .expect("retrieve under B");
    assert!(
        res_b.candidates.is_empty(),
        "project B must not see project A's data: {:#?}",
        res_b.candidates
    );

    // Project A sees its own data.
    let res_a = client_a
        .retrieve(kindling_types::RetrieveOptions {
            query: "alpha".to_string(),
            scope_ids: ScopeIds::default(),
            token_budget: None,
            max_candidates: None,
            include_redacted: None,
            query_mode: None,
            exclude_session_ids: Vec::new(),
        })
        .await
        .expect("retrieve under A");
    assert!(
        !res_a.candidates.is_empty(),
        "project A should see its own data"
    );
}

/// Sanity: provenance survives the round trip (object metadata preserved).
#[tokio::test]
async fn observation_provenance_round_trips() {
    let daemon = TestDaemon::start().await;
    let client = daemon.client(PROJECT_A);

    let mut prov = Map::new();
    prov.insert("tool".to_string(), serde_json::json!("bash"));
    let input = ObservationInput {
        id: None,
        kind: ObservationKind::ToolCall,
        content: "ls -la".to_string(),
        provenance: Some(prov),
        ts: None,
        scope_ids: ScopeIds::default(),
        redacted: None,
    };
    let obs = client
        .append_observation(input, None, None)
        .await
        .expect("append")
        .observation;
    assert_eq!(
        obs.provenance.get("tool").unwrap(),
        &serde_json::json!("bash")
    );
}

/// SessionStart context: writes scoped observations + a pin, then asserts the
/// daemon returns formatted markdown. The client derives the repo scope from its
/// project root, so observations must carry `repoId == PROJECT_A`.
#[tokio::test]
async fn session_start_context_returns_markdown() {
    let daemon = TestDaemon::start().await;
    let client = daemon.client(PROJECT_A);

    let repo_scope = ScopeIds {
        repo_id: Some(PROJECT_A.to_string()),
        ..Default::default()
    };
    let scoped = |content: &str| ObservationInput {
        id: None,
        kind: ObservationKind::Message,
        content: content.to_string(),
        provenance: None,
        ts: None,
        scope_ids: repo_scope.clone(),
        redacted: None,
    };

    let obs = client
        .append_observation(scoped("investigated the parser bug"), None, None)
        .await
        .expect("append")
        .observation;
    client
        .pin(CreatePinBody {
            target_type: PinTargetType::Observation,
            target_id: obs.id.clone(),
            note: Some("parser".to_string()),
            ttl_ms: None,
            scope_ids: Some(repo_scope.clone()),
        })
        .await
        .expect("pin");

    let ctx = client
        .session_start_context(Some(5))
        .await
        .expect("session start context")
        .expect("some context");

    assert!(ctx.starts_with("# Prior Context (from Kindling)"), "{ctx}");
    assert!(ctx.contains("## Pinned Items"), "{ctx}");
    assert!(
        ctx.contains("- **parser**: investigated the parser bug"),
        "{ctx}"
    );
    assert!(ctx.contains("## Recent Activity"), "{ctx}");
    assert!(
        ctx.contains("message: investigated the parser bug"),
        "{ctx}"
    );
}

/// `source` `compact`/`resume` appends the latest summary to the one
/// session-start block; other sources and the plain call do not.
#[tokio::test]
async fn session_start_context_with_source_adds_the_summary() {
    let daemon = TestDaemon::start().await;
    let client = daemon.client(PROJECT_A);
    let repo_scope = ScopeIds {
        repo_id: Some(PROJECT_A.to_string()),
        ..Default::default()
    };

    let capsule = client
        .open_capsule(
            CapsuleType::PocketflowNode,
            "work",
            repo_scope.clone(),
            None,
        )
        .await
        .expect("open");
    client
        .close_capsule(
            &capsule.id,
            CloseCapsuleBody {
                generate_summary: Some(true),
                summary_content: Some("delivered the change".to_string()),
                confidence: Some(0.9),
            },
        )
        .await
        .expect("close");
    let obs = client
        .append_observation(
            ObservationInput {
                scope_ids: repo_scope.clone(),
                ..message_input("investigated the parser bug")
            },
            None,
            None,
        )
        .await
        .expect("append")
        .observation;
    client
        .pin(CreatePinBody {
            target_type: PinTargetType::Observation,
            target_id: obs.id.clone(),
            note: Some("parser".to_string()),
            ttl_ms: None,
            scope_ids: Some(repo_scope.clone()),
        })
        .await
        .expect("pin");

    let plain = client
        .session_start_context(Some(5))
        .await
        .expect("plain")
        .expect("some context");
    assert!(!plain.contains("## Session Summary"), "{plain}");

    let defaults = client
        .session_start_context_with(&SessionStartContextOptions::default().max_results(5))
        .await
        .expect("defaults");
    assert_eq!(defaults.as_deref(), Some(plain.as_str()));

    let startup = client
        .session_start_context_with(
            &SessionStartContextOptions::default()
                .max_results(5)
                .source("startup"),
        )
        .await
        .expect("startup");
    assert_eq!(startup.as_deref(), Some(plain.as_str()));

    let expected = format!("{plain}\n## Session Summary\ndelivered the change");
    for source in ["compact", "resume"] {
        let combined = client
            .session_start_context_with(
                &SessionStartContextOptions::default()
                    .max_results(5)
                    .source(source),
            )
            .await
            .expect("combined");
        assert_eq!(combined.as_deref(), Some(expected.as_str()), "{source}");
    }
}

/// SessionStart context with no data → `None`.
#[tokio::test]
async fn session_start_context_none_when_empty() {
    let daemon = TestDaemon::start().await;
    // A fresh project with nothing written.
    let client = daemon.client("/tmp/kindling-client-test/empty-ss");
    let ctx = client.session_start_context(None).await.expect("call ok");
    assert!(ctx.is_none(), "expected None, got {ctx:?}");
}

/// PreCompact context: a closed capsule with a summary + a pin yields markdown.
#[tokio::test]
async fn pre_compact_context_returns_markdown() {
    let daemon = TestDaemon::start().await;
    let client = daemon.client(PROJECT_B);

    let repo_scope = ScopeIds {
        repo_id: Some(PROJECT_B.to_string()),
        ..Default::default()
    };

    // Open a repo-scoped capsule, close with a summary.
    let capsule = client
        .open_capsule(
            CapsuleType::PocketflowNode,
            "do work",
            repo_scope.clone(),
            None,
        )
        .await
        .expect("open");
    client
        .close_capsule(
            &capsule.id,
            CloseCapsuleBody {
                generate_summary: Some(true),
                summary_content: Some("delivered the change".to_string()),
                confidence: Some(0.9),
            },
        )
        .await
        .expect("close");

    let ctx = client
        .pre_compact_context()
        .await
        .expect("pre compact context")
        .expect("some context");

    // No top-level Prior Context header on PreCompact.
    assert!(!ctx.contains("# Prior Context"), "{ctx}");
    assert!(ctx.contains("## Session Summary"), "{ctx}");
    assert!(ctx.contains("delivered the change"), "{ctx}");
}

/// PreCompact context with no data → `None`.
#[tokio::test]
async fn pre_compact_context_none_when_empty() {
    let daemon = TestDaemon::start().await;
    let client = daemon.client("/tmp/kindling-client-test/empty-pc");
    let ctx = client.pre_compact_context().await.expect("call ok");
    assert!(ctx.is_none(), "expected None, got {ctx:?}");
}

/// Append a message scoped to `repo_id` and pin it with the same scope.
async fn seed_pinned_message(client: &Client, content: &str, note: &str, repo_id: &str) {
    let scope = ScopeIds {
        repo_id: Some(repo_id.to_string()),
        ..Default::default()
    };
    let obs = client
        .append_observation(
            ObservationInput {
                id: None,
                kind: ObservationKind::Message,
                content: content.to_string(),
                provenance: None,
                ts: None,
                scope_ids: scope.clone(),
                redacted: None,
            },
            None,
            None,
        )
        .await
        .expect("append")
        .observation;
    client
        .pin(CreatePinBody {
            target_type: PinTargetType::Observation,
            target_id: obs.id,
            note: Some(note.to_string()),
            ttl_ms: None,
            scope_ids: Some(scope),
        })
        .await
        .expect("pin");
}

/// An explicit empty scope reads the whole project database, whatever `repoId`
/// its rows carry; the default (and `session_start_context`) still filters on
/// `{ repoId: <project root> }` (#343).
#[tokio::test]
async fn session_start_context_with_an_empty_scope_reads_the_whole_project() {
    let daemon = TestDaemon::start().await;
    let client = daemon.client(PROJECT_A);
    let subdir = format!("{PROJECT_A}/sub");
    seed_pinned_message(&client, "root marker", "root", PROJECT_A).await;
    seed_pinned_message(&client, "subdir marker", "sub", &subdir).await;

    let default = client
        .session_start_context(Some(5))
        .await
        .expect("call ok")
        .expect("some context");
    assert!(default.contains("root marker"), "{default}");
    assert!(!default.contains("subdir marker"), "{default}");
    let default_with = client
        .session_start_context_with(&SessionStartContextOptions::default().max_results(5))
        .await
        .expect("call ok");
    assert_eq!(default_with.as_deref(), Some(default.as_str()));

    let unscoped = client
        .session_start_context_with(
            &SessionStartContextOptions::default()
                .max_results(5)
                .scope_ids(ScopeIds::default()),
        )
        .await
        .expect("call ok")
        .expect("some context");
    assert!(unscoped.contains("- **root**: root marker"), "{unscoped}");
    assert!(unscoped.contains("- **sub**: subdir marker"), "{unscoped}");

    // An explicit scope is sent as given.
    let subdir_only = client
        .session_start_context_with(&SessionStartContextOptions::default().scope_ids(ScopeIds {
            repo_id: Some(subdir.clone()),
            ..Default::default()
        }))
        .await
        .expect("call ok")
        .expect("some context");
    assert!(subdir_only.contains("subdir marker"), "{subdir_only}");
    assert!(!subdir_only.contains("root marker"), "{subdir_only}");
}

/// The same for pre-compact context: pins and the latest summary.
#[tokio::test]
async fn pre_compact_context_with_an_empty_scope_reads_the_whole_project() {
    let daemon = TestDaemon::start().await;
    let client = daemon.client(PROJECT_B);
    let subdir = format!("{PROJECT_B}/sub");
    seed_pinned_message(&client, "subdir marker", "sub", &subdir).await;
    let capsule = client
        .open_capsule(
            CapsuleType::PocketflowNode,
            "subdir work",
            ScopeIds {
                repo_id: Some(subdir.clone()),
                ..Default::default()
            },
            None,
        )
        .await
        .expect("open");
    client
        .close_capsule(
            &capsule.id,
            CloseCapsuleBody {
                generate_summary: Some(true),
                summary_content: Some("subdir summary".to_string()),
                confidence: Some(0.9),
            },
        )
        .await
        .expect("close");

    let default = client.pre_compact_context().await.expect("call ok");
    assert_eq!(default, None, "the default scope is the project root");
    let default_with = client
        .pre_compact_context_with(&PreCompactContextOptions::default())
        .await
        .expect("call ok");
    assert_eq!(default_with, None);

    let unscoped = client
        .pre_compact_context_with(
            &PreCompactContextOptions::default().scope_ids(ScopeIds::default()),
        )
        .await
        .expect("call ok")
        .expect("some context");
    assert!(unscoped.contains("- **sub**: subdir marker"), "{unscoped}");
    assert!(unscoped.contains("subdir summary"), "{unscoped}");
}

// ---- small helpers on the retrieval result for terse assertions -------------

trait PinResultExt {
    fn target_id(&self) -> kindling_types::Id;
}
impl PinResultExt for kindling_types::PinResult {
    fn target_id(&self) -> kindling_types::Id {
        entity_id(&self.target)
    }
}

trait CandidateExt {
    fn entity_id(&self) -> kindling_types::Id;
}
impl CandidateExt for kindling_types::CandidateResult {
    fn entity_id(&self) -> kindling_types::Id {
        entity_id(&self.entity)
    }
}

fn entity_id(e: &kindling_types::RetrievedEntity) -> kindling_types::Id {
    match e {
        kindling_types::RetrievedEntity::Observation(o) => o.id.clone(),
        kindling_types::RetrievedEntity::Summary(s) => s.id.clone(),
    }
}

// ===== list_observations (KINTEG-003) =====

fn command_input(id: &str, ts: i64) -> ObservationInput {
    ObservationInput {
        id: Some(id.to_string()),
        kind: ObservationKind::Command,
        content: format!("command {id}"),
        provenance: None,
        ts: Some(ts),
        scope_ids: ScopeIds {
            session_id: Some("s1".to_string()),
            ..Default::default()
        },
        redacted: None,
    }
}

#[tokio::test]
async fn list_observations_round_trips_filters_and_paginates() {
    let daemon = TestDaemon::start().await;
    let client = daemon.client(PROJECT_A);

    for (id, ts) in [("c1", 1000), ("c2", 2000), ("c3", 3000)] {
        client
            .append_observation(command_input(id, ts), None, None)
            .await
            .unwrap();
    }
    // A non-command in the same project DB must never appear in the results.
    client
        .append_observation(message_input("not a command"), None, None)
        .await
        .unwrap();

    let base = kindling_client::ListObservationsRequest {
        scope_ids: ScopeIds::default(),
        kinds: vec![ObservationKind::Command],
        since: None,
        until: None,
        limit: Some(2),
        cursor: None,
        include_redacted: None,
    };

    // Page 1: two commands, (ts ASC), with a next cursor.
    let page1 = client.list_observations(base.clone()).await.unwrap();
    assert_eq!(
        page1
            .observations
            .iter()
            .map(|o| o.id.as_str())
            .collect::<Vec<_>>(),
        vec!["c1", "c2"]
    );
    assert!(page1
        .observations
        .iter()
        .all(|o| o.kind == ObservationKind::Command));
    let cursor = page1.next_cursor.clone().expect("more rows remain");

    // Page 2: the last command, enumeration complete (no next cursor).
    let page2 = client
        .list_observations(kindling_client::ListObservationsRequest {
            cursor: Some(cursor),
            ..base.clone()
        })
        .await
        .unwrap();
    assert_eq!(
        page2
            .observations
            .iter()
            .map(|o| o.id.as_str())
            .collect::<Vec<_>>(),
        vec!["c3"]
    );
    assert!(page2.next_cursor.is_none(), "no further pages");
}

#[tokio::test]
async fn list_observations_rejects_malformed_cursor() {
    let daemon = TestDaemon::start().await;
    let client = daemon.client(PROJECT_A);

    let err = client
        .list_observations(kindling_client::ListObservationsRequest {
            scope_ids: ScopeIds::default(),
            kinds: vec![],
            since: None,
            until: None,
            limit: None,
            cursor: Some("!!! not a real cursor !!!".to_string()),
            include_redacted: None,
        })
        .await
        .unwrap_err();

    match err {
        ClientError::Api { status, .. } => assert_eq!(status, 400),
        other => panic!("expected a 400 Api error, got {other:?}"),
    }
}

/// A project-root that is empty or contains NUL cannot be a valid project path
/// and must fail locally before connect or spooling.
#[tokio::test]
async fn invalid_project_header_is_invalid_request() {
    let daemon = TestDaemon::start().await;
    for bad in ["", "/tmp/kindling-client-test/project\0with-nul"] {
        let client = daemon.client(bad);
        let err = client
            .append_observation(message_input("must not send"), None, None)
            .await
            .expect_err("invalid header must fail locally");
        match err {
            ClientError::InvalidRequest(msg) => {
                assert!(
                    msg.contains("x-kindling-project"),
                    "expected header name in the error, got {msg:?}"
                );
            }
            other => panic!("expected InvalidRequest for {bad:?}, got {other:?}"),
        }
    }
}

#[tokio::test]
async fn distinct_project_roots_with_whitespace_unicode_or_control_bytes_isolate_databases() {
    use std::collections::BTreeSet;

    let daemon = TestDaemon::start().await;
    let roots = [
        "/tmp/kindling-client-test/proj",
        "/tmp/kindling-client-test/proj ",
        "/tmp/kindling-client-test/proj\t",
        "/tmp/kindling-client-test/proj\u{00a0}",
        "/tmp/kindling-client-test/proj\r",
        "/tmp/kindling-client-test/proj\n",
        "/tmp/kindling-client-test/ümlaut-日本語",
    ];

    let mut expected_ids = BTreeSet::new();
    for (idx, root) in roots.iter().enumerate() {
        let marker = format!("isolatedneedle slot{idx}");
        let client = daemon.client(root);
        client
            .append_observation(message_input(&marker), None, None)
            .await
            .unwrap_or_else(|e| panic!("append failed for {root:?}: {e:?}"));
        assert!(
            kindling_store::project_db_path(&daemon.kindling_home, root).exists(),
            "daemon did not route {root:?} to its store project_db_path"
        );
        assert!(expected_ids.insert(kindling_store::project_id(root)));
    }

    for (idx, root) in roots.iter().enumerate() {
        let client = daemon.client(root);
        let result = client
            .retrieve(kindling_types::RetrieveOptions {
                query: "isolatedneedle".to_string(),
                ..Default::default()
            })
            .await
            .unwrap_or_else(|e| panic!("retrieve failed for {root:?}: {e:?}"));
        assert_eq!(
            result.candidates.len(),
            1,
            "project {root:?} collided with another project database: {:?}",
            result.candidates
        );
        match &result.candidates[0].entity {
            kindling_types::RetrievedEntity::Observation(obs) => {
                assert_eq!(
                    obs.content,
                    format!("isolatedneedle slot{idx}"),
                    "root {root:?}"
                );
            }
            other => panic!("expected observation for {root:?}, got {other:?}"),
        }
    }

    let health = daemon.client(roots[0]).health().await.unwrap();
    let actual_ids: BTreeSet<String> = health.projects.into_iter().collect();
    assert_eq!(actual_ids, expected_ids);
}

/// GH-347: `exclude_session_ids` travels in the `POST /v1/retrieve` body and
/// the daemon leaves those sessions out of the candidates.
#[tokio::test]
async fn retrieve_excludes_sessions_over_the_daemon() {
    let daemon = TestDaemon::start().await;
    let client = daemon.client(PROJECT_A);
    let mut ids = Vec::new();
    for session in ["current", "old-session"] {
        let mut input = message_input(&format!("parser error note from {session}"));
        input.scope_ids.session_id = Some(session.to_string());
        let obs = client
            .append_observation(input, None, None)
            .await
            .expect("append observation")
            .observation;
        ids.push(obs.id);
    }
    let options = |exclude: Vec<String>| kindling_types::RetrieveOptions {
        query: "parser error".to_string(),
        scope_ids: ScopeIds::default(),
        token_budget: None,
        max_candidates: None,
        include_redacted: None,
        query_mode: None,
        exclude_session_ids: exclude,
    };

    let all = client
        .retrieve(options(Vec::new()))
        .await
        .expect("retrieve");
    let mut all_ids: Vec<String> = all.candidates.iter().map(|c| c.entity_id()).collect();
    all_ids.sort();
    let mut expected = ids.clone();
    expected.sort();
    assert_eq!(all_ids, expected);

    let prior = client
        .retrieve(options(vec!["current".to_string()]))
        .await
        .expect("retrieve excluding current");
    let prior_ids: Vec<String> = prior.candidates.iter().map(|c| c.entity_id()).collect();
    assert_eq!(prior_ids, vec![ids[1].clone()]);
}
