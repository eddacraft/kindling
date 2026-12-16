//! Socket-path cleanup must not destroy a regular file that occupies the
//! daemon's socket path, either at startup or because the path was replaced
//! after bind.
//!
//! Unix-only: the daemon's Unix-domain socket and `FileTypeExt` have no
//! Windows equivalent here.

#![cfg(unix)]

use std::os::unix::fs::FileTypeExt;
use std::time::Duration;

use kindling_server::{serve, ServerConfig, ServerError, Transport};

fn config(home: &std::path::Path, idle: Duration) -> ServerConfig {
    ServerConfig {
        socket_path: home.join("k.sock"),
        kindling_home: home.to_path_buf(),
        pid_path: home.join("k.pid"),
        port_path: home.join("k.port"),
        idle_timeout: idle,
        transport: Transport::Uds,
    }
}

#[tokio::test]
async fn startup_leaves_a_regular_file_at_the_socket_path() {
    let home = tempfile::tempdir().unwrap();
    let cfg = config(home.path(), Duration::from_millis(200));
    let marker = b"not-a-socket";
    std::fs::write(&cfg.socket_path, marker).unwrap();

    let err = serve(cfg.clone())
        .await
        .expect_err("bind should fail when a regular file occupies the socket path");
    assert!(matches!(err, ServerError::Io(_)));
    assert_eq!(std::fs::read(&cfg.socket_path).unwrap(), marker);
    assert!(cfg
        .socket_path
        .symlink_metadata()
        .unwrap()
        .file_type()
        .is_file());
}

#[tokio::test]
async fn shutdown_keeps_a_regular_file_that_replaced_the_socket() {
    let home = tempfile::tempdir().unwrap();
    let cfg = config(home.path(), Duration::from_millis(800));
    let serve_cfg = cfg.clone();
    let handle = tokio::spawn(async move { serve(serve_cfg).await });
    for _ in 0..200 {
        if cfg
            .socket_path
            .symlink_metadata()
            .map(|meta| meta.file_type().is_socket())
            .unwrap_or(false)
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert!(
        cfg.socket_path
            .symlink_metadata()
            .unwrap()
            .file_type()
            .is_socket(),
        "daemon should have bound a socket before the path is replaced"
    );
    assert!(
        cfg.pid_path.exists(),
        "daemon exited before the socket path was replaced"
    );

    std::fs::remove_file(&cfg.socket_path).unwrap();
    let marker = b"replaced-socket-path";
    std::fs::write(&cfg.socket_path, marker).unwrap();
    assert!(
        cfg.pid_path.exists(),
        "daemon exited before shutdown cleanup"
    );

    let joined = tokio::time::timeout(Duration::from_secs(3), handle)
        .await
        .expect("daemon should shut down on idle");
    assert!(joined.expect("serve task").is_ok());
    // The temp directory is still alive, so a missing file means cleanup unlinked it.
    assert_eq!(std::fs::read(&cfg.socket_path).unwrap(), marker);
}

#[tokio::test]
async fn shutdown_removes_the_bound_socket() {
    let home = tempfile::tempdir().unwrap();
    let cfg = config(home.path(), Duration::from_millis(200));
    let serve_cfg = cfg.clone();
    let handle = tokio::spawn(async move { serve(serve_cfg).await });
    let joined = tokio::time::timeout(Duration::from_secs(3), handle)
        .await
        .expect("daemon should shut down on idle");
    assert!(joined.expect("serve task").is_ok());
    assert!(
        home.path().exists(),
        "the home directory should still exist when the socket is checked"
    );
    assert!(
        !cfg.socket_path.exists(),
        "daemon should unlink the socket it bound"
    );
    assert!(
        !cfg.pid_path.exists(),
        "daemon should remove its pid file on clean shutdown"
    );
    assert!(
        kindling_server::lock_path_for(&cfg.pid_path).exists(),
        "the ownership lock file is never deleted"
    );
}

#[tokio::test]
async fn startup_replaces_a_stale_socket() {
    let home = tempfile::tempdir().unwrap();
    let cfg = config(home.path(), Duration::from_millis(400));
    {
        let _listener = tokio::net::UnixListener::bind(&cfg.socket_path).unwrap();
    }
    assert!(cfg
        .socket_path
        .symlink_metadata()
        .unwrap()
        .file_type()
        .is_socket());

    let serve_cfg = cfg.clone();
    let handle = tokio::spawn(async move { serve(serve_cfg).await });
    for _ in 0..200 {
        if cfg.pid_path.exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert!(
        cfg.pid_path.exists(),
        "daemon should bind over a stale socket"
    );
    assert!(cfg
        .socket_path
        .symlink_metadata()
        .unwrap()
        .file_type()
        .is_socket());

    let joined = tokio::time::timeout(Duration::from_secs(3), handle)
        .await
        .expect("idle shutdown");
    assert!(joined.expect("serve task").is_ok());
    assert!(!cfg.socket_path.exists());
}

// --- Socket directory permissions (HARDEN-002, #515) ---

use std::os::unix::fs::PermissionsExt;

fn mode(path: &std::path::Path) -> u32 {
    std::fs::symlink_metadata(path)
        .unwrap()
        .permissions()
        .mode()
        & 0o7777
}

fn entries(dir: &std::path::Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

async fn wait_for_socket(path: &std::path::Path) {
    for _ in 0..400 {
        if path
            .symlink_metadata()
            .map(|meta| meta.file_type().is_socket())
            .unwrap_or(false)
        {
            return;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    panic!("daemon socket never appeared at {}", path.display());
}

/// Serve with the socket in `socket_dir` (a directory the caller supplied),
/// check it while running, and let it shut down on idle.
async fn serve_in_caller_dir(dir_mode: u32) {
    let home = tempfile::tempdir().unwrap();
    let caller = tempfile::tempdir().unwrap();
    std::fs::set_permissions(caller.path(), std::fs::Permissions::from_mode(dir_mode)).unwrap();
    let mut cfg = config(home.path(), Duration::from_millis(600));
    cfg.socket_path = caller.path().join("k.sock");

    let serve_cfg = cfg.clone();
    let handle = tokio::spawn(async move { serve(serve_cfg).await });
    wait_for_socket(&cfg.socket_path).await;

    assert_eq!(
        mode(caller.path()),
        dir_mode,
        "the caller's directory keeps its mode"
    );
    assert_eq!(mode(&cfg.socket_path), 0o600, "the socket is owner-only");
    assert_eq!(
        entries(caller.path()),
        vec!["k.sock".to_owned()],
        "no bind directory is left next to the socket"
    );
    tokio::net::UnixStream::connect(&cfg.socket_path)
        .await
        .expect("the renamed socket accepts connections");

    let joined = tokio::time::timeout(Duration::from_secs(3), handle)
        .await
        .expect("idle shutdown");
    assert!(joined.expect("serve task").is_ok());
    assert_eq!(mode(caller.path()), dir_mode);
    assert!(
        entries(caller.path()).is_empty(),
        "shutdown removes the socket"
    );
}

#[tokio::test]
async fn caller_supplied_0755_directory_keeps_its_mode() {
    serve_in_caller_dir(0o755).await;
}

#[tokio::test]
async fn caller_supplied_sticky_1777_directory_keeps_its_mode() {
    serve_in_caller_dir(0o1777).await;
}

#[tokio::test]
async fn a_directory_kindling_creates_is_0700() {
    let home = tempfile::tempdir().unwrap();
    let caller = tempfile::tempdir().unwrap();
    std::fs::set_permissions(caller.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
    let created = caller.path().join("a").join("b");
    let mut cfg = config(home.path(), Duration::from_millis(300));
    cfg.socket_path = created.join("k.sock");

    let serve_cfg = cfg.clone();
    let handle = tokio::spawn(async move { serve(serve_cfg).await });
    wait_for_socket(&cfg.socket_path).await;
    assert_eq!(mode(&created), 0o700);
    assert_eq!(mode(&caller.path().join("a")), 0o700);
    assert_eq!(
        mode(caller.path()),
        0o755,
        "an existing ancestor is untouched"
    );
    assert_eq!(mode(&cfg.socket_path), 0o600);
    assert_eq!(entries(&created), vec!["k.sock".to_owned()]);

    let joined = tokio::time::timeout(Duration::from_secs(3), handle)
        .await
        .expect("idle shutdown");
    assert!(joined.expect("serve task").is_ok());
}

#[tokio::test]
async fn the_kindling_home_is_kept_at_0700() {
    let home = tempfile::tempdir().unwrap();
    std::fs::set_permissions(home.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
    let cfg = config(home.path(), Duration::from_millis(300));

    let serve_cfg = cfg.clone();
    let handle = tokio::spawn(async move { serve(serve_cfg).await });
    wait_for_socket(&cfg.socket_path).await;
    assert_eq!(mode(home.path()), 0o700, "the kindling home stays private");
    assert_eq!(mode(&cfg.socket_path), 0o600);

    let joined = tokio::time::timeout(Duration::from_secs(3), handle)
        .await
        .expect("idle shutdown");
    assert!(joined.expect("serve task").is_ok());
}

#[tokio::test]
async fn a_failed_bind_in_a_caller_directory_leaves_nothing_behind() {
    let home = tempfile::tempdir().unwrap();
    let caller = tempfile::tempdir().unwrap();
    std::fs::set_permissions(caller.path(), std::fs::Permissions::from_mode(0o1777)).unwrap();
    let mut cfg = config(home.path(), Duration::from_millis(200));
    cfg.socket_path = caller.path().join("k.sock");
    let marker = b"not-a-socket";
    std::fs::write(&cfg.socket_path, marker).unwrap();

    let err = serve(cfg.clone())
        .await
        .expect_err("startup fails when a regular file occupies the socket path");
    assert!(matches!(err, ServerError::Io(_)));
    assert_eq!(std::fs::read(&cfg.socket_path).unwrap(), marker);
    assert_eq!(mode(caller.path()), 0o1777);
    assert_eq!(
        entries(caller.path()),
        vec!["k.sock".to_owned()],
        "the bind directory is removed on failure"
    );
}

#[tokio::test]
async fn a_symlink_at_the_socket_path_is_left_alone() {
    let home = tempfile::tempdir().unwrap();
    let caller = tempfile::tempdir().unwrap();
    let target = caller.path().join("target");
    std::fs::write(&target, b"victim").unwrap();
    let mut cfg = config(home.path(), Duration::from_millis(200));
    cfg.socket_path = caller.path().join("k.sock");
    std::os::unix::fs::symlink(&target, &cfg.socket_path).unwrap();

    let err = serve(cfg.clone())
        .await
        .expect_err("startup fails when a symlink occupies the socket path");
    assert!(matches!(err, ServerError::Io(_)));
    assert_eq!(
        std::fs::read_link(&cfg.socket_path).unwrap(),
        target,
        "the symlink is not replaced"
    );
    assert_eq!(std::fs::read(&target).unwrap(), b"victim");
    assert_eq!(
        entries(caller.path()),
        vec!["k.sock".to_owned(), "target".to_owned()],
        "the bind directory is removed on failure"
    );
}
