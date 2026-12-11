//! TLS and credential publication for the loopback transport.

use std::io::{self, Write};
use std::net::SocketAddr;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use axum::serve::Listener;
use base64::{engine::general_purpose::STANDARD, Engine as _};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinSet;
use tokio_rustls::{
    rustls::{self, pki_types::PrivatePkcs8KeyDer},
    server::TlsStream,
    TlsAcceptor,
};

const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_PENDING_HANDSHAKES: usize = 64;

/// Each daemon owns a fresh server key. Only the public certificate and the
/// bearer token go in the rendezvous file, and they are published together.
pub(crate) fn identity(token: &str) -> io::Result<(TlsAcceptor, String)> {
    let rcgen::CertifiedKey { cert, signing_key } =
        rcgen::generate_simple_self_signed(vec!["localhost".into()]).map_err(io::Error::other)?;
    let key = PrivatePkcs8KeyDer::from(signing_key.serialize_der()).into();
    // Choose the provider locally so an embedding process cannot change it.
    #[allow(deprecated, reason = "classical TLS for the local transport")]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let config = rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(io::Error::other)?
        .with_no_client_auth()
        .with_single_cert(vec![cert.der().clone()], key)
        .map_err(io::Error::other)?;
    let credentials = format!(
        "kindling-tls-v1\n{token}\n{}\n",
        STANDARD.encode(cert.der())
    );
    Ok((TlsAcceptor::from(Arc::new(config)), credentials))
}

/// Create missing rendezvous directories before acquiring the PID lock, which
/// normally lives in the same directory.
pub(crate) fn prepare_rendezvous(path: &Path) -> io::Result<()> {
    if let Some(parent) = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        let mut builder = std::fs::DirBuilder::new();
        builder.recursive(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder.create(parent)?;
    }
    Ok(())
}

/// Write into a new, private inode before atomically replacing the old file.
/// The owner-only creation mode also protects newly generated credentials when
/// a previous file had wider permissions. Windows inherits the directory ACL.
pub(crate) fn publish_credentials(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let mut file = tempfile::NamedTempFile::new_in(parent)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        // The creation mode was already at most 0600. This restores any owner
        // permissions a restrictive umask stripped.
        file.as_file()
            .set_permissions(std::fs::Permissions::from_mode(0o600))?;
    }
    file.write_all(bytes)?;
    file.persist(path)?;
    Ok(())
}

pub(crate) struct TlsListener {
    tcp: TcpListener,
    acceptor: TlsAcceptor,
    pending: JoinSet<Option<(TlsStream<TcpStream>, SocketAddr)>>,
}

impl TlsListener {
    pub(crate) fn new(tcp: TcpListener, acceptor: TlsAcceptor) -> Self {
        Self {
            tcp,
            acceptor,
            pending: JoinSet::new(),
        }
    }
}

impl Listener for TlsListener {
    type Io = TlsStream<TcpStream>;
    type Addr = SocketAddr;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        loop {
            tokio::select! {
                completed = self.pending.join_next(), if !self.pending.is_empty() => {
                    if let Some(Ok(Some(connection))) = completed {
                        return connection;
                    }
                }
                (stream, addr) = Listener::accept(&mut self.tcp), if self.pending.len() < MAX_PENDING_HANDSHAKES => {
                    let acceptor = self.acceptor.clone();
                    self.pending.spawn(async move {
                        let stream = tokio::time::timeout(HANDSHAKE_TIMEOUT, acceptor.accept(stream))
                            .await.ok()?.ok()?;
                        Some((stream, addr))
                    });
                }
            }
        }
    }

    fn local_addr(&self) -> io::Result<Self::Addr> {
        self.tcp.local_addr()
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::{MetadataExt, PermissionsExt};

    #[test]
    fn rotating_credentials_replaces_the_old_file_with_a_private_inode() {
        let dir = tempfile::tempdir().unwrap();
        let parent = dir.path().join("home");
        prepare_rendezvous(&parent.join("kindling.port")).unwrap();
        assert_eq!(
            std::fs::metadata(&parent).unwrap().mode() & 0o077,
            0,
            "the rendezvous directory must be private from creation"
        );
        let path = parent.join("kindling.token");
        std::fs::write(&path, "previous").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        let original = std::fs::metadata(&path).unwrap();

        publish_credentials(&path, b"replacement").unwrap();

        let updated = std::fs::metadata(&path).unwrap();
        assert_ne!(original.ino(), updated.ino());
        assert_eq!(updated.mode() & 0o777, 0o600);
        assert_eq!(std::fs::read(&path).unwrap(), b"replacement");
    }
}
