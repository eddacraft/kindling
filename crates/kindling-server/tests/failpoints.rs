//! Failpoint crash suite (KINTEG-015d): a daemon process that dies at a named
//! point in the keyed append, and what a client sees across the restart.
//!
//! Build with `--features test-failpoints`. The test binary re-executes
//! itself as the daemon: [`child_daemon`] serves when
//! `KINDLING_FAILPOINT_CHILD_HOME` is set and is a no-op otherwise. With
//! `KINDLING_FAILPOINT=<name>` the child ends with
//! [`kindling_service::FAILPOINT_EXIT_CODE`] at that point. The daemon uses
//! its platform transport: a Unix socket, or loopback TCP on Windows.
//!
//! These tests prove receipt, replay and recovery behaviour across a process
//! crash, not power-loss durability.

use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use kindling_client::{
    AppendEventError, Client, ClientConfig, GenericEvent, GenericEventLookup, GenericEventOptions,
    ScopeIds, Spawner, Transport,
};
use kindling_server::{serve, ServerConfig};

const PROJECT: &str = "/tmp/kindling-failpoints/project";
const CHILD_HOME: &str = "KINDLING_FAILPOINT_CHILD_HOME";

fn server_config(home: &Path) -> ServerConfig {
    ServerConfig {
        socket_path: home.join("kindling.sock"),
        kindling_home: home.to_path_buf(),
        pid_path: home.join("kindling.pid"),
        port_path: home.join("kindling.port"),
        idle_timeout: Duration::from_secs(600),
        transport: kindling_server::Transport::default(),
    }
}

/// The daemon child. Not a test of its own: it returns at once unless the
/// parent set [`CHILD_HOME`].
#[test]
fn child_daemon() {
    let Some(home) = std::env::var_os(CHILD_HOME) else {
        return;
    };
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    let result = runtime.block_on(serve(server_config(Path::new(&home))));
    panic!("the daemon child stopped without a failpoint: {result:?}");
}

struct Daemon {
    child: Child,
}

impl Daemon {
    fn start(home: &Path, failpoint: Option<&str>) -> Self {
        let mut command = Command::new(std::env::current_exe().unwrap());
        command
            .args([
                "child_daemon",
                "--exact",
                "--nocapture",
                "--test-threads",
                "1",
            ])
            .env(CHILD_HOME, home)
            .env_remove("KINDLING_FAILPOINT")
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        if let Some(name) = failpoint {
            command.env("KINDLING_FAILPOINT", name);
        }
        Self {
            child: command.spawn().unwrap(),
        }
    }

    /// Wait for the child to exit and return its code and stderr.
    fn wait_for_exit(mut self, within: Duration) -> (Option<i32>, String) {
        let deadline = Instant::now() + within;
        loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                let mut stderr = String::new();
                if let Some(mut pipe) = self.child.stderr.take() {
                    use std::io::Read;
                    let _ = pipe.read_to_string(&mut stderr);
                }
                return (status.code(), stderr);
            }
            assert!(Instant::now() < deadline, "the daemon child did not exit");
            std::thread::sleep(Duration::from_millis(20));
        }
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
        expected_schema_version: kindling_client::EXPECTED_SCHEMA_VERSION,
        connect_timeout: Duration::from_millis(500),
        poll_interval: Duration::from_millis(10),
        // The test owns the daemon: the client must never start one.
        spawn: Spawner::custom(|| {
            Err(std::io::Error::new(
                std::io::ErrorKind::NotConnected,
                "the failpoint test starts its own daemon",
            ))
        }),
        transport: Transport::default(),
        spawn_log_path: None,
    })
}

async fn wait_until_serving(client: &Client) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while client.health().await.is_err() {
        assert!(Instant::now() < deadline, "the daemon child never answered");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

fn event() -> GenericEvent {
    GenericEvent {
        envelope_version: 1,
        schema_name: "example.audit".into(),
        schema_version: 1,
        key: "crash-1".into(),
        scope_ids: ScopeIds::default(),
        payload: br#"{"step":"crash"}"#.to_vec(),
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

/// Crash the daemon at `failpoint` during one append. Returns what the
/// client saw; asserts the child died at that failpoint.
async fn append_through_a_crash(home: &Path, failpoint: &str) -> AppendEventError {
    let daemon = Daemon::start(home, Some(failpoint));
    let client = client(home);
    wait_until_serving(&client).await;

    let seen = client
        .append_generic_event(&event(), &opts())
        .await
        .expect_err("the daemon died before it could reply");

    let (code, stderr) = daemon.wait_for_exit(Duration::from_secs(10));
    assert_eq!(
        code,
        Some(kindling_service::FAILPOINT_EXIT_CODE),
        "the child must end at the failpoint, not by a panic or an error; stderr: {stderr}"
    );
    assert!(
        stderr.contains(&format!("failpoint {failpoint}")),
        "the child must name the failpoint it died at; stderr: {stderr}"
    );
    seen
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_crash_before_the_insert_leaves_nothing_and_the_retry_inserts() {
    let home = tempfile::tempdir().unwrap();
    let seen = append_through_a_crash(home.path(), "keyed_before_commit").await;
    assert!(
        matches!(seen, AppendEventError::Indeterminate { .. }),
        "a transport failure after send is indeterminate: {seen:?}"
    );

    let _daemon = Daemon::start(home.path(), None);
    let client = client(home.path());
    wait_until_serving(&client).await;
    assert_eq!(
        client
            .lookup_generic_event("example.audit", "crash-1", &opts())
            .await
            .unwrap(),
        GenericEventLookup::NotFound
    );
    let receipt = client
        .append_generic_event(&event(), &opts())
        .await
        .expect("the retry inserts");
    assert_eq!(receipt.key, "crash-1");
    assert_eq!(row_count(home.path()), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_crash_after_the_commit_keeps_the_row_and_the_retry_replays_it() {
    let home = tempfile::tempdir().unwrap();
    let seen = append_through_a_crash(home.path(), "keyed_after_commit").await;
    assert!(
        matches!(seen, AppendEventError::Indeterminate { .. }),
        "a transport failure after send is indeterminate: {seen:?}"
    );

    let _daemon = Daemon::start(home.path(), None);
    let client = client(home.path());
    wait_until_serving(&client).await;
    let found = match client
        .lookup_generic_event("example.audit", "crash-1", &opts())
        .await
        .unwrap()
    {
        GenericEventLookup::Found { receipt, .. } => receipt,
        other => panic!("the committed row must survive the crash: {other:?}"),
    };
    let replay = client
        .append_generic_event(&event(), &opts())
        .await
        .expect("the retry replays");
    assert_eq!(replay.event_id, found.event_id);
    assert_eq!(replay.digest, found.digest);
    assert_eq!(row_count(home.path()), 1);
}
