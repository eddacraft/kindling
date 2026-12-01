//! Hook type + stdin input shapes.
//!
//! `HookInput` is the permissive stdin JSON Claude Code passes to each hook
//! process. Every field is optional; the dispatcher applies the Node defaults
//! (`session_id || "unknown"`, `cwd || cwd()`, etc.). Field names match the
//! snake_case keys the Node scripts read from `context.*`.
//!
//! The payload is read field by field: a known field whose JSON type is not the
//! expected one is treated as absent rather than failing the whole parse, so a
//! harness payload change costs that field, not the event. Only input that is
//! not a JSON object is rejected.

use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer};
use serde_json::{Map, Value};

use crate::hook::error::HookError;

/// The seven Claude Code hook types this binary handles. The string forms are
/// the `argv[1]` values the umbrella `kindling hook <type>` passes (PORT-013).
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
    /// `stop`: close the session capsule.
    Stop,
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
            HookType::PreCompact => "PreCompact",
        }
    }
}

/// Deserialized hook stdin. All fields optional; the dispatcher fills Node
/// defaults. Unknown keys are ignored, and so is a known key whose value has
/// an unexpected JSON type (or is `null`). Deserializing anything other than a
/// JSON object fails.
#[derive(Debug, Clone, Default)]
pub struct HookInput {
    /// `context.session_id`. Defaulted to `"unknown"` by the dispatcher when
    /// absent (SessionStart uses a timestamped fallback — see the dispatcher).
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
    /// `context.reason` — Stop reason (alternate).
    pub reason: Option<String>,
    /// `context.summary` — final summary (Stop).
    pub summary: Option<String>,
}

impl<'de> Deserialize<'de> for HookInput {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let object = Map::deserialize(deserializer)?;
        Ok(Self::from_object(object).0)
    }
}

impl HookInput {
    /// Read a hook payload object field by field. Returns the input and the
    /// names of the known fields that were ignored because their value had an
    /// unexpected JSON type. A missing or `null` field is simply absent and is
    /// not reported.
    pub(crate) fn from_object(object: Map<String, Value>) -> (Self, Vec<&'static str>) {
        let mut fields = LenientFields {
            object,
            ignored: Vec::new(),
        };
        let input = Self {
            session_id: fields.take("session_id"),
            cwd: fields.take("cwd").unwrap_or_default(),
            tool_name: fields.take("tool_name"),
            tool_input: fields.take("tool_input"),
            tool_result: fields.take("tool_result"),
            tool_response: fields.take("tool_response"),
            tool_error: fields.take("tool_error"),
            error: fields.take("error"),
            content: fields.take("content"),
            prompt: fields.take("prompt"),
            agent_type: fields.take("agent_type"),
            output: fields.take("output"),
            task: fields.take("task"),
            stop_reason: fields.take("stop_reason"),
            reason: fields.take("reason"),
            summary: fields.take("summary"),
        };
        (input, fields.ignored)
    }
}

/// A payload object being read one typed field at a time, recording the keys
/// whose values did not have the expected type.
struct LenientFields {
    object: Map<String, Value>,
    ignored: Vec<&'static str>,
}

impl LenientFields {
    /// Take `key` as a `T`. Missing or `null` → `None`; a value that does not
    /// deserialize as `T` → `None`, with `key` recorded as ignored.
    fn take<T: DeserializeOwned>(&mut self, key: &'static str) -> Option<T> {
        match self.object.remove(key)? {
            Value::Null => None,
            value => serde_json::from_value(value)
                .inspect_err(|_| self.ignored.push(key))
                .ok(),
        }
    }
}

/// A normalized view of `HookInput` after applying the Node defaults shared by
/// every hook: `session_id || "unknown"` and `cwd || process.cwd()`.
///
/// SessionStart's session-id fallback (`session-<ts>`) differs and is applied in
/// the dispatcher, not here.
impl HookInput {
    /// The tool's success-case result: `tool_result` when present, otherwise
    /// Claude Code's `tool_response`.
    pub fn result(&self) -> Option<&Value> {
        self.tool_result.as_ref().or(self.tool_response.as_ref())
    }

    /// `session_id`, defaulting to `"unknown"`.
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

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::hook::map_capture;

    fn parse(v: Value) -> HookInput {
        serde_json::from_value(v).expect("an object payload always parses")
    }

    /// A wrong-typed value in any known string field costs only that field:
    /// every other field still parses.
    #[test]
    fn wrong_typed_string_field_is_dropped_not_the_event() {
        let string_fields = [
            "session_id",
            "cwd",
            "tool_name",
            "tool_error",
            "error",
            "content",
            "prompt",
            "agent_type",
            "output",
            "task",
            "stop_reason",
            "reason",
            "summary",
        ];
        for field in string_fields {
            for bad in [json!(42), json!(true), json!({"k": "v"}), json!(["a"])] {
                let mut payload = json!({
                    "session_id": "s1",
                    "cwd": "/repo",
                    "prompt": "hello",
                    "tool_name": "Read",
                    "tool_input": {"file_path": "/x.rs"},
                });
                payload[field] = bad.clone();
                let Value::Object(object) = payload.clone() else {
                    unreachable!()
                };
                assert_eq!(HookInput::from_object(object).1, [field], "{field} = {bad}");
                let input: HookInput = serde_json::from_value(payload)
                    .unwrap_or_else(|e| panic!("{field} = {bad} dropped the event: {e}"));
                if field != "tool_name" {
                    assert_eq!(input.tool_name.as_deref(), Some("Read"), "{field} = {bad}");
                }
                if field != "cwd" {
                    assert_eq!(input.cwd, "/repo", "{field} = {bad}");
                }
                assert_eq!(input.tool_input, Some(json!({"file_path": "/x.rs"})));
            }
        }
    }

    /// `null` in a non-optional field (`cwd`) reads as absent, matching how
    /// serde already treats `null` for the optional fields.
    #[test]
    fn null_cwd_reads_as_absent() {
        let input = parse(json!({"session_id": "s1", "cwd": null, "prompt": "hello"}));
        assert_eq!(input.cwd, "");
        assert_eq!(input.session_id.as_deref(), Some("s1"));
        assert_eq!(input.prompt.as_deref(), Some("hello"));
    }

    /// The issue's two reproductions still produce the user-prompt observation.
    #[test]
    fn issue_reproductions_still_capture_the_prompt() {
        for payload in [
            json!({"session_id": "s1", "cwd": null, "prompt": "hello"}),
            json!({"session_id": "s1", "cwd": "/tmp", "prompt": "hello",
                   "tool_error": {"message": "x"}}),
        ] {
            let obs = map_capture(HookType::UserPromptSubmit, &parse(payload))
                .expect("prompt is captured");
            assert_eq!(obs.content, "hello");
            assert_eq!(obs.scope_ids.session_id.as_deref(), Some("s1"));
        }
    }

    /// Wrong-typed `session_id` falls back to the `"unknown"` session and the
    /// tool call is still captured.
    #[test]
    fn wrong_typed_session_id_still_captures() {
        let input = parse(json!({
            "session_id": 7, "cwd": "/repo",
            "tool_name": "Read", "tool_input": {"file_path": "/x.rs"},
        }));
        let obs = map_capture(HookType::PostToolUse, &input).expect("tool call captured");
        assert_eq!(obs.scope_ids.session_id.as_deref(), Some("unknown"));
        assert!(obs.content.contains("/x.rs"), "content: {}", obs.content);
    }

    /// `tool_input` and `tool_response` are arbitrary JSON: a non-object value
    /// is kept, and the tool call is still captured.
    #[test]
    fn non_object_tool_input_and_response_still_capture() {
        let input = parse(json!({
            "session_id": "s1", "cwd": "/repo", "tool_name": "Bash",
            "tool_input": "ls -la", "tool_response": 3,
        }));
        assert_eq!(input.tool_input, Some(json!("ls -la")));
        assert_eq!(input.tool_response, Some(json!(3)));
        let obs = map_capture(HookType::PostToolUse, &input).expect("tool call captured");
        assert_eq!(obs.scope_ids.session_id.as_deref(), Some("s1"));

        let input = parse(json!({
            "session_id": "s1", "cwd": "/repo", "tool_name": "Bash",
            "tool_input": ["ls"], "tool_response": null,
        }));
        assert_eq!(input.tool_response, None);
        assert!(map_capture(HookType::PostToolUse, &input).is_some());
    }

    /// `from_object` reports the wrong-typed fields it dropped, in field
    /// order, and does not report missing, `null` or unknown keys.
    #[test]
    fn from_object_reports_only_wrong_typed_fields() {
        let Value::Object(object) = json!({
            "prompt": ["a"], "cwd": null, "session_id": 1,
            "tool_input": 5, "unknown_key": {}, "content": "hi",
        }) else {
            unreachable!()
        };
        let (input, ignored) = HookInput::from_object(object);
        assert_eq!(ignored, ["session_id", "prompt"]);
        assert_eq!(input.content.as_deref(), Some("hi"));
        assert_eq!(input.tool_input, Some(json!(5)));

        let Value::Object(valid) = json!({"session_id": "s1", "cwd": "/repo"}) else {
            unreachable!()
        };
        assert!(HookInput::from_object(valid).1.is_empty());
    }

    /// Anything that is not a JSON object is still rejected: there is nothing
    /// to capture field by field.
    #[test]
    fn non_object_json_is_rejected() {
        for bad in [
            "[]",
            "[\"s1\"]",
            "\"s1\"",
            "42",
            "null",
            "true",
            "{ not json",
        ] {
            assert!(
                serde_json::from_str::<HookInput>(bad).is_err(),
                "{bad} must not parse as a hook payload"
            );
        }
    }
}
