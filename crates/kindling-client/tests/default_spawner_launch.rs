//! Default `Spawner::Command` launches `$KINDLING_BIN serve --daemonize`.
//!
//! This test sets `KINDLING_BIN`, which mutates process-wide state. It lives in
//! its own test binary, as the only test, so nothing else runs alongside it while
//! the environment changes: mutating the environment while other threads read it
//! is unsound (which is why `std::env::set_var` is `unsafe` from edition 2024).
//! Do not add tests to this file. `default_spawner.rs` covers a missing binary.
//!
//! UDS-specific, like `tests/client.rs`, so Unix-only.
#![cfg(unix)]

use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use kindling_client::{Client, ClientConfig, ClientError, Health, Spawner, Transport};

/// Bound on the whole `health()` call, enforced from the test thread. The
/// default spawner runs `Command::spawn` on the runtime's blocking pool; the
/// watchdog also catches a regression that moves it back onto the runtime
/// thread, where an in-runtime timer could not fire.
const WATCHDOG: Duration = Duration::from_secs(20);

/// How long to wait for the stub's argv record after `health()` returns. The
/// launcher may still be running then: `adopt_child` hands a live child to a
/// reaper thread rather than waiting for it.
const MARKER_WAIT: Duration = Duration::from_secs(5);

/// Size of `sockaddr_un.sun_path`, which holds the socket path plus its
/// terminating NUL: 108 bytes on Linux, 104 on macOS and the BSDs.
#[cfg(any(target_os = "linux", target_os = "android"))]
const SUN_PATH_LEN: usize = 108;
#[cfg(not(any(target_os = "linux", target_os = "android")))]
const SUN_PATH_LEN: usize = 104;

/// Socket file name inside the directory from [`short_socket_dir`].
const SOCKET_NAME: &str = "kindling.sock";

/// Fallback base for the socket dir when `$TMPDIR` is too deep. `/tmp` exists
/// on every Unix CI runner, and the path stays short even on macOS, where it is
/// a symlink to `/private/tmp`.
const SHORT_TMP: &str = "/tmp";

/// A stub `kindling` that records its argv and exits. The record is written to
/// a temporary name and renamed, so a reader never sees a partial file. It
/// uses `$0`, so it needs no environment of its own.
const STUB: &str = "#!/bin/sh\n\
printf '%s\\n' \"$@\" > \"$0.argv.tmp\" && mv \"$0.argv.tmp\" \"$0.argv\"\n";

/// The only thing that can write the stub's argv record is an exec of
/// `$KINDLING_BIN`, so the record proves the default spawner honoured the
/// override and launched it with `serve --daemonize`. The stub never creates
/// the socket, so the call must still end `Unavailable`, from the post-spawn
/// poll rather than from a spawn failure.
#[test]
fn default_spawner_launches_kindling_bin_with_serve_daemonize() {
    // A socket path over the `sun_path` limit fails the first connect with
    // `InvalidInput` before the spawner runs, which would read as a spawner
    // regression. Keep it short, or stop here and name the limit.
    let sock_dir = short_socket_dir();
    // The stub goes under the target dir, which allows exec even where `/tmp`
    // is mounted `noexec`.
    let stub_dir = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let stub = stub_dir.path().join("kindling-stub");
    let marker = stub_dir.path().join("kindling-stub.argv");

    // `fs::write` closes the file before returning, and no other thread exists
    // yet to fork with it open, so exec cannot fail with ETXTBSY.
    std::fs::write(&stub, STUB).unwrap();
    std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).unwrap();

    // Set before the worker thread starts, while this is the only thread that
    // could read the environment.
    std::env::set_var("KINDLING_BIN", &stub);

    match health_off_thread(sock_dir.path()) {
        Err(ClientError::Unavailable(msg)) => assert!(
            msg.contains("did not become reachable"),
            "expected the post-spawn poll to time out, got {msg:?}"
        ),
        other => panic!("expected the post-spawn poll to time out, got {other:?}"),
    }

    let deadline = Instant::now() + MARKER_WAIT;
    while !marker.exists() {
        assert!(
            Instant::now() < deadline,
            "{} was not launched: no argv record within {MARKER_WAIT:?}",
            stub.display()
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(
        std::fs::read_to_string(&marker).unwrap(),
        "serve\n--daemonize\n"
    );
}

/// Run `health()` on a fresh current-thread runtime on a worker thread, and
/// wait for it from this thread for at most [`WATCHDOG`]. A worker stuck in a
/// blocking call is left behind; the panic fails the test and the process
/// still exits.
fn health_off_thread(dir: &Path) -> Result<Health, ClientError> {
    let config = ClientConfig {
        socket_path: dir.join(SOCKET_NAME),
        port_path: dir.join("kindling.port"),
        project_root: "/tmp/kindling-client-test/project-a".to_string(),
        expected_schema_version: kindling_store::wire_version(),
        // The stub never creates the socket, so the call always uses all of
        // this budget; it only needs to outlast one spawn.
        connect_timeout: Duration::from_millis(500),
        poll_interval: Duration::from_millis(10),
        spawn: Spawner::Command, // execs $KINDLING_BIN (the stub)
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

/// A fresh temp dir whose [`SOCKET_NAME`] path fits in `sun_path`. Uses the
/// default temp dir (`$TMPDIR`) when that fits, else one under [`SHORT_TMP`].
/// Panics, naming the limit, if neither does. The returned guard removes the
/// dir on drop, like any `TempDir`.
fn short_socket_dir() -> tempfile::TempDir {
    let fits = |dir: &Path| socket_path_len(dir) < SUN_PATH_LEN;
    let default = tempfile::tempdir().unwrap();
    if fits(default.path()) {
        return default;
    }
    let short = tempfile::Builder::new()
        .prefix("kc")
        .tempdir_in(SHORT_TMP)
        .unwrap();
    assert!(
        fits(short.path()),
        "socket path {} is {} bytes, but sun_path holds {} bytes on this \
         platform including the trailing NUL, so at most {}; the default temp \
         dir {} was too long as well",
        short.path().join(SOCKET_NAME).display(),
        socket_path_len(short.path()),
        SUN_PATH_LEN,
        SUN_PATH_LEN - 1,
        default.path().display(),
    );
    short
}

/// Byte length of the socket path the client will connect to under `dir`.
fn socket_path_len(dir: &Path) -> usize {
    dir.join(SOCKET_NAME).as_os_str().as_bytes().len()
}
