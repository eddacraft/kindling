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
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError, TryLockError};
use std::time::{Duration, Instant};

use kindling_service::{
    GenericEventPreparer, GenericEventServiceSettings, KeyedAppend, KeyedError, KindlingService,
    ServiceError, DEFAULT_KEYED_BUSY_TIMEOUT, DEFAULT_LOW_DISK_FLOOR_BYTES,
};
use kindling_store::{project_db_path, project_id, SqliteKindlingStore, StoreError, StoreOptions};
use kindling_types::GenericEvent;

use tokio::sync::{Mutex as AsyncMutex, Notify, Semaphore};

use crate::error::ApiError;
use crate::generic_events::KeyedMetrics;
use crate::options::GenericEventServerSettings;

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

/// Per-project handles: the single writer and the read-only pool.
struct Project {
    /// The only read-write connection. `rusqlite::Connection` is
    /// `Send + !Sync`, so it lives behind a mutex, which also serialises writes.
    writer: Arc<Mutex<KindlingService>>,
    /// FIFO admission keeps waiters off the blocking pool. Kept separate
    /// from the service mutex to preserve the existing service_for API.
    admission: Arc<AsyncMutex<()>>,
    /// At most one keyed request may queue for the writer or use it.
    keyed_permit: Arc<Semaphore>,
    /// Only append preparation waits on this queue; it never holds the writer.
    keyed_preparation: Arc<AsyncMutex<()>>,
    preparer: GenericEventPreparer,
    readers: ReaderPool,
    /// The background recovery pass started when the project was opened, so
    /// tests can wait for it. `None` once taken, or when it ran on a plain
    /// thread because no tokio runtime was available.
    #[cfg_attr(not(test), allow(dead_code))]
    first_pass: Mutex<Option<tokio::task::JoinHandle<()>>>,
    /// Set when the first recovery pass has been scheduled, so HTTP open and
    /// `service_for` do not start it twice.
    first_pass_started: AtomicBool,
}

impl Project {
    fn lock_writer(&self) -> MutexGuard<'_, KindlingService> {
        self.writer.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// One open `Project` per project id. The registry mutex guards the map only;
/// a separate lock serializes lazy opens off the async runtime.
type Registry = Arc<Mutex<HashMap<String, Arc<Project>>>>;

#[cfg(test)]
type ReadHook = Arc<dyn Fn() + Send + Sync>;

#[cfg(test)]
type RecoveryHook = Arc<dyn Fn() + Send + Sync>;

#[cfg(test)]
pub(crate) type WriterHook = Arc<dyn Fn() + Send + Sync>;

#[cfg(test)]
type ReadersUnavailableHook = Arc<dyn Fn() + Send + Sync>;

/// Shared, cloneable application state handed to every handler.
#[derive(Clone)]
pub struct AppState {
    kindling_home: PathBuf,
    services: Registry,
    project_open: Arc<Mutex<()>>,
    request_open: Arc<AsyncMutex<()>>,
    pub(crate) keyed_metrics: Arc<KeyedMetrics>,
    /// Keyed limits applied to every writable project open.
    generic_events: GenericEventServerSettings,
    activity: Arc<Activity>,
    /// The id this daemon puts in every response's instance header
    /// (KINTEG-016); `None` if the OS RNG could not mint one.
    instance_id: Option<Arc<str>>,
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
    /// Test hook run on the blocking pool by an ordinary write or a keyed
    /// task once it holds writer admission, before its database work starts.
    #[cfg(test)]
    writer_hook: Option<WriterHook>,
    /// Test hook that makes every reader acquire fail after running it, as
    /// if no read-only connection could be opened. Applies to projects
    /// opened after it is set.
    #[cfg(test)]
    readers_unavailable: Option<ReadersUnavailableHook>,
}

#[derive(Debug)]
pub(crate) enum KeyedTaskError {
    OpenProject,
    OpenBusy,
    PrepareFailed,
    WorkerFailed,
}

#[derive(Debug)]
enum ProjectOpenError {
    Busy,
    Store(StoreError),
    Task(ApiError),
}

impl From<ProjectOpenError> for ApiError {
    fn from(error: ProjectOpenError) -> Self {
        match error {
            ProjectOpenError::Busy => Self::Internal("opening project db: store busy".into()),
            ProjectOpenError::Store(err) => Self::Internal(format!("opening project db: {err}")),
            ProjectOpenError::Task(err) => err,
        }
    }
}

impl From<ProjectOpenError> for KeyedTaskError {
    fn from(error: ProjectOpenError) -> Self {
        match error {
            ProjectOpenError::Busy => Self::OpenBusy,
            ProjectOpenError::Store(err) if err.is_busy() => Self::OpenBusy,
            ProjectOpenError::Store(_) | ProjectOpenError::Task(_) => Self::OpenProject,
        }
    }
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
            project_open: Arc::new(Mutex::new(())),
            request_open: Arc::new(AsyncMutex::new(())),
            keyed_metrics: Arc::new(KeyedMetrics::default()),
            generic_events: GenericEventServerSettings::default(),
            activity: Arc::new(Activity::new()),
            instance_id: crate::mint_instance_id().map(Arc::from),
            abandoned_after,
            recovery_cancelled: Arc::new(AtomicBool::new(false)),
            #[cfg(test)]
            read_hook: None,
            #[cfg(test)]
            recovery_hook: None,
            #[cfg(test)]
            writer_hook: None,
            #[cfg(test)]
            readers_unavailable: None,
        }
    }

    /// Apply keyed generic-event limits to every project this state opens for
    /// writing. Set it before the first request: a project that is already
    /// open keeps the limits it was opened with.
    pub fn with_generic_event_settings(mut self, settings: GenericEventServerSettings) -> Self {
        self.generic_events = settings;
        self
    }

    /// Name this state's daemon (KINTEG-016), or leave it unnamed with
    /// `None`. Serve sets a fresh id once it holds the PID lock.
    /// [`AppState::new`] mints a default, so a router built without serve
    /// still labels its responses.
    pub(crate) fn set_instance_id(mut self, instance_id: Option<Arc<str>>) -> Self {
        self.instance_id = instance_id;
        self
    }

    /// [`set_instance_id`](Self::set_instance_id) with a fixed id, for tests.
    #[cfg(test)]
    pub(crate) fn with_instance_id(self, instance_id: &str) -> Self {
        self.set_instance_id(Some(Arc::from(instance_id)))
    }

    /// The id the daemon puts in every response's instance header, if any.
    pub(crate) fn instance_id(&self) -> Option<&str> {
        self.instance_id.as_deref()
    }

    /// The quota the daemon advertises and enforces.
    pub(crate) fn generic_event_quota(&self) -> Option<u64> {
        self.generic_events.project_quota_bytes
    }

    fn service_settings(&self) -> GenericEventServiceSettings {
        GenericEventServiceSettings {
            project_quota_bytes: self.generic_events.project_quota_bytes,
            low_disk_floor_bytes: self
                .generic_events
                .low_disk_floor_bytes
                .unwrap_or(DEFAULT_LOW_DISK_FLOOR_BYTES),
            keyed_busy_timeout: DEFAULT_KEYED_BUSY_TIMEOUT,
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

    /// Install a hook that every ordinary write and keyed task runs on the
    /// blocking pool once it holds writer admission, before its database work.
    #[cfg(test)]
    pub(crate) fn with_writer_hook(mut self, hook: WriterHook) -> Self {
        self.writer_hook = Some(hook);
        self
    }

    /// Install a hook that recovery passes run before each capsule.
    #[cfg(test)]
    pub(crate) fn with_recovery_hook(mut self, hook: RecoveryHook) -> Self {
        self.recovery_hook = Some(hook);
        self
    }

    /// Make every reader acquire on projects opened from now on run `hook`
    /// and then fail, as if no read-only connection could be opened.
    #[cfg(test)]
    pub(crate) fn with_readers_unavailable(mut self, hook: ReadersUnavailableHook) -> Self {
        self.readers_unavailable = Some(hook);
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
    ///
    /// It also starts the project's first abandoned-capsule recovery pass if
    /// nothing has started it yet, and returns without waiting for it:
    ///
    /// - Inside a tokio runtime the pass is spawned as an async task on that
    ///   runtime (`tokio::runtime::Handle::spawn`); only its database steps
    ///   go to the blocking pool. On a current-thread runtime the pass cannot
    ///   start until the runtime's thread yields, so a caller on that thread
    ///   that blocks synchronously first (for example while holding the
    ///   returned lock) delays it.
    /// - Outside a runtime it runs on its own `kindling-recovery` thread,
    ///   which drives the pass on a private current-thread runtime.
    pub fn service_for(&self, project_root: &str) -> Result<Arc<Mutex<KindlingService>>, ApiError> {
        let project = self.open_project(project_root, None)?;
        self.kick_first_pass(&project);
        Ok(Arc::clone(&project.writer))
    }

    fn opened_project(&self, key: &str) -> Option<Arc<Project>> {
        self.services
            .lock()
            .expect("registry mutex poisoned")
            .get(key)
            .cloned()
    }

    async fn project_for_request(
        &self,
        project_root: String,
        deadline: Option<Instant>,
    ) -> Result<Arc<Project>, ProjectOpenError> {
        let key = project_id(&project_root);
        if let Some(project) = self.opened_project(&key) {
            return Ok(project);
        }

        // Wait off the blocking pool for either kind of HTTP cold open. A
        // keyed request also charges time queued here to its own open budget.
        let admission = Arc::clone(&self.request_open).lock_owned();
        let admission = match deadline {
            Some(deadline) => tokio::time::timeout_at(deadline.into(), admission)
                .await
                .map_err(|_| ProjectOpenError::Busy)?,
            None => admission.await,
        };
        if let Some(project) = self.opened_project(&key) {
            return Ok(project);
        }
        let state = self.clone();
        run_blocking(self, move || {
            let _admission = admission;
            let remaining =
                deadline.map(|deadline| deadline.saturating_duration_since(Instant::now()));
            if remaining.is_some_and(|remaining| remaining.is_zero()) {
                return Ok(Err(ProjectOpenError::Busy));
            }
            Ok(state.open_project(&project_root, remaining))
        })
        .await
        .map_err(ProjectOpenError::Task)?
    }

    /// Open and migrate the writer before any read-only connection opens.
    fn open_project(
        &self,
        project_root: &str,
        busy: Option<Duration>,
    ) -> Result<Arc<Project>, ProjectOpenError> {
        let key = project_id(project_root);
        if let Some(project) = self.opened_project(&key) {
            return Ok(project);
        }

        // service_for may be called synchronously outside HTTP admission.
        // A keyed request does not wait behind that ordinary SQLite open.
        let opening = if busy.is_some() {
            match self.project_open.try_lock() {
                Ok(guard) => guard,
                Err(TryLockError::Poisoned(error)) => error.into_inner(),
                Err(TryLockError::WouldBlock) => return Err(ProjectOpenError::Busy),
            }
        } else {
            self.project_open
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
        };
        if let Some(project) = self.opened_project(&key) {
            return Ok(project);
        }
        let db_path = project_db_path(&self.kindling_home, project_root);
        let store = match busy {
            Some(busy) => SqliteKindlingStore::open_with_busy_timeout(
                &db_path,
                &StoreOptions::default(),
                busy,
            ),
            None => SqliteKindlingStore::open(&db_path),
        }
        .map_err(ProjectOpenError::Store)?;
        let mut writer = KindlingService::new(store);
        writer.set_generic_event_settings(self.service_settings());
        let preparer = writer.generic_event_preparer();
        #[cfg_attr(not(test), allow(unused_mut))]
        let mut readers = ReaderPool::new(db_path, MAX_READERS_PER_PROJECT);
        #[cfg(test)]
        {
            readers.unavailable = self.readers_unavailable.clone();
        }
        let project = Arc::new(Project {
            writer: Arc::new(Mutex::new(writer)),
            admission: Arc::new(AsyncMutex::new(())),
            keyed_permit: Arc::new(Semaphore::new(1)),
            keyed_preparation: Arc::new(AsyncMutex::new(())),
            preparer,
            readers,
            first_pass: Mutex::new(None),
            first_pass_started: AtomicBool::new(false),
        });
        self.services
            .lock()
            .expect("registry mutex poisoned")
            .insert(key, Arc::clone(&project));
        drop(opening);

        // Recovery is started by [`Self::kick_first_pass`] after the opening
        // HTTP request holds writer admission (or immediately from
        // [`Self::service_for`]), so a capture that opens the project is not
        // queued behind capsule closes.
        Ok(project)
    }

    /// Start the first recovery pass once. HTTP writes kick this after they
    /// hold writer admission so the opening request is not queued behind a
    /// capsule close; reads and `service_for` kick it as soon as the project
    /// is open. Like the hourly pass it holds no request guard: it is not
    /// client activity, so it neither delays nor prevents idle shutdown.
    fn kick_first_pass(&self, project: &Arc<Project>) {
        if project.first_pass_started.swap(true, Ordering::Relaxed) {
            return;
        }
        self.spawn_first_pass(project);
    }

    /// Start the first recovery pass for a newly opened project as a tokio
    /// task. Without a tokio runtime (a caller outside the daemon) it runs on
    /// a plain thread that drives the pass on its own small runtime instead.
    fn spawn_first_pass(&self, project: &Arc<Project>) {
        let state = self.clone();
        let target = Arc::clone(project);
        let pass = async move { state.recover_abandoned(&target).await };
        match tokio::runtime::Handle::try_current() {
            Ok(runtime) => {
                let handle = runtime.spawn(pass);
                *project
                    .first_pass
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(handle);
            }
            Err(_) => {
                let started = std::thread::Builder::new()
                    .name("kindling-recovery".to_string())
                    .spawn(
                        move || match tokio::runtime::Builder::new_current_thread().build() {
                            Ok(runtime) => runtime.block_on(pass),
                            Err(err) => eprintln!(
                                "[kindling] could not start abandoned-capsule recovery: {err}"
                            ),
                        },
                    );
                if let Err(err) = started {
                    eprintln!("[kindling] could not start abandoned-capsule recovery: {err}");
                }
            }
        }
    }

    /// One recovery pass over every project opened so far. Deliberately not
    /// wrapped in a request guard: a background pass is not client activity,
    /// so it neither delays nor prevents idle shutdown. The pass runs as its
    /// own task so a panic in it is logged instead of ending the caller.
    pub(crate) async fn recover_all_projects(&self) {
        let projects: Vec<Arc<Project>> = {
            let map = self.services.lock().expect("registry mutex poisoned");
            map.values().cloned().collect()
        };
        if projects.is_empty() {
            return;
        }
        let state = self.clone();
        let pass = tokio::spawn(async move {
            for project in &projects {
                if state.recovery_cancelled() {
                    return;
                }
                state.recover_abandoned(project).await;
            }
        });
        if let Err(err) = pass.await {
            eprintln!("[kindling] abandoned-capsule recovery task failed: {err}");
        }
    }

    /// Close this project's abandoned hook `session` capsules: at most
    /// [`RECOVERY_PASS_LIMIT`], oldest first. Candidates are listed on a
    /// pooled reader; the writer lock is then taken once per capsule, never
    /// across the pass. Writer admission is awaited on the async runtime
    /// before each capsule's blocking job is scheduled, so a pass queued
    /// behind a foreground write holds no blocking-pool thread (GH-518), and
    /// waiting captures are admitted in FIFO order. The pass stops before
    /// the next capsule once recovery is cancelled. Errors are logged, never
    /// raised.
    async fn recover_abandoned(&self, project: &Arc<Project>) {
        if self.recovery_cancelled() {
            return;
        }
        let now = wall_clock_ms();
        let idle_ms = i64::try_from(self.abandoned_after.as_millis()).unwrap_or(i64::MAX);
        // A reader's snapshot may be stale by the time a capsule is closed;
        // that is safe because each close re-checks the capsule in its own
        // write transaction.
        let target = Arc::clone(project);
        let listed = recovery_blocking(move || match target.readers.acquire() {
            Ok(reader) => {
                Some(reader.abandoned_session_capsules_at(now, idle_ms, RECOVERY_PASS_LIMIT))
            }
            Err(_) => None,
        })
        .await;
        let candidates = match listed {
            None => return,
            Some(Some(candidates)) => candidates,
            // No read-only connection: list on the writer, after admission.
            Some(None) => {
                let admission = Arc::clone(&project.admission).lock_owned().await;
                let target = Arc::clone(project);
                let listed = recovery_blocking(move || {
                    let _admission = admission;
                    target.lock_writer().abandoned_session_capsules_at(
                        now,
                        idle_ms,
                        RECOVERY_PASS_LIMIT,
                    )
                })
                .await;
                match listed {
                    Some(candidates) => candidates,
                    None => return,
                }
            }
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
            if let Some(hook) = self.recovery_hook.clone() {
                // Test hooks may block, so they run on the blocking pool.
                recovery_blocking(move || hook()).await;
            }
            if self.recovery_cancelled() {
                return;
            }
            let admission = Arc::clone(&project.admission).lock_owned().await;
            if self.recovery_cancelled() {
                return;
            }
            let target = Arc::clone(project);
            let closed = recovery_blocking(move || {
                let _admission = admission;
                if let Err(err) =
                    target
                        .lock_writer()
                        .recover_abandoned_capsule_at(&capsule_id, now, idle_ms)
                {
                    eprintln!("[kindling] could not close abandoned capsule {capsule_id}: {err}");
                }
            })
            .await;
            if closed.is_none() {
                return;
            }
        }
    }

    /// Run `op` on the project's writer, serialised with every other write,
    /// on the blocking pool.
    pub(crate) async fn write<T, F>(&self, project_root: String, op: F) -> Result<T, ApiError>
    where
        T: Send + 'static,
        F: FnOnce(&KindlingService) -> Result<T, ServiceError> + Send + 'static,
    {
        crate::mark_request_decoded();
        let project = self.project_for_request(project_root, None).await?;
        let admission = Arc::clone(&project.admission).lock_owned().await;
        self.kick_first_pass(&project);
        #[cfg(test)]
        let hook = self.writer_hook.clone();
        run_blocking(self, move || {
            let _admission = admission;
            #[cfg(test)]
            if let Some(hook) = &hook {
                hook();
            }
            Ok(op(&project.lock_writer())?)
        })
        .await
    }

    /// A request that starts cold charges the open and write against the
    /// same deadline. Warm requests use the service's configured budget.
    async fn keyed_project_for_request(
        &self,
        project_root: String,
    ) -> Result<(Arc<Project>, Option<Instant>), KeyedTaskError> {
        if let Some(project) = self.opened_project(&project_id(&project_root)) {
            return Ok((project, None));
        }
        let deadline = Instant::now() + DEFAULT_KEYED_BUSY_TIMEOUT;
        let project = self
            .project_for_request(project_root, Some(deadline))
            .await?;
        Ok((project, Some(deadline)))
    }

    /// Prepare an append off the async runtime and outside writer admission.
    /// A separate preparation queue bounds concurrent probes without putting
    /// keyed work ahead of ordinary writer requests.
    pub(crate) async fn keyed_append(
        &self,
        project_root: String,
        event: GenericEvent,
    ) -> Result<Result<KeyedAppend, KeyedError>, KeyedTaskError> {
        crate::mark_request_decoded();
        let id = project_id(&project_root);
        let (project, deadline) = self.keyed_project_for_request(project_root).await?;
        let preparation = Arc::clone(&project.keyed_preparation).lock_owned().await;
        let preparer = project.preparer.clone();
        let metrics = self.keyed_metrics.clone();
        let in_flight = RequestGuard::new(Arc::clone(&self.activity));
        let prepared = tokio::task::spawn_blocking(move || {
            let _in_flight = in_flight;
            let _preparation = preparation;
            let result = preparer.prepare(&id, event);
            if let Err(err) = &result {
                metrics.record_error(err);
            }
            result
        })
        .await
        .map_err(|_| KeyedTaskError::PrepareFailed)?;
        let prepared = match prepared {
            Ok(prepared) => prepared,
            Err(err) => return Ok(Err(err)),
        };

        let metrics = self.keyed_metrics.clone();
        self.run_keyed(project, move |service| {
            let start = Instant::now();
            let busy_limit =
                deadline.map(|deadline| deadline.saturating_duration_since(Instant::now()));
            let outcome = service.append_prepared_generic_event_with_busy_timeout(
                prepared,
                wall_clock_ms(),
                busy_limit,
            );
            metrics.record_suspect(service.generic_events_suspect());
            metrics.record_append(&outcome, start.elapsed());
            outcome
        })
        .await
    }

    /// Run one keyed operation with the writer admission and keyed permit
    /// held until the blocking task finishes, even after client cancellation.
    pub(crate) async fn keyed<T, F>(
        &self,
        project_root: String,
        op: F,
    ) -> Result<Result<T, KeyedError>, KeyedTaskError>
    where
        T: Send + 'static,
        F: FnOnce(&mut KindlingService, Option<Duration>) -> Result<T, KeyedError> + Send + 'static,
    {
        crate::mark_request_decoded();
        let (project, deadline) = self.keyed_project_for_request(project_root).await?;
        self.run_keyed(project, move |service| {
            let busy_limit =
                deadline.map(|deadline| deadline.saturating_duration_since(Instant::now()));
            op(service, busy_limit)
        })
        .await
    }

    async fn run_keyed<T, F>(
        &self,
        project: Arc<Project>,
        op: F,
    ) -> Result<Result<T, KeyedError>, KeyedTaskError>
    where
        T: Send + 'static,
        F: FnOnce(&mut KindlingService) -> Result<T, KeyedError> + Send + 'static,
    {
        let permit = Arc::clone(&project.keyed_permit)
            .acquire_owned()
            .await
            .expect("project keyed semaphore is never closed");
        let admission = Arc::clone(&project.admission).lock_owned().await;
        self.kick_first_pass(&project);
        let in_flight = RequestGuard::new(Arc::clone(&self.activity));
        #[cfg(test)]
        let hook = self.writer_hook.clone();
        tokio::task::spawn_blocking(move || {
            let _in_flight = in_flight;
            let _permit = permit;
            let _admission = admission;
            #[cfg(test)]
            if let Some(hook) = &hook {
                hook();
            }
            op(&mut project.lock_writer())
        })
        .await
        .map_err(|_| KeyedTaskError::WorkerFailed)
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
        crate::mark_request_decoded();
        let project = self.project_for_request(project_root, None).await?;
        self.kick_first_pass(&project);
        let state = self.clone();
        run_blocking(self, move || {
            let result = match project.readers.acquire() {
                Ok(reader) => state.read_in_snapshot(&reader, op),
                Err(_) => {
                    let writer = project.lock_writer();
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
pub(crate) fn wall_clock_ms() -> i64 {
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

/// Run one step of a recovery pass on the blocking pool. Unlike
/// [`run_blocking`] it holds no request guard: recovery is not client
/// activity. Returns `None` if the runtime is shutting down and the step did
/// not run, in which case the pass stops. A panic in the step is re-raised on
/// the pass's task, as it was when the whole pass ran on one blocking thread.
async fn recovery_blocking<T, F>(work: F) -> Option<T>
where
    T: Send + 'static,
    F: FnOnce() -> T + Send + 'static,
{
    match tokio::task::spawn_blocking(work).await {
        Ok(value) => Some(value),
        Err(err) if err.is_panic() => std::panic::resume_unwind(err.into_panic()),
        Err(_) => None,
    }
}

/// A bounded pool of read-only [`KindlingService`]s over one database file.
/// Connections are opened lazily and kept for reuse.
struct ReaderPool {
    db_path: PathBuf,
    max: usize,
    state: Mutex<PoolState>,
    available: Condvar,
    /// Test hook: when set, every acquire runs it and then fails.
    #[cfg(test)]
    unavailable: Option<ReadersUnavailableHook>,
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
            #[cfg(test)]
            unavailable: None,
        }
    }

    /// Take an idle reader, open a new one under the cap, or wait for one to
    /// be returned. Blocks; call only from the blocking pool.
    fn acquire(&self) -> Result<ReaderLease<'_>, ServiceError> {
        #[cfg(test)]
        if let Some(hook) = &self.unavailable {
            hook();
            return Err(
                StoreError::Io(std::io::Error::other("test: no read-only connection")).into(),
            );
        }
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
    /// In-flight requests and keyed tasks in the low bits, plus [`CLOSED`] once
    /// serve stops admitting requests. One word, so admission and closing
    /// cannot interleave with the drain check.
    in_flight: AtomicU64,
    /// Broadcasts when [`Self::close`] stops new request admission so
    /// still-decoding requests do not outlive the connection-drain bound.
    closed: tokio::sync::watch::Sender<bool>,
    /// Woken whenever the in-flight count drops to zero.
    drained: Notify,
    /// Run once, when closed admission meets zero in-flight work. Serve parks
    /// its ownership here so a cancelled serve future still releases the lock
    /// only after admitted work drains (GH-520).
    on_drained: DrainRelease,
    /// Millis since `start` of the last request boundary (start or finish).
    last_active_ms: AtomicU64,
    start: Instant,
}

/// The one-shot release parked by [`Activity::release_when_drained`].
#[derive(Default)]
struct DrainRelease(Mutex<Option<Box<dyn FnOnce() + Send>>>);

impl DrainRelease {
    fn set(&self, release: Box<dyn FnOnce() + Send>) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = Some(release);
    }

    /// Take the release out of the slot and run it, outside the lock.
    fn run(&self) {
        let release = self.0.lock().unwrap_or_else(PoisonError::into_inner).take();
        if let Some(release) = release {
            release();
        }
    }
}

impl std::fmt::Debug for DrainRelease {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let parked = self.0.lock().map(|slot| slot.is_some()).unwrap_or_default();
        f.debug_struct("DrainRelease")
            .field("parked", &parked)
            .finish()
    }
}

/// Cancellation-safe request scope: [`Activity::enter`] on construct,
/// [`Activity::leave`] on drop — including when the handler future is
/// cancelled rather than run to completion.
#[must_use = "the guard leaves on drop; not binding it marks the request finished immediately"]
pub(crate) struct RequestGuard {
    activity: Arc<Activity>,
}

impl RequestGuard {
    /// Track work started on behalf of a request that is already admitted.
    pub(crate) fn new(activity: Arc<Activity>) -> Self {
        activity.enter();
        Self { activity }
    }

    /// Admit a new request, or return `None` once serve has closed admission.
    pub(crate) fn admit(activity: Arc<Activity>) -> Option<Self> {
        activity.try_enter().then(|| Self { activity })
    }
}

/// Set in [`Activity::in_flight`] once serve stops admitting requests.
const CLOSED: u64 = 1 << 63;

impl Drop for RequestGuard {
    fn drop(&mut self) {
        self.activity.leave();
    }
}

impl Activity {
    fn new() -> Self {
        Self {
            in_flight: AtomicU64::new(0),
            closed: tokio::sync::watch::channel(false).0,
            drained: Notify::new(),
            on_drained: DrainRelease::default(),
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

    /// [`enter`](Self::enter), unless admission is closed.
    fn try_enter(&self) -> bool {
        // A compare-exchange loop: `fetch_update` is deprecated on the pinned
        // toolchain and its replacement is newer than the MSRV.
        let mut current = self.in_flight.load(Ordering::SeqCst);
        loop {
            if current & CLOSED != 0 {
                return false;
            }
            match self.in_flight.compare_exchange_weak(
                current,
                current + 1,
                Ordering::SeqCst,
                Ordering::SeqCst,
            ) {
                Ok(_) => break,
                Err(actual) => current = actual,
            }
        }
        self.last_active_ms.store(self.now_ms(), Ordering::SeqCst);
        true
    }

    /// Stop admitting requests. Work already admitted keeps running and can
    /// still start keyed tasks; [`drained`](Self::drained) waits for it.
    pub(crate) fn close(&self) {
        self.in_flight.fetch_or(CLOSED, Ordering::SeqCst);
        self.closed.send_replace(true);
    }

    /// Receiver notified once [`Self::close`] has closed request admission.
    pub(crate) fn closed(&self) -> tokio::sync::watch::Receiver<bool> {
        self.closed.subscribe()
    }

    fn count(&self) -> u64 {
        self.in_flight.load(Ordering::SeqCst) & !CLOSED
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
        let before = self.in_flight.fetch_sub(1, Ordering::SeqCst);
        if before & !CLOSED == 1 {
            self.drained.notify_waiters();
            if before & CLOSED != 0 {
                self.on_drained.run();
            }
        }
    }

    /// Run `release` once admission is closed and no admitted work is left:
    /// now, if nothing is in flight, or else when the last in-flight request
    /// or keyed task leaves, on whichever thread drops it.
    ///
    /// This is synchronous on purpose. It does not depend on a task or a
    /// runtime outliving the serve future that hands its ownership over, so a
    /// cancelled serve keeps the lock exactly as long as its admitted work.
    /// Closes admission first. A second call replaces a release that has not
    /// run yet.
    pub(crate) fn release_when_drained(&self, release: Box<dyn FnOnce() + Send>) {
        self.close();
        // Already drained (serve's normal path): release on this thread before
        // returning, so serve returning still means ownership is released.
        // Once admission is closed at zero, nothing can raise the count again:
        // only already-admitted work starts more.
        if self.count() == 0 {
            release();
            return;
        }
        self.on_drained.set(release);
        // A leave that hit zero before the release was parked found nothing to
        // run; run it here. The slot hands it out once, so a leave racing this
        // check cannot run it twice.
        if self.count() == 0 {
            self.on_drained.run();
        }
    }

    /// Resolve once no request or keyed task is in flight.
    pub(crate) async fn drained(&self) {
        loop {
            let notified = self.drained.notified();
            tokio::pin!(notified);
            // Register before checking, so a leave between the check and the
            // await still wakes this waiter.
            notified.as_mut().enable();
            if self.count() == 0 {
                return;
            }
            notified.await;
        }
    }

    /// Last-activity stamp, in ms since the tracker started.
    #[cfg(test)]
    pub(crate) fn last_active_ms(&self) -> u64 {
        self.last_active_ms.load(Ordering::SeqCst)
    }

    /// Requests currently in flight.
    #[cfg(test)]
    pub(crate) fn in_flight(&self) -> u64 {
        self.count()
    }

    /// Whether the daemon has been idle (no in-flight, no recent activity) for
    /// at least `timeout`.
    pub fn is_idle_for(&self, timeout: Duration) -> bool {
        if self.count() > 0 {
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
    fn closing_refuses_new_requests_but_keeps_admitted_work_in_flight() {
        let a = Arc::new(Activity::new());
        let admitted = RequestGuard::admit(Arc::clone(&a)).expect("open admits");
        a.close();
        assert!(RequestGuard::admit(Arc::clone(&a)).is_none());
        // An admitted request can still start a keyed task after close.
        let task = RequestGuard::new(Arc::clone(&a));
        assert_eq!(a.in_flight(), 2);
        assert!(!a.is_idle_for(Duration::from_millis(0)));
        drop(admitted);
        drop(task);
        assert_eq!(a.in_flight(), 0);
        assert!(
            RequestGuard::admit(Arc::clone(&a)).is_none(),
            "close is final"
        );
    }

    #[tokio::test]
    async fn drained_waits_for_work_admitted_before_close() {
        let a = Arc::new(Activity::new());
        let admitted = RequestGuard::admit(Arc::clone(&a)).unwrap();
        a.close();
        let waiter = tokio::spawn({
            let a = Arc::clone(&a);
            async move { a.drained().await }
        });
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(!waiter.is_finished());
        drop(admitted);
        tokio::time::timeout(Duration::from_secs(1), waiter)
            .await
            .expect("the last leave after close wakes the drain")
            .unwrap();
    }

    fn counting_release(runs: &Arc<AtomicU64>) -> Box<dyn FnOnce() + Send> {
        let runs = Arc::clone(runs);
        Box::new(move || {
            runs.fetch_add(1, Ordering::SeqCst);
        })
    }

    #[test]
    fn a_release_parked_with_nothing_in_flight_runs_at_once_and_closes_admission() {
        let a = Arc::new(Activity::new());
        let runs = Arc::new(AtomicU64::new(0));
        a.release_when_drained(counting_release(&runs));
        assert_eq!(runs.load(Ordering::SeqCst), 1);
        assert!(RequestGuard::admit(Arc::clone(&a)).is_none());
    }

    #[test]
    fn a_parked_release_waits_for_the_last_admitted_work_and_runs_once() {
        let a = Arc::new(Activity::new());
        let runs = Arc::new(AtomicU64::new(0));
        let request = RequestGuard::admit(Arc::clone(&a)).unwrap();
        // Work an admitted request started, still running on the blocking pool.
        let task = RequestGuard::new(Arc::clone(&a));

        a.release_when_drained(counting_release(&runs));
        assert_eq!(runs.load(Ordering::SeqCst), 0, "work is still in flight");
        assert!(RequestGuard::admit(Arc::clone(&a)).is_none());

        drop(request);
        assert_eq!(runs.load(Ordering::SeqCst), 0, "a keyed task remains");
        drop(task);
        assert_eq!(runs.load(Ordering::SeqCst), 1, "the last leave releases");

        // Later work an admitted request still starts does not run it again.
        drop(RequestGuard::new(Arc::clone(&a)));
        assert_eq!(runs.load(Ordering::SeqCst), 1);
    }

    /// The last leave and the parking race from two threads; the release
    /// runs exactly once whichever side wins.
    #[test]
    fn a_release_parked_while_the_last_work_leaves_runs_exactly_once() {
        for _ in 0..200 {
            let a = Arc::new(Activity::new());
            let runs = Arc::new(AtomicU64::new(0));
            let task = RequestGuard::new(Arc::clone(&a));
            let barrier = Arc::new(std::sync::Barrier::new(2));
            let leaver = std::thread::spawn({
                let barrier = Arc::clone(&barrier);
                move || {
                    barrier.wait();
                    drop(task);
                }
            });
            barrier.wait();
            a.release_when_drained(counting_release(&runs));
            leaver.join().unwrap();
            assert_eq!(runs.load(Ordering::SeqCst), 1);
        }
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

    #[tokio::test]
    async fn keyed_writer_receives_only_the_budget_left_after_cold_admission() {
        use std::future::{poll_fn, Future};
        use std::task::Poll;

        const PROJECT: &str = "/test/keyed-cold-budget";
        let home = tempfile::tempdir().unwrap();
        let state = AppState::new(home.path().to_path_buf());
        let opening = state.request_open.lock().await;
        let mut cold = Box::pin(state.keyed(PROJECT.to_string(), |_, limit| Ok(limit)));
        poll_fn(|cx| {
            assert!(cold.as_mut().poll(cx).is_pending());
            Poll::Ready(())
        })
        .await;

        let queued = Duration::from_millis(50);
        tokio::time::sleep(queued).await;
        drop(opening);
        let remaining = cold
            .await
            .unwrap()
            .unwrap()
            .expect("cold request has a deadline");
        assert!(remaining <= DEFAULT_KEYED_BUSY_TIMEOUT - queued);
        assert_eq!(
            state
                .keyed(PROJECT.to_string(), |_, limit| Ok(limit))
                .await
                .unwrap()
                .unwrap(),
            None,
            "warm requests use the service's configured timeout",
        );
    }

    #[test]
    fn cancelled_keyed_writer_retains_its_permit_and_fair_admission() {
        use std::future::{poll_fn, Future};
        use std::pin::Pin;
        use std::sync::mpsc;
        use std::task::Poll;

        use axum::body::Body;
        use axum::http::{Request, StatusCode};
        use tokio::sync::oneshot;
        use tokio::time::timeout;
        use tower::ServiceExt;

        const PROJECT: &str = "/test/keyed-fair-admission";
        const WAIT: Duration = Duration::from_secs(3);
        const RELEASE: Duration = Duration::from_secs(5);

        async fn confirm_pending(future: &mut Pin<Box<impl Future>>) {
            poll_fn(|cx| {
                assert!(future.as_mut().poll(cx).is_pending());
                Poll::Ready(())
            })
            .await
        }

        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .max_blocking_threads(2)
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            let home = tempfile::tempdir().unwrap();
            let state = AppState::new(home.path().to_path_buf());
            state.service_for(PROJECT).unwrap();
            state.first_pass_finished(PROJECT).await;
            let app = crate::build_router(state.clone(), None);

            let (entered, active) = oneshot::channel();
            let (release_first, paused_first) = mpsc::channel();
            let shared = state.clone();
            let cancelled = tokio::spawn(async move {
                shared
                    .keyed(PROJECT.to_string(), move |writer, _busy_limit| {
                        entered.send(()).unwrap();
                        paused_first.recv_timeout(RELEASE).unwrap();
                        let event = kindling_types::GenericEvent {
                            envelope_version: 1,
                            schema_name: "example.audit".into(),
                            schema_version: 1,
                            key: "retained-after-timeout".into(),
                            scope_ids: Default::default(),
                            payload: vec![1],
                        };
                        writer.append_generic_event(&project_id(PROJECT), &event, wall_clock_ms())
                    })
                    .await
            });
            timeout(WAIT, active).await.unwrap().unwrap();
            cancelled.abort();
            assert!(cancelled.await.unwrap_err().is_cancelled());
            assert_eq!(state.activity().in_flight(), 1);

            let (second_entered, second_active) = oneshot::channel();
            let (release_second, paused_second) = mpsc::channel();
            let shared = state.clone();
            let mut second = Box::pin(async move {
                shared
                    .keyed(PROJECT.to_string(), move |_, _busy_limit| {
                        second_entered.send(()).unwrap();
                        paused_second.recv_timeout(RELEASE).unwrap();
                        Ok(())
                    })
                    .await
            });
            confirm_pending(&mut second).await;
            let shared = state.clone();
            let mut third = Box::pin(async move {
                shared
                    .keyed(PROJECT.to_string(), |_, _busy_limit| Ok(()))
                    .await
            });
            confirm_pending(&mut third).await;

            // Poll enough ordinary HTTP appends to exceed the async worker
            // count before releasing the active keyed operation. Health
            // must still respond while those writers queue.
            let mut ordinary = Vec::new();
            for i in 0..6 {
                let request = Request::post("/v1/observations")
                    .header(crate::PROJECT_HEADER, PROJECT)
                    .header("content-type", "application/json")
                    .body(Body::from(
                        serde_json::json!({
                            "kind": "message",
                            "content": format!("ordinary capture {i}"),
                            "scopeIds": {},
                        })
                        .to_string(),
                    ))
                    .unwrap();
                let mut append = Box::pin(app.clone().oneshot(request));
                confirm_pending(&mut append).await;
                ordinary.push(append);
            }
            let health = Request::get("/v1/health").body(Body::empty()).unwrap();
            assert_eq!(
                timeout(WAIT, app.clone().oneshot(health))
                    .await
                    .unwrap()
                    .unwrap()
                    .status(),
                StatusCode::OK,
            );

            let second = tokio::spawn(second);
            let third = tokio::spawn(third);
            release_first.send(()).unwrap();
            // The second keyed socket might still be open and ready before
            // the ordinary ones. It must not take their FIFO writer slots.
            for pending in ordinary {
                assert_eq!(
                    timeout(WAIT, pending)
                        .await
                        .expect("ordinary writer was starved")
                        .unwrap()
                        .status(),
                    StatusCode::CREATED,
                );
            }
            timeout(WAIT, second_active).await.unwrap().unwrap();
            release_second.send(()).unwrap();
            timeout(WAIT, second)
                .await
                .unwrap()
                .unwrap()
                .unwrap()
                .unwrap();
            timeout(WAIT, third)
                .await
                .unwrap()
                .unwrap()
                .unwrap()
                .unwrap();

            let retained = state
                .keyed(PROJECT.to_string(), |writer, _busy_limit| {
                    writer.lookup_generic_event("example.audit", "retained-after-timeout")
                })
                .await
                .unwrap()
                .unwrap();
            assert!(matches!(
                retained,
                kindling_types::GenericEventLookup::Found { .. }
            ));
        });
    }

    #[tokio::test]
    async fn keyed_worker_panic_does_not_disable_the_project_writer() {
        const PROJECT: &str = "/test/keyed-poison";
        let home = tempfile::tempdir().unwrap();
        let state = AppState::new(home.path().to_path_buf());
        let aborted = state
            .keyed::<(), _>(PROJECT.to_string(), |_, _busy_limit| {
                panic!("test-only keyed worker panic");
            })
            .await;
        assert!(matches!(aborted, Err(KeyedTaskError::WorkerFailed)));
        assert!(state.service_for(PROJECT).unwrap().is_poisoned());

        let request = axum::http::Request::post("/v1/observations")
            .header(crate::PROJECT_HEADER, PROJECT)
            .header("content-type", "application/json")
            .body(axum::body::Body::from(
                r#"{"kind":"message","content":"still working","scopeIds":{}}"#,
            ))
            .unwrap();
        use tower::ServiceExt;
        let response = crate::build_router(state, None)
            .oneshot(request)
            .await
            .unwrap();
        assert_eq!(response.status(), axum::http::StatusCode::CREATED);
    }

    /// Seed `count` abandoned hook `session` capsules (opened 30 h ago) into
    /// the project database under `home`, before the daemon state opens it.
    fn seed_abandoned_before_open(
        home: &std::path::Path,
        project_root: &str,
        count: usize,
    ) -> Vec<String> {
        let svc = KindlingService::open(&project_db_path(home, project_root)).unwrap();
        (0..count)
            .map(|i| {
                svc.open_capsule_at(
                    kindling_service::OpenCapsuleOptions {
                        kind: kindling_types::CapsuleType::Session,
                        intent: kindling_types::CLAUDE_CODE_SESSION_INTENT.to_string(),
                        scope_ids: kindling_types::ScopeIds {
                            session_id: Some(format!("s-{i}")),
                            ..Default::default()
                        },
                        id: None,
                    },
                    wall_clock_ms() - 30 * 3_600_000,
                )
                .unwrap()
                .id
            })
            .collect()
    }

    fn capsule_status(
        state: &AppState,
        project_root: &str,
        id: &str,
    ) -> kindling_types::CapsuleStatus {
        let writer = state.service_for(project_root).unwrap();
        let svc = writer.lock().unwrap();
        svc.get_capsule(id).unwrap().unwrap().status
    }

    /// GH-518: a recovery pass waiting for writer admission must not park a
    /// blocking-pool thread. With a single blocking thread, a pass queued
    /// behind a held admission would otherwise starve every foreground job
    /// that needs the blocking pool (here a read, which takes no admission).
    #[test]
    fn recovery_waiting_for_admission_does_not_hold_a_blocking_worker() {
        const PROJECT: &str = "/test/recovery-admission-off-pool";
        const WAIT: Duration = Duration::from_secs(3);

        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .max_blocking_threads(1)
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            let home = tempfile::tempdir().unwrap();
            let ids = seed_abandoned_before_open(home.path(), PROJECT, 1);
            let (reached, mut reached_rx) = tokio::sync::mpsc::unbounded_channel();
            let state =
                AppState::new(home.path().to_path_buf()).with_recovery_hook(Arc::new(move || {
                    let _ = reached.send(());
                }));

            // Open without starting recovery, take writer admission as a
            // foreground write would, then start the first pass behind it.
            let project = state.open_project(PROJECT, None).unwrap();
            let held = Arc::clone(&project.admission).lock_owned().await;
            state.kick_first_pass(&project);
            tokio::time::timeout(WAIT, reached_rx.recv())
                .await
                .expect("the pass never reached its first capsule")
                .unwrap();

            // The pass now waits for admission. A foreground blocking job must
            // still get a blocking thread.
            let read = state.read(PROJECT.to_string(), |svc| {
                Ok(svc.get_capsule("missing")?.is_none())
            });
            assert!(tokio::time::timeout(WAIT, read)
                .await
                .expect("a recovery pass waiting for admission starved the blocking pool")
                .unwrap(),);
            assert_eq!(
                capsule_status(&state, PROJECT, &ids[0]),
                kindling_types::CapsuleStatus::Open,
                "recovery must not close a capsule while a write holds admission",
            );

            drop(held);
            tokio::time::timeout(WAIT, state.first_pass_finished(PROJECT))
                .await
                .expect("the pass never finished after admission was released");
            assert_eq!(
                capsule_status(&state, PROJECT, &ids[0]),
                kindling_types::CapsuleStatus::Closed,
            );
        });
    }

    /// GH-598: with no read-only connection, a recovery pass lists its
    /// candidates on the writer once it holds writer admission. That wait
    /// must not park a blocking-pool thread either, and the listing must not
    /// keep admission for the whole pass: once a held write releases it, the
    /// pass still closes every abandoned capsule.
    #[test]
    fn recovery_without_a_reader_waits_for_admission_off_the_blocking_pool() {
        const PROJECT: &str = "/test/recovery-no-reader";
        const WAIT: Duration = Duration::from_secs(3);

        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .max_blocking_threads(1)
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            let home = tempfile::tempdir().unwrap();
            let ids = seed_abandoned_before_open(home.path(), PROJECT, 2);
            let (refused, mut refused_rx) = tokio::sync::mpsc::unbounded_channel();
            let (reached, mut reached_rx) = tokio::sync::mpsc::unbounded_channel();
            let state = AppState::new(home.path().to_path_buf())
                .with_readers_unavailable(Arc::new(move || {
                    let _ = refused.send(());
                }))
                .with_recovery_hook(Arc::new(move || {
                    let _ = reached.send(());
                }));

            // Open without starting recovery, take writer admission as a
            // foreground write would, then start the first pass behind it.
            let project = state.open_project(PROJECT, None).unwrap();
            let held = Arc::clone(&project.admission).lock_owned().await;
            state.kick_first_pass(&project);
            tokio::time::timeout(WAIT, refused_rx.recv())
                .await
                .expect("the pass never asked for a reader")
                .unwrap();
            // Let the pass move on from the refused reader to its wait for
            // admission before the foreground job queues.
            tokio::time::sleep(Duration::from_millis(100)).await;

            // The read is refused a reader too and falls back to the writer,
            // which nobody has locked. It must still get a blocking thread.
            let read = state.read(PROJECT.to_string(), |svc| {
                Ok(svc.get_capsule("missing")?.is_none())
            });
            assert!(tokio::time::timeout(WAIT, read)
                .await
                .expect("a recovery pass waiting to list on the writer starved the blocking pool")
                .unwrap());
            assert!(
                reached_rx.try_recv().is_err(),
                "recovery must not list on the writer while a write holds admission",
            );
            for id in &ids {
                assert_eq!(
                    capsule_status(&state, PROJECT, id),
                    kindling_types::CapsuleStatus::Open,
                    "recovery must not close a capsule while a write holds admission",
                );
            }

            drop(held);
            tokio::time::timeout(WAIT, state.first_pass_finished(PROJECT))
                .await
                .expect("the pass never finished after admission was released");
            let mut closes = 0;
            while reached_rx.try_recv().is_ok() {
                closes += 1;
            }
            assert_eq!(
                closes,
                ids.len(),
                "the writer listing must find every capsule"
            );
            for id in &ids {
                assert_eq!(
                    capsule_status(&state, PROJECT, id),
                    kindling_types::CapsuleStatus::Closed,
                );
            }
        });
    }

    /// A caller outside any tokio runtime still gets its first recovery pass.
    #[test]
    fn first_pass_runs_without_a_tokio_runtime() {
        const PROJECT: &str = "/test/recovery-no-runtime";
        let home = tempfile::tempdir().unwrap();
        let ids = seed_abandoned_before_open(home.path(), PROJECT, 2);
        let state = AppState::new(home.path().to_path_buf());
        assert!(tokio::runtime::Handle::try_current().is_err());
        state.service_for(PROJECT).unwrap();

        let deadline = Instant::now() + Duration::from_secs(10);
        for id in &ids {
            while capsule_status(&state, PROJECT, id) != kindling_types::CapsuleStatus::Closed {
                assert!(
                    Instant::now() < deadline,
                    "the plain-thread pass never closed {id}"
                );
                std::thread::sleep(Duration::from_millis(5));
            }
        }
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
