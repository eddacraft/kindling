//! Serve-time options and the per-call control for [`serve_with_options`].
//!
//! [`ServerConfig`](crate::ServerConfig) has public fields and is not
//! `#[non_exhaustive]`, so new serve-time settings live here instead.
//!
//! [`serve_with_options`]: crate::serve_with_options

use std::sync::Arc;

use tokio::sync::watch;

/// Keyed generic-event limits for a daemon. They apply to every project the
/// daemon serves.
#[non_exhaustive]
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GenericEventServerSettings {
    /// Cap on live generic-event payload bytes per project. `None` means no
    /// quota. The daemon advertises this value as `projectQuotaBytes`.
    pub project_quota_bytes: Option<u64>,
    /// Reject new keyed rows while free disk space is below this many bytes.
    /// `None` keeps the 64 MiB default; `Some(0)` disables the floor.
    pub low_disk_floor_bytes: Option<u64>,
}

/// Options for [`serve_with_options`](crate::serve_with_options).
#[non_exhaustive]
#[derive(Debug, Clone, Default)]
pub struct ServeOptions {
    /// Keyed generic-event limits.
    pub generic_events: GenericEventServerSettings,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Readiness {
    Pending,
    /// Ready, with the instance id the daemon labels its responses with.
    Ready(Option<Arc<str>>),
}

/// The daemon's side of one serve call: it reports readiness and observes a
/// shutdown request. Create it with [`serve_control`] and pass it to exactly
/// one [`serve_with_options`](crate::serve_with_options) call.
///
/// [`ServeControl::default`] never shuts down and reports to nobody.
#[derive(Debug)]
pub struct ServeControl {
    shutdown: watch::Receiver<bool>,
    ready: watch::Sender<Readiness>,
    /// Set by serve once it holds the PID lock (KINTEG-016).
    instance: Option<Arc<str>>,
}

/// The caller's side of one serve call.
#[derive(Debug)]
pub struct ServeHandle {
    shutdown: watch::Sender<bool>,
    ready: watch::Receiver<Readiness>,
}

/// Create a connected [`ServeControl`] and [`ServeHandle`].
pub fn serve_control() -> (ServeControl, ServeHandle) {
    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let (ready_tx, ready_rx) = watch::channel(Readiness::Pending);
    (
        ServeControl {
            shutdown: shutdown_rx,
            ready: ready_tx,
            instance: None,
        },
        ServeHandle {
            shutdown: shutdown_tx,
            ready: ready_rx,
        },
    )
}

impl Default for ServeControl {
    fn default() -> Self {
        serve_control().0
    }
}

impl ServeControl {
    /// Record the instance id this serve call labels its responses with.
    pub(crate) fn assign_instance(&mut self, instance: Arc<str>) {
        self.instance = Some(instance);
    }

    /// Record that the daemon holds its ownership lock and listener.
    pub(crate) fn mark_ready(&self) {
        self.ready
            .send_replace(Readiness::Ready(self.instance.clone()));
    }

    /// A future that resolves once shutdown is requested. It never resolves if
    /// the handle was dropped without requesting shutdown.
    pub(crate) fn shutdown_requested(
        &self,
    ) -> impl std::future::Future<Output = ()> + Send + 'static {
        let mut shutdown = self.shutdown.clone();
        async move {
            loop {
                if *shutdown.borrow_and_update() {
                    return;
                }
                if shutdown.changed().await.is_err() {
                    std::future::pending::<()>().await;
                }
            }
        }
    }
}

impl ServeHandle {
    /// Ask the daemon to stop. Serve stops accepting connections, waits for
    /// in-flight work to finish, then releases its lock and listener. The
    /// request is sticky: a daemon that has not started waiting yet still
    /// stops.
    pub fn shutdown(&self) {
        self.shutdown.send_replace(true);
    }

    /// Whether the daemon holds its ownership lock and listener right now,
    /// without waiting. It stays `true` after serve returns: pair it with the
    /// serve task's own state to know the daemon is still running.
    pub fn is_ready(&self) -> bool {
        matches!(*self.ready.borrow(), Readiness::Ready(_))
    }

    /// The id this daemon sends in the `X-Kindling-Instance` header of every
    /// response (KINTEG-016). `None` until the daemon is ready, so only a
    /// daemon that holds its lock has one. Each serve call has a new id.
    pub fn instance_id(&self) -> Option<String> {
        match &*self.ready.borrow() {
            Readiness::Ready(instance) => instance.as_deref().map(str::to_string),
            Readiness::Pending => None,
        }
    }

    /// Wait until the daemon holds its ownership lock and listener. Returns
    /// `false` if the serve call ended first, for example because another
    /// daemon owns the lock.
    pub async fn ready(&self) -> bool {
        let mut ready = self.ready.clone();
        // Bound so the borrowed `Ref` from `wait_for` is dropped before `ready`.
        let reached = ready
            .wait_for(|state| matches!(state, Readiness::Ready(_)))
            .await
            .is_ok();
        reached
    }
}
