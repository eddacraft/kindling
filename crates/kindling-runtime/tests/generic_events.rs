//! Keyed generic events through `Runtime` (KINTEG-015d): the feature check,
//! settings reporting, project id, limits pre-validation, the no-spool rule
//! across every append failure class, and the bounded shutdown.
//!
//! Every real daemon here advertises `generic-event@1`, as a release daemon
//! does. A daemon that does not (0.4.x) is played by [`FakeDaemon`].

#![cfg(all(unix, feature = "embedded-daemon"))]

use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use kindling_runtime::{
    AppendEventError, CommitFailure, ConflictKind, ForgetEventError, GenericEvent,
    GenericEventForget, GenericEventLookup, GenericEventOptions, GenericEventSettings,
    GenericEventSupport, LookupEventError, RejectReason, Runtime, RuntimeConfig, RuntimeError,
    ScopeIds, SpawnStrategy,
};
use kindling_server::{serve, ServerConfig};
use serde_json::json;

const PROJECT: &str = "/tmp/kindling-runtime-test/generic-a";
const OTHER_PROJECT: &str = "/tmp/kindling-runtime-test/generic-b";

fn event(key: &str, payload: &[u8]) -> GenericEvent {
    GenericEvent {
        envelope_version: 1,
        schema_name: "example.audit".into(),
        schema_version: 1,
        key: key.into(),
        scope_ids: ScopeIds::default(),
        payload: payload.to_vec(),
    }
}

fn opts() -> GenericEventOptions {
    GenericEventOptions::default()
}

fn settings(quota: Option<u64>, floor: Option<u64>) -> GenericEventSettings {
    let mut settings = GenericEventSettings::default();
    settings.project_quota_bytes = quota;
    settings.low_disk_floor_bytes = floor;
    settings
}

fn config(home: &Path, project: &str, spawn: SpawnStrategy) -> RuntimeConfig {
    RuntimeConfig::with_home(home, project, spawn)
}

async fn wait_for_socket(socket_path: &Path) {
    for _ in 0..400 {
        if socket_path.exists() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    panic!("daemon socket never appeared: {}", socket_path.display());
}

/// A daemon started outside the runtime, with default settings.
async fn start_daemon(
    home: &Path,
) -> tokio::task::JoinHandle<Result<(), kindling_server::ServerError>> {
    let config = ServerConfig {
        socket_path: home.join("kindling.sock"),
        kindling_home: home.to_path_buf(),
        pid_path: home.join("kindling.pid"),
        port_path: home.join("kindling.port"),
        idle_timeout: Duration::from_secs(3600),
        transport: kindling_server::Transport::default(),
    };
    let socket = config.socket_path.clone();
    let handle = tokio::spawn(serve(config));
    wait_for_socket(&socket).await;
    handle
}

fn db_path(home: &Path, project: &str) -> PathBuf {
    kindling_store::project_db_path(home, project)
}

fn supported(support: GenericEventSupport) -> (kindling_runtime::GenericEventLimits, bool) {
    match support {
        GenericEventSupport::Supported {
            limits,
            settings_applied,
        } => (limits, settings_applied),
        other => panic!("expected Supported, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// A daemon that answers health but has no generic-event routes (0.4.x), or
// advertises chosen limits. It counts every request to a generic-event route,
// and answers each with the next scripted reply, or 404 once none is left.
// Like a real daemon, one that starts with the feature names its instance on
// every response (KINTEG-016); a 0.4.x daemon names none.

struct FakeDaemon {
    socket: PathBuf,
    home: PathBuf,
    health: Arc<Mutex<String>>,
    generic_replies: Arc<Mutex<VecDeque<(u16, String)>>>,
    generic_requests: Arc<AtomicUsize>,
    health_requests: Arc<AtomicUsize>,
}

fn fake_health(home: &Path, features: &serde_json::Value) -> String {
    json!({
        "version": "0.4.1",
        "schemaVersion": kindling_store::wire_version(),
        "supportedKinds": [],
        "storagePath": home.display().to_string(),
        "kindRegistry": [],
        "features": features,
    })
    .to_string()
}

fn generic_feature(max_payload_bytes: u64) -> serde_json::Value {
    json!([{
        "name": "generic-event",
        "version": 1,
        "limits": {
            "maxPayloadBytes": max_payload_bytes,
            "maxKeyBytes": 8,
            "maxSchemaNameBytes": 16,
            "secretDetectorVersion": 1
        }
    }])
}

impl FakeDaemon {
    fn start(home: &Path, features: serde_json::Value) -> Self {
        let socket = home.join("kindling.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        let generic_requests = Arc::new(AtomicUsize::new(0));
        let health_requests = Arc::new(AtomicUsize::new(0));
        let health = Arc::new(Mutex::new(fake_health(home, &features)));
        let generic_replies = Arc::new(Mutex::new(VecDeque::new()));
        let instance: Option<&'static str> = features
            .as_array()
            .is_some_and(|f| !f.is_empty())
            .then_some("fake-daemon");
        let (shared, replies, generic, healths) = (
            Arc::clone(&health),
            Arc::clone(&generic_replies),
            Arc::clone(&generic_requests),
            Arc::clone(&health_requests),
        );
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else { return };
                let (shared, replies, generic, healths) = (
                    Arc::clone(&shared),
                    Arc::clone(&replies),
                    Arc::clone(&generic),
                    Arc::clone(&healths),
                );
                std::thread::spawn(move || {
                    serve_fake(stream, instance, &shared, &replies, &generic, &healths)
                });
            }
        });
        Self {
            socket,
            home: home.to_path_buf(),
            health,
            generic_replies,
            generic_requests,
            health_requests,
        }
    }

    /// Advertise different features from now on, as a replacement daemon would.
    fn advertise(&self, features: serde_json::Value) {
        *self.health.lock().unwrap() = fake_health(&self.home, &features);
    }

    /// Answer the next generic-event requests with these statuses and JSON
    /// bodies, in order.
    fn script(&self, replies: &[(u16, serde_json::Value)]) {
        self.generic_replies.lock().unwrap().extend(
            replies
                .iter()
                .map(|(status, body)| (*status, body.to_string())),
        );
    }

    fn generic_requests(&self) -> usize {
        self.generic_requests.load(Ordering::SeqCst)
    }

    fn health_requests(&self) -> usize {
        self.health_requests.load(Ordering::SeqCst)
    }
}

impl Drop for FakeDaemon {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.socket);
    }
}

fn serve_fake(
    stream: UnixStream,
    instance: Option<&str>,
    health: &Mutex<String>,
    generic_replies: &Mutex<VecDeque<(u16, String)>>,
    generic_requests: &AtomicUsize,
    health_requests: &AtomicUsize,
) {
    let mut writer = stream.try_clone().unwrap();
    let mut reader = BufReader::new(stream);
    loop {
        let mut request_line = String::new();
        if reader.read_line(&mut request_line).unwrap_or(0) == 0 {
            return;
        }
        let mut content_length = 0usize;
        loop {
            let mut header = String::new();
            if reader.read_line(&mut header).unwrap_or(0) == 0 {
                return;
            }
            if header == "\r\n" {
                break;
            }
            if let Some((name, value)) = header.split_once(':') {
                if name.eq_ignore_ascii_case("content-length") {
                    content_length = value.trim().parse().unwrap_or(0);
                }
            }
        }
        let mut body = vec![0u8; content_length];
        if reader.read_exact(&mut body).is_err() {
            return;
        }
        let path = request_line.split_whitespace().nth(1).unwrap_or("");
        let instance = instance
            .map(|id| format!("x-kindling-instance: {id}\r\n"))
            .unwrap_or_default();
        let response = if path == "/v1/health" {
            health_requests.fetch_add(1, Ordering::SeqCst);
            let health = health.lock().unwrap().clone();
            format!(
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\n{instance}\r\n{health}",
                health.len()
            )
        } else {
            let scripted = if path.starts_with("/v1/generic-events") {
                generic_requests.fetch_add(1, Ordering::SeqCst);
                generic_replies.lock().unwrap().pop_front()
            } else {
                None
            };
            match scripted {
                Some((status, body)) => format!(
                    "HTTP/1.1 {status} Scripted\r\ncontent-type: application/json\r\ncontent-length: {}\r\n{instance}\r\n{body}",
                    body.len()
                ),
                None => {
                    format!("HTTP/1.1 404 Not Found\r\ncontent-length: 0\r\n{instance}\r\n")
                }
            }
        };
        if writer.write_all(response.as_bytes()).is_err() {
            return;
        }
    }
}

// ---------------------------------------------------------------------------
// Feature check and settings

/// Cached limits must not stop discovery: before rejecting a write only
/// because of a cached limit, the runtime asks the daemon again. A daemon that
/// now allows the write receives it; one that still forbids it does not. A
/// write within the cached limits costs no extra health call.
#[tokio::test]
async fn a_cached_limit_is_rechecked_before_it_rejects_a_write() {
    let home = tempfile::tempdir().unwrap();
    let fake = FakeDaemon::start(home.path(), generic_feature(4));
    let runtime = Runtime::start(config(home.path(), PROJECT, SpawnStrategy::AttachOnly))
        .await
        .unwrap();

    // Within the limits: sent, and the limits are cached.
    let _ = runtime
        .append_generic_event(&event("k1", b"1234"), &opts())
        .await;
    assert_eq!(fake.generic_requests(), 1);
    let healths = fake.health_requests();
    let _ = runtime
        .append_generic_event(&event("k2", b"1234"), &opts())
        .await;
    assert_eq!(fake.generic_requests(), 2);
    assert_eq!(
        fake.health_requests(),
        healths,
        "no health call in steady state"
    );

    // Still over the limit after a fresh check: rejected, nothing sent.
    let too_large = runtime
        .append_generic_event(&event("k3", b"12345"), &opts())
        .await;
    assert!(
        matches!(
            too_large,
            Err(AppendEventError::RejectedPayload(RejectReason::TooLarge {
                limit: 4,
                actual: 5
            }))
        ),
        "{too_large:?}"
    );
    assert_eq!(fake.generic_requests(), 2);
    assert_eq!(fake.health_requests(), healths + 1, "rechecked once");

    // The daemon now allows larger payloads: the write is sent.
    fake.advertise(generic_feature(64));
    let _ = runtime
        .append_generic_event(&event("k4", b"12345"), &opts())
        .await;
    assert_eq!(fake.generic_requests(), 3, "a raised limit is discovered");
    runtime.shutdown().await.unwrap();
}

#[tokio::test]
async fn its_own_daemon_applies_the_runtime_settings() {
    let home = tempfile::tempdir().unwrap();
    let mut config = config(home.path(), PROJECT, SpawnStrategy::Embedded);
    config.generic_events = settings(Some(1 << 20), Some(0));
    let runtime = Runtime::start(config).await.unwrap();
    assert!(runtime.spawned_embedded_daemon());

    let (limits, applied) = supported(runtime.generic_event_support().await.unwrap());
    assert_eq!(limits.project_quota_bytes, Some(1 << 20));
    assert!(applied, "a daemon this runtime started holds its settings");

    runtime.shutdown().await.unwrap();
}

#[tokio::test]
async fn an_attached_daemon_reports_whether_the_settings_match() {
    let home = tempfile::tempdir().unwrap();
    let daemon = start_daemon(home.path()).await;

    // Requested quota differs from the attached daemon's (none).
    let mut cfg = config(home.path(), PROJECT, SpawnStrategy::Embedded);
    cfg.generic_events = settings(Some(5), None);
    let runtime = Runtime::start(cfg).await.unwrap();
    assert!(!runtime.spawned_embedded_daemon());
    let (_, applied) = supported(runtime.generic_event_support().await.unwrap());
    assert!(
        !applied,
        "an attached daemon did not take a different quota"
    );
    runtime.shutdown().await.unwrap();

    // Same quota (none) and the default floor: the settings hold.
    let runtime = Runtime::start(config(home.path(), PROJECT, SpawnStrategy::AttachOnly))
        .await
        .unwrap();
    let (_, applied) = supported(runtime.generic_event_support().await.unwrap());
    assert!(applied);
    runtime.shutdown().await.unwrap();

    // A floor cannot be compared, so a requested one is never reported applied.
    let mut cfg = config(home.path(), PROJECT, SpawnStrategy::AttachOnly);
    cfg.generic_events = settings(None, Some(0));
    let runtime = Runtime::start(cfg).await.unwrap();
    let (_, applied) = supported(runtime.generic_event_support().await.unwrap());
    assert!(!applied);
    runtime.shutdown().await.unwrap();

    daemon.abort();
    let _ = daemon.await;
}

#[tokio::test]
async fn a_daemon_without_the_feature_is_unsupported_and_receives_no_write() {
    let home = tempfile::tempdir().unwrap();
    let fake = FakeDaemon::start(home.path(), json!([]));
    let runtime = Runtime::start(config(home.path(), PROJECT, SpawnStrategy::AttachOnly))
        .await
        .unwrap();

    assert!(matches!(
        runtime.generic_event_support().await.unwrap(),
        GenericEventSupport::Unsupported { .. }
    ));
    let append = runtime
        .append_generic_event(&event("k1", b"{}"), &opts())
        .await;
    assert!(
        matches!(append, Err(AppendEventError::Unsupported { .. })),
        "{append:?}"
    );
    let forget = runtime
        .forget_generic_event("example.audit", "k1", &opts())
        .await;
    assert!(
        matches!(forget, Err(ForgetEventError::Unsupported { .. })),
        "{forget:?}"
    );
    assert_eq!(
        fake.generic_requests(),
        0,
        "the feature check runs before any write"
    );

    let lookup = runtime
        .lookup_generic_event("example.audit", "k1", &opts())
        .await;
    assert!(
        matches!(lookup, Err(LookupEventError::Unsupported { .. })),
        "{lookup:?}"
    );
    runtime.shutdown().await.unwrap();
}

#[tokio::test]
async fn writes_over_the_advertised_limits_are_rejected_before_sending() {
    let home = tempfile::tempdir().unwrap();
    let fake = FakeDaemon::start(
        home.path(),
        json!([{
            "name": "generic-event",
            "version": 1,
            "limits": {
                "maxPayloadBytes": 4,
                "maxKeyBytes": 8,
                "maxSchemaNameBytes": 16,
                "secretDetectorVersion": 1
            }
        }]),
    );
    let runtime = Runtime::start(config(home.path(), PROJECT, SpawnStrategy::AttachOnly))
        .await
        .unwrap();

    let too_large = runtime
        .append_generic_event(&event("k1", b"12345"), &opts())
        .await;
    assert!(
        matches!(
            too_large,
            Err(AppendEventError::RejectedPayload(RejectReason::TooLarge {
                limit: 4,
                actual: 5
            }))
        ),
        "{too_large:?}"
    );
    let long_key = runtime
        .append_generic_event(&event("key-too-long", b"1"), &opts())
        .await;
    assert!(
        matches!(
            &long_key,
            Err(AppendEventError::RejectedPayload(RejectReason::InvalidEnvelope { field, .. }))
                if field == "key"
        ),
        "{long_key:?}"
    );
    let forget = runtime
        .forget_generic_event("example.audit.long.name", "k1", &opts())
        .await;
    assert!(
        matches!(
            &forget,
            Err(ForgetEventError::InvalidRequest { code, .. }) if code == "invalid_envelope"
        ),
        "{forget:?}"
    );
    assert_eq!(fake.generic_requests(), 0);
    runtime.shutdown().await.unwrap();
}

// ---------------------------------------------------------------------------
// Round trip, project id, roots

#[tokio::test]
async fn the_project_id_matches_the_receipt_and_roots_stay_separate() {
    let home = tempfile::tempdir().unwrap();
    let runtime = Runtime::start(config(home.path(), PROJECT, SpawnStrategy::Embedded))
        .await
        .unwrap();

    let receipt = runtime
        .append_generic_event(&event("k1", b"{\"a\":1}"), &opts())
        .await
        .unwrap();
    assert_eq!(receipt.scope.project_id, runtime.project_id());

    let other = Runtime::start(config(
        home.path(),
        OTHER_PROJECT,
        SpawnStrategy::AttachOnly,
    ))
    .await
    .unwrap();
    assert_ne!(other.project_id(), runtime.project_id());
    assert_eq!(
        other
            .lookup_generic_event("example.audit", "k1", &opts())
            .await
            .unwrap(),
        GenericEventLookup::NotFound
    );
    other.shutdown().await.unwrap();

    match runtime
        .lookup_generic_event("example.audit", "k1", &opts())
        .await
        .unwrap()
    {
        GenericEventLookup::Found {
            receipt: found,
            payload,
        } => {
            assert_eq!(found, receipt);
            assert_eq!(payload, b"{\"a\":1}");
        }
        other => panic!("expected Found, got {other:?}"),
    }
    match runtime
        .forget_generic_event("example.audit", "k1", &opts())
        .await
        .unwrap()
    {
        GenericEventForget::Redacted {
            receipt: forgotten, ..
        } => assert_eq!(forgotten, receipt),
        other => panic!("expected Redacted, got {other:?}"),
    }
    runtime.shutdown().await.unwrap();
}

#[tokio::test]
async fn a_failed_runtime_write_never_reaches_the_spool() {
    let home = tempfile::tempdir().unwrap();
    let mut cfg = config(home.path(), PROJECT, SpawnStrategy::Embedded);
    cfg.generic_events = settings(Some(3), None);
    let spool = cfg.effective_spool_path();
    let runtime = Runtime::start(cfg).await.unwrap();

    let result = runtime
        .append_generic_event(&event("k1", b"{\"a\":1}"), &opts())
        .await;
    assert!(
        matches!(result, Err(AppendEventError::Quota { limit_bytes: 3, .. })),
        "{result:?}"
    );
    assert!(!spool.exists(), "keyed writes never spool");
    runtime.shutdown().await.unwrap();
}

// Every failure class leaves the spool alone (#562). A keyed write is never
// spooled: the caller gets the typed error and decides whether to retry with
// the same key. Each test watches the runtime's own spool path.

/// Assert that the runtime's spool is as it was: still absent when `before`
/// is `None`, else byte for byte `before`.
fn assert_spool_unchanged(spool: &Path, before: Option<&[u8]>, what: &str) {
    match before {
        None => assert!(
            !spool.exists(),
            "{what}: a keyed write reached the spool at {}",
            spool.display()
        ),
        Some(before) => assert_eq!(
            std::fs::read(spool).unwrap(),
            before,
            "{what}: a keyed write reached the spool"
        ),
    }
}

/// Stop a daemon from [`start_daemon`] and wait for its socket to go.
#[cfg(feature = "spool")]
async fn stop_daemon(
    handle: tokio::task::JoinHandle<Result<(), kindling_server::ServerError>>,
    socket: &Path,
) {
    handle.abort();
    let _ = handle.await;
    let _ = std::fs::remove_file(socket);
    for _ in 0..400 {
        if !socket.exists() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    panic!("daemon socket never disappeared: {}", socket.display());
}

#[tokio::test]
async fn a_low_disk_refusal_never_reaches_the_spool() {
    let home = tempfile::tempdir().unwrap();
    let mut cfg = config(home.path(), PROJECT, SpawnStrategy::Embedded);
    cfg.generic_events = settings(None, Some(u64::MAX));
    let spool = cfg.effective_spool_path();
    let runtime = Runtime::start(cfg).await.unwrap();

    let result = runtime
        .append_generic_event(&event("k1", b"{}"), &opts())
        .await;
    assert!(
        matches!(
            result,
            Err(AppendEventError::LowDisk {
                floor_bytes: u64::MAX,
                ..
            })
        ),
        "{result:?}"
    );
    assert_spool_unchanged(&spool, None, "low disk");
    runtime.shutdown().await.unwrap();
}

/// Availability: the daemon is gone. The spool still takes ordinary
/// observations during the outage, but not the keyed write.
#[cfg(feature = "spool")]
#[tokio::test]
async fn an_unreachable_daemon_never_takes_a_keyed_write_into_the_spool() {
    use kindling_runtime::{AppendOutcome, ObservationInput, ObservationKind};

    let home = tempfile::tempdir().unwrap();
    let socket = home.path().join("kindling.sock");
    let daemon = start_daemon(home.path()).await;
    let cfg = config(home.path(), PROJECT, SpawnStrategy::AttachOnly);
    let spool = cfg.effective_spool_path();
    let runtime = Runtime::start(cfg).await.unwrap();
    // Reach the daemon once, so the outage is met by the append itself.
    runtime
        .append_generic_event(&event("k1", b"{}"), &opts())
        .await
        .unwrap();
    stop_daemon(daemon, &socket).await;

    let outcome = runtime
        .spooled_client()
        .append_observation(
            ObservationInput {
                id: None,
                kind: ObservationKind::Message,
                content: "ordinary observation spooled during the outage".into(),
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
    assert!(matches!(outcome, AppendOutcome::Spooled), "{outcome:?}");
    let before = std::fs::read(&spool).unwrap();

    let result = runtime
        .append_generic_event(&event("k2", b"{}"), &opts())
        .await;
    assert!(
        matches!(result, Err(AppendEventError::Unavailable { .. })),
        "{result:?}"
    );
    assert_spool_unchanged(&spool, Some(&before), "daemon unavailable");
    assert_eq!(
        runtime.spooled_client().pending_count().unwrap(),
        1,
        "only the ordinary observation is pending"
    );
    runtime.shutdown().await.unwrap();
}

/// Commit: the store is locked, so the daemon confirms the write did not
/// commit.
#[tokio::test]
async fn a_busy_store_commit_failure_never_reaches_the_spool() {
    let home = tempfile::tempdir().unwrap();
    let cfg = config(home.path(), PROJECT, SpawnStrategy::Embedded);
    let spool = cfg.effective_spool_path();
    let runtime = Runtime::start(cfg).await.unwrap();
    // Create the project database, then hold its write lock from outside.
    runtime
        .append_generic_event(&event("k1", b"{}"), &opts())
        .await
        .unwrap();
    let external =
        kindling_store::SqliteKindlingStore::open(&db_path(home.path(), PROJECT)).unwrap();
    external
        .connection()
        .execute_batch("BEGIN IMMEDIATE")
        .unwrap();

    let result = runtime
        .append_generic_event(&event("k2", b"{}"), &opts())
        .await;
    external.connection().execute_batch("ROLLBACK").unwrap();
    assert!(
        matches!(
            result,
            Err(AppendEventError::FailedCommit {
                kind: CommitFailure::Busy,
                ..
            })
        ),
        "{result:?}"
    );
    assert_spool_unchanged(&spool, None, "store busy");
    assert_eq!(
        runtime
            .lookup_generic_event("example.audit", "k2", &opts())
            .await
            .unwrap(),
        GenericEventLookup::NotFound
    );
    runtime.shutdown().await.unwrap();
}

/// Commit: a storage failure the daemon confirms, and a write whose commit
/// neither the first answer nor the one re-send could confirm.
#[tokio::test]
async fn failed_and_indeterminate_commits_never_reach_the_spool() {
    let home = tempfile::tempdir().unwrap();
    let fake = FakeDaemon::start(home.path(), generic_feature(64));
    let cfg = config(home.path(), PROJECT, SpawnStrategy::AttachOnly);
    let spool = cfg.effective_spool_path();
    let runtime = Runtime::start(cfg).await.unwrap();
    fake.script(&[
        (500, json!({"code": "commit_failed"})),
        (500, json!({"code": "commit_indeterminate"})),
        (500, json!({"code": "commit_indeterminate"})),
    ]);

    let failed = runtime
        .append_generic_event(&event("k1", b"{}"), &opts())
        .await;
    assert!(
        matches!(
            failed,
            Err(AppendEventError::FailedCommit {
                kind: CommitFailure::Storage,
                ..
            })
        ),
        "{failed:?}"
    );
    assert_spool_unchanged(&spool, None, "commit failed");

    let indeterminate = runtime
        .append_generic_event(&event("k1", b"{}"), &opts())
        .await;
    assert!(
        matches!(indeterminate, Err(AppendEventError::Indeterminate { .. })),
        "{indeterminate:?}"
    );
    assert_spool_unchanged(&spool, None, "commit indeterminate");
    assert_eq!(
        fake.generic_requests(),
        3,
        "both writes were sent, the ambiguous one twice"
    );
    runtime.shutdown().await.unwrap();
}

/// Conflict: the key holds a different event, then a redacted one.
#[tokio::test]
async fn a_conflicting_runtime_write_never_reaches_the_spool() {
    let home = tempfile::tempdir().unwrap();
    let cfg = config(home.path(), PROJECT, SpawnStrategy::Embedded);
    let spool = cfg.effective_spool_path();
    let runtime = Runtime::start(cfg).await.unwrap();
    let receipt = runtime
        .append_generic_event(&event("k1", b"{\"a\":1}"), &opts())
        .await
        .unwrap();

    let mismatch = runtime
        .append_generic_event(&event("k1", b"{\"a\":2}"), &opts())
        .await;
    assert!(
        matches!(
            &mismatch,
            Err(AppendEventError::Conflict(ConflictKind::Mismatch { existing }))
                if *existing == receipt
        ),
        "{mismatch:?}"
    );
    assert_spool_unchanged(&spool, None, "key mismatch");

    runtime
        .forget_generic_event("example.audit", "k1", &opts())
        .await
        .unwrap();
    let redacted = runtime
        .append_generic_event(&event("k1", b"{\"a\":1}"), &opts())
        .await;
    assert!(
        matches!(
            &redacted,
            Err(AppendEventError::Conflict(ConflictKind::Redacted { existing, .. }))
                if *existing == receipt
        ),
        "{redacted:?}"
    );
    assert_spool_unchanged(&spool, None, "key redacted");
    runtime.shutdown().await.unwrap();
}

/// Rejection: refused by the runtime before sending, and by the daemon's
/// secret detector after.
#[tokio::test]
async fn a_rejected_runtime_write_never_reaches_the_spool() {
    let home = tempfile::tempdir().unwrap();
    let cfg = config(home.path(), PROJECT, SpawnStrategy::Embedded);
    let spool = cfg.effective_spool_path();
    let runtime = Runtime::start(cfg).await.unwrap();
    let (limits, _) = supported(runtime.generic_event_support().await.unwrap());

    let oversized = vec![b'x'; limits.max_payload_bytes as usize + 1];
    let too_large = runtime
        .append_generic_event(&event("k1", &oversized), &opts())
        .await;
    assert!(
        matches!(
            too_large,
            Err(AppendEventError::RejectedPayload(
                RejectReason::TooLarge { .. }
            ))
        ),
        "{too_large:?}"
    );
    assert_spool_unchanged(&spool, None, "payload too large");

    let secret = ["-----BEGIN ", "PRIVATE KEY-----"].concat();
    let detected = runtime
        .append_generic_event(&event("k1", secret.as_bytes()), &opts())
        .await;
    assert!(
        matches!(
            &detected,
            Err(AppendEventError::RejectedPayload(RejectReason::SecretDetected { field, .. }))
                if field == "payload"
        ),
        "{detected:?}"
    );
    assert_spool_unchanged(&spool, None, "secret detected");
    runtime.shutdown().await.unwrap();
}

// ---------------------------------------------------------------------------
// Shutdown

/// Read one HTTP/1 response head (status line and headers) from `stream`,
/// within `budget`.
async fn read_head(stream: &mut tokio::net::UnixStream, budget: Duration, what: &str) -> String {
    use tokio::io::AsyncReadExt;
    let read = async {
        let mut head = Vec::new();
        let mut byte = [0u8; 1];
        while !head.ends_with(b"\r\n\r\n") {
            let n = stream.read(&mut byte).await.unwrap();
            assert_ne!(n, 0, "{what}: the daemon closed the connection");
            head.push(byte[0]);
        }
        String::from_utf8(head).unwrap()
    };
    tokio::time::timeout(budget, read)
        .await
        .unwrap_or_else(|_| panic!("{what}: no response head within {budget:?}"))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn shutdown_waits_for_in_flight_keyed_work() {
    use tokio::io::AsyncWriteExt;

    let home = tempfile::tempdir().unwrap();
    let socket = home.path().join("kindling.sock");
    let runtime = Runtime::start(config(home.path(), PROJECT, SpawnStrategy::Embedded))
        .await
        .unwrap();
    // Create the project database, then hold its write lock from outside.
    runtime
        .lookup_generic_event("example.audit", "k1", &opts())
        .await
        .unwrap();
    let external =
        kindling_store::SqliteKindlingStore::open(&db_path(home.path(), PROJECT)).unwrap();
    external
        .connection()
        .execute_batch("BEGIN IMMEDIATE")
        .unwrap();

    // Send the append by hand with `Expect: 100-continue`. The daemon answers
    // `100 Continue` only once it has admitted the request and its handler is
    // reading the body, so shutdown below is asked for admitted work. The
    // append then waits on the lock in its blocking task. (Keyed work whose
    // client goes away is the daemon's concern, covered in kindling-server.)
    let body = json!({
        "envelopeVersion": 1,
        "schemaName": "example.audit",
        "schemaVersion": 1,
        "key": "k1",
        "scopeIds": {},
        "payload": "e30="
    })
    .to_string();
    let mut stream = tokio::net::UnixStream::connect(&socket).await.unwrap();
    stream
        .write_all(
            format!(
                "POST /v1/generic-events HTTP/1.1\r\nHost: kindling\r\nX-Kindling-Project: {PROJECT}\r\n\
                 Content-Type: application/json\r\nContent-Length: {}\r\nExpect: 100-continue\r\n\r\n",
                body.len()
            )
            .as_bytes(),
        )
        .await
        .unwrap();
    let interim = read_head(&mut stream, Duration::from_secs(10), "admission").await;
    assert!(
        interim.starts_with("HTTP/1.1 100 "),
        "the daemon must admit the append with 100 Continue before shutdown, got: {interim}"
    );
    stream.write_all(body.as_bytes()).await.unwrap();

    let shutdown = tokio::spawn(runtime.shutdown());
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(
        !shutdown.is_finished(),
        "shutdown returned while keyed work was still running"
    );
    external.connection().execute_batch("ROLLBACK").unwrap();
    tokio::time::timeout(Duration::from_secs(10), shutdown)
        .await
        .expect("shutdown finishes once the keyed work does")
        .unwrap()
        .expect("a drained shutdown is Ok");
    let response = read_head(&mut stream, Duration::from_secs(5), "append response").await;
    assert!(
        response.starts_with("HTTP/1.1 201 "),
        "the admitted append must commit once the lock is released, got: {response}"
    );

    let rows: i64 = external
        .connection()
        .query_row("SELECT COUNT(*) FROM generic_events", [], |row| row.get(0))
        .unwrap();
    assert_eq!(
        rows, 1,
        "the keyed write committed before the daemon stopped"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_shutdown_past_its_bound_aborts_and_says_so() {
    let home = tempfile::tempdir().unwrap();
    let socket = home.path().join("kindling.sock");
    let cfg = config(home.path(), PROJECT, SpawnStrategy::Embedded)
        .with_shutdown_timeout(Duration::from_millis(300));
    let runtime = Runtime::start(cfg).await.unwrap();

    // A request whose body never arrives holds the daemon's drain open.
    let mut stalled = UnixStream::connect(&socket).unwrap();
    stalled
        .write_all(
            format!(
                "POST /v1/generic-events HTTP/1.1\r\nHost: kindling\r\nX-Kindling-Project: {PROJECT}\r\n\
                 Content-Type: application/json\r\nContent-Length: 64\r\n\r\n{{"
            )
            .as_bytes(),
        )
        .unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;

    let started = std::time::Instant::now();
    let err = tokio::time::timeout(Duration::from_secs(5), runtime.shutdown())
        .await
        .expect("the bound stops the wait")
        .expect_err("an aborted daemon is not a clean shutdown");
    assert!(
        matches!(err, RuntimeError::ShutdownTimedOut { timeout } if timeout == Duration::from_millis(300)),
        "{err:?}"
    );
    assert!(started.elapsed() < Duration::from_secs(3));
    drop(stalled);
}

#[tokio::test]
async fn a_cloned_client_cannot_start_a_daemon_after_shutdown() {
    let home = tempfile::tempdir().unwrap();
    let socket = home.path().join("kindling.sock");
    let runtime = Runtime::start(config(home.path(), PROJECT, SpawnStrategy::Embedded))
        .await
        .unwrap();
    let client = runtime.client().clone();
    runtime.shutdown().await.unwrap();

    assert!(client.health().await.is_err(), "no daemon after shutdown");
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(!socket.exists(), "the closed spawner started no daemon");
}
