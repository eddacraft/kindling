//! Hook type + stdin input shapes.
//!
//! `HookInput` is the permissive, serde-deserialized stdin JSON Claude Code
//! passes to each hook process. Every field is optional. Capture applies the
//! Node defaults (`session_id || "unknown"`, `cwd || cwd()`, etc.); the capsule
//! lifecycle hooks key the capsule by [`HookInput::session_key`], which has no
//! default. Field names match the snake_case keys the Node scripts read from
//! `context.*`.

use serde::Deserialize;
use serde_json::Value;

use crate::hook::error::HookError;

/// The Claude Code hook types this binary handles. The string forms are the
/// `argv[1]` values the umbrella `kindling hook <type>` passes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HookType {
    /// `session-start`: open the session capsule, then inject prior context.
    SessionStart,
    /// `post-tool-use`: capture a successful tool call as an observation.
    PostToolUse,
    /// `post-tool-use-failure`: capture a failed tool call as an observation.
    PostToolUseFailure,
    /// `user-prompt-submit`: capture the user's message as an observation.
    UserPromptSubmit,
    /// `subagent-stop`: capture a subagent completion as an observation.
    SubagentStop,
    /// `stop`: the end of a turn (Claude Code fires `Stop` after every
    /// response). Accepted so existing registrations keep exiting cleanly; it
    /// does not touch the session capsule.
    Stop,
    /// `session-end`: close the session capsule.
    SessionEnd,
    /// `pre-compact`: inject pinned items + latest summary before compaction.
    PreCompact,
}

impl HookType {
    /// Parse a hook type from its CLI string form.
    pub fn parse(s: &str) -> Result<Self, HookError> {
        Ok(match s {
            "session-start" => HookType::SessionStart,
            "post-tool-use" => HookType::PostToolUse,
            "post-tool-use-failure" => HookType::PostToolUseFailure,
            "user-prompt-submit" => HookType::UserPromptSubmit,
            "subagent-stop" => HookType::SubagentStop,
            "stop" => HookType::Stop,
            "session-end" => HookType::SessionEnd,
            "pre-compact" => HookType::PreCompact,
            other => return Err(HookError::UnknownHookType(other.to_string())),
        })
    }

    /// The canonical CLI string for this hook type (used in log messages).
    pub fn as_str(self) -> &'static str {
        match self {
            HookType::SessionStart => "session-start",
            HookType::PostToolUse => "post-tool-use",
            HookType::PostToolUseFailure => "post-tool-use-failure",
            HookType::UserPromptSubmit => "user-prompt-submit",
            HookType::SubagentStop => "subagent-stop",
            HookType::Stop => "stop",
            HookType::SessionEnd => "session-end",
            HookType::PreCompact => "pre-compact",
        }
    }

    /// Human-readable label used in the Node-parity error prefix
    /// (`[kindling] <Label> error: …`).
    pub fn log_label(self) -> &'static str {
        match self {
            HookType::SessionStart => "SessionStart",
            HookType::PostToolUse => "PostToolUse",
            HookType::PostToolUseFailure => "PostToolUseFailure",
            HookType::UserPromptSubmit => "UserPromptSubmit",
            HookType::SubagentStop => "SubagentStop",
            HookType::Stop => "Stop",
            HookType::SessionEnd => "SessionEnd",
            HookType::PreCompact => "PreCompact",
        }
    }
}

/// Deserialized hook stdin. All fields optional; the dispatcher fills Node
/// defaults. Unknown keys are ignored.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct HookInput {
    /// `context.session_id`. Read through [`HookInput::session_key`] for
    /// capsule lifecycle; captured observations record `"unknown"` when it is
    /// absent (see [`HookInput::session_id_or_unknown`]).
    pub session_id: Option<String>,
    /// `context.cwd`. Defaulted to the process cwd when absent.
    pub cwd: String,
    /// `context.tool_name`.
    pub tool_name: Option<String>,
    /// `context.tool_input` — an object of tool arguments.
    pub tool_input: Option<Value>,
    /// `context.tool_result` — arbitrary JSON (success case, legacy key).
    pub tool_result: Option<Value>,
    /// `context.tool_response` — the success-case result as Claude Code sends
    /// it in PostToolUse. Read through [`HookInput::result`], which prefers
    /// `tool_result` when both are present.
    pub tool_response: Option<Value>,
    /// `context.tool_error` — error string (failure case).
    pub tool_error: Option<String>,
    /// `context.error` — alternate error field read by the failure hook.
    pub error: Option<String>,
    /// `context.content` — user message (UserPromptSubmit).
    pub content: Option<String>,
    /// `context.prompt` — alternate user-message field.
    pub prompt: Option<String>,
    /// `context.agent_type` — subagent type (SubagentStop).
    pub agent_type: Option<String>,
    /// `context.output` — subagent output (SubagentStop).
    pub output: Option<String>,
    /// `context.task` — subagent task description (carried for parity; unused in
    /// the captured observation, matching Node's `mapSubagentStopEvent`).
    pub task: Option<String>,
    /// `context.stop_reason` — Stop reason (primary).
    pub stop_reason: Option<String>,
    /// `context.reason` — why a session ended (SessionEnd: `clear`, `resume`,
    /// `logout`, `prompt_input_exit`, `other`); also an alternate Stop reason.
    /// Not stored: a capsule close has no field for it.
    pub reason: Option<String>,
    /// `context.summary` — a caller-supplied session summary, stored when the
    /// capsule closes (SessionEnd). Claude Code does not send one.
    pub summary: Option<String>,
}

/// Normalized views of `HookInput`. Captured observations use the Node defaults
/// `session_id || "unknown"` and `cwd || process.cwd()`; the capsule key
/// ([`HookInput::session_key`]) has no default.
impl HookInput {
    /// The tool's success-case result: `tool_result` when present, otherwise
    /// Claude Code's `tool_response`.
    pub fn result(&self) -> Option<&Value> {
        self.tool_result.as_ref().or(self.tool_response.as_ref())
    }

    /// The session key that capsule lifecycle hooks use to find the session's
    /// capsule: `session_id` with surrounding whitespace trimmed, or `None` when
    /// it is absent or blank. Trimming matches the daemon, which trims the
    /// `GET /v1/capsules/open?sessionId=` lookup and rejects a blank one.
    ///
    /// There is deliberately no fallback. Each hook is a separate process, so a
    /// generated id could never be derived again by a later hook, and a fixed
    /// placeholder would let unrelated id-less sessions share one capsule.
    pub fn session_key(&self) -> Option<&str> {
        self.session_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
    }

    /// `session_id`, defaulting to `"unknown"` when absent or empty. This is the
    /// value recorded in a captured observation's `scopeIds.sessionId`, kept
    /// byte for byte (not trimmed); it never keys a capsule.
    pub fn session_id_or_unknown(&self) -> String {
        match self.session_id.as_deref() {
            Some(s) if !s.is_empty() => s.to_string(),
            _ => "unknown".to_string(),
        }
    }

    /// `cwd`, defaulting to the process cwd when empty.
    pub fn cwd_or_process(&self) -> String {
        if self.cwd.is_empty() {
            std::env::current_dir()
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_default()
        } else {
            self.cwd.clone()
        }
    }
}
