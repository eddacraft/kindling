//! Owner-restricted generic events. Each authenticated stream serves one
//! HTTP request. Registration is repeated on every reconnect and retry.
#[cfg(unix)]
#[path = "unix.rs"]
mod platform;
#[cfg(windows)]
#[path = "windows.rs"]
mod platform;

use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use hyper_util::{rt::TokioIo, service::TowerToHyperService};
use kindling_server::{
    AppState, GenericEventServerSettings, PidGuard, RegisteredEvents, ServerError,
};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::oneshot;
use tokio::task::{JoinHandle, JoinSet};
use tokio::time::timeout;

use crate::{
    AppendEventError, Client, ClientConfig, ClientError, GenericEvent, GenericEventLimits,
    GenericEventLookup, GenericEventOptions, GenericEventReceipt, GenericEventSettings,
    LookupEventError, Spawner, Transport,
};

const CONNECT: Duration = Duration::from_secs(3);
const MAX_CONNECTIONS: usize = 64;
const MAGIC: &[u8; 4] = b"KRS1";
type Authorize = dyn Fn(RestrictedScope) -> Option<String> + Send + Sync;

/// The embedding application supplies stable identifiers from its owner-local
/// registry. The profile-wide channel cannot be addressed as a pair.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum RestrictedScope {
    /// The exact opaque identifiers, in canonical byte order.
    Pair {
        /// Repository identifier.
        repository: [u8; 16],
        /// Worktree identifier within the repository.
        worktree: [u8; 16],
    },
    /// A separately authorised profile-wide store.
    Profile,
}

impl RestrictedScope {
    // Fixed size, versioned preface. The root digest checks both registries
    // agree. It grants no authority and is never used to look up a scope.
    fn preface(self, root: &str) -> [u8; 69] {
        let mut data = [0; 69];
        data[..4].copy_from_slice(MAGIC);
        if let Self::Pair {
            repository,
            worktree,
        } = self
        {
            data[4] = 1;
            data[5..21].copy_from_slice(&repository);
            data[21..37].copy_from_slice(&worktree);
        }
        data[37..].copy_from_slice(&Sha256::digest(root.as_bytes()));
        data
    }

    fn decode(data: &[u8; 69]) -> io::Result<Self> {
        if &data[..4] != MAGIC {
            return Err(io::ErrorKind::InvalidData.into());
        }
        match data[4] {
            0 if data[5..37] == [0; 32] => Ok(Self::Profile),
            1 => Ok(Self::Pair {
                repository: data[5..21].try_into().expect("fixed length"),
                worktree: data[21..37].try_into().expect("fixed length"),
            }),
            _ => Err(io::ErrorKind::InvalidData.into()),
        }
    }
}

fn resolve(authorize: &Authorize, scope: RestrictedScope) -> io::Result<String> {
    if let RestrictedScope::Pair {
        repository,
        worktree,
    } = scope
    {
        if repository == [0; 16] || worktree == [0; 16] {
            return Err(io::ErrorKind::InvalidInput.into());
        }
    }
    authorize(scope)
        .filter(|root| !root.is_empty() && !root.contains('\0') && root.len() <= 1024)
        .ok_or_else(|| io::ErrorKind::PermissionDenied.into())
}

/// A registered, local-only event handle. It never spawns an executable,
/// opens a TCP listener, uses the standalone endpoint, or spools a write.
pub struct RestrictedRuntime {
    client: Client,
    project_id: String,
    owner: Option<Owner>,
}

struct Owner {
    // Dropping the sender also stops the listener on cancellation or drop.
    stop: oneshot::Sender<()>,
    task: JoinHandle<io::Result<()>>,
}

impl RestrictedRuntime {
    /// Start or attach under a dedicated, existing, owner-private absolute
    /// directory. The application is responsible for protecting its ancestors.
    ///
    /// The daemon owner's callback is authoritative for the daemon's lifetime.
    /// It must be fast, non-blocking and return the exact canonical project
    /// root for a registered scope, or None. An attaching caller also resolves
    /// its expected root locally. It cannot add grants to the daemon.
    pub async fn start(
        home: &Path,
        scope: RestrictedScope,
        authorize: impl Fn(RestrictedScope) -> Option<String> + Send + Sync + 'static,
    ) -> io::Result<Self> {
        Self::start_with_settings(home, scope, authorize, GenericEventSettings::default()).await
    }

    /// Like [Self::start]. Settings apply only if this call starts the daemon.
    /// An attaching caller can inspect the advertised limits via
    /// [Self::generic_event_support].
    pub async fn start_with_settings(
        home: &Path,
        scope: RestrictedScope,
        authorize: impl Fn(RestrictedScope) -> Option<String> + Send + Sync + 'static,
        settings: GenericEventSettings,
    ) -> io::Result<Self> {
        let root = resolve(&authorize, scope)?;
        if !home.is_absolute() || !home.symlink_metadata()?.is_dir() {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let home = home.canonicalize()?;
        #[cfg(unix)]
        platform::check_home(&home)?;
        let owner = match kindling_server::acquire_pid_lock(&home.join("restricted.pid")) {
            Ok(lock) => {
                let listener = platform::Listener::bind(&home)?;
                let (stop, stopped) = oneshot::channel();
                let mut limits = GenericEventServerSettings::default();
                limits.project_quota_bytes = settings.project_quota_bytes;
                limits.low_disk_floor_bytes = settings.low_disk_floor_bytes;
                let daemon = Daemon {
                    home: home.clone(),
                    authorize: Arc::new(authorize),
                    lock: Arc::new(lock),
                    stores: Mutex::default(),
                    limits,
                };
                let task = tokio::spawn(Arc::new(daemon).serve(listener, stopped));
                Some(Owner { stop, task })
            }
            Err(ServerError::AlreadyRunning(_)) => None,
            Err(err) => return Err(io::Error::other(err)),
        };
        let project_id = crate::project_id_for(&root);
        let registration = scope.preface(&root);
        // A concurrent owner can hold the lock before the endpoint exists.
        // Only the initial attach waits for publication. Authentication and
        // request failures never take this path.
        let attaching = owner.is_none();
        let first = std::sync::atomic::AtomicBool::new(attaching);
        let client = Client::with_config(ClientConfig {
            project_root: root,
            socket_path: PathBuf::new(),
            port_path: PathBuf::new(),
            expected_schema_version: crate::expected_schema_version(),
            connect_timeout: CONNECT,
            poll_interval: Duration::from_millis(10),
            spawn: Spawner::custom(|| Err(io::ErrorKind::Unsupported.into())),
            transport: Transport::default(),
            spawn_log_path: None,
        })
        .with_local_connector(move || {
            let home = home.clone();
            let wait_for_listener = first.swap(false, std::sync::atomic::Ordering::Relaxed);
            async move {
                // The connector's outer connect_timeout bounds this loop.
                let mut stream = loop {
                    match platform::connect(&home).await {
                        Err(e)
                            if wait_for_listener
                                && matches!(
                                    e.kind(),
                                    io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
                                ) =>
                        {
                            tokio::time::sleep(Duration::from_millis(10)).await;
                        }
                        result => break result?,
                    }
                };
                stream.write_all(&registration).await?;
                let mut ack = [0; 4];
                stream.read_exact(&mut ack).await?;
                if &ack != MAGIC {
                    return Err(io::ErrorKind::PermissionDenied.into());
                }
                Ok(stream)
            }
        })
        .with_request_timeout(CONNECT);
        let runtime = Self {
            client,
            project_id,
            owner,
        };
        match runtime.generic_event_support().await {
            Ok(Some(_)) => Ok(runtime),
            result => {
                runtime.shutdown().await?;
                Err(match result {
                    Err(e) => io::Error::other(e),
                    Ok(_) => io::ErrorKind::Unsupported.into(),
                })
            }
        }
    }

    /// True only for the handle that started this daemon.
    pub fn owns_daemon(&self) -> bool {
        self.owner.is_some()
    }

    /// The project id expected on receipts for this registration.
    pub fn project_id(&self) -> &str {
        &self.project_id
    }

    /// Query the registered daemon's current keyed-event limits.
    pub async fn generic_event_support(&self) -> Result<Option<GenericEventLimits>, ClientError> {
        self.client.generic_event_support().await
    }

    /// Direct retained append with the client's bounded same-key recovery.
    #[allow(clippy::result_large_err)]
    pub async fn append_generic_event(
        &self,
        event: &GenericEvent,
        opts: &GenericEventOptions,
    ) -> Result<GenericEventReceipt, AppendEventError> {
        self.client.append_generic_event(event, opts).await
    }

    /// Lookup within this registration only.
    pub async fn lookup_generic_event(
        &self,
        schema: &str,
        key: &str,
        opts: &GenericEventOptions,
    ) -> Result<GenericEventLookup, LookupEventError> {
        self.client.lookup_generic_event(schema, key, opts).await
    }

    /// Detach, or stop accepting connections and drain this handle's daemon.
    pub async fn shutdown(self) -> io::Result<()> {
        if let Some(Owner { stop, task }) = self.owner {
            let _ = stop.send(());
            timeout(crate::DEFAULT_SHUTDOWN_TIMEOUT, task)
                .await?
                .map_err(io::Error::other)??;
        }
        Ok(())
    }
}

struct Daemon {
    home: PathBuf,
    authorize: Arc<Authorize>,
    lock: Arc<PidGuard>,
    limits: GenericEventServerSettings,
    stores: Mutex<HashMap<[u8; 69], Arc<RegisteredEvents>>>,
}

impl Daemon {
    fn register(&self, registration: [u8; 69]) -> io::Result<Arc<RegisteredEvents>> {
        let scope = RestrictedScope::decode(&registration)?;
        let root = resolve(&*self.authorize, scope)?;
        if scope.preface(&root) != registration {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        let mut stores = self.stores.lock().map_err(|_| io::ErrorKind::Other)?;
        Ok(stores
            .entry(registration)
            .or_insert_with(|| {
                // Namespacing by the entire binding keeps distinct pairs isolated
                // even if the short project id collides or a root is reassigned.
                use std::fmt::Write as _;
                let mut namespace = String::with_capacity(64);
                for byte in Sha256::digest(registration) {
                    let _ = write!(namespace, "{byte:02x}");
                }
                let path = self.home.join("restricted").join(namespace);
                let state = AppState::new(path).with_generic_event_settings(self.limits.clone());
                Arc::new(RegisteredEvents::new(state, root, self.lock.clone()))
            })
            .clone())
    }

    async fn serve(
        self: Arc<Self>,
        mut listener: platform::Listener,
        mut stopped: oneshot::Receiver<()>,
    ) -> io::Result<()> {
        let mut tasks = JoinSet::new();
        loop {
            tokio::select! {
                biased;
                _ = &mut stopped => break,
                Some(_) = tasks.join_next(), if !tasks.is_empty() => {},
                accepted = listener.accept(), if tasks.len() < MAX_CONNECTIONS => {
                    let stream = match accepted {
                        Ok(stream) => stream,
                        Err(e) if e.kind() == io::ErrorKind::PermissionDenied => continue,
                        Err(e) => return Err(e),
                    };
                    let daemon = self.clone();
                    tasks.spawn(async move {
                        let _ = timeout(Duration::from_secs(30),daemon.dispatch(stream)).await;
                    });
                }
            }
        }
        drop(listener);
        tasks.shutdown().await;
        let stores = self
            .stores
            .lock()
            .map_err(|_| io::ErrorKind::Other)?
            .values()
            .cloned()
            .collect::<Vec<_>>();
        for store in stores {
            store.drain().await;
        }
        Ok(())
    }

    async fn dispatch(&self, mut stream: impl AsyncRead + AsyncWrite + Unpin) -> io::Result<()> {
        let mut data = [0; 69];
        timeout(CONNECT, stream.read_exact(&mut data)).await??;
        let store = self.register(data)?;
        stream.write_all(MAGIC).await?;
        hyper::server::conn::http1::Builder::new()
            .keep_alive(false)
            .serve_connection(
                TokioIo::new(stream),
                TowerToHyperService::new(store.router()),
            )
            .await
            .map_err(io::Error::other)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registration_requires_a_known_version_and_canonical_scope() {
        let mut data = RestrictedScope::Profile.preface("root");
        data[5] = 1;
        assert!(RestrictedScope::decode(&data).is_err());
        data[5] = 0;
        data[0] = 0;
        assert!(RestrictedScope::decode(&data).is_err());
        let nil = RestrictedScope::Pair {
            repository: [0; 16],
            worktree: [1; 16],
        };
        assert!(resolve(&|_| Some("ok".into()), nil).is_err());
    }

    #[tokio::test]
    async fn attachment_waits_for_listener_after_lock_acquisition() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().canonicalize().unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&home, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        let lock = kindling_server::acquire_pid_lock(&home.join("restricted.pid")).unwrap();
        let start =
            || RestrictedRuntime::start(&home, RestrictedScope::Profile, |_| Some("p".into()));
        let mut attaching = std::pin::pin!(start());
        assert!(timeout(Duration::from_millis(30), &mut attaching)
            .await
            .is_err());
        drop(lock);
        let owner = start().await.unwrap();
        let attached = attaching.await.unwrap();
        assert!(!attached.owns_daemon());
        attached.shutdown().await.unwrap();
        owner.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn registered_stream_cannot_switch_projects_or_use_standalone_routes() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().canonicalize().unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&home, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        let scope = RestrictedScope::Pair {
            repository: [2; 16],
            worktree: [3; 16],
        };
        let runtime = RestrictedRuntime::start(&home, scope, |_| Some("one".into()))
            .await
            .unwrap();
        for (path, headers, status) in [
            ("/v1/generic-events", "", 403),
            (
                "/v1/generic-events/lookup",
                "X-Kindling-Project: two\r\n",
                403,
            ),
            (
                "/v1/generic-events",
                "X-Kindling-Project-Hex: 74776f\r\n",
                403,
            ),
            (
                "/v1/generic-events",
                "X-Kindling-Project: one\r\nX-Kindling-Project: two\r\n",
                403,
            ),
            ("/v1/observations", "X-Kindling-Project: one\r\n", 404),
            (
                "/v1/generic-events/forget",
                "X-Kindling-Project: one\r\n",
                404,
            ),
        ] {
            let mut stream = platform::connect(&home).await.unwrap();
            stream.write_all(&scope.preface("one")).await.unwrap();
            let mut ack = [0; 4];
            stream.read_exact(&mut ack).await.unwrap();
            assert_eq!(&ack, MAGIC);
            let request = format!("POST {path} HTTP/1.1\r\nHost: kindling.local\r\n{headers}Content-Length: 0\r\n\r\n");
            stream.write_all(request.as_bytes()).await.unwrap();
            let mut line = [0; 12];
            timeout(CONNECT, stream.read_exact(&mut line))
                .await
                .unwrap()
                .unwrap();
            assert_eq!(String::from_utf8_lossy(&line), format!("HTTP/1.1 {status}"));
        }
        assert!(!home.join("restricted").exists());
        runtime.shutdown().await.unwrap();
    }
}
