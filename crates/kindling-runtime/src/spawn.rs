//! Attach-or-start spawn wiring.
//!
//! The [`Runtime`](crate::Runtime) needs a [`Spawner`] that matches its
//! configured [`SpawnStrategy`](crate::SpawnStrategy). The client already only
//! invokes the spawner when the socket does not answer, so "attach to a running
//! daemon" needs no special case here — every strategy simply decides *what to
//! do when a spawn is actually required*:
//!
//! - [`SpawnStrategy::Embedded`] starts an in-process
//!   [`serve_with_options`] on a tokio task (the `cold_spawn_starts_daemon`
//!   pattern). The spawned [`JoinHandle`] and the daemon's [`ServeHandle`] are
//!   captured so the [`Runtime`](crate::Runtime) knows its own daemon's
//!   instance id and can stop it on [`shutdown`](crate::Runtime::shutdown).
//! - [`SpawnStrategy::AttachOnly`] errors when a spawn is required — it never
//!   starts a daemon.
//! - [`SpawnStrategy::External`] execs the real `kindling` binary on `PATH`.

use std::sync::Arc;

use kindling_client::Spawner;

#[cfg(feature = "embedded-daemon")]
use kindling_server::{
    serve_control, serve_with_options, ServeHandle, ServeOptions, ServerConfig, ServerError,
};
#[cfg(feature = "embedded-daemon")]
use std::future::Future;
#[cfg(feature = "embedded-daemon")]
use std::pin::Pin;
#[cfg(feature = "embedded-daemon")]
use std::sync::Mutex;
#[cfg(feature = "embedded-daemon")]
use std::task::Poll;
#[cfg(feature = "embedded-daemon")]
use std::time::Duration;
#[cfg(feature = "embedded-daemon")]
use tokio::task::{JoinError, JoinHandle};

/// Join handle for an in-process `serve` task.
#[cfg(feature = "embedded-daemon")]
pub(crate) type ServerJoinHandle = JoinHandle<Result<(), ServerError>>;

/// An in-process daemon this runtime started: its task and its serve handle.
#[cfg(feature = "embedded-daemon")]
#[derive(Debug)]
pub(crate) struct EmbeddedDaemon {
    pub(crate) task: ServerJoinHandle,
    handle: ServeHandle,
}

#[cfg(feature = "embedded-daemon")]
#[derive(Debug, Default)]
struct SlotState {
    daemon: Option<EmbeddedDaemon>,
    /// Set by [`ServerHandleSlot::shutdown`]: the spawner starts nothing more.
    closed: bool,
}

/// A handle to the in-process daemon task, when one was started.
///
/// Shared between the [`Spawner`] closure (which fills it the first time the
/// embedded daemon is actually started) and the [`Runtime`](crate::Runtime)
/// (which stops it on shutdown). Never drops a live [`JoinHandle`]: that
/// would detach the task and leave a daemon with no owner. The one handle it
/// may outlive is a task it has already aborted, which is cancelled at its
/// next `.await` whether or not anyone still holds the handle.
#[cfg(feature = "embedded-daemon")]
#[derive(Clone, Debug)]
pub(crate) struct ServerHandleSlot(Arc<Mutex<SlotState>>);

/// How an embedded daemon task ended: the result `serve_with_options`
/// returned, or why it returned nothing (a panic, or an abort).
#[cfg(feature = "embedded-daemon")]
type DaemonExit = Result<Result<(), ServerError>, JoinError>;

/// Map how the daemon task ended to the outcome of a shutdown (GH-513).
///
/// - A clean return is a clean shutdown, whether the daemon stopped on
///   request or had already idled out.
/// - [`ServerError::AlreadyRunning`] means the daemon lost the PID-lock race
///   to another daemon at startup and never served: the client attached to
///   the winner instead. This runtime owned no daemon, so there was nothing
///   to stop and nothing failed.
/// - Any other [`ServerError`] is a real failure: the daemon could not start
///   (bind, PID file, store) or its serve loop failed. A requested stop
///   returns `Ok`, so an error never comes from the stop itself.
/// - A panic is a failure, reported with its message. The panic has already
///   gone to the panic hook; it is not resumed in the caller.
/// - A cancelled task was aborted by this slot, by an earlier shutdown past
///   its bound that already returned [`ShutdownError::Aborted`]. (A failed
///   start aborts its task too, but takes it out of the slot first, so no
///   shutdown sees it.) Reporting it again would report the same abort
///   twice, so it reads as stopped.
#[cfg(feature = "embedded-daemon")]
fn classify_exit(exit: DaemonExit) -> Result<(), ShutdownError> {
    match exit {
        Ok(Ok(())) | Ok(Err(ServerError::AlreadyRunning(_))) => Ok(()),
        Ok(Err(error)) => Err(ShutdownError::Failed(error)),
        Err(join) if join.is_panic() => {
            Err(ShutdownError::Panicked(panic_message(join.into_panic())))
        }
        Err(_) => Ok(()),
    }
}

/// The message of a panic payload: the `&str` or `String` that `panic!`
/// carries, or a placeholder for any other payload.
#[cfg(feature = "embedded-daemon")]
fn panic_message(payload: Box<dyn std::any::Any + Send>) -> String {
    match payload.downcast::<String>() {
        Ok(message) => *message,
        Err(payload) => payload.downcast_ref::<&str>().map_or_else(
            || "non-string panic payload".to_owned(),
            |message| (*message).to_owned(),
        ),
    }
}

/// Why [`ServerHandleSlot::shutdown`] did not stop the daemon cleanly.
#[cfg(feature = "embedded-daemon")]
#[derive(Debug)]
pub(crate) enum ShutdownError {
    /// The daemon did not stop within the shutdown bound and was aborted.
    Aborted,
    /// The daemon task returned this error.
    Failed(ServerError),
    /// The daemon task panicked with this message.
    Panicked(String),
}

#[cfg(feature = "embedded-daemon")]
impl ServerHandleSlot {
    pub(crate) fn new() -> Self {
        Self(Arc::new(Mutex::new(SlotState::default())))
    }

    /// Spawn `serve_with_options(config, options)` unless a live task is
    /// already recorded or the slot is closed.
    ///
    /// A finished previous handle (idle-out, bind failure, lost PID lock) is
    /// replaced. A still-running one is kept: spawning another would either
    /// fail to bind or overwrite the live handle and detach it. Once the
    /// runtime has shut down, a client clone that finds no daemon gets an
    /// error instead of a daemon nobody owns.
    fn start_serve(&self, config: ServerConfig, options: ServeOptions) -> std::io::Result<()> {
        let mut guard = self.0.lock().map_err(|_| {
            std::io::Error::other("kindling-runtime: embedded server handle slot poisoned")
        })?;
        if guard.closed {
            return Err(std::io::Error::new(
                std::io::ErrorKind::NotConnected,
                "kindling-runtime: the runtime has shut down and will not start a daemon",
            ));
        }
        if guard.daemon.as_ref().is_some_and(|d| !d.task.is_finished()) {
            return Ok(());
        }
        let (control, handle) = serve_control();
        let task = tokio::spawn(serve_with_options(config, options, control));
        guard.daemon = Some(EmbeddedDaemon { task, handle });
        Ok(())
    }

    /// The instance id of the latest daemon this runtime started, once it
    /// holds the PID lock and listens (KINTEG-016). A daemon that lost the
    /// lock race never gets one, however recently the spawner fired. A
    /// response carrying this id came from this runtime's own daemon.
    pub(crate) fn instance_id(&self) -> Option<String> {
        self.0
            .lock()
            .ok()?
            .daemon
            .as_ref()
            .and_then(|d| d.handle.instance_id())
    }

    /// Close the slot, ask the stored daemon to stop, and wait up to
    /// `timeout` for it to drain. `timeout` bounds the whole call (GH-507):
    /// on expiry the task is aborted and [`ShutdownError::Aborted`] is
    /// returned at once,
    /// without waiting for the task to unwind. A task in synchronous work
    /// stops at its next `.await`, and keyed work may still be running; the
    /// aborted task stays in the slot until it finishes.
    ///
    /// Cancellation-safe (GH-519): the task stays in the slot while this
    /// waits and leaves it only once it has finished. A caller that drops
    /// this future (an outer timeout or `select!`) leaves the slot closed and
    /// still owning the daemon, which keeps draining; a later shutdown or
    /// [`abort_and_join`](Self::abort_and_join) can still stop it.
    ///
    /// Expects one shutdown at a time: a [`JoinHandle`] wakes only the last
    /// waiter that polled it.
    pub(crate) async fn shutdown(&self, timeout: Duration) -> Result<(), ShutdownError> {
        let signalled = match self.0.lock() {
            Ok(mut guard) => {
                guard.closed = true;
                guard.daemon.as_ref().map(|d| d.handle.shutdown()).is_some()
            }
            Err(_) => false,
        };
        if !signalled {
            return Ok(());
        }
        match tokio::time::timeout(timeout, self.join_in_place()).await {
            Ok(exit) => exit.map_or(Ok(()), classify_exit),
            Err(_) => {
                self.abort_in_place();
                Err(ShutdownError::Aborted)
            }
        }
    }

    /// Abort the stored task without waiting for it to finish, and clear it
    /// from the slot only if it already has. A task in synchronous work is
    /// cancelled at its next `.await`; until then it stays in the slot.
    fn abort_in_place(&self) {
        let Ok(mut guard) = self.0.lock() else {
            return;
        };
        if let Some(daemon) = guard.daemon.as_ref() {
            daemon.task.abort();
            if daemon.task.is_finished() {
                guard.daemon = None;
            }
        }
    }

    /// Wait for the stored task to finish, polling its [`JoinHandle`] where
    /// it sits in the slot, clear the slot once it has, and return how the
    /// task ended. Dropping this future drops nothing the slot owns. Resolves
    /// at once to `None` when the slot is empty (or poisoned).
    fn join_in_place(&self) -> impl Future<Output = Option<DaemonExit>> + '_ {
        std::future::poll_fn(move |cx| {
            let Ok(mut guard) = self.0.lock() else {
                return Poll::Ready(None);
            };
            let Some(daemon) = guard.daemon.as_mut() else {
                return Poll::Ready(None);
            };
            match Pin::new(&mut daemon.task).poll(cx) {
                // A completed JoinHandle must not be polled again: drop it
                // in the same critical section.
                Poll::Ready(exit) => {
                    guard.daemon = None;
                    Poll::Ready(Some(exit))
                }
                Poll::Pending => Poll::Pending,
            }
        })
    }

    /// Abort the stored task, if any, and wait for it to finish. Used when
    /// [`Runtime::start`](crate::Runtime::start) fails: no request was served,
    /// so there is no keyed work to drain.
    ///
    /// A poisoned mutex is treated as "no handle": the only code that holds
    /// this lock is the spawner storing a [`JoinHandle`], which never panics
    /// while holding it. If it somehow did, the daemon idles out on its own.
    pub(crate) async fn abort_and_join(&self) {
        if let Some(daemon) = self.take() {
            daemon.task.abort();
            let _ = daemon.task.await;
        }
    }

    /// Abort the stored task without awaiting it. Used from [`AbortOnDrop`],
    /// which cannot await.
    fn abort(&self) {
        if let Some(daemon) = self.take() {
            daemon.task.abort();
        }
    }

    /// Stop the stored daemon and wait for it, leaving the slot open, so the
    /// next request that finds no daemon starts a new one: an in-process
    /// restart, as after an idle-out.
    #[cfg(all(test, unix))]
    pub(crate) async fn stop_for_restart(&self) {
        if let Some(EmbeddedDaemon { task, handle }) = self.take() {
            handle.shutdown();
            let _ = task.await;
        }
    }

    /// Whether the slot is closed, and whether it holds a still-running task.
    #[cfg(test)]
    pub(crate) fn closed_and_owns_live_daemon(&self) -> (bool, bool) {
        let guard = self.0.lock().unwrap();
        (
            guard.closed,
            guard.daemon.as_ref().is_some_and(|d| !d.task.is_finished()),
        )
    }

    pub(crate) fn take(&self) -> Option<EmbeddedDaemon> {
        self.0.lock().ok().and_then(|mut g| g.daemon.take())
    }

    /// Store `task`, aborting it instead if a live task is already present.
    ///
    /// Returns the incoming handle when it was rejected (already aborted) so
    /// the caller can await it; `None` when it was stored.
    #[cfg(test)]
    pub(crate) fn record(&self, task: ServerJoinHandle) -> Option<ServerJoinHandle> {
        let Ok(mut guard) = self.0.lock() else {
            task.abort();
            return Some(task);
        };
        if guard.daemon.as_ref().is_some_and(|d| !d.task.is_finished()) {
            task.abort();
            return Some(task);
        }
        let (_, handle) = serve_control();
        guard.daemon = Some(EmbeddedDaemon { task, handle });
        None
    }
}

/// Drops abort any embedded task recorded in [`ServerHandleSlot`].
///
/// [`Runtime::start`](crate::Runtime::start) holds this across the health
/// probe so a failed or cancelled start does not detach the tokio task.
#[cfg(feature = "embedded-daemon")]
#[must_use = "dropping aborts the embedded daemon task"]
pub(crate) struct AbortOnDrop {
    slot: ServerHandleSlot,
    armed: bool,
}

#[cfg(feature = "embedded-daemon")]
impl AbortOnDrop {
    pub(crate) fn new(slot: ServerHandleSlot) -> Self {
        Self { slot, armed: true }
    }

    /// Keep the stored task (the [`Runtime`](crate::Runtime) now owns it).
    pub(crate) fn defuse(mut self) {
        self.armed = false;
    }
}

#[cfg(feature = "embedded-daemon")]
impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        if self.armed {
            self.slot.abort();
        }
    }
}

/// Tracks whether the embedded spawner has actually run. Exposed so callers
/// (and tests) can assert attach-vs-spawn behaviour.
#[derive(Clone, Debug, Default)]
pub(crate) struct SpawnFlag(Arc<std::sync::atomic::AtomicBool>);

impl SpawnFlag {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    pub(crate) fn mark(&self) {
        self.0.store(true, std::sync::atomic::Ordering::SeqCst);
    }

    pub(crate) fn fired(&self) -> bool {
        self.0.load(std::sync::atomic::Ordering::SeqCst)
    }
}

/// Build an embedded [`Spawner`] that starts `serve_with_options(config,
/// options)` on a tokio task the first time the client needs a daemon. Records
/// the [`JoinHandle`] and [`ServeHandle`] in `slot` and flips `flag` when it
/// runs. Each start gets a fresh serve control; the options are reused.
///
/// If a daemon is already listening on the configured socket, the client never
/// calls this closure (it connects directly), so no second daemon is started.
/// Concurrent calls on the same slot (two in-flight client requests racing a
/// cold socket) keep the first live task rather than detaching it.
#[cfg(feature = "embedded-daemon")]
pub(crate) fn embedded_spawner(
    config: ServerConfig,
    options: ServeOptions,
    slot: ServerHandleSlot,
    flag: SpawnFlag,
) -> Spawner {
    Spawner::custom(move || {
        flag.mark();
        slot.start_serve(config.clone(), options.clone())
    })
}

/// Build an attach-only [`Spawner`] that refuses to start a daemon.
///
/// Mirrors `TestDaemon`'s panic-spawner, but returns an error instead of
/// panicking so a missing daemon surfaces as
/// [`ClientError::Unavailable`](kindling_client::ClientError::Unavailable)
/// rather than aborting the process. `flag` is shared so an attach path can be
/// asserted to have *not* spawned.
pub(crate) fn attach_only_spawner(flag: SpawnFlag) -> Spawner {
    Spawner::custom(move || {
        // If this ever runs, the socket was not answering and AttachOnly was
        // asked to start a daemon — that is a configuration error.
        flag.mark();
        Err(std::io::Error::new(
            std::io::ErrorKind::NotConnected,
            "kindling-runtime: AttachOnly strategy will not start a daemon \
             (no daemon is listening on the configured socket)",
        ))
    })
}

#[cfg(all(test, feature = "embedded-daemon"))]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;
    use std::time::Duration;

    #[cfg(unix)]
    use kindling_client::{Client, ClientConfig, Transport};
    use kindling_server::ServerConfig;

    fn pending_server_task(dropped: Arc<AtomicBool>) -> ServerJoinHandle {
        tokio::spawn(async move {
            struct OnDrop(Arc<AtomicBool>);
            impl Drop for OnDrop {
                fn drop(&mut self) {
                    self.0.store(true, Ordering::SeqCst);
                }
            }
            let _on_drop = OnDrop(dropped);
            std::future::pending::<()>().await;
            Ok(())
        })
    }

    fn temp_server_config(home: &std::path::Path) -> ServerConfig {
        ServerConfig {
            socket_path: home.join("kindling.sock"),
            kindling_home: home.to_path_buf(),
            pid_path: home.join("kindling.pid"),
            port_path: home.join("kindling.port"),
            idle_timeout: Duration::from_secs(3600),
            transport: kindling_server::Transport::default(),
        }
    }

    #[tokio::test]
    async fn record_overlapping_live_task_keeps_first_and_aborts_second() {
        let slot = ServerHandleSlot::new();
        let first_dropped = Arc::new(AtomicBool::new(false));
        let second_dropped = Arc::new(AtomicBool::new(false));

        let first = pending_server_task(Arc::clone(&first_dropped));
        let second = pending_server_task(Arc::clone(&second_dropped));
        // Poll both once so their drop guards are live before we abort.
        tokio::task::yield_now().await;

        assert!(
            slot.record(first).is_none(),
            "the first live task must be stored"
        );
        let rejected = slot
            .record(second)
            .expect("overlapping live task must be rejected");
        let _ = rejected.await;

        assert!(
            !first_dropped.load(Ordering::SeqCst),
            "the first live task must stay owned, not aborted"
        );
        assert!(
            second_dropped.load(Ordering::SeqCst),
            "the overlapping task must be aborted rather than detached"
        );

        slot.abort_and_join().await;
        assert!(
            first_dropped.load(Ordering::SeqCst),
            "shutdown must abort the task the slot kept"
        );
    }

    #[tokio::test]
    async fn record_replaces_a_finished_task() {
        let slot = ServerHandleSlot::new();
        let replacement_dropped = Arc::new(AtomicBool::new(false));

        let finished: ServerJoinHandle = tokio::spawn(async { Ok(()) });
        while !finished.is_finished() {
            tokio::task::yield_now().await;
        }
        assert!(
            slot.record(finished).is_none(),
            "a finished handle must be stored so it can be replaced"
        );

        let replacement = pending_server_task(Arc::clone(&replacement_dropped));
        tokio::task::yield_now().await;
        assert!(
            slot.record(replacement).is_none(),
            "a finished previous handle must not prevent a replacement spawn"
        );
        assert!(
            !replacement_dropped.load(Ordering::SeqCst),
            "the replacement task must stay owned"
        );
        slot.abort_and_join().await;
        assert!(replacement_dropped.load(Ordering::SeqCst));
    }

    #[tokio::test]
    async fn abort_on_drop_cancels_live_task() {
        let slot = ServerHandleSlot::new();
        let dropped = Arc::new(AtomicBool::new(false));
        let handle = pending_server_task(Arc::clone(&dropped));
        tokio::task::yield_now().await;
        assert!(slot.record(handle).is_none());

        drop(AbortOnDrop::new(slot.clone()));
        tokio::task::yield_now().await;

        assert!(
            dropped.load(Ordering::SeqCst),
            "cancelling start must abort the spawned task rather than detach it"
        );
    }

    #[tokio::test]
    async fn defused_abort_on_drop_leaves_task_running() {
        let slot = ServerHandleSlot::new();
        let dropped = Arc::new(AtomicBool::new(false));
        let handle = pending_server_task(Arc::clone(&dropped));
        tokio::task::yield_now().await;
        assert!(slot.record(handle).is_none());

        AbortOnDrop::new(slot.clone()).defuse();
        tokio::task::yield_now().await;

        assert!(
            !dropped.load(Ordering::SeqCst),
            "a successful start must not abort the task it just spawned"
        );
        slot.abort_and_join().await;
    }

    /// Store `task` in a fresh slot and shut the slot down with a generous
    /// bound, so the result is the task's own outcome, not a timeout.
    async fn shutdown_after(task: ServerJoinHandle) -> Result<(), ShutdownError> {
        let slot = ServerHandleSlot::new();
        assert!(slot.record(task).is_none());
        let result = slot.shutdown(Duration::from_secs(30)).await;
        assert!(slot.take().is_none(), "a finished task leaves the slot");
        result
    }

    fn panicking_serve() -> Result<(), ServerError> {
        panic!("the embedded daemon blew up")
    }

    /// GH-513: a daemon task that ends with a `ServerError` is a failed
    /// shutdown, not a clean one.
    #[tokio::test]
    async fn shutdown_reports_the_daemon_error() {
        let task: ServerJoinHandle =
            tokio::spawn(async { Err(ServerError::Pid("pid file vanished".into())) });
        match shutdown_after(task).await {
            Err(ShutdownError::Failed(ServerError::Pid(message))) => {
                assert_eq!(message, "pid file vanished");
            }
            other => panic!("expected the daemon's own error, got {other:?}"),
        }
    }

    /// GH-513: a daemon task that panicked is a failed shutdown, and the
    /// error carries the panic message.
    #[tokio::test]
    async fn shutdown_reports_a_daemon_panic() {
        let task: ServerJoinHandle = tokio::spawn(async { panicking_serve() });
        match shutdown_after(task).await {
            Err(ShutdownError::Panicked(message)) => {
                assert_eq!(message, "the embedded daemon blew up");
            }
            other => panic!("expected a panic report, got {other:?}"),
        }
    }

    /// A daemon that lost the PID-lock race to another daemon never owned
    /// anything: the runtime attached to the winner. That is not a failure.
    #[tokio::test]
    async fn shutdown_after_a_lost_lock_race_is_ok() {
        let task: ServerJoinHandle =
            tokio::spawn(async { Err(ServerError::AlreadyRunning(Some(4242))) });
        assert!(shutdown_after(task).await.is_ok());
    }

    /// A daemon that stopped cleanly on its own (an idle-out) is a clean
    /// shutdown.
    #[tokio::test]
    async fn shutdown_after_a_clean_exit_is_ok() {
        let task: ServerJoinHandle = tokio::spawn(async { Ok(()) });
        assert!(shutdown_after(task).await.is_ok());
    }

    /// A task the slot itself aborted (an earlier shutdown past its bound,
    /// which already reported [`ShutdownError::Aborted`]) is not reported a
    /// second time when a later shutdown reaps it.
    #[tokio::test]
    async fn shutdown_of_a_task_already_aborted_is_ok() {
        let slot = ServerHandleSlot::new();
        let dropped = Arc::new(AtomicBool::new(false));
        let task = pending_server_task(Arc::clone(&dropped));
        tokio::task::yield_now().await;
        assert!(slot.record(task).is_none());

        assert!(matches!(
            slot.shutdown(Duration::from_millis(20)).await,
            Err(ShutdownError::Aborted)
        ));
        assert!(slot.shutdown(Duration::from_secs(30)).await.is_ok());
        assert!(dropped.load(Ordering::SeqCst), "the abort took effect");
        assert!(slot.take().is_none());
    }

    /// GH-519: a caller that drops the shutdown future (an outer timeout or
    /// `select!`) while the daemon drains must not detach the daemon. The
    /// slot keeps its task, stays closed, and a later shutdown stops it.
    #[tokio::test]
    async fn cancelled_shutdown_keeps_the_daemon_owned() {
        let slot = ServerHandleSlot::new();
        let dropped = Arc::new(AtomicBool::new(false));
        let task = pending_server_task(Arc::clone(&dropped));
        tokio::task::yield_now().await;
        assert!(slot.record(task).is_none());

        // The task ignores the stop request, so shutdown is still waiting
        // for it to drain when the outer bound drops the future.
        let outer = tokio::time::timeout(
            Duration::from_millis(50),
            slot.shutdown(Duration::from_secs(3600)),
        )
        .await;
        assert!(outer.is_err(), "the outer bound cancels the shutdown");
        tokio::task::yield_now().await;

        assert!(
            !dropped.load(Ordering::SeqCst),
            "a cancelled shutdown must not abort the daemon"
        );
        assert_eq!(
            slot.closed_and_owns_live_daemon(),
            (true, true),
            "the slot stays closed and still owns the live daemon"
        );
        let refused = slot.start_serve(
            temp_server_config(std::path::Path::new("/nonexistent/kindling-gh-519")),
            ServeOptions::default(),
        );
        assert!(refused.is_err(), "a closed slot starts nothing");

        // A later shutdown still owns the task: past its bound it aborts it
        // and returns. The slot keeps the aborted task until it finishes.
        assert!(slot.shutdown(Duration::from_millis(50)).await.is_err());
        tokio::time::timeout(Duration::from_secs(30), slot.join_in_place())
            .await
            .expect("the aborted task finishes once it yields");
        assert!(
            dropped.load(Ordering::SeqCst),
            "the later shutdown must abort the daemon it still owns"
        );
        assert!(slot.take().is_none(), "a stopped daemon leaves the slot");
    }

    /// GH-507: the shutdown bound covers the whole call. A daemon task stuck
    /// in synchronous work cannot be cancelled until it next yields, so
    /// waiting for the aborted task to finish could outlast the bound. Past
    /// the bound, shutdown aborts the task and returns at once; the slot
    /// keeps the aborted task until it finishes.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn shutdown_past_its_bound_returns_while_the_task_is_in_sync_work() {
        let slot = ServerHandleSlot::new();
        let dropped = Arc::new(AtomicBool::new(false));
        let (blocked_tx, blocked_rx) = tokio::sync::oneshot::channel::<()>();
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let task: ServerJoinHandle = tokio::spawn({
            let dropped = Arc::clone(&dropped);
            async move {
                struct OnDrop(Arc<AtomicBool>);
                impl Drop for OnDrop {
                    fn drop(&mut self) {
                        self.0.store(true, Ordering::SeqCst);
                    }
                }
                let _on_drop = OnDrop(dropped);
                let _ = blocked_tx.send(());
                // Synchronous work: abort cannot interrupt it.
                let _ = release_rx.recv();
                std::future::pending::<()>().await;
                Ok(())
            }
        });
        blocked_rx
            .await
            .expect("the task reached its synchronous work");
        assert!(slot.record(task).is_none());

        // The outer bound only catches a shutdown that never returns: the
        // task stays blocked until the test releases it below.
        let result = tokio::time::timeout(
            Duration::from_secs(30),
            slot.shutdown(Duration::from_millis(50)),
        )
        .await;
        let still_blocked = !dropped.load(Ordering::SeqCst);
        let owned = slot.closed_and_owns_live_daemon();
        release_tx.send(()).unwrap();

        let shutdown = result.expect("shutdown returned while the task was still blocked");
        assert!(
            shutdown.is_err(),
            "a daemon aborted past the bound is not Ok"
        );
        assert!(still_blocked, "the task was still in its synchronous work");
        assert_eq!(
            owned,
            (true, true),
            "the slot stays closed and still owns the aborted task"
        );

        // Once the task yields, the abort takes effect and the slot reaps it.
        tokio::time::timeout(Duration::from_secs(30), slot.join_in_place())
            .await
            .expect("the aborted task finishes once it yields");
        assert!(dropped.load(Ordering::SeqCst), "the abort took effect");
        assert!(slot.take().is_none(), "a finished task leaves the slot");
    }

    /// The spawner fired, but its daemon lost the PID lock to another owner:
    /// it never answers as this runtime's daemon, so it has no instance id.
    /// A daemon that holds the lock has one.
    #[cfg(unix)]
    #[tokio::test]
    async fn only_a_daemon_holding_the_lock_has_an_instance_id() {
        let home = tempfile::tempdir().unwrap();
        let server_config = temp_server_config(home.path());
        let flag = SpawnFlag::new();

        let other_owner = kindling_server::acquire_pid_lock(&server_config.pid_path).unwrap();
        let slot = ServerHandleSlot::new();
        slot.start_serve(server_config.clone(), ServeOptions::default())
            .unwrap();
        flag.mark();
        for _ in 0..400 {
            if slot
                .0
                .lock()
                .unwrap()
                .daemon
                .as_ref()
                .unwrap()
                .task
                .is_finished()
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert!(flag.fired());
        assert_eq!(
            slot.instance_id(),
            None,
            "a daemon that lost the PID lock is not this runtime's daemon"
        );
        drop(other_owner);

        let slot = ServerHandleSlot::new();
        slot.start_serve(server_config, ServeOptions::default())
            .unwrap();
        for _ in 0..400 {
            if slot.instance_id().is_some() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let instance = slot.instance_id().expect("the lock holder has an id");
        assert_eq!(instance.len(), 32);
        assert!(slot.shutdown(Duration::from_secs(10)).await.is_ok());
        assert_eq!(slot.instance_id(), None);
    }

    /// Controlled failure: the embedded spawner runs and the daemon answers,
    /// then health fails (schema mismatch). The slot must still own the task
    /// so the start-failure path can abort it instead of detaching.
    #[cfg(unix)]
    #[tokio::test]
    async fn health_failure_after_spawn_still_owns_task() {
        let home = tempfile::tempdir().unwrap();
        let server_config = temp_server_config(home.path());
        let socket = server_config.socket_path.clone();
        let slot = ServerHandleSlot::new();
        let flag = SpawnFlag::new();
        let spawner = embedded_spawner(
            server_config,
            ServeOptions::default(),
            slot.clone(),
            flag.clone(),
        );

        let client = Client::with_config(ClientConfig {
            socket_path: socket.clone(),
            port_path: home.path().join("kindling.port"),
            project_root: "/tmp/kindling-runtime-test/project-a".to_string(),
            expected_schema_version: u32::MAX,
            connect_timeout: Duration::from_secs(2),
            poll_interval: Duration::from_millis(5),
            spawn: spawner,
            transport: Transport::Uds,
            spawn_log_path: None,
        });

        let err = client.health().await.expect_err("schema mismatch");
        assert!(
            matches!(err, kindling_client::ClientError::SchemaMismatch { .. }),
            "expected SchemaMismatch, got {err:?}"
        );
        assert!(flag.fired(), "embedded spawner must have run");

        let handle = slot
            .take()
            .expect("failed health must not drop the JoinHandle")
            .task;
        assert!(
            !handle.is_finished(),
            "the spawned daemon must still be running after a failed probe"
        );
        handle.abort();
        let _ = handle.await;
    }

    /// Two in-flight client health calls on a cold socket both invoke the
    /// spawner. The slot must keep exactly one live task, and aborting it
    /// must stop the daemon.
    #[cfg(unix)]
    #[tokio::test]
    async fn overlapping_client_health_keeps_one_live_task() {
        let home = tempfile::tempdir().unwrap();
        let server_config = temp_server_config(home.path());
        let socket = server_config.socket_path.clone();
        let slot = ServerHandleSlot::new();
        let flag = SpawnFlag::new();
        let spawner = embedded_spawner(server_config, ServeOptions::default(), slot.clone(), flag);

        let client = Client::with_config(ClientConfig {
            socket_path: socket.clone(),
            port_path: home.path().join("kindling.port"),
            project_root: "/tmp/kindling-runtime-test/project-a".to_string(),
            expected_schema_version: kindling_client::EXPECTED_SCHEMA_VERSION,
            connect_timeout: Duration::from_secs(2),
            poll_interval: Duration::from_millis(5),
            spawn: spawner,
            transport: Transport::Uds,
            spawn_log_path: None,
        });
        let other = client.clone();

        let (a, b) = tokio::join!(client.health(), other.health());
        a.expect("health a");
        b.expect("health b");

        let handle = slot.take().expect("slot must own the daemon").task;
        assert!(
            !handle.is_finished(),
            "overlapping spawns must not replace the live task with a finished one"
        );
        handle.abort();
        let _ = handle.await;
        let _ = std::fs::remove_file(&socket);

        let attach = Client::with_config(ClientConfig {
            socket_path: socket,
            port_path: home.path().join("kindling.port"),
            project_root: "/tmp/kindling-runtime-test/project-a".to_string(),
            expected_schema_version: kindling_client::EXPECTED_SCHEMA_VERSION,
            connect_timeout: Duration::from_millis(200),
            poll_interval: Duration::from_millis(5),
            spawn: Spawner::custom(|| {
                Err(std::io::Error::new(
                    std::io::ErrorKind::NotConnected,
                    "attach-only",
                ))
            }),
            transport: Transport::Uds,
            spawn_log_path: None,
        });
        attach
            .health()
            .await
            .expect_err("aborted overlapping spawn must not leave a daemon");
    }
}
