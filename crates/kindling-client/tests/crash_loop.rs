//! Nightly crash loop (KINTEG-015d): a release `kindling serve` killed with
//! SIGKILL at random moments while a client appends keyed generic events.
//!
//! Ignored by default. Run it against a built binary:
//!
//! ```text
//! cargo build --release -p eddacraft-kindling
//! KINDLING_BIN=target/release/kindling \
//!   cargo test --release -p kindling-client --test crash_loop -- --ignored --nocapture
//! ```
//!
//! `KINDLING_CRASH_ITERATIONS` sets the number of kills (default 20).
//! `KINDLING_CRASH_SEED` replays a run; the seed in use is always printed.
//!
//! Every append the client saw succeed must still be `Found` with the same
//! receipt after every restart. An append cut off by the kill is
//! indeterminate: after the restart it is either `Found` or `NotFound`, and a
//! retry replays or inserts it. These check receipt, replay and recovery
//! across a process crash, not power-loss durability.
#![cfg(unix)]

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use kindling_client::{
    Client, ClientConfig, GenericEvent, GenericEventLookup, GenericEventOptions,
    GenericEventReceipt, ScopeIds, Spawner, Transport, EXPECTED_SCHEMA_VERSION,
};

const PROJECT: &str = "/tmp/kindling-crash-loop/project";
const SCHEMA: &str = "example.crash-loop";
const DEFAULT_ITERATIONS: u64 = 20;

/// SplitMix64: enough randomness for kill timing, and replayable from a seed
/// without a dependency.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn between(&mut self, low: u64, high: u64) -> u64 {
        low + self.next() % (high - low)
    }
}

/// An unset or empty variable is absent: CI passes an empty seed when none is
/// given.
fn env_u64(name: &str) -> Option<u64> {
    let value = std::env::var(name).ok().filter(|value| !value.is_empty())?;
    Some(
        value
            .parse()
            .unwrap_or_else(|_| panic!("{name} must be a whole number, got {value:?}")),
    )
}

struct Daemon {
    child: Child,
}

impl Daemon {
    fn start(bin: &Path, home: &Path) -> Self {
        let child = Command::new(bin)
            .arg("serve")
            .arg("--socket")
            .arg(home.join("kindling.sock"))
            .arg("--kindling-home")
            .arg(home)
            .args(["--idle-timeout", "600", "--daemonize"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::inherit())
            .spawn()
            .unwrap_or_else(|err| panic!("cannot start {}: {err}", bin.display()));
        Self { child }
    }

    /// SIGKILL: no drain, no cleanup, no chance to flush anything.
    fn kill(mut self) {
        self.child.kill().unwrap();
        self.child.wait().unwrap();
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn client(home: &Path) -> Client {
    Client::with_config(ClientConfig {
        socket_path: home.join("kindling.sock"),
        port_path: home.join("kindling.port"),
        project_root: PROJECT.to_string(),
        expected_schema_version: EXPECTED_SCHEMA_VERSION,
        connect_timeout: Duration::from_millis(500),
        poll_interval: Duration::from_millis(10),
        // The loop owns the daemon: the client must never start one.
        spawn: Spawner::custom(|| {
            Err(std::io::Error::new(
                std::io::ErrorKind::NotConnected,
                "the crash loop starts its own daemon",
            ))
        }),
        transport: Transport::Uds,
        spawn_log_path: None,
    })
}

async fn wait_until_serving(client: &Client) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while client.health().await.is_err() {
        assert!(Instant::now() < deadline, "the daemon never answered");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

fn event(key: &str) -> GenericEvent {
    GenericEvent {
        envelope_version: 1,
        schema_name: SCHEMA.into(),
        schema_version: 1,
        key: key.into(),
        scope_ids: ScopeIds::default(),
        payload: format!(r#"{{"key":"{key}"}}"#).into_bytes(),
    }
}

fn opts() -> GenericEventOptions {
    GenericEventOptions::default().with_attempt_timeout(Duration::from_secs(5))
}

fn row_count(home: &Path) -> i64 {
    let store =
        kindling_store::SqliteKindlingStore::open(&kindling_store::project_db_path(home, PROJECT))
            .unwrap();
    store
        .connection()
        .query_row("SELECT COUNT(*) FROM generic_events", [], |row| row.get(0))
        .unwrap()
}

/// What one round of appends left behind.
#[derive(Default)]
struct Round {
    acknowledged: Vec<GenericEventReceipt>,
    /// The append in flight when the daemon died, if any.
    cut_off: Option<String>,
}

/// Append keys `round-<n>-<i>` one after another until an append fails.
async fn append_until_failure(client: Client, round_number: u64, round: Arc<Mutex<Round>>) {
    for index in 0.. {
        let key = format!("round-{round_number}-{index}");
        match client.append_generic_event(&event(&key), &opts()).await {
            Ok(receipt) => {
                assert_eq!(receipt.key, key);
                round.lock().unwrap().acknowledged.push(receipt);
            }
            Err(_) => {
                round.lock().unwrap().cut_off = Some(key);
                return;
            }
        }
    }
}

/// Every acknowledged receipt must be `Found`, byte for byte.
async fn check_receipts(client: &Client, receipts: &BTreeMap<String, GenericEventReceipt>) {
    for (key, expected) in receipts {
        match client.lookup_generic_event(SCHEMA, key, &opts()).await {
            Ok(GenericEventLookup::Found { receipt, .. }) => assert_eq!(
                &receipt, expected,
                "the receipt for {key} changed across a crash"
            ),
            other => panic!("acknowledged key {key} is gone after a crash: {other:?}"),
        }
    }
}

/// Settle an append the kill cut off: it either committed or it did not, and
/// a retry must replay or insert it accordingly.
async fn settle(client: &Client, key: &str) -> GenericEventReceipt {
    let before = client
        .lookup_generic_event(SCHEMA, key, &opts())
        .await
        .unwrap_or_else(|err| panic!("lookup of cut-off key {key} failed: {err:?}"));
    let retry = client
        .append_generic_event(&event(key), &opts())
        .await
        .unwrap_or_else(|err| panic!("retry of cut-off key {key} failed: {err:?}"));
    match before {
        GenericEventLookup::Found { receipt, .. } => {
            assert_eq!(retry, receipt, "the retry of {key} must replay its row");
        }
        GenericEventLookup::NotFound => {}
        other => panic!("cut-off key {key} is neither found nor absent: {other:?}"),
    }
    retry
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "nightly: needs KINDLING_BIN pointing at a built kindling binary"]
async fn crash_loop() {
    let bin = PathBuf::from(
        std::env::var_os("KINDLING_BIN")
            .expect("set KINDLING_BIN to a built kindling binary (cargo build --release)"),
    );
    let iterations = env_u64("KINDLING_CRASH_ITERATIONS").unwrap_or(DEFAULT_ITERATIONS);
    let seed = env_u64("KINDLING_CRASH_SEED").unwrap_or_else(|| {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos() as u64
    });
    eprintln!(
        "crash_loop: KINDLING_CRASH_SEED={seed} KINDLING_CRASH_ITERATIONS={iterations} bin={}",
        bin.display()
    );
    let mut rng = Rng(seed);

    let home = tempfile::tempdir().unwrap();
    let client = client(home.path());
    let mut receipts = BTreeMap::new();
    let mut cut_off: Option<String> = None;

    for round_number in 0..iterations {
        let daemon = Daemon::start(&bin, home.path());
        wait_until_serving(&client).await;

        check_receipts(&client, &receipts).await;
        if let Some(key) = cut_off.take() {
            let receipt = settle(&client, &key).await;
            receipts.insert(key, receipt);
        }

        let round = Arc::new(Mutex::new(Round::default()));
        let appender = tokio::spawn(append_until_failure(
            client.clone(),
            round_number,
            round.clone(),
        ));
        tokio::time::sleep(Duration::from_millis(rng.between(5, 250))).await;
        daemon.kill();
        tokio::time::timeout(Duration::from_secs(30), appender)
            .await
            .expect("the appender did not notice the daemon died")
            .unwrap();

        let mut round = round.lock().unwrap();
        for receipt in round.acknowledged.drain(..) {
            receipts.insert(receipt.key.clone(), receipt);
        }
        cut_off = round.cut_off.take();
    }

    let _daemon = Daemon::start(&bin, home.path());
    wait_until_serving(&client).await;
    check_receipts(&client, &receipts).await;
    if let Some(key) = cut_off.take() {
        let receipt = settle(&client, &key).await;
        receipts.insert(key, receipt);
    }
    assert_eq!(
        row_count(home.path()),
        receipts.len() as i64,
        "every row must belong to a settled append, and every settled append to a row"
    );
    eprintln!(
        "crash_loop: {} kills, {} receipts intact",
        iterations,
        receipts.len()
    );
}
