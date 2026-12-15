//! KINTEG-016: the client records which daemon instance answered each request.
//!
//! A fake HTTP daemon on loopback TCP controls the `X-Kindling-Instance` header
//! of every response, so each test can drive the tracker through a chosen
//! sequence of identities.

use std::path::Path;
use std::time::Duration;

use kindling_client::{
    Client, ClientConfig, DaemonObservation, GenericEvent, GenericEventOptions, ScopeIds, Spawner,
    Transport, DAEMON_INSTANCE_HEADER, EXPECTED_SCHEMA_VERSION,
};
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
#[path = "support/tls.rs"]
mod tls;
use tls::{TestListener, TestStream};

const PROJECT: &str = "/tmp/kindling-client-test/daemon-instance";
const A: &str = "0123456789abcdef0123456789abcdef";
const B: &str = "fedcba9876543210fedcba9876543210";

fn client(dir: &Path) -> Client {
    Client::with_config(ClientConfig {
        socket_path: dir.join("unused.sock"),
        port_path: dir.join("kindling.port"),
        project_root: PROJECT.into(),
        expected_schema_version: EXPECTED_SCHEMA_VERSION,
        connect_timeout: Duration::from_millis(300),
        poll_interval: Duration::from_millis(10),
        spawn: Spawner::custom(|| Err(std::io::Error::other("daemon is offline"))),
        transport: Transport::Tcp,
        spawn_log_path: None,
    })
}

/// Accept one connection and read one request, returning its head and body.
async fn request(listener: &TestListener) -> (TestStream, String, Vec<u8>) {
    tokio::time::timeout(Duration::from_secs(5), async {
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
        let head = std::str::from_utf8(&bytes[..head_len]).unwrap().to_owned();
        let body_len: usize = head
            .lines()
            .find_map(|line| {
                let (name, value) = line.split_once(':')?;
                name.eq_ignore_ascii_case("content-length")
                    .then(|| value.trim().parse().unwrap())
            })
            .unwrap_or(0);
        let mut body = bytes.split_off(head_len);
        while body.len() < body_len {
            let size = stream.read(&mut buf).await.unwrap();
            assert_ne!(size, 0, "client closed before sending the body");
            body.extend_from_slice(&buf[..size]);
        }
        (stream, head, body)
    })
    .await
    .expect("timed out waiting for the client request")
}

async fn assert_no_request(listener: &TestListener) {
    assert!(
        tokio::time::timeout(Duration::from_millis(50), listener.accept())
            .await
            .is_err(),
        "unexpected extra request"
    );
}

/// The response head, with one `X-Kindling-Instance` line per entry of
/// `instances` and a declared body length.
fn head(status: u16, instances: &[&str], content_length: usize) -> String {
    let mut head = format!(
        "HTTP/1.1 {status} Test\r\ncontent-type: application/json\r\ncontent-length: {content_length}\r\nconnection: close\r\n"
    );
    for instance in instances {
        head.push_str(&format!("{DAEMON_INSTANCE_HEADER}: {instance}\r\n"));
    }
    head.push_str("\r\n");
    head
}

async fn reply(mut stream: TestStream, status: u16, instances: &[&str], body: &str) {
    let response = format!("{}{body}", head(status, instances, body.len()));
    stream.write_all(response.as_bytes()).await.unwrap();
    stream.flush().await.unwrap();
}

fn health_body(features: Value) -> String {
    json!({
        "version": "0.5.0",
        "schemaVersion": EXPECTED_SCHEMA_VERSION,
        "schemaRevision": 9,
        "supportedKinds": [],
        "storagePath": "",
        "kindRegistry": [],
        "features": features,
    })
    .to_string()
}

fn generic_event_feature() -> Value {
    json!([{
        "name": "generic-event",
        "version": 1,
        "limits": {
            "maxPayloadBytes": 262_144,
            "maxKeyBytes": 256,
            "maxSchemaNameBytes": 128,
            "secretDetectorVersion": 1
        }
    }])
}

fn event() -> GenericEvent {
    GenericEvent {
        envelope_version: 1,
        schema_name: "example.audit".into(),
        schema_version: 1,
        key: "run/entry".into(),
        scope_ids: ScopeIds {
            session_id: Some("session-1".into()),
            repo_id: Some("repo-1".into()),
            ..ScopeIds::default()
        },
        payload: b"test payload".to_vec(),
    }
}

/// Assert that `body` is the wire form of `event()`: every field as the
/// daemon receives it, payload as padded base64, and it decodes back to the
/// same event.
fn assert_sends_event(body: &[u8]) {
    let wire: Value = serde_json::from_slice(body).expect("the body is JSON");
    assert_eq!(
        wire,
        json!({
            "envelopeVersion": 1,
            "schemaName": "example.audit",
            "schemaVersion": 1,
            "key": "run/entry",
            "scopeIds": {"sessionId": "session-1", "repoId": "repo-1"},
            "payload": "dGVzdCBwYXlsb2Fk",
        }),
        "the request does not carry event()"
    );
    let decoded: GenericEvent = serde_json::from_slice(body).unwrap();
    assert_eq!(decoded, event());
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

fn instance(observation: &DaemonObservation) -> Option<String> {
    observation
        .instance
        .as_ref()
        .map(|instance| instance.as_str().to_owned())
}

/// Answer `count` health requests, one per entry, each with the given header
/// values.
fn serve_health(
    listener: TestListener,
    headers: Vec<Vec<&'static str>>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        for instances in headers {
            let (stream, _, _) = request(&listener).await;
            reply(stream, 200, &instances, &health_body(json!([]))).await;
        }
        assert_no_request(&listener).await;
    })
}

#[tokio::test]
async fn generation_is_stable_for_one_id_and_rises_on_a_new_id_or_a_missing_header() {
    let dir = tempfile::tempdir().unwrap();
    let server = serve_health(
        TestListener::bind(dir.path()).await,
        vec![vec![A], vec![A], vec![B], vec![], vec![], vec![B], vec![B]],
    );
    let client = client(dir.path());

    let start = client.daemon_observation();
    assert_eq!(instance(&start), None);
    assert_eq!(start.generation, 0);

    let mut seen = Vec::new();
    for _ in 0..7 {
        client.health().await.unwrap();
        let observation = client.daemon_observation();
        seen.push((instance(&observation), observation.generation));
    }
    let a = Some(A.to_owned());
    let b = Some(B.to_owned());
    assert_eq!(
        seen,
        vec![
            (a.clone(), 1),
            (a, 1),
            (b.clone(), 2),
            // An unknown identity never equals another, so every missing header
            // is a change.
            (None, 3),
            (None, 4),
            (b.clone(), 5),
            (b, 5),
        ]
    );
    server.await.unwrap();
}

#[tokio::test]
async fn clones_share_one_tracker() {
    let dir = tempfile::tempdir().unwrap();
    let server = serve_health(TestListener::bind(dir.path()).await, vec![vec![A], vec![B]]);
    let client = client(dir.path());
    let clone = client.clone();

    clone.health().await.unwrap();
    assert_eq!(instance(&client.daemon_observation()), Some(A.to_owned()));
    assert_eq!(client.daemon_observation().generation, 1);

    client.health().await.unwrap();
    let observation = clone.daemon_observation();
    assert_eq!(instance(&observation), Some(B.to_owned()));
    assert_eq!(observation.generation, 2);
    server.await.unwrap();
}

#[tokio::test]
async fn a_transport_failure_without_a_response_records_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let client = client(dir.path());

    // No daemon at all.
    assert!(client.health().await.is_err());
    assert_eq!(client.daemon_observation().generation, 0);

    // A daemon that reads the request and closes without answering.
    let listener = TestListener::bind(dir.path()).await;
    let server = tokio::spawn(async move {
        let (stream, _, _) = request(&listener).await;
        reply(stream, 200, &[A], &health_body(json!([]))).await;
        let (stream, _, _) = request(&listener).await;
        drop(stream);
    });
    client.health().await.unwrap();
    assert!(client.health().await.is_err());
    let observation = client.daemon_observation();
    assert_eq!(instance(&observation), Some(A.to_owned()));
    assert_eq!(observation.generation, 1);
    server.await.unwrap();
}

#[tokio::test]
async fn a_failed_body_read_still_records_the_head() {
    let dir = tempfile::tempdir().unwrap();
    let listener = TestListener::bind(dir.path()).await;
    let server = tokio::spawn(async move {
        let (mut stream, _, _) = request(&listener).await;
        // Declare a body longer than what is sent, then close.
        let response = format!("{}{{\"version\"", head(200, &[B], 100));
        stream.write_all(response.as_bytes()).await.unwrap();
        stream.flush().await.unwrap();
    });
    let client = client(dir.path());
    assert!(client.health().await.is_err());
    let observation = client.daemon_observation();
    assert_eq!(instance(&observation), Some(B.to_owned()));
    assert_eq!(observation.generation, 1);
    server.await.unwrap();
}

#[tokio::test]
async fn the_status_only_fallback_records_the_head() {
    let dir = tempfile::tempdir().unwrap();
    let listener = TestListener::bind(dir.path()).await;
    let server = tokio::spawn(async move {
        let (mut stream, _, _) = request(&listener).await;
        // A bare 413 whose body never arrives: the keyed attempt falls back to
        // the status alone.
        stream
            .write_all(head(413, &[A], 64).as_bytes())
            .await
            .unwrap();
        drop(stream);
        assert_no_request(&listener).await;
    });
    let client = client(dir.path());
    let result = client
        .append_generic_event(&event(), &GenericEventOptions::default())
        .await;
    assert!(result.is_err(), "a 413 is terminal");
    let observation = client.daemon_observation();
    assert_eq!(instance(&observation), Some(A.to_owned()));
    assert_eq!(observation.generation, 1);
    server.await.unwrap();
}

#[tokio::test]
async fn the_header_must_be_one_short_token() {
    let longest = "a".repeat(64);
    let too_long = "a".repeat(65);
    // (header values, accepted instance)
    let cases: Vec<(Vec<String>, Option<String>)> = vec![
        (vec!["x".into()], Some("x".into())),
        (vec![longest.clone()], Some(longest)),
        (vec![too_long], None),
        (vec![String::new()], None),
        (vec![A.into(), A.into()], None),
        (vec!["a/b".into()], None),
        (vec!["a\"b".into()], None),
        (vec!["a,b".into()], None),
        (
            vec!["!#$%&'*+-.^_`|~09AZaz".into()],
            Some("!#$%&'*+-.^_`|~09AZaz".into()),
        ),
    ];

    for (values, expected) in cases {
        let dir = tempfile::tempdir().unwrap();
        let listener = TestListener::bind(dir.path()).await;
        let values_for_server = values.clone();
        let server = tokio::spawn(async move {
            let (stream, _, _) = request(&listener).await;
            let refs: Vec<&str> = values_for_server.iter().map(String::as_str).collect();
            reply(stream, 200, &refs, &health_body(json!([]))).await;
        });
        let client = client(dir.path());
        client.health().await.unwrap();
        let observation = client.daemon_observation();
        assert_eq!(instance(&observation), expected, "header values {values:?}");
        assert_eq!(observation.generation, 1, "header values {values:?}");
        server.await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_observed_support_check_reports_its_own_response_while_a_clone_records() {
    let dir = tempfile::tempdir().unwrap();
    let listener = TestListener::bind(dir.path()).await;
    let (head_sent_tx, head_sent_rx) = tokio::sync::oneshot::channel();
    let (clone_done_tx, clone_done_rx) = tokio::sync::oneshot::channel::<()>();
    let server = tokio::spawn(async move {
        // The support check's health response: send the head (instance A) and
        // hold the body back.
        let (mut support, _, _) = request(&listener).await;
        let body = health_body(generic_event_feature());
        support
            .write_all(head(200, &[A], body.len()).as_bytes())
            .await
            .unwrap();
        support.flush().await.unwrap();
        head_sent_tx.send(()).unwrap();

        // A clone's request is answered by instance B meanwhile.
        let (other, _, _) = request(&listener).await;
        reply(other, 200, &[B], &health_body(json!([]))).await;

        clone_done_rx.await.unwrap();
        support.write_all(body.as_bytes()).await.unwrap();
    });

    let client = client(dir.path());
    let clone = client.clone();
    let support = tokio::spawn(async move { client.generic_event_support_observed().await });

    head_sent_rx.await.unwrap();
    // Wait until the client has read the head (the tracker holds A) before
    // the clone's request.
    for _ in 0..1000 {
        if instance(&clone.daemon_observation()).as_deref() == Some(A) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert_eq!(instance(&clone.daemon_observation()).as_deref(), Some(A));
    clone.health().await.unwrap();
    clone_done_tx.send(()).unwrap();

    let (limits, observation) = support.await.unwrap().unwrap();
    assert_eq!(limits.unwrap().max_payload_bytes, 262_144);
    assert_eq!(instance(&observation), Some(A.to_owned()));
    assert_eq!(observation.generation, 1);

    // The shared tracker has moved on to the clone's answer.
    let latest = clone.daemon_observation();
    assert_eq!(instance(&latest), Some(B.to_owned()));
    assert_eq!(latest.generation, 2);
    server.await.unwrap();
}

#[tokio::test]
async fn the_observed_support_check_matches_the_plain_one() {
    let dir = tempfile::tempdir().unwrap();
    let listener = TestListener::bind(dir.path()).await;
    let server = tokio::spawn(async move {
        let (stream, _, _) = request(&listener).await;
        reply(stream, 200, &[], &health_body(json!([]))).await;
    });
    let client = client(dir.path());
    let (limits, observation) = client.generic_event_support_observed().await.unwrap();
    assert_eq!(limits, None);
    assert_eq!(instance(&observation), None);
    assert_eq!(observation.generation, 1);
    server.await.unwrap();
}

#[tokio::test]
async fn recovery_sends_exactly_two_requests_across_an_identity_change() {
    let dir = tempfile::tempdir().unwrap();
    let listener = TestListener::bind(dir.path()).await;
    let server = tokio::spawn(async move {
        // The first attempt is ambiguous (a 502 from instance A); recovery is
        // answered by a replacement, instance B.
        let (stream, head, original) = request(&listener).await;
        assert!(head.starts_with("POST /v1/generic-events HTTP/1.1"));
        assert_sends_event(&original);
        reply(stream, 502, &[A], "").await;
        let (stream, head, resent) = request(&listener).await;
        assert!(head.starts_with("POST /v1/generic-events HTTP/1.1"));
        assert_eq!(resent, original, "the re-send to B must be byte-identical");
        assert_sends_event(&resent);
        reply(stream, 201, &[B], &receipt().to_string()).await;
        assert_no_request(&listener).await;
    });
    let client = client(dir.path());
    let receipt = client
        .append_generic_event(&event(), &GenericEventOptions::default())
        .await
        .unwrap();
    assert_eq!(receipt.event_id, "event-1");
    let observation = client.daemon_observation();
    assert_eq!(instance(&observation), Some(B.to_owned()));
    assert_eq!(observation.generation, 2);
    server.await.unwrap();
}
