//! KINTEG-016 through `Runtime`: the support cache is tied to the daemon
//! instance that answered, so a replacement is re-checked once and a stable
//! daemon costs no health call.
//!
//! Every test counts the health calls and generic-event sends the daemon
//! received. Real daemons sit behind [`Proxy`], which counts and forwards;
//! [`Scripted`] plays daemons whose instance header, features and answers the
//! test controls (including a 0.4-like daemon with no header and no feature).

#![cfg(all(unix, feature = "embedded-daemon"))]

use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use kindling_runtime::{
    AppendEventError, ForgetEventError, GenericEvent, GenericEventOptions, GenericEventSettings,
    GenericEventSupport, Runtime, RuntimeConfig, ScopeIds, SpawnStrategy,
};
use kindling_server::{serve_control, serve_with_options, ServeHandle, ServeOptions, ServerConfig};
use serde_json::{json, Value};

const PROJECT: &str = "/tmp/kindling-runtime-test/daemon-instance";

fn event(key: &str) -> GenericEvent {
    GenericEvent {
        envelope_version: 1,
        schema_name: "example.audit".into(),
        schema_version: 1,
        key: key.into(),
        scope_ids: ScopeIds::default(),
        payload: b"{}".to_vec(),
    }
}

/// Assert that `body` is the wire form of `event(key)`: every field as the
/// daemon receives it, payload as padded base64, and it decodes back to the
/// same event.
fn assert_sends_event(body: &[u8], key: &str) {
    let wire: Value = serde_json::from_slice(body).expect("the body is JSON");
    assert_eq!(
        wire,
        json!({
            "envelopeVersion": 1,
            "schemaName": "example.audit",
            "schemaVersion": 1,
            "key": key,
            "scopeIds": {},
            "payload": "e30=",
        }),
        "the request does not carry event({key:?})"
    );
    let decoded: GenericEvent = serde_json::from_slice(body).unwrap();
    assert_eq!(decoded, event(key));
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

fn attach(home: &Path) -> RuntimeConfig {
    RuntimeConfig::with_home(home, PROJECT, SpawnStrategy::AttachOnly)
}

fn settings_applied(support: GenericEventSupport) -> bool {
    match support {
        GenericEventSupport::Supported {
            settings_applied, ..
        } => settings_applied,
        other => panic!("expected Supported, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// A real daemon started by the test, outside any runtime.

struct RealDaemon {
    socket: PathBuf,
    handle: ServeHandle,
    task: tokio::task::JoinHandle<Result<(), kindling_server::ServerError>>,
}

async fn real_daemon(home: &Path, socket: &str, quota: Option<u64>) -> RealDaemon {
    let config = ServerConfig {
        socket_path: home.join(socket),
        kindling_home: home.to_path_buf(),
        pid_path: home.join("kindling.pid"),
        port_path: home.join("kindling.port"),
        idle_timeout: Duration::from_secs(3600),
        transport: kindling_server::Transport::default(),
    };
    let mut options = ServeOptions::default();
    options.generic_events.project_quota_bytes = quota;
    let socket = config.socket_path.clone();
    let (control, handle) = serve_control();
    let task = tokio::spawn(serve_with_options(config, options, control));
    assert!(handle.ready().await, "daemon never became ready");
    RealDaemon {
        socket,
        handle,
        task,
    }
}

impl RealDaemon {
    async fn stop(self) {
        self.handle.shutdown();
        let _ = self.task.await;
    }
}

// ---------------------------------------------------------------------------
// Request parsing shared by the proxy and the scripted daemon.

struct Request {
    line: String,
    headers: Vec<String>,
    body: Vec<u8>,
}

impl Request {
    fn read(reader: &mut BufReader<UnixStream>) -> Option<Self> {
        let mut line = String::new();
        if reader.read_line(&mut line).ok()? == 0 {
            return None;
        }
        let mut headers = Vec::new();
        let mut content_length = 0usize;
        loop {
            let mut header = String::new();
            if reader.read_line(&mut header).ok()? == 0 {
                return None;
            }
            if header == "\r\n" {
                break;
            }
            if let Some((name, value)) = header.split_once(':') {
                if name.eq_ignore_ascii_case("content-length") {
                    content_length = value.trim().parse().unwrap_or(0);
                }
            }
            headers.push(header);
        }
        let mut body = vec![0u8; content_length];
        reader.read_exact(&mut body).ok()?;
        Some(Self {
            line,
            headers,
            body,
        })
    }

    fn path(&self) -> &str {
        self.line.split_whitespace().nth(1).unwrap_or("")
    }

    fn is_health(&self) -> bool {
        self.path() == "/v1/health"
    }

    fn is_generic_send(&self) -> bool {
        self.line.starts_with("POST ") && self.path().starts_with("/v1/generic-events")
    }
}

/// The (path, body) of one generic-event send.
type SentRequest = (String, Vec<u8>);

#[derive(Clone, Default)]
struct Counts {
    health: Arc<AtomicUsize>,
    generic: Arc<AtomicUsize>,
    /// (path, body) of every generic-event send, in arrival order.
    sent: Arc<Mutex<Vec<SentRequest>>>,
}

impl Counts {
    fn count(&self, request: &Request) {
        if request.is_health() {
            self.health.fetch_add(1, Ordering::SeqCst);
        } else if request.is_generic_send() {
            self.sent
                .lock()
                .unwrap()
                .push((request.path().to_owned(), request.body.clone()));
            self.generic.fetch_add(1, Ordering::SeqCst);
        }
    }

    /// The (path, body) of every generic-event send so far.
    fn sent(&self) -> Vec<SentRequest> {
        self.sent.lock().unwrap().clone()
    }

    /// (health calls, generic-event sends)
    fn get(&self) -> (usize, usize) {
        (
            self.health.load(Ordering::SeqCst),
            self.generic.load(Ordering::SeqCst),
        )
    }
}

// ---------------------------------------------------------------------------
// A counting proxy in front of a real daemon. Pointing it at another daemon
// is a replacement the runtime did not cause.

struct Proxy {
    upstream: Arc<Mutex<PathBuf>>,
    counts: Counts,
}

impl Proxy {
    fn start(socket: &Path, upstream: &Path) -> Self {
        let listener = UnixListener::bind(socket).unwrap();
        let upstream = Arc::new(Mutex::new(upstream.to_path_buf()));
        let counts = Counts::default();
        let (target, tally) = (Arc::clone(&upstream), counts.clone());
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else { return };
                let upstream = target.lock().unwrap().clone();
                let tally = tally.clone();
                std::thread::spawn(move || forward(stream, &upstream, &tally));
            }
        });
        Self { upstream, counts }
    }

    fn point_at(&self, upstream: &Path) {
        *self.upstream.lock().unwrap() = upstream.to_path_buf();
    }
}

fn forward(stream: UnixStream, upstream: &Path, counts: &Counts) {
    let mut writer = stream.try_clone().unwrap();
    let mut reader = BufReader::new(stream);
    let Some(request) = Request::read(&mut reader) else {
        return;
    };
    counts.count(&request);
    let Ok(mut daemon) = UnixStream::connect(upstream) else {
        return;
    };
    // One request per connection: ask the daemon to close after answering,
    // then relay its bytes unchanged.
    let mut raw = request.line.clone().into_bytes();
    raw.extend_from_slice(b"connection: close\r\n");
    for header in &request.headers {
        raw.extend_from_slice(header.as_bytes());
    }
    raw.extend_from_slice(b"\r\n");
    raw.extend_from_slice(&request.body);
    if daemon.write_all(&raw).is_ok() {
        let _ = std::io::copy(&mut daemon, &mut writer);
    }
}

// ---------------------------------------------------------------------------
// A scripted daemon: its instance header, features and keyed answers are set
// by the test.

#[derive(Default)]
struct Script {
    instance: Option<String>,
    features: Value,
    /// Answers for the next generic-event sends: (status, body, instance).
    /// When empty, a daemon with features commits and one without answers 404.
    sends: VecDeque<(u16, String, Option<String>)>,
    /// Hold the next health answer until the test releases it.
    hold_next_health: Option<std::sync::mpsc::Receiver<()>>,
}

struct Scripted {
    script: Arc<Mutex<Script>>,
    counts: Counts,
}

fn feature() -> Value {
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

fn receipt() -> String {
    json!({
        "eventId": "event-1",
        "envelopeVersion": 1,
        "schemaName": "example.audit",
        "schemaVersion": 1,
        "key": "k",
        "scope": {"projectId": "000000000000"},
        "digest": "sha256:example",
        "committedAt": 1,
    })
    .to_string()
}

impl Scripted {
    /// Hold the next health answer, picking its instance when the request
    /// arrives, until the returned sender sends or is dropped.
    fn hold_next_health(&self) -> std::sync::mpsc::Sender<()> {
        let (release, held) = std::sync::mpsc::channel();
        self.script.lock().unwrap().hold_next_health = Some(held);
        release
    }

    /// Wait until the daemon has counted `health` health calls.
    async fn wait_for_health(&self, health: usize) {
        for _ in 0..1000 {
            if self.counts.get().0 >= health {
                return;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        panic!("the daemon never saw {health} health calls");
    }

    fn start(home: &Path, instance: Option<&str>, features: Value) -> Self {
        let listener = UnixListener::bind(home.join("kindling.sock")).unwrap();
        let script = Arc::new(Mutex::new(Script {
            instance: instance.map(str::to_owned),
            features,
            ..Script::default()
        }));
        let counts = Counts::default();
        let (shared, tally) = (Arc::clone(&script), counts.clone());
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else { return };
                let (shared, tally) = (Arc::clone(&shared), tally.clone());
                std::thread::spawn(move || answer(stream, &shared, &tally));
            }
        });
        Self { script, counts }
    }

    /// Become a different daemon: another instance header and features.
    fn replace(&self, instance: Option<&str>, features: Value) {
        let mut script = self.script.lock().unwrap();
        script.instance = instance.map(str::to_owned);
        script.features = features;
    }
}

fn answer(stream: UnixStream, script: &Mutex<Script>, counts: &Counts) {
    let mut writer = stream.try_clone().unwrap();
    let mut reader = BufReader::new(stream);
    let Some(request) = Request::read(&mut reader) else {
        return;
    };
    // The instance is the one answering when the request arrives, so a
    // held answer comes from the daemon that was replaced meanwhile. It is
    // counted once its instance is picked, so a test that sees the count can
    // replace the daemon without racing that choice.
    let (status, body, instance, hold) = {
        let mut script = script.lock().unwrap();
        counts.count(&request);
        if request.is_health() {
            let body = json!({
                "version": "0.5.0",
                "schemaVersion": kindling_store::wire_version(),
                "supportedKinds": [],
                "storagePath": "",
                "kindRegistry": [],
                "features": script.features,
            })
            .to_string();
            let hold = script.hold_next_health.take();
            (200, body, script.instance.clone(), hold)
        } else if request.is_generic_send() {
            let has_feature = script.features.as_array().is_some_and(|f| !f.is_empty());
            let (status, body, instance) = script.sends.pop_front().unwrap_or_else(|| {
                if has_feature {
                    (201, receipt(), script.instance.clone())
                } else {
                    (404, String::new(), script.instance.clone())
                }
            });
            (status, body, instance, None)
        } else {
            (404, String::new(), script.instance.clone(), None)
        }
    };
    if let Some(held) = hold {
        let _ = held.recv();
    }
    let mut response = format!(
        "HTTP/1.1 {status} Test\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n",
        body.len()
    );
    if let Some(instance) = instance {
        response.push_str(&format!("x-kindling-instance: {instance}\r\n"));
    }
    response.push_str("\r\n");
    response.push_str(&body);
    let _ = writer.write_all(response.as_bytes());
}

// ---------------------------------------------------------------------------

/// The start probe's answer is cached for its daemon instance, so writes to a
/// daemon that does not change make no health call at all.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fifty_writes_to_a_stable_daemon_make_no_health_call_after_the_start_probe() {
    let home = tempfile::tempdir().unwrap();
    let daemon = real_daemon(home.path(), "a.sock", None).await;
    let proxy = Proxy::start(&home.path().join("kindling.sock"), &daemon.socket);
    let runtime = Runtime::start(attach(home.path())).await.unwrap();
    assert_eq!(proxy.counts.get(), (1, 0), "the start probe");

    for i in 0..50 {
        runtime
            .append_generic_event(&event(&format!("k{i:02}")), &opts())
            .await
            .unwrap();
    }
    assert_eq!(proxy.counts.get(), (1, 50));
    runtime.shutdown().await.unwrap();
    daemon.stop().await;
}

/// A daemon replaced from outside, with another quota, is revealed by the
/// first response it sends (the write's own, returned unchanged). The next
/// keyed write re-checks once, and `settings_applied` is recomputed from the
/// daemon that answered.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_external_replacement_with_another_quota_is_rechecked_once() {
    let home = tempfile::tempdir().unwrap();
    let first = real_daemon(home.path(), "a.sock", None).await;
    let proxy = Proxy::start(&home.path().join("kindling.sock"), &first.socket);
    let runtime = Runtime::start(attach(home.path())).await.unwrap();
    assert!(settings_applied(
        runtime.generic_event_support().await.unwrap()
    ));
    runtime
        .append_generic_event(&event("k1"), &opts())
        .await
        .unwrap();
    assert_eq!(proxy.counts.get(), (2, 1), "the probe and one support call");

    first.stop().await;
    let second = real_daemon(home.path(), "b.sock", Some(1 << 20)).await;
    proxy.point_at(&second.socket);

    // Revealed by the write's own response: nothing to re-check before it.
    runtime
        .append_generic_event(&event("k2"), &opts())
        .await
        .unwrap();
    assert_eq!(proxy.counts.get(), (2, 2));
    // Re-checked once, before the next keyed write, then steady again.
    runtime
        .append_generic_event(&event("k3"), &opts())
        .await
        .unwrap();
    assert_eq!(proxy.counts.get(), (3, 3), "exactly one re-check");
    runtime
        .append_generic_event(&event("k4"), &opts())
        .await
        .unwrap();
    assert_eq!(proxy.counts.get(), (3, 4));

    assert!(
        !settings_applied(runtime.generic_event_support().await.unwrap()),
        "the replacement advertises another quota"
    );
    assert_eq!(proxy.counts.get(), (4, 4));
    runtime.shutdown().await.unwrap();
    second.stop().await;
}

/// A replacement without the feature (a 0.4-like daemon, with no instance
/// header) gets a local `Unsupported` after one check, and receives nothing.
#[tokio::test]
async fn a_04_like_replacement_is_unsupported_after_one_check_and_receives_nothing() {
    let home = tempfile::tempdir().unwrap();
    let daemon = Scripted::start(home.path(), Some("a"), feature());
    let runtime = Runtime::start(attach(home.path())).await.unwrap();
    runtime
        .append_generic_event(&event("k1"), &opts())
        .await
        .unwrap();
    assert_eq!(daemon.counts.get(), (1, 1));

    daemon.replace(None, json!([]));
    // Any response reveals the change; here, a read.
    runtime.client().health().await.unwrap();
    assert_eq!(daemon.counts.get(), (2, 1));

    let append = runtime.append_generic_event(&event("k2"), &opts()).await;
    assert!(
        matches!(append, Err(AppendEventError::Unsupported { .. })),
        "{append:?}"
    );
    assert_eq!(daemon.counts.get(), (3, 1), "one check, nothing sent");

    // An unsupported answer is never cached: the next write asks again.
    let forget = runtime
        .forget_generic_event("example.audit", "k2", &opts())
        .await;
    assert!(
        matches!(forget, Err(ForgetEventError::Unsupported { .. })),
        "{forget:?}"
    );
    assert_eq!(daemon.counts.get(), (4, 1));
    runtime.shutdown().await.unwrap();
}

/// A daemon that names no instance can never be shown unchanged, so every
/// keyed write after the first costs one check (the first uses the start
/// probe's answer, which nothing has followed).
#[tokio::test]
async fn a_headerless_daemon_with_the_feature_costs_one_check_per_write() {
    let home = tempfile::tempdir().unwrap();
    let daemon = Scripted::start(home.path(), None, feature());
    let runtime = Runtime::start(attach(home.path())).await.unwrap();
    assert_eq!(daemon.counts.get(), (1, 0));

    runtime
        .append_generic_event(&event("k1"), &opts())
        .await
        .unwrap();
    assert_eq!(daemon.counts.get(), (1, 1));
    for (i, key) in ["k2", "k3", "k4", "k5"].into_iter().enumerate() {
        runtime
            .append_generic_event(&event(key), &opts())
            .await
            .unwrap();
        assert_eq!(daemon.counts.get(), (2 + i, 2 + i), "write {key}");
    }
    runtime.shutdown().await.unwrap();
}

/// A response from the old daemon that arrives after its replacement has
/// answered moves the generation: it invalidates the cache instead of making
/// the old answer current.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_late_response_from_the_old_daemon_leaves_the_cache_invalid() {
    let home = tempfile::tempdir().unwrap();
    let daemon = Scripted::start(home.path(), Some("a"), feature());
    let runtime = Runtime::start(attach(home.path())).await.unwrap();
    assert_eq!(daemon.counts.get(), (1, 0));

    // A slow read is accepted by "a", which is then replaced by "b".
    let release = daemon.hold_next_health();
    let late = tokio::spawn({
        let client = runtime.client().clone();
        async move { client.health().await }
    });
    daemon.wait_for_health(2).await;
    assert_eq!(daemon.counts.get(), (2, 0), "the slow read reached \"a\"");
    daemon.replace(Some("b"), feature());

    // "b" is revealed by k1's own response; k2 re-checks once; k3 is steady.
    for key in ["k1", "k2", "k3"] {
        runtime
            .append_generic_event(&event(key), &opts())
            .await
            .unwrap();
    }
    assert_eq!(daemon.counts.get(), (3, 3));

    // The late answer from "a" arrives.
    release.send(()).unwrap();
    late.await.unwrap().unwrap();
    assert_eq!(
        runtime
            .client()
            .daemon_observation()
            .instance
            .map(|i| i.to_string()),
        Some("a".to_owned())
    );
    runtime
        .append_generic_event(&event("k4"), &opts())
        .await
        .unwrap();
    assert_eq!(
        daemon.counts.get(),
        (4, 4),
        "the late answer forced a re-check"
    );
    runtime.shutdown().await.unwrap();
}

/// A support check answered late by the old daemon, after its replacement
/// has been seen, is never cached: another daemon answered while it was in
/// flight, so the next keyed write checks again instead of trusting it. Here
/// the replacement is 0.4-like, so that check finds no feature and nothing
/// is sent.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_late_support_answer_from_the_old_daemon_is_never_cached() {
    let home = tempfile::tempdir().unwrap();
    let daemon = Scripted::start(home.path(), Some("a"), feature());
    let runtime = Arc::new(Runtime::start(attach(home.path())).await.unwrap());
    assert_eq!(daemon.counts.get(), (1, 0));

    // A support check is accepted by "a" and held.
    let release = daemon.hold_next_health();
    let check = tokio::spawn({
        let runtime = Arc::clone(&runtime);
        async move { runtime.generic_event_support().await }
    });
    daemon.wait_for_health(2).await;

    // "a" is replaced by a 0.4-like daemon, and a read reveals it.
    daemon.replace(None, json!([]));
    runtime.client().health().await.unwrap();
    assert_eq!(daemon.counts.get(), (3, 0));

    // "a"'s answer arrives last, at the newest generation.
    release.send(()).unwrap();
    assert!(matches!(
        check.await.unwrap().unwrap(),
        GenericEventSupport::Supported { .. }
    ));

    let append = runtime.append_generic_event(&event("k1"), &opts()).await;
    assert!(
        matches!(append, Err(AppendEventError::Unsupported { .. })),
        "{append:?}"
    );
    assert_eq!(daemon.counts.get(), (4, 0), "re-checked; nothing sent");
    Arc::into_inner(runtime).unwrap().shutdown().await.unwrap();
}

/// An identity change between a write's two attempts changes nothing about
/// recovery: exactly two sends and no check between them. The change is
/// re-checked before the next keyed write.
#[tokio::test]
async fn recovery_across_an_identity_change_sends_twice_and_never_checks_between() {
    let home = tempfile::tempdir().unwrap();
    let daemon = Scripted::start(home.path(), Some("a"), feature());
    let runtime = Runtime::start(attach(home.path())).await.unwrap();
    runtime
        .append_generic_event(&event("k1"), &opts())
        .await
        .unwrap();
    assert_eq!(daemon.counts.get(), (1, 1));

    {
        let mut script = daemon.script.lock().unwrap();
        script.instance = Some("b".into());
        script
            .sends
            .push_back((502, String::new(), Some("a".into())));
        script.sends.push_back((201, receipt(), Some("b".into())));
    }
    let receipt = runtime
        .append_generic_event(&event("k2"), &opts())
        .await
        .unwrap();
    assert_eq!(receipt.event_id, "event-1");
    assert_eq!(daemon.counts.get(), (1, 3), "two sends, no check between");
    // The attempt answered by "a" and the recovery answered by "b" carry the
    // same request, byte for byte.
    let sent = daemon.counts.sent();
    let [_, (first_path, original), (resent_path, resent)] = sent.as_slice() else {
        panic!("expected three sends, got {}", sent.len());
    };
    assert_eq!(first_path, "/v1/generic-events");
    assert_eq!(resent_path, "/v1/generic-events");
    assert_sends_event(original, "k2");
    assert_eq!(
        resent, original,
        "the re-send to \"b\" must be byte-identical"
    );
    assert_sends_event(resent, "k2");

    runtime
        .append_generic_event(&event("k3"), &opts())
        .await
        .unwrap();
    assert_eq!(
        daemon.counts.get(),
        (2, 4),
        "one re-check before the next write"
    );
    runtime.shutdown().await.unwrap();
}

/// `settings_applied` has its own-daemon ground only when the answer came
/// from the runtime's own embedded daemon instance. Another daemon now behind
/// the same socket is judged by its quota, although the runtime's own daemon
/// still runs.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_own_daemon_ground_is_attributed_by_the_answering_instance() {
    let home = tempfile::tempdir().unwrap();
    let mut config = RuntimeConfig::with_home(home.path(), PROJECT, SpawnStrategy::Embedded);
    // A floor is never comparable, so only the own-daemon ground can apply.
    config.generic_events = settings(Some(1 << 20), Some(0));
    let runtime = Runtime::start(config).await.unwrap();
    assert!(runtime.spawned_embedded_daemon());
    assert!(settings_applied(
        runtime.generic_event_support().await.unwrap()
    ));

    // A daemon started elsewhere takes over the socket path; the runtime's own
    // daemon keeps running on its unlinked socket.
    let other_home = tempfile::tempdir().unwrap();
    let other = real_daemon(other_home.path(), "o.sock", Some(1 << 20)).await;
    std::fs::remove_file(home.path().join("kindling.sock")).unwrap();
    let proxy = Proxy::start(&home.path().join("kindling.sock"), &other.socket);

    assert!(
        !settings_applied(runtime.generic_event_support().await.unwrap()),
        "another daemon's answer is not the runtime's own"
    );
    runtime
        .append_generic_event(&event("k1"), &opts())
        .await
        .unwrap();
    assert_eq!(proxy.counts.get(), (1, 1));
    runtime.shutdown().await.unwrap();
    other.stop().await;
}
