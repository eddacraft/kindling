//! A TLS listener for tests that control the HTTP response.

use std::io;
use std::net::SocketAddr;
use std::path::Path;
use std::sync::Arc;

use base64::{engine::general_purpose::STANDARD, Engine as _};
use tokio::net::{TcpListener, TcpStream};
use tokio_rustls::{
    rustls::{self, pki_types::PrivatePkcs8KeyDer},
    TlsAcceptor,
};

pub type TestStream = tokio_rustls::server::TlsStream<TcpStream>;

pub struct TestListener {
    listener: TcpListener,
    acceptor: TlsAcceptor,
}

impl TestListener {
    pub async fn bind(dir: &Path) -> Self {
        let rcgen::CertifiedKey { cert, signing_key } =
            rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
        let key = PrivatePkcs8KeyDer::from(signing_key.serialize_der()).into();
        let config = rustls::ServerConfig::builder()
            .with_no_client_auth()
            .with_single_cert(vec![cert.der().clone()], key)
            .unwrap();

        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let credentials = format!(
            "kindling-tls-v1\n{}\n{}\n",
            "a".repeat(64),
            STANDARD.encode(cert.der())
        );
        std::fs::write(dir.join("kindling.token"), credentials).unwrap();
        std::fs::write(dir.join("kindling.port"), port.to_string()).unwrap();
        Self {
            listener,
            acceptor: TlsAcceptor::from(Arc::new(config)),
        }
    }

    pub async fn accept(&self) -> io::Result<(TestStream, SocketAddr)> {
        let (stream, addr) = self.listener.accept().await?;
        let stream = self.acceptor.accept(stream).await?;
        Ok((stream, addr))
    }
}
