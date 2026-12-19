//! `clap` command tree for the kindling CLI.
//!
//! Mirrors the Commander.js definitions in
//! `packages/kindling-cli/src/index.ts` (flags + defaults). Two deliberate
//! deviations are documented inline:
//!
//! * a global `--via-daemon` flag (no TS equivalent) routes the daemon-backed
//!   verbs through `kindling-client` instead of the in-process service;
//! * `serve` maps to the UDS daemon (`--socket`/`--idle-timeout`) rather than
//!   the TS HTTP server (`--port`/`--host`/`--no-cors`), because the transport
//!   changed in the Rust port (see D-005).
//!
//! The `sync` (GitHub) commands are intentionally out of PORT-012 scope.

use clap::{Args, Parser, Subcommand};

/// Local memory and continuity engine for AI-assisted development.
#[derive(Debug, Parser)]
#[command(name = "kindling", version, about, long_about = None)]
pub struct Cli {
    /// Route daemon-backed verbs (log, capsule, search, pin, unpin, forget)
    /// through the running daemon via the UDS client instead of opening the DB
    /// in-process.
    #[arg(long, global = true)]
    pub via_daemon: bool,

    #[command(subcommand)]
    pub command: Command,
}

/// Shared `--db` / `--json` flags carried by most verbs.
#[derive(Debug, Args, Clone, Default)]
pub struct CommonOpts {
    /// Database path. Overrides `KINDLING_DB_PATH` and the per-project default.
    #[arg(long, value_name = "path")]
    pub db: Option<String>,

    /// Output as JSON.
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Initialize kindling (create the database; check Claude Code setup).
    Init(InitArgs),

    /// Log an observation to memory.
    Log(LogArgs),

    /// Manage capsules (open/close).
    #[command(subcommand)]
    Capsule(CapsuleCommand),

    /// Show database status and statistics.
    Status(StatusArgs),

    /// Show memory statistics: counts by kind, capsules, pins and activity.
    Stats(StatsArgs),

    /// Search for relevant context in memory.
    Search(SearchArgs),

    /// List entities (capsules, pins, observations).
    List(ListArgs),

    /// Pin an observation or summary (type: observation|summary).
    Pin(PinArgs),

    /// Remove a pin by ID.
    Unpin(UnpinArgs),

    /// Redact (forget) an observation by ID.
    Forget(ForgetArgs),

    /// Export memory to file (default: kindling-export-<timestamp>.json).
    Export(ExportArgs),

    /// Import memory from an export file.
    Import(ImportArgs),

    /// Start the kindling daemon (HTTP/1 over a Unix domain socket).
    Serve(ServeArgs),

    /// Load sample memory for trying search and browse.
    Demo(DemoArgs),

    /// Open a local HTML viewer for memory in the database.
    Browse(BrowseArgs),

    /// Open an interactive terminal browser for memory.
    Tui(TuiArgs),

    /// Run a command and capture it as a command observation.
    Wrap(WrapArgs),

    /// Inspect the durable-emit spool (pending count and live counters).
    #[command(subcommand)]
    Spool(SpoolCommand),
}

#[derive(Debug, Args)]
pub struct InitArgs {
    /// Database path (default: per-project under ~/.kindling).
    #[arg(long, value_name = "path")]
    pub db: Option<String>,

    /// Also check Claude Code setup and print the plugin install commands.
    #[arg(long)]
    pub claude_code: bool,

    /// Also install the bundled OpenCode plugin to the user plugin directory
    /// and report where it went.
    #[arg(long)]
    pub opencode: bool,

    /// Skip database creation (only check Claude Code setup or install the
    /// OpenCode plugin).
    #[arg(long)]
    pub skip_db: bool,

    /// Output as JSON.
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Args)]
pub struct LogArgs {
    /// Content of the observation.
    pub content: String,

    /// Observation kind (default: message).
    #[arg(long, value_name = "kind", default_value = "message")]
    pub kind: String,

    /// Session scope ID.
    #[arg(long, value_name = "id")]
    pub session: Option<String>,

    /// Repository scope ID (default: the enclosing git repository root).
    #[arg(long, value_name = "id")]
    pub repo: Option<String>,

    /// Attach to existing capsule.
    #[arg(long, value_name = "id")]
    pub capsule: Option<String>,

    #[command(flatten)]
    pub common: CommonOpts,
}

#[derive(Debug, Args)]
pub struct WrapArgs {
    /// Command and arguments to run (everything after `--`).
    #[arg(trailing_var_arg = true, required = true, value_name = "command")]
    pub command: Vec<String>,

    /// Session scope ID.
    #[arg(long, value_name = "id")]
    pub session: Option<String>,

    /// Repository scope ID (default: the enclosing git repository root).
    #[arg(long, value_name = "id")]
    pub repo: Option<String>,

    /// Attach to existing capsule.
    #[arg(long, value_name = "id")]
    pub capsule: Option<String>,

    #[command(flatten)]
    pub common: CommonOpts,
}

#[derive(Debug, Subcommand)]
pub enum CapsuleCommand {
    /// Open a new capsule.
    Open(CapsuleOpenArgs),
    /// Close a capsule.
    Close(CapsuleCloseArgs),
}

#[derive(Debug, Args)]
pub struct CapsuleOpenArgs {
    /// Purpose of the capsule (required).
    #[arg(long, value_name = "text")]
    pub intent: String,

    /// Capsule type (default: session).
    #[arg(long = "type", value_name = "type", default_value = "session")]
    pub kind: String,

    /// Session scope ID.
    #[arg(long, value_name = "id")]
    pub session: Option<String>,

    /// Repository scope ID (default: the enclosing git repository root).
    #[arg(long, value_name = "id")]
    pub repo: Option<String>,

    #[command(flatten)]
    pub common: CommonOpts,
}

#[derive(Debug, Args)]
pub struct CapsuleCloseArgs {
    /// Capsule ID to close.
    pub id: String,

    /// Summary text for the capsule.
    #[arg(long, value_name = "text")]
    pub summary: Option<String>,

    #[command(flatten)]
    pub common: CommonOpts,
}

#[derive(Debug, Args)]
pub struct StatusArgs {
    #[command(flatten)]
    pub common: CommonOpts,
}

#[derive(Debug, Args)]
pub struct SearchArgs {
    /// Query text. Every whitespace-separated word must match, and words are
    /// matched as typed, so `src/cache.rs`, `kindling-server` and `fix:` work.
    pub query: String,

    /// Treat the query as SQLite FTS5 syntax: prefix (`auth*`), `OR`, `NOT`,
    /// "quoted phrases". A malformed query is an error.
    #[arg(long)]
    pub advanced: bool,

    /// Filter by session ID.
    #[arg(long, value_name = "id")]
    pub session: Option<String>,

    /// Leave this session's observations and summaries out of the ranked
    /// results (repeatable). Pins and the current summary are still shown.
    #[arg(long = "exclude-session", value_name = "id")]
    pub exclude_session: Vec<String>,

    /// Filter by repository ID (default: the whole project database).
    #[arg(long, value_name = "id", conflicts_with = "all_repos")]
    pub repo: Option<String>,

    /// Search the whole project database. This is now the default; the flag
    /// is kept so existing scripts still run.
    #[arg(long)]
    pub all_repos: bool,

    /// Maximum results to return.
    #[arg(long, value_name = "n", default_value_t = 10)]
    pub max: u32,

    /// Only show observations of this kind (e.g. error, command, message).
    #[arg(long, value_name = "kind")]
    pub kind: Option<String>,

    /// Only show items at or after this time (epoch ms, or "<N> <unit> ago").
    #[arg(long, value_name = "time")]
    pub after: Option<String>,

    /// Only show items before this time (epoch ms, or "<N> <unit> ago").
    #[arg(long, value_name = "time")]
    pub before: Option<String>,

    #[command(flatten)]
    pub common: CommonOpts,
}

#[derive(Debug, Args)]
pub struct ListArgs {
    /// Entity to list: capsules | pins | observations.
    pub entity: String,

    /// Filter by session ID.
    #[arg(long, value_name = "id")]
    pub session: Option<String>,

    /// Filter by repository ID.
    #[arg(long, value_name = "id")]
    pub repo: Option<String>,

    /// Maximum results to return.
    #[arg(long, value_name = "n", default_value_t = 20)]
    pub limit: u32,

    #[command(flatten)]
    pub common: CommonOpts,
}

#[derive(Debug, Args)]
pub struct PinArgs {
    /// Target type: observation | summary.
    #[arg(value_name = "type")]
    pub target_type: String,

    /// Target id (observation or summary).
    pub id: String,

    /// Note describing why this is pinned.
    #[arg(long, value_name = "text")]
    pub note: Option<String>,

    /// Time-to-live in milliseconds.
    #[arg(long, value_name = "ms")]
    pub ttl: Option<i64>,

    /// Repository scope ID (default: the project root, the scope session-start
    /// context is read from). This sets only the pin's scope: the pin is still
    /// stored in the database the command would otherwise use (`--db`,
    /// `KINDLING_DB_PATH`, or the current project's database).
    #[arg(long, value_name = "id", value_parser = parse_repo_id)]
    pub repo: Option<String>,

    #[command(flatten)]
    pub common: CommonOpts,
}

/// Parse a `--repo` scope ID, rejecting an empty or whitespace-only value
/// (it would store a scope no project root can match). The value is kept as
/// typed: a project root may legitimately contain spaces.
fn parse_repo_id(value: &str) -> Result<String, String> {
    if value.trim().is_empty() {
        Err("a repository ID must not be empty or whitespace".to_string())
    } else {
        Ok(value.to_string())
    }
}

#[derive(Debug, Args)]
pub struct UnpinArgs {
    /// Pin ID to remove.
    pub id: String,

    #[command(flatten)]
    pub common: CommonOpts,
}

#[derive(Debug, Args)]
pub struct ForgetArgs {
    /// Observation ID to redact (exact id; no prefix matching).
    pub id: String,

    #[command(flatten)]
    pub common: CommonOpts,
}

#[derive(Debug, Args)]
pub struct ExportArgs {
    /// Output file (default: kindling-export-<timestamp>.json).
    pub output: Option<String>,

    /// Export only a specific session.
    #[arg(long, value_name = "id")]
    pub session: Option<String>,

    /// Export only a specific repository.
    #[arg(long, value_name = "id")]
    pub repo: Option<String>,

    /// Pretty-print JSON output.
    #[arg(long)]
    pub pretty: bool,

    /// Timestamp (epoch ms) to stamp into the bundle and the default filename.
    /// Defaults to the current time; surfaced as a flag for deterministic tests
    /// (the TS CLI used `Date.now()` directly with no override).
    #[arg(long, value_name = "ms", hide = true)]
    pub timestamp: Option<i64>,

    #[command(flatten)]
    pub common: CommonOpts,
}

#[derive(Debug, Args)]
pub struct ImportArgs {
    /// Bundle file to import.
    pub file: String,

    /// Validate without importing.
    #[arg(long)]
    pub dry_run: bool,

    #[command(flatten)]
    pub common: CommonOpts,
}

#[derive(Debug, Args)]
pub struct ServeArgs {
    /// Unix domain socket to bind (default: ~/.kindling/kindling.sock).
    #[arg(long, value_name = "path")]
    pub socket: Option<String>,

    /// Idle timeout in seconds before the daemon shuts itself down.
    #[arg(long, value_name = "secs", default_value_t = 1800)]
    pub idle_timeout: u64,

    /// kindling home (root of per-project databases). Defaults to ~/.kindling
    /// (or the parent of `--socket` when given).
    #[arg(long, value_name = "path")]
    pub kindling_home: Option<String>,

    /// Run as a background daemon: suppress the human-readable startup banner.
    ///
    /// This is the flag `kindling-client` passes when it auto-spawns the daemon
    /// on first call (`kindling serve --daemonize`). Detachment from the calling
    /// process (its stdio and process group) is owned by the spawner; this flag
    /// only silences the banner so it never corrupts a caller's stdout (e.g. a
    /// Claude Code hook writing JSON to stdout).
    #[arg(long)]
    pub daemonize: bool,
}

#[derive(Debug, Args)]
pub struct DemoArgs {
    /// Replace an existing demo database before importing sample memory.
    #[arg(long)]
    pub reset: bool,

    #[command(flatten)]
    pub common: CommonOpts,
}

#[derive(Debug, Subcommand)]
pub enum SpoolCommand {
    /// Show spool status for a spool file (default: this project's Claude Code
    /// hook spool).
    Status(SpoolStatusArgs),
}

#[derive(Debug, Args)]
pub struct SpoolStatusArgs {
    /// Path to the NDJSON spool file to inspect. Defaults to the current
    /// project's Claude Code hook spool
    /// (`~/.kindling/projects/<project id>/hook-spool.ndjson`). An empty value
    /// means the default.
    #[arg(
        long,
        value_name = "path",
        default_value = "",
        hide_default_value = true
    )]
    pub spool_path: String,

    /// Output as JSON.
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Args)]
pub struct BrowseArgs {
    /// Write HTML to this path instead of a temp file.
    #[arg(long, value_name = "path")]
    pub output: Option<String>,

    /// Print the output path only; do not open a browser.
    #[arg(long)]
    pub no_open: bool,

    #[command(flatten)]
    pub common: CommonOpts,
}

#[derive(Debug, Args)]
pub struct StatsArgs {
    #[command(flatten)]
    pub common: CommonOpts,
}

#[derive(Debug, Args)]
pub struct TuiArgs {
    #[command(flatten)]
    pub common: CommonOpts,
}
