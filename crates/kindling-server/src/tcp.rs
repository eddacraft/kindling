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
    // Pick the key algorithm explicitly rather than taking rcgen's default.
    let signing_key =
        rcgen::KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256).map_err(io::Error::other)?;
    let cert = rcgen::CertificateParams::new(vec!["localhost".into()])
        .and_then(|params| params.self_signed(&signing_key))
        .map_err(io::Error::other)?;
    let key = PrivatePkcs8KeyDer::from(signing_key.serialize_der()).into();
    let config = rustls::ServerConfig::builder_with_provider(provider())
        .with_protocol_versions(&[&rustls::version::TLS13])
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

/// The loopback transport's TLS provider, chosen here so an embedding process
/// cannot change it: aws-lc-rs, offering hybrid post-quantum key exchange
/// first. The classical groups stay as fallbacks so a 0.5.0 client, which
/// used the classical-only `ring` provider, still connects. kindling-client's
/// `transport.rs` builds the same provider; keep the two in step.
fn provider() -> Arc<rustls::crypto::CryptoProvider> {
    use rustls::crypto::aws_lc_rs::{self, kx_group};
    Arc::new(rustls::crypto::CryptoProvider {
        kx_groups: vec![
            kx_group::X25519MLKEM768,
            kx_group::X25519,
            kx_group::SECP256R1,
        ],
        ..aws_lc_rs::default_provider()
    })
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

#[cfg(test)]
mod tls_tests {
    use super::*;
    use rustls::crypto::{aws_lc_rs, SupportedKxGroup};
    use rustls::pki_types::{CertificateDer, ServerName};
    use rustls::{NamedGroup, ProtocolVersion};
    use tokio_rustls::TlsConnector;

    /// A client that trusts only the certificate in the published credentials
    /// and offers `kx_groups`, as kindling-client does.
    fn client(credentials: &str, kx_groups: &[&'static dyn SupportedKxGroup]) -> TlsConnector {
        let der = STANDARD
            .decode(credentials.lines().nth(2).expect("certificate line"))
            .unwrap();
        let mut roots = rustls::RootCertStore::empty();
        roots.add(CertificateDer::from(der)).unwrap();
        let provider = rustls::crypto::CryptoProvider {
            kx_groups: kx_groups.to_vec(),
            ..aws_lc_rs::default_provider()
        };
        let config = rustls::ClientConfig::builder_with_provider(Arc::new(provider))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_root_certificates(roots)
            .with_no_client_auth();
        TlsConnector::from(Arc::new(config))
    }

    async fn handshake(
        acceptor: &TlsAcceptor,
        connector: &TlsConnector,
    ) -> (NamedGroup, ProtocolVersion) {
        let (client_io, server_io) = tokio::io::duplex(64 * 1024);
        let peer = ServerName::try_from("localhost").unwrap();
        let (client, server) = tokio::join!(
            connector.connect(peer, client_io),
            acceptor.accept(server_io)
        );
        server.expect("server handshake");
        let client = client.expect("client handshake");
        let session = client.get_ref().1;
        (
            session.negotiated_key_exchange_group().unwrap().name(),
            session.protocol_version().unwrap(),
        )
    }

    #[tokio::test]
    async fn current_clients_negotiate_hybrid_post_quantum_key_exchange() {
        let (acceptor, credentials) = identity(&"a".repeat(64)).unwrap();
        let connector = client(&credentials, aws_lc_rs::DEFAULT_KX_GROUPS);
        assert_eq!(
            handshake(&acceptor, &connector).await,
            (NamedGroup::X25519MLKEM768, ProtocolVersion::TLSv1_3)
        );
    }

    #[tokio::test]
    async fn classical_only_clients_still_connect() {
        // The groups a 0.5.0 client offered from the `ring` provider.
        use aws_lc_rs::kx_group::{SECP256R1, SECP384R1, X25519};
        let (acceptor, credentials) = identity(&"a".repeat(64)).unwrap();
        let connector = client(&credentials, &[X25519, SECP256R1, SECP384R1]);
        assert_eq!(
            handshake(&acceptor, &connector).await,
            (NamedGroup::X25519, ProtocolVersion::TLSv1_3)
        );
    }

    #[test]
    fn the_certificate_key_is_ecdsa_p256() {
        let (_, credentials) = identity(&"a".repeat(64)).unwrap();
        let der = STANDARD
            .decode(credentials.lines().nth(2).unwrap())
            .unwrap();
        // DER object identifiers: id-ecPublicKey and prime256v1.
        let ec_public_key = [0x06, 0x07, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01];
        let prime256v1 = [0x06, 0x08, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07];
        let contains = |needle: &[u8]| der.windows(needle.len()).any(|w| w == needle);
        assert!(contains(&ec_public_key) && contains(&prime256v1));
    }
}
