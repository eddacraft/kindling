//! A relative `--socket` path binds through the working directory as given,
//! so the private staging path is not lengthened by the absolute cwd
//! (HARDEN-002, #515).
//!
//! Its own test binary: it changes the process working directory.

#![cfg(unix)]

use std::os::unix::fs::FileTypeExt;
use std::time::Duration;

use kindling_server::{serve, ServerConfig, Transport};

#[tokio::test]
async fn a_relative_socket_path_in_a_deep_cwd_binds() {
    let home = tempfile::tempdir().unwrap();
    let root = tempfile::tempdir().unwrap();
    // An absolute staging path here would be far over the ~104-108 byte
    // `sun_path` limit; the relative one is a few bytes.
    let deep = root.path().join("d".repeat(120));
    std::fs::create_dir(&deep).unwrap();
    std::env::set_current_dir(&deep).unwrap();

    let cfg = ServerConfig {
        socket_path: "k.sock".into(),
        kindling_home: home.path().to_path_buf(),
        pid_path: home.path().join("k.pid"),
        port_path: home.path().join("k.port"),
        idle_timeout: Duration::from_millis(300),
        transport: Transport::Uds,
    };
    let serve_cfg = cfg.clone();
    let handle = tokio::spawn(async move { serve(serve_cfg).await });
    let socket = deep.join("k.sock");
    let mut bound = false;
    for _ in 0..400 {
        if socket
            .symlink_metadata()
            .map(|meta| meta.file_type().is_socket())
            .unwrap_or(false)
        {
            bound = true;
            break;
        }
        if handle.is_finished() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let joined = tokio::time::timeout(Duration::from_secs(3), handle)
        .await
        .expect("idle shutdown");
    joined.expect("serve task").expect("serve succeeds");
    assert!(bound, "the daemon bound its socket at the relative path");
    let left: Vec<_> = std::fs::read_dir(&deep).unwrap().collect();
    assert!(left.is_empty(), "nothing is left in the socket directory");
    std::env::set_current_dir(root.path()).unwrap();
}
