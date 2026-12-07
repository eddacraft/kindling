//! Daemon-mode smoke tests.
//!
//! 1. `serve_binds_and_idle_shuts_down` — `kindling-cli serve` binds the UDS and
//!    cleanly idle-shuts-down within a short timeout (the deviation from the TS
//!    HTTP `serve`).
//! 2. `via_daemon_log_roundtrip` — with a daemon already running on a temp
//!    socket under a temp `HOME`, `kindling-cli --via-daemon log …` routes the
//!    append through the client to the daemon, and the row lands in the
//!    per-project DB the daemon owns.
//! 3. `abandoned_capsule_threshold_*` — `KINDLING_ABANDONED_CAPSULE_HOURS`
//!    sets how long a session capsule may idle before the daemon closes it in
//!    the background after first opening the project.

mod support;

use std::process::Command;
use std::time::Duration;

use kindling_server::{serve, ServerConfig};
use support::{assert_success, json_stdout, stderr, stdout};

/// `serve` should bind the socket and return cleanly once idle.
#[test]
fn serve_binds_and_idle_shuts_down() {
    let home = tempfile::tempdir().unwrap();
    let socket = home.path().join("k.sock");

    let bin = env!("CARGO_BIN_EXE_kindling");
    let mut child = ChildGuard::new(
        Command::new(bin)
            .args([
                "serve",
                "--socket",
                socket.to_string_lossy().as_ref(),
                "--kindling-home",
                home.path().to_string_lossy().as_ref(),
                "--idle-timeout",
                "1",
            ])
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .expect("spawn serve"),
    );

    // Wait for the socket to appear (daemon bound).
    let mut bound = false;
    for _ in 0..400 {
        if socket.exists() {
            bound = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(bound, "daemon never bound the socket");

    // It should idle-shut-down on its own (idle timeout 1s) within a bound.
    let status = wait_with_timeout(child.as_mut(), Duration::from_secs(10));
    assert!(status.is_some(), "serve did not idle-shut-down in time");
    assert!(status.unwrap().success(), "serve exited non-zero");
}

#[cfg(unix)]
#[tokio::test]
async fn serve_replays_and_reads_a_keyed_event_after_restart() {
    use kindling_client::{
        Client, ClientConfig, GenericEvent, GenericEventLookup, GenericEventOptions, ScopeIds,
        Spawner, Transport, EXPECTED_SCHEMA_VERSION,
    };

    let home = tempfile::tempdir().unwrap();
    let socket = home.path().join("keyed.sock");
    let project = "/tmp/kindling-test/keyed-cli-daemon";
    let start = || {
        ChildGuard::new(
            Command::new(env!("CARGO_BIN_EXE_kindling"))
                .arg("serve")
                .arg("--socket")
                .arg(&socket)
                .arg("--kindling-home")
                .arg(home.path())
                .args(["--idle-timeout", "1", "--daemonize"])
                .spawn()
                .expect("spawn serve"),
        )
    };
    let ready = || async {
        tokio::time::timeout(Duration::from_secs(4), async {
            while !socket.exists() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("daemon bound its socket");
    };
    let client = Client::with_config(ClientConfig {
        socket_path: socket.clone(),
        port_path: home.path().join("kindling.port"),
        project_root: project.into(),
        expected_schema_version: EXPECTED_SCHEMA_VERSION,
        connect_timeout: Duration::from_secs(1),
        poll_interval: Duration::from_millis(10),
        spawn: Spawner::Custom(std::sync::Arc::new(|| {
            Err(std::io::Error::other("test daemon was not running"))
        })),
        transport: Transport::Uds,
        spawn_log_path: Some(home.path().join("spawn.log")),
    });
    let event = GenericEvent {
        envelope_version: 1,
        schema_name: "example.audit".into(),
        schema_version: 1,
        key: "serve-restart".into(),
        scope_ids: ScopeIds::default(),
        payload: b"release rehearsal".to_vec(),
    };
    let options = GenericEventOptions::default();

    let mut first = start();
    ready().await;
    let receipt = client.append_generic_event(&event, &options).await.unwrap();
    assert_eq!(
        receipt.scope.project_id,
        kindling_store::project_id(project)
    );
    assert!(wait_with_timeout(first.as_mut(), Duration::from_secs(6))
        .expect("daemon shut down")
        .success());

    let _second = start();
    ready().await;
    let replay = client.append_generic_event(&event, &options).await.unwrap();
    assert_eq!(replay, receipt);
    let found = client
        .lookup_generic_event(&event.schema_name, &event.key, &options)
        .await
        .unwrap();
    assert_eq!(
        found,
        GenericEventLookup::Found {
            receipt,
            payload: event.payload,
        }
    );
}

/// `--via-daemon log` against a running daemon writes to the daemon's DB.
#[tokio::test(flavor = "multi_thread")]
async fn via_daemon_log_roundtrip() {
    let home = tempfile::tempdir().unwrap();
    // The client resolves its socket as `$HOME/.kindling/kindling.sock`, so the
    // daemon's kindling home must be `<HOME>/.kindling` for the two to meet.
    let home_path = home.path().join(".kindling");
    std::fs::create_dir_all(&home_path).unwrap();
    let socket = home_path.join("kindling.sock"); // default name the client expects

    // Start an in-process daemon rooted at this temp home.
    let config = ServerConfig {
        socket_path: socket.clone(),
        kindling_home: home_path.clone(),
        pid_path: home_path.join("kindling.pid"),
        port_path: home_path.join("kindling.port"),
        idle_timeout: Duration::from_secs(3600),
        transport: kindling_server::Transport::default(),
    };
    let handle = tokio::spawn(async move { serve(config).await });

    // Wait for the socket.
    for _ in 0..400 {
        if socket.exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert!(socket.exists(), "daemon socket never appeared");

    // Run the CLI with HOME pointed at the temp home so the client's default
    // socket path resolves to our daemon. The daemon hashes the CLI's project
    // root to a per-project DB under <home>/projects/.
    let bin = env!("CARGO_BIN_EXE_kindling");
    let project_root = std::env::current_dir().unwrap();
    let cli_home = home.path().to_path_buf();
    let out = tokio::task::spawn_blocking({
        let cli_home = cli_home.clone();
        let project_root = project_root.clone();
        move || {
            Command::new(bin)
                .args(["--via-daemon", "log", "daemon hello", "--json"])
                .env("HOME", &cli_home)
                .current_dir(&project_root)
                .output()
                .expect("run cli")
        }
    })
    .await
    .unwrap();

    assert_success(&out);
    let v = json_stdout(&out);
    assert_eq!(v["content"], serde_json::json!("daemon hello"));
    assert_eq!(v["provenance"]["source"], serde_json::json!("cli"));

    // The row landed in the daemon's per-project DB: verify via a `status`
    // against that DB file (in-process, no daemon).
    // The CLI routes by the hooks' project root: the Git toplevel of its cwd
    // (this crate lives inside the kindling repository), else the cwd itself.
    let routed_root = Command::new("git")
        .args(["rev-parse", "--show-toplevel"])
        .current_dir(&project_root)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim_end().to_string())
        .unwrap_or_else(|| project_root.to_string_lossy().into_owned());
    let project_id = kindling_store::project_id(&routed_root);
    let db_path = home_path
        .join("projects")
        .join(&project_id)
        .join("kindling.db");
    assert!(
        db_path.exists(),
        "daemon did not create the project DB: {db_path:?}"
    );

    let status = Command::new(bin)
        .args([
            "status",
            "--json",
            "--db",
            db_path.to_string_lossy().as_ref(),
        ])
        .output()
        .expect("run status");
    let sv: serde_json::Value = serde_json::from_str(&stdout(&status)).unwrap_or_else(|_| {
        panic!(
            "status stdout not JSON: {}\nstderr: {}",
            stdout(&status),
            stderr(&status)
        )
    });
    assert_eq!(sv["counts"]["observations"], serde_json::json!(1));

    handle.abort();
}

/// `--via-daemon <cmd> --db <path>` is rejected for every daemon-backed verb.
///
/// The daemon routes per project root (hashed into a per-project DB), not by an
/// explicit DB file, so honouring `--db` over the daemon is impossible. Rather
/// than silently mis-route to the cwd's project DB, the CLI rejects the
/// combination with a clear, non-zero-exit error mentioning both flags. This
/// rejection happens in `build_client` before any socket connection, so no
/// running daemon is required.
#[test]
fn via_daemon_with_db_is_rejected() {
    let bin = env!("CARGO_BIN_EXE_kindling");
    let db = tempfile::tempdir().unwrap().path().join("explicit.db");
    let db = db.to_string_lossy().into_owned();

    // One representative invocation per daemon-backed verb. Each must fail
    // cleanly (non-zero) with an error naming both `--db` and `--via-daemon`,
    // and must NOT attempt to spawn/contact a daemon.
    let invocations: Vec<Vec<&str>> = vec![
        vec!["--via-daemon", "log", "hello", "--db", &db],
        vec![
            "--via-daemon",
            "capsule",
            "open",
            "--intent",
            "x",
            "--db",
            &db,
        ],
        vec!["--via-daemon", "capsule", "close", "cap_1", "--db", &db],
        vec!["--via-daemon", "search", "query", "--db", &db],
        vec!["--via-daemon", "pin", "observation", "obs_1", "--db", &db],
        vec!["--via-daemon", "unpin", "pin_1", "--db", &db],
        vec!["--via-daemon", "forget", "obs_1", "--db", &db],
        vec!["--via-daemon", "wrap", "--db", &db, "--", "echo", "hi"],
    ];

    for args in invocations {
        let out = Command::new(bin).args(&args).output().expect("run cli");
        assert!(
            !out.status.success(),
            "expected non-zero exit for {args:?}, got success\nstdout: {}\nstderr: {}",
            stdout(&out),
            stderr(&out)
        );
        let err = stderr(&out);
        assert!(
            err.contains("--db") && err.contains("--via-daemon"),
            "error for {args:?} should mention both --db and --via-daemon, got: {err}"
        );
    }
}

/// Start `kindling serve` with `KINDLING_ABANDONED_CAPSULE_HOURS` set to
/// `hours` (or removed), seed a hook session capsule idle for 2 h before the
/// first request, and return its status as seen through the daemon once the
/// background first pass has run, plus the daemon's stderr.
///
/// A sentinel capsule idle for 30 h (past any threshold used here) is seeded
/// too. Its close shows the first pass has listed its candidates. The pass
/// works oldest first, so the sentinel closes *before* the 2 h capsule: when
/// `expect_idle_closed` is set, the helper keeps polling until the 2 h capsule
/// itself is closed. Otherwise the 2 h capsule was below the threshold when
/// the pass listed candidates, so it can never be closed by that pass, and one
/// read after the sentinel closes is final.
fn capsule_after_first_request(
    hours: Option<&str>,
    expect_idle_closed: bool,
) -> (Option<String>, String) {
    use kindling_service::{AppendObservationOptions, KindlingService, OpenCapsuleOptions};
    use kindling_types::{CapsuleType, ObservationInput, ObservationKind, ScopeIds};

    const PROJECT: &str = "/tmp/kindling-test/abandoned-threshold";
    let home = tempfile::tempdir().unwrap();
    let socket = home.path().join("k.sock");

    // Seed the project DB before the daemon opens it.
    let db_path = kindling_store::project_db_path(home.path(), PROJECT);
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;
    let two_hours_ago = now - 2 * 3_600_000;
    let scope = ScopeIds {
        session_id: Some("s-idle".to_string()),
        ..Default::default()
    };
    {
        let svc = KindlingService::open(&db_path).unwrap();
        svc.open_capsule_at(
            OpenCapsuleOptions {
                kind: CapsuleType::Session,
                intent: kindling_types::CLAUDE_CODE_SESSION_INTENT.to_string(),
                scope_ids: scope.clone(),
                id: Some("cap-idle".to_string()),
            },
            two_hours_ago,
        )
        .unwrap();
        svc.append_observation_at(
            ObservationInput {
                id: None,
                kind: ObservationKind::Message,
                content: "last activity".to_string(),
                provenance: None,
                ts: Some(two_hours_ago),
                scope_ids: scope,
                redacted: None,
            },
            AppendObservationOptions::default(),
            two_hours_ago,
        )
        .unwrap();
        svc.open_capsule_at(
            OpenCapsuleOptions {
                kind: CapsuleType::Session,
                intent: kindling_types::CLAUDE_CODE_SESSION_INTENT.to_string(),
                scope_ids: ScopeIds {
                    session_id: Some("s-sentinel".to_string()),
                    ..Default::default()
                },
                id: Some("cap-sentinel".to_string()),
            },
            now - 30 * 3_600_000,
        )
        .unwrap();
    }

    let bin = env!("CARGO_BIN_EXE_kindling");
    let mut cmd = Command::new(bin);
    cmd.args([
        "serve",
        "--socket",
        socket.to_string_lossy().as_ref(),
        "--kindling-home",
        home.path().to_string_lossy().as_ref(),
        "--idle-timeout",
        "30",
    ])
    .stdout(std::process::Stdio::null())
    .stderr(std::process::Stdio::piped());
    match hours {
        Some(value) => cmd.env("KINDLING_ABANDONED_CAPSULE_HOURS", value),
        None => cmd.env_remove("KINDLING_ABANDONED_CAPSULE_HOURS"),
    };
    let mut child = ChildGuard::new(cmd.spawn().expect("spawn serve"));
    for _ in 0..400 {
        if socket.exists() {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(socket.exists(), "daemon never bound the socket");

    let config = kindling_client::ClientConfig {
        socket_path: socket.clone(),
        port_path: home.path().join("unused.port"),
        project_root: PROJECT.to_string(),
        expected_schema_version: kindling_store::wire_version(),
        connect_timeout: Duration::from_secs(2),
        poll_interval: Duration::from_millis(10),
        spawn: kindling_client::Spawner::custom(|| {
            panic!("spawner must not be called when the daemon is running")
        }),
        transport: kindling_client::Transport::default(),
        spawn_log_path: None,
    };
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let client = kindling_client::Client::with_config(config);
    let open = runtime.block_on(async {
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while client
            .get_open_capsule("s-sentinel")
            .await
            .expect("get sentinel capsule")
            .is_some()
        {
            assert!(
                std::time::Instant::now() < deadline,
                "the first recovery pass never ran"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        loop {
            let open = client
                .get_open_capsule("s-idle")
                .await
                .expect("get open capsule");
            if open.is_none() || !expect_idle_closed {
                break open;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "the 2 h capsule was never closed"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    });

    let child = child.as_mut();
    let _ = child.kill();
    let _ = child.wait();
    let mut err = String::new();
    use std::io::Read as _;
    child
        .stderr
        .take()
        .expect("piped stderr")
        .read_to_string(&mut err)
        .unwrap();
    (open.map(|c| c.id), err)
}

#[test]
fn abandoned_capsule_threshold_env_closes_capsule_idle_past_it() {
    let (open, _) = capsule_after_first_request(Some("1"), true);
    assert_eq!(open, None, "a capsule idle 2 h is past a 1 h threshold");
}

#[test]
fn abandoned_capsule_threshold_defaults_to_24_hours() {
    let (open, _) = capsule_after_first_request(None, false);
    assert_eq!(open.as_deref(), Some("cap-idle"));
}

#[test]
fn abandoned_capsule_threshold_invalid_value_warns_and_uses_default() {
    let (open, err) = capsule_after_first_request(Some("soon"), false);
    assert_eq!(open.as_deref(), Some("cap-idle"));
    let warnings: Vec<&str> = err
        .lines()
        .filter(|l| l.contains("KINDLING_ABANDONED_CAPSULE_HOURS"))
        .collect();
    assert_eq!(
        warnings,
        vec!["[kindling] invalid KINDLING_ABANDONED_CAPSULE_HOURS=soon, using 24"]
    );
}

/// A `Child` that is killed and reaped on drop if it is still running, so an
/// early assertion failure (e.g. socket readiness) cannot leak a live daemon.
struct ChildGuard {
    child: std::process::Child,
}

impl ChildGuard {
    fn new(child: std::process::Child) -> Self {
        Self { child }
    }

    fn as_mut(&mut self) -> &mut std::process::Child {
        &mut self.child
    }
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        if let Ok(None) = self.child.try_wait() {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

/// KINTEG-016: `serve` writes its instance id to stderr once it is ready and
/// again when it exits, so an operator can match responses to the process.
#[cfg(unix)]
#[test]
fn serve_logs_its_instance_id_at_ready_and_exit() {
    use std::io::Read;

    let home = tempfile::tempdir().unwrap();
    let socket = home.path().join("k.sock");
    let mut child = ChildGuard::new(
        Command::new(env!("CARGO_BIN_EXE_kindling"))
            .arg("serve")
            .arg("--socket")
            .arg(&socket)
            .arg("--kindling-home")
            .arg(home.path())
            .args(["--idle-timeout", "1"])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .expect("spawn serve"),
    );
    let pid = child.as_mut().id();
    let status = wait_with_timeout(child.as_mut(), Duration::from_secs(10));
    assert!(status.is_some_and(|s| s.success()), "{status:?}");
    let mut err = String::new();
    child
        .as_mut()
        .stderr
        .take()
        .unwrap()
        .read_to_string(&mut err)
        .unwrap();

    let field = |line: &str, name: &str| {
        line.split_whitespace()
            .find_map(|part| part.strip_prefix(&format!("{name}=")))
            .map(str::to_string)
    };
    let ready = err
        .lines()
        .find(|line| line.contains("daemon ready"))
        .unwrap_or_else(|| panic!("no ready line: {err}"));
    let exit = err
        .lines()
        .find(|line| line.contains("daemon exit"))
        .unwrap_or_else(|| panic!("no exit line: {err}"));
    let id = field(ready, "instance").unwrap();
    assert_eq!(id.len(), 32, "{ready}");
    assert_eq!(field(exit, "instance").as_deref(), Some(id.as_str()));
    for line in [ready, exit] {
        assert_eq!(field(line, "pid"), Some(pid.to_string()), "{line}");
        assert_eq!(field(line, "transport").as_deref(), Some("uds"), "{line}");
    }
}

/// Wait for a child to exit within `timeout`, returning its status (or `None`
/// on timeout, after killing it).
fn wait_with_timeout(
    child: &mut std::process::Child,
    timeout: Duration,
) -> Option<std::process::ExitStatus> {
    let start = std::time::Instant::now();
    loop {
        match child.try_wait().expect("try_wait") {
            Some(status) => return Some(status),
            None => {
                if start.elapsed() > timeout {
                    let _ = child.kill();
                    let _ = child.wait();
                    return None;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
        }
    }
}
