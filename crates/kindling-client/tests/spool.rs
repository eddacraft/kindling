#![cfg(feature = "spool")]
//! Integration tests for the `spool` module against an in-process daemon.
//!
//! "Daemon up" cases use a real `kindling-server` on a temp socket
//! ([`support::TestDaemon`]). "Daemon down" cases point the client at a socket
//! with no listener plus a spawner that fails, so every call resolves to
//! `ClientError::Unavailable` ([`support::down_client`]).

#[path = "spool_support.rs"]
mod support;

use std::io::Write;
use std::path::PathBuf;

use kindling_client::spool::{AppendOutcome, SpoolConfig, SpoolEntry, SpoolError, SpooledClient};
use kindling_client::{Client, ClientConfig, ClientError, Spawner, Transport};
use kindling_types::{CapsuleType, ObservationInput, ObservationKind, RetrieveOptions, ScopeIds};
use serde_json::Value;
use support::{down_client, TestDaemon};
use tempfile::TempDir;

const PROJECT: &str = "/tmp/kindling-spool-test/project";

fn message_input(content: &str) -> ObservationInput {
    ObservationInput {
        id: None,
        kind: ObservationKind::Message,
        content: content.to_string(),
        provenance: None,
        ts: None,
        scope_ids: ScopeIds {
            session_id: Some("s1".to_string()),
            repo_id: Some(PROJECT.to_string()),
            ..Default::default()
        },
        redacted: None,
    }
}

/// The capsule replay-order tests attach to. The daemon links each observation
/// to its capsule at the next `seq` as the append arrives, and returns
/// `observation_ids` in `seq` order, so the capsule records delivery order
/// whatever `ts` or id each observation carries.
const REPLAY_CAPSULE: &str = "spool-replay-order";

/// Open the replay-order session capsule on the daemon behind `client`.
async fn open_replay_capsule(client: &Client) {
    client
        .open_capsule(
            CapsuleType::Session,
            "spool replay order",
            ScopeIds {
                session_id: Some("s1".to_string()),
                repo_id: Some(PROJECT.to_string()),
                ..Default::default()
            },
            Some(REPLAY_CAPSULE.to_string()),
        )
        .await
        .expect("open replay capsule");
}

/// Observation ids in the order the daemon attached them to the replay capsule.
async fn delivery_order(client: &Client) -> Vec<String> {
    let capsule = client
        .get_open_capsule("s1")
        .await
        .expect("get open capsule")
        .expect("replay capsule is open");
    assert_eq!(capsule.id, REPLAY_CAPSULE);
    capsule.observation_ids
}

fn spool_tempdir() -> (TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("spool.ndjson");
    (dir, path)
}

fn retrieve_opts(query: &str) -> RetrieveOptions {
    RetrieveOptions {
        query: query.to_string(),
        scope_ids: ScopeIds {
            session_id: Some("s1".to_string()),
            repo_id: Some(PROJECT.to_string()),
            ..Default::default()
        },
        token_budget: None,
        max_candidates: None,
        include_redacted: None,
        query_mode: None,
        exclude_session_ids: Vec::new(),
    }
}

/// 1. Delivered when the daemon is up: returns `Delivered`, spool stays empty,
/// the observation is retrievable.
#[tokio::test]
async fn delivered_when_daemon_up() {
    let daemon = TestDaemon::start().await;
    let (_dir, spool_path) = spool_tempdir();
    let spooled = SpooledClient::new(daemon.client(PROJECT), spool_path.clone());

    let outcome = spooled
        .append_observation(message_input("delivered needle one"), None, None)
        .await
        .expect("append should not error when daemon is up");

    match outcome {
        AppendOutcome::Delivered(result) => {
            assert_eq!(result.observation.content, "delivered needle one");
            assert!(!result.deduplicated, "first delivery is not a dedup");
        }
        AppendOutcome::Spooled => panic!("expected Delivered, got Spooled"),
    }

    assert!(!spool_path.exists(), "spool file must stay empty when up");
    assert_eq!(spooled.pending_count().unwrap(), 0);

    let res = spooled
        .client()
        .retrieve(retrieve_opts("needle"))
        .await
        .expect("retrieve");
    assert!(
        res.candidates
            .iter()
            .any(|c| matches!(&c.entity,
                kindling_types::RetrievedEntity::Observation(o) if o.content == "delivered needle one")),
        "delivered observation must be retrievable: {res:#?}"
    );
}

/// Daemon-side dedup: appending the same observation id twice is exactly-once.
/// The first append writes (deduplicated=false); the second, carrying DIFFERENT
/// content, is ignored by the daemon — it returns the original stored row with
/// deduplicated=true, and retrieval still surfaces exactly one row.
#[tokio::test]
async fn replay_of_delivered_id_is_a_noop() {
    let daemon = TestDaemon::start().await;
    let (_dir, spool_path) = spool_tempdir();
    let spooled = SpooledClient::new(daemon.client(PROJECT), spool_path);

    // Fixed id so the two appends collide.
    let mut first = message_input("idempotent replay needle");
    first.id = Some("replay-fixed-id".to_string());

    let first_outcome = spooled
        .append_observation(first, None, None)
        .await
        .expect("first append");
    match first_outcome {
        AppendOutcome::Delivered(result) => {
            assert!(!result.deduplicated, "first delivery is a fresh write");
            assert_eq!(result.observation.id, "replay-fixed-id");
            assert_eq!(result.observation.content, "idempotent replay needle");
        }
        AppendOutcome::Spooled => panic!("daemon is up; expected Delivered"),
    }

    // Replay the SAME id with different content (simulating a post-crash spool
    // replay of an already-committed entry).
    let mut replay = message_input("DIFFERENT body that must be ignored");
    replay.id = Some("replay-fixed-id".to_string());

    let replay_outcome = spooled
        .append_observation(replay, None, None)
        .await
        .expect("replay append");
    match replay_outcome {
        AppendOutcome::Delivered(result) => {
            assert!(result.deduplicated, "replay of a stored id must dedup");
            assert_eq!(
                result.observation.content, "idempotent replay needle",
                "dedup returns the original stored row, not the replayed body"
            );
        }
        AppendOutcome::Spooled => panic!("daemon is up; expected Delivered"),
    }

    // Retrieval surfaces exactly ONE matching observation (no duplicate row,
    // and the ignored replay body never landed).
    let res = spooled
        .client()
        .retrieve(retrieve_opts("idempotent"))
        .await
        .expect("retrieve");
    let matches: Vec<&str> = res
        .candidates
        .iter()
        .filter_map(|c| match &c.entity {
            kindling_types::RetrievedEntity::Observation(o) if o.id == "replay-fixed-id" => {
                Some(o.content.as_str())
            }
            _ => None,
        })
        .collect();
    assert_eq!(
        matches,
        vec!["idempotent replay needle"],
        "exactly one row for the id, carrying the original content: {res:#?}"
    );
    assert!(
        !res.candidates.iter().any(|c| matches!(&c.entity,
            kindling_types::RetrievedEntity::Observation(o)
                if o.content == "DIFFERENT body that must be ignored")),
        "the ignored replay body must never have been stored"
    );
}

/// 2. Spooled when the daemon is down: returns `Ok(Spooled)` (no error), one
/// NDJSON line with the stable id.
#[tokio::test]
async fn spooled_when_daemon_down() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("nope.sock");
    let (_spool_dir, spool_path) = spool_tempdir();
    let spooled = SpooledClient::new(down_client(socket, PROJECT), spool_path.clone());

    let outcome = spooled
        .append_observation(message_input("buffered while down"), None, None)
        .await
        .expect("append must NOT error on outage");
    assert!(matches!(outcome, AppendOutcome::Spooled));

    let contents = std::fs::read_to_string(&spool_path).expect("spool file written");
    let lines: Vec<&str> = contents.lines().collect();
    assert_eq!(lines.len(), 1, "exactly one NDJSON line: {contents:?}");

    // The line carries a stable, populated id.
    let entry: Value = serde_json::from_str(lines[0]).expect("valid json line");
    let id = entry["input"]["id"].as_str().expect("input.id present");
    assert!(
        !id.is_empty(),
        "stable id must be populated before spooling"
    );
    assert_eq!(spooled.pending_count().unwrap(), 1);
}

/// A known outage must not trigger a whole-backlog replay attempt for every
/// newly buffered observation. One burst is deliberately shorter than the
/// client's recovery-probe interval.
#[tokio::test]
async fn sustained_outage_burst_bounds_replay_attempts() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("nope.sock");
    let (_spool_dir, spool_path) = spool_tempdir();
    let spooled = SpooledClient::new(down_client(socket, PROJECT), spool_path);

    const BURST: usize = 64;
    for index in 0..BURST {
        let outcome = spooled
            .append_observation(message_input(&format!("outage burst {index}")), None, None)
            .await
            .expect("outage append");
        assert!(matches!(outcome, AppendOutcome::Spooled));
    }

    let status = spooled.spool_status().await.expect("spool status");
    assert_eq!(status.pending_count, BURST);
    assert!(
        status.replay_attempts <= 1,
        "one outage burst made {} replay attempts",
        status.replay_attempts
    );
}

/// Once the retry interval expires, an unavailable-daemon probe must not parse
/// and replay the backlog merely to rediscover the same outage.
#[tokio::test]
async fn sustained_outage_probe_does_not_replay_backlog() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("nope.sock");
    let (_spool_dir, spool_path) = spool_tempdir();
    let spooled = SpooledClient::new(down_client(socket, PROJECT), spool_path);

    spooled
        .append_observation(message_input("before retry interval"), None, None)
        .await
        .unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(1_050)).await;
    spooled
        .append_observation(message_input("after retry interval"), None, None)
        .await
        .unwrap();

    let status = spooled.spool_status().await.unwrap();
    assert_eq!(status.pending_count, 2);
    assert_eq!(status.replay_attempts, 0);
}

/// 3. Flush replays all spooled entries, in order, into the daemon.
#[tokio::test]
async fn flush_replays_in_order() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("nope.sock");
    let (_spool_dir, spool_path) = spool_tempdir();

    // Spool several while down.
    let down = SpooledClient::new(down_client(socket, PROJECT), spool_path.clone());
    let contents = ["flush alpha", "flush bravo", "flush charlie"];
    for c in contents {
        let outcome = down
            .append_observation(message_input(c), Some(REPLAY_CAPSULE.to_string()), None)
            .await
            .unwrap();
        assert!(matches!(outcome, AppendOutcome::Spooled));
    }
    assert_eq!(down.pending_count().unwrap(), 3);
    drop(down);
    let spooled_ids = spool_ids(&spool_path);
    assert_eq!(spooled_ids.len(), 3);

    // Bring the daemon up; build a live spooled client on the same spool file.
    let daemon = TestDaemon::start().await;
    let spooled = SpooledClient::new(daemon.client(PROJECT), spool_path.clone());
    open_replay_capsule(spooled.client()).await;

    let report = spooled.flush().await.expect("flush");
    assert_eq!(report.replayed, 3);
    assert_eq!(report.remaining, 0);
    assert_eq!(spooled.pending_count().unwrap(), 0);
    assert!(!spool_path.exists(), "emptied spool file removed");

    // All retrievable.
    let res = spooled
        .client()
        .retrieve(retrieve_opts("flush"))
        .await
        .expect("retrieve");
    for c in contents {
        assert!(
            res.candidates.iter().any(|cand| matches!(&cand.entity,
                kindling_types::RetrievedEntity::Observation(o) if o.content == c)),
            "replayed observation {c:?} must be retrievable"
        );
    }

    // The daemon received them in spool order.
    assert_eq!(delivery_order(spooled.client()).await, spooled_ids);
}

/// 4. Opportunistic drain: a NEW successful append also drains the backlog;
/// both land, in append order.
#[tokio::test]
async fn opportunistic_drain_on_successful_append() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("nope.sock");
    let (_spool_dir, spool_path) = spool_tempdir();

    // Spool one while down.
    let down = SpooledClient::new(down_client(socket, PROJECT), spool_path.clone());
    down.append_observation(
        message_input("drain backlog first"),
        Some(REPLAY_CAPSULE.to_string()),
        None,
    )
    .await
    .unwrap();
    assert_eq!(down.pending_count().unwrap(), 1);
    drop(down);
    let backlog_ids = spool_ids(&spool_path);

    // Daemon up: a NEW append should drain the backlog then deliver the new one.
    let daemon = TestDaemon::start().await;
    let spooled = SpooledClient::new(daemon.client(PROJECT), spool_path.clone());
    open_replay_capsule(spooled.client()).await;

    let outcome = spooled
        .append_observation(
            message_input("drain new one second"),
            Some(REPLAY_CAPSULE.to_string()),
            None,
        )
        .await
        .expect("append");
    let new_id = match outcome {
        AppendOutcome::Delivered(result) => result.observation.id,
        AppendOutcome::Spooled => panic!("daemon is up; expected Delivered"),
    };
    assert_eq!(spooled.pending_count().unwrap(), 0, "backlog drained");

    // The daemon received the backlog before the new append.
    let expected: Vec<String> = backlog_ids.into_iter().chain([new_id]).collect();
    assert_eq!(delivery_order(spooled.client()).await, expected);

    // Both landed.
    let res = spooled
        .client()
        .retrieve(retrieve_opts("drain"))
        .await
        .expect("retrieve");
    let landed: Vec<&str> = res
        .candidates
        .iter()
        .filter_map(|c| match &c.entity {
            kindling_types::RetrievedEntity::Observation(o) => Some(o.content.as_str()),
            _ => None,
        })
        .collect();
    assert!(
        landed.contains(&"drain backlog first"),
        "backlog observation landed: {landed:?}"
    );
    assert!(
        landed.contains(&"drain new one second"),
        "new observation landed: {landed:?}"
    );
}

/// 5. An Api error (validation rejection) propagates and is NOT spooled.
#[tokio::test]
async fn api_error_propagates_not_spooled() {
    let daemon = TestDaemon::start().await;
    let (_dir, spool_path) = spool_tempdir();
    let spooled = SpooledClient::new(daemon.client(PROJECT), spool_path.clone());

    // Empty content fails service-side validation → 400.
    let bad = ObservationInput {
        id: None,
        kind: ObservationKind::Message,
        content: String::new(),
        provenance: None,
        ts: None,
        scope_ids: ScopeIds {
            session_id: Some("s1".to_string()),
            repo_id: Some(PROJECT.to_string()),
            ..Default::default()
        },
        redacted: None,
    };

    let err = spooled
        .append_observation(bad, None, Some(true))
        .await
        .expect_err("rejected observation must propagate, not spool");
    match err {
        SpoolError::Client(ClientError::Api { status, .. }) => assert_eq!(status, 400),
        other => panic!("expected Client(Api 400), got {other:?}"),
    }

    assert!(
        !spool_path.exists(),
        "rejected observation must NOT be spooled"
    );
    assert_eq!(spooled.pending_count().unwrap(), 0);
}

/// A project-root that is not a valid HTTP header value is a permanent local
/// request error. It must propagate on append and must not be acknowledged as
/// spooled (which would sit unreplayable ahead of later entries).
#[tokio::test]
async fn invalid_project_header_on_append_is_not_spooled() {
    let daemon = TestDaemon::start().await;
    let (_dir, spool_path) = spool_tempdir();
    let invalid_project = "/tmp/kindling-spool-test/project\nwith-newline";
    let spooled = SpooledClient::new(daemon.client(invalid_project), spool_path.clone());

    let err = spooled
        .append_observation(message_input("must not spool"), None, None)
        .await
        .expect_err("invalid header must propagate, not spool");
    match err {
        SpoolError::Client(ClientError::InvalidRequest(msg)) => {
            assert!(
                msg.contains("x-kindling-project"),
                "expected header name in the error, got {msg:?}"
            );
        }
        other => panic!("expected Client(InvalidRequest), got {other:?}"),
    }

    assert!(
        !spool_path.exists(),
        "invalid local request must NOT be spooled"
    );
    assert_eq!(spooled.pending_count().unwrap(), 0);
}

/// Replay through a client with an invalid project-root header must not look
/// like an outage: flush propagates `InvalidRequest` and keeps the remainder,
/// including later entries that were never reached.
#[tokio::test]
async fn invalid_project_header_on_replay_propagates() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("nope.sock");
    let (_spool_dir, spool_path) = spool_tempdir();

    let down = SpooledClient::new(down_client(socket, PROJECT), spool_path.clone());
    down.append_observation(message_input("replay first"), None, None)
        .await
        .unwrap();
    down.append_observation(message_input("replay second"), None, None)
        .await
        .unwrap();
    drop(down);
    assert_eq!(
        std::fs::read_to_string(&spool_path)
            .unwrap()
            .lines()
            .filter(|l| !l.is_empty())
            .count(),
        2
    );

    let daemon = TestDaemon::start().await;
    let invalid_project = "/tmp/kindling-spool-test/project\nwith-newline";
    let bad = SpooledClient::new(daemon.client(invalid_project), spool_path.clone());

    let err = bad
        .flush()
        .await
        .expect_err("invalid header on replay must propagate");
    match err {
        SpoolError::Client(ClientError::InvalidRequest(_)) => {}
        other => panic!("expected Client(InvalidRequest), got {other:?}"),
    }

    assert_eq!(
        bad.pending_count().unwrap(),
        2,
        "remainder must stay buffered"
    );
    let kept = std::fs::read_to_string(&spool_path).unwrap();
    assert_eq!(
        kept.lines().filter(|l| !l.is_empty()).count(),
        2,
        "later entries must remain behind the failed one"
    );
}

/// A backlog entry the real daemon rejects (its capsule does not exist) does
/// not fail the next append, with the default config (no process lock): it
/// moves to `<spool>.dead.ndjson`, and the entry behind it and the new
/// observation are delivered (#346).
#[tokio::test]
async fn rejected_backlog_entry_is_dead_lettered_not_propagated() {
    let daemon = TestDaemon::start().await;
    let (dir, spool_path) = spool_tempdir();
    let mut orphan = spool_entry("orphan capsule entry", Some(now_ms()));
    orphan.capsule_id = Some("no-such-capsule".to_string());
    write_spool(
        &spool_path,
        &[orphan, spool_entry("behind the orphan", Some(now_ms()))],
    );
    let spooled = SpooledClient::new(daemon.client(PROJECT), spool_path.clone());

    let mut outcomes = Vec::new();
    for i in 0..3 {
        let outcome = spooled
            .append_observation(message_input(&format!("after orphan {i}")), None, None)
            .await
            .expect("a rejected backlog entry never fails the append");
        let delivered = matches!(outcome, AppendOutcome::Delivered(_));
        outcomes.push(delivered);
        if delivered {
            break;
        }
    }
    assert_eq!(
        outcomes.last(),
        Some(&true),
        "delivered by the third append"
    );

    assert!(spool_ids(&spool_path).is_empty(), "backlog drained");
    let dead = dir.path().join("spool.ndjson.dead.ndjson");
    assert_eq!(
        spool_ids(&dead),
        vec!["id-orphan capsule entry".to_string()]
    );
    assert_eq!(spooled.loss_counters().await.dead_lettered, 1);
    let landed = landed_contents(spooled.client(), "orphan").await;
    assert!(
        landed.contains(&"behind the orphan".to_string()),
        "landed: {landed:?}"
    );
}

/// 6. Torn trailing line: a hand-written spool whose last line is truncated
/// JSON replays the good entries and does not fail on the torn tail.
#[tokio::test]
async fn flush_tolerates_torn_trailing_line() {
    let (_spool_dir, spool_path) = spool_tempdir();

    // Two good entries + a torn (truncated) trailing line.
    let good = |content: &str| {
        let entry = serde_json::json!({
            "input": message_input(content),
            "capsuleId": Value::Null,
            "validate": Value::Null,
        });
        serde_json::to_string(&entry).unwrap()
    };
    {
        let mut f = std::fs::File::create(&spool_path).unwrap();
        writeln!(f, "{}", good("torn good one")).unwrap();
        writeln!(f, "{}", good("torn good two")).unwrap();
        // Truncated JSON: no closing brace, mid-write crash.
        write!(f, "{{\"input\":{{\"kind\":\"message\",\"content\":\"torn").unwrap();
    }

    // read_spool tolerates the torn tail: pending_count sees 2.
    let daemon = TestDaemon::start().await;
    let spooled = SpooledClient::new(daemon.client(PROJECT), spool_path.clone());
    assert_eq!(
        spooled.pending_count().unwrap(),
        2,
        "torn trailing line skipped"
    );

    let report = spooled
        .flush()
        .await
        .expect("flush must not fail on torn tail");
    assert_eq!(report.replayed, 2);
    assert_eq!(report.remaining, 0);

    let res = spooled
        .client()
        .retrieve(retrieve_opts("torn"))
        .await
        .expect("retrieve");
    let landed: Vec<&str> = res
        .candidates
        .iter()
        .filter_map(|c| match &c.entity {
            kindling_types::RetrievedEntity::Observation(o) => Some(o.content.as_str()),
            _ => None,
        })
        .collect();
    assert!(landed.contains(&"torn good one"), "{landed:?}");
    assert!(landed.contains(&"torn good two"), "{landed:?}");
}

/// 7. `pending_count` reflects spool size as entries are buffered.
#[tokio::test]
async fn pending_count_reflects_spool_size() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("nope.sock");
    let (_spool_dir, spool_path) = spool_tempdir();
    let spooled = SpooledClient::new(down_client(socket, PROJECT), spool_path.clone());

    assert_eq!(
        spooled.pending_count().unwrap(),
        0,
        "empty before any append"
    );

    for expected in 1..=3 {
        spooled
            .append_observation(message_input(&format!("count {expected}")), None, None)
            .await
            .unwrap();
        assert_eq!(spooled.pending_count().unwrap(), expected);
    }
}

/// Spool status surfaces pending count, path, flush time, errors, and replay attempts.
#[tokio::test]
async fn spool_status_after_outage_and_flush() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("nope.sock");
    let (_spool_dir, spool_path) = spool_tempdir();

    let down = SpooledClient::new(down_client(socket, PROJECT), spool_path.clone());
    down.append_observation(message_input("status probe"), None, None)
        .await
        .unwrap();

    let while_down = down.spool_status().await.expect("status while down");
    assert_eq!(while_down.pending_count, 1);
    assert_eq!(while_down.spool_path, spool_path);
    assert!(while_down.last_error.is_some());
    assert_eq!(while_down.replay_attempts, 0);
    assert!(while_down.last_flush_time_ms.is_none());

    drop(down);

    let daemon = TestDaemon::start().await;
    let spooled = SpooledClient::new(daemon.client(PROJECT), spool_path.clone());
    spooled.flush().await.expect("flush after outage");

    let after_flush = spooled.spool_status().await.expect("status after flush");
    assert_eq!(after_flush.pending_count, 0);
    assert_eq!(after_flush.spool_path, spool_path);
    assert!(after_flush.last_flush_time_ms.is_some());
    assert!(after_flush.last_error.is_none());
    assert!(after_flush.replay_attempts >= 1);

    drop(spooled);

    // Passive inspection (CLI path) reads the persisted sidecar.
    let passive = SpooledClient::spool_status_from_path(&spool_path).expect("passive status");
    assert_eq!(passive.pending_count, 0);
    assert_eq!(passive.spool_path, spool_path);
    assert!(passive.last_flush_time_ms.is_some());
    assert!(passive.last_error.is_none());
    assert!(passive.replay_attempts >= 1);
}

/// Spooling succeeds even when the status sidecar cannot be written.
#[tokio::test]
async fn spool_append_succeeds_when_sidecar_unwritable() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("nope.sock");
    let spool_path = dir.path().join("spool.ndjson");
    // Block sidecar writes by occupying the target path with a directory.
    std::fs::create_dir(dir.path().join("spool.ndjson.status.json")).unwrap();

    let spooled = SpooledClient::new(down_client(socket, PROJECT), spool_path.clone());
    let outcome = spooled
        .append_observation(message_input("sidecar blocked"), None, None)
        .await
        .expect("spool must succeed even when sidecar write fails");
    assert!(matches!(outcome, AppendOutcome::Spooled));
    assert_eq!(spooled.pending_count().unwrap(), 1);
}

/// Passive status always reports pending count; corrupt sidecar is ignored.
#[test]
fn spool_status_from_path_tolerates_corrupt_sidecar() {
    let dir = tempfile::tempdir().unwrap();
    let spool_path = dir.path().join("spool.ndjson");
    let entry = serde_json::json!({
        "input": message_input("corrupt sidecar probe"),
    });
    std::fs::write(
        &spool_path,
        format!("{}\n", serde_json::to_string(&entry).unwrap()),
    )
    .unwrap();
    std::fs::write(
        dir.path().join("spool.ndjson.status.json"),
        "not valid json {{{",
    )
    .unwrap();

    let status = SpooledClient::spool_status_from_path(&spool_path).expect("status");
    assert_eq!(status.pending_count, 1);
    assert_eq!(status.replay_attempts, 0);
    assert!(status.last_flush_time_ms.is_none());
}

/// Flush stops at the first connectivity failure, keeping the remainder.
#[tokio::test]
async fn flush_keeps_remainder_when_down() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("nope.sock");
    let (_spool_dir, spool_path) = spool_tempdir();
    let spooled = SpooledClient::new(down_client(socket, PROJECT), spool_path.clone());

    for c in ["a", "b"] {
        spooled
            .append_observation(message_input(c), None, None)
            .await
            .unwrap();
    }

    // Daemon still down: flush replays nothing, keeps both.
    let report = spooled.flush().await.expect("flush while down is ok");
    assert_eq!(report.replayed, 0);
    assert_eq!(report.remaining, 2);
    assert_eq!(spooled.pending_count().unwrap(), 2);
}

/// A prefix of successful replays followed by a connectivity failure must keep
/// the error and retry deadline. A subsequent append during backoff therefore
/// spools without probing health or retrying the remainder.
#[cfg(unix)]
#[tokio::test]
async fn partial_replay_preserves_backoff_on_subsequent_append() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("partial.sock");
    let (_spool_dir, spool_path) = spool_tempdir();

    write_spool(
        &spool_path,
        &[
            spool_entry("partial first", Some(1)),
            spool_entry("partial second", Some(2)),
        ],
    );

    let schema_version = support::schema_version_u32();
    let _server = spawn_one_success_then_outage(socket.clone(), schema_version);

    let spooled = SpooledClient::new(
        Client::with_config(ClientConfig {
            socket_path: socket,
            port_path: PathBuf::from("unused.port"),
            project_root: PROJECT.to_string(),
            expected_schema_version: schema_version,
            connect_timeout: std::time::Duration::from_millis(150),
            poll_interval: std::time::Duration::from_millis(10),
            spawn: Spawner::custom(|| panic!("spawner must not be called")),
            transport: Transport::Uds,
            spawn_log_path: None,
        }),
        spool_path,
    );

    let report = spooled.flush().await.expect("partial flush is ok");
    assert_eq!(report.replayed, 1);
    assert_eq!(report.remaining, 1);

    let after_flush = spooled
        .spool_status()
        .await
        .expect("status after partial flush");
    assert_eq!(after_flush.pending_count, 1);
    assert!(
        after_flush.last_error.is_some(),
        "connectivity error must survive a partial replay"
    );
    assert!(
        after_flush.last_flush_time_ms.is_none(),
        "partial replay must not be recorded as a successful flush"
    );
    assert_eq!(after_flush.replay_attempts, 2);

    let outcome = spooled
        .append_observation(message_input("after partial outage"), None, None)
        .await
        .expect("append during backoff must spool");
    assert!(matches!(outcome, AppendOutcome::Spooled));

    let after_append = spooled.spool_status().await.expect("status after append");
    assert_eq!(after_append.pending_count, 2);
    assert_eq!(
        after_append.replay_attempts, 2,
        "backoff must skip health+flush of the remainder"
    );
    assert!(after_append.last_error.is_some());
}

/// Serve one successful `POST /v1/observations`, then drop later observation
/// posts while still answering `/v1/health`. That lets a cleared backoff probe
/// health and retry the remainder — which this regression must not do.
#[cfg(unix)]
fn spawn_one_success_then_outage(
    socket_path: PathBuf,
    schema_version: u32,
) -> std::thread::JoinHandle<()> {
    let (ready_tx, ready_rx) = std::sync::mpsc::channel();
    let handle = std::thread::spawn(move || {
        let listener =
            std::os::unix::net::UnixListener::bind(&socket_path).expect("bind partial daemon");
        let _ = ready_tx.send(());
        let mut observation_posts = 0usize;
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else {
                break;
            };
            let req = read_http_request(&mut stream);
            let first_line = req.lines().next().unwrap_or("");
            if first_line.starts_with("GET /v1/health") {
                let body = format!(
                    r#"{{"version":"test","schemaVersion":{schema_version},"supportedKinds":[],"storagePath":"/tmp","kindRegistry":[],"projects":[]}}"#
                );
                write_http(&mut stream, "200 OK", &body);
            } else if first_line.starts_with("POST /v1/observations") {
                observation_posts += 1;
                if observation_posts == 1 {
                    let body = r#"{"id":"id-partial-first","kind":"message","content":"partial first","provenance":{},"ts":1,"scopeIds":{},"redacted":false,"deduplicated":false,"redaction":{"count":0,"classes":[]}}"#;
                    write_http(&mut stream, "201 Created", body);
                }
                // Later observation posts: drop the stream for a connectivity error.
            }
        }
    });
    ready_rx.recv().expect("partial daemon started");
    handle
}

#[cfg(unix)]
fn read_http_request(stream: &mut std::os::unix::net::UnixStream) -> String {
    use std::io::Read;

    let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(2)));
    let mut buf = Vec::new();
    let mut tmp = [0u8; 512];
    loop {
        match stream.read(&mut tmp) {
            Ok(0) => break,
            Ok(n) => buf.extend_from_slice(&tmp[..n]),
            Err(_) => break,
        }
        if let Some(header_end) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            let headers = &buf[..header_end];
            let content_len = headers
                .split(|&b| b == b'\n')
                .find_map(|line| {
                    let line = line.strip_suffix(b"\r").unwrap_or(line);
                    let line = std::str::from_utf8(line).ok()?;
                    let (name, value) = line.split_once(':')?;
                    if name.eq_ignore_ascii_case("content-length") {
                        value.trim().parse::<usize>().ok()
                    } else {
                        None
                    }
                })
                .unwrap_or(0);
            if buf.len() >= header_end + 4 + content_len {
                break;
            }
        }
        if buf.len() > 64 * 1024 {
            break;
        }
    }
    String::from_utf8_lossy(&buf).into_owned()
}

#[cfg(unix)]
fn write_http(stream: &mut std::os::unix::net::UnixStream, status: &str, body: &str) {
    use std::io::Write;

    let resp = format!(
        "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = stream.write_all(resp.as_bytes());
    let _ = stream.flush();
    let _ = stream.shutdown(std::net::Shutdown::Both);
}

// --- Retention cap (KINTEG-009) ---------------------------------------------

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64
}

const DAY_MS: i64 = 86_400_000;

/// Build a spool entry with an explicit `spooled_at` stamp.
fn spool_entry(content: &str, spooled_at: Option<i64>) -> SpoolEntry {
    let mut input = message_input(content);
    input.id = Some(format!("id-{content}"));
    SpoolEntry {
        input,
        capsule_id: None,
        validate: None,
        spooled_at,
    }
}

/// Hand-write a spool file (NDJSON, one entry per line) so age can be controlled.
fn write_spool(path: &PathBuf, entries: &[SpoolEntry]) {
    let mut f = std::fs::File::create(path).unwrap();
    for e in entries {
        f.write_all(serde_json::to_string(e).unwrap().as_bytes())
            .unwrap();
        f.write_all(b"\n").unwrap();
    }
    f.flush().unwrap();
}

/// The observation id of each entry still buffered in the spool file, in order.
fn spool_ids(path: &PathBuf) -> Vec<String> {
    std::fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .filter(|l| !l.is_empty())
        .map(|l| {
            let v: Value = serde_json::from_str(l).unwrap();
            v["input"]["id"].as_str().unwrap().to_string()
        })
        .collect()
}

/// The `content` of each entry still buffered in the spool file, in order.
fn spool_contents(path: &PathBuf) -> Vec<String> {
    std::fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .filter(|l| !l.is_empty())
        .map(|l| {
            let v: Value = serde_json::from_str(l).unwrap();
            v["input"]["content"].as_str().unwrap().to_string()
        })
        .collect()
}

/// A byte cap trims the oldest entries on flush even while the daemon is down,
/// keeping a contiguous newest suffix; the retained remainder then drains
/// cleanly once the daemon is up. Covers order preservation + `dropped_count`.
#[tokio::test]
async fn byte_cap_trims_oldest_on_flush_then_drains() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("nope.sock");
    let (_spool_dir, spool_path) = spool_tempdir();

    // Spool four entries while down (no cap yet).
    let down = SpooledClient::new(down_client(socket.clone(), PROJECT), spool_path.clone());
    let all = ["one", "two", "three", "four"];
    for c in all {
        down.append_observation(message_input(c), None, None)
            .await
            .unwrap();
    }
    assert_eq!(down.pending_count().unwrap(), 4);
    drop(down);

    // Cap to ~half the file so the oldest entries must be shed.
    let file_len = std::fs::metadata(&spool_path).unwrap().len();
    let capped = SpooledClient::with_config(
        down_client(socket.clone(), PROJECT),
        SpoolConfig::new(spool_path.clone()).with_max_bytes(file_len / 2),
    );

    // Flush while STILL down: replays nothing, but trims the retained remainder.
    let report = capped.flush().await.expect("flush while down ok");
    assert_eq!(report.replayed, 0);

    let kept = spool_contents(&spool_path);
    assert!(
        !kept.is_empty() && kept.len() < all.len(),
        "expected a partial trim, got {kept:?}"
    );
    // Survivors are the newest contiguous suffix of the original order.
    let expected: Vec<String> = all[all.len() - kept.len()..]
        .iter()
        .map(|s| s.to_string())
        .collect();
    assert_eq!(kept, expected);
    assert!(!kept.contains(&"one".to_string()), "oldest must be dropped");

    let status = capped.spool_status().await.unwrap();
    assert_eq!(status.dropped_count as usize, all.len() - kept.len());
    drop(capped);

    // Daemon up: the retained remainder still drains to zero.
    let daemon = TestDaemon::start().await;
    let live = SpooledClient::with_config(
        daemon.client(PROJECT),
        SpoolConfig::new(spool_path.clone()).with_max_bytes(file_len / 2),
    );
    let report = live.flush().await.expect("drain");
    assert_eq!(report.replayed, kept.len());
    assert_eq!(live.pending_count().unwrap(), 0);
}

/// The outage fast path still enforces configured retention without requiring
/// an explicit flush. It may exceed the target by only the newest NDJSON row.
#[tokio::test]
async fn byte_cap_remains_bounded_during_sustained_outage_appends() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("nope.sock");
    let (_spool_dir, spool_path) = spool_tempdir();
    const MAX_BYTES: u64 = 1_200;
    let spooled = SpooledClient::with_config(
        down_client(socket, PROJECT),
        SpoolConfig::new(spool_path.clone()).with_max_bytes(MAX_BYTES),
    );

    for index in 0..100 {
        spooled
            .append_observation(message_input(&format!("bounded {index}")), None, None)
            .await
            .unwrap();
    }

    let contents = std::fs::read_to_string(&spool_path).unwrap();
    let largest_row = contents.lines().map(str::len).max().unwrap_or(0) as u64 + 1;
    let bytes = std::fs::metadata(&spool_path).unwrap().len();
    assert!(bytes <= MAX_BYTES + largest_row, "{bytes} > bounded cap");
    assert_eq!(
        spooled.pending_count().unwrap(),
        contents.lines().count(),
        "cached count must track retention compaction"
    );
    assert!(spooled.spool_status().await.unwrap().dropped_count > 0);
}

/// An age cap drops the leading run of over-age entries and spares the rest.
#[tokio::test]
async fn age_cap_trims_old_entries_on_flush() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("nope.sock");
    let (_spool_dir, spool_path) = spool_tempdir();

    let now = now_ms();
    write_spool(
        &spool_path,
        &[
            spool_entry("ancient", Some(now - 10 * DAY_MS)),
            spool_entry("stale", Some(now - 8 * DAY_MS)),
            spool_entry("fresh", Some(now - 1_000)),
        ],
    );

    let capped = SpooledClient::with_config(
        down_client(socket, PROJECT),
        SpoolConfig::new(spool_path.clone()).with_max_age_ms(7 * DAY_MS),
    );
    let report = capped.flush().await.expect("flush while down ok");
    assert_eq!(report.replayed, 0);
    assert_eq!(spool_contents(&spool_path), vec!["fresh"]);
    assert_eq!(capped.spool_status().await.unwrap().dropped_count, 2);
}

/// A legacy entry (no `spooled_at`) at the front blocks the age trim — it is
/// never age-dropped, and it shields the entries behind it too.
#[tokio::test]
async fn legacy_entry_without_stamp_blocks_age_trim() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("nope.sock");
    let (_spool_dir, spool_path) = spool_tempdir();

    let now = now_ms();
    write_spool(
        &spool_path,
        &[
            spool_entry("legacy", None),
            spool_entry("ancient", Some(now - 30 * DAY_MS)),
        ],
    );

    let capped = SpooledClient::with_config(
        down_client(socket, PROJECT),
        SpoolConfig::new(spool_path.clone()).with_max_age_ms(7 * DAY_MS),
    );
    capped.flush().await.expect("flush while down ok");
    assert_eq!(spool_contents(&spool_path), vec!["legacy", "ancient"]);
    assert_eq!(capped.spool_status().await.unwrap().dropped_count, 0);
}

/// The default (`SpooledClient::new`, no caps) never trims — existing behaviour.
#[tokio::test]
async fn unbounded_default_keeps_all_on_flush() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("nope.sock");
    let (_spool_dir, spool_path) = spool_tempdir();

    let down = SpooledClient::new(down_client(socket, PROJECT), spool_path.clone());
    for c in ["a", "b", "c"] {
        down.append_observation(message_input(c), None, None)
            .await
            .unwrap();
    }
    let report = down.flush().await.expect("flush while down ok");
    assert_eq!(report.remaining, 3);
    assert_eq!(down.spool_status().await.unwrap().dropped_count, 0);
}

// --- File robustness (#346, slice 346a) -------------------------------------

/// Contents of every observation the daemon behind `client` returns for `query`.
async fn landed_contents(client: &Client, query: &str) -> Vec<String> {
    let res = client
        .retrieve(retrieve_opts(query))
        .await
        .expect("retrieve");
    res.candidates
        .iter()
        .filter_map(|c| match &c.entity {
            kindling_types::RetrievedEntity::Observation(o) => Some(o.content.clone()),
            _ => None,
        })
        .collect()
}

/// Names of leftover temp files (`*.tmp-*`) in `dir`.
fn temp_leftovers(dir: &std::path::Path) -> Vec<String> {
    std::fs::read_dir(dir)
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|name| name.contains(".tmp-"))
        .collect()
}

/// A crash mid-append can leave a torn last line with no newline. The next
/// append must start on its own line, so both the earlier healthy entry and the
/// new one survive and replay.
#[tokio::test]
async fn torn_tail_then_append_keeps_both_entries() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("nope.sock");
    let (_spool_dir, spool_path) = spool_tempdir();

    write_spool(
        &spool_path,
        &[spool_entry("tornappend first", Some(now_ms()))],
    );
    {
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .open(&spool_path)
            .unwrap();
        // Truncated JSON with no trailing newline: a crash mid-write.
        write!(f, "{{\"input\":{{\"kind\":\"message\",\"content\":\"torn").unwrap();
    }

    let down = SpooledClient::new(down_client(socket, PROJECT), spool_path.clone());
    let outcome = down
        .append_observation(message_input("tornappend second"), None, None)
        .await
        .expect("append behind a torn tail");
    assert!(matches!(outcome, AppendOutcome::Spooled));
    drop(down);

    let passive = SpooledClient::spool_status_from_path(&spool_path).expect("passive status");
    assert_eq!(
        passive.pending_count, 2,
        "torn fragment must not swallow the new entry"
    );

    let daemon = TestDaemon::start().await;
    let spooled = SpooledClient::new(daemon.client(PROJECT), spool_path.clone());
    let report = spooled.flush().await.expect("flush");
    assert_eq!(report.replayed, 2);
    assert_eq!(report.remaining, 0);

    let landed = landed_contents(spooled.client(), "tornappend").await;
    assert!(
        landed.contains(&"tornappend first".to_string()),
        "{landed:?}"
    );
    assert!(
        landed.contains(&"tornappend second".to_string()),
        "{landed:?}"
    );
}

/// A malformed line in the middle of the spool must not wedge it: counting,
/// status, append and flush all succeed, and the healthy entries replay.
#[tokio::test]
async fn malformed_middle_line_does_not_wedge_the_spool() {
    let (_spool_dir, spool_path) = spool_tempdir();
    let good =
        |content: &str| serde_json::to_string(&spool_entry(content, Some(now_ms()))).unwrap();
    std::fs::write(
        &spool_path,
        format!(
            "{}\nthis line is not json\n{}\n",
            good("wedge first"),
            good("wedge second")
        ),
    )
    .unwrap();

    // Outage path first: counting, status and spooling must all work.
    let dir = tempfile::tempdir().unwrap();
    let down = SpooledClient::new(
        down_client(dir.path().join("nope.sock"), PROJECT),
        spool_path.clone(),
    );
    assert_eq!(down.pending_count().expect("pending_count"), 2);
    down.spool_status().await.expect("status while down");
    let outcome = down
        .append_observation(message_input("wedge third"), None, None)
        .await
        .expect("append while down");
    assert!(matches!(outcome, AppendOutcome::Spooled));
    let report = down.flush().await.expect("flush while down");
    assert_eq!(report.replayed, 0);
    assert_eq!(report.remaining, 3);
    drop(down);

    let passive = SpooledClient::spool_status_from_path(&spool_path).expect("passive status");
    assert_eq!(passive.pending_count, 3);

    // Daemon back: the next append drains the healthy backlog first.
    let daemon = TestDaemon::start().await;
    let spooled = SpooledClient::new(daemon.client(PROJECT), spool_path.clone());
    assert_eq!(spooled.pending_count().expect("pending_count"), 3);
    let outcome = spooled
        .append_observation(message_input("wedge fourth"), None, None)
        .await
        .expect("append with daemon up");
    assert!(matches!(outcome, AppendOutcome::Delivered(_)));
    assert_eq!(spooled.pending_count().unwrap(), 0);
    spooled.spool_status().await.expect("status after drain");

    let landed = landed_contents(spooled.client(), "wedge").await;
    for content in ["wedge first", "wedge second", "wedge third", "wedge fourth"] {
        assert!(
            landed.contains(&content.to_string()),
            "{content}: {landed:?}"
        );
    }
}

/// The spool's parent directory is created on first spool, private to the
/// user (0700), and every spool file is created 0600.
#[cfg(unix)]
#[tokio::test]
async fn missing_parent_dir_is_created_with_private_modes() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("nope.sock");
    let outer = dir.path().join("state");
    let spool_dir = outer.join("kindling");
    let spool_path = spool_dir.join("spool.ndjson");

    let down = SpooledClient::new(down_client(socket, PROJECT), spool_path.clone());
    for c in ["perm one", "perm two"] {
        let outcome = down
            .append_observation(message_input(c), None, None)
            .await
            .expect("append creates the missing directory");
        assert!(matches!(outcome, AppendOutcome::Spooled));
    }
    // A flush while down rewrites the spool through a temp file.
    down.flush().await.expect("flush while down");

    let mode = |p: &std::path::Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&outer), 0o700, "created parent dirs are 0700");
    assert_eq!(mode(&spool_dir), 0o700, "spool dir is 0700");
    assert_eq!(mode(&spool_path), 0o600, "spool file is 0600");
    assert_eq!(
        mode(&spool_dir.join("spool.ndjson.status.json")),
        0o600,
        "sidecar is 0600"
    );
    assert!(temp_leftovers(&spool_dir).is_empty());
}

/// A failed sidecar persist must not leave its temp file behind.
#[tokio::test]
async fn failed_sidecar_persist_removes_its_temp_file() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("nope.sock");
    let spool_dir = tempfile::tempdir().unwrap();
    let spool_path = spool_dir.path().join("spool.ndjson");
    // A directory where the sidecar should be makes the rename fail.
    std::fs::create_dir(spool_dir.path().join("spool.ndjson.status.json")).unwrap();

    let spooled = SpooledClient::new(down_client(socket, PROJECT), spool_path.clone());
    spooled
        .append_observation(message_input("tmp cleanup"), None, None)
        .await
        .expect("spool must succeed");
    assert_eq!(
        temp_leftovers(spool_dir.path()),
        Vec::<String>::new(),
        "temp sidecar left behind"
    );
}

/// An entry another writer appends while a flush is replaying must survive the
/// flush's commit: only the delivered ids are removed.
#[cfg(unix)]
#[tokio::test]
async fn entry_appended_during_flush_survives_the_commit() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("slow.sock");
    let (_spool_dir, spool_path) = spool_tempdir();

    write_spool(&spool_path, &[spool_entry("partial first", Some(now_ms()))]);

    let schema_version = support::schema_version_u32();
    let (received_rx, release_tx) = spawn_gated_daemon(socket.clone(), schema_version);

    let flusher = SpooledClient::new(
        Client::with_config(ClientConfig {
            socket_path: socket,
            port_path: PathBuf::from("unused.port"),
            project_root: PROJECT.to_string(),
            expected_schema_version: schema_version,
            connect_timeout: std::time::Duration::from_millis(500),
            poll_interval: std::time::Duration::from_millis(10),
            spawn: Spawner::custom(|| panic!("spawner must not be called")),
            transport: Transport::Uds,
            spawn_log_path: None,
        }),
        spool_path.clone(),
    );
    let flush = tokio::spawn(async move { flusher.flush().await });

    // Wait until the replay request is in flight, then append from a second
    // writer on the same spool path.
    tokio::task::spawn_blocking(move || {
        received_rx
            .recv_timeout(std::time::Duration::from_secs(10))
            .expect("replay reached the daemon")
    })
    .await
    .unwrap();
    let other = SpooledClient::new(
        down_client(dir.path().join("nope.sock"), PROJECT),
        spool_path.clone(),
    );
    let mut late = message_input("late arrival");
    late.id = Some("id-late-arrival".to_string());
    let outcome = other
        .append_observation(late, None, None)
        .await
        .expect("second writer spools");
    assert!(matches!(outcome, AppendOutcome::Spooled));

    release_tx.send(()).unwrap();
    let report = flush.await.unwrap().expect("flush");
    assert_eq!(report.replayed, 1);
    assert_eq!(
        spool_ids(&spool_path),
        vec!["id-late-arrival".to_string()],
        "the entry appended during the flush must survive"
    );
}

/// Serve `/v1/health`, and hold the first `POST /v1/observations` until the
/// test releases it. Sends on the returned receiver when that post arrives.
#[cfg(unix)]
fn spawn_gated_daemon(
    socket_path: PathBuf,
    schema_version: u32,
) -> (std::sync::mpsc::Receiver<()>, std::sync::mpsc::Sender<()>) {
    let (ready_tx, ready_rx) = std::sync::mpsc::channel();
    let (received_tx, received_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    std::thread::spawn(move || {
        let listener =
            std::os::unix::net::UnixListener::bind(&socket_path).expect("bind gated daemon");
        let _ = ready_tx.send(());
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else {
                break;
            };
            let req = read_http_request(&mut stream);
            let first_line = req.lines().next().unwrap_or("");
            if first_line.starts_with("GET /v1/health") {
                let body = format!(
                    r#"{{"version":"test","schemaVersion":{schema_version},"supportedKinds":[],"storagePath":"/tmp","kindRegistry":[],"projects":[]}}"#
                );
                write_http(&mut stream, "200 OK", &body);
            } else if first_line.starts_with("POST /v1/observations") {
                let _ = received_tx.send(());
                let _ = release_rx.recv();
                let body = r#"{"id":"id-partial-first","kind":"message","content":"partial first","provenance":{},"ts":1,"scopeIds":{},"redacted":false,"deduplicated":false,"redaction":{"count":0,"classes":[]}}"#;
                write_http(&mut stream, "201 Created", body);
            }
        }
    });
    ready_rx.recv().expect("gated daemon started");
    (received_rx, release_tx)
}

/// Two clients on one spool path must not overwrite each other's counters:
/// each persist merges this process's delta into the sidecar on disk.
#[tokio::test]
async fn sidecar_counters_merge_across_clients() {
    let dir = tempfile::tempdir().unwrap();
    let (_spool_dir, spool_path) = spool_tempdir();
    write_spool(&spool_path, &[spool_entry("merge probe", Some(now_ms()))]);

    let first = SpooledClient::new(
        down_client(dir.path().join("a.sock"), PROJECT),
        spool_path.clone(),
    );
    let second = SpooledClient::new(
        down_client(dir.path().join("b.sock"), PROJECT),
        spool_path.clone(),
    );

    first.flush().await.expect("first flush while down");
    second.flush().await.expect("second flush while down");
    first.flush().await.expect("third flush while down");

    let passive = SpooledClient::spool_status_from_path(&spool_path).expect("passive status");
    assert_eq!(
        passive.replay_attempts, 3,
        "both clients' attempts are kept"
    );
    assert_eq!(
        second.spool_status().await.unwrap().replay_attempts,
        3,
        "live status reflects the merged sidecar"
    );
}

/// The age-retention check time is kept in the sidecar, so a fresh process
/// does not re-read the spool on its first outage append.
#[tokio::test]
async fn retention_check_time_is_persisted_in_the_sidecar() {
    let dir = tempfile::tempdir().unwrap();
    let (_spool_dir, spool_path) = spool_tempdir();
    let down = SpooledClient::with_config(
        down_client(dir.path().join("nope.sock"), PROJECT),
        SpoolConfig::new(spool_path.clone()).with_max_age_ms(DAY_MS),
    );
    for c in ["age one", "age two"] {
        down.append_observation(message_input(c), None, None)
            .await
            .unwrap();
    }
    let sidecar = std::fs::read_to_string(_spool_dir.path().join("spool.ndjson.status.json"))
        .expect("sidecar written");
    let v: Value = serde_json::from_str(&sidecar).unwrap();
    assert!(
        v["lastRetentionCheckMs"].as_i64().is_some(),
        "sidecar must carry lastRetentionCheckMs: {sidecar}"
    );
}

fn write_retention_sidecar(spool_path: &std::path::Path, last_check_ms: i64) {
    let mut sidecar = spool_path.as_os_str().to_owned();
    sidecar.push(".status.json");
    std::fs::write(
        sidecar,
        serde_json::json!({ "replayAttempts": 0, "lastRetentionCheckMs": last_check_ms })
            .to_string(),
    )
    .unwrap();
}

/// A fresh client loads the persisted check time, so it skips an age check
/// another process ran under a second ago.
#[tokio::test]
async fn fresh_client_honours_a_recent_persisted_retention_check() {
    let dir = tempfile::tempdir().unwrap();
    let (_spool_dir, spool_path) = spool_tempdir();
    let now = now_ms();
    write_spool(
        &spool_path,
        &[spool_entry("ancient", Some(now - 10 * DAY_MS))],
    );
    write_retention_sidecar(&spool_path, now);

    let down = SpooledClient::with_config(
        down_client(dir.path().join("nope.sock"), PROJECT),
        SpoolConfig::new(spool_path.clone()).with_max_age_ms(7 * DAY_MS),
    );
    down.append_observation(message_input("new"), None, None)
        .await
        .unwrap();
    assert_eq!(spool_contents(&spool_path), vec!["ancient", "new"]);
}

/// A persisted check time in the future (the clock stepped back) must not
/// switch the age check off.
#[tokio::test]
async fn future_persisted_retention_check_is_ignored() {
    let dir = tempfile::tempdir().unwrap();
    let (_spool_dir, spool_path) = spool_tempdir();
    let now = now_ms();
    write_spool(
        &spool_path,
        &[spool_entry("ancient", Some(now - 10 * DAY_MS))],
    );
    write_retention_sidecar(&spool_path, now + DAY_MS);

    let down = SpooledClient::with_config(
        down_client(dir.path().join("nope.sock"), PROJECT),
        SpoolConfig::new(spool_path.clone()).with_max_age_ms(7 * DAY_MS),
    );
    down.append_observation(message_input("new"), None, None)
        .await
        .unwrap();
    assert_eq!(spool_contents(&spool_path), vec!["new"]);
    let sidecar: Value = serde_json::from_str(
        &std::fs::read_to_string(_spool_dir.path().join("spool.ndjson.status.json")).unwrap(),
    )
    .unwrap();
    assert!(sidecar["lastRetentionCheckMs"].as_i64().unwrap() <= now_ms());
}
