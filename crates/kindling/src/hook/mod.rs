//! Claude Code hook handlers (Rust).
//!
//! Reads a Claude Code hook context from stdin (JSON), dispatches to the
//! kindling daemon via [`kindling_client`], and writes the hook's stdout (a
//! JSON envelope, or plain text for PreCompact).
//! Each hook is a fresh, short-lived process; the binary **always exits 0** so a
//! hook can never block Claude Code (errors are logged to stderr instead).
//!
//! This module exposes a testable [`dispatch`] reachable through the merged
//! `kindling` binary's `kindling hook <type>` surface (and the `kindling-hook`
//! symlink drop-in); integration tests pipe JSON through the real executable via
//! `CARGO_BIN_EXE_kindling`. The hook type string is taken from the dispatch
//! (`argv[1]` for the symlink form, `argv[2]` for `kindling hook <type>`).
//!
//! # Fidelity to the Node hooks
//!
//! The capture mapping (content, provenance, scope) is a byte-for-byte port of
//! `packages/kindling-adapter-claude-code/src/claude-code/{mapping,provenance,
//! events}.ts`, using the adapter filter port in [`mod@filter`] (see that module
//! for why it does **not** reuse `kindling-filter`). Known fidelity gaps vs the
//! Node path are documented on the relevant functions:
//!   - `scopeIds.repoId` is the project root the database is routed on, and
//!     the raw cwd is kept as `provenance.cwd` (#343). Node stored the raw cwd
//!     as `repoId`, so work captured in a subdirectory never matched recall;
//!   - `Input keys` / `inputKeys` ordering follows the deserialized JSON object
//!     key order.
//!
//! # Session capsule lifecycle
//!
//! `session-start` opens the session's capsule, every captured observation is
//! attached to it while it is open, and `session-end` closes it. `stop` (a turn
//! end) leaves it alone. Every step keys the capsule by
//! [`HookInput::session_key`]; a payload without a session id has no capsule.

pub(crate) mod capture_spool;
mod error;
mod filter;
mod input;
mod mapping;
pub(crate) mod project;

pub use error::HookError;
pub use input::{HookInput, HookType};
pub use kindling_types::ObservationInput;
pub use project::project_root;

/// Pure capture mapping: turn a hook context into the [`ObservationInput`] that
/// would be appended, with no daemon involved. Returns `None` for hook types
/// that do not append an observation (`session-start`, `pre-compact`, `stop`,
/// `session-end`) or when a capture hook has nothing to store (an empty user
/// prompt).
///
/// The observation is placed in the project [`project_root`] resolves for the
/// input's `cwd`: `scopeIds.repoId` is that root, and the raw `cwd` is kept as
/// `provenance.cwd`. [`map_capture_in_project`] takes the root instead.
///
/// Exposed for parity tests against the Node adapter fixtures; [`dispatch`]
/// uses the same mapping internally before appending.
pub fn map_capture(hook_type: HookType, input: &HookInput) -> Option<ObservationInput> {
    map_capture_in_project(hook_type, input, &project_root(&input.cwd_or_process()))
}

/// [`map_capture`] with the project root given rather than resolved, so a
/// caller that already routed on a root (the hook's client) doesn't resolve it
/// twice. `scopeIds.repoId` is `project_root` as given (sanitized).
pub fn map_capture_in_project(
    hook_type: HookType,
    input: &HookInput,
    project_root: &str,
) -> Option<ObservationInput> {
    map_capture_unplaced(hook_type, input)
        .map(|observation| mapping::in_project(observation, input, project_root))
}

/// The capture mapping before [`mapping::in_project`] gives it a `repoId` and
/// `provenance.cwd`.
fn map_capture_unplaced(hook_type: HookType, input: &HookInput) -> Option<ObservationInput> {
    match hook_type {
        HookType::PostToolUse => Some(mapping::map_tool_use(input)),
        HookType::PostToolUseFailure => {
            let mut input = input.clone();
            let resolved_error = input
                .tool_error
                .clone()
                .filter(|s| !s.is_empty())
                .or_else(|| input.error.clone().filter(|s| !s.is_empty()))
                .unwrap_or_else(|| "Unknown error".to_string());
            input.tool_error = Some(resolved_error);
            Some(mapping::map_tool_use(&input))
        }
        HookType::UserPromptSubmit => {
            // Prefer `content` over `prompt`, skipping blank (empty or
            // whitespace-only) candidates so a whitespace `content` does not
            // hide a real prompt.
            let content = input
                .content
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .or_else(|| input.prompt.as_deref().filter(|s| !s.trim().is_empty()));
            content.map(|content| mapping::map_user_prompt(input, content))
        }
        HookType::SubagentStop => Some(mapping::map_subagent_stop(input)),
        HookType::SessionStart | HookType::PreCompact | HookType::Stop | HookType::SessionEnd => {
            None
        }
    }
}

use std::process::ExitCode;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use kindling_client::spool::{AppendOutcome, SpoolError, SpooledClient};
use kindling_client::{
    Client, ClientConfig, ClientError, CloseCapsuleBody, SessionStartContextOptions, Spawner,
    Transport,
};
use kindling_types::{CapsuleType, Id, ScopeIds};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// The agent selector names `--agent` accepts today, and so the
/// `scopeIds.agentId` values kindling records. The value is never sourced from
/// payload text (spec Invariants). The spec reserves `grok` and `antigravity`
/// too, but each name is accepted only from its agent's first capture item
/// (council amendment 16), so they are added with modules 16 and 17.
const AGENT_NAMES: [&str; 2] = ["claude", "codex"];

/// The agent recorded when `--agent` is absent, keeping today's Claude Code
/// plugin installs working unchanged.
pub const DEFAULT_AGENT: &str = "claude";

/// Validate an agent selector against [`AGENT_NAMES`].
fn resolve_agent(name: &str) -> Result<&'static str, HookError> {
    AGENT_NAMES
        .iter()
        .copied()
        .find(|a| *a == name)
        .ok_or_else(|| HookError::UnknownAgent(name.to_string()))
}

/// Run a Claude Code hook end-to-end, owning a current-thread Tokio runtime.
///
/// This is the reusable entry point shared by the `kindling-hook` binary and
/// the umbrella `kindling hook <type>` / `kindling-hook` (symlink) dispatch. It:
///   - parses `type_arg` (the hook type string, normally `argv[1]`),
///   - reads the hook context JSON from stdin (empty stdin → empty object),
///   - resolves the project root and builds a daemon [`Client`],
///   - dispatches and writes any stdout,
///   - logs ANY error to stderr in the Node format `[kindling] <Label> error:
///     <msg>` and **always returns [`ExitCode::SUCCESS`]** so a hook can never
///     block Claude Code.
///
/// Environment read (unchanged from the original binary):
///   - `KINDLING_REPO_ROOT` — project-root override (see [`project_root`]),
///   - `KINDLING_MAX_CONTEXT` — recent-observation cap for SessionStart,
///   - `KINDLING_SOCK` — daemon socket path override.
pub fn run_hook(type_arg: Option<String>) -> ExitCode {
    run_hook_with_agent(None, type_arg)
}

/// [`run_hook`] for an explicit agent selector. `agent` is the raw `--agent`
/// value (possibly absent), resolved to one of the closed [`AGENT_NAMES`] list
/// and recorded as `scopeIds.agentId` by the capture and capsule-scope paths.
///
/// An unknown or empty agent value logs one stderr line and returns
/// [`ExitCode::SUCCESS`] without reading stdin or contacting the daemon: a hook
/// must never fail closed.
pub fn run_hook_with_agent(agent: Option<String>, type_arg: Option<String>) -> ExitCode {
    let agent = match agent.as_deref() {
        None => DEFAULT_AGENT,
        Some(name) => match resolve_agent(name) {
            Ok(name) => name,
            Err(_) => {
                eprintln!(
                    "[kindling] hook error: unknown --agent {name:?}; expected one of \
                     {} (capturing nothing)",
                    AGENT_NAMES.join(", ")
                );
                return ExitCode::SUCCESS;
            }
        },
    };

    // Build a dedicated current-thread runtime. A failure here is itself
    // logged in the hook's never-block contract and still exits 0.
    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("[kindling] hook error: building runtime: {e}");
            return ExitCode::SUCCESS;
        }
    };

    let result = runtime.block_on(run_hook_inner(type_arg, agent));
    shutdown_hook_runtime(runtime);
    if let Err((label, message)) = result {
        eprintln!("[kindling] {label} error: {message}");
    }
    ExitCode::SUCCESS
}

/// Stop the hook's runtime without waiting for blocking setup that outlived a
/// timed-out client call. Dropping a Tokio runtime waits for started
/// `spawn_blocking` tasks, which would let a stuck daemon spawn or setup-file
/// read consume Claude Code's hook budget. The hook process is about to exit,
/// so there is nothing to wait for.
fn shutdown_hook_runtime(runtime: tokio::runtime::Runtime) {
    runtime.shutdown_background();
}

/// The fallible async body of [`run_hook`]. On error returns `(log_label,
/// message)` for the Node-style stderr line. The label is the hook's label when
/// known, else `"hook"`.
async fn run_hook_inner(
    type_arg: Option<String>,
    agent: &str,
) -> Result<(), (&'static str, String)> {
    let started = Instant::now();
    let Some(type_arg) = type_arg else {
        return Err(("hook", "missing hook type argument".to_string()));
    };
    let hook_type = HookType::parse(&type_arg).map_err(|e| ("hook", e.to_string()))?;
    let label = hook_type.log_label();

    // Read all of stdin.
    let mut buf = Vec::new();
    let mut stdin = tokio::io::stdin();
    stdin
        .read_to_end(&mut buf)
        .await
        .map_err(|e| (label, format!("reading stdin: {e}")))?;

    // Parse the hook context. An empty stdin is treated as an empty object.
    // Anything else must be a JSON object; its fields are then read one by
    // one, so a wrong-typed field, or a Bash result that cannot be decoded,
    // is dropped (and reported) instead of the whole event.
    let (input, ignored) = if buf.iter().all(u8::is_ascii_whitespace) {
        (HookInput::default(), Vec::new())
    } else {
        let mut de = serde_json::Deserializer::from_slice(&buf);
        HookInput::deserialize_lenient(&mut de)
            .and_then(|parsed| de.end().map(|()| parsed))
            .map_err(|e| {
                // A deserializer's error text can include the rejected input.
                let category = match e.classify() {
                    serde_json::error::Category::Io => "input error",
                    serde_json::error::Category::Syntax => "invalid JSON",
                    serde_json::error::Category::Data => "expected a hook object",
                    serde_json::error::Category::Eof => "incomplete JSON",
                };
                (
                    label,
                    format!(
                        "failed to parse stdin: {category} at line {} column {}",
                        e.line(),
                        e.column()
                    ),
                )
            })?
    };
    // `ignored` holds both wrong-typed fields and undecodable results (#597),
    // so the line says neither "wrong type" nor "undecodable".
    if !ignored.is_empty() {
        eprintln!(
            "[kindling] {label} warning: ignored field(s) that could not be read: {}",
            ignored.join(", ")
        );
    }

    // Resolve the project root for DB routing and build the client.
    let cwd = input.cwd_or_process();
    let root = project_root(&cwd);
    let client = build_client(root, hook_type).map_err(|e| (label, e))?;

    // Dispatch and print any returned stdout. Capture hooks go through the
    // project's hook spool, so an event the daemon can't take is kept and
    // replayed rather than dropped (#346).
    let output = if is_capture(hook_type) {
        match capture_spool::hook_spool_path_for_client(client.config()) {
            Some(path) => {
                let spooled =
                    SpooledClient::with_config(client, capture_spool::hook_spool_config(path));
                let sink = CaptureSink::Spooled {
                    spooled: &spooled,
                    deadline: started + CAPTURE_DEADLINE,
                };
                capture(hook_type, agent, &input, sink).await
            }
            None => capture(hook_type, agent, &input, CaptureSink::Direct(&client)).await,
        }
    } else {
        dispatch_with_agent(hook_type, agent, &input, &client).await
    }
    .map_err(|e| (label, e.to_string()))?;
    if let Some(s) = output {
        let mut stdout = tokio::io::stdout();
        stdout
            .write_all(s.as_bytes())
            .await
            .map_err(|e| (label, format!("writing stdout: {e}")))?;
        stdout
            .flush()
            .await
            .map_err(|e| (label, format!("flushing stdout: {e}")))?;
    }
    Ok(())
}

/// Per-request timeout for the non-capture hooks' calls to the daemon.
///
/// Claude Code kills a hook after the plugin's `timeout`: 5 s for the capture
/// hooks and 10 s for SessionStart (at most two sequential requests). Each
/// request costs at most the 1 s connect budget plus this timeout, so the worst
/// case is 8 s for SessionStart. The capture hooks use the shorter
/// [`CAPTURE_REQUEST_TIMEOUT`].
/// PreCompact and Stop make no request.
///
/// SessionEnd is the exception: Claude Code gives it about 1.5 s whatever the
/// plugin says, so a hung daemon gets it killed before this bound. That is
/// harmless: its output is discarded, it never starts the daemon, and a
/// capsule left open stays open for recovery (#358).
const HOOK_REQUEST_TIMEOUT: Duration = Duration::from_secs(3);

/// Per-request timeout for the capture hooks' calls to the daemon. Each
/// request is also cut off at the hook's [`CAPTURE_DEADLINE`], whichever
/// comes first.
const CAPTURE_REQUEST_TIMEOUT: Duration = Duration::from_secs(2);

/// The one deadline of a capture hook, measured from the hook's start
/// (before it reads stdin). Claude Code kills a capture hook after 5 s; this
/// leaves 500 ms for process start-up and exit, and for the file I/O the
/// deadline does not bound.
///
/// The network and lock work is bounded by it: the session-capsule lookup
/// (also capped at [`CAPSULE_LOOKUP_TIMEOUT`]), the spooled append
/// ([`SpooledClient::append_observation_with_deadline`]: network work stops
/// 300 ms before the deadline, every lock wait is capped at the time left,
/// and the event is then spooled), and the direct append after a spool
/// failure. Two synchronous steps that predate the spool also count against
/// it and normally take milliseconds: resolving the project root (`git
/// rev-parse`) and starting the daemon process. The rest is file I/O that no
/// check interrupts: a drain
/// reads the whole spool before replaying and re-reads and rewrites it
/// after, and retention maintenance reads it. That grows with the spool and
/// the host's load: with a large backlog (several MB) on a heavily loaded
/// host it can push the hook past 5 s.
const CAPTURE_DEADLINE: Duration = Duration::from_millis(4_500);

/// Cap on a capture hook's session-capsule lookup, connect included. A local
/// lookup takes milliseconds; past this the observation is appended
/// unattached rather than spending the append's share of the hook budget.
const CAPSULE_LOOKUP_TIMEOUT: Duration = Duration::from_millis(500);

/// Build a [`Client`] routed at `project_root`, honouring the `KINDLING_SOCK`
/// socket override when set, with the hook request budget.
///
/// For `session-end` the client never starts the daemon. Claude Code gives
/// SessionEnd hooks about 1.5 s in total, and a cold start can take up to the
/// 1 s connect budget before the two requests that close the capsule, so the
/// hook could be killed mid-close. See [`session_end`].
fn build_client(project_root: String, hook_type: HookType) -> Result<Client, String> {
    let mut config = ClientConfig::defaults().map_err(|e| format!("client config: {e}"))?;
    config.project_root = project_root;
    if let Some(sock) = std::env::var_os("KINDLING_SOCK") {
        config.socket_path = sock.into();
    }
    if hook_type == HookType::SessionEnd {
        config.spawn = Spawner::custom(|| {
            Err(std::io::Error::other(
                "the daemon is not running, and session-end does not start it",
            ))
        });
    }
    let timeout = if is_capture(hook_type) {
        CAPTURE_REQUEST_TIMEOUT
    } else {
        HOOK_REQUEST_TIMEOUT
    };
    Ok(Client::with_config(config).with_request_timeout(timeout))
}

/// Whether `hook_type` appends an observation (and so uses the hook spool).
fn is_capture(hook_type: HookType) -> bool {
    matches!(
        hook_type,
        HookType::PostToolUse
            | HookType::PostToolUseFailure
            | HookType::UserPromptSubmit
            | HookType::SubagentStop
    )
}

/// Whether the daemon's endpoint (its socket, or its TCP port file) exists. A
/// daemon that idled out removes it, so `false` means nothing is listening.
fn daemon_endpoint_exists(config: &ClientConfig) -> bool {
    match config.transport {
        #[cfg(unix)]
        Transport::Uds => config.socket_path.exists(),
        Transport::Tcp => config.port_path.exists(),
    }
}

/// The hook-event name Claude Code expects in the SessionStart injection
/// envelope.
const SESSION_START_EVENT: &str = "SessionStart";
/// PreCompact stdout. Claude Code uses a PreCompact hook's stdout as
/// instructions for the compaction summary (not as context), capped at 10,000
/// characters. It is fixed text with no recalled content embedded: the context
/// itself is delivered by SessionStart after compaction (see
/// [`session_start`]).
const PRE_COMPACT_INSTRUCTIONS: &str = "Kindling memory: in the summary, keep the \
current task, its progress and next steps, and any decisions or constraints the user \
stated. You need not restate Kindling's pinned items or session summary: Kindling \
adds them back to the context after compaction.";
/// Intent for the session capsule. Shared with the daemon: abandoned-capsule
/// recovery closes only `session` capsules with this intent.
const SESSION_INTENT: &str = kindling_types::CLAUDE_CODE_SESSION_INTENT;
/// Default recent-observation cap when `KINDLING_MAX_CONTEXT` is unset.
const DEFAULT_MAX_CONTEXT: u32 = 10;

/// Dispatch a parsed hook context to the daemon and return the stdout to
/// print, or `None` to print nothing.
///
/// Never panics on daemon/content errors that the caller should swallow; those
/// surface as [`HookError`] for the binary to log before exiting 0. The one
/// exception is a `409 Conflict` from opening an already-open session capsule,
/// which this function treats as success.
pub async fn dispatch(
    hook_type: HookType,
    input: &HookInput,
    client: &Client,
) -> Result<Option<String>, HookError> {
    dispatch_with_agent(hook_type, DEFAULT_AGENT, input, client).await
}

/// [`dispatch`] with an explicit agent selector. `agent` must be one of
/// [`AGENT_NAMES`] (unsupported, empty, or reserved names return
/// [`HookError::UnknownAgent`] without contacting the daemon) and is recorded
/// as `scopeIds.agentId` on captured observations and the session capsule
/// [`session_start`] opens. SessionStart injection is never filtered by
/// `agentId`.
pub async fn dispatch_with_agent(
    hook_type: HookType,
    agent: &str,
    input: &HookInput,
    client: &Client,
) -> Result<Option<String>, HookError> {
    let agent = resolve_agent(agent)?;
    match hook_type {
        HookType::SessionStart => session_start(agent, input, client).await,
        HookType::PreCompact => Ok(Some(pre_compact())),
        HookType::PostToolUse
        | HookType::PostToolUseFailure
        | HookType::UserPromptSubmit
        | HookType::SubagentStop => {
            capture(hook_type, agent, input, CaptureSink::Direct(client)).await
        }
        // Stop is a turn end, not a session end: nothing to do.
        HookType::Stop => Ok(None),
        HookType::SessionEnd => session_end(input, client).await,
    }
}

/// SessionStart: open the session capsule (tolerating an already-open one),
/// then return the daemon-assembled injection envelope when there is context.
///
/// Without a session id no capsule is opened: no later hook could find it, so
/// it would stay open forever. Context is still injected.
///
/// The hook's `source` is passed to the daemon verbatim, in the one context
/// request. After compaction (`source: "compact"`) and on resume
/// (`source: "resume"`) the daemon appends the latest session summary to the
/// block, which lists each pin once; every other source gets the normal block.
/// SessionStart `additionalContext` is the documented way to add context at
/// those points; PreCompact output only shapes the compaction summary.
async fn session_start(
    agent: &str,
    input: &HookInput,
    client: &Client,
) -> Result<Option<String>, HookError> {
    if let Some(session_id) = input.session_key() {
        let scope = ScopeIds {
            session_id: Some(session_id.to_string()),
            repo_id: Some(client.config().project_root.clone()),
            agent_id: Some(agent.to_string()),
            ..Default::default()
        };

        // Open the capsule. A 409 means a capsule is already open for this
        // session (a `resume` or `compact` SessionStart before SessionEnd):
        // keep using it, never error.
        match client
            .open_capsule(CapsuleType::Session, SESSION_INTENT, scope, None)
            .await
        {
            Ok(_) => {}
            Err(ClientError::Api { status: 409, .. }) => {}
            Err(e) => return Err(e.into()),
        }
    }

    // Inject prior context. `KINDLING_MAX_CONTEXT` (default 10) caps recency.
    let markdown = client
        .session_start_context_with(&session_start_options(input, max_context_from_env()))
        .await?;
    match markdown {
        Some(markdown) => Ok(Some(injection_envelope(SESSION_START_EVENT, &markdown)?)),
        None => Ok(None),
    }
}

/// The session-start context request for this hook input: the recency cap,
/// the hook's `source` verbatim when present, and an empty scope. The empty
/// scope reads the whole project database, not one `repoId`: the database is
/// the project, so work captured in any subdirectory, and rows stored before
/// captures carried the project root, are recalled (#343).
fn session_start_options(input: &HookInput, max_results: u32) -> SessionStartContextOptions {
    let opts = SessionStartContextOptions::default()
        .max_results(max_results)
        .scope_ids(ScopeIds::default());
    match input.source.as_deref() {
        Some(source) => opts.source(source),
        None => opts,
    }
}

/// PreCompact: print fixed plain-text instructions for the compaction summary.
/// Needs no daemon call and does NOT open or close capsules.
fn pre_compact() -> String {
    PRE_COMPACT_INSTRUCTIONS.to_string()
}

/// Where a capture hook sends its observation.
enum CaptureSink<'a> {
    /// Straight to the daemon, as [`dispatch`] does: a failure is returned
    /// and the event is not kept.
    Direct(&'a Client),
    /// Through the project's hook spool, as [`run_hook`] does: an event the
    /// daemon can't take is spooled and replayed by a later hook (#346).
    Spooled {
        spooled: &'a SpooledClient,
        /// The hook's [`CAPTURE_DEADLINE`].
        deadline: Instant,
    },
}

impl CaptureSink<'_> {
    fn client(&self) -> &Client {
        match self {
            CaptureSink::Direct(client) => client,
            CaptureSink::Spooled { spooled, .. } => spooled.client(),
        }
    }
}

/// The capture hooks: append one observation, attached to the session's
/// open capsule when there is one.
///
/// - PostToolUse / PostToolUseFailure append a tool-use observation. The
///   failure hook reuses the same mapping; Node's `post-tool-use-failure.js`
///   routes through the identical `onPostToolUse` path with the error
///   populated (`tool_error || error || 'Unknown error'`), which
///   [`map_capture`] reproduces.
/// - UserPromptSubmit appends a `message` observation, and nothing for an
///   empty or whitespace prompt (Node's early return).
/// - SubagentStop appends a `node_end` observation. The mapping reads
///   `agent_type`, `agent_id` and the subagent's final text
///   (`last_assistant_message`, or the legacy `output` key) directly.
///
/// The observation's `ts` is set here, at capture, so an event the spool
/// replays later keeps the time it happened (#346). The daemon would
/// otherwise stamp it on receipt.
async fn capture(
    hook_type: HookType,
    agent: &str,
    input: &HookInput,
    sink: CaptureSink<'_>,
) -> Result<Option<String>, HookError> {
    let client = sink.client();
    let Some(mut observation) =
        map_capture_in_project(hook_type, input, &client.config().project_root)
    else {
        return Ok(None);
    };
    // Attribute the observation to the selected agent after the public mapping
    // has run, so `map_capture` / `map_capture_in_project` output is unchanged
    // (council amendment 4).
    observation.scope_ids.agent_id = Some(agent.to_string());
    observation.ts.get_or_insert_with(now_ms);
    let lookup_limit = match &sink {
        CaptureSink::Direct(_) => CAPSULE_LOOKUP_TIMEOUT,
        CaptureSink::Spooled { deadline, .. } => {
            CAPSULE_LOOKUP_TIMEOUT.min(deadline.saturating_duration_since(Instant::now()))
        }
    };
    let lookup = open_capsule_id(hook_type, input, client, lookup_limit).await;
    match sink {
        CaptureSink::Direct(client) => {
            client
                .append_observation(observation, lookup.capsule_id, Some(true))
                .await?;
        }
        CaptureSink::Spooled { spooled, deadline } => {
            spooled_append(hook_type, spooled, observation, lookup, deadline).await?;
        }
    }
    Ok(None)
}

/// Append through the hook spool.
///
/// - Delivered: silent.
/// - Spooled (the daemon is unreachable, stalled, or overloaded while a
///   backlog drains): logs `[kindling] <Label> spooled: ...`.
/// - Rejected by the daemon: the error is returned, as with a direct append.
/// - The spool itself failed (an I/O error): the event is sent directly
///   instead, so a broken spool never makes a hook worse than a plain
///   append. The direct attempt is skipped or cut off at
///   `deadline`.
///
/// When the capsule lookup already found the daemon unreachable, the event is
/// spooled without a second attempt to reach (and start) the daemon.
///
/// Every step returns by `deadline` (see [`CAPTURE_DEADLINE`]).
async fn spooled_append(
    hook_type: HookType,
    spooled: &SpooledClient,
    mut observation: ObservationInput,
    lookup: CapsuleLookup,
    deadline: Instant,
) -> Result<(), HookError> {
    let label = hook_type.log_label();
    // The id is fixed before the first attempt, so the spooled entry, its
    // replay and a direct fallback all carry it and the daemon stores the
    // event once (#345 ids are kept).
    observation
        .id
        .get_or_insert_with(|| uuid::Uuid::new_v4().to_string());
    let capsule_id = lookup.capsule_id;
    let result = match &lookup.outage {
        Some(cause) => {
            spooled
                .spool_after_failure_with_deadline(
                    observation.clone(),
                    capsule_id.clone(),
                    Some(true),
                    cause,
                    deadline,
                )
                .await
        }
        None => {
            spooled
                .append_observation_with_deadline(
                    observation.clone(),
                    capsule_id.clone(),
                    Some(true),
                    deadline,
                )
                .await
        }
    };
    let err = match result {
        Ok(AppendOutcome::Delivered(_)) => return Ok(()),
        Ok(AppendOutcome::Spooled) => {
            // No pending count here: with the process lock, counting re-reads
            // the whole spool, file I/O the hook's deadline doesn't bound.
            eprintln!(
                "[kindling] {label} spooled: daemon unreachable or too slow; the next capture hook \
                 that reaches it replays the spool (`kindling spool status` shows the backlog)"
            );
            return Ok(());
        }
        Err(SpoolError::Client(err)) => return Err(err.into()),
        Err(err) => err,
    };

    eprintln!("[kindling] {label} warning: the hook spool failed ({err}); sending directly");
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return Err(HookError::Client(ClientError::Unavailable(format!(
            "observation lost: the hook spool failed and the hook's {CAPTURE_DEADLINE:?} \
             budget is spent"
        ))));
    }
    match tokio::time::timeout(
        remaining,
        spooled
            .client()
            .append_observation(observation, capsule_id, Some(true)),
    )
    .await
    {
        Ok(result) => {
            result?;
            Ok(())
        }
        Err(_) => Err(HookError::Client(ClientError::Http(format!(
            "observation lost: the hook spool failed and the direct append timed out after \
             {remaining:?}"
        )))),
    }
}

/// Milliseconds since the Unix epoch.
fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

/// The result of [`open_capsule_id`].
struct CapsuleLookup {
    /// The session's open capsule, if the lookup found one.
    capsule_id: Option<Id>,
    /// The connectivity error the lookup failed with (the daemon could not be
    /// reached or started, or the connection broke), if it did. A lookup that
    /// timed out or was answered with an error is not an outage: the daemon
    /// may still take the append.
    outage: Option<ClientError>,
}

/// The id of the session's open capsule, for attaching a captured observation.
///
/// `None` when the payload has no session id, or when no capsule is open for
/// it (the session started before an upgrade, or has already ended). The
/// observation is then stored unattached: a capture hook never opens a
/// capsule, because nothing would close one opened after `session-end`, and
/// parallel tool hooks would race to open it.
///
/// A failed lookup is logged and also yields `None`, so attaching can never
/// cost the observation itself. A lookup that could not reach the daemon is
/// reported as an outage, so the spooled path skips its own attempt.
///
/// The lookup is capped at `limit` ([`CAPSULE_LOOKUP_TIMEOUT`], or less when
/// the hook's deadline is closer), so it and the append together stay inside
/// Claude Code's capture-hook timeout.
async fn open_capsule_id(
    hook_type: HookType,
    input: &HookInput,
    client: &Client,
    limit: Duration,
) -> CapsuleLookup {
    let mut lookup = CapsuleLookup {
        capsule_id: None,
        outage: None,
    };
    let Some(session_id) = input.session_key() else {
        return lookup;
    };
    let error = match tokio::time::timeout(limit, client.get_open_capsule(session_id)).await {
        Ok(Ok(capsule)) => {
            lookup.capsule_id = capsule.map(|c| c.id);
            return lookup;
        }
        Ok(Err(e)) => {
            let message = e.to_string();
            if matches!(e, ClientError::Unavailable(_) | ClientError::Http(_)) {
                lookup.outage = Some(e);
            }
            message
        }
        Err(_) => format!("timed out after {limit:?}"),
    };
    eprintln!(
        "[kindling] {} warning: looking up the session capsule: {error}",
        hook_type.log_label()
    );
    lookup
}

/// SessionEnd: close the session's open capsule with a summary: the payload's
/// `summary` when present, otherwise the service's digest of the capsule's
/// observations. No-op (success) when the
/// payload has no session id or no capsule is open. Only this session's
/// capsule is closed, so concurrent sessions in the project are unaffected.
///
/// Claude Code discards SessionEnd output, so this prints nothing.
///
/// It only talks to a daemon that is already running. When none is, it logs
/// and returns, leaving the capsule open, rather than spending SessionEnd's
/// short budget starting one. ([`run_hook`] also gives this hook a client that
/// refuses to spawn, which covers a stale socket left by a crashed daemon.)
async fn session_end(input: &HookInput, client: &Client) -> Result<Option<String>, HookError> {
    let Some(session_id) = input.session_key() else {
        return Ok(None);
    };
    if !daemon_endpoint_exists(client.config()) {
        eprintln!(
            "[kindling] SessionEnd: the daemon is not running; leaving the session capsule open"
        );
        return Ok(None);
    }
    let capsule = client.get_open_capsule(session_id).await?;
    let Some(capsule) = capsule else {
        // Nothing open for this session (never started, or already ended).
        return Ok(None);
    };

    // Always ask for a summary. A `summary` in the payload is stored as given;
    // Claude Code sends none, so the service builds the deterministic digest
    // of the capsule's observations instead (SUMM-002, #348).
    let body = CloseCapsuleBody {
        generate_summary: Some(true),
        summary_content: input.summary.clone(),
        confidence: None,
    };
    client.close_capsule(&capsule.id, body).await?;
    Ok(None)
}

/// Build the Claude Code injection envelope:
/// `{ "continue": true, "hookSpecificOutput": { "hookEventName": <event>,
/// "additionalContext": <markdown> } }`.
fn injection_envelope(event: &str, markdown: &str) -> Result<String, HookError> {
    let value = serde_json::json!({
        "continue": true,
        "hookSpecificOutput": {
            "hookEventName": event,
            "additionalContext": markdown,
        }
    });
    serde_json::to_string(&value).map_err(|e| HookError::Serialize(e.to_string()))
}

/// `KINDLING_MAX_CONTEXT` parsed as a `u32`, defaulting to 10 (matching the Node
/// `parseInt(... || '10', 10)`; a non-numeric value falls back to the default).
fn max_context_from_env() -> u32 {
    std::env::var("KINDLING_MAX_CONTEXT")
        .ok()
        .and_then(|v| v.trim().parse::<u32>().ok())
        .unwrap_or(DEFAULT_MAX_CONTEXT)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hook_type_parses_all() {
        for (s, expected) in [
            ("session-start", HookType::SessionStart),
            ("post-tool-use", HookType::PostToolUse),
            ("post-tool-use-failure", HookType::PostToolUseFailure),
            ("user-prompt-submit", HookType::UserPromptSubmit),
            ("subagent-stop", HookType::SubagentStop),
            ("stop", HookType::Stop),
            ("session-end", HookType::SessionEnd),
            ("pre-compact", HookType::PreCompact),
        ] {
            assert_eq!(HookType::parse(s).unwrap(), expected);
            assert_eq!(expected.as_str(), s);
        }
        assert!(matches!(
            HookType::parse("nope"),
            Err(HookError::UnknownHookType(_))
        ));
    }

    #[test]
    fn session_key_has_no_fallback() {
        let with = |id: Option<&str>| HookInput {
            session_id: id.map(str::to_string),
            ..Default::default()
        };
        assert_eq!(with(Some("s1")).session_key(), Some("s1"));
        assert_eq!(with(Some("")).session_key(), None);
        assert_eq!(with(None).session_key(), None);
        // Blank ids have no key, and padding is trimmed, matching the daemon's
        // trimmed `GET /v1/capsules/open?sessionId=` lookup.
        assert_eq!(with(Some("   ")).session_key(), None);
        assert_eq!(with(Some("\t\n")).session_key(), None);
        assert_eq!(with(Some(" s1 ")).session_key(), Some("s1"));
        // Captured observations keep recording the `unknown` placeholder, which
        // never doubles as a capsule key, and the payload's id byte for byte.
        assert_eq!(with(None).session_id_or_unknown(), "unknown");
        assert_eq!(with(Some("s1")).session_id_or_unknown(), "s1");
        assert_eq!(with(Some(" s1 ")).session_id_or_unknown(), " s1 ");
    }

    /// A capsule lookup that can't reach the daemon yields `None` (the
    /// observation is then appended unattached) instead of an error.
    #[test]
    fn open_capsule_id_is_none_when_the_daemon_is_unreachable() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = ClientConfig::defaults().unwrap();
        config.socket_path = dir.path().join("absent.sock");
        config.port_path = dir.path().join("absent.port");
        config.spawn_log_path = Some(dir.path().join("spawn.log"));
        config.spawn = Spawner::custom(|| Err(std::io::Error::other("no daemon in this test")));
        let client = Client::with_config(config);
        let input = HookInput {
            session_id: Some("s1".to_string()),
            ..Default::default()
        };

        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let lookup = runtime.block_on(open_capsule_id(
            HookType::PostToolUse,
            &input,
            &client,
            CAPSULE_LOOKUP_TIMEOUT,
        ));
        assert_eq!(lookup.capsule_id, None);
        // The failure is an outage, so the spooled path spools at once.
        assert!(
            matches!(lookup.outage, Some(ClientError::Unavailable(_))),
            "{:?}",
            lookup.outage
        );
    }

    /// A timed-out client call can leave a `spawn_blocking` task running.
    /// Plain runtime drop waits for it, so the hook uses a teardown that does
    /// not; otherwise Claude Code still kills the hook.
    #[test]
    fn hook_runtime_teardown_does_not_wait_for_abandoned_setup() {
        let (started_tx, started_rx) = std::sync::mpsc::channel();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async move {
            tokio::task::spawn_blocking(move || {
                let _ = started_tx.send(());
                std::thread::sleep(Duration::from_secs(2));
            });
        });
        started_rx
            .recv_timeout(Duration::from_secs(1))
            .expect("blocking task started");

        let start = Instant::now();
        shutdown_hook_runtime(runtime);
        let elapsed = start.elapsed();
        assert!(
            elapsed < Duration::from_secs(1),
            "hook teardown waited for the abandoned blocking task: {elapsed:?}"
        );
    }

    #[test]
    fn only_the_capture_hooks_spool() {
        for hook_type in [
            HookType::PostToolUse,
            HookType::PostToolUseFailure,
            HookType::UserPromptSubmit,
            HookType::SubagentStop,
        ] {
            assert!(is_capture(hook_type), "{hook_type:?}");
        }
        for hook_type in [
            HookType::SessionStart,
            HookType::Stop,
            HookType::SessionEnd,
            HookType::PreCompact,
        ] {
            assert!(!is_capture(hook_type), "{hook_type:?}");
        }
    }

    /// The capture deadline keeps a margin under Claude Code's 5 s
    /// capture-hook timeout, and inside it a full lookup and drain still
    /// leave the event's own request its whole timeout. (The bound itself
    /// is tested where it is enforced: kindling-client's deadline tests and
    /// the e2e stalled-health hook test.)
    #[test]
    fn capture_deadline_leaves_a_margin_and_a_request_window() {
        let claude_code_kills_at = Duration::from_secs(5);
        let margin = claude_code_kills_at - CAPTURE_DEADLINE;
        assert!(margin >= Duration::from_millis(500), "{margin:?}");

        // kindling-client keeps 300 ms before the deadline for spooling.
        let spool_reserve = Duration::from_millis(300);
        let own_request_window = CAPTURE_DEADLINE
            - CAPSULE_LOOKUP_TIMEOUT
            - capture_spool::SPOOL_DRAIN_BUDGET
            - spool_reserve;
        assert!(
            own_request_window >= CAPTURE_REQUEST_TIMEOUT,
            "{own_request_window:?}"
        );
    }

    #[test]
    fn injection_envelope_shape() {
        let s = injection_envelope("SessionStart", "# md").unwrap();
        let v: serde_json::Value = serde_json::from_str(&s).unwrap();
        assert_eq!(v["continue"], serde_json::json!(true));
        assert_eq!(v["hookSpecificOutput"]["hookEventName"], "SessionStart");
        assert_eq!(v["hookSpecificOutput"]["additionalContext"], "# md");
    }

    #[test]
    fn session_start_options_pass_the_source_verbatim() {
        let with_source = |source: Option<&str>| HookInput {
            source: source.map(str::to_string),
            ..Default::default()
        };
        let debug = |opts: SessionStartContextOptions| format!("{opts:?}");
        for source in ["compact", "resume", "startup", "Compact", ""] {
            assert_eq!(
                debug(session_start_options(&with_source(Some(source)), 7)),
                debug(
                    SessionStartContextOptions::default()
                        .max_results(7)
                        .scope_ids(ScopeIds::default())
                        .source(source)
                ),
                "{source:?}"
            );
        }
        assert_eq!(
            debug(session_start_options(&with_source(None), 7)),
            debug(
                SessionStartContextOptions::default()
                    .max_results(7)
                    .scope_ids(ScopeIds::default())
            )
        );
    }

    #[test]
    fn hook_input_reads_source() {
        let input: HookInput =
            serde_json::from_str(r#"{"session_id":"s","source":"compact"}"#).unwrap();
        assert_eq!(input.source.as_deref(), Some("compact"));
    }

    #[test]
    fn pre_compact_instructions_are_plain_text_within_the_cap() {
        let out = pre_compact();
        assert!(serde_json::from_str::<serde_json::Value>(&out).is_err());
        assert!(out.chars().count() < 10_000);
    }

    #[test]
    fn dispatch_with_agent_rejects_unknown_agents_without_contacting_daemon() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = ClientConfig::defaults().unwrap();
        config.socket_path = dir.path().join("absent.sock");
        config.port_path = dir.path().join("absent.port");
        config.spawn_log_path = Some(dir.path().join("spawn.log"));
        config.spawn = Spawner::custom(|| {
            panic!("dispatch_with_agent must reject invalid agent names before contacting daemon")
        });
        let client = Client::with_config(config);
        let input = HookInput {
            session_id: Some("s1".to_string()),
            tool_name: Some("Bash".to_string()),
            tool_input: Some(serde_json::json!({ "command": "echo hi" })),
            ..Default::default()
        };

        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        for bad_agent in ["", "unknown", "grok", "antigravity", "Claude", " codex "] {
            for hook_type in [
                HookType::SessionStart,
                HookType::PostToolUse,
                HookType::PreCompact,
                HookType::Stop,
                HookType::SessionEnd,
            ] {
                let err = runtime
                    .block_on(dispatch_with_agent(hook_type, bad_agent, &input, &client))
                    .expect_err("invalid agent must be rejected");
                assert!(
                    matches!(err, HookError::UnknownAgent(ref a) if a == bad_agent),
                    "expected UnknownAgent({bad_agent:?}) for {hook_type:?}, got {err:?}"
                );
            }
        }
    }
}
