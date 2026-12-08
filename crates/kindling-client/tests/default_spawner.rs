//! Default `Spawner::Command` with a missing daemon binary.
//!
//! This test sets `KINDLING_BIN`, which mutates process-wide state. It lives in
//! its own test binary, as the only test, so nothing else runs alongside it while
//! the environment changes: mutating the environment while other threads read it
//! is unsound (which is why `std::env::set_var` is `unsafe` from edition 2024).
//! Do not add tests to this file. `default_spawner_launch.rs` covers a binary
//! that exists.
//!
//! UDS-specific, like `tests/client.rs`, so Unix-only.
#![cfg(unix)]

use std::path::Path;
use std::sync::mpsc;
use std::time::Duration;

use kindling_client::{Client, ClientConfig, ClientError, Health, Spawner, Transport};

/// Bound on the whole `health()` call, enforced from the test thread. The
/// default spawner runs `Command::spawn` on the runtime's blocking pool; the
/// watchdog also catches a regression that moves it back onto the runtime
/// thread, where an in-runtime timer could not fire.
const WATCHDOG: Duration = Duration::from_secs(20);

/// Default `Spawner::Command` execs the `kindling` binary; when that binary is
/// missing the call must fail with the spawn error, not panic or hang. The
/// binary is overridden via `KINDLING_BIN` so the missing-binary path is
/// exercised deterministically, even when a real `kindling` is on `PATH`.
#[test]
fn default_spawner_missing_binary_is_unavailable() {
    let dir = tempfile::tempdir().unwrap();

    // Set before the worker thread starts, while this is the only thread that
    // could read the environment. An empty temp dir has no such entry, so
    // `Command::spawn` fails with NotFound.
    std::env::set_var("KINDLING_BIN", dir.path().join("kindling-missing-bin"));

    // Only the spawn branch produces this message: an `Unavailable` raised
    // before the spawner runs, or by the post-spawn poll, reads differently.
    // ENOENT is errno 2 on Linux and macOS; matching the errno avoids
    // depending on the locale's strerror text.
    match health_off_thread(dir.path()) {
        Err(ClientError::Unavailable(msg)) => assert!(
            msg.starts_with("failed to spawn kindling daemon:") && msg.contains("os error 2"),
            "expected a NotFound spawn failure, got {msg:?}"
        ),
        other => panic!("expected a NotFound spawn failure, got {other:?}"),
    }
}

/// Run `health()` on a fresh current-thread runtime on a worker thread, and
/// wait for it from this thread for at most [`WATCHDOG`]. A worker stuck in a
/// blocking call is left behind; the panic fails the test and the process
/// still exits.
fn health_off_thread(dir: &Path) -> Result<Health, ClientError> {
    let config = ClientConfig {
        socket_path: dir.join("nonexistent.sock"),
        port_path: dir.join("nonexistent.port"),
        project_root: "/tmp/kindling-client-test/project-a".to_string(),
        expected_schema_version: kindling_store::wire_version(),
        connect_timeout: Duration::from_millis(200),
        poll_interval: Duration::from_millis(10),
        spawn: Spawner::Command, // execs $KINDLING_BIN (absent), not the real binary
        transport: Transport::Uds,
        // Keep spawn diagnostics out of the real `~/.kindling/spawn.log`.
        spawn_log_path: Some(dir.join("spawn.log")),
    };
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("build runtime");
        let _ = tx.send(runtime.block_on(Client::with_config(config).health()));
    });
    match rx.recv_timeout(WATCHDOG) {
        Ok(outcome) => outcome,
        Err(mpsc::RecvTimeoutError::Timeout) => {
            panic!("health() did not return within {WATCHDOG:?}: the runtime thread is blocked")
        }
        Err(mpsc::RecvTimeoutError::Disconnected) => panic!("health() worker thread panicked"),
    }
}
