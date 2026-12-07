//! kindling CLI commands.
//!
//! Defines the `clap` command tree ([`Cli`]) and handlers for the 12 CLI verbs.
//! The default execution mode is **in-process** via [`kindling_service`]; the
//! global `--via-daemon` flag switches the daemon-backed verbs (log, capsule
//! open/close, search, pin, unpin, forget) to route through [`kindling_client`]
//! for safe concurrent use alongside other kindling tools.
//!
//! `export`/`import`/`status`/`stats`/`list`/`init` are always in-process
//! (they operate on the DB file directly or have no daemon endpoint). `serve` starts the UDS
//! daemon via [`kindling_server::serve`].
//!
//! This library backs the single `kindling` binary (`src/main.rs`); the hook
//! surface is folded in as [`mod@hook`]. The CLI dispatch is exposed via
//! [`cli_main`] so it stays integration-testable.

mod cli;
mod commands;
mod git;
pub mod hook;
mod output;

pub use cli::{
    BrowseArgs, CapsuleCloseArgs, CapsuleCommand, CapsuleOpenArgs, Cli, Command, CommonOpts,
    DemoArgs, ExportArgs, ForgetArgs, ImportArgs, InitArgs, ListArgs, LogArgs, PinArgs, SearchArgs,
    ServeArgs, SpoolCommand, SpoolStatusArgs, StatsArgs, StatusArgs, TuiArgs, UnpinArgs, WrapArgs,
};

use std::path::PathBuf;

use kindling_service::KindlingService;

/// CLI-level errors. Most variants wrap a lower-layer error; the CLI surface
/// converts these to a printed message + non-zero exit code.
#[derive(Debug, thiserror::Error)]
pub enum CliError {
    #[error(transparent)]
    Service(#[from] kindling_service::ServiceError),

    #[error(transparent)]
    Store(#[from] kindling_store::StoreError),

    #[error(transparent)]
    Client(#[from] kindling_client::ClientError),

    #[error(transparent)]
    Spool(#[from] kindling_client::SpoolError),

    #[error(transparent)]
    Server(#[from] kindling_server::ServerError),

    #[error(transparent)]
    Io(#[from] std::io::Error),

    #[error(transparent)]
    Json(#[from] serde_json::Error),

    /// A raw SQLite failure (the `list` verb's raw-row reads use rusqlite
    /// directly to reproduce the TS CLI's raw-column JSON shape).
    #[error("sqlite error: {0}")]
    Sqlite(#[from] rusqlite::Error),

    /// A bad argument value (e.g. unknown observation kind / entity / pin type),
    /// matching the messages the TS commands throw.
    #[error("{0}")]
    Invalid(String),
}

/// A CLI result. The `Ok` payload is the process exit code (0 = success).
pub type CliResult = Result<(), CliError>;

/// Resolve the database path for an in-process command.
///
/// Resolution order (documented in the PORT-012 brief):
/// 1. an explicit `--db <path>`;
/// 2. the `KINDLING_DB_PATH` environment override;
/// 3. the per-project default `project_db_path(default_kindling_home(), root)`
///    via [`kindling_store::resolve_db_path`], where `root` is
///    [`current_project_root`] — the same root the hooks route by.
///
/// This intentionally prefers the per-project store layout over the TS
/// single-DB default (`~/.kindling/kindling.db`): the Rust daemon model is
/// per-project, and matching `resolve_db_path` keeps the CLI and daemon pointed
/// at the same database for a given project root.
pub fn resolve_db_path(explicit: Option<&str>) -> Result<PathBuf, CliError> {
    if let Some(path) = explicit {
        return Ok(PathBuf::from(path));
    }
    let project_root = current_project_root()?;
    kindling_store::resolve_db_path(&project_root).ok_or_else(|| {
        CliError::Invalid(
            "could not resolve a database path: no --db, no KINDLING_DB_PATH, \
             and no home directory (HOME/USERPROFILE) to derive a per-project path"
                .to_string(),
        )
    })
}

/// The project root for the current working directory, resolved exactly as the
/// hooks resolve it: `KINDLING_REPO_ROOT` when cwd is inside it, else the Git
/// toplevel, else the canonical cwd (see [`hook::project::project_root`] and
/// [`kindling_client::resolve_project_root`]).
///
/// Both the embedded ([`resolve_db_path`]) and daemon ([`build_client`]) paths
/// route through here, so a CLI run from a repository subdirectory opens the
/// same per-project database the hooks write (GH-205).
pub(crate) fn current_project_root() -> Result<String, CliError> {
    let cwd = std::env::current_dir()?;
    Ok(hook::project::project_root(&cwd.to_string_lossy()))
}

/// Open an in-process service at the resolved DB path.
///
/// Parent directories are created by the store after [`kindling_store::validate_db_path`],
/// so a `--db` / `KINDLING_DB_PATH` value cannot mkdir through `..` first.
pub fn open_service(explicit_db: Option<&str>) -> Result<(KindlingService, PathBuf), CliError> {
    let path = resolve_db_path(explicit_db)?;
    let service = KindlingService::open(&path)?;
    Ok((service, path))
}

/// Parse args from the process and execute, returning the desired exit code.
///
/// The bin (`main.rs`) calls this and maps the result onto its exit code.
pub fn cli_main() -> i32 {
    let cli = <Cli as clap::Parser>::parse();
    run(cli)
}

/// Execute a parsed [`Cli`], printing output and returning an exit code.
///
/// Each command handler does its own printing (text or `--json`); on error we
/// print in the same `Error:` / `{"error":…}` shape the TS CLI used and return
/// exit code 1, matching `handleError`'s `process.exit(1)`.
pub fn run(cli: Cli) -> i32 {
    let as_json = json_flag(&cli.command);
    match dispatch(cli) {
        Ok(code) => code,
        Err(err) => {
            output::print_error(&err.to_string(), as_json);
            1
        }
    }
}

/// Whether the selected command was invoked with `--json` (so errors print in
/// JSON too, matching the TS `handleError(error, options.json)`).
fn json_flag(command: &Command) -> bool {
    match command {
        Command::Init(a) => a.json,
        Command::Log(a) => a.common.json,
        Command::Capsule(CapsuleCommand::Open(a)) => a.common.json,
        Command::Capsule(CapsuleCommand::Close(a)) => a.common.json,
        Command::Status(a) => a.common.json,
        Command::Stats(a) => a.common.json,
        Command::Search(a) => a.common.json,
        Command::List(a) => a.common.json,
        Command::Pin(a) => a.common.json,
        Command::Unpin(a) => a.common.json,
        Command::Forget(a) => a.common.json,
        Command::Export(a) => a.common.json,
        Command::Import(a) => a.common.json,
        Command::Serve(_) => false,
        Command::Demo(a) => a.common.json,
        Command::Browse(a) => a.common.json,
        Command::Tui(a) => a.common.json,
        Command::Wrap(a) => a.common.json,
        Command::Spool(SpoolCommand::Status(a)) => a.json,
    }
}

fn dispatch(cli: Cli) -> Result<i32, CliError> {
    let via_daemon = cli.via_daemon;
    match cli.command {
        Command::Wrap(args) => commands::wrap::run(args, via_daemon),
        Command::Init(args) => commands::init::run(args).map(|()| 0),
        Command::Log(args) => commands::log::run(args, via_daemon).map(|()| 0),
        Command::Capsule(CapsuleCommand::Open(args)) => {
            commands::capsule::run_open(args, via_daemon).map(|()| 0)
        }
        Command::Capsule(CapsuleCommand::Close(args)) => {
            commands::capsule::run_close(args, via_daemon).map(|()| 0)
        }
        Command::Status(args) => commands::status::run(args).map(|()| 0),
        Command::Stats(args) => commands::stats::run(args).map(|()| 0),
        Command::Search(args) => commands::search::run(args, via_daemon).map(|()| 0),
        Command::List(args) => commands::list::run(args).map(|()| 0),
        Command::Pin(args) => commands::pin::run_pin(args, via_daemon).map(|()| 0),
        Command::Unpin(args) => commands::pin::run_unpin(args, via_daemon).map(|()| 0),
        Command::Forget(args) => commands::forget::run(args, via_daemon).map(|()| 0),
        Command::Export(args) => commands::export::run_export(args, via_daemon).map(|()| 0),
        Command::Import(args) => commands::export::run_import(args, via_daemon).map(|()| 0),
        Command::Serve(args) => commands::serve::run(args).map(|()| 0),
        Command::Demo(args) => commands::demo::run(args).map(|()| 0),
        Command::Browse(args) => commands::browse::run(args).map(|()| 0),
        Command::Tui(args) => commands::tui::run(args).map(|()| 0),
        Command::Spool(SpoolCommand::Status(args)) => commands::spool::run_status(args).map(|()| 0),
    }
}

/// Build a daemon client, rejecting an explicit `--db` that cannot be honoured.
///
/// The daemon routes by project *root* (a string it hashes into a per-project DB
/// via `kindling_store::project_db_path`), carried in the `X-Kindling-Project`
/// header — it never accepts an arbitrary DB *file* path. `--db` is an explicit
/// DB file path, meaningful only in embedded mode (via [`resolve_db_path`]).
/// There is therefore no faithful way to point the daemon at a `--db` file.
///
/// Rather than silently ignore `--db` and route by the current working directory
/// (which could read/write a *different* project's database than the one named),
/// we reject the combination: when `explicit_db` is `Some`, return a clear
/// [`CliError::Invalid`] telling the user to drop `--db` (use the per-project
/// default) or drop `--via-daemon` (embedded mode honours `--db`). When
/// `explicit_db` is `None`, route by [`current_project_root`] (the hooks'
/// project root) on top of `ClientConfig::defaults`.
///
/// All daemon-backed verbs (log, capsule open/close, search, pin, unpin, forget)
/// build their client through here, so the rejection covers every daemon path.
pub(crate) fn build_client(explicit_db: Option<&str>) -> Result<kindling_client::Client, CliError> {
    if explicit_db.is_some() {
        return Err(CliError::Invalid(
            "--db cannot be combined with --via-daemon: the daemon routes per \
             project root (hashed into a per-project database), not by an explicit \
             database file path, so --db cannot be honoured over the daemon. \
             Either drop --db to use the project default, or drop --via-daemon to \
             run embedded (which honours --db)."
                .to_string(),
        ));
    }
    let mut config = kindling_client::ClientConfig::defaults()?;
    config.project_root = current_project_root()?;
    Ok(kindling_client::Client::with_config(config))
}

/// A small single-threaded Tokio runtime for async client calls.
pub(crate) fn runtime() -> std::io::Result<tokio::runtime::Runtime> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
}
