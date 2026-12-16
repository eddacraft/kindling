//! Response-body cap regressions (#512, HARDEN-001).
//!
//! The client buffers at most 64 MiB of one response body. A daemon that
//! declares a larger `Content-Length` fails the call with `ClientError::Http`
//! naming the limit, before any of the body is read. These peers send the
//! oversized head and then nothing, so a client that tried to read the body
//! would hang until the outer guard. The streamed (chunked) path is covered
//! by the unit tests in `src/transport.rs`, which use a small cap so they do
//! not have to send 64 MiB.

mod support;
#[path = "support/tls.rs"]
mod tls;

use std::path::PathBuf;
use std::time::Duration;

use kindling_client::{Client, ClientConfig, ClientError, Spawner, Transport};
use support::schema_version_u32;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

const PROJECT: &str = "/tmp/kindling-client-test/response-cap";
/// The client's internal cap: 64 MiB.
const CAP: usize = 64 * 1024 * 1024;
/// Well below the default request timeout, so a client that waits for the
/// body fails here rather than with a timeout error.
const GUARD: Duration = Duration::from_secs(10);

/// Read the request head, answer with a head declaring `content_length`, then
/// hold the connection without sending any body until the client drops it.
async fn declare_oversized<S>(mut stream: S, content_length: usize)
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let mut request = Vec::new();
    let mut buf = [0u8; 1024];
    while !request.windows(4).any(|w| w == b"\r\n\r\n") {
        match stream.read(&mut buf).await {
            Ok(0) | Err(_) => return,
            Ok(n) => request.extend_from_slice(&buf[..n]),
        }
    }
    let head = format!(
        "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\n\
         content-length: {content_length}\r\n\r\n"
    );
    if stream.write_all(head.as_bytes()).await.is_err() {
        return;
    }
    while matches!(stream.read(&mut buf).await, Ok(n) if n > 0) {}
}

fn config(socket_path: PathBuf, port_path: PathBuf, transport: Transport) -> ClientConfig {
    ClientConfig {
        socket_path,
        port_path,
        project_root: PROJECT.to_string(),
        expected_schema_version: schema_version_u32(),
        connect_timeout: Duration::from_secs(2),
        poll_interval: Duration::from_millis(10),
        spawn: Spawner::custom(|| panic!("spawner must not run: the listener is up")),
        transport,
        spawn_log_path: None,
    }
}

async fn assert_over_cap<T: std::fmt::Debug>(
    fut: impl std::future::Future<Output = Result<T, ClientError>>,
) {
    let outcome = tokio::time::timeout(GUARD, fut)
        .await
        .expect("client waited for an oversized body instead of refusing it");
    match outcome {
        Err(ClientError::Http(msg)) => assert!(
            msg.contains("response body exceeds") && msg.contains(&CAP.to_string()),
            "overflow error should name the limit: {msg}"
        ),
        other => panic!("expected ClientError::Http naming the cap, got {other:?}"),
    }
}

#[cfg(unix)]
#[tokio::test]
async fn uds_declared_body_over_the_cap_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let socket_path = dir.path().join("oversized.sock");
    let listener = tokio::net::UnixListener::bind(&socket_path).expect("bind socket");
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            tokio::spawn(declare_oversized(stream, CAP + 1));
        }
    });

    let client = Client::with_config(config(
        socket_path,
        dir.path().join("unused.port"),
        Transport::Uds,
    ));
    assert_over_cap(client.health()).await;
}

#[tokio::test]
async fn tcp_declared_body_over_the_cap_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let listener = tls::TestListener::bind(dir.path()).await;
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            tokio::spawn(declare_oversized(stream, CAP + 1));
        }
    });

    let client = Client::with_config(config(
        dir.path().join("unused.sock"),
        dir.path().join("kindling.port"),
        Transport::Tcp,
    ));
    assert_over_cap(client.health()).await;
}
