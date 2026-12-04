//! Shared application state: the per-project service registry and the
//! activity tracker that drives idle shutdown.
//!
//! # Concurrency model (PERF-002)
//!
//! Each project has one **writer** [`KindlingService`] behind a mutex — the
//! WAL single-writer model — and a small pool of **read-only** services opened
//! on the same database file. Read endpoints run on a pooled reader inside one
//! read transaction, so a slow search holds a WAL snapshot instead of the write
//! lock, and captures keep committing while it runs. All database work runs on
//! tokio's blocking pool ([`tokio::task::spawn_blocking`]), never on an async
//! runtime thread, so one slow query cannot stall unrelated requests either.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use kindling_service::{KindlingService, ServiceError};
use kindling_store::{project_db_path, project_id, StoreError, StoreOptions};

use crate::error::ApiError;

/// Most read-only connections kept per project. Reads beyond this wait for a
/// free connection (on the blocking pool, not an async thread). Bounded so a
/// burst of searches cannot open an unbounded number of SQLite connections,
/// each with its own page cache.
const MAX_READERS_PER_PROJECT: usize = 4;

/// Environment variable overriding how long a `session` capsule may stay idle
/// before the daemon closes it as abandoned, in whole hours.
pub(crate) const ABANDONED_HOURS_ENV: &str = "KINDLING_ABANDONED_CAPSULE_HOURS";

/// Default idle time before an open `session` capsule counts as abandoned.
const DEFAULT_ABANDONED_HOURS: u64 = 24;

/// Most capsules one recovery pass closes, oldest first. A larger backlog
/// converges over later passes, so one pass stays short.
const RECOVERY_PASS_LIMIT: u32 = 500;

/// Pause between capsules in a recovery pass, after the writer lock is
/// released. `std::sync::Mutex` is not fair, and yielding does not hand a
/// futex mutex to a waiter: the sweep could take the lock straight back and
/// keep a capture waiting. A short sleep lets a waiting capture in. It adds
/// at most about 0.5 s to a full 500-capsule pass, which runs in the
/// background.
const RECOVERY_CAPSULE_PAUSE: Duration = Duration::from_millis(1);

/// Per-project handles: the single writer and the read-only pool.
struct Project {
    /// The only read-write connection. `rusqlite::Connection` is
    /// `Send + !Sync`, so it lives behind a mutex, which also serialises writes.
    writer: Arc<Mutex<KindlingService>>,
    readers: ReaderPool,
    /// The background recovery pass started when the project was opened, so
    /// tests can wait for it. `None` once taken, or when it ran on a plain
    /// thread because no tokio runtime was available.
    #[cfg_attr(not(test), allow(dead_code))]
    first_pass: Mutex<Option<tokio::task::JoinHandle<()>>>,
}

/// One [`Project`] per project, keyed by the project-id hash. The registry
/// mutex only guards the map (and the one-time open), never per-request DB
/// work.
type Registry = Arc<Mutex<HashMap<String, Arc<Project>>>>;

#[cfg(test)]
type ReadHook = Arc<dyn Fn() + Send + Sync>;

#[cfg(test)]
type RecoveryHook = Arc<dyn Fn() + Send + Sync>;

/// Shared, cloneable application state handed to every handler.
#[derive(Clone)]
pub struct AppState {
    kindling_home: PathBuf,
    services: Registry,
    activity: Arc<Activity>,
    /// Idle time after which an open `session` capsule is closed as abandoned.
    abandoned_after: Duration,
    /// Set when [`crate::serve`] returns. Recovery passes check it between
    /// capsules: aborting a tokio task does not stop a closure already running
    /// on the blocking pool.
    recovery_cancelled: Arc<AtomicBool>,
    /// Test hook run inside a read, after its snapshot is taken.
    #[cfg(test)]
    read_hook: Option<ReadHook>,
    /// Test hook run by a recovery pass before each capsule, outside the
    /// writer lock.
    #[cfg(test)]
    recovery_hook: Option<RecoveryHook>,
}

impl AppState {
    /// Build state rooted at `kindling_home`. Project DBs live under
    /// `kindling_home/projects/<hash>/kindling.db`.
    ///
    /// Reads the abandoned-capsule threshold from
    /// `KINDLING_ABANDONED_CAPSULE_HOURS` (positive whole hours, default 24).
    pub fn new(kindling_home: PathBuf) -> Self {
        let (abandoned_after, warning) =
            abandoned_after_from(std::env::var_os(ABANDONED_HOURS_ENV).as_deref());
        if let Some(warning) = warning {
            eprintln!("{warning}");
        }
        Self {
            kindling_home,
            services: Arc::new(Mutex::new(HashMap::new())),
            activity: Arc::new(Activity::new()),
            abandoned_after,
            recovery_cancelled: Arc::new(AtomicBool::new(false)),
            #[cfg(test)]
            read_hook: None,
            #[cfg(test)]
            recovery_hook: None,
        }
    }

    /// Override the abandoned-capsule threshold.
    #[cfg(test)]
    pub(crate) fn with_abandoned_after(mut self, abandoned_after: Duration) -> Self {
        self.abandoned_after = abandoned_after;
        self
    }

    /// Install a hook that every read runs while holding its read snapshot.
    #[cfg(test)]
    pub(crate) fn with_read_hook(mut self, hook: ReadHook) -> Self {
        self.read_hook = Some(hook);
        self
    }

    /// Install a hook that recovery passes run before each capsule.
    #[cfg(test)]
    pub(crate) fn with_recovery_hook(mut self, hook: RecoveryHook) -> Self {
        self.recovery_hook = Some(hook);
        self
    }

    /// Wait for the background recovery pass started when `project_root` was
    /// first opened. Returns at once if the project is not open or the pass
    /// was already waited for.
    #[cfg(test)]
    pub(crate) async fn first_pass_finished(&self, project_root: &str) {
        let project = {
            let map = self.services.lock().expect("registry mutex poisoned");
            map.get(&project_id(project_root)).cloned()
        };
        let handle = project.and_then(|p| p.first_pass.lock().unwrap().take());
        if let Some(handle) = handle {
            handle.await.expect("first recovery pass panicked");
        }
    }

    /// Stop recovery: passes in progress stop before their next capsule, and
    /// later passes do nothing. Called when [`crate::serve`] returns.
    pub(crate) fn cancel_recovery(&self) {
        self.recovery_cancelled.store(true, Ordering::SeqCst);
    }

    fn recovery_cancelled(&self) -> bool {
        self.recovery_cancelled.load(Ordering::SeqCst)
    }

    /// kindling home root.
    pub fn kindling_home(&self) -> &PathBuf {
        &self.kindling_home
    }

    /// Activity tracker (for the idle-shutdown layer/task).
    pub fn activity(&self) -> &Arc<Activity> {
        &self.activity
    }

    /// Project ids for every project that has been touched this session (used
    /// by `/v1/health`). Sorted for deterministic output.
    pub fn known_project_ids(&self) -> Vec<String> {
        let map = self.services.lock().expect("registry mutex poisoned");
        let mut ids: Vec<String> = map.keys().cloned().collect();
        ids.sort();
        ids
    }

    /// Resolve (and lazily open) the **writer** service for `project_root`.
    /// The DB path is derived from the store's hashing — the single source of
    /// truth — so the daemon and any other consumer of the same project share
    /// one database.
    ///
    /// Returns a clone of the per-project `Arc<Mutex<KindlingService>>`; the
    /// caller locks it, does synchronous DB work, and drops the lock. Never
    /// hold this lock across an `.await`. The HTTP handlers use [`Self::read`]
    /// and [`Self::write`] instead, which also move the work off async threads.
    pub fn service_for(&self, project_root: &str) -> Result<Arc<Mutex<KindlingService>>, ApiError> {
        Ok(Arc::clone(&self.project_for(project_root)?.writer))
    }

    /// Resolve (and lazily open) the project. The writer is opened first, so a
    /// fresh database is created and migrated before any read-only connection
    /// is attempted (a read-only open of an uninitialised file fails).
    fn project_for(&self, project_root: &str) -> Result<Arc<Project>, ApiError> {
        let key = project_id(project_root);

        // Fast path: already open.
        {
            let map = self.services.lock().expect("registry mutex poisoned");
            if let Some(project) = map.get(&key) {
                return Ok(Arc::clone(project));
            }
        }

        // Open outside the registry lock would risk a double-open race; instead
        // open under the lock. DB open is fast and rare (once per project).
        let project = {
            let mut map = self.services.lock().expect("registry mutex poisoned");
            if let Some(project) = map.get(&key) {
                return Ok(Arc::clone(project));
            }
            let db_path = project_db_path(&self.kindling_home, project_root);
            let writer = KindlingService::open(&db_path)
                .map_err(|e| ApiError::Internal(format!("opening project db: {e}")))?;
            let project = Arc::new(Project {
                writer: Arc::new(Mutex::new(writer)),
                readers: ReaderPool::new(db_path, MAX_READERS_PER_PROJECT),
                first_pass: Mutex::new(None),
            });
            map.insert(key, Arc::clone(&project));
            project
        };

        // First open: close capsules abandoned while no daemon had this project
        // open, in the background, after the registry lock is released. The
        // request that opened the project does not wait for it.
        self.spawn_first_pass(&project);
        Ok(project)
    }

    /// Start the first recovery pass for a newly opened project on the
    /// blocking pool. Like the hourly pass it holds no request guard: it is
    /// not client activity, so it neither delays nor prevents idle shutdown.
    /// Without a tokio runtime (a caller outside the daemon) it runs on a
    /// plain thread instead.
    fn spawn_first_pass(&self, project: &Arc<Project>) {
        let state = self.clone();
        let target = Arc::clone(project);
        let pass = move || state.recover_abandoned(&target);
        match tokio::runtime::Handle::try_current() {
            Ok(runtime) => {
                let handle = runtime.spawn_blocking(pass);
                *project
                    .first_pass
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(handle);
            }
            Err(_) => {
                if let Err(err) = std::thread::Builder::new()
                    .name("kindling-recovery".to_string())
                    .spawn(pass)
                {
                    eprintln!("[kindling] could not start abandoned-capsule recovery: {err}");
                }
            }
        }
    }

    /// One recovery pass over every project opened so far, on the blocking
    /// pool. Deliberately not wrapped in a request guard: a background pass is
    /// not client activity, so it neither delays nor prevents idle shutdown.
    pub(crate) async fn recover_all_projects(&self) {
        let projects: Vec<Arc<Project>> = {
            let map = self.services.lock().expect("registry mutex poisoned");
            map.values().cloned().collect()
        };
        if projects.is_empty() {
            return;
        }
        let state = self.clone();
        let pass = tokio::task::spawn_blocking(move || {
            for project in &projects {
                if state.recovery_cancelled() {
                    return;
                }
                state.recover_abandoned(project);
            }
        });
        if let Err(err) = pass.await {
            eprintln!("[kindling] abandoned-capsule recovery task failed: {err}");
        }
    }

    /// Close this project's abandoned hook `session` capsules: at most
    /// [`RECOVERY_PASS_LIMIT`], oldest first. Candidates are listed on a
    /// pooled reader; the writer lock is then taken once per capsule, never
    /// across the pass, and the pass pauses for [`RECOVERY_CAPSULE_PAUSE`]
    /// after releasing it so a waiting capture gets the lock. The pass stops
    /// before the next capsule once recovery is cancelled. Errors are logged,
    /// never raised.
    fn recover_abandoned(&self, project: &Project) {
        if self.recovery_cancelled() {
            return;
        }
        let now = wall_clock_ms();
        let idle_ms = i64::try_from(self.abandoned_after.as_millis()).unwrap_or(i64::MAX);
        // A reader's snapshot may be stale by the time a capsule is closed;
        // that is safe because each close re-checks the capsule in its own
        // write transaction.
        let candidates = match project.readers.acquire() {
            Ok(reader) => reader.abandoned_session_capsules_at(now, idle_ms, RECOVERY_PASS_LIMIT),
            Err(_) => match project.writer.lock() {
                Ok(writer) => {
                    writer.abandoned_session_capsules_at(now, idle_ms, RECOVERY_PASS_LIMIT)
                }
                Err(_) => return,
            },
        };
        let candidates = match candidates {
            Ok(candidates) => candidates,
            Err(err) => {
                eprintln!("[kindling] abandoned-capsule recovery failed: {err}");
                return;
            }
        };
        for capsule_id in candidates {
            #[cfg(test)]
            if let Some(hook) = &self.recovery_hook {
                hook();
            }
            if self.recovery_cancelled() {
                return;
            }
            {
                let Ok(writer) = project.writer.lock() else {
                    return;
                };
                if let Err(err) = writer.recover_abandoned_capsule_at(&capsule_id, now, idle_ms) {
                    eprintln!("[kindling] could not close abandoned capsule {capsule_id}: {err}");
                }
            }
            std::thread::sleep(RECOVERY_CAPSULE_PAUSE);
        }
    }

    /// Run `op` on the project's writer, serialised with every other write,
    /// on the blocking pool.
    pub(crate) async fn write<T, F>(&self, project_root: String, op: F) -> Result<T, ApiError>
    where
        T: Send + 'static,
        F: FnOnce(&KindlingService) -> Result<T, ServiceError> + Send + 'static,
    {
        let state = self.clone();
        run_blocking(self, move || {
            let project = state.project_for(&project_root)?;
            let writer = project.writer.lock().expect("service mutex poisoned");
            Ok(op(&writer)?)
        })
        .await
    }

    /// Run a read-only `op` on a pooled read-only connection, inside one read
    /// transaction (a single consistent snapshot), on the blocking pool.
    ///
    /// `op` must not write. It sees every write committed before the snapshot
    /// is taken. If a read-only connection cannot be opened, the read falls
    /// back to the writer, as before this pool existed.
    pub(crate) async fn read<T, F>(&self, project_root: String, op: F) -> Result<T, ApiError>
    where
        T: Send + 'static,
        F: FnOnce(&KindlingService) -> Result<T, ServiceError> + Send + 'static,
    {
        let state = self.clone();
        run_blocking(self, move || {
            let project = state.project_for(&project_root)?;
            let result = match project.readers.acquire() {
                Ok(reader) => state.read_in_snapshot(&reader, op),
                Err(_) => {
                    let writer = project.writer.lock().expect("service mutex poisoned");
                    state.read_in_snapshot(&writer, op)
                }
            };
            result
        })
        .await
    }

    fn read_in_snapshot<T, F>(&self, service: &KindlingService, op: F) -> Result<T, ApiError>
    where
        F: FnOnce(&KindlingService) -> Result<T, ServiceError>,
    {
        let conn = service.store().connection();
        // Rolled back on drop: a read transaction has nothing to commit.
        let _snapshot = conn
            .unchecked_transaction()
            .map_err(|e| ServiceError::from(StoreError::from(e)))?;
        #[cfg(test)]
        if let Some(hook) = &self.read_hook {
            // Take the WAL read snapshot now, then let the test hold it open.
            conn.query_row("SELECT count(*) FROM observations", [], |_| Ok(()))
                .map_err(|e| ServiceError::from(StoreError::from(e)))?;
            hook();
        }
        Ok(op(service)?)
    }
}

/// Parse `KINDLING_ABANDONED_CAPSULE_HOURS`: a positive whole number of hours.
/// Unset means the 24 h default; any other value also falls back to 24 h and
/// returns the warning line to log.
fn abandoned_after_from(value: Option<&std::ffi::OsStr>) -> (Duration, Option<String>) {
    let default = Duration::from_secs(DEFAULT_ABANDONED_HOURS * 3600);
    let Some(raw) = value else {
        return (default, None);
    };
    match raw.to_str().and_then(|s| s.trim().parse::<u64>().ok()) {
        Some(hours) if hours > 0 && hours <= u64::MAX / 3600 => {
            (Duration::from_secs(hours * 3600), None)
        }
        _ => (
            default,
            Some(format!(
                "[kindling] invalid {ABANDONED_HOURS_ENV}={}, using {DEFAULT_ABANDONED_HOURS}",
                raw.to_string_lossy()
            )),
        ),
    }
}

/// Wall-clock time in epoch milliseconds.
fn wall_clock_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

/// Run blocking DB work on tokio's blocking pool. The request stays counted
/// as in flight until the work finishes, even if the handler future is
/// dropped first (client disconnect), so idle shutdown never races a running
/// write. A panic in the work is re-raised on the handler task, as it was when
/// handlers ran the work inline.
async fn run_blocking<T, F>(state: &AppState, work: F) -> Result<T, ApiError>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T, ApiError> + Send + 'static,
{
    let in_flight = RequestGuard::new(Arc::clone(&state.activity));
    let task = tokio::task::spawn_blocking(move || {
        let _in_flight = in_flight;
        work()
    });
    match task.await {
        Ok(result) => result,
        Err(err) if err.is_panic() => std::panic::resume_unwind(err.into_panic()),
        Err(err) => Err(ApiError::Internal(format!("database task failed: {err}"))),
    }
}

/// A bounded pool of read-only [`KindlingService`]s over one database file.
/// Connections are opened lazily and kept for reuse.
struct ReaderPool {
    db_path: PathBuf,
    max: usize,
    state: Mutex<PoolState>,
    available: Condvar,
}

struct PoolState {
    idle: Vec<KindlingService>,
    /// Connections that exist (idle or leased).
    open: usize,
}

impl ReaderPool {
    fn new(db_path: PathBuf, max: usize) -> Self {
        Self {
            db_path,
            max,
            state: Mutex::new(PoolState {
                idle: Vec::new(),
                open: 0,
            }),
            available: Condvar::new(),
        }
    }

    /// Take an idle reader, open a new one under the cap, or wait for one to
    /// be returned. Blocks; call only from the blocking pool.
    fn acquire(&self) -> Result<ReaderLease<'_>, ServiceError> {
        let mut state = self.state.lock().expect("reader pool mutex poisoned");
        loop {
            if let Some(service) = state.idle.pop() {
                return Ok(ReaderLease {
                    pool: self,
                    service: Some(service),
                });
            }
            if state.open < self.max {
                state.open += 1;
                drop(state);
                let opened = KindlingService::open_with_options(
                    &self.db_path,
                    &StoreOptions { readonly: true },
                );
                return match opened {
                    Ok(service) => Ok(ReaderLease {
                        pool: self,
                        service: Some(service),
                    }),
                    Err(err) => {
                        let mut state = self.state.lock().expect("reader pool mutex poisoned");
                        state.open -= 1;
                        self.available.notify_one();
                        Err(err)
                    }
                };
            }
            state = self
                .available
                .wait(state)
                .expect("reader pool mutex poisoned");
        }
    }
}

/// A leased reader; returns to the pool on drop.
struct ReaderLease<'a> {
    pool: &'a ReaderPool,
    service: Option<KindlingService>,
}

impl std::ops::Deref for ReaderLease<'_> {
    type Target = KindlingService;

    fn deref(&self) -> &KindlingService {
        self.service
            .as_ref()
            .expect("lease holds a service until drop")
    }
}

impl Drop for ReaderLease<'_> {
    fn drop(&mut self) {
        if let Some(service) = self.service.take() {
            // Recover a poisoned lock: returning a connection must not panic
            // during unwinding.
            let mut state = self
                .pool
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            state.idle.push(service);
            self.pool.available.notify_one();
        }
    }
}

/// Tracks in-flight request count and last-activity time for idle shutdown.
#[derive(Debug)]
pub struct Activity {
    in_flight: AtomicU64,
    /// Millis since `start` of the last request boundary (start or finish).
    last_active_ms: AtomicU64,
    start: Instant,
}

/// Cancellation-safe request scope: [`Activity::enter`] on construct,
/// [`Activity::leave`] on drop — including when the handler future is
/// cancelled rather than run to completion.
#[must_use = "the guard leaves on drop; not binding it marks the request finished immediately"]
pub(crate) struct RequestGuard {
    activity: Arc<Activity>,
}

impl RequestGuard {
    pub(crate) fn new(activity: Arc<Activity>) -> Self {
        activity.enter();
        Self { activity }
    }
}

impl Drop for RequestGuard {
    fn drop(&mut self) {
        self.activity.leave();
    }
}

impl Activity {
    fn new() -> Self {
        Self {
            in_flight: AtomicU64::new(0),
            last_active_ms: AtomicU64::new(0),
            start: Instant::now(),
        }
    }

    fn now_ms(&self) -> u64 {
        self.start.elapsed().as_millis() as u64
    }

    /// Mark the start of a request: bump in-flight and touch last-active.
    pub fn enter(&self) {
        self.in_flight.fetch_add(1, Ordering::SeqCst);
        self.last_active_ms.store(self.now_ms(), Ordering::SeqCst);
    }

    /// Mark the end of a request: touch last-active, then drop in-flight.
    ///
    /// Last-activity is published before the count drops so a concurrent
    /// [`is_idle_for`] cannot observe zero in-flight requests against the
    /// timestamp from [`enter`]. A long request would otherwise look idle the
    /// moment it finished.
    pub fn leave(&self) {
        self.publish_leave(None);
    }

    /// Shared leave transition. `interleaved` runs after last-activity is
    /// stored and before in-flight drops, so tests can observe that window.
    fn publish_leave(&self, interleaved: Option<&dyn Fn(&Self)>) {
        self.last_active_ms.store(self.now_ms(), Ordering::SeqCst);
        if let Some(observe) = interleaved {
            observe(self);
        }
        self.in_flight.fetch_sub(1, Ordering::SeqCst);
    }

    /// Last-activity stamp, in ms since the tracker started.
    #[cfg(test)]
    pub(crate) fn last_active_ms(&self) -> u64 {
        self.last_active_ms.load(Ordering::SeqCst)
    }

    /// Requests currently in flight.
    #[cfg(test)]
    pub(crate) fn in_flight(&self) -> u64 {
        self.in_flight.load(Ordering::SeqCst)
    }

    /// Whether the daemon has been idle (no in-flight, no recent activity) for
    /// at least `timeout`.
    pub fn is_idle_for(&self, timeout: Duration) -> bool {
        if self.in_flight.load(Ordering::SeqCst) > 0 {
            return false;
        }
        let idle_ms = self
            .now_ms()
            .saturating_sub(self.last_active_ms.load(Ordering::SeqCst));
        idle_ms >= timeout.as_millis() as u64
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn abandoned_threshold_defaults_to_24_hours() {
        assert_eq!(
            abandoned_after_from(None),
            (Duration::from_secs(24 * 3600), None)
        );
    }

    #[test]
    fn abandoned_threshold_reads_whole_hours() {
        assert_eq!(
            abandoned_after_from(Some(std::ffi::OsStr::new("1"))),
            (Duration::from_secs(3600), None)
        );
        assert_eq!(
            abandoned_after_from(Some(std::ffi::OsStr::new("72"))),
            (Duration::from_secs(72 * 3600), None)
        );
    }

    #[test]
    fn invalid_abandoned_threshold_falls_back_with_one_warning() {
        for raw in ["0", "-3", "1.5", "soon", ""] {
            let (after, warning) = abandoned_after_from(Some(std::ffi::OsStr::new(raw)));
            assert_eq!(after, Duration::from_secs(24 * 3600), "value {raw:?}");
            assert_eq!(
                warning.as_deref(),
                Some(
                    format!("[kindling] invalid KINDLING_ABANDONED_CAPSULE_HOURS={raw}, using 24")
                        .as_str()
                ),
            );
        }
    }

    #[test]
    fn idle_after_timeout_when_no_activity() {
        let a = Activity::new();
        // Brand new: last_active = 0, but elapsed grows. With a zero timeout we
        // are immediately "idle".
        assert!(a.is_idle_for(Duration::from_millis(0)));
    }

    #[test]
    fn not_idle_while_in_flight() {
        let a = Activity::new();
        a.enter();
        assert!(!a.is_idle_for(Duration::from_millis(0)));
        a.leave();
        assert!(a.is_idle_for(Duration::from_millis(0)));
    }

    #[test]
    fn leave_does_not_report_idle_between_touch_and_decrement() {
        let a = Activity::new();
        a.enter();
        // Age the enter() timestamp past the idle threshold so a decrement
        // that ran first would look idle against a stale clock.
        std::thread::sleep(Duration::from_millis(40));
        a.publish_leave(Some(&|a| {
            assert!(
                !a.is_idle_for(Duration::from_millis(20)),
                "last-activity must be published before in-flight drops"
            );
        }));
        assert!(
            !a.is_idle_for(Duration::from_millis(20)),
            "a just-finished request must not look idle"
        );
        assert!(a.is_idle_for(Duration::from_millis(0)));
    }

    #[test]
    fn decrementing_before_touch_can_look_idle_against_a_stale_timestamp() {
        let a = Activity::new();
        a.enter();
        std::thread::sleep(Duration::from_millis(40));
        // The unsafe order: drop in-flight first, leaving last-activity at
        // enter(). This is the window `publish_leave` must not expose.
        a.in_flight.fetch_sub(1, Ordering::SeqCst);
        assert!(
            a.is_idle_for(Duration::from_millis(20)),
            "stale last-activity plus zero in-flight is the leave() race"
        );
    }

    #[tokio::test]
    async fn cancelled_request_guard_releases_activity() {
        let activity = Arc::new(Activity::new());
        let entered = Arc::new(tokio::sync::Notify::new());
        let guard_activity = Arc::clone(&activity);
        let entered_signal = Arc::clone(&entered);
        let handle = tokio::spawn(async move {
            let _request = RequestGuard::new(guard_activity);
            entered_signal.notify_one();
            std::future::pending::<()>().await
        });
        entered.notified().await;
        assert!(
            !activity.is_idle_for(Duration::from_millis(0)),
            "an in-flight request must keep the tracker busy"
        );
        handle.abort();
        let _ = handle.await;
        assert!(
            activity.is_idle_for(Duration::from_millis(0)),
            "cancelling the request future must still call leave"
        );
    }

    #[test]
    fn request_guard_leave_on_drop() {
        let activity = Arc::new(Activity::new());
        {
            let _request = RequestGuard::new(Arc::clone(&activity));
            assert!(!activity.is_idle_for(Duration::from_millis(0)));
        }
        assert!(activity.is_idle_for(Duration::from_millis(0)));
    }
}
