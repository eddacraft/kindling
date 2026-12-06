use std::path::Path;
use std::time::Duration;

use kindling_client::{
    AppendEventError, Client, ClientConfig, CommitFailure, ConflictKind, GenericEvent,
    GenericEventLookup, GenericEventOptions, LookupEventError, RejectReason, ScopeIds, Spawner,
    Transport, EXPECTED_SCHEMA_VERSION,
};
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

const PROJECT: &str = "/tmp/kindling-client-test/generic-events";

fn event() -> GenericEvent {
    GenericEvent {
        envelope_version: 1,
        schema_name: "example.audit".into(),
        schema_version: 1,
        key: "run/entry".into(),
        scope_ids: ScopeIds::default(),
        payload: b"test payload".to_vec(),
    }
}

fn client(dir: &Path) -> Client {
    Client::with_config(ClientConfig {
        socket_path: dir.join("unused.sock"),
        port_path: dir.join("kindling.port"),
        project_root: PROJECT.into(),
        expected_schema_version: EXPECTED_SCHEMA_VERSION,
        connect_timeout: Duration::from_secs(1),
        poll_interval: Duration::from_millis(10),
        spawn: Spawner::custom(|| Err(std::io::Error::other("daemon is offline"))),
        transport: Transport::Tcp,
        spawn_log_path: None,
    })
}

async fn listener(dir: &Path) -> TcpListener {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let port = listener.local_addr().unwrap().port();
    std::fs::write(dir.join("kindling.port"), port.to_string()).unwrap();
    listener
}

/// Read exactly one request, including its body. Closing the connection after
/// this helper returns is an unambiguous failure after the send boundary.
async fn request(listener: &TcpListener) -> (TcpStream, String, Vec<u8>) {
    tokio::time::timeout(Duration::from_secs(5), read_request(listener))
        .await
        .expect("timed out waiting for the client request")
}

async fn read_request(listener: &TcpListener) -> (TcpStream, String, Vec<u8>) {
    let (mut stream, _) = listener.accept().await.unwrap();
    let mut bytes = Vec::new();
    let mut buf = [0u8; 4096];
    let head_len = loop {
        let size = stream.read(&mut buf).await.unwrap();
        assert_ne!(size, 0, "client closed before sending the header");
        bytes.extend_from_slice(&buf[..size]);
        if let Some(pos) = bytes.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos + 4;
        }
    };
    let header = std::str::from_utf8(&bytes[..head_len]).unwrap().to_owned();
    let body_len: usize = header
        .lines()
        .find_map(|line| {
            let (name, value) = line.split_once(':')?;
            name.eq_ignore_ascii_case("content-length")
                .then(|| value.trim())
        })
        .unwrap_or("0")
        .parse()
        .unwrap();
    let mut body = bytes.split_off(head_len);
    while body.len() < body_len {
        let size = stream.read(&mut buf).await.unwrap();
        assert_ne!(size, 0, "client closed before sending the body");
        body.extend_from_slice(&buf[..size]);
    }
    (stream, header, body)
}

async fn reply(mut stream: TcpStream, status: u16, body: &str) {
    let response = format!(
        "HTTP/1.1 {status} Test\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(response.as_bytes()).await.unwrap();
}

async fn assert_no_request(listener: &TcpListener) {
    assert!(
        tokio::time::timeout(Duration::from_millis(50), listener.accept())
            .await
            .is_err(),
        "unexpected extra request"
    );
}

fn receipt() -> Value {
    json!({
        "eventId": "event-1",
        "envelopeVersion": 1,
        "schemaName": "example.audit",
        "schemaVersion": 1,
        "key": "run/entry",
        "scope": {"projectId": "000000000000"},
        "digest": "sha256:example",
        "committedAt": 1,
    })
}

#[tokio::test]
async fn no_connection_means_unavailable() {
    let dir = tempfile::tempdir().unwrap();
    let client = client(dir.path());
    let opts = GenericEventOptions::default();
    let result = client.append_generic_event(&event(), &opts).await;
    assert!(matches!(result, Err(AppendEventError::Unavailable { .. })));
    let result = client
        .lookup_generic_event("example.audit", "run/entry", &opts)
        .await;
    assert!(matches!(result, Err(LookupEventError::Unavailable { .. })));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn deadline_while_spawning_is_unavailable_and_never_sends() {
    let dir = tempfile::tempdir().unwrap();
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let mut config = client(dir.path()).config().clone();
    let port_path = config.port_path.clone();
    let (started, mut started_rx) = tokio::sync::mpsc::unbounded_channel();
    let (finished, mut finished_rx) = tokio::sync::mpsc::unbounded_channel();
    let (release, release_rx) = std::sync::mpsc::channel();
    let release_rx = std::sync::Mutex::new(release_rx);
    config.spawn = Spawner::custom(move || {
        started.send(()).unwrap();
        release_rx
            .lock()
            .unwrap()
            .recv_timeout(Duration::from_secs(10))
            .map_err(std::io::Error::other)?;
        std::fs::write(&port_path, port.to_string())?;
        finished.send(()).unwrap();
        Ok(())
    });

    let mut append = tokio::spawn(async move {
        let opts = GenericEventOptions::default().with_attempt_timeout(Duration::from_millis(500));
        Client::with_config(config)
            .append_generic_event(&event(), &opts)
            .await
    });
    let guard = Duration::from_secs(4);
    assert_eq!(
        tokio::time::timeout(guard, started_rx.recv())
            .await
            .unwrap(),
        Some(())
    );
    // Do not release the setup until the caller has returned. The guard keeps
    // a regression from deadlocking the test without relying on a tight time
    // comparison on a busy CI runner.
    let result = tokio::time::timeout(guard, &mut append).await;
    release.send(()).unwrap();
    assert_eq!(
        tokio::time::timeout(guard, finished_rx.recv())
            .await
            .unwrap(),
        Some(())
    );
    assert!(matches!(
        result.expect("keyed request waited for the spawner").unwrap(),
        Err(AppendEventError::Unavailable { message }) if message == "attempt timed out"
    ));
    assert_no_request(&listener).await;
}

#[tokio::test]
async fn drop_after_send_replays_identical_bytes_and_returns_receipt() {
    let dir = tempfile::tempdir().unwrap();
    let listener = listener(dir.path()).await;
    let replay = receipt();
    let server = tokio::spawn(async move {
        let (stream, head, original) = request(&listener).await;
        assert!(head.starts_with("POST /v1/generic-events HTTP/1.1"));
        assert!(head.contains(&format!("x-kindling-project: {PROJECT}")));
        drop(stream);
        let (stream, _, retried) = request(&listener).await;
        assert_eq!(retried, original);
        reply(stream, 200, &replay.to_string()).await;
        assert_no_request(&listener).await;
    });

    let result = client(dir.path())
        .append_generic_event(&event(), &GenericEventOptions::default())
        .await
        .unwrap();
    assert_eq!(result.event_id, "event-1");
    server.await.unwrap();
}

#[tokio::test]
async fn non_receipt_non_conflict_recovery_results_are_indeterminate() {
    let dir = tempfile::tempdir().unwrap();
    let listener = listener(dir.path()).await;
    let statuses = [404, 413, 401, 409, 503, 507, 500];
    let server = tokio::spawn(async move {
        for status in statuses {
            let (stream, _, original) = request(&listener).await;
            reply(stream, 500, r#"{"code":"commit_indeterminate"}"#).await;
            let (stream, _, retried) = request(&listener).await;
            assert_eq!(retried, original);
            reply(stream, status, "").await;
        }
        assert_no_request(&listener).await;
    });

    let client = client(dir.path());
    for status in statuses {
        let result = client
            .append_generic_event(&event(), &GenericEventOptions::default())
            .await;
        assert!(
            matches!(result, Err(AppendEventError::Indeterminate { message }) if message.contains(&status.to_string())),
            "recovery after ambiguous commit did not name HTTP {status}"
        );
    }
    server.await.unwrap();
}

#[tokio::test]
async fn deadline_after_send_replays_and_accepts_a_typed_conflict() {
    let dir = tempfile::tempdir().unwrap();
    let listener = listener(dir.path()).await;
    let server = tokio::spawn(async move {
        // Keep the first connection open without responding.
        let (_first, _, original) = request(&listener).await;
        let (stream, _, retried) = request(&listener).await;
        assert_eq!(retried, original);
        reply(
            stream,
            409,
            &json!({"code":"key_redacted","details":{"existing":receipt(),"redactedAt":42}})
                .to_string(),
        )
        .await;
        assert_no_request(&listener).await;
    });

    let opts = GenericEventOptions::default().with_attempt_timeout(Duration::from_millis(300));
    let result = client(dir.path())
        .append_generic_event(&event(), &opts)
        .await;
    assert!(matches!(
        result,
        Err(AppendEventError::Conflict(ConflictKind::Redacted { existing, redacted_at: 42 }))
            if existing.event_id == "event-1"
    ));
    server.await.unwrap();
}

#[tokio::test]
async fn a_413_is_terminal_even_if_its_body_stalls() {
    let dir = tempfile::tempdir().unwrap();
    let listener = listener(dir.path()).await;
    let server = tokio::spawn(async move {
        let (mut stream, _, _) = request(&listener).await;
        stream
            .write_all(b"HTTP/1.1 413 Payload Too Large\r\ncontent-length: 100\r\n\r\n")
            .await
            .unwrap();
        // The next frame never arrives; wait for the client to close its socket.
        let mut byte = [0; 1];
        let count = tokio::time::timeout(Duration::from_secs(3), stream.read(&mut byte))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(count, 0);
        assert_no_request(&listener).await;
    });

    let event = event();
    let opts = GenericEventOptions::default().with_attempt_timeout(Duration::from_millis(300));
    let result = client(dir.path()).append_generic_event(&event, &opts).await;
    assert!(matches!(
        result,
        Err(AppendEventError::RejectedPayload(RejectReason::TooLarge { limit: 262_144, actual }))
            if actual == event.payload.len() as u64
    ));
    server.await.unwrap();
}

#[tokio::test]
async fn terminal_negative_results_are_typed_and_never_spooled() {
    let dir = tempfile::tempdir().unwrap();
    let client = client(dir.path());
    let opts = GenericEventOptions::default();

    #[cfg(feature = "spool")]
    let (spool_path, before) = {
        use kindling_client::spool::AppendOutcome;
        use kindling_client::{ObservationInput, ObservationKind, SpooledClient};

        let path = dir.path().join("spool.ndjson");
        let spool = SpooledClient::new(client.clone(), path.clone());
        let outcome = spool
            .append_observation(
                ObservationInput {
                    id: None,
                    kind: ObservationKind::Message,
                    content: "ordinary observation already in the spool".into(),
                    provenance: None,
                    ts: None,
                    scope_ids: ScopeIds::default(),
                    redacted: None,
                },
                None,
                None,
            )
            .await
            .unwrap();
        assert!(matches!(outcome, AppendOutcome::Spooled));
        let before = std::fs::read(&path).unwrap();
        assert!(matches!(
            spool.client().append_generic_event(&event(), &opts).await,
            Err(AppendEventError::Unavailable { .. })
        ));
        assert_eq!(std::fs::read(&path).unwrap(), before);
        (path, before)
    };

    let listener = listener(dir.path()).await;
    let cases = [
        (503, json!({"code":"store_busy"})),
        (500, json!({"code":"commit_failed"})),
        (
            507,
            json!({"code":"quota_exceeded","details":{"limitBytes":6,"usedBytes":5}}),
        ),
        (
            507,
            json!({"code":"low_disk","details":{"freeBytes":4,"floorBytes":5}}),
        ),
        (
            422,
            json!({"code":"secret_detected","details":{"field":"payload","classes":["bearerToken"],"count":1,"detectorVersion":1}}),
        ),
        (
            409,
            json!({"code":"key_conflict","details":{"existing":receipt()}}),
        ),
        (400, json!({"code":"future_code","error":"test payload"})),
        (
            413,
            json!({"code":"payload_too_large","details":{"limit":4,"actual":100}}),
        ),
    ];
    let server = tokio::spawn(async move {
        for (status, error) in cases {
            let (stream, _, _) = request(&listener).await;
            reply(stream, status, &error.to_string()).await;
        }
        let (stream, _, original) = request(&listener).await;
        reply(stream, 500, r#"{"code":"commit_indeterminate"}"#).await;
        let (stream, _, retried) = request(&listener).await;
        assert_eq!(retried, original);
        reply(stream, 500, r#"{"code":"commit_failed"}"#).await;
        assert_no_request(&listener).await;
    });

    let event = event();
    assert!(matches!(
        client.append_generic_event(&event, &opts).await,
        Err(AppendEventError::FailedCommit {
            kind: CommitFailure::Busy,
            ..
        })
    ));
    assert!(matches!(
        client.append_generic_event(&event, &opts).await,
        Err(AppendEventError::FailedCommit {
            kind: CommitFailure::Storage,
            ..
        })
    ));
    assert!(matches!(
        client.append_generic_event(&event, &opts).await,
        Err(AppendEventError::Quota {
            limit_bytes: 6,
            used_bytes: 5
        })
    ));
    assert!(matches!(
        client.append_generic_event(&event, &opts).await,
        Err(AppendEventError::LowDisk {
            free_bytes: 4,
            floor_bytes: 5
        })
    ));
    assert!(matches!(
        client.append_generic_event(&event, &opts).await,
        Err(AppendEventError::RejectedPayload(RejectReason::SecretDetected {
            field, classes, count: 1, detector_version: 1
        })) if field == "payload" && classes == ["bearerToken"]
    ));
    assert!(matches!(
        client.append_generic_event(&event, &opts).await,
        Err(AppendEventError::Conflict(ConflictKind::Mismatch { existing }))
            if existing.event_id == "event-1"
    ));
    assert!(matches!(
        client.append_generic_event(&event, &opts).await,
        Err(AppendEventError::RejectedPayload(RejectReason::Unrecognized { code, message }))
            if code == "future_code" && !message.contains("test payload")
    ));
    assert!(matches!(
        client.append_generic_event(&event, &opts).await,
        Err(AppendEventError::RejectedPayload(RejectReason::TooLarge { limit: 4, actual }))
            if actual == event.payload.len() as u64
    ));
    assert!(matches!(
        client.append_generic_event(&event, &opts).await,
        Err(AppendEventError::Indeterminate { .. })
    ));
    server.await.unwrap();

    #[cfg(feature = "spool")]
    assert_eq!(std::fs::read(spool_path).unwrap(), before);
}

#[tokio::test]
async fn lookup_preserves_typed_results_without_retrying_failures() {
    let dir = tempfile::tempdir().unwrap();
    let listener = listener(dir.path()).await;
    let responses = [
        (200, r#"{"state":"notFound"}"#),
        (
            500,
            r#"{"code":"lookup_failed","details":{"reason":"digest_mismatch"}}"#,
        ),
        (404, ""),
        (403, r#"{"code":"not_allowed","error":"test payload"}"#),
    ];
    let server = tokio::spawn(async move {
        for (status, body) in responses {
            let (stream, head, request_body) = request(&listener).await;
            assert!(head.starts_with("POST /v1/generic-events/lookup HTTP/1.1"));
            assert_eq!(
                serde_json::from_slice::<Value>(&request_body).unwrap(),
                json!({"schemaName":"example.audit","key":"run/entry"}),
            );
            reply(stream, status, body).await;
        }
        // Close one final connection after receiving its request.
        let (stream, _, _) = request(&listener).await;
        drop(stream);
        assert_no_request(&listener).await;
    });

    let client = client(dir.path());
    let opts = GenericEventOptions::default();
    let lookup = || client.lookup_generic_event("example.audit", "run/entry", &opts);
    assert_eq!(lookup().await.unwrap(), GenericEventLookup::NotFound);
    assert!(matches!(
        lookup().await,
        Err(LookupEventError::FailedLookup { reason, .. }) if reason == "digest_mismatch"
    ));
    assert!(matches!(
        lookup().await,
        Err(LookupEventError::Unsupported { .. })
    ));
    assert!(matches!(
        lookup().await,
        Err(LookupEventError::InvalidRequest { code, message })
            if code == "not_allowed" && !message.contains("test payload")
    ));
    assert!(matches!(
        lookup().await,
        Err(LookupEventError::FailedLookup { reason, .. }) if reason == "transport"
    ));
    server.await.unwrap();
}

#[tokio::test]
async fn health_tolerates_unknown_entries_and_only_types_supported_limits() {
    let dir = tempfile::tempdir().unwrap();
    let listener = listener(dir.path()).await;
    let server = tokio::spawn(async move {
        let limits = json!({
            "maxPayloadBytes":262_144,"maxKeyBytes":256,"maxSchemaNameBytes":128,
            "secretDetectorVersion":1
        });
        let mut body = json!({
            "version":"0.5.0","schemaVersion":6,"schemaRevision":9,"supportedKinds":[],
            "storagePath":"","kindRegistry":[],
            "features":[
                {"name":"generic-event","version":2,"limits":limits},
                {"name":"future-feature","version":1,"limits":["unexpected"]},
                {"future":true},
                null,
                {"name":"generic-event","version":1,"limits":"invalid"}
            ]
        });
        let (stream, _, _) = request(&listener).await;
        reply(stream, 200, &body.to_string()).await;
        body["features"]
            .as_array_mut()
            .unwrap()
            .push(json!({"name":"generic-event","version":1,"limits":limits}));
        let (stream, _, _) = request(&listener).await;
        reply(stream, 200, &body.to_string()).await;
    });

    let client = client(dir.path());
    assert_eq!(client.generic_event_support().await.unwrap(), None);
    let limits = client.generic_event_support().await.unwrap().unwrap();
    assert_eq!(limits.max_payload_bytes, 262_144);
    assert_eq!(limits.secret_detector_version, 1);
    server.await.unwrap();
}
